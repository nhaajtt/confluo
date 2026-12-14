//! Networks behind one router share one budget of connections.

mod support;

use std::sync::Arc;
use std::sync::atomic::Ordering;

use confluo_engine::limit::Limiter;
use confluo_engine::{Command, Route, download};
use confluo_testsrv::{Behavior, Server};
use support::*;
use tokio::sync::watch;

fn route(id: &str, uplink: Option<&str>) -> Route {
    Route {
        id: id.into(),
        label: id.into(),
        bind: None,
        limiter: Arc::new(Limiter::new(0)),
        uplink: uplink.map(Into::into),
    }
}

async fn peak(uplinks: [Option<&str>; 2]) -> usize {
    let srv =
        Server::local(Behavior { size: 8 * MIB, seed: 9, rate_per_conn: Some(MIB), ..Default::default() })
            .await;
    let dir = tempfile::tempdir().unwrap();
    let mut c = cfg();
    c.conns_initial = 4;
    c.conns_max = 6;
    let (_r, rrx) = watch::channel(vec![route("a", uplinks[0]), route("b", uplinks[1])]);
    let (_c, crx) = watch::channel(Command::Run);
    let out = download(spec(dir.path(), &[srv.url()]), c, rrx, crx, &mut |_| {}).await;
    assert!(out.is_ok(), "{out:?}");
    srv.stats().peak_active.load(Ordering::Relaxed)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_networks_behind_one_router_share_one_budget() {
    let apart = peak([None, None]).await;
    let shared = peak([Some("192.168.1.1"), Some("192.168.1.1")]).await;
    assert!(apart >= 8, "without a shared router both networks open their own: {apart}");
    // The server may still count a response the downloader has already closed, so
    // one over the budget of six is not a breach.
    assert!(shared <= 7, "behind one router the two share six connections, saw {shared}");
}
