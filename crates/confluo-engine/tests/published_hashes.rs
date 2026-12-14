//! Hashes a publisher lists beside a file: what is believed, what is said under the file,
//! and what the lookups may and may not carry.

mod support;

use std::collections::HashMap;

use confluo_engine::proof::{Kind, Proof};
use confluo_engine::{Config, Outcome};
use confluo_testsrv::{Behavior, Server, content};
use sha2::{Digest, Sha256};
use support::*;

fn sha(seed: u64, size: u64) -> String {
    Sha256::digest(content(seed, size)).iter().map(|b| format!("{b:02x}")).collect()
}

fn cfg_lookups() -> Config {
    Config { lookups: true, ..cfg() }
}

fn proof_of(r: &Run) -> Proof {
    match &r.result {
        Ok(Outcome::Completed { proof, .. }) => proof.clone(),
        other => panic!("not completed: {other:?}"),
    }
}

fn docs(list: &[(&str, String)]) -> HashMap<String, Vec<u8>> {
    list.iter().map(|(k, v)| ((*k).to_string(), v.clone().into_bytes())).collect()
}

fn has(p: &Proof, kind: Kind, words: &str) -> bool {
    p.findings.iter().any(|f| f.kind == kind && f.text.contains(words))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_hash_beside_the_file_proves_a_whole_transfer_and_says_no_more() {
    let (size, seed) = (MIB, 11);
    let srv = Server::local(Behavior {
        size,
        seed,
        documents: docs(&[("/file.sha256", format!("{}  file\n", sha(seed, size)))]),
        ..Default::default()
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let r = run_with(spec(dir.path(), &[srv.url()]), cfg_lookups()).await;
    assert_file(&r, seed, size);
    let p = proof_of(&r);
    assert!(has(&p, Kind::MatchesSameServer, "not who made it"), "{p:?}");
    assert!(
        !p.findings.iter().any(|f| f.kind == Kind::Matches),
        "a same-server hash is not a publisher's proof"
    );
    assert!(!p.findings.iter().any(|f| f.text.to_lowercase().contains("safe")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_line_for_this_file_is_used_not_the_first_line() {
    let (size, seed) = (MIB, 12);
    let list = format!("{}  other.bin\n{}  file\n", "ab".repeat(32), sha(seed, size));
    let srv = Server::local(Behavior {
        size,
        seed,
        documents: docs(&[("/SHA256SUMS", list)]),
        ..Default::default()
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let r = run_with(spec(dir.path(), &[srv.url()]), cfg_lookups()).await;
    assert!(has(&proof_of(&r), Kind::MatchesSameServer, "SHA256SUMS"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_list_that_names_only_other_files_leaves_nothing_to_check_against() {
    let (size, seed) = (MIB, 13);
    let list = format!("{}  other.bin\n", sha(seed, size));
    let srv = Server::local(Behavior {
        size,
        seed,
        documents: docs(&[("/SHA256SUMS", list)]),
        ..Default::default()
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let r = run_with(spec(dir.path(), &[srv.url()]), cfg_lookups()).await;
    assert_file(&r, seed, size);
    let p = proof_of(&r);
    assert!(has(&p, Kind::Nothing, "Nothing to check it against."), "{p:?}");
    assert!(!p.findings.iter().any(|f| matches!(f.kind, Kind::Matches | Kind::MatchesSameServer)));
}

/// A stale list is reported as a difference; the honest person who downloaded a file the
/// publisher updated a moment ago still gets the file.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_list_that_disagrees_is_shown_as_a_difference_and_the_file_is_kept() {
    let (size, seed) = (MIB, 14);
    let srv = Server::local(Behavior {
        size,
        seed,
        documents: docs(&[("/file.sha256", format!("{}  file\n", "cd".repeat(32)))]),
        ..Default::default()
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let r = run_with(spec(dir.path(), &[srv.url()]), cfg_lookups()).await;
    assert_file(&r, seed, size);
    let p = proof_of(&r);
    assert!(has(&p, Kind::Differs, "Does not match the hash listed in"), "{p:?}");
    assert!(!p.findings.iter().any(|f| matches!(f.kind, Kind::Matches | Kind::MatchesSameServer)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lookup_that_cannot_be_answered_is_said_and_the_download_still_finishes() {
    let (size, seed) = (MIB, 15);
    let srv = Server::local(Behavior {
        size,
        seed,
        fail_paths: [("/file.sha256".to_string(), 503), ("/SHA256SUMS".to_string(), 503)].into(),
        ..Default::default()
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let r = run_with(spec(dir.path(), &[srv.url()]), cfg_lookups()).await;
    assert_file(&r, seed, size);
    let p = proof_of(&r);
    assert!(has(&p, Kind::NotChecked, "Not checked"), "{p:?}");
    // Nobody knows that nothing exists when the question could not be asked, so it is not said.
    assert!(!p.findings.iter().any(|f| f.kind == Kind::Nothing), "{p:?}");
    assert!(!p.findings.iter().any(|f| matches!(f.kind, Kind::Matches | Kind::MatchesSameServer)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn lookups_carry_nothing_of_the_link_and_stay_off_when_switched_off() {
    let (size, seed) = (MIB, 16);
    let srv = Server::local(Behavior {
        size,
        seed,
        token: Some("s3cret".into()),
        documents: docs(&[("/file.sha256", format!("{}  file\n", sha(seed, size)))]),
        ..Default::default()
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let mut s = spec(dir.path(), &[format!("{}?t=s3cret", srv.url())]);
    s.headers = vec![("Cookie".into(), "session=abc".into()), ("Authorization".into(), "Bearer x".into())];
    let r = run_with(s, cfg_lookups()).await;
    assert_file(&r, seed, size);
    let seen = srv.stats().seen.lock().unwrap().clone();
    let asked: Vec<&String> =
        seen.iter().filter(|l| !l.starts_with("/file?t=") && !l.starts_with("/file?")).collect();
    assert!(!asked.is_empty(), "{seen:?}");
    for l in &asked {
        assert!(l.contains("cookie=false") && l.contains("auth=false"), "{l}");
        assert!(!l.contains("s3cret"), "{l}");
    }
    // Off: no request but the file's own.
    let before = srv.stats().seen.lock().unwrap().len();
    let dir2 = tempfile::tempdir().unwrap();
    let mut s2 = spec(dir2.path(), &[format!("{}?t=s3cret", srv.url())]);
    s2.headers = vec![];
    let r2 = run_with(s2, Config { lookups: false, ..cfg() }).await;
    let p = proof_of(&r2);
    assert!(has(&p, Kind::Nothing, "turned off"), "{p:?}");
    let after = srv.stats().seen.lock().unwrap().clone();
    assert!(after[before..].iter().all(|l| l.starts_with("/file?t=s3cret")), "{:?}", &after[before..]);
}

fn meta4(name: &str, seed: u64, size: u64, piece: u64) -> String {
    let data = content(seed, size);
    let hashes: String = data
        .chunks(piece as usize)
        .map(|c| {
            format!(
                "<hash>{}</hash>",
                Sha256::digest(c).iter().map(|b| format!("{b:02x}")).collect::<String>()
            )
        })
        .collect();
    format!(
        r#"<?xml version="1.0"?><metalink xmlns="urn:ietf:params:xml:ns:metalink"><file name="{name}"><size>{size}</size>
<hash type="sha-256">{}</hash><pieces length="{piece}" type="sha-256">{hashes}</pieces></file></metalink>"#,
        sha(seed, size)
    )
}

/// One address sends a flipped byte; the Metalink's piece hashes find it, only that piece
/// is fetched again from the other address, and the words name the one that sent it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_bad_piece_is_fetched_again_and_the_sender_is_named() {
    let (size, seed) = (MIB, 21);
    let bad = Server::local(Behavior {
        size,
        seed,
        sha256_hex: Some(sha(seed, size)),
        corrupt_at: Some(0),
        corrupt_count: u32::MAX,
        documents: docs(&[("/file.meta4", meta4("file", seed, size, 128 * 1024))]),
        ..Default::default()
    })
    .await;
    let good =
        Server::local(Behavior { size, seed, sha256_hex: Some(sha(seed, size)), ..Default::default() }).await;
    let dir = tempfile::tempdir().unwrap();
    let r = run_with(spec(dir.path(), &[bad.url(), good.url()]), cfg_lookups()).await;
    assert_file(&r, seed, size);
    let p = proof_of(&r);
    let addr = bad.url().trim_start_matches("http://").trim_end_matches("/file").to_string();
    assert!(has(&p, Kind::Repaired, &addr), "the sender must be named: {p:?}");
    assert!(!p.findings.iter().any(|f| f.kind == Kind::Differs), "{p:?}");
}

/// When no other address can give the right bytes, the file is not made to look right.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_piece_that_cannot_be_repaired_is_reported_as_a_difference() {
    let (size, seed) = (MIB, 22);
    let bad = Server::local(Behavior {
        size,
        seed,
        corrupt_at: Some(5),
        corrupt_count: u32::MAX,
        documents: docs(&[("/file.meta4", meta4("file", seed, size, 128 * 1024))]),
        ..Default::default()
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let r = run_with(spec(dir.path(), &[bad.url()]), cfg_lookups()).await;
    let p = proof_of(&r);
    assert!(has(&p, Kind::Differs, "still do not match"), "{p:?}");
    assert!(!p.findings.iter().any(|f| matches!(f.kind, Kind::Matches | Kind::MatchesSameServer)), "{p:?}");
}
