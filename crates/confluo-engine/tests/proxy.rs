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
    assert_eq!(via.0.map(|t| (t.host, t.port)), Some(("127.0.0.1".into(), 3128)));
    assert_eq!(via.1.map(|t| t.port), Some(3128));
    assert!(via.2.is_none(), "the script says DIRECT for this one");
}
