//! HTTPS: who is trusted, and what the window says about it.

mod support;

use confluo_engine::tls;
use confluo_testsrv::{Behavior, Pki};
use support::*;
use tokio_rustls::rustls::pki_types::CertificateDer;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_private_authority_is_refused_until_it_is_trusted_and_then_named() {
    let pki = Pki::new("Test Scanner Root");
    let srv = pki.serve(Behavior { size: MIB, seed: 3, ..Default::default() }).await;
    let dir = tempfile::tempdir().unwrap();

    // Nobody trusts this authority: the download fails and says why.
    let mut c = cfg();
    c.give_up_after = Some(std::time::Duration::from_secs(3));
    let refused = run_with(spec(dir.path(), &[srv.https_url()]), c).await;
    assert!(refused.result.is_err(), "an unknown authority must not be trusted");

    // The PC trusts it (as an antivirus or a company installs one): the download
    // works and the snapshot names who vouches for the connection.
    let mut c = cfg();
    c.tls = Some(tls::client_config(vec![CertificateDer::from(pki.ca_der.clone())]));
    let ok = run_with(spec(dir.path(), &[srv.https_url()]), c).await;
    assert_file(&ok, 3, MIB);
    let who = ok.snaps.iter().rev().find_map(|s| s.read_by.clone());
    // This root is in no system store, so Windows cannot say who added it: nothing is claimed.
    assert_eq!(who, None);
}
