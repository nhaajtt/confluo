//! What the hand over promises, tried against hostile peers on 127.0.0.x only.

use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::io::AsyncReadExt;
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;

use super::receive::{Pair, dial};
use super::wire::{self, Offer};
use super::*;

fn content(size: usize) -> Vec<u8> {
    let mut x = 0x9E37_79B9_7F4A_7C15u64;
    (0..size)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 24) as u8
        })
        .collect()
}

fn file(dir: &Path, name: &str, size: usize) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, content(size)).unwrap();
    p
}

fn ip(s: &str) -> IpAddr {
    s.parse().unwrap()
}

async fn sender(path: &Path, ips: &[&str]) -> Offering {
    offer(path, SendConfig::new(ips.iter().map(|s| ip(s)).collect())).await.unwrap()
}

async fn take(code: &Code, dir: &Path, vias: Vec<Via>) -> Result<Received> {
    let mut o = ReceiveOptions::new(dir.to_path_buf());
    o.via = vias;
    receive(code, o, |_| async { Decision::Accept }).await
}

fn entries(dir: &Path) -> usize {
    std::fs::read_dir(dir).unwrap().count()
}

async fn refused(addr: SocketAddr) -> bool {
    for _ in 0..40 {
        if TcpStream::connect(addr).await.is_err() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

fn pair(code: &Code) -> Pair {
    Pair { via: Via::Default, addr: code.addrs()[0] }
}

/// "Done" on the sender's side means the file is in its place on the other PC, not that the last
/// piece was checked: the receiver still moves the file after the verdict.
#[tokio::test]
async fn the_sender_says_done_only_when_the_file_is_in_its_place_on_the_other_pc() {
    let (src, dst) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let path = file(src.path(), "placed-late.bin", 2 << 20);
    let mut o = sender(&path, &["127.0.0.1"]).await;
    let code = o.code().clone();
    let to = dst.path().to_path_buf();
    let receiving = tokio::spawn(async move { take(&code, &to, vec![]).await });
    let end = o.finished().await;
    let in_place = dst.path().join("placed-late.bin").exists();
    assert_eq!(end, EndReason::Done);
    assert!(in_place, "the sender said done before the file was in its place");
    assert_eq!(std::fs::read(receiving.await.unwrap().unwrap().path).unwrap(), content(2 << 20));
}

/// A receiver that checked every piece but could not put the file in its place: the sender does not
/// call that done.
#[tokio::test]
async fn the_sender_does_not_say_done_when_the_file_never_got_its_place() {
    let (src, dst) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let path = file(src.path(), "placed-never.bin", 2 << 20);
    let mut o = sender(&path, &["127.0.0.1"]).await;
    let code = o.code().clone();
    let to = dst.path().to_path_buf();
    let receiving = tokio::spawn(async move { take(&code, &to, vec![]).await });
    let end = o.finished().await;
    assert!(receiving.await.unwrap().is_err(), "the receiver says it has the file");
    assert_eq!(end, EndReason::NotPlaced, "the sender said {end:?}");
}

#[tokio::test]
async fn two_networks_end_to_end_byte_exact_and_marked() {
    let (src, dst) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let path = file(src.path(), "movie.bin", 5 * 1024 * 1024 + 123);
    let mut o = sender(&path, &["127.0.0.1", "127.0.0.2"]).await;
    let got = take(o.code(), dst.path(), vec![Via::Source(ip("127.0.0.1"))]).await.unwrap();
    assert_eq!(std::fs::read(&got.path).unwrap(), content(5 * 1024 * 1024 + 123));
    assert_eq!(got.path.file_name().unwrap(), "movie.bin");
    assert!(crate::disk::has_mark(&got.path));
    assert_eq!(got.group, "X25519MLKEM768");
    assert!(got.record.contains("another PC"));
    assert_eq!(o.finished().await, EndReason::Done);
    for a in o.listening() {
        assert!(refused(*a).await, "the port stays open after the end");
    }
    assert_eq!(entries(dst.path()), 1, "no part file or list is left");
}

#[tokio::test]
async fn a_wrong_name_in_the_hello_gets_no_byte_back() {
    let src = tempfile::tempdir().unwrap();
    let o = sender(&file(src.path(), "a.bin", 100), &["127.0.0.1"]).await;
    let cfg = crypto::client_config().unwrap();
    let name = crypto::dns_name("not-the-name.hand.invalid").unwrap();
    let mut conn = tokio_rustls::rustls::ClientConnection::new(cfg, name).unwrap();
    let mut hello = Vec::new();
    conn.write_tls(&mut hello).unwrap();
    let mut s = TcpStream::connect(o.listening()[0]).await.unwrap();
    tokio::io::AsyncWriteExt::write_all(&mut s, &hello).await.unwrap();
    let mut back = Vec::new();
    let end = tokio::time::timeout(Duration::from_secs(3), s.read_to_end(&mut back)).await;
    assert!(matches!(end, Ok(Ok(_))), "the connection is closed");
    assert!(back.is_empty(), "{} bytes came back", back.len());
    assert_eq!(o.state(), State::Waiting);
}

#[tokio::test]
async fn a_wrong_secret_with_the_right_addresses_is_refused_and_costs_nothing() {
    let src = tempfile::tempdir().unwrap();
    let dst = tempfile::tempdir().unwrap();
    let o = sender(&file(src.path(), "a.bin", 100), &["127.0.0.1"]).await;
    let wrong = Code::new([9; 16], o.code().addrs().to_vec()).unwrap();
    for _ in 0..4 {
        assert!(matches!(take(&wrong, dst.path(), vec![]).await, Err(Error::Refused)));
    }
    // No limit of wrong tries ends the offer: the real receiver still gets the file.
    assert_eq!(o.state(), State::Waiting);
    take(o.code(), dst.path(), vec![]).await.unwrap();
}

#[tokio::test]
async fn a_proof_made_for_another_connection_is_refused() {
    let src = tempfile::tempdir().unwrap();
    let dst = tempfile::tempdir().unwrap();
    let o = sender(&file(src.path(), "a.bin", 100), &["127.0.0.1"]).await;
    let (cfg, name) = (
        crypto::client_config().unwrap(),
        crypto::dns_name(&crypto::server_name(o.code().secret())).unwrap(),
    );
    let connect = || async {
        let tcp = TcpStream::connect(o.listening()[0]).await.unwrap();
        tokio_rustls::TlsConnector::from(cfg.clone()).connect(name.clone(), tcp).await.unwrap()
    };
    let (a, mut b) = (connect().await, connect().await);
    let zero = [0u8; 32];
    let ex_a = crypto::exporter(a.get_ref().1).unwrap();
    let proof_a = crypto::proof(crypto::Role::Receiver, o.code().secret(), &zero, 0, &ex_a, &zero);
    // The proof of connection A, sent on connection B.
    wire::write_frame(&mut b, wire::HELLO, &[&proof_a, &[0], &zero]).await.unwrap();
    let r = wire::read_frame(&mut b, &[wire::WELCOME], 0, None, Some(Duration::from_secs(3))).await;
    assert!(r.is_err(), "a replayed proof got an answer");
    assert_eq!(o.state(), State::Waiting);
    take(o.code(), dst.path(), vec![]).await.unwrap();
}

#[tokio::test]
async fn after_the_first_receiver_the_secret_alone_opens_nothing() {
    let src = tempfile::tempdir().unwrap();
    let dst = tempfile::tempdir().unwrap();
    let o = sender(&file(src.path(), "a.bin", 3 << 20), &["127.0.0.1"]).await;
    let cfg = crypto::client_config().unwrap();
    let (mut first, token) = dial(&pair(o.code()), o.code(), &cfg, None).await.ok().unwrap();
    assert!(matches!(o.state(), State::Claimed { .. }));
    // While the first only holds the claim a second one that knows the secret may take it over (that
    // is `review_silent`); once the first said yes, nobody can.
    wire::read_frame(&mut first, &[wire::OFFER], 0, None, None).await.unwrap();
    wire::write_frame(&mut first, wire::ACCEPT, &[]).await.unwrap();
    assert!(matches!(take(o.code(), dst.path(), vec![]).await, Err(Error::Refused)));
    // A further connection without the token, or with a wrong one, is refused; with it, it is let in.
    assert!(dial(&pair(o.code()), o.code(), &cfg, Some([0; 32])).await.is_err());
    assert!(dial(&pair(o.code()), o.code(), &cfg, Some([7; 32])).await.is_err());
    assert!(dial(&pair(o.code()), o.code(), &cfg, Some(token)).await.is_ok());
    assert_eq!(entries(dst.path()), 0);
}

#[tokio::test]
async fn a_thousand_connections_of_a_stranger_do_not_stop_the_real_receiver() {
    let src = tempfile::tempdir().unwrap();
    let dst = tempfile::tempdir().unwrap();
    let o = sender(&file(src.path(), "a.bin", 2 << 20), &["127.0.0.1"]).await;
    let target = o.listening()[0];
    let flood = tokio::spawn(async move {
        let mut held = Vec::new();
        for i in 0..1000 {
            if let Ok(s) = TcpStream::connect(target).await {
                if i % 2 == 0 {
                    let mut s = s;
                    let _ = tokio::io::AsyncWriteExt::write_all(&mut s, b"\x16\x03\x01\x00\x05garbage").await;
                    held.push(s);
                } else {
                    held.push(s);
                }
            }
        }
        tokio::time::sleep(Duration::from_secs(8)).await;
        drop(held);
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    let got = take(o.code(), dst.path(), vec![Via::Source(ip("127.0.0.5"))]).await.unwrap();
    assert_eq!(std::fs::read(got.path).unwrap(), content(2 << 20));
    flood.abort();
}

#[tokio::test]
async fn a_peer_with_only_x25519_is_refused() {
    let src = tempfile::tempdir().unwrap();
    let dst = tempfile::tempdir().unwrap();
    let o = sender(&file(src.path(), "a.bin", 100), &["127.0.0.1"]).await;
    let mut weak = tokio_rustls::rustls::crypto::aws_lc_rs::default_provider();
    weak.kx_groups = vec![tokio_rustls::rustls::crypto::aws_lc_rs::kx_group::X25519];
    let mut opts = ReceiveOptions::new(dst.path().to_path_buf());
    opts.client = Some(crypto::client_config_with(Arc::new(weak)).unwrap());
    let r = receive(o.code(), opts, |_| async { Decision::Accept }).await;
    assert!(matches!(r, Err(Error::Refused)), "{r:?}");
    assert_eq!(o.state(), State::Waiting);
}

#[tokio::test]
async fn the_connection_settings_forbid_tickets_early_data_and_old_versions() {
    let s = crypto::server_config().unwrap();
    assert_eq!((s.send_tls13_tickets, s.max_early_data_size), (0, 0));
    let c = crypto::client_config().unwrap();
    assert!(!c.enable_early_data);
    assert_eq!(crypto::provider().kx_groups.len(), 1);
}

#[tokio::test]
async fn the_ports_close_when_the_code_runs_out_and_when_it_is_stopped() {
    let src = tempfile::tempdir().unwrap();
    let p = file(src.path(), "a.bin", 100);
    let mut cfg = SendConfig::new(vec![ip("127.0.0.1")]);
    cfg.life = Duration::from_millis(400);
    let mut o = offer(&p, cfg).await.unwrap();
    let a = o.listening()[0];
    assert!(TcpStream::connect(a).await.is_ok());
    assert_eq!(o.finished().await, EndReason::Expired);
    assert!(refused(a).await);
    let mut o = sender(&p, &["127.0.0.1"]).await;
    let a = o.listening()[0];
    o.stop();
    assert_eq!(o.finished().await, EndReason::Stopped);
    assert!(refused(a).await);
    assert_eq!(CODE_LIFE.as_secs(), 15 * 60);
}

#[tokio::test]
async fn an_offer_with_nothing_to_send_or_everything_open_is_not_started() {
    let src = tempfile::tempdir().unwrap();
    let empty = file(src.path(), "empty", 0);
    assert!(offer(&empty, SendConfig::new(vec![ip("127.0.0.1")])).await.is_err());
    let p = file(src.path(), "a.bin", 10);
    assert!(offer(&p, SendConfig::new(vec![ip("0.0.0.0")])).await.is_err());
    assert!(offer(&p, SendConfig::new(vec![])).await.is_err());
    assert!(offer(src.path(), SendConfig::new(vec![ip("127.0.0.1")])).await.is_err());
}

// ---- a hostile sender ----------------------------------------------------------------------

enum Behave {
    BadHash,
    WrongIndex,
    Truncate,
    HugeFrame,
    /// The first piece asked for is right, every later one has the wrong hash.
    GoodThenBad,
    /// Closes the connection after the proof, before the offer.
    VanishBeforeOffer,
}

/// A sender that does everything right up to the offer, then misbehaves as told.
async fn fake_sender(
    offer_bytes: Vec<u8>,
    piece: u32,
    behave: Option<Behave>,
) -> (Code, tokio::task::JoinHandle<()>) {
    let secret = [3u8; 16];
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let code = Code::new(secret, vec![listener.local_addr().unwrap()]).unwrap();
    let acceptor = TlsAcceptor::from(crypto::server_config().unwrap());
    let task = tokio::spawn(async move {
        let (s, _) = listener.accept().await.unwrap();
        let mut tls = acceptor.accept(s).await.unwrap();
        let ex = crypto::exporter(tls.get_ref().1).unwrap();
        let hello = wire::read_frame(&mut tls, &[wire::HELLO], 0, Some(65), None).await.unwrap();
        assert!(same_bytes(
            &hello.body[..32],
            &crypto::proof(crypto::Role::Receiver, &secret, &[0; 32], 0, &ex, &[0; 32])
        ));
        let token = [5u8; 32];
        let mine = crypto::proof(crypto::Role::Sender, &secret, &[0; 32], 0, &ex, &token);
        wire::write_frame(&mut tls, wire::WELCOME, &[&mine, &token]).await.unwrap();
        if matches!(behave, Some(Behave::VanishBeforeOffer)) {
            return;
        }
        wire::write_frame(&mut tls, wire::OFFER, &[&offer_bytes]).await.unwrap();
        let answer = wire::read_frame(
            &mut tls,
            &[wire::ACCEPT, wire::DECLINE],
            piece,
            None,
            Some(Duration::from_secs(5)),
        )
        .await;
        if !matches!(answer, Ok(f) if f.ty == wire::ACCEPT) {
            return;
        }
        let Some(b) = behave else { return };
        let Ok(want) =
            wire::read_frame(&mut tls, &[wire::WANT], piece, Some(5), Some(Duration::from_secs(5))).await
        else {
            return;
        };
        let idx = u32::from_be_bytes([want.body[1], want.body[2], want.body[3], want.body[4]]);
        let data = vec![7u8; piece as usize];
        if matches!(b, Behave::GoodThenBad) {
            let h = *blake3::hash(&data).as_bytes();
            let _ = wire::write_frame(&mut tls, wire::PIECE, &[&idx.to_be_bytes(), &h, &data]).await;
            while let Ok(w) =
                wire::read_frame(&mut tls, &[wire::WANT], piece, Some(5), Some(Duration::from_secs(5))).await
            {
                let i = u32::from_be_bytes([w.body[1], w.body[2], w.body[3], w.body[4]]);
                let _ =
                    wire::write_frame(&mut tls, wire::PIECE, &[&i.to_be_bytes(), &[0u8; 32], &data]).await;
            }
            return;
        }
        match b {
            Behave::BadHash => {
                let _ =
                    wire::write_frame(&mut tls, wire::PIECE, &[&idx.to_be_bytes(), &[0u8; 32], &data]).await;
            }
            Behave::WrongIndex => {
                let h = *blake3::hash(&data).as_bytes();
                let _ =
                    wire::write_frame(&mut tls, wire::PIECE, &[&(idx + 1).to_be_bytes(), &h, &data]).await;
            }
            Behave::Truncate => {
                let h = *blake3::hash(&data).as_bytes();
                let _ = tokio::io::AsyncWriteExt::write_all(&mut tls, &[wire::PIECE, 0, 0x10, 0, 0x24]).await;
                let _ = tokio::io::AsyncWriteExt::write_all(&mut tls, &idx.to_be_bytes()).await;
                let _ = tokio::io::AsyncWriteExt::write_all(&mut tls, &h).await;
                let _ = tokio::io::AsyncWriteExt::write_all(&mut tls, &data[..1000]).await;
            }
            Behave::VanishBeforeOffer | Behave::GoodThenBad => {}
            Behave::HugeFrame => {
                let _ = tokio::io::AsyncWriteExt::write_all(&mut tls, &[wire::PIECE, 0xff, 0xff, 0xff, 0xff])
                    .await;
            }
        }
        tokio::time::sleep(Duration::from_secs(7)).await;
    });
    (code, task)
}

fn good_offer(name: &str, size: u64) -> Vec<u8> {
    Offer::new(name.into(), size).unwrap().encode()
}

#[tokio::test]
async fn a_hostile_offer_is_refused_and_leaves_nothing_behind() {
    let ok = good_offer("a.bin", 5 << 20);
    let mut cases: Vec<Vec<u8>> = Vec::new();
    let mut c = ok.clone();
    c[4..12].copy_from_slice(&(MAX_SIZE + 1).to_be_bytes());
    cases.push(c); // too large
    let mut c = ok.clone();
    c[4..12].copy_from_slice(&0u64.to_be_bytes());
    cases.push(c); // nothing
    let mut c = ok.clone();
    c[..4].copy_from_slice(&1024u32.to_be_bytes());
    cases.push(c); // a piece size that makes a billion pieces
    let mut c = ok.clone();
    c.truncate(12);
    cases.push(c); // no name
    let mut c = ok.clone();
    c.extend_from_slice(&[b'x'; 300]);
    cases.push(c); // a name over the limit
    cases.push(vec![0xff; 40]); // not a name at all
    cases.push(vec![1, 2, 3]);
    for case in cases {
        let dst = tempfile::tempdir().unwrap();
        let (code, task) = fake_sender(case, MIN_PIECE, None).await;
        let r = take(&code, dst.path(), vec![]).await;
        assert!(matches!(r, Err(Error::Offer(_)) | Err(Error::Protocol)), "{r:?}");
        assert_eq!(entries(dst.path()), 0);
        task.abort();
    }
}

#[tokio::test]
async fn a_sender_that_sends_wrong_pieces_ends_the_transfer_and_no_file_is_left() {
    for b in [Behave::BadHash, Behave::WrongIndex, Behave::HugeFrame] {
        let dst = tempfile::tempdir().unwrap();
        let (code, task) = fake_sender(good_offer("a.bin", 3 << 20), MIN_PIECE, Some(b)).await;
        let started = Instant::now();
        let r = take(&code, dst.path(), vec![]).await;
        assert!(matches!(r, Err(Error::Corrupt)), "{r:?}");
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(entries(dst.path()), 0, "a corrupt transfer leaves nothing");
        task.abort();
    }
}

/// One wrong piece ends the transfer, but the pieces that were checked stay on the disk and are
/// listed: the next code fetches only the rest. The wrong piece itself is never written.
#[tokio::test]
async fn a_wrong_piece_ends_the_transfer_but_keeps_the_pieces_that_were_checked() {
    let dst = tempfile::tempdir().unwrap();
    let (code, task) = fake_sender(good_offer("a.bin", 3 << 20), MIN_PIECE, Some(Behave::GoodThenBad)).await;
    let r = take(&code, dst.path(), vec![]).await;
    assert!(matches!(r, Err(Error::Corrupt)), "{r:?}");
    assert!(!dst.path().join("a.bin").exists(), "an unfinished file is never put in its place");
    let mut names: Vec<String> = std::fs::read_dir(dst.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names.len(), 2, "the part and its list stay: {names:?}");
    assert!(names.iter().any(|n| n.ends_with(".confluo-hand")), "{names:?}");
    task.abort();
}

#[tokio::test]
async fn a_stream_cut_in_the_middle_keeps_the_part_and_never_makes_the_file() {
    let dst = tempfile::tempdir().unwrap();
    let (code, task) = fake_sender(good_offer("a.bin", 3 << 20), MIN_PIECE, Some(Behave::Truncate)).await;
    let r = take(&code, dst.path(), vec![]).await;
    assert!(matches!(r, Err(Error::LinksDown)), "{r:?}");
    assert!(!dst.path().join("a.bin").exists());
    task.abort();
}

#[test]
fn names_a_stranger_may_send_become_safe_ones() {
    let bad = [
        "../../evil.exe",
        "..\\..\\evil.exe",
        "/etc/passwd",
        "C:\\Windows\\x.exe",
        "CON",
        "con.txt",
        "NUL.tar.gz",
        "COM1",
        "lpt9.log",
        "aux.",
        "name.",
        "name ",
        "...",
        "..",
        ".",
        "a\u{202e}fdp.exe",
        "a\u{200b}b",
        "x:y",
        "x:stream:$DATA",
        "file.txt:Zone.Identifier",
        "a|b*c?d<e>f\"g",
        "tab\tname",
        "nul\0byte",
        "\u{feff}hidden",
        "CONIN$",
        "COM\u{b9}",
        "~$temp",
        "-rf",
        " lead",
        "ünïcödé.txt",
    ];
    assert!(bad.len() >= 30 - 1);
    for raw in bad.iter().copied().chain([&*"a".repeat(400)]) {
        let n = receive::clean_name(raw);
        assert!(!n.is_empty() && n.len() <= 255, "{raw:?}");
        assert!(!n.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|', '\0']), "{n:?}");
        assert!(!n.chars().any(char::is_control), "{n:?}");
        assert!(!n.ends_with(['.', ' ']) && !n.starts_with('.'), "{n:?}");
        let stem = n.split('.').next().unwrap().to_ascii_uppercase();
        assert!(!["CON", "PRN", "AUX", "NUL", "COM1", "LPT9"].contains(&stem.as_str()), "{n:?}");
        // Whatever it is, it stays inside a folder.
        let dir = Path::new("dest");
        assert_eq!(dir.join(&n).parent(), Some(dir), "{n:?}");
    }
}

// ---- a hostile receiver ----------------------------------------------------------------------

async fn claimed(o: &Offering) -> (super::receive::Client, [u8; 32]) {
    let cfg = crypto::client_config().unwrap();
    let (mut first, token) = dial(&pair(o.code()), o.code(), &cfg, None).await.ok().unwrap();
    wire::read_frame(&mut first, &[wire::OFFER], 0, None, None).await.unwrap();
    wire::write_frame(&mut first, wire::ACCEPT, &[]).await.unwrap();
    (first, token)
}

fn want(what: u8, index: u32) -> [u8; 5] {
    let mut w = [what, 0, 0, 0, 0];
    w[1..].copy_from_slice(&index.to_be_bytes());
    w
}

#[tokio::test]
async fn a_hostile_receiver_gets_the_one_file_and_cannot_hurt_the_sender() {
    let src = tempfile::tempdir().unwrap();
    let size = 3 << 20;
    let o = sender(&file(src.path(), "a.bin", size), &["127.0.0.1"]).await;
    let cfg = crypto::client_config().unwrap();
    let (_first, token) = claimed(&o).await;
    let p = pair(o.code());
    // An index out of range ends that connection, nothing else.
    let (mut c, _) = dial(&p, o.code(), &cfg, Some(token)).await.ok().unwrap();
    wire::write_frame(&mut c, wire::WANT, &[&want(0, 3)]).await.unwrap();
    assert!(
        wire::read_frame(&mut c, &[wire::PIECE], MIN_PIECE, None, Some(Duration::from_secs(3)))
            .await
            .is_err()
    );
    // A request that says it is longer than a request, a type nobody may send, and a frame that never completes.
    let (mut c, _) = dial(&p, o.code(), &cfg, Some(token)).await.ok().unwrap();
    tokio::io::AsyncWriteExt::write_all(&mut c, &[wire::WANT, 0x7f, 0xff, 0xff, 0xff]).await.unwrap();
    assert!(
        wire::read_frame(&mut c, &[wire::PIECE], MIN_PIECE, None, Some(Duration::from_secs(3)))
            .await
            .is_err()
    );
    let (mut c, _) = dial(&p, o.code(), &cfg, Some(token)).await.ok().unwrap();
    tokio::io::AsyncWriteExt::write_all(&mut c, &[wire::WANT, 0, 0]).await.unwrap();
    let started = Instant::now();
    assert!(
        wire::read_frame(&mut c, &[wire::PIECE], MIN_PIECE, None, Some(Duration::from_secs(9)))
            .await
            .is_err()
    );
    assert!(started.elapsed() < FRAME_TIME + Duration::from_secs(2), "{:?}", started.elapsed());
    // A thousand requests that are never read.
    let (mut flood, _) = dial(&p, o.code(), &cfg, Some(token)).await.ok().unwrap();
    for _ in 0..1000 {
        if wire::write_frame(&mut flood, wire::WANT, &[&want(0, 0)]).await.is_err() {
            break;
        }
    }
    // The sender is still serving a proper request, and every byte it sends is the file's.
    let (mut good, _) = dial(&p, o.code(), &cfg, Some(token)).await.ok().unwrap();
    let mut got = Vec::new();
    for i in 0..3u32 {
        wire::write_frame(&mut good, wire::WANT, &[&want(0, i)]).await.unwrap();
        let f = wire::read_frame(&mut good, &[wire::PIECE], MIN_PIECE, None, Some(Duration::from_secs(20)))
            .await
            .unwrap();
        got.extend_from_slice(&f.body[36..]);
    }
    assert_eq!(got, content(size));
    assert!(matches!(o.state(), State::Sending { .. }));
}

// ---- cuts and resume (links of 2 and 1 MiB/s, 10 ms each way) -----------------------------------

use confluo_testsrv::link::Link;

async fn two_links(o: &Offering) -> (Link, Link, Code) {
    let d = Duration::from_millis(10);
    let a = Link::start(ip("127.0.0.11"), o.listening()[0], Some(2 << 20), d).await;
    let b = Link::start(ip("127.0.0.12"), o.listening()[1], Some(1 << 20), d).await;
    let code = o.code().with_addrs(vec![a.addr, b.addr]).unwrap();
    (a, b, code)
}

#[tokio::test]
async fn the_fast_link_cut_in_the_middle_still_ends_byte_exact() {
    let src = tempfile::tempdir().unwrap();
    let dst = tempfile::tempdir().unwrap();
    let size = 12 << 20;
    let o = sender(&file(src.path(), "a.bin", size), &["127.0.0.1", "127.0.0.2"]).await;
    let (a, _b, code) = two_links(&o).await;
    let started = Instant::now();
    let (ptx, prx) = tokio::sync::watch::channel(Progress::default());
    let cut = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(2)).await;
        eprintln!("done at the cut: {} lanes {:?}", prx.borrow().done, prx.borrow().lanes);
        a.cut();
        a
    });
    let mut opts = ReceiveOptions::new(dst.path().to_path_buf());
    opts.via = vec![Via::Source(ip("127.0.0.21"))];
    opts.lanes = 1;
    opts.progress = Some(ptx);
    let got = receive(&code, opts, |_| async { Decision::Accept }).await.unwrap();
    let took = started.elapsed();
    assert_eq!(std::fs::read(got.path).unwrap(), content(size));
    // 2 s at 3 MiB/s is 6 MiB; the 6 MiB left cannot go faster than 1 MiB/s: at most 1.3 times that, plus the start.
    eprintln!("cut run: {took:?}");
    // A coarse limit here (the PC may be busy with other work); the exact one is in the timed run of the command line.
    assert!(took < Duration::from_secs(16), "{took:?}");
    drop(cut);
}

#[tokio::test]
async fn both_links_cut_ends_with_an_error_in_ten_seconds_and_resumes() {
    let src = tempfile::tempdir().unwrap();
    let dst = tempfile::tempdir().unwrap();
    let size = 12 << 20;
    let p = file(src.path(), "a.bin", size);
    let o = sender(&p, &["127.0.0.1", "127.0.0.2"]).await;
    let (a, b, code) = two_links(&o).await;
    let cut = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(3)).await;
        a.cut();
        b.cut();
        Instant::now()
    });
    let mut opts = ReceiveOptions::new(dst.path().to_path_buf());
    opts.via = vec![Via::Source(ip("127.0.0.21"))];
    opts.lanes = 1;
    let r = receive(&code, opts, |_| async { Decision::Accept }).await;
    let cut_at = cut.await.unwrap();
    assert!(matches!(r, Err(Error::LinksDown)), "{r:?}");
    assert!(cut_at.elapsed() < Duration::from_secs(10), "{:?}", cut_at.elapsed());
    assert!(dst.path().join("a.bin.confluo").exists() && dst.path().join("a.bin.confluo-hand").exists());
    assert!(!dst.path().join("a.bin").exists());
    drop(o);
    // A new code, straight to the sender: the pieces already there are checked again and kept.
    let o2 = sender(&p, &["127.0.0.1"]).await;
    let (tx, rx) = tokio::sync::watch::channel(Progress::default());
    let mut opts = ReceiveOptions::new(dst.path().to_path_buf());
    opts.progress = Some(tx);
    let got = receive(o2.code(), opts, |_| async { Decision::Accept }).await.unwrap();
    assert_eq!(std::fs::read(&got.path).unwrap(), content(size));
    assert_eq!(got.path.file_name().unwrap(), "a.bin");
    assert_eq!(rx.borrow().done, size as u64);
    assert_eq!(entries(dst.path()), 1);
}

#[tokio::test]
async fn a_damaged_piece_on_the_disk_is_not_trusted_on_resume() {
    let src = tempfile::tempdir().unwrap();
    let dst = tempfile::tempdir().unwrap();
    let size = 6 << 20;
    let p = file(src.path(), "a.bin", size);
    let o = sender(&p, &["127.0.0.1", "127.0.0.2"]).await;
    let (a, b, code) = two_links(&o).await;
    let cut = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(2)).await;
        a.cut();
        b.cut();
    });
    let mut opts = ReceiveOptions::new(dst.path().to_path_buf());
    opts.via = vec![Via::Source(ip("127.0.0.21"))];
    opts.lanes = 1;
    assert!(receive(&code, opts, |_| async { Decision::Accept }).await.is_err());
    cut.await.unwrap();
    // Somebody (or a bad disk) changes the part file; the list still says every piece is fine.
    let part = dst.path().join("a.bin.confluo");
    let mut bytes = std::fs::read(&part).unwrap();
    for b in bytes.iter_mut().take(1 << 20) {
        *b ^= 0xff;
    }
    std::fs::write(&part, bytes).unwrap();
    let o2 = sender(&p, &["127.0.0.1"]).await;
    let got = take(o2.code(), dst.path(), vec![]).await.unwrap();
    assert_eq!(std::fs::read(got.path).unwrap(), content(size));
}

#[tokio::test]
async fn a_middleman_who_does_not_know_the_secret_cannot_play_the_sender() {
    let dst = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let code = Code::new([8; 16], vec![listener.local_addr().unwrap()]).unwrap();
    let acceptor = TlsAcceptor::from(crypto::server_config().unwrap());
    let task = tokio::spawn(async move {
        loop {
            let (s, _) = listener.accept().await.unwrap();
            let Ok(mut tls) = acceptor.accept(s).await else { continue };
            let _ = wire::read_frame(&mut tls, &[wire::HELLO], 0, Some(65), None).await;
            // Whatever the receiver sent, the answer carries a proof made without the secret.
            let _ = wire::write_frame(&mut tls, wire::WELCOME, &[&[1u8; 32], &[2u8; 32]]).await;
            let _ = wire::write_frame(&mut tls, wire::OFFER, &[&good_offer("a.bin", 100)]).await;
        }
    });
    let r = tokio::time::timeout(Duration::from_secs(20), take(&code, dst.path(), vec![]))
        .await
        .expect("the receiver hung on a sender that does not know the secret");
    assert!(matches!(r, Err(Error::Refused)), "{r:?}");
    assert_eq!(entries(dst.path()), 0);
    task.abort();
}

// ---- review ------------------------------------------------------------------------------------

#[tokio::test]
async fn an_empty_request_does_not_crash_the_sender() {
    // The release profile aborts on a panic: one panic in a connection ends the whole program.
    let src = tempfile::tempdir().unwrap();
    let o = sender(&file(src.path(), "a.bin", 3 << 20), &["127.0.0.1"]).await;
    let (mut first, _) = claimed(&o).await;
    let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (h, old) = (hits.clone(), std::panic::take_hook());
    std::panic::set_hook(Box::new(move |i| {
        if i.location().is_some_and(|l| l.file().ends_with("send.rs")) {
            h.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }));
    wire::write_frame(&mut first, wire::WANT, &[]).await.unwrap();
    let _ = wire::read_frame(&mut first, &[wire::PIECE], MIN_PIECE, None, Some(Duration::from_secs(2))).await;
    std::panic::set_hook(old);
    assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 0, "the sender panicked");
}

#[tokio::test]
async fn a_slow_disk_never_gives_a_file_with_a_hole() {
    let (src, dst) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let size = 90 << 20;
    let path = file(src.path(), "film.bin", size);
    let o = sender(&path, &["127.0.0.1", "127.0.0.2"]).await;
    crate::disk::SLOW_WRITE.with(|s| s.set(Duration::from_millis(40)));
    let got = take(o.code(), dst.path(), vec![]).await;
    crate::disk::SLOW_WRITE.with(|s| s.set(Duration::ZERO));
    let back = std::fs::read(&got.unwrap().path).unwrap();
    let want = content(size);
    let bad =
        (0..size >> 20).filter(|i| back[i << 20..(i + 1) << 20] != want[i << 20..(i + 1) << 20]).count();
    assert_eq!(bad, 0, "{bad} of 90 pieces are not what was sent, and the file was called whole");
}

#[tokio::test]
async fn a_transfer_that_takes_longer_than_the_code_lives_goes_on() {
    let src = tempfile::tempdir().unwrap();
    let path = file(src.path(), "a.bin", 3 << 20);
    let mut cfg = SendConfig::new(vec![ip("127.0.0.1")]);
    cfg.life = Duration::from_secs(1);
    let o = offer(&path, cfg).await.unwrap();
    let (_first, _) = claimed(&o).await;
    tokio::time::sleep(Duration::from_millis(1800)).await;
    assert!(matches!(o.state(), State::Sending { .. }), "{:?}", o.state());
}

#[tokio::test]
async fn something_that_is_not_tls_gets_no_byte_back() {
    let src = tempfile::tempdir().unwrap();
    let o = sender(&file(src.path(), "a.bin", 100), &["127.0.0.1"]).await;
    let mut s = TcpStream::connect(o.listening()[0]).await.unwrap();
    tokio::io::AsyncWriteExt::write_all(&mut s, b"GET / HTTP/1.1\r\nHost: x\r\n\r\n").await.unwrap();
    let mut back = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(7), s.read_to_end(&mut back)).await;
    assert!(back.is_empty(), "{} bytes came back: {back:?}", back.len());
}

// ---- the review, part A ---------------------------------------------------------------------------

async fn from_address(from: &str, to: SocketAddr) -> std::io::Result<TcpStream> {
    let socket = tokio::net::TcpSocket::new_v4()?;
    socket.bind(SocketAddr::new(ip(from), 0))?;
    socket.connect(to).await
}

#[tokio::test]
async fn a_full_disk_ends_the_transfer_at_once_with_its_words() {
    let (src, dst) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let size = 100 << 20;
    let o = sender(&file(src.path(), "film.bin", size), &["127.0.0.1", "127.0.0.2"]).await;
    crate::disk::FAIL_AFTER.with(|f| f.set(Some(3)));
    let started = Instant::now();
    let got = tokio::time::timeout(Duration::from_secs(20), take(o.code(), dst.path(), vec![])).await;
    crate::disk::FAIL_AFTER.with(|f| f.set(None));
    assert!(matches!(got, Ok(Err(Error::NoSpace))), "{got:?}");
    assert!(started.elapsed() < Duration::from_secs(8), "{:?}", started.elapsed());
    // Nothing was fetched for nothing: the lanes did not dial again and ask for the whole file.
    assert!(o.pieces_sent() < 60 << 20, "{} bytes were sent to a disk that was full", o.pieces_sent());
}

#[tokio::test]
async fn a_reader_that_reads_nothing_holds_one_piece_for_each_connection_and_no_more() {
    let src = tempfile::tempdir().unwrap();
    let o = sender(&file(src.path(), "a.bin", 40 << 20), &["127.0.0.1"]).await;
    let cfg = crypto::client_config().unwrap();
    let (first, token) = claimed(&o).await;
    let p = pair(o.code());
    let mut stuck = vec![first];
    for _ in 0..6 {
        stuck.push(dial(&p, o.code(), &cfg, Some(token)).await.ok().unwrap().0);
    }
    for c in &mut stuck {
        for i in 0..150u32 {
            if wire::write_frame(c, wire::WANT, &[&want(0, i % 40)]).await.is_err() {
                break;
            }
        }
    }
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let held = o.held();
    assert!(held >= 1 << 20, "nothing is counted while pieces wait to be written: {held}");
    assert!(held <= 7 << 20, "{held} bytes held for 7 connections that read nothing");
    // Another connection still gets its piece.
    let (mut good, _) = dial(&p, o.code(), &cfg, Some(token)).await.ok().unwrap();
    wire::write_frame(&mut good, wire::WANT, &[&want(0, 5)]).await.unwrap();
    let f = wire::read_frame(&mut good, &[wire::PIECE], MIN_PIECE, None, Some(Duration::from_secs(10)))
        .await
        .unwrap();
    assert_eq!(&f.body[36..], &content(40 << 20)[5 << 20..6 << 20]);
}

#[tokio::test]
async fn a_connection_that_showed_the_right_name_is_not_put_out_by_strangers() {
    let src = tempfile::tempdir().unwrap();
    let o = sender(&file(src.path(), "a.bin", 3 << 20), &["127.0.0.1"]).await;
    let addr = o.listening()[0];
    let name = crypto::dns_name(&crypto::server_name(o.code().secret())).unwrap();
    let mut tls = tokio_rustls::TlsConnector::from(crypto::client_config().unwrap())
        .connect(name, TcpStream::connect(addr).await.unwrap())
        .await
        .unwrap();
    // Forty strangers from twenty addresses knock and say nothing, for longer than the table has places.
    let mut held = Vec::new();
    for n in 2..=21 {
        for _ in 0..2 {
            held.push(from_address(&format!("127.0.0.{n}"), addr).await.unwrap());
        }
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let ex = crypto::exporter(tls.get_ref().1).unwrap();
    let zero = [0u8; 32];
    let proof = crypto::proof(crypto::Role::Receiver, o.code().secret(), &zero, 0, &ex, &zero);
    wire::write_frame(&mut tls, wire::HELLO, &[&proof, &[0], &zero]).await.unwrap();
    let welcome =
        wire::read_frame(&mut tls, &[wire::WELCOME], 0, Some(64), Some(Duration::from_secs(3))).await;
    assert!(welcome.is_ok(), "the connection that showed the name was put out: {welcome:?}");
}

#[tokio::test]
async fn stopping_removes_the_part_and_its_list_as_a_stopped_download_does() {
    let (src, dst) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let o = sender(&file(src.path(), "film.bin", 100 << 20), &["127.0.0.1", "127.0.0.2"]).await;
    crate::disk::SLOW_WRITE.with(|s| s.set(Duration::from_millis(30)));
    let (ptx, prx) = tokio::sync::watch::channel(Progress::default());
    let (ctx, crx) = tokio::sync::watch::channel(false);
    let mut opts = ReceiveOptions::new(dst.path().to_path_buf());
    opts.progress = Some(ptx);
    opts.cancel = Some(crx);
    let code = o.code().clone();
    let work = tokio::spawn(async move { receive(&code, opts, |_| async { Decision::Accept }).await });
    let started = Instant::now();
    while prx.borrow().done < 4 << 20 {
        assert!(started.elapsed() < Duration::from_secs(20), "no progress");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    ctx.send(true).unwrap();
    let got = work.await.unwrap();
    crate::disk::SLOW_WRITE.with(|s| s.set(Duration::ZERO));
    assert!(matches!(got, Err(Error::Stopped)), "{got:?}");
    assert_eq!(entries(dst.path()), 0, "a part or a list is left after a stop");
}

#[tokio::test]
async fn a_sender_that_is_gone_before_the_offer_is_the_other_pc_gone() {
    let dst = tempfile::tempdir().unwrap();
    let (code, task) =
        fake_sender(good_offer("a.bin", 100), MIN_PIECE, Some(Behave::VanishBeforeOffer)).await;
    let r = take(&code, dst.path(), vec![]).await;
    assert!(matches!(r, Err(Error::Gone)), "{r:?}");
    assert!(r.unwrap_err().to_string().contains("gone"));
    task.abort();
}

#[tokio::test]
async fn everything_arrived_but_no_verdict_leaves_a_full_list_and_the_next_code_fetches_nothing() {
    let (src, dst) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let size = 6 << 20;
    let p = file(src.path(), "a.bin", size);
    let o = sender(&p, &["127.0.0.1"]).await;
    let (tx, rx) = tokio::sync::watch::channel(Progress::default());
    let mut opts = ReceiveOptions::new(dst.path().to_path_buf());
    opts.progress = Some(tx);
    let code = o.code().clone();
    let work = tokio::spawn(async move { receive(&code, opts, |_| async { Decision::Accept }).await });
    // The sender goes away the moment the last piece is in: the verdict cannot come.
    let mut o = Some(o);
    while !work.is_finished() {
        if rx.borrow().done == size as u64 && rx.borrow().lanes.is_empty() {
            o.take();
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    let got = work.await.unwrap();
    assert!(matches!(got, Err(Error::Stalled)), "{got:?}");
    assert!(dst.path().join("a.bin.confluo").exists() && dst.path().join("a.bin.confluo-hand").exists());
    let o2 = sender(&p, &["127.0.0.1"]).await;
    let got = take(o2.code(), dst.path(), vec![]).await.unwrap();
    assert_eq!(std::fs::read(&got.path).unwrap(), content(size));
    assert_eq!(o2.pieces_sent(), 0, "the next code fetched pieces that were already there");
}

#[test]
fn same_bytes_tells_content_and_length() {
    assert!(same_bytes(b"abc", b"abc") && same_bytes(b"", b""));
    assert!(!same_bytes(b"abc", b"abd") && !same_bytes(b"abc", b"ab") && !same_bytes(b"", b"a"));
}

#[test]
fn every_frame_with_one_length_is_refused_at_any_other() {
    for (ty, len) in [
        (wire::HELLO, 65),
        (wire::WELCOME, 64),
        (wire::ACCEPT, 0),
        (wire::DECLINE, 0),
        (wire::WANT, 5),
        (wire::HASH, 36),
        (wire::DONE, 32),
        (wire::VERDICT, 1),
    ] {
        assert_eq!(wire::len_range(ty, MIN_PIECE), Some((len, len)), "type {ty}");
    }
    let rt = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
    rt.block_on(async {
        for len in 0..6u32 {
            let mut w = vec![wire::WANT];
            w.extend_from_slice(&len.to_be_bytes());
            w.extend(std::iter::repeat_n(0u8, len as usize));
            let r = wire::read_frame(&mut &w[..], &[wire::WANT], MIN_PIECE, None, None).await;
            assert_eq!(r.is_ok(), len == 5, "a request of {len} bytes");
        }
    });
}

// ---- the review, part B: what is measured and what takes long (`--ignored`) ----------------------------

#[tokio::test]
#[ignore = "takes 13 s"]
async fn a_sleeping_disk_that_gives_the_first_piece_twelve_seconds_late_still_works() {
    let (src, dst) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let size = 6 << 20;
    let o = sender(&file(src.path(), "sleepy.bin", size), &["127.0.0.1", "127.0.0.2"]).await;
    *super::send::DISK_SLEEP.lock().unwrap() = Some((Duration::from_secs(12), None));
    let started = Instant::now();
    let got = take(o.code(), dst.path(), vec![]).await;
    *super::send::DISK_SLEEP.lock().unwrap() = None;
    let got = got.unwrap();
    println!("sleeping disk: whole file after {:?}", started.elapsed());
    assert_eq!(std::fs::read(got.path).unwrap(), content(size));
}

fn working_set_mib() -> f64 {
    let out = std::process::Command::new("tasklist")
        .args(["/FI", &format!("PID eq {}", std::process::id()), "/FO", "CSV", "/NH"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let kib: String =
        text.trim().rsplit("\",\"").next().unwrap_or("").chars().filter(char::is_ascii_digit).collect();
    kib.parse::<f64>().unwrap_or(0.0) / 1024.0
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "measurement: run alone"]
async fn memory_of_the_sender_under_seven_receivers_that_read_nothing() {
    let src = tempfile::tempdir().unwrap();
    let o = sender(&file(src.path(), "a.bin", 200 << 20), &["127.0.0.1"]).await;
    let cfg = crypto::client_config().unwrap();
    let before = working_set_mib();
    let (first, token) = claimed(&o).await;
    let p = pair(o.code());
    let mut stuck = vec![first];
    for _ in 0..6 {
        stuck.push(dial(&p, o.code(), &cfg, Some(token)).await.ok().unwrap().0);
    }
    for c in &mut stuck {
        for i in 0..150u32 {
            if wire::write_frame(c, wire::WANT, &[&want(0, i % 200)]).await.is_err() {
                break;
            }
        }
    }
    let mut peak = before;
    for _ in 0..40 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        peak = peak.max(working_set_mib());
    }
    println!(
        "sender memory: {before:.0} MiB before, {peak:.0} MiB at most with 7 stuck receivers, held {} MiB",
        o.held() >> 20
    );
    assert!(peak - before < 100.0, "{:.0} MiB more", peak - before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "4 GiB on the disk, minutes"]
async fn a_file_over_4_gib_with_bigger_pieces_starts_ends_and_resumes() {
    use std::io::{Read, Seek, SeekFrom, Write};
    let (src, dst) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let size = (4u64 << 30) + (37 << 20) + 5;
    let p = src.path().join("big.bin");
    {
        let mut f = std::fs::File::create(&p).unwrap();
        f.set_len(size).unwrap();
        for at in [0, 3 << 30, size - 3000] {
            f.seek(SeekFrom::Start(at)).unwrap();
            f.write_all(&content(2000)).unwrap();
        }
    }
    let o = sender(&p, &["127.0.0.1"]).await;
    assert_eq!(o.offer().piece, 2 * MIN_PIECE, "pieces grow past 4 GiB");
    let (tx, rx) = tokio::sync::watch::channel(Progress::default());
    let mut opts = ReceiveOptions::new(dst.path().to_path_buf());
    opts.progress = Some(tx);
    let code = o.code().clone();
    let work = tokio::spawn(async move { receive(&code, opts, |_| async { Decision::Accept }).await });
    while rx.borrow().done < 1 << 30 {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    drop(o); // the sender goes away in the middle
    assert!(work.await.unwrap().is_err());
    let o2 = sender(&p, &["127.0.0.1"]).await;
    let got = take(o2.code(), dst.path(), vec![]).await.unwrap();
    assert!(o2.pieces_sent() < size - (512 << 20), "resume fetched {} bytes again", o2.pieces_sent());
    let (mut a, mut b) = (std::fs::File::open(&p).unwrap(), std::fs::File::open(&got.path).unwrap());
    assert_eq!(a.metadata().unwrap().len(), b.metadata().unwrap().len());
    let (mut x, mut y) = (vec![0u8; 8 << 20], vec![0u8; 8 << 20]);
    loop {
        let n = a.read(&mut x).unwrap();
        if n == 0 {
            break;
        }
        b.read_exact(&mut y[..n]).unwrap();
        assert!(x[..n] == y[..n], "the file differs");
    }
}

#[tokio::test]
async fn somebody_who_copied_the_name_from_the_air_but_does_not_know_the_secret_gets_nothing() {
    let src = tempfile::tempdir().unwrap();
    let o = sender(&file(src.path(), "a.bin", 3 << 20), &["127.0.0.1"]).await;
    let name = crypto::dns_name(&crypto::server_name(o.code().secret())).unwrap();
    let mut tls = tokio_rustls::TlsConnector::from(crypto::client_config().unwrap())
        .connect(name, TcpStream::connect(o.listening()[0]).await.unwrap())
        .await
        .unwrap();
    let zero = [0u8; 32];
    // The right shape, a proof made with another secret.
    let ex = crypto::exporter(tls.get_ref().1).unwrap();
    let proof = crypto::proof(crypto::Role::Receiver, &[9; 16], &zero, 0, &ex, &zero);
    wire::write_frame(&mut tls, wire::HELLO, &[&proof, &[0], &zero]).await.unwrap();
    let answer = wire::read_frame(&mut tls, &[wire::WELCOME], 0, None, Some(Duration::from_secs(3))).await;
    assert!(answer.is_err(), "the sender answered a proof made without the secret");
    assert_eq!(o.state(), State::Waiting, "a claim was made by somebody who does not know the secret");
}

#[tokio::test]
async fn a_third_connection_from_one_address_is_closed_at_once() {
    let src = tempfile::tempdir().unwrap();
    let o = sender(&file(src.path(), "a.bin", 100), &["127.0.0.1"]).await;
    let addr = o.listening()[0];
    let _a = from_address("127.0.0.7", addr).await.unwrap();
    let _b = from_address("127.0.0.7", addr).await.unwrap();
    let mut c = from_address("127.0.0.7", addr).await.unwrap();
    let mut byte = [0u8; 1];
    let r = tokio::time::timeout(Duration::from_secs(2), c.read(&mut byte)).await;
    assert!(matches!(r, Ok(Ok(0) | Err(_))), "the third connection was kept: {r:?}");
}

/// Each stage of the path of a piece on its own, on this PC: reading the file, hashing, TLS on one
/// connection over loopback, writing with the flush at the end, the check at the end. A hand over
/// can go no faster than its slowest stage.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "measurement: run alone, 1 GiB"]
async fn the_stages_of_a_hand_over_each_on_its_own() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    const PIECE: usize = 1 << 20;
    const GIB: usize = 1 << 30;
    let rate = |t: Instant| (GIB >> 20) as f64 / t.elapsed().as_secs_f64();
    let dir = tempfile::tempdir().unwrap();
    let path = file(dir.path(), "stage.bin", GIB);
    // Reading: pieces of 1 MiB at their offsets, as the sender does.
    let f = std::fs::File::open(&path).unwrap();
    let mut buf = vec![0u8; PIECE];
    let t = Instant::now();
    for i in 0..GIB / PIECE {
        read_exact_at(&f, &mut buf, (i * PIECE) as u64).unwrap();
    }
    println!("stage read:  {:.0} MiB/s (one thread, from the file cache)", rate(t));
    // Hashing: one thread.
    let t = Instant::now();
    let mut sink = 0u8;
    for _ in 0..GIB / PIECE {
        sink ^= blake3::hash(&buf).as_bytes()[0];
    }
    println!(
        "stage hash:  {:.0} MiB/s (one thread, blake3 of 1 MiB){}",
        rate(t),
        if sink == 255 { " " } else { "" }
    );
    // The cipher alone: both ends of one connection in memory, on this thread, no socket.
    {
        use std::io::{Read, Write};
        use tokio_rustls::rustls::{ClientConnection, Connection, ServerConnection};
        let mut c: Connection = ClientConnection::new(
            crypto::client_config().unwrap(),
            crypto::dns_name("confluo.hand.invalid").unwrap(),
        )
        .unwrap()
        .into();
        let mut sv: Connection = ServerConnection::new(crypto::server_config().unwrap()).unwrap().into();
        let mut wire = Vec::new();
        let mut got = vec![0u8; PIECE];
        let mut pump = |from: &mut Connection, to: &mut Connection| {
            wire.clear();
            while from.wants_write() {
                from.write_tls(&mut wire).unwrap();
            }
            let mut r = &wire[..];
            while !r.is_empty() {
                to.read_tls(&mut r).unwrap();
                to.process_new_packets().unwrap();
                while let Ok(n) = to.reader().read(&mut got) {
                    if n == 0 {
                        break;
                    }
                }
            }
        };
        while c.is_handshaking() || sv.is_handshaking() {
            pump(&mut c, &mut sv);
            pump(&mut sv, &mut c);
        }
        sv.writer().write_all(&[]).unwrap();
        let data = vec![7u8; PIECE];
        let t = Instant::now();
        for _ in 0..GIB / PIECE {
            let mut left = &data[..];
            while !left.is_empty() {
                let n = sv.writer().write(left).unwrap();
                left = &left[n..];
                pump(&mut sv, &mut c);
            }
        }
        println!("stage cipher: {:.0} MiB/s (encrypt and decrypt, one thread, no socket)", rate(t));
    }
    // TLS on one connection: frames of 1 MiB from one task to another.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let acceptor = TlsAcceptor::from(crypto::server_config().unwrap());
    let server = tokio::spawn(async move {
        let (s, _) = listener.accept().await.unwrap();
        let mut tls = acceptor.accept(s).await.unwrap();
        let data = vec![7u8; PIECE];
        for _ in 0..GIB / PIECE {
            tls.write_all(&data).await.unwrap();
        }
        tls.flush().await.unwrap();
        let mut end = [0u8; 1];
        let _ = tls.read(&mut end).await;
    });
    let name = crypto::dns_name("confluo.hand.invalid").unwrap();
    let s = TcpStream::connect(addr).await.unwrap();
    let mut tls =
        tokio_rustls::TlsConnector::from(crypto::client_config().unwrap()).connect(name, s).await.unwrap();
    let t = Instant::now();
    let mut chunk = vec![0u8; PIECE];
    for _ in 0..GIB / PIECE {
        tls.read_exact(&mut chunk).await.unwrap();
    }
    println!(
        "stage TLS:   {:.0} MiB/s (one connection, loopback, 1 MiB written and read at a time)",
        rate(t)
    );
    drop(tls);
    let _ = server.await;
    // Writing: the writer thread, then the flush at the end (what makes the file durable).
    {
        let out = dir.path().join("out.bin");
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .read(true)
            .open(&out)
            .unwrap();
        let w = crate::disk::DiskWriter::start(file, Default::default());
        let data = bytes::Bytes::from(vec![9u8; PIECE]);
        let t = Instant::now();
        for i in 0..GIB / PIECE {
            w.write((i * PIECE) as u64, data.clone()).await.unwrap();
        }
        let queued = t.elapsed();
        w.sync().await.unwrap();
        println!(
            "stage write: {:.0} MiB/s until the last piece is handed over, {:.0} MiB/s with the flush at the end ({:.0} ms of it after the last piece)",
            (GIB >> 20) as f64 / queued.as_secs_f64(),
            rate(t),
            (t.elapsed() - queued).as_secs_f64() * 1000.0
        );
        w.close().await;
    }
    // The check at the end: the hash over the piece hashes, and the whole file compared with the sender's.
    let t = Instant::now();
    let mut h = blake3::Hasher::new();
    for _ in 0..GIB / PIECE {
        h.update(&[1u8; 32]);
    }
    let _ = h.finalize();
    println!("stage check: {:.2} ms for {} pieces", t.elapsed().as_secs_f64() * 1000.0, GIB / PIECE);
}

/// Links of 5 and 0.5 MiB/s (10 to 1), one connection each: the end game keeps the fast link from
/// waiting for the slow one at the end, and the file is the same byte for byte, written once.
#[tokio::test]
async fn a_pair_of_links_of_ten_to_one_ends_without_the_fast_link_waiting() {
    let (src, dst) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let size = 11 << 20;
    let o = sender(&file(src.path(), "a.bin", size), &["127.0.0.1", "127.0.0.2"]).await;
    let d = Duration::from_millis(10);
    let a = Link::start(ip("127.0.0.11"), o.listening()[0], Some(5 << 20), d).await;
    let b = Link::start(ip("127.0.0.12"), o.listening()[1], Some(1 << 19), d).await;
    let code = o.code().with_addrs(vec![a.addr, b.addr]).unwrap();
    let mut opts = ReceiveOptions::new(dst.path().to_path_buf());
    opts.via = vec![Via::Source(ip("127.0.0.21"))];
    opts.lanes = 1;
    let started = Instant::now();
    let got = receive(&code, opts, |_| async { Decision::Accept }).await.unwrap();
    let took = started.elapsed();
    assert_eq!(std::fs::read(got.path).unwrap(), content(size));
    // 11 MiB at 5.5 MiB/s is 2 s. A slow lane that is left holding two pieces at the end brings the
    // last of them 4 s after it was asked; with the end game the fast link takes them over.
    eprintln!("10 to 1 pair: {took:?}");
    assert!(took < Duration::from_millis(3300), "{took:?}");
}
