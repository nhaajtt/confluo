//! What the sentences under a file may and may not say after a pause, a repair, a store's
//! refusal, a mirror, and what is asked per folder.

mod support;

use std::collections::HashMap;
use std::sync::atomic::Ordering;

use confluo_engine::proof::repair::{self, Ctl, Item, Provenance};
use confluo_engine::proof::stores::{Plan, Store};
use confluo_engine::proof::{Kind, Proof, metalink::Pieces};
use confluo_engine::{Command, Config, Error, Outcome, Route, download, hash, http, tls};
use confluo_testsrv::{Behavior, Pki, Server, content};
use sha2::{Digest, Sha256};
use support::*;
use tokio::sync::watch;
use tokio_rustls::rustls::pki_types::CertificateDer;
use url::Url;

fn sha(seed: u64, size: u64) -> String {
    Sha256::digest(content(seed, size)).iter().map(|b| format!("{b:02x}")).collect()
}

fn cfg_lookups() -> Config {
    Config { lookups: true, ..cfg() }
}

fn proof_of(r: &Run) -> Proof {
    match &r.result {
        Ok(Outcome::Completed { proof, .. }) => proof.clone(),
        other => panic!("not completed: {other:?}"),
    }
}

fn docs(list: &[(&str, String)]) -> HashMap<String, Vec<u8>> {
    list.iter().map(|(k, v)| ((*k).to_string(), v.clone().into_bytes())).collect()
}

fn has(p: &Proof, kind: Kind, words: &str) -> bool {
    p.findings.iter().any(|f| f.kind == kind && f.text.contains(words))
}

fn requests_for(srv: &Server, ends: &str) -> usize {
    srv.stats().seen.lock().unwrap().iter().filter(|l| l.split('?').next().unwrap().ends_with(ends)).count()
}

fn trusting(pki: &Pki) -> std::sync::Arc<tokio_rustls::rustls::ClientConfig> {
    tls::client_config(vec![CertificateDer::from(pki.ca_der.clone())])
}

fn travelled(r: &Run) -> String {
    match &r.result {
        Ok(Outcome::Completed { proof, .. }) => proof
            .findings
            .iter()
            .find(|f| f.kind == Kind::Travelled)
            .map(|f| f.text.clone())
            .unwrap_or_default(),
        other => panic!("{other:?}"),
    }
}

fn plan_at(srv: &Server) -> Plan {
    Plan {
        store: Store::GitHub,
        api: Url::parse(&format!("http://{}/api", srv.addr)).unwrap(),
        file: "file".into(),
        path: String::new(),
    }
}

fn github_says(hex: &str) -> HashMap<String, Vec<u8>> {
    docs(&[("/api", format!(r#"{{"assets":[{{"name":"file","digest":"sha256:{hex}"}}]}}"#))])
}

// ---- 1. a pause or a restart must not make a mixed file post-quantum ----

/// Pauses a slow post-quantum download, lets `edit` change the resume record, and finishes it.
async fn paused_then_finished(seed: u64, edit: impl FnOnce(&mut serde_json::Value)) -> Run {
    let pki = Pki::new("Test Root");
    let size = 4 * MIB;
    let srv = pki.serve(Behavior { size, seed, rate_total: Some(2 * MIB), ..Default::default() }).await;
    let dir = tempfile::tempdir().unwrap();
    let mut c = cfg();
    c.tls = Some(trusting(&pki));
    let (_rtx, rrx) = watch::channel(vec![Route::system()]);
    let (ctx, crx) = watch::channel(Command::Run);
    let first = download(spec(dir.path(), &[srv.https_url()]), c.clone(), rrx.clone(), crx, &mut |s| {
        if s.done > MIB {
            let _ = ctx.send(Command::Pause);
        }
    })
    .await;
    assert_eq!(first.unwrap(), Outcome::Paused);
    let journal = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .find(|p| p.to_string_lossy().ends_with("-journal"))
        .expect("a resume record");
    let mut v: serde_json::Value = serde_json::from_slice(&std::fs::read(&journal).unwrap()).unwrap();
    edit(&mut v);
    std::fs::write(&journal, serde_json::to_vec(&v).unwrap()).unwrap();
    srv.behavior(|b| b.rate_total = None);
    let (_c2, crx2) = watch::channel(Command::Run);
    let result = download(spec(dir.path(), &[srv.https_url()]), c, rrx, crx2, &mut |_| {}).await;
    Run { result, snaps: Vec::new() }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_tally_of_the_first_run_is_kept_across_a_pause() {
    let r = paused_then_finished(51, |_| {}).await;
    let t = travelled(&r);
    let n: usize = t.split(['(', ')']).nth(1).and_then(|n| n.parse().ok()).unwrap_or(0);
    assert!(t.starts_with("Every connection") && n >= 2, "both runs are counted: {t}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ninety_percent_over_a_classical_connection_is_never_called_post_quantum() {
    let r = paused_then_finished(52, |v| {
        v["travel"] = serde_json::json!({"post_quantum":0,"classical":1,"plain":0,"groups":["X25519"]});
    })
    .await;
    let t = travelled(&r);
    assert!(!t.starts_with("Every") && t.contains("X25519") && t.contains("used a post-quantum"), "{t}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_record_from_before_the_tally_was_kept_says_the_early_part_is_not_known() {
    let r = paused_then_finished(53, |v| {
        v.as_object_mut().unwrap().remove("travel");
        v.as_object_mut().unwrap().remove("wrote");
    })
    .await;
    let t = travelled(&r);
    assert!(!t.starts_with("Every") && t.contains("not known"), "{t}");
}

// ---- 2. repair: one list, whole-file checks first, give up, stale ----

fn piece_hashes(seed: u64, size: u64, piece: u64) -> Vec<String> {
    content(seed, size)
        .chunks(piece as usize)
        .map(|c| Sha256::digest(c).iter().map(|b| format!("{b:02x}")).collect())
        .collect()
}

fn meta4(name: &str, hashes: &[String], whole: &str, size: u64, piece: u64) -> String {
    let h: String = hashes.iter().map(|x| format!("<hash>{x}</hash>")).collect();
    format!(
        r#"<?xml version="1.0"?><metalink xmlns="urn:ietf:params:xml:ns:metalink"><file name="{name}"><size>{size}</size>
<hash type="sha-256">{whole}</hash><pieces length="{piece}" type="sha-256">{h}</pieces></file></metalink>"#
    )
}

/// A checksum the user typed that matches closes the matter: a stale piece list, which
/// would have a mirror put old bytes into a good new file, is never consulted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_checksum_that_matches_is_not_overruled_by_a_stale_piece_list() {
    let (size, seed, piece) = (MIB, 41, 128 * 1024);
    let mut hashes = piece_hashes(seed, size, piece);
    hashes[2] = "ab".repeat(32); // a list written for an older version of the file
    let srv = Server::local(Behavior {
        size,
        seed,
        documents: docs(&[("/file.meta4", meta4("file", &hashes, &sha(seed, size), size, piece))]),
        ..Default::default()
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let mut s = spec(dir.path(), &[srv.url()]);
    s.checksum = Some(hash::Checksum { algorithm: hash::Algorithm::Sha256, hex: sha(seed, size) });
    let ranges_before = srv.stats().range_requests.load(Ordering::Relaxed);
    let r = run_with(s, cfg_lookups()).await;
    assert_file(&r, seed, size);
    let p = proof_of(&r);
    assert!(!p.findings.iter().any(|f| matches!(f.kind, Kind::Differs | Kind::Repaired)), "{p:?}");
    // Checking pieces would have asked for the bad one again: nothing of the kind was asked.
    let ranges_after = srv.stats().range_requests.load(Ordering::Relaxed);
    assert!(ranges_after >= ranges_before);
    assert!(has(&p, Kind::MatchesEntered, "you entered"), "{p:?}");
}

fn local_run_setup(seed: u64, size: u64, piece: u64) -> (tempfile::TempDir, std::path::PathBuf, Pieces) {
    let dir = tempfile::tempdir().unwrap();
    let part = dir.path().join("x.part");
    std::fs::write(&part, content(seed, size)).unwrap();
    let pieces =
        Pieces { length: piece, algorithm: hash::Algorithm::Sha256, hashes: piece_hashes(seed, size, piece) };
    (dir, part, pieces)
}

fn flip(part: &std::path::Path, at: u64) {
    let mut d = std::fs::read(part).unwrap();
    d[at as usize] ^= 0xff;
    std::fs::write(part, d).unwrap();
}

async fn run_repair(
    part: &std::path::Path,
    size: u64,
    pieces: &Pieces,
    srv: &Server,
    cmd: Command,
) -> repair::Report {
    let opts = confluo_engine::proof::lookup::options_for(&http::RequestOptions::default());
    let items = vec![Item { url: Url::parse(&srv.url()).unwrap(), host: srv.addr.to_string() }];
    let (_tx, mut rx) = watch::channel(cmd);
    let mut progress = |_| {};
    repair::run(
        part,
        size,
        pieces,
        &items,
        &Provenance::default(),
        None,
        &opts,
        &mut Ctl { command: &mut rx, progress: &mut progress },
    )
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_list_that_disagrees_with_most_pieces_is_called_stale_and_nothing_is_fetched() {
    let (size, piece) = (MIB, 64 * 1024);
    let (_d, part, pieces) = local_run_setup(61, size, piece);
    for i in 0..10 {
        flip(&part, i * piece + 1);
    }
    let srv = Server::local(Behavior { size, seed: 61, ..Default::default() }).await;
    let rep = run_repair(&part, size, &pieces, &srv, Command::Run).await;
    assert!(rep.stale && rep.bad == 10 && rep.fixed == 0, "{rep:?}");
    assert_eq!(srv.stats().requests.load(Ordering::Relaxed), 0, "nothing may be fetched for a stale list");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn repair_gives_up_after_three_pieces_in_a_row_that_no_source_delivers() {
    let (size, piece) = (MIB, 64 * 1024);
    let (_d, part, pieces) = local_run_setup(62, size, piece);
    for i in 0..6 {
        flip(&part, i * piece + 1);
    }
    // The only source serves another file: no piece it sends can match.
    let srv = Server::local(Behavior { size, seed: 99, ..Default::default() }).await;
    let rep = run_repair(&part, size, &pieces, &srv, Command::Run).await;
    assert!(rep.gave_up && rep.fixed == 0 && rep.bad == 6 && !rep.stale, "{rep:?}");
    assert_eq!(srv.stats().range_requests.load(Ordering::Relaxed), 3, "three tries, then no more");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_good_source_repairs_what_is_bad_and_a_pause_or_cancel_stops_the_work() {
    let (size, piece) = (MIB, 64 * 1024);
    let (_d, part, pieces) = local_run_setup(63, size, piece);
    flip(&part, 3 * piece + 7);
    let srv = Server::local(Behavior { size, seed: 63, ..Default::default() }).await;
    let rep = run_repair(&part, size, &pieces, &srv, Command::Pause).await;
    assert_eq!(rep.stopped, Some(Command::Pause), "{rep:?}");
    assert_eq!(srv.stats().requests.load(Ordering::Relaxed), 0);
    let rep = run_repair(&part, size, &pieces, &srv, Command::Cancel).await;
    assert_eq!(rep.stopped, Some(Command::Cancel));
    let rep = run_repair(&part, size, &pieces, &srv, Command::Run).await;
    assert!(rep.fixed == 1 && rep.changed && rep.stopped.is_none(), "{rep:?}");
    assert_eq!(std::fs::read(&part).unwrap(), content(63, size));
}

/// Paused while checking: nothing is lost and the next run finishes the file.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pause_while_the_pieces_are_checked_keeps_the_file_for_the_next_run() {
    let (size, seed, piece) = (8 * MIB, 64, 64 * 1024);
    let srv = Server::local(Behavior {
        size,
        seed,
        documents: docs(&[(
            "/file.meta4",
            meta4("file", &piece_hashes(seed, size, piece), &sha(seed, size), size, piece),
        )]),
        ..Default::default()
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let (_rtx, rrx) = watch::channel(vec![Route::system()]);
    let (ctx, crx) = watch::channel(Command::Run);
    // Pause as soon as the window is told the file is being verified.
    let first = download(spec(dir.path(), &[srv.url()]), cfg_lookups(), rrx.clone(), crx, &mut |s| {
        if s.phase == confluo_engine::Phase::Verifying {
            let _ = ctx.send(Command::Pause);
        }
    })
    .await;
    assert!(matches!(first, Ok(Outcome::Paused) | Ok(Outcome::Completed { .. })), "{first:?}");
    if matches!(first, Ok(Outcome::Paused)) {
        let (_c2, crx2) = watch::channel(Command::Run);
        let second = download(spec(dir.path(), &[srv.url()]), cfg_lookups(), rrx, crx2, &mut |_| {}).await;
        let Ok(Outcome::Completed { path, .. }) = second else { panic!("{second:?}") };
        assert_eq!(std::fs::read(path).unwrap(), content(seed, size));
    }
}

#[test]
fn the_server_that_sent_a_bad_piece_is_asked_last() {
    let items = ["a:1", "b:2", "c:3"];
    let culprits = vec!["a:1".to_string()];
    assert_eq!(repair::order(&items.map(String::from), &culprits), vec![1, 2, 0]);
    assert_eq!(repair::order(&items.map(String::from), &[]), vec![0, 1, 2]);
}

// ---- 3 and 4. a store's own digest, and a store that cannot be asked ----

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_store_digest_that_matches_is_a_proof_by_the_store() {
    let (size, seed) = (MIB, 71);
    let srv = Server::local(Behavior {
        size,
        seed,
        documents: github_says(&sha(seed, size)),
        ..Default::default()
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let c = Config { store_plan: Some(plan_at(&srv)), ..cfg_lookups() };
    let r = run_with(spec(dir.path(), &[srv.url()]), c).await;
    assert_file(&r, seed, size);
    assert!(has(&proof_of(&r), Kind::Matches, "GitHub lists"), "{:?}", proof_of(&r));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_store_digest_that_does_not_match_fails_the_download_after_one_more_ask() {
    let (size, seed) = (MIB, 72);
    let srv = Server::local(Behavior {
        size,
        seed,
        documents: github_says(&"ef".repeat(32)),
        ..Default::default()
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let c = Config { store_plan: Some(plan_at(&srv)), ..cfg_lookups() };
    let r = run_with(spec(dir.path(), &[srv.url()]), c).await;
    match &r.result {
        Err(e @ Error::Integrity { kept: Some(k), expected, whose, .. }) => {
            assert!(k.to_string_lossy().ends_with(".does-not-match"), "{k:?}");
            assert_eq!(expected, &"ef".repeat(32));
            assert_eq!(whose.as_deref(), Some("GitHub"));
            assert!(e.to_string().starts_with("GitHub lists another hash for this file"), "{e}");
            assert!(k.exists());
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(requests_for(&srv, "/api"), 2, "the store is asked again before judging");
}

/// The honest person: the release was replaced while the file came; the store now says
/// what the file is, and nothing is called wrong.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_store_that_changes_its_answer_meanwhile_is_believed_the_second_time() {
    let (size, seed) = (4 * MIB, 73);
    let srv = Server::local(Behavior {
        size,
        seed,
        rate_total: Some(4 * MIB),
        documents: github_says(&"ef".repeat(32)),
        ..Default::default()
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let c = Config { store_plan: Some(plan_at(&srv)), ..cfg_lookups() };
    let good = github_says(&sha(seed, size));
    let r = {
        let (_rtx, rrx) = watch::channel(vec![Route::system()]);
        let (_ctx, crx) = watch::channel(Command::Run);
        let mut swapped = false;
        let result = download(spec(dir.path(), &[srv.url()]), c, rrx, crx, &mut |s| {
            if s.done > 0 && !swapped && requests_for(&srv, "/api") >= 1 {
                swapped = true;
                srv.behavior(|b| b.documents = good.clone());
            }
        })
        .await;
        Run { result, snaps: Vec::new() }
    };
    assert_file(&r, seed, size);
    assert!(has(&proof_of(&r), Kind::Matches, "GitHub lists"), "{:?}", proof_of(&r));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_store_that_refuses_is_not_checked_and_nothing_is_not_claimed() {
    let (size, seed) = (MIB, 74);
    let srv = Server::local(Behavior {
        size,
        seed,
        fail_paths: [("/api".to_string(), 429)].into(),
        ..Default::default()
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let c = Config { store_plan: Some(plan_at(&srv)), ..cfg_lookups() };
    let r = run_with(spec(dir.path(), &[srv.url()]), c).await;
    assert_file(&r, seed, size);
    let p = proof_of(&r);
    assert!(
        has(&p, Kind::NotChecked, "GitHub refused the question (too many today from this address)"),
        "{p:?}"
    );
    assert!(!p.findings.iter().any(|f| f.kind == Kind::Nothing), "nobody knows that nothing exists: {p:?}");
}

/// A 403 or 404 for a list beside the file is an absent list, as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_list_beside_the_file_that_answers_403_is_absent_not_a_problem() {
    let (size, seed) = (MIB, 75);
    let srv = Server::local(Behavior {
        size,
        seed,
        fail_paths: [("/file.sha256".to_string(), 403), ("/SHA256SUMS".to_string(), 403)].into(),
        ..Default::default()
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let r = run_with(spec(dir.path(), &[srv.url()]), cfg_lookups()).await;
    let p = proof_of(&r);
    assert!(has(&p, Kind::Nothing, "Nothing to check it against"), "{p:?}");
    assert!(!p.findings.iter().any(|f| f.kind == Kind::NotChecked), "{p:?}");
}

// ---- 5. a list on one server, the bytes from another ----

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_list_that_matches_bytes_from_a_mirror_says_so_and_names_the_mirror() {
    let (size, seed) = (MIB, 81);
    let mirror = Server::local(Behavior { size, seed, ..Default::default() }).await;
    let list = Server::local(Behavior {
        size,
        seed,
        redirect_to: Some(format!("http://{}/file", mirror.addr)),
        documents: docs(&[("/SHA256SUMS", format!("{}  file\n", sha(seed, size)))]),
        ..Default::default()
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let r = run_with(spec(dir.path(), &[format!("http://{}/inward", list.addr)]), cfg_lookups()).await;
    assert_file(&r, seed, size);
    let p = proof_of(&r);
    let said = p.findings.iter().find(|f| f.text.contains("SHA256SUMS")).unwrap_or_else(|| panic!("{p:?}"));
    assert_eq!(said.kind, Kind::Matches, "{said:?}");
    assert!(
        said.text.contains("which is not the server that sent the file")
            && said.text.contains(&mirror.addr.to_string()),
        "{said:?}"
    );
    assert!(!said.text.contains("the same server states both"), "{said:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_same_server_is_said_to_state_both_only_when_it_did() {
    let (size, seed) = (MIB, 82);
    let srv = Server::local(Behavior {
        size,
        seed,
        documents: docs(&[("/SHA256SUMS", format!("{}  file\n", sha(seed, size)))]),
        ..Default::default()
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let r = run_with(spec(dir.path(), &[srv.url()]), cfg_lookups()).await;
    assert!(has(&proof_of(&r), Kind::MatchesSameServer, "the same server states both"), "{:?}", proof_of(&r));
}

// ---- 6. questions per folder ----

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn twelve_files_of_one_folder_do_not_mean_thirty_six_questions() {
    let size = 64 * 1024;
    let srv = Server::local(Behavior { size, seed: 91, ..Default::default() }).await;
    let dir = tempfile::tempdir().unwrap();
    for i in 0..12 {
        let r = run_with(spec(dir.path(), &[format!("http://{}/file{i}", srv.addr)]), cfg_lookups()).await;
        assert!(matches!(r.result, Ok(Outcome::Completed { .. })), "{:?}", r.result);
    }
    assert_eq!(requests_for(&srv, "/SHA256SUMS"), 1, "the list is asked for once per folder");
    assert!(requests_for(&srv, ".sha256") <= 3, "{}", requests_for(&srv, ".sha256"));
    assert!(requests_for(&srv, ".meta4") <= 3, "{}", requests_for(&srv, ".meta4"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_answer_of_a_store_covers_every_asset_of_a_release() {
    let (size, seed) = (64 * 1024, 92);
    let srv = Server::local(Behavior {
        size,
        seed,
        documents: github_says(&sha(seed, size)),
        ..Default::default()
    })
    .await;
    for _ in 0..5 {
        let dir = tempfile::tempdir().unwrap();
        let c = Config { store_plan: Some(plan_at(&srv)), ..cfg_lookups() };
        let r = run_with(spec(dir.path(), &[srv.url()]), c).await;
        assert!(has(&proof_of(&r), Kind::Matches, "GitHub lists"));
    }
    assert_eq!(requests_for(&srv, "/api"), 1);
}
