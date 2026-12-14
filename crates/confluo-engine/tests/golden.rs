//! State left behind by the released 0.3.0 (made by that version with the server of this
//! crate's tests, see `tests/golden/0.3.0`): the list, a partial file and its journal.
//! The current version must open it, resume from the journal and finish byte-exact.

use std::path::Path;
use std::time::Duration;

use confluo_engine::manager::{Manager, Status};
use confluo_testsrv::{Behavior, Server, content};

const SIZE: u64 = 1 << 20;
const PORT: u16 = 48731;

fn copy_golden(state: &Path, files: &Path) {
    let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/0.3.0");
    // The recorded list names its folder as @FILES@, so it can live in any temporary folder.
    let list = std::fs::read_to_string(from.join("downloads.json")).unwrap();
    let escaped = serde_json::to_string(files.to_str().unwrap()).unwrap();
    let list = list.replace("@FILES@", &escaped[1..escaped.len() - 1]);
    std::fs::write(state.join("downloads.json"), list).unwrap();
    for name in ["half.bin.confluo", "half.bin.confluo-journal"] {
        std::fs::copy(from.join(name), files.join(name)).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn state_written_by_0_3_0_resumes_byte_exact() {
    // The recorded links name this port (the journal holds a digest of the link), so it
    // cannot move. Another program holding it makes the test wait, then fail: it must
    // never pass without having tested anything.
    let mut tries = 0;
    let srv = loop {
        match Server::start(
            ([127, 0, 0, 1], PORT).into(),
            Behavior { size: SIZE, seed: 4242, ..Default::default() },
        )
        .await
        {
            Ok(srv) => break srv,
            Err(e) => {
                tries += 1;
                assert!(tries < 100, "port {PORT} stayed taken for 10 s ({e}); free it and run again");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    };
    let state = tempfile::tempdir().unwrap();
    let files = tempfile::tempdir().unwrap();
    copy_golden(state.path(), files.path());
    let m = Manager::open(state.path(), files.path()).unwrap();

    let list = m.list();
    assert_eq!(list.len(), 3, "{list:#?}");
    assert_eq!(list[0].status, Status::Completed);
    assert_eq!(list[1].status, Status::Paused);
    assert_eq!(list[2].status, Status::Paused);
    let half = list[1].id;
    m.resume(half);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while m.list()[1].status != Status::Completed {
        assert!(tokio::time::Instant::now() < deadline, "{:#?}", m.list());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(std::fs::read(files.path().join("half.bin")).unwrap(), content(4242, SIZE));
    // The journal's quarter was kept: the server was asked for the other three.
    let sent = srv.stats().body_bytes.load(std::sync::atomic::Ordering::Relaxed);
    assert!(sent <= SIZE - SIZE / 4 + 64 * 1024, "the recorded progress was not used: {sent} bytes sent");
    // Nothing of the old format is left half-converted on disk.
    let after = std::fs::read_to_string(state.path().join("downloads.json")).unwrap();
    assert!(after.contains("half.bin") && after.contains("later.bin") && after.contains("done.bin"));
}
