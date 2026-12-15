//! Review: the PC is held awake from the start of `download()` to its end. A download whose
//! server answers 503 for ever never ends (`give_up_after` is `None` unless a caller sets it),
//! so the hold never ends either, with nothing being downloaded.

mod support;

use std::time::Duration;

use confluo_engine::{Command, Phase, Route, download};
use confluo_testsrv::{Behavior, Server};
use support::*;
use tokio::sync::watch;

/// `holders()` counts for the whole process: the tests of this file take turns.
static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn review_a_download_that_only_retries_keeps_the_pc_awake() {
    let _turn = TURN.lock().await;
    let a = Server::local(Behavior {
        size: MIB,
        fail_status: Some(503),
        fail_count: u32::MAX,
        ..Default::default()
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let mut config = cfg();
    config.give_up_after = None;
    let (_rtx, rrx) = watch::channel(vec![Route::system()]);
    let (ctx, crx) = watch::channel(Command::Run);
    let spec = spec(dir.path(), &[a.url()]);
    let job = tokio::spawn(async move {
        let mut phases = Vec::new();
        let r = download(spec, config, rrx, crx, &mut |s| phases.push(s.phase)).await;
        (r.is_ok(), phases)
    });
    tokio::time::sleep(Duration::from_secs(4)).await;
    let holding = confluo_engine::awake::holders();
    ctx.send(Command::Cancel).unwrap();
    let (_, phases) = job.await.unwrap();
    let retrying = phases.iter().any(|p| matches!(p, Phase::Retrying | Phase::WaitingForNetwork));
    assert!(retrying, "the test did not reach the retry state: {phases:?}");
    assert_eq!(holding, 0, "{holding} holder(s) keep the PC awake while the download only retries");
}

/// The hold lasts while bytes move and for `awake_for` after the last one: a download that got 2 MiB
/// and then only stalls and retries holds the PC at the start and lets it go a moment later.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_pc_is_held_while_bytes_move_and_let_go_after_they_stop() {
    let _turn = TURN.lock().await;
    let a = Server::local(Behavior {
        size: 8 * MIB,
        rate_per_conn: Some(MIB),
        stall_after: Some(2 * MIB),
        stall_count: u32::MAX,
        ..Default::default()
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let mut config = cfg();
    config.give_up_after = None;
    config.awake_for = Duration::from_millis(400);
    let (_rtx, rrx) = watch::channel(vec![Route::system()]);
    let (ctx, crx) = watch::channel(Command::Run);
    let spec = spec(dir.path(), &[a.url()]);
    let job = tokio::spawn(async move { download(spec, config, rrx, crx, &mut |_| {}).await.is_ok() });
    tokio::time::sleep(Duration::from_millis(800)).await;
    let while_moving = confluo_engine::awake::holders();
    // Every connection stalls after 2 MiB (about 2 s at 1 MiB/s), then nothing moves any more.
    tokio::time::sleep(Duration::from_secs(8)).await;
    let after = confluo_engine::awake::holders();
    ctx.send(Command::Cancel).unwrap();
    let _ = job.await.unwrap();
    assert_eq!(while_moving, 1, "not held while bytes move");
    assert_eq!(after, 0, "still held {after} after nothing moved for longer than awake_for");
}
