//! Shared helpers of the integration tests that run whole downloads.
#![allow(dead_code)]

use std::path::Path;
use std::time::Duration;

use confluo_engine::sched::SchedConfig;
use confluo_engine::{Command, Config, Error, Outcome, Route, Snapshot, Spec, download};
use confluo_testsrv::content;
use tokio::sync::watch;
use url::Url;

pub const MIB: u64 = 1 << 20;

pub fn cfg() -> Config {
    Config {
        stall_timeout: Duration::from_secs(1),
        sched: SchedConfig {
            min_piece: 64 * 1024,
            first_piece: 128 * 1024,
            min_steal: 64 * 1024,
            target_secs: 1.0,
            min_steal_eta_secs: 1.0,
            equal_split: false,
            ..Default::default()
        },
        write_chunk: 64 * 1024,
        journal_interval: Duration::from_millis(100),
        tick: Duration::from_millis(50),
        give_up_after: Some(Duration::from_secs(20)),
        ..Default::default()
    }
}

pub fn spec(dir: &Path, urls: &[String]) -> Spec {
    Spec {
        urls: urls.iter().map(|u| Url::parse(u).unwrap()).collect(),
        dir: dir.to_path_buf(),
        file_name: None,
        headers: Vec::new(),
        checksum: None,
        minisign_key: None,
    }
}

pub struct Run {
    pub result: Result<Outcome, Error>,
    pub snaps: Vec<Snapshot>,
}

pub async fn run_with(spec: Spec, cfg: Config) -> Run {
    let (_rtx, rrx) = watch::channel(vec![Route::system()]);
    let (_ctx, crx) = watch::channel(Command::Run);
    let mut snaps = Vec::new();
    let result = download(spec, cfg, rrx, crx, &mut |s| snaps.push(s)).await;
    Run { result, snaps }
}

pub async fn run(spec: Spec) -> Run {
    run_with(spec, cfg()).await
}

/// The finished file's path, after checking its bytes against the server's `seed`.
pub fn assert_file(run: &Run, seed: u64, size: u64) -> std::path::PathBuf {
    let Ok(Outcome::Completed { path, size: got, .. }) = &run.result else {
        panic!("not completed: {:?}", run.result)
    };
    assert_eq!(*got, size);
    assert!(std::fs::read(path).unwrap() == content(seed, size), "file content differs");
    path.clone()
}
