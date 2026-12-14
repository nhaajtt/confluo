//! The moments between the last byte and "who made it": the file is marked and finished
//! before the signer check, and a stop in that time never means a second download.

mod support;

use std::time::Duration;

use confluo_engine::manager::{Event, Manager, Networks, NewDownload, Settings, Status};
use confluo_engine::{Command, Outcome, Route, Snapshot};
use confluo_testsrv::{Behavior, Server, content};
use support::*;
use tokio::sync::watch;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_file_is_marked_and_final_before_the_signer_check_starts() {
    let (size, seed) = (MIB, 301);
    let srv = Server::local(Behavior { size, seed, ..Default::default() }).await;
    let dir = tempfile::tempdir().unwrap();
    let mut s = spec(dir.path(), &[srv.url()]);
    s.file_name = Some("program.exe".into());
    let (_rtx, rrx) = watch::channel(vec![Route::system()]);
    let (_ctx, crx) = watch::channel(Command::Run);
    let mut seen: Vec<String> = Vec::new();
    let mut at_placed: Option<(bool, bool, bool, u64)> = None;
    let folder = dir.path().to_path_buf();
    let result = confluo_engine::download(s, cfg(), rrx, crx, &mut |snap: Snapshot| {
        if let Some(path) = &snap.placed {
            let mark = {
                let mut stream = path.as_os_str().to_owned();
                stream.push(":Zone.Identifier");
                // Only Windows has the mark; elsewhere the question does not arise.
                !cfg!(windows) || std::fs::read_to_string(stream).is_ok_and(|t| t.contains("ZoneId=3"))
            };
            let journal_gone = std::fs::read_dir(&folder)
                .unwrap()
                .flatten()
                .all(|e| !e.file_name().to_string_lossy().contains(".confluo"));
            let part_gone = !std::fs::read_dir(&folder)
                .unwrap()
                .flatten()
                .any(|e| e.file_name().to_string_lossy().ends_with(".confluo"));
            at_placed = Some((mark, journal_gone, part_gone, std::fs::metadata(path).unwrap().len()));
        }
        seen.push(format!("{:?}", snap.phase));
    })
    .await;
    assert!(matches!(result, Ok(Outcome::Completed { .. })), "{result:?}");
    let (mark, journal_gone, part_gone, len) = at_placed.expect("the finished file was announced");
    assert!(mark, "the mark from the Internet was not on the file when the signer check began");
    assert!(journal_gone && part_gone, "the journal or the part file still existed");
    assert_eq!(len, size);
}

fn settings(dir: &std::path::Path) -> Settings {
    Settings {
        download_dir: dir.into(),
        max_concurrent: 1,
        networks: Networks::System,
        ..Settings::default()
    }
}

/// What the list on disk holds when the program stops after the file is in place and before the
/// lines about who made it are done: the row is still "running", and knows where the file is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_after_the_file_is_in_place_is_finished_on_the_next_start_never_a_second_download() {
    let (size, seed) = (MIB, 302);
    let srv = Server::local(Behavior { size, seed, ..Default::default() }).await;
    let state = tempfile::tempdir().unwrap();
    let files = tempfile::tempdir().unwrap();
    let m = Manager::open(state.path(), files.path()).unwrap();
    m.set_settings(settings(files.path()));
    let mut events = m.subscribe();
    let id = m
        .add(NewDownload {
            urls: vec![srv.url()],
            file_name: Some("setup.exe".into()),
            ..NewDownload::default()
        })
        .unwrap();
    // The list as it was written when the file was announced as placed.
    let list = state.path().join("downloads.json");
    let mut at_placed: Option<String> = None;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        let ev = tokio::time::timeout_at(deadline, events.recv()).await.expect("no event").unwrap();
        if let Event::Item(item) = ev {
            if item.id == id && item.snapshot.as_ref().is_some_and(|s| s.placed.is_some()) {
                at_placed = std::fs::read_to_string(&list).ok();
            }
            if item.status == Status::Completed {
                break;
            }
        }
    }
    let at_placed = at_placed.expect("the finished file was announced while the row still ran");
    let v: serde_json::Value = serde_json::from_str(&at_placed).unwrap();
    assert!(v["items"][0]["path"].is_string(), "the saved row does not know where the file is: {at_placed}");

    // Make it the list a stop at that moment leaves: running, no lines yet.
    let mut v = v;
    v["items"][0]["status"] = "running".into();
    v["items"][0]["finished_at"] = serde_json::Value::Null;
    v["items"][0]["proof"] = serde_json::json!({ "findings": [] });
    let state2 = tempfile::tempdir().unwrap();
    std::fs::write(state2.path().join("downloads.json"), serde_json::to_vec(&v).unwrap()).unwrap();
    drop(m);
    let again = Manager::open(state2.path(), files.path()).unwrap();
    again.set_settings(settings(files.path()));
    tokio::time::sleep(Duration::from_millis(600)).await;
    let rows = again.list();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].status, Status::Completed, "{rows:#?}");
    assert!(
        rows[0].proof.findings.iter().any(|f| f.text.contains("closed before it had finished")),
        "{:?}",
        rows[0].proof
    );
    let names: Vec<String> = std::fs::read_dir(files.path())
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, vec!["setup.exe".to_string()], "a second copy or a leftover appeared: {names:?}");
    assert!(std::fs::read(files.path().join("setup.exe")).unwrap() == content(seed, size));
}

/// The file the row names was moved away meanwhile: the row is not called finished, the
/// download goes on as it would have.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_row_whose_file_is_gone_is_not_called_finished() {
    let srv = Server::local(Behavior { size: MIB, seed: 303, ..Default::default() }).await;
    let state = tempfile::tempdir().unwrap();
    let files = tempfile::tempdir().unwrap();
    let m = Manager::open(state.path(), files.path()).unwrap();
    m.set_settings(settings(files.path()));
    m.add(NewDownload { urls: vec![srv.url()], file_name: Some("a.bin".into()), ..NewDownload::default() })
        .unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while !m.list().iter().all(|i| i.status == Status::Completed) {
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let mut v: serde_json::Value =
        serde_json::from_slice(&std::fs::read(state.path().join("downloads.json")).unwrap()).unwrap();
    v["items"][0]["status"] = "running".into();
    v["items"][0]["path"] =
        serde_json::Value::String(files.path().join("moved-away.bin").to_string_lossy().into());
    let state2 = tempfile::tempdir().unwrap();
    std::fs::write(state2.path().join("downloads.json"), serde_json::to_vec(&v).unwrap()).unwrap();
    let again = Manager::open(state2.path(), files.path()).unwrap();
    assert_ne!(again.list()[0].status, Status::Completed);
}
