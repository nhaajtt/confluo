//! Each network speaks for itself: names asked of a network's own server, and every case where
//! the system resolver answers instead. The servers here are made up, on this computer.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use confluo_engine::dns::policy::Policy;
use confluo_engine::dns::{Resolved, Resolver, Via};
use confluo_net::BindSpec;
use tokio::net::UdpSocket;

const PUBLIC: Ipv4Addr = Ipv4Addr::new(203, 0, 113, 7);
const SYSTEM_SAYS: Ipv4Addr = Ipv4Addr::new(198, 51, 100, 9);

fn bind() -> BindSpec {
    BindSpec { index: 7, name: "test0".into(), v4: Some(Ipv4Addr::LOCALHOST), v6: None }
}

#[derive(Clone, Copy, Debug)]
enum Mode {
    Good,
    GoodWithV6,
    Silent,
    ServFail,
    Refused,
    NxDomain,
    NoData,
    Truncated,
    WrongId,
    Garbage,
    OtherQuestion,
    Inward,
    Slow,
    Flood,
    Https,
}

struct Fake {
    addr: SocketAddr,
    asked: Arc<AtomicUsize>,
    names: Arc<Mutex<Vec<String>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn question_end(q: &[u8]) -> usize {
    let mut i = 12;
    while q[i] != 0 {
        i += 1 + q[i] as usize;
    }
    i + 5
}

fn name_of(q: &[u8]) -> String {
    let mut i = 12;
    let mut parts = Vec::new();
    while q[i] != 0 {
        parts.push(String::from_utf8_lossy(&q[i + 1..i + 1 + q[i] as usize]).into_owned());
        i += 1 + q[i] as usize;
    }
    parts.join(".")
}

fn record(owner: &[u8], rtype: u16, rdata: &[u8]) -> Vec<u8> {
    let mut r = owner.to_vec();
    r.extend_from_slice(&rtype.to_be_bytes());
    r.extend_from_slice(&[0, 1, 0, 0, 0, 60]);
    r.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
    r.extend_from_slice(rdata);
    r
}

fn reply(q: &[u8], rcode: u8, flags2: u8, records: &[Vec<u8>]) -> Vec<u8> {
    let end = question_end(q);
    let mut m = q[..end].to_vec();
    m[2] = 0x81 | flags2;
    m[3] = 0x80 | rcode;
    m[6..8].copy_from_slice(&(records.len() as u16).to_be_bytes());
    m[10..12].copy_from_slice(&[0, 0]);
    for r in records {
        m.extend_from_slice(r);
    }
    m
}

async fn fake(mode: Mode) -> Fake {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = socket.local_addr().unwrap();
    let asked = Arc::new(AtomicUsize::new(0));
    let names = Arc::new(Mutex::new(Vec::new()));
    let (a2, n2) = (asked.clone(), names.clone());
    let task = tokio::spawn(async move {
        let mut buf = [0u8; 1500];
        loop {
            let Ok((n, from)) = socket.recv_from(&mut buf).await else { return };
            let q = buf[..n].to_vec();
            a2.fetch_add(1, Ordering::SeqCst);
            n2.lock().unwrap().push(name_of(&q));
            let qtype = u16::from_be_bytes([q[question_end(&q) - 4], q[question_end(&q) - 3]]);
            let owner = &q[12..question_end(&q) - 4];
            let a = |ip: Ipv4Addr| record(owner, 1, &ip.octets());
            let out: Option<Vec<u8>> = match (mode, qtype) {
                (Mode::Silent, _) => None,
                (Mode::ServFail, _) => Some(reply(&q, 2, 0, &[])),
                (Mode::Refused, _) => Some(reply(&q, 5, 0, &[])),
                (Mode::NxDomain, _) => Some(reply(&q, 3, 0, &[])),
                (Mode::NoData, _) => Some(reply(&q, 0, 0, &[])),
                (Mode::Truncated, _) => Some(reply(&q, 0, 2, &[a(PUBLIC)])),
                (Mode::WrongId, _) => {
                    let mut m = reply(&q, 0, 0, &[a(PUBLIC)]);
                    m[0] ^= 0xff;
                    Some(m)
                }
                (Mode::Garbage, _) => Some(vec![0xde, 0xad, 0xbe, 0xef, 1, 2, 3]),
                (Mode::OtherQuestion, _) => {
                    // An answer with our id, for another name.
                    let other = crate_query("other.example.test", qtype, u16::from_be_bytes([q[0], q[1]]));
                    Some(reply(&other, 0, 0, &[a(PUBLIC)]))
                }
                (Mode::Inward, 1) => Some(reply(&q, 0, 0, &[a(Ipv4Addr::new(192, 168, 0, 1))])),
                (Mode::Slow, 1) => {
                    tokio::time::sleep(Duration::from_secs(3)).await;
                    Some(reply(&q, 0, 0, &[a(PUBLIC)]))
                }
                (Mode::Flood, 1) => Some(reply(
                    &q,
                    0,
                    0,
                    &(0..200).map(|i| a(Ipv4Addr::new(203, 0, 113, i as u8))).collect::<Vec<_>>(),
                )),
                (Mode::Https, 65) => {
                    let mut rd = vec![0, 1, 0]; // priority 1, target "."
                    rd.extend_from_slice(&[0, 5, 0, 6, 0, 4, 1, 2, 3, 4]); // ech: a list of 4 bytes
                    Some(reply(&q, 0, 0, &[record(owner, 65, &rd)]))
                }
                (Mode::GoodWithV6, 28) => Some(reply(
                    &q,
                    0,
                    0,
                    &[record(owner, 28, &std::net::Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 7).octets())],
                )),
                (Mode::Good | Mode::GoodWithV6 | Mode::Https, 1) => Some(reply(&q, 0, 0, &[a(PUBLIC)])),
                // A question the mode has no answer for (AAAA, HTTPS): nothing there.
                _ => Some(reply(&q, 0, 0, &[])),
            };
            if let Some(m) = out {
                let _ = socket.send_to(&m, from).await;
            }
        }
    });
    Fake { addr, asked, names, task }
}

fn crate_query(name: &str, qtype: u16, id: u16) -> Vec<u8> {
    confluo_engine::dns::wire::query(name, qtype, id).unwrap().bytes
}

fn resolver(f: &Fake, hosts: &str) -> Arc<Resolver> {
    Resolver::new(true)
        .with_servers(vec![f.addr], Policy::from_parts(hosts, &[], &[], false))
        .with_system(Arc::new(|_, port| Ok(vec![SocketAddr::new(IpAddr::V4(SYSTEM_SAYS), port)])))
}

async fn ask(r: &Resolver, name: &str, local: bool, ech: bool) -> (Resolved, Duration) {
    let t = Instant::now();
    let got = r.resolve(Some(&bind()), name, 443, local, ech).await.expect("a name always resolves here");
    (got, t.elapsed())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_name_is_asked_of_the_networks_own_server_and_remembered() {
    let f = fake(Mode::GoodWithV6).await;
    let r = resolver(&f, "");
    let (got, took) = ask(&r, "Files.Example.test", false, false).await;
    assert_eq!(got.via, Via::Network);
    assert!(got.addrs.contains(&SocketAddr::new(IpAddr::V4(PUBLIC), 443)), "{got:?}");
    assert!(got.addrs.iter().any(|a| a.is_ipv6()), "both families are asked: {got:?}");
    assert!(took < Duration::from_millis(140), "{took:?}");
    let asked = f.asked.load(Ordering::SeqCst);
    assert_eq!(asked, 2);
    assert!(f.names.lock().unwrap().iter().all(|n| n == "files.example.test"));
    let (again, _) = ask(&r, "files.example.test", false, false).await;
    assert_eq!(again.via, Via::Network);
    assert_eq!(f.asked.load(Ordering::SeqCst), asked, "the second time came from the memory");
    assert_eq!(r.counts.system.load(Ordering::SeqCst), 0, "the system was not asked at all");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_https_record_brings_its_ech_keys_only_when_asked_for() {
    let f = fake(Mode::Https).await;
    let r = resolver(&f, "");
    let (plain, _) = ask(&r, "ech.example.test", false, false).await;
    assert!(plain.ech.is_none());
    let (with, _) = ask(&r, "ech.example.test", false, true).await;
    assert_eq!(with.ech.as_deref(), Some(&[0u8, 4, 1, 2, 3, 4][..]));
    assert_eq!(with.via, Via::Network);
}

/// Every doubt goes to the system, and soon: the made-up server misbehaves in each way and the
/// answer is the system's, within the bound.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_doubt_falls_back_to_the_system_within_the_bound() {
    let quick = [
        Mode::ServFail,
        Mode::Refused,
        Mode::NxDomain,
        Mode::NoData,
        Mode::Truncated,
        Mode::Garbage,
        Mode::Inward,
        Mode::Flood,
    ];
    for mode in quick {
        let f = fake(mode).await;
        let r = resolver(&f, "");
        let (got, took) = ask(&r, "files.example.test", false, false).await;
        assert!(matches!(got.via, Via::System(_)), "{mode:?}: {got:?}");
        assert_eq!(got.addrs, vec![SocketAddr::new(IpAddr::V4(SYSTEM_SAYS), 443)], "{mode:?}");
        assert!(took < Duration::from_millis(400), "{mode:?}: {took:?}");
        assert_eq!(r.counts.system.load(Ordering::SeqCst), 1, "{mode:?}");
    }
    // A server that says nothing, one that answers for another id and one for another question:
    // the system is asked after the short wait, and the answer is the system's.
    for mode in [Mode::Silent, Mode::WrongId, Mode::OtherQuestion, Mode::Slow] {
        let f = fake(mode).await;
        let r = resolver(&f, "");
        let (got, took) = ask(&r, "files.example.test", false, false).await;
        assert!(matches!(got.via, Via::System(_)), "{mode:?}: {got:?}");
        assert!(
            took >= Duration::from_millis(100) && took < Duration::from_millis(500),
            "{mode:?}: {took:?}"
        );
    }
}

/// A network whose server answers a public name with a private address (a captive page, a company
/// that rewrites names, a poisoned answer): the answer is not followed by this resolver; the link
/// that started inside the network may still have it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_private_answer_for_a_public_name_is_not_followed_unless_the_link_started_inside() {
    let f = fake(Mode::Inward).await;
    let r = resolver(&f, "");
    let (got, _) = ask(&r, "files.example.test", false, false).await;
    assert!(matches!(got.via, Via::System(_)));
    let (local, _) = ask(&r, "files2.example.test", true, false).await;
    assert_eq!(local.via, Via::Network);
    assert_eq!(local.addrs[0].ip(), IpAddr::V4(Ipv4Addr::new(192, 168, 0, 1)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn names_the_system_answers_from_other_sources_never_leave_for_the_networks_server() {
    let f = fake(Mode::Good).await;
    let policy = Policy::from_parts(
        "10.1.1.1 build.example.test\n",
        &["corp.example".to_string()],
        &[".contoso.test".to_string()],
        false,
    );
    let r = Resolver::new(true)
        .with_servers(vec![f.addr], policy)
        .with_system(Arc::new(|_, port| Ok(vec![SocketAddr::new(IpAddr::V4(SYSTEM_SAYS), port)])));
    for name in [
        "build.example.test",
        "printer.local",
        "nas",
        "router.lan",
        "wiki.corp.example",
        "app.contoso.test",
        "localhost",
        "1.2.3.4",
        "x.in-addr.arpa",
    ] {
        let (got, _) = ask(&r, name, false, false).await;
        assert!(matches!(got.via, Via::System(_)), "{name}: {got:?}");
    }
    assert_eq!(
        f.asked.load(Ordering::SeqCst),
        0,
        "a name that is the system's own went to the network: {:?}",
        f.names.lock().unwrap()
    );
    // A policy that could not be read for certain leaves everything to the system.
    let unsure = Resolver::new(true)
        .with_servers(vec![f.addr], Policy::from_parts("", &[], &[], true))
        .with_system(Arc::new(|_, port| Ok(vec![SocketAddr::new(IpAddr::V4(SYSTEM_SAYS), port)])));
    let (got, _) = ask(&unsure, "files.example.test", false, false).await;
    assert!(matches!(got.via, Via::System(_)));
    assert_eq!(f.asked.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_off_switch_and_the_system_route_mean_exactly_the_system() {
    let f = fake(Mode::Good).await;
    let r = resolver(&f, "");
    r.set_on(false);
    let (got, _) = ask(&r, "files.example.test", false, false).await;
    assert!(matches!(got.via, Via::System(_)));
    r.set_on(true);
    // No network chosen (the system's own route): the system.
    let got = r.resolve(None, "files.example.test", 443, false, false).await.unwrap();
    assert!(matches!(got.via, Via::System(_)));
    assert_eq!(f.asked.load(Ordering::SeqCst), 0);
}

/// A server that is down is asked once, then left alone for a while: names after the first do not
/// each wait for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_server_that_failed_is_left_alone_for_a_while() {
    let f = fake(Mode::Silent).await;
    let r = resolver(&f, "");
    let (_, first) = ask(&r, "a.example.test", false, false).await;
    assert!(first >= Duration::from_millis(100));
    let asked = f.asked.load(Ordering::SeqCst);
    let (second, took) = ask(&r, "b.example.test", false, false).await;
    assert!(matches!(second.via, Via::System(_)));
    assert!(took < Duration::from_millis(50), "{took:?}");
    assert_eq!(f.asked.load(Ordering::SeqCst), asked);
}

/// When the system answers first, its answer is used and nothing waits for the slow server.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_slow_network_server_never_holds_the_system_back() {
    let f = fake(Mode::Slow).await;
    let r = resolver(&f, "");
    let (got, took) = ask(&r, "files.example.test", false, false).await;
    assert!(matches!(got.via, Via::System(_)), "{got:?}");
    assert!(took < Duration::from_millis(400), "{took:?}");
}
