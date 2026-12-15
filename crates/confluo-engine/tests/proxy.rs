//! Downloads through a proxy: plain links ask it for the address, secure ones for a tunnel.

mod support;

use std::sync::Arc;
use std::sync::atomic::Ordering;

use confluo_engine::proxy::{Proxies, ProxyTarget};
use confluo_engine::{Error, tls};
use confluo_testsrv::{Behavior, Pki, Proxy, Server};
use support::*;
use tokio_rustls::rustls::pki_types::CertificateDer;

/// A name no resolver knows: only a proxy that maps it can reach the test server.
const HOST: &str = "files.example.test";

fn url_for(srv: &Server, scheme: &str) -> String {
    format!("{scheme}://{HOST}:{}/file", srv.addr.port())
}

fn through(proxy: &Proxy, login: Option<(&str, &str)>) -> Option<Arc<Proxies>> {
    let mut target = ProxyTarget::parse(&proxy.url()).unwrap();
    if let Some((u, p)) = login {
        target = target.with_login(u, p);
    }
    Some(Arc::new(Proxies::fixed(target, Vec::new())))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_plain_link_asks_the_proxy_for_the_whole_address() {
    let srv = Server::local(Behavior { size: 3 * MIB, seed: 41, ..Default::default() }).await;
    let proxy = Proxy::start(None).await;
    let dir = tempfile::tempdir().unwrap();
    let mut c = cfg();
    c.proxy = through(&proxy, None);
    let r = run_with(spec(dir.path(), &[url_for(&srv, "http")]), c).await;
    assert_file(&r, 41, 3 * MIB);
    let (tunnels, forwards) = proxy.counts();
    assert!(forwards > 0 && tunnels == 0, "{:?}", (tunnels, forwards));
    assert!(proxy.targets()[0].starts_with(&format!("GET http://{HOST}:")), "{:?}", proxy.targets());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_secure_link_goes_through_a_tunnel_the_proxy_cannot_read() {
    let pki = Pki::with_names("Test Root", &[HOST]);
    let srv = pki.serve(Behavior { size: 3 * MIB, seed: 42, ..Default::default() }).await;
    let proxy = Proxy::start(None).await;
    let dir = tempfile::tempdir().unwrap();
    let mut c = cfg();
    c.proxy = through(&proxy, None);
    c.tls = Some(tls::client_config(vec![CertificateDer::from(pki.ca_der.clone())]));
    let r = run_with(spec(dir.path(), &[url_for(&srv, "https")]), c).await;
    assert_file(&r, 42, 3 * MIB);
    let (tunnels, forwards) = proxy.counts();
    assert!(tunnels > 0 && forwards == 0, "{:?}", (tunnels, forwards));
    // All the proxy ever heard was where the tunnel goes.
    assert!(
        proxy.targets().iter().all(|t| t.starts_with(&format!("CONNECT {HOST}:"))),
        "{:?}",
        proxy.targets()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_proxy_that_wants_a_login_gets_it_and_a_wrong_one_is_named() {
    let srv = Server::local(Behavior { size: MIB, seed: 43, ..Default::default() }).await;
    let proxy = Proxy::start(Some(("me", "s3cret"))).await;
    let dir = tempfile::tempdir().unwrap();

    let mut c = cfg();
    c.proxy = through(&proxy, Some(("me", "wrong")));
    let bad = run_with(spec(dir.path(), &[url_for(&srv, "http")]), c).await;
    assert!(matches!(bad.result, Err(Error::ProxyAuth)), "{:?}", bad.result);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);

    let mut c = cfg();
    c.proxy = through(&proxy, Some(("me", "s3cret")));
    let ok = run_with(spec(dir.path(), &[url_for(&srv, "http")]), c).await;
    assert_file(&ok, 43, MIB);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn addresses_on_this_computer_never_go_to_a_proxy() {
    let srv = Server::local(Behavior { size: MIB, seed: 44, ..Default::default() }).await;
    let proxy = Proxy::start(None).await;
    let dir = tempfile::tempdir().unwrap();
    let mut c = cfg();
    c.proxy = through(&proxy, None);
    let r = run_with(spec(dir.path(), &[srv.url()]), c).await;
    assert_file(&r, 44, MIB);
    assert_eq!(proxy.counts(), (0, 0));
    assert!(srv.stats().requests.load(Ordering::Relaxed) > 0);
}

/// Windows' own machinery runs a PAC script that the test serves: names ending in
/// `.test` go through the proxy named in the script, everything else direct.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pac_script_decides_per_address() {
    use confluo_engine::proxy::win::{Settings, resolve};
    let script = Server::local(Behavior {
        pac: Some(
            "function FindProxyForURL(url, host) { if (dnsDomainIs(host, '.test')) return 'PROXY 127.0.0.1:3128'; return 'DIRECT'; }"
                .into(),
        ),
        ..Default::default()
    })
    .await;
    let settings =
        Settings { script_url: Some(format!("http://{}/proxy.pac", script.addr)), ..Settings::default() };
    let via = tokio::task::spawn_blocking(move || {
        (
            resolve(&settings, &url::Url::parse("http://files.example.test/x").unwrap()),
            resolve(&settings, &url::Url::parse("https://files.example.test/x").unwrap()),
            resolve(&settings, &url::Url::parse("http://example.org/x").unwrap()),
        )
    })
    .await
    .unwrap();
    assert_eq!(via.0.target().map(|t| (t.host.clone(), t.port)), Some(("127.0.0.1".into(), 3128)));
    assert_eq!(via.1.target().map(|t| t.port), Some(3128));
    assert_eq!(via.2, confluo_engine::proxy::Choice::Direct, "the script says DIRECT for this one");
}

// ---- A proxy must not switch off the rule that a public site cannot send the
// downloader to a machine nearby. ----

/// Places inside the network, in the spellings people and attackers use.
const INWARD: &[&str] = &[
    "http://192.168.1.1/secret",
    "http://10.0.0.5:8080/secret",
    "http://172.16.3.4/secret",
    "http://169.254.169.254/latest/meta-data",
    "http://127.0.0.1:9/secret",
    "http://2130706433/secret",
    "http://0x7f.0.0.1/secret",
    "http://0177.0.0.1/secret",
    "http://127.1/secret",
    "http://[::1]/secret",
    "http://[fd00::1]/secret",
    "http://[fe80::1]/secret",
    "http://[::ffff:192.168.1.1]/secret",
    "http://[::ffff:c0a8:101]/secret",
    "http://localhost/secret",
    "http://app.localhost/secret",
    "http://nas/secret",
    "http://router.lan/secret",
    "http://printer.local/secret",
    "http://files.home.arpa/secret",
    "http://wiki.internal/secret",
    "http://100.64.1.2/secret",
    "http://0.0.0.0/secret",
    "http://localhost./secret",
];

fn nobody_went_inward(proxy: &Proxy) {
    for t in proxy.targets() {
        assert!(t.contains(HOST) || t.is_empty(), "the proxy was asked for a place inside the network: {t}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_public_link_cannot_send_the_download_inward_through_a_proxy() {
    let proxy = Proxy::start(None).await;
    for to in INWARD {
        let srv = Server::local(Behavior {
            size: MIB,
            seed: 51,
            redirect_to: Some((*to).into()),
            ..Default::default()
        })
        .await;
        let dir = tempfile::tempdir().unwrap();
        let mut c = cfg();
        c.proxy = through(&proxy, None);
        let r = run_with(spec(dir.path(), &[format!("http://{HOST}:{}/inward", srv.addr.port())]), c).await;
        assert!(r.result.is_err(), "{to} was followed: {:?}", r.result);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0, "{to}");
    }
    nobody_went_inward(&proxy);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_mirror_cannot_send_the_download_inward_through_a_proxy() {
    let proxy = Proxy::start(None).await;
    let good = Server::local(Behavior { size: 2 * MIB, seed: 52, ..Default::default() }).await;
    for to in [
        "http://192.168.1.1/secret",
        "http://nas/secret",
        "http://[::ffff:10.0.0.1]/secret",
        "http://printer.local/x",
    ] {
        let bad = Server::local(Behavior {
            size: 2 * MIB,
            seed: 52,
            redirect_to: Some(to.into()),
            ..Default::default()
        })
        .await;
        let dir = tempfile::tempdir().unwrap();
        let mut c = cfg();
        c.proxy = through(&proxy, None);
        let urls = [url_for(&good, "http"), format!("http://{HOST}:{}/inward", bad.addr.port())];
        let r = run_with(spec(dir.path(), &urls), c).await;
        assert_file(&r, 52, 2 * MIB);
    }
    nobody_went_inward(&proxy);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_secure_link_cannot_send_the_download_inward_through_a_proxy() {
    let pki = Pki::with_names("Test Root", &[HOST]);
    let proxy = Proxy::start(None).await;
    for to in ["http://192.168.1.1/secret", "https://nas/secret", "https://[fd00::1]/x"] {
        let srv = pki
            .serve(Behavior { size: MIB, seed: 53, redirect_to: Some(to.into()), ..Default::default() })
            .await;
        let dir = tempfile::tempdir().unwrap();
        let mut c = cfg();
        c.proxy = through(&proxy, None);
        c.tls = Some(tls::client_config(vec![CertificateDer::from(pki.ca_der.clone())]));
        let r = run_with(spec(dir.path(), &[format!("https://{HOST}:{}/inward", srv.addr.port())]), c).await;
        assert!(r.result.is_err(), "{to} was followed");
    }
    // Only tunnels to the public name were ever opened.
    nobody_went_inward(&proxy);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_link_that_starts_inside_may_still_move_inside() {
    // Unchanged rule: a link to a machine nearby may be redirected within the network.
    let target = Server::local(Behavior { size: MIB, seed: 54, ..Default::default() }).await;
    let first = Server::local(Behavior {
        size: MIB,
        seed: 54,
        redirect_to: Some(target.url()),
        ..Default::default()
    })
    .await;
    let proxy = Proxy::start(None).await;
    let dir = tempfile::tempdir().unwrap();
    let mut c = cfg();
    c.proxy = through(&proxy, None);
    let r = run_with(spec(dir.path(), &[format!("http://127.0.0.1:{}/inward", first.addr.port())]), c).await;
    assert_file(&r, 54, MIB);
    assert_eq!(proxy.counts(), (0, 0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_proxy_never_sees_the_links_password_or_a_borrowed_proxy_login() {
    let srv = Server::local(Behavior { size: MIB, seed: 55, ..Default::default() }).await;
    let proxy = Proxy::start(Some(("me", "s3cret"))).await;
    let dir = tempfile::tempdir().unwrap();
    let mut c = cfg();
    c.proxy = through(&proxy, Some(("me", "s3cret")));
    let mut sp = spec(dir.path(), &[format!("http://alice:hunter2@{HOST}:{}/file", srv.addr.port())]);
    // A header from the browser that carries a login for some other proxy.
    sp.headers = vec![("Proxy-Authorization".into(), "Basic b3RoZXI6b3RoZXI=".into())];
    let r = run_with(sp, c).await;
    assert_file(&r, 55, MIB);
    for t in proxy.targets() {
        assert!(!t.contains("alice") && !t.contains("hunter2"), "the proxy was told the link's login: {t}");
    }
    assert_eq!(proxy.refused(), 0, "the proxy's own login was replaced by one from outside");
}

/// A script server that accepts and never answers must cost seconds, not the system's
/// half minute for each step, and must not hang the download.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_script_that_never_answers_does_not_hold_things_up() {
    use confluo_engine::proxy::win::{Settings, resolve};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let held = tokio::spawn(async move {
        let mut keep = Vec::new();
        while let Ok((sock, _)) = listener.accept().await {
            keep.push(sock);
        }
    });
    let settings =
        Settings { script_url: Some(format!("http://127.0.0.1:{port}/proxy.pac")), ..Settings::default() };
    let began = std::time::Instant::now();
    let _ = tokio::task::spawn_blocking(move || {
        resolve(&settings, &url::Url::parse("http://files.example.test/x").unwrap())
    })
    .await
    .unwrap();
    let took = began.elapsed();
    held.abort();
    assert!(took < std::time::Duration::from_secs(14), "waited {took:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_redirect_to_a_name_only_the_proxy_knows_is_followed() {
    // Behind a company proxy this PC often cannot resolve public names at all.
    let target = Server::local(Behavior { size: MIB, seed: 56, ..Default::default() }).await;
    let first = Server::local(Behavior {
        size: MIB,
        seed: 56,
        redirect_to: Some(format!("http://other.{HOST}:{}/file", target.addr.port())),
        ..Default::default()
    })
    .await;
    let proxy = Proxy::start(None).await;
    let dir = tempfile::tempdir().unwrap();
    let mut c = cfg();
    c.proxy = through(&proxy, None);
    let r = run_with(spec(dir.path(), &[format!("http://{HOST}:{}/inward", first.addr.port())]), c).await;
    assert_file(&r, 56, MIB);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_proxy_that_cannot_be_used_never_means_no_proxy() {
    let srv = Server::local(Behavior { size: MIB, seed: 57, ..Default::default() }).await;
    let dir = tempfile::tempdir().unwrap();
    let mut c = cfg();
    c.proxy = Some(Arc::new(Proxies::unusable()));
    let r = run_with(spec(dir.path(), &[format!("http://{HOST}:{}/x", srv.addr.port())]), c).await;
    assert!(matches!(r.result, Err(confluo_engine::Error::Proxy(_))), "{:?}", r.result);
    assert_eq!(srv.stats().requests.load(Ordering::Relaxed), 0);
}

/// The script answers by what it is shown: a link's path and login must not reach it.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pac_script_is_not_told_the_path_or_the_login() {
    use confluo_engine::proxy::win::{Settings, resolve};
    let script = Server::local(Behavior {
        pac: Some(
            "function FindProxyForURL(url, host) { if (url.indexOf('token') >= 0 || url.indexOf('hunter2') >= 0) return 'PROXY 127.0.0.1:1'; return 'PROXY 127.0.0.1:3128'; }"
                .into(),
        ),
        ..Default::default()
    })
    .await;
    let settings =
        Settings { script_url: Some(format!("http://{}/proxy.pac", script.addr)), ..Settings::default() };
    let via = tokio::task::spawn_blocking(move || {
        ["http", "https"].map(|s| {
            let link = format!("{s}://alice:hunter2@files.example.test/a?token=1");
            resolve(&settings, &url::Url::parse(&link).unwrap()).target().map(|t| t.port)
        })
    })
    .await
    .unwrap();
    assert_eq!(via, [Some(3128), Some(3128)]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_first_link_inside_does_not_let_a_public_mirror_lead_inside() {
    let near = Server::local(Behavior { size: 2 * MIB, seed: 58, ..Default::default() }).await;
    let trap = Server::local(Behavior { size: 2 * MIB, seed: 58, ..Default::default() }).await;
    let mirror = Server::local(Behavior {
        size: 2 * MIB,
        seed: 58,
        redirect_to: Some(trap.url()),
        ..Default::default()
    })
    .await;
    let proxy = Proxy::start(None).await;
    let dir = tempfile::tempdir().unwrap();
    let mut c = cfg();
    c.proxy = through(&proxy, None);
    let urls = [near.url(), format!("http://{HOST}:{}/inward", mirror.addr.port())];
    let r = run_with(spec(dir.path(), &urls), c).await;
    assert_file(&r, 58, 2 * MIB);
    assert!(mirror.stats().requests.load(Ordering::Relaxed) > 0, "the mirror was never asked");
    assert_eq!(trap.stats().requests.load(Ordering::Relaxed), 0, "the mirror led the download inside");
}
