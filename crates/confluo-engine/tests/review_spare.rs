//! Review: a look-alike link ("a spare": same size, same version tag, three 4 KiB samples agree)
//! is documented as "never mixed in with the first link". When the first link fails, the bytes the
//! first link already gave stay in the file and the spare writes the rest. If the spare is a
//! different file that agrees at the three sample places, the finished file is made of two files
//! and is reported as completed.

mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use confluo_engine::{Checksum, Command, Config, Error, Outcome, Route, download};
use confluo_testsrv::{Behavior, Server, content};
use support::*;
use tokio::sync::watch;

/// The first link's bytes with the byte at `at` turned over, which is what a spare serves when it
/// is `corrupt_at: Some(at)`.
fn flipped(seed: u64, size: u64, at: u64) -> Vec<u8> {
    let mut v = content(seed, size);
    v[at as usize] ^= 0xFF;
    v
}

/// A spare that is another file must never have the first link's bytes stitched into it: with
/// nothing to name the whole file, a spare that takes over starts from zero, so the finished file
/// is the spare's own (it differs from the first link's at 300,000, a place the first link had
/// already served when it died).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn review_a_spare_that_is_another_file_is_not_stitched_into_the_first() {
    let size = 6 * MIB;
    let a = Server::local(Behavior { size, seed: 8, rate_total: Some(MIB), ..Default::default() }).await;
    let b = Server::local(Behavior {
        size,
        seed: 8,
        corrupt_at: Some(300_000),
        corrupt_count: u32::MAX,
        ..Default::default()
    })
    .await;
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
    let Ok(Outcome::Completed { path, .. }) = &r.result else { panic!("not completed: {:?}", r.result) };
    let got = std::fs::read(path).unwrap();
    let theirs = flipped(8, size, 300_000);
    assert!(
        got == theirs,
        "not the spare's file: the first link's bytes were kept ({} bytes differ from the spare's)",
        got.iter().zip(&theirs).filter(|(x, y)| x != y).count()
    );
    let said = r.snaps.iter().flat_map(|s| s.notes.iter()).any(|n| n.contains("started again"));
    assert!(said, "the person is not told that it started again");
}

/// With a checksum of the whole file, the spare goes on from where the first stopped, and the
/// check at the end decides: a spare that agrees where it matters gives a good file.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn with_a_checksum_the_spare_goes_on_and_the_end_decides() {
    let size = 6 * MIB;
    let first = content(8, size);
    let sum = Checksum::parse(&format!(
        "sha256:{}",
        confluo_engine::hash::bytes_digest(confluo_engine::hash::Algorithm::Sha256, &first)
    ))
    .unwrap();
    // The spare serves the same bytes but nothing says so, so it is only a spare.
    let a = Server::local(Behavior { size, seed: 8, rate_total: Some(MIB), ..Default::default() }).await;
    let b = Server::local(Behavior { size, seed: 8, ..Default::default() }).await;
    let dir = tempfile::tempdir().unwrap();
    let urls = [a.url(), b.url()];
    let mut sp = spec(dir.path(), &urls);
    sp.checksum = Some(sum);
    let job = tokio::spawn(async move { run(sp).await });
    tokio::time::sleep(Duration::from_millis(1200)).await;
    a.behavior(|x| {
        x.fail_status = Some(503);
        x.fail_count = u32::MAX;
    });
    let r = job.await.unwrap();
    let path = assert_file(&r, 8, size);
    assert!(path.exists());
    let said = r.snaps.iter().flat_map(|s| s.notes.iter()).any(|n| n.contains("checksum at the end decides"));
    assert!(said, "no note that the file was finished from another link");
}

/// With a checksum, a spare that is another file gives a wrong file, and the end says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn with_a_checksum_a_spare_that_is_another_file_is_caught_at_the_end() {
    let size = 6 * MIB;
    let sum = Checksum::parse(&format!(
        "sha256:{}",
        confluo_engine::hash::bytes_digest(confluo_engine::hash::Algorithm::Sha256, &content(8, size))
    ))
    .unwrap();
    let a = Server::local(Behavior { size, seed: 8, rate_total: Some(MIB), ..Default::default() }).await;
    let b = Server::local(Behavior {
        size,
        seed: 8,
        corrupt_at: Some(5 * MIB),
        corrupt_count: u32::MAX,
        ..Default::default()
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let urls = [a.url(), b.url()];
    let mut sp = spec(dir.path(), &urls);
    sp.checksum = Some(sum);
    let job = tokio::spawn(async move { run(sp).await });
    tokio::time::sleep(Duration::from_millis(1200)).await;
    a.behavior(|x| {
        x.fail_status = Some(503);
        x.fail_count = u32::MAX;
    });
    let r = job.await.unwrap();
    assert!(
        matches!(r.result, Err(Error::Integrity { .. })),
        "a wrong file was called completed: {:?}",
        r.result
    );
}

/// Shared by the two runs that have much done when the first link dies.
struct Big {
    a: Server,
    dir: tempfile::TempDir,
    job: tokio::task::JoinHandle<Run>,
    commands: watch::Sender<Command>,
    other_link: Arc<AtomicBool>,
}

const BIG: u64 = 128 * MIB;

async fn big(restart_on_spare: bool) -> Big {
    let a = Server::local(Behavior { size: BIG, seed: 8, rate_total: Some(12 * MIB), ..Default::default() })
        .await;
    // Another file from 10 MiB on, a place the first link has served long before it dies.
    let b = Server::local(Behavior {
        size: BIG,
        seed: 8,
        corrupt_at: Some(10 * MIB),
        corrupt_count: u32::MAX,
        ..Default::default()
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let urls = [a.url(), b.url()];
    let (_rtx, rrx) = watch::channel(vec![Route::system()]);
    let (commands, crx) = watch::channel(Command::Run);
    let done = Arc::new(AtomicU64::new(0));
    let other_link = Arc::new(AtomicBool::new(false));
    let (d2, o2) = (done.clone(), other_link.clone());
    let sp = spec(dir.path(), &urls);
    let config = Config { restart_on_spare, ..cfg() };
    let job = tokio::spawn(async move {
        let _keep = b;
        let mut snaps = Vec::new();
        let result = download(sp, config, rrx, crx, &mut |s| {
            d2.store(s.done, Ordering::Relaxed);
            if s.other_link {
                o2.store(true, Ordering::Relaxed);
            }
            snaps.push(s);
        })
        .await;
        Run { result, snaps }
    });
    // Past 64 MiB done, the first link goes down for good.
    let t = std::time::Instant::now();
    while done.load(Ordering::Relaxed) < 66 * MIB {
        assert!(t.elapsed() < Duration::from_secs(60), "never reached 66 MiB");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    a.behavior(|x| {
        x.fail_status = Some(503);
        x.fail_count = u32::MAX;
    });
    Big { a, dir, job, commands, other_link }
}

/// Much is done: the spare does not take over by itself. The person is told it is ready, the file
/// stays unfinished, and the button (`Command::OtherLink`) starts again from zero on it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn with_much_done_the_spare_waits_for_the_person_and_the_button_starts_again() {
    let b = big(false).await;
    let t = std::time::Instant::now();
    while !b.other_link.load(Ordering::Relaxed) {
        assert!(
            t.elapsed() < Duration::from_secs(30),
            "the person was never told that another link is ready"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(!b.job.is_finished(), "the spare took over without being asked");
    b.commands.send(Command::OtherLink).unwrap();
    let r = tokio::time::timeout(Duration::from_secs(60), b.job).await.expect("did not finish").unwrap();
    let Ok(Outcome::Completed { path, .. }) = &r.result else { panic!("not completed: {:?}", r.result) };
    assert!(std::fs::read(path).unwrap() == flipped(8, BIG, 10 * MIB), "the first link's bytes were kept");
    let _ = (b.a, b.dir);
}

/// The same with the option that says "start again at once" (`--restart-on-other-link`).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn with_the_option_the_spare_starts_again_at_once_whatever_is_done() {
    let b = big(true).await;
    let r = tokio::time::timeout(Duration::from_secs(60), b.job).await.expect("did not finish").unwrap();
    let Ok(Outcome::Completed { path, .. }) = &r.result else { panic!("not completed: {:?}", r.result) };
    assert!(std::fs::read(path).unwrap() == flipped(8, BIG, 10 * MIB), "the first link's bytes were kept");
    let _ = (b.a, b.dir);
}
