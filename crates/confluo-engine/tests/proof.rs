//! What a download is trusted to be: which digests are believed, which links are mixed.

mod support;

use std::sync::atomic::Ordering;
use std::time::Duration;

use confluo_engine::Error;
use confluo_testsrv::{Behavior, Server, content};
use sha2::{Digest, Sha256};
use support::*;

fn sha(seed: u64, size: u64) -> String {
    Sha256::digest(content(seed, size)).iter().map(|b| format!("{b:02x}")).collect()
}

/// A digest that only a bucket owner's free-text metadata or a header of unsettled
/// meaning states is not believed: the file is delivered, not condemned.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn digests_from_unreliable_places_are_not_believed() {
    let size = MIB;
    let srv = Server::local(Behavior {
        size,
        seed: 5,
        extra_headers: vec![
            ("x-amz-meta-sha256".into(), "00".repeat(32)),
            ("x-goog-meta-sha256".into(), "11".repeat(32)),
            // 32 zero bytes in the old `Digest` spelling.
            ("digest".into(), "sha-256=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=".into()),
        ],
        ..Default::default()
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let r = run(spec(dir.path(), &[srv.url()])).await;
    assert_file(&r, 5, size);
}

/// A correct `Repr-Digest` is checked, and checked from a 206 as from a 200.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn repr_digest_is_checked() {
    let size = 2 * MIB;
    let good =
        Server::local(Behavior { size, seed: 6, sha256_hex: Some(sha(6, size)), ..Default::default() }).await;
    let dir = tempfile::tempdir().unwrap();
    assert_file(&run(spec(dir.path(), &[good.url()])).await, 6, size);

    let bad =
        Server::local(Behavior { size, seed: 6, sha256_hex: Some("ab".repeat(32)), ..Default::default() })
            .await;
    let r = run(spec(dir.path(), &[bad.url()])).await;
    assert!(matches!(r.result, Err(Error::Integrity { kept: Some(_), .. })), "{:?}", r.result);
}

/// A link that only looks like the same file is not mixed in while the first works.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_look_alike_mirror_stays_a_spare() {
    let size = 6 * MIB;
    let a = Server::local(Behavior { size, seed: 7, rate_total: Some(2 * MIB), ..Default::default() }).await;
    let b = Server::local(Behavior { size, seed: 7, ..Default::default() }).await;
    let dir = tempfile::tempdir().unwrap();
    let r = run(spec(dir.path(), &[a.url(), b.url()])).await;
    assert_file(&r, 7, size);
    let from_b = b.stats().body_bytes.load(Ordering::Relaxed);
    assert!(from_b < 64 * 1024, "the spare was mixed in: {from_b} bytes");
    assert!(r.snaps.iter().any(|s| s.notes.iter().any(|n| n.contains("spare"))));
}

/// When the first link breaks for good, the spare finishes the file.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_spare_takes_over_when_the_first_link_fails() {
    let size = 6 * MIB;
    let a = Server::local(Behavior { size, seed: 8, rate_total: Some(MIB), ..Default::default() }).await;
    let b = Server::local(Behavior { size, seed: 8, ..Default::default() }).await;
    let dir = tempfile::tempdir().unwrap();
    let urls = [a.url(), b.url()];
    let job = tokio::spawn({
        let spec = spec(dir.path(), &urls);
        async move { run(spec).await }
    });
    tokio::time::sleep(Duration::from_millis(1200)).await;
    a.behavior(|x| {
        x.fail_status = Some(503);
        x.fail_count = u32::MAX;
    });
    let r = job.await.unwrap();
    assert_file(&r, 8, size);
    assert!(b.stats().body_bytes.load(Ordering::Relaxed) > 0, "the spare was never used");
}

/// A network that wants a sign-in answers with its own page. That page is not the
/// file: nothing is written, and the reason is plain.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sign_in_page_is_never_saved_as_the_file() {
    let portal = Server::local(Behavior {
        size: 5000,
        filename: Some("setup.zip".into()),
        content_type: "text/html; charset=utf-8".into(),
        ranges: false,
        ..Default::default()
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let r = run(spec(dir.path(), &[portal.url()])).await;
    assert!(matches!(r.result, Err(Error::SignInNeeded)), "{:?}", r.result);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0, "something was written");

    // 511 says the same thing in so many words.
    let explicit =
        Server::local(Behavior { fail_status: Some(511), fail_count: 100, ..Default::default() }).await;
    let r = run(spec(dir.path(), &[explicit.url()])).await;
    assert!(matches!(r.result, Err(Error::SignInNeeded)), "{:?}", r.result);

    // A web page that is what was asked for downloads as before.
    let page = Server::local(Behavior {
        size: 5000,
        seed: 12,
        filename: Some("notes.html".into()),
        content_type: "text/html".into(),
        ..Default::default()
    })
    .await;
    let r = run(spec(dir.path(), &[page.url()])).await;
    assert_file(&r, 12, 5000);
}
