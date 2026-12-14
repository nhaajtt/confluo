//! How a file travelled: a fact read from the TLS handshake, and the setting that refuses
//! connections that are not post-quantum.

mod support;

use confluo_engine::proof::Kind;
use confluo_engine::{Error, Outcome, tls};
use confluo_testsrv::{Behavior, Pki};
use support::*;
use tokio_rustls::rustls::pki_types::CertificateDer;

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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_connection_of_a_post_quantum_server_is_said_to_be_one() {
    let pki = Pki::new("Test Root");
    let srv = pki.serve(Behavior { size: 2 * MIB, seed: 31, ..Default::default() }).await;
    let dir = tempfile::tempdir().unwrap();
    let mut c = cfg();
    c.tls = Some(trusting(&pki));
    let r = run_with(spec(dir.path(), &[srv.https_url()]), c).await;
    assert_file(&r, 31, 2 * MIB);
    let t = travelled(&r);
    assert!(t.starts_with("Every connection") && t.contains("X25519MLKEM768"), "{t}");
}

/// A server that offers only the classical exchange is not dressed up as post-quantum.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_classical_server_is_said_to_be_classical_and_still_works() {
    let pki = Pki::classical("Test Root");
    let srv = pki.serve(Behavior { size: MIB, seed: 32, ..Default::default() }).await;
    let dir = tempfile::tempdir().unwrap();
    let mut c = cfg();
    c.tls = Some(trusting(&pki));
    let r = run_with(spec(dir.path(), &[srv.https_url()]), c).await;
    assert_file(&r, 32, MIB);
    let t = travelled(&r);
    assert!(t.starts_with("No connection") && t.contains("X25519"), "{t}");
    assert!(!t.contains("MLKEM"), "{t}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_post_quantum_refuses_a_classical_server_and_a_plain_link_but_not_a_post_quantum_one() {
    let dir = tempfile::tempdir().unwrap();
    let classical = Pki::classical("Test Root");
    let csrv = classical.serve(Behavior { size: MIB, seed: 33, ..Default::default() }).await;
    let mut c = cfg();
    c.tls = Some(trusting(&classical));
    c.post_quantum_only = true;
    c.give_up_after = Some(std::time::Duration::from_secs(2));
    let r = run_with(spec(dir.path(), &[csrv.https_url()]), c).await;
    match &r.result {
        Err(Error::NotPostQuantum(m)) => assert!(m.contains("X25519"), "{m}"),
        other => panic!("a classical connection must be refused: {other:?}"),
    }
    // Nothing was sent over it: the file was never asked for.
    assert_eq!(csrv.stats().seen.lock().unwrap().len(), 0);

    // A link that is not encrypted cannot be post-quantum.
    let plain = confluo_testsrv::Server::local(Behavior { size: MIB, seed: 34, ..Default::default() }).await;
    let mut c = cfg();
    c.post_quantum_only = true;
    let r = run_with(spec(dir.path(), &[plain.url()]), c).await;
    assert!(matches!(r.result, Err(Error::NotPostQuantum(_))), "{:?}", r.result);

    // The honest case: a post-quantum server is not refused.
    let pq = Pki::new("Test Root");
    let psrv = pq.serve(Behavior { size: MIB, seed: 35, ..Default::default() }).await;
    let mut c = cfg();
    c.tls = Some(trusting(&pq));
    c.post_quantum_only = true;
    let r = run_with(spec(dir.path(), &[psrv.https_url()]), c).await;
    assert_file(&r, 35, MIB);
}
