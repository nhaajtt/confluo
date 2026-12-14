//! Each network speaks for itself: names asked through the network a connection leaves through,
//! and every case where the system resolver answers instead. Windows' own question is replaced
//! by a made-up one that answers per interface; the last test asks Windows for real.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use confluo_engine::dns::os::{ech_list, https_rdata, https_record};
use confluo_engine::dns::{Found, Reject, Resolved, Resolver, SEVERAL, TYPE_A, TYPE_AAAA, TYPE_HTTPS, Via};
use confluo_net::BindSpec;

const SYSTEM_SAYS: Ipv4Addr = Ipv4Addr::new(198, 51, 100, 9);

fn bind(index: u32) -> BindSpec {
    BindSpec { index, name: format!("net{index}"), v4: Some(Ipv4Addr::LOCALHOST), v6: None }
}

/// A made-up network world: what each interface answers, and what was asked.
#[derive(Clone)]
struct World {
    asked: Arc<Mutex<Vec<(u32, String, u16)>>>,
    count: Arc<AtomicUsize>,
}

fn world(
    answer: impl Fn(u32, &str, u16) -> Result<Found, Reject> + Send + Sync + 'static,
) -> (Arc<Resolver>, World) {
    let w = World { asked: Arc::default(), count: Arc::default() };
    let w2 = w.clone();
    let r = Resolver::new(true)
        .with_asker(Arc::new(move |i, n, t| {
            w2.count.fetch_add(1, Ordering::SeqCst);
            w2.asked.lock().unwrap().push((i, n.to_owned(), t));
            answer(i, n, t)
        }))
        .with_system(Arc::new(|_, port| Ok(vec![SocketAddr::new(IpAddr::V4(SYSTEM_SAYS), port)])));
    (r, w)
}

fn one(ip: [u8; 4]) -> Found {
    Found { addrs: vec![IpAddr::V4(Ipv4Addr::from(ip))], ech: None }
}

async fn ask(r: &Resolver, index: u32, name: &str, local: bool, ech: bool) -> (Resolved, Duration) {
    let t = Instant::now();
    let got =
        r.resolve(Some(&bind(index)), name, 443, local, ech).await.expect("a name always resolves here");
    (got, t.elapsed())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_networks_get_each_their_own_answer() {
    let (r, w) =
        world(|i, _, t| if t == TYPE_A { Ok(one([203, 0, 113, i as u8])) } else { Err(Reject::Empty) });
    r.set_networks_in_use(2);
    let (a, _) = ask(&r, 7, "Files.Example.test", false, false).await;
    let (b, _) = ask(&r, 9, "files.example.test", false, false).await;
    assert_eq!((a.via, b.via), (Via::Network, Via::Network));
    assert_eq!(a.addrs, vec![SocketAddr::new(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 7)), 443)]);
    assert_eq!(b.addrs, vec![SocketAddr::new(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 9)), 443)]);
    let asked = w.asked.lock().unwrap().clone();
    assert!(asked.iter().all(|(_, n, _)| n == "files.example.test"));
    assert!(
        asked.iter().any(|(i, _, t)| (*i, *t) == (7, TYPE_AAAA)) && asked.iter().any(|(i, _, _)| *i == 9)
    );
    assert_eq!(r.counts.system.load(Ordering::SeqCst), 0, "the system was not asked at all");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn with_one_network_nothing_is_asked_of_windows() {
    let (r, w) = world(|_, _, _| Ok(one([203, 0, 113, 7])));
    let (got, _) = ask(&r, 7, "files.example.test", false, false).await;
    assert_eq!(got.via, Via::System("one network in use"));
    assert_eq!(got.addrs, vec![SocketAddr::new(IpAddr::V4(SYSTEM_SAYS), 443)]);
    assert_eq!(w.count.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_https_record_is_asked_alone_when_one_network_is_in_use() {
    let (r, w) = world(|_, _, t| {
        if t == TYPE_HTTPS {
            Ok(Found { addrs: vec![], ech: Some(vec![0, 2, 9, 9]) })
        } else {
            Err(Reject::Failed)
        }
    });
    let (plain, _) = ask(&r, 7, "ech.example.test", false, false).await;
    assert!(plain.ech.is_none());
    let (got, _) = ask(&r, 7, "ech.example.test", false, true).await;
    assert_eq!(got.ech.as_deref(), Some(&[0u8, 2, 9, 9][..]));
    assert_eq!(got.addrs, vec![SocketAddr::new(IpAddr::V4(SYSTEM_SAYS), 443)], "addresses stay the system's");
    let asked = w.asked.lock().unwrap().clone();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].2, TYPE_HTTPS);
    // With two networks the HTTPS record comes with the addresses, through the same network.
    r.set_networks_in_use(2);
    let (both, _) = ask(&r, 9, "ech.example.test", false, true).await;
    assert!(both.ech.is_some() || both.via != Via::Network, "{both:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_doubt_falls_back_to_the_system() {
    for (why, mk) in [
        ("failed", Reject::Failed),
        ("silent", Reject::NotAnswered),
        ("no such name", Reject::NoSuchName),
        ("empty", Reject::Empty),
    ] {
        let (r, _) = world(move |_, _, _| Err(mk));
        r.set_networks_in_use(2);
        let (got, took) = ask(&r, 7, "files.example.test", false, false).await;
        assert!(matches!(got.via, Via::System(_)), "{why}: {got:?}");
        assert_eq!(got.addrs, vec![SocketAddr::new(IpAddr::V4(SYSTEM_SAYS), 443)], "{why}");
        assert!(took < Duration::from_millis(400), "{why}: {took:?}");
    }
    // A public name answered with an address inside the network is not followed ...
    let (r, _) = world(|_, _, _| Ok(one([192, 168, 1, 77])));
    r.set_networks_in_use(2);
    let (got, _) = ask(&r, 7, "files.example.test", false, false).await;
    assert!(matches!(got.via, Via::System(_)), "{got:?}");
    // ... unless the link itself started inside, and an address no server should name never is.
    let (got, _) = ask(&r, 7, "files.example.test", true, false).await;
    assert_eq!(got.via, Via::Network);
    let (r, _) = world(|_, _, _| Ok(one([0, 0, 0, 0])));
    r.set_networks_in_use(2);
    let (got, _) = ask(&r, 7, "files.example.test", true, false).await;
    assert!(matches!(got.via, Via::System(_)), "{got:?}");
    // More addresses than any real answer has.
    let (r, _) = world(|_, _, _| {
        Ok(Found { addrs: (1..=40).map(|i| IpAddr::V4(Ipv4Addr::new(203, 0, 113, i))).collect(), ech: None })
    });
    r.set_networks_in_use(2);
    let (got, _) = ask(&r, 7, "files.example.test", false, false).await;
    assert!(matches!(got.via, Via::System(_)), "{got:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn names_the_system_answers_from_its_own_sources_never_leave() {
    let (r, w) = world(|_, _, _| Ok(one([203, 0, 113, 7])));
    r.set_networks_in_use(2);
    for name in ["nas", "printer.local", "router.lan", "1.0.0.127.in-addr.arpa", "bad_name!.example.test"] {
        let (got, _) = ask(&r, 7, name, false, true).await;
        assert!(matches!(got.via, Via::System(_)), "{name}: {got:?}");
    }
    assert_eq!(w.count.load(Ordering::SeqCst), 0);
    // An address as the link wrote it, the system's own route and the off switch.
    let (got, _) = ask(&r, 7, "203.0.113.5", false, false).await;
    assert!(matches!(got.via, Via::System(_)));
    let got = r.resolve(None, "files.example.test", 443, false, false).await.unwrap();
    assert!(matches!(got.via, Via::System(_)));
    r.set_on(false);
    let (got, _) = ask(&r, 7, "files.example.test", false, false).await;
    assert_eq!(got.via, Via::System("not used"));
    assert_eq!(w.count.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_network_is_put_aside_only_after_several_silences_in_a_row() {
    let silent = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let s2 = silent.clone();
    let (r, w) = world(move |_, _, t| {
        if s2.load(Ordering::SeqCst) {
            Err(Reject::NotAnswered)
        } else if t == TYPE_A {
            Ok(one([203, 0, 113, 7]))
        } else {
            Err(Reject::Empty)
        }
    });
    r.set_networks_in_use(2);
    // Names that do not exist are answers: never counted, however many.
    let (nx, nxw) = world(|_, _, _| Err(Reject::NoSuchName));
    nx.set_networks_in_use(2);
    for i in 0..10 {
        ask(&nx, 7, &format!("gone{i}.example.test"), false, false).await;
    }
    assert_eq!(nxw.count.load(Ordering::SeqCst), 20, "every unreachable site still got its question");
    // Two silences, then an answer: the count starts over.
    for _ in 0..SEVERAL - 1 {
        ask(&r, 7, "a.example.test", false, false).await;
    }
    silent.store(false, Ordering::SeqCst);
    let (got, _) = ask(&r, 7, "a.example.test", false, false).await;
    assert_eq!(got.via, Via::Network);
    silent.store(true, Ordering::SeqCst);
    for _ in 0..SEVERAL {
        ask(&r, 7, "a.example.test", false, false).await;
    }
    let before = w.count.load(Ordering::SeqCst);
    let (got, took) = ask(&r, 7, "a.example.test", false, false).await;
    assert_eq!(got.via, Via::System("this network gave no answer a moment ago"));
    assert!(took < Duration::from_millis(50), "{took:?}");
    assert_eq!(w.count.load(Ordering::SeqCst), before, "nothing was asked of a network put aside");
    // Another network is not affected.
    silent.store(false, Ordering::SeqCst);
    let (other, _) = ask(&r, 9, "a.example.test", false, false).await;
    assert_eq!(other.via, Via::Network);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_slow_network_never_holds_the_system_back() {
    let (r, _) = world(|_, _, _| {
        std::thread::sleep(Duration::from_millis(1500));
        Ok(one([203, 0, 113, 7]))
    });
    r.set_networks_in_use(2);
    let (got, took) = ask(&r, 7, "files.example.test", false, false).await;
    assert!(matches!(got.via, Via::System(_)), "{got:?}");
    assert!(took < Duration::from_millis(400), "{took:?}");
}

#[test]
fn an_ech_value_keeps_or_gets_its_length() {
    assert_eq!(ech_list(&[0, 3, 1, 2, 3]), vec![0, 3, 1, 2, 3]);
    assert_eq!(ech_list(&[1, 2, 3]), vec![0, 3, 1, 2, 3]);
    assert_eq!(ech_list(&[]), vec![0, 0]);
    assert_eq!(ech_list(&[0, 9, 1]), vec![0, 3, 0, 9, 1]);
}

#[test]
fn an_https_record_is_read_as_it_is_on_the_wire() {
    // What Windows 11 handed over for crypto.cloudflare.com (the key shortened): priority 1, no
    // target, alpn h2, an IPv4 hint, a 7-byte configuration list.
    let rr: Vec<u8> = vec![
        0, 1, 0, 0, 1, 0, 3, 2, 0x68, 0x32, 0, 4, 0, 4, 1, 1, 1, 1, 0, 5, 0, 9, 0, 7, 1, 2, 3, 4, 5, 6, 7,
    ];
    assert_eq!(https_rdata(&rr, "crypto.cloudflare.com"), Some((1, vec![0, 7, 1, 2, 3, 4, 5, 6, 7])));
    // An alias (priority 0), another target, a cut-off record and a length that lies give nothing.
    let mut alias = rr.clone();
    alias[1] = 0;
    assert_eq!(https_rdata(&alias, "crypto.cloudflare.com"), None);
    let mut other = vec![0, 1, 3, b'a', b'b', b'c', 0];
    other.extend_from_slice(&rr[3..]);
    assert_eq!(https_rdata(&other, "crypto.cloudflare.com"), None);
    assert_eq!(https_rdata(&other, "abc"), Some((1, vec![0, 7, 1, 2, 3, 4, 5, 6, 7])));
    for cut in 0..rr.len() - 1 {
        assert!(https_rdata(&rr[..cut], "crypto.cloudflare.com").is_none(), "cut at {cut}");
    }
    let mut lie = rr.clone();
    lie[19] = 0xff;
    assert_eq!(https_rdata(&lie, "x"), None);
}

/// Windows asked for real: the index of the interface decides who is asked. An interface with no
/// DNS server of its own gets no answer for a name another interface answers, and the answer
/// never comes by another route. Needs a network with a DNS server and the Internet, so a PC
/// without either passes without proving anything.
#[cfg(windows)]
#[test]
fn windows_asks_through_the_interface_it_is_given() {
    use confluo_engine::dns::os::ask;
    let Ok(list) = confluo_net::list_interfaces() else { return };
    let without = list.iter().find(|i| i.usable() && i.dns.is_empty() && i.index != 1);
    let working = list
        .iter()
        .filter(|i| i.usable() && !i.dns.is_empty())
        .find_map(|i| ask(i.index, "example.com", TYPE_A).ok().map(|f| (i, f)));
    let (Some(without), Some((with, good))) = (without, working) else { return };
    assert!(!good.addrs.is_empty());
    let none = ask(without.index, "example.com", TYPE_A);
    eprintln!(
        "through {} (index {}): {:?}; through {} (index {}): {:?}",
        with.name, with.index, good.addrs, without.name, without.index, none
    );
    assert!(none.is_err(), "an interface without a server answered through another: {none:?}");
}

/// The HTTPS record of a site that publishes Encrypted ClientHello keys, read from what Windows
/// returns. Needs the Internet; without it the test passes without proving anything.
#[cfg(windows)]
#[test]
fn windows_hands_over_the_ech_keys_of_a_site_that_publishes_them() {
    use confluo_engine::dns::os::ask;
    let Ok(list) = confluo_net::list_interfaces() else { return };
    let Some(got) = list.iter().filter(|i| i.usable() && !i.dns.is_empty()).find_map(|i| {
        let r = ask(i.index, "crypto.cloudflare.com", TYPE_HTTPS);
        eprintln!("https record through {}: {r:?}", i.index);
        r.ok()
    }) else {
        return;
    };
    let ech = got.ech.expect("the record of this name carries keys");
    eprintln!("ech list of {} bytes: {:02x?}", ech.len(), &ech[..ech.len().min(12)]);
    assert!(ech.len() > 8 && usize::from(u16::from_be_bytes([ech[0], ech[1]])) == ech.len() - 2);
}

/// Made-up memory: regions at fixed addresses; a read outside them fails, as it must.
fn arena(regions: Vec<(usize, Vec<u8>)>) -> impl Fn(usize, &mut [u8]) -> bool {
    move |addr, out| {
        regions.iter().any(|(base, bytes)| {
            addr >= *base && addr - base + out.len() <= bytes.len() && {
                out.copy_from_slice(&bytes[addr - base..addr - base + out.len()]);
                true
            }
        })
    }
}

/// The parsed structure Windows documents, laid out as C does it, with its pieces in made-up memory.
fn parsed_record(priority: u16, target: &[u8], key: u16, value: &[u8]) -> (Vec<u8>, Vec<(usize, Vec<u8>)>) {
    const W: usize = std::mem::size_of::<usize>();
    let (t, p, v) = (0x10000usize, 0x20000usize, 0x30000usize);
    let mut rec = [0u8; 4 * W];
    rec[..2].copy_from_slice(&priority.to_ne_bytes());
    rec[W..2 * W].copy_from_slice(&(if target.is_empty() { 0 } else { t }).to_ne_bytes());
    rec[2 * W..2 * W + 2].copy_from_slice(&1u16.to_ne_bytes());
    rec[3 * W..].copy_from_slice(&p.to_ne_bytes());
    let rec = rec[..if W == 8 { 32 } else { 16 }].to_vec();
    let mut param = vec![0u8; 2 * W];
    param[..2].copy_from_slice(&key.to_ne_bytes());
    param[W..].copy_from_slice(&v.to_ne_bytes());
    let mut val = (value.len() as u16).to_ne_bytes().to_vec();
    val.extend_from_slice(value);
    let mut tz = target.to_vec();
    tz.push(0);
    (rec, vec![(t, tz), (p, param), (v, val)])
}

#[test]
fn an_https_record_in_windows_parsed_shape_is_read_through_its_pointers() {
    let cfg = [0u8, 3, 1, 2, 3];
    let (rec, mem) = parsed_record(1, b"", 5, &cfg);
    assert_eq!(https_record(&rec, "files.example.test", &arena(mem)), Some((1, cfg.to_vec())));
    let (rec, mem) = parsed_record(1, b"files.example.test", 5, &[1, 2, 3]);
    assert_eq!(https_record(&rec, "files.example.test", &arena(mem)), Some((1, vec![0, 3, 1, 2, 3])));
    // Doubt gives nothing: another target, an alias, another parameter, a pointer that cannot be read.
    let (rec, mem) = parsed_record(1, b"other.example.test", 5, &cfg);
    assert_eq!(https_record(&rec, "files.example.test", &arena(mem)), None);
    let (rec, mem) = parsed_record(0, b"", 5, &cfg);
    assert_eq!(https_record(&rec, "files.example.test", &arena(mem)), None);
    let (rec, mem) = parsed_record(1, b"", 1, &cfg);
    assert_eq!(https_record(&rec, "files.example.test", &arena(mem)), None);
    let (rec, mem) = parsed_record(1, b"", 5, &cfg);
    assert_eq!(https_record(&rec, "files.example.test", &arena(mem[..2].to_vec())), None);
    assert_eq!(https_record(&rec, "files.example.test", &arena(vec![])), None);
}

#[test]
fn a_record_of_the_structure_size_that_is_wire_bytes_gives_no_ech() {
    let size = if std::mem::size_of::<usize>() == 8 { 32 } else { 16 };
    // Bytes that are plainly not pointers: nothing is read from them, nothing comes out.
    let mut wire = vec![0, 1, 0, 0, 5, 0, 7, 0, 3, 1, 2, 3, 0, 0, 0, 0, 0, 0, 0, 0];
    wire.resize(size, 0xff);
    assert_eq!(https_record(&wire, "files.example.test", &arena(vec![])), None);
    // The wire shape of any other length is still read as before.
    let rr: Vec<u8> = vec![0, 1, 0, 0, 5, 0, 9, 0, 7, 1, 2, 3, 4, 5, 6, 7];
    assert_ne!(rr.len(), size);
    assert_eq!(https_record(&rr, "x.test", &arena(vec![])), Some((1, vec![0, 7, 1, 2, 3, 4, 5, 6, 7])));
}

#[tokio::test(flavor = "current_thread")]
async fn a_dead_network_cannot_use_up_the_threads_waiting_on_windows() {
    let (r, w) = world(|_, _, _| {
        std::thread::sleep(Duration::from_millis(1500));
        Err(Reject::NotAnswered)
    });
    r.set_networks_in_use(2);
    let mut jobs = Vec::new();
    for i in 0..30u32 {
        let r = r.clone();
        jobs.push(tokio::spawn(async move {
            let t = Instant::now();
            let got = r.resolve(Some(&bind(100 + i)), "files.example.test", 443, false, false).await.unwrap();
            (matches!(got.via, Via::System(_)), t.elapsed())
        }));
    }
    for j in jobs {
        let (system, _) = j.await.unwrap();
        assert!(system, "every one is answered by the system in the end");
    }
    let asked = w.count.load(Ordering::SeqCst);
    assert!(asked <= confluo_engine::dns::MAX_WAITING, "{asked} questions waited inside Windows at once");
    assert!(asked > 0);
}
