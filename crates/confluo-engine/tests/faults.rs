//! Things that go wrong around a download: a handshake cut off, a route that swallows
//! packets, a part file another program holds at the moment it is renamed, a drive too
//! small or too limited. The ones that need a small or FAT32 volume are `#[ignore]` and
//! run by `scripts/volumes-test.sh` (Linux, root): they fail loudly without their volume.

mod support;

use std::time::{Duration, Instant};

use confluo_engine::{Error, tls};
use confluo_testsrv::{Behavior, Pki};
use support::*;
use tokio_rustls::rustls::pki_types::CertificateDer;

fn secure(pki: &Pki) -> confluo_engine::Config {
    let mut c = cfg();
    c.tls = Some(tls::client_config(vec![CertificateDer::from(pki.ca_der.clone())]));
    c.connect_timeout = Duration::from_secs(1);
    c
}

/// An interface that goes away in the middle of a handshake looks to the client like a reset.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn connections_reset_during_the_handshake_are_retried() {
    let pki = Pki::new("Test Root");
    let srv =
        pki.serve(Behavior { size: 3 * MIB, seed: 61, handshake_resets: 4, ..Default::default() }).await;
    let dir = tempfile::tempdir().unwrap();
    let r = run_with(spec(dir.path(), &[srv.https_url()]), secure(&pki)).await;
    assert_file(&r, 61, 3 * MIB);
}

/// ... or like silence, when the route swallows packets: the handshake times out, the
/// download goes on over another connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_handshake_that_never_answers_times_out_and_another_connection_finishes() {
    let pki = Pki::new("Test Root");
    let srv =
        pki.serve(Behavior { size: 3 * MIB, seed: 62, handshake_silent: 3, ..Default::default() }).await;
    let dir = tempfile::tempdir().unwrap();
    let began = Instant::now();
    let r = run_with(spec(dir.path(), &[srv.https_url()]), secure(&pki)).await;
    assert_file(&r, 62, 3 * MIB);
    assert!(began.elapsed() < Duration::from_secs(25), "{:?}", began.elapsed());
}

/// Another program (a virus scanner, an indexer) holds the finished part file open
/// without letting it be renamed. A short hold is waited out; a long one leaves the file
/// whole on disk for the next try, with a plain error.
#[cfg(windows)]
mod locked {
    use super::*;
    use std::os::windows::fs::OpenOptionsExt;

    /// Holds every `.confluo` file in `dir` open for reading, sharing read and write but not delete.
    fn hold(dir: std::path::PathBuf, for_how_long: Duration) -> std::thread::JoinHandle<bool> {
        std::thread::spawn(move || {
            let until = Instant::now() + Duration::from_secs(20);
            while Instant::now() < until {
                let part = std::fs::read_dir(&dir)
                    .ok()
                    .into_iter()
                    .flatten()
                    .flatten()
                    .map(|e| e.path())
                    .find(|p| p.extension().is_some_and(|x| x == "confluo"));
                if let Some(part) = part
                    && let Ok(f) = std::fs::OpenOptions::new().read(true).share_mode(1 | 2).open(&part)
                {
                    std::thread::sleep(for_how_long);
                    drop(f);
                    return true;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            false
        })
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_short_hold_on_the_part_file_is_waited_out() {
        let srv =
            confluo_testsrv::Server::local(Behavior { size: 2 * MIB, seed: 63, ..Default::default() }).await;
        let dir = tempfile::tempdir().unwrap();
        let held = hold(dir.path().to_path_buf(), Duration::from_millis(800));
        let r = run(spec(dir.path(), &[srv.url()])).await;
        assert!(held.join().unwrap(), "the test never got to hold the file");
        assert_file(&r, 63, 2 * MIB);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_long_hold_leaves_the_file_whole_and_a_retry_finishes_it() {
        let srv =
            confluo_testsrv::Server::local(Behavior { size: 2 * MIB, seed: 64, ..Default::default() }).await;
        let dir = tempfile::tempdir().unwrap();
        let held = hold(dir.path().to_path_buf(), Duration::from_secs(14));
        let first = run(spec(dir.path(), &[srv.url()])).await;
        assert!(held.join().unwrap());
        match &first.result {
            Ok(_) => panic!("the hold was meant to outlast the wait"),
            Err(Error::Disk(_)) => {
                // Nothing was lost: the second run completes from what is there.
                let again = run(spec(dir.path(), &[srv.url()])).await;
                assert_file(&again, 64, 2 * MIB);
            }
            Err(other) => panic!("a held file should be a disk error, not {other:?}"),
        }
    }
}

// ---- Volumes: run by scripts/volumes-test.sh ----

fn volume(var: &str) -> std::path::PathBuf {
    std::env::var_os(var)
        .unwrap_or_else(|| {
            panic!("{var} must name a folder on the volume this test is about; see scripts/volumes-test.sh")
        })
        .into()
}

/// A 4 MiB volume and a 24 MiB file whose size the server announces: refused before a byte is fetched.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs a small volume: scripts/volumes-test.sh"]
async fn a_full_volume_is_refused_up_front_with_the_numbers() {
    let dir = volume("CONFLUO_TINY_DIR");
    let srv =
        confluo_testsrv::Server::local(Behavior { size: 24 * MIB, seed: 65, ..Default::default() }).await;
    let r = run(spec(&dir, &[srv.url()])).await;
    match r.result {
        Err(Error::DiskFull { need, free }) => assert!(need > free),
        other => panic!("expected DiskFull, got {other:?}"),
    }
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0, "nothing may be left behind");
}

/// The size is not announced, so nothing can be checked up front: the disk fills while writing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs a small volume: scripts/volumes-test.sh"]
async fn a_volume_that_fills_while_writing_fails_plainly_and_does_not_hang() {
    let dir = volume("CONFLUO_TINY_DIR");
    let srv = confluo_testsrv::Server::local(Behavior {
        size: 24 * MIB,
        seed: 66,
        content_length: false,
        ranges: false,
        ..Default::default()
    })
    .await;
    let began = Instant::now();
    let r = run(spec(&dir, &[srv.url()])).await;
    assert!(began.elapsed() < Duration::from_secs(30), "took {:?}", began.elapsed());
    assert!(
        matches!(r.result, Err(Error::Disk(_)) | Err(Error::DiskFull { .. })),
        "expected a disk error, got {:?}",
        r.result
    );
}

/// A file of 4 GiB or more on FAT32 cannot exist: said before downloading, with the reason.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs a FAT32 volume: scripts/volumes-test.sh"]
async fn a_file_over_4_gib_on_fat32_is_refused_with_the_reason() {
    let dir = volume("CONFLUO_FAT32_DIR");
    // The server only announces the size; no byte of it is fetched.
    let srv =
        confluo_testsrv::Server::local(Behavior { size: 4 * 1024 * MIB + 1, seed: 67, ..Default::default() })
            .await;
    let r = run(spec(&dir, &[srv.url()])).await;
    match r.result {
        Err(Error::TooBigForDrive { size }) => assert_eq!(size, 4 * 1024 * MIB + 1),
        other => panic!("expected TooBigForDrive, got {other:?}"),
    }
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
}

/// Just under the limit works on FAT32 (a sparse start is impossible there, so this
/// writes for real): proves the limit is judged from the file system, not guessed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs a FAT32 volume: scripts/volumes-test.sh"]
async fn a_small_file_on_fat32_still_downloads() {
    let dir = volume("CONFLUO_FAT32_DIR");
    let srv =
        confluo_testsrv::Server::local(Behavior { size: 8 * MIB, seed: 68, ..Default::default() }).await;
    let r = run(spec(&dir, &[srv.url()])).await;
    assert_file(&r, 68, 8 * MIB);
}
