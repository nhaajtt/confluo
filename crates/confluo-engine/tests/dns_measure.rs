//! Measures what asking each network's own DNS server costs: the time to the first byte of the
//! answer (name, connection, TLS, request) for 100 real sites, with the system resolver and with
//! the per-network one, in turns so that neither warms the other's caches every time.
//!
//! Needs the internet, so it is ignored in a normal run:
//!   cargo test -p confluo-engine --test dns_measure -- --ignored --nocapture

use std::time::{Duration, Instant};

use confluo_engine::dns::Resolver;
use confluo_engine::http::{self, Ask, RequestOptions};
use url::Url;

const NAMES: &str = "www.wikipedia.org www.mozilla.org www.rust-lang.org crates.io github.com docs.rs www.python.org \
nodejs.org www.apache.org www.gnu.org kernel.org www.debian.org www.ubuntu.com archlinux.org www.fedoraproject.org \
www.openbsd.org www.freebsd.org www.postgresql.org www.sqlite.org www.eff.org www.w3.org www.ietf.org www.iana.org \
www.icann.org www.cloudflare.com www.akamai.com www.fastly.com aws.amazon.com cloud.google.com azure.microsoft.com \
www.oracle.com www.ibm.com www.intel.com www.amd.com www.nvidia.com www.arm.com www.cisco.com www.juniper.net \
www.vmware.com www.redhat.com www.suse.com www.docker.com kubernetes.io www.terraform.io www.ansible.com \
www.jenkins.io about.gitlab.com bitbucket.org sourceforge.net www.npmjs.com pypi.org rubygems.org packagist.org \
www.nuget.org maven.apache.org golang.org go.dev www.typescriptlang.org reactjs.org vuejs.org angular.io svelte.dev \
www.djangoproject.com flask.palletsprojects.com rubyonrails.org laravel.com spring.io www.php.net www.perl.org \
www.ruby-lang.org www.scala-lang.org kotlinlang.org www.haskell.org ocaml.org elixir-lang.org clojure.org julialang.org \
www.r-project.org www.gimp.org www.blender.org inkscape.org www.videolan.org obsproject.com ffmpeg.org www.libreoffice.org \
www.thunderbird.net www.openssl.org curl.se www.wireshark.org nmap.org www.virtualbox.org www.qemu.org www.putty.org \
www.7-zip.org notepad-plus-plus.org www.gnupg.org letsencrypt.org www.torproject.org signal.org www.bbc.com";

fn median(v: &mut [Duration]) -> Duration {
    v.sort();
    v[v.len() / 2]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "asks the internet"]
async fn first_byte_with_the_system_resolver_and_with_the_networks_own() {
    let Some(iface) =
        confluo_net::usable_interfaces().unwrap_or_default().into_iter().find(|i| i.has_gateway)
    else {
        return eprintln!("no network with a gateway: skipped");
    };
    let bind = iface.bind_spec();
    eprintln!("network: {} ({} DNS servers listed)", iface.label, iface.dns.len());
    let resolver = Resolver::new(true);
    let names: Vec<&str> = NAMES.split_whitespace().collect();
    assert_eq!(names.len(), 100, "{}", names.len());
    let (mut sys, mut own) = (Vec::new(), Vec::new());
    let (mut sys_fail, mut own_fail) = (0, 0);
    for (i, name) in names.iter().enumerate() {
        let url = Url::parse(&format!("https://{name}/")).unwrap();
        let one = |with: bool| {
            let opts = RequestOptions {
                resolver: with.then(|| resolver.clone()),
                connect_timeout: Duration::from_secs(6),
                header_timeout: Duration::from_secs(8),
                confine: true,
                ..RequestOptions::default()
            };
            let (url, bind) = (url.clone(), bind.clone());
            async move {
                let t = Instant::now();
                let mut slot = None;
                let got = http::get(&mut slot, Some(&bind), &url, &opts, &Ask::default()).await;
                (got.is_ok().then(|| t.elapsed()), t.elapsed())
            }
        };
        // Alternate which goes first.
        let (a, b) = if i % 2 == 0 {
            let a = one(false).await;
            (a, one(true).await)
        } else {
            let b = one(true).await;
            (one(false).await, b)
        };
        match a.0 {
            Some(t) => sys.push(t),
            None => sys_fail += 1,
        }
        match b.0 {
            Some(t) => own.push(t),
            None => own_fail += 1,
        }
    }
    let (ms, mo) = (median(&mut sys), median(&mut own));
    let p90 = |v: &[Duration]| v[v.len() * 9 / 10];
    eprintln!("system resolver:  median {ms:?}  p90 {:?}  ok {}  failed {sys_fail}", p90(&sys), sys.len());
    eprintln!("network's own:    median {mo:?}  p90 {:?}  ok {}  failed {own_fail}", p90(&own), own.len());
    eprintln!(
        "answered by the network: {}, by the system: {}",
        resolver.counts.network.load(std::sync::atomic::Ordering::SeqCst),
        resolver.counts.system.load(std::sync::atomic::Ordering::SeqCst)
    );
    assert!(
        own_fail <= sys_fail + 2,
        "the network's own resolver lost downloads that work with the system's"
    );
}

/// A real server that publishes Encrypted ClientHello keys (Cloudflare's trace page tells whether
/// the name in the hello was encrypted: `sni=encrypted`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "asks the internet"]
async fn a_server_with_ech_keys_is_reached_with_the_name_encrypted() {
    use http_body_util::BodyExt;
    let Some(iface) =
        confluo_net::usable_interfaces().unwrap_or_default().into_iter().find(|i| i.has_gateway)
    else {
        return eprintln!("no network with a gateway: skipped");
    };
    let bind = iface.bind_spec();
    let resolver = Resolver::new(true);
    let url = Url::parse("https://crypto.cloudflare.com/cdn-cgi/trace").unwrap();
    let opts = RequestOptions {
        resolver: Some(resolver),
        ech: true,
        connect_timeout: Duration::from_secs(8),
        header_timeout: Duration::from_secs(8),
        ..RequestOptions::default()
    };
    let mut slot = None;
    let got = http::get(&mut slot, Some(&bind), &url, &opts, &Ask::default()).await.expect("reached");
    let used = slot.as_ref().map(|c| c.ech).unwrap_or(false);
    let body = got.response.into_body().collect().await.unwrap().to_bytes();
    let text = String::from_utf8_lossy(&body).into_owned();
    eprintln!("ech used by Confluo: {used}\n{text}");
    assert!(text.contains("sni=encrypted"), "the server saw the name in clear: {text}");
    assert!(used);
}
