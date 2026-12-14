//! Who made it: what is shown for a Sigstore bundle, a GitHub attestation, a minisign
//! signature and an Authenticode signature, and what must never be shown as a proof.

mod support;

use std::collections::HashMap;

use confluo_engine::proof::signed::{self, Attest, Inputs, KeyFrom};
use confluo_engine::proof::sigstore::{self, Outcome, Repo};
use confluo_engine::proof::{Finding, Kind, Proof, minisign};
use confluo_engine::{Config, Outcome as Done};
use confluo_testsrv::{Behavior, Server};
use sha2::{Digest, Sha256};
use support::*;
use url::Url;

const CLI_BUNDLE: &[u8] = include_bytes!("data/github/cli-checksums.bundle.sn");
const CLI_FILE: &[u8] = include_bytes!("data/github/cli-checksums.txt");
const COSIGN_BUNDLE: &[u8] = include_bytes!("data/sigstore/cosign-v3-blob.sigstore.json");
const COSIGN_FILE: &[u8] = include_bytes!("data/sigstore/cosign-v3-blob.txt");
const PRIVATE_ATTESTATION: &[u8] = include_bytes!("data/sigstore/github-private-attestation.sigstore.json");

// Test vectors of the minisign project: a signature over the four bytes "test".
const MINISIGN_KEY: &str = "RWQf6LRCGA9i53mlYecO4IzT51TGPpvWucNSCh1CBM0QTaLn73Y7GFO3";
const MINISIGN_SIG: &str = "untrusted comment: signature from minisign secret key
RUQf6LRCGA9i559r3g7V1qNyJDApGip8MfqcadIgT9CuhV3EMhHoN1mGTkUidF/z7SrlQgXdy8ofjb7bNJJylDOocrCo8KLzZwo=
trusted comment: timestamp:1556193335\tfile:test
y/rUw2y8/hOUYjZU71eHp/Wo1KZ40fGy2VJEDl34XMJM+TX48Ss/17u3IvIfbVR1FkZZSNCisQbuQY+bHwhEBg==";

fn hex_sha(b: &[u8]) -> String {
    Sha256::digest(b).iter().map(|x| format!("{x:02x}")).collect()
}

fn cli_bundle() -> Vec<u8> {
    sigstore::unpack(CLI_BUNDLE).expect("the recorded bundle unpacks")
}

fn repo(o: &str, n: &str) -> Repo {
    Repo { owner: o.into(), name: n.into() }
}

fn has(f: &[Finding], kind: Kind, words: &str) -> bool {
    f.iter().any(|f| f.kind == kind && f.text.contains(words))
}

// ---- Sigstore, with data recorded from the real service ----

#[test]
fn a_real_github_release_record_shows_the_repository_that_published_the_file() {
    let out = sigstore::verify(&cli_bundle(), &hex_sha(CLI_FILE), Some(&repo("cli", "cli")));
    assert_eq!(out, Outcome::Published { repo: "cli/cli".into() });
}

#[test]
fn the_same_attestation_is_no_proof_for_another_repository() {
    for other in [repo("someone", "else"), repo("cli", "cli-fork"), repo("cl", "cli")] {
        let out = sigstore::verify(&cli_bundle(), &hex_sha(CLI_FILE), Some(&other));
        assert!(matches!(out, Outcome::OtherSigner { .. }), "{other:?}: {out:?}");
    }
    // The link names no repository: still nothing that is a proof.
    let out = sigstore::verify(&cli_bundle(), &hex_sha(CLI_FILE), None);
    assert!(matches!(out, Outcome::OtherSigner { .. }), "{out:?}");
}

#[test]
fn the_attestation_is_not_a_proof_for_other_bytes() {
    let mut other = CLI_FILE.to_vec();
    other[0] ^= 1;
    let out = sigstore::verify(&cli_bundle(), &hex_sha(&other), Some(&repo("cli", "cli")));
    assert_eq!(out, Outcome::OtherBytes);
}

#[test]
fn a_cut_off_a_huge_and_an_empty_bundle_are_not_checked() {
    let b = cli_bundle();
    for cut in [10, b.len() / 2, b.len() - 3] {
        let out = sigstore::verify(&b[..cut], &hex_sha(CLI_FILE), Some(&repo("cli", "cli")));
        assert!(matches!(out, Outcome::NotChecked(_)), "cut at {cut}: {out:?}");
    }
    let huge = vec![b' '; sigstore::MAX_BUNDLE_BYTES + 1];
    assert!(matches!(sigstore::verify(&huge, &hex_sha(CLI_FILE), None), Outcome::NotChecked(_)));
    assert!(matches!(sigstore::verify(b"", &hex_sha(CLI_FILE), None), Outcome::NotChecked(_)));
}

#[test]
fn a_bundle_made_by_a_person_is_never_a_proof_for_a_repository() {
    let sha = hex_sha(COSIGN_FILE);
    let out = sigstore::verify(COSIGN_BUNDLE, &sha, Some(&repo("cli", "cli")));
    assert!(!matches!(out, Outcome::Built { .. } | Outcome::Published { .. }), "{out:?}");
    let mut changed = COSIGN_FILE.to_vec();
    changed.push(b'!');
    let out = sigstore::verify(COSIGN_BUNDLE, &hex_sha(&changed), None);
    assert!(
        !matches!(out, Outcome::Built { .. } | Outcome::Published { .. } | Outcome::OtherSigner { .. }),
        "{out:?}"
    );
}

/// A bundle from GitHub's own private instance needs a root this version does not carry: it
/// is not checked, and never passed.
#[test]
fn a_bundle_of_a_root_this_version_does_not_carry_is_not_checked() {
    let out = sigstore::verify(PRIVATE_ATTESTATION, &"ab".repeat(32), Some(&repo("cli", "cli")));
    assert!(matches!(out, Outcome::NotChecked(_) | Outcome::OtherBytes), "{out:?}");
    assert!(!matches!(out, Outcome::Built { .. } | Outcome::Published { .. }));
}

// ---- the sentences ----

fn github_link() -> Url {
    Url::parse("https://github.com/cli/cli/releases/download/v2.107.0/gh_2.107.0_checksums.txt").unwrap()
}

fn inputs<'a>(path: &'a std::path::Path, link: &'a Url, attest: Attest) -> Inputs<'a> {
    Inputs {
        path,
        name: "gh_2.107.0_checksums.txt",
        link,
        sha256: None,
        beside_bundle: None,
        beside_minisig: None,
        key: None,
        lookups: true,
        attest,
    }
}

#[test]
fn the_sentence_for_a_github_attestation_says_what_was_shown_and_no_more() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("gh_2.107.0_checksums.txt");
    std::fs::write(&path, CLI_FILE).unwrap();
    let link = github_link();
    let sha = hex_sha(CLI_FILE);
    let mut i = inputs(&path, &link, Attest::Bundles(vec![cli_bundle()]));
    i.sha256 = Some(&sha);
    let f = signed::findings(&i);
    assert_eq!(f.len(), 1, "{f:?}");
    assert_eq!(f[0].kind, Kind::Signed);
    assert_eq!(
        f[0].text,
        "Published as a release of the repository cli/cli on GitHub, as GitHub's own signed release record shows."
    );
    assert!(!f[0].text.to_lowercase().contains("safe"));
}

#[test]
fn an_attestation_of_another_repository_is_said_to_be_no_proof() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("x.txt");
    std::fs::write(&path, CLI_FILE).unwrap();
    let link = Url::parse("https://github.com/impostor/tool/releases/download/v1/x.txt").unwrap();
    let sha = hex_sha(CLI_FILE);
    let mut i = inputs(&path, &link, Attest::Bundles(vec![cli_bundle()]));
    i.sha256 = Some(&sha);
    i.name = "x.txt";
    let f = signed::findings(&i);
    assert!(!f.iter().any(|f| f.kind == Kind::Signed), "{f:?}");
    assert!(has(&f, Kind::NotChecked, "not by the repository impostor/tool the link names"), "{f:?}");
}

#[test]
fn bytes_that_do_not_match_a_bundle_beside_the_file_are_a_plain_warning() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("x.txt");
    std::fs::write(&path, b"changed").unwrap();
    let link = github_link();
    let sha = hex_sha(b"changed");
    let bundle = cli_bundle();
    let mut i = inputs(&path, &link, Attest::NotAsked);
    i.sha256 = Some(&sha);
    i.name = "x.txt";
    i.beside_bundle = Some(&bundle);
    let f = signed::findings(&i);
    assert!(has(&f, Kind::Broken, "for other bytes than this file"), "{f:?}");
}

#[test]
fn a_refusing_github_is_not_checked_and_no_attestation_is_normal() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("x.txt");
    std::fs::write(&path, b"x").unwrap();
    let link = github_link();
    let mut i = inputs(
        &path,
        &link,
        Attest::Problem("GitHub refused the question (too many today from this address)".into()),
    );
    i.name = "x.txt";
    let f = signed::findings(&i);
    assert!(has(&f, Kind::NotChecked, "Not checked: GitHub refused the question"), "{f:?}");
    let mut none = inputs(&path, &link, Attest::Absent);
    none.name = "x.txt";
    assert!(signed::findings(&none).is_empty(), "no attestation is not a warning");
}

// ---- minisign ----

#[test]
fn a_minisign_signature_with_the_key_you_entered_is_said_so_and_other_bytes_are_a_warning() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file.bin");
    std::fs::write(&path, b"test").unwrap();
    let link = Url::parse("https://example.org/file.bin").unwrap();
    let mut i = inputs(&path, &link, Attest::NotAsked);
    i.name = "file.bin";
    i.beside_minisig = Some(MINISIGN_SIG.as_bytes());
    i.key = Some((MINISIGN_KEY, KeyFrom::Entered));
    let f = signed::findings(&i);
    assert_eq!(f, vec![Finding::new(Kind::Signed, "Signed with the key you entered.")]);
    i.key = Some((MINISIGN_KEY, KeyFrom::Pinned("example.org".into())));
    assert!(has(&signed::findings(&i), Kind::Signed, "Signed with the key you pinned for example.org."));

    std::fs::write(&path, b"tesT").unwrap();
    let f = signed::findings(&i);
    assert!(has(&f, Kind::Broken, "the bytes were changed after signing"), "{f:?}");
    assert!(!f.iter().any(|f| f.kind == Kind::Signed));
}

#[test]
fn a_signature_by_another_key_or_a_cut_one_is_not_checked_never_passed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file.bin");
    std::fs::write(&path, b"test").unwrap();
    // The key of another publisher: a different key id.
    let other = "RWTAzxEyiqIH6khqHBw8P0NtkzTlYvEc7FkqfqVAOAYhs1Z5Chd4oZ+t";
    assert_eq!(
        minisign::verify(MINISIGN_SIG.as_bytes(), other, &path),
        minisign::Outcome::NotChecked("the signature was made with another key than the one given".into())
    );
    for cut in [0, 30, MINISIGN_SIG.len() / 2] {
        let out = minisign::verify(&MINISIGN_SIG.as_bytes()[..cut], MINISIGN_KEY, &path);
        assert!(matches!(out, minisign::Outcome::NotChecked(_)), "cut {cut}: {out:?}");
    }
    let huge = vec![b'a'; minisign::MAX_SIGNATURE_BYTES + 1];
    assert!(matches!(minisign::verify(&huge, MINISIGN_KEY, &path), minisign::Outcome::NotChecked(_)));
    assert!(matches!(
        minisign::verify(MINISIGN_SIG.as_bytes(), "not a key", &path),
        minisign::Outcome::NotChecked(_)
    ));
}

#[test]
fn a_key_is_the_typed_one_else_the_one_pinned_for_that_site_and_a_bad_key_is_ignored() {
    let link = Url::parse("https://Example.ORG/a/file.bin").unwrap();
    let pins = vec![("example.org".to_string(), MINISIGN_KEY.to_string())];
    assert_eq!(
        signed::resolve_key(None, &pins, &link),
        Some((MINISIGN_KEY.to_string(), KeyFrom::Pinned("example.org".into())))
    );
    assert_eq!(signed::resolve_key(Some(MINISIGN_KEY), &[], &link).unwrap().1, KeyFrom::Entered);
    assert_eq!(signed::resolve_key(Some("garbage"), &[], &link), None);
    let other = Url::parse("https://other.example/file.bin").unwrap();
    assert_eq!(signed::resolve_key(None, &pins, &other), None, "a pin is for one site only");
    assert_eq!(
        signed::resolve_key(Some("garbage"), &pins, &link).unwrap().1,
        KeyFrom::Pinned("example.org".into())
    );
}

// ---- through the whole download ----

fn docs(list: &[(&str, Vec<u8>)]) -> HashMap<String, Vec<u8>> {
    list.iter().map(|(k, v)| ((*k).to_string(), v.clone())).collect()
}

fn proof_of(r: &Run) -> Proof {
    match &r.result {
        Ok(Done::Completed { proof, .. }) => proof.clone(),
        other => panic!("not completed: {other:?}"),
    }
}

fn cfg_lookups() -> Config {
    Config { lookups: true, ..cfg() }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_bundle_beside_a_file_from_an_unknown_publisher_is_never_shown_as_a_proof() {
    let (size, seed) = (MIB, 101);
    let srv = Server::local(Behavior {
        size,
        seed,
        documents: docs(&[("/file.sigstore.json", COSIGN_BUNDLE.to_vec())]),
        ..Default::default()
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let r = run_with(spec(dir.path(), &[srv.url()]), cfg_lookups()).await;
    assert_file(&r, seed, size);
    let p = proof_of(&r);
    assert!(!p.findings.iter().any(|f| f.kind == Kind::Signed), "{p:?}");
    // The bundle is for other bytes than this file, which a stranger's file cannot be.
    assert!(
        p.findings
            .iter()
            .any(|f| matches!(f.kind, Kind::Broken | Kind::NotChecked) && f.text.contains("Sigstore")),
        "{p:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unsigned_file_is_normal_and_a_key_with_no_signature_file_is_said() {
    let (size, seed) = (MIB, 102);
    let srv = Server::local(Behavior { size, seed, ..Default::default() }).await;
    let dir = tempfile::tempdir().unwrap();
    let r = run_with(spec(dir.path(), &[srv.url()]), cfg_lookups()).await;
    let p = proof_of(&r);
    assert!(!p.findings.iter().any(|f| matches!(f.kind, Kind::Signed | Kind::Broken)), "{p:?}");
    assert!(p.findings.iter().any(|f| f.kind == Kind::Nothing), "{p:?}");

    let dir2 = tempfile::tempdir().unwrap();
    let mut s = spec(dir2.path(), &[srv.url()]);
    s.minisign_key = Some(MINISIGN_KEY.into());
    let r = run_with(s, cfg_lookups()).await;
    let p = proof_of(&r);
    assert!(has(&p.findings, Kind::NotChecked, "no signature file was found beside the file"), "{p:?}");
    assert!(!p.findings.iter().any(|f| f.kind == Kind::Nothing), "{p:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_signature_for_other_bytes_is_a_warning_through_the_whole_download() {
    let (size, seed) = (MIB, 103);
    let srv = Server::local(Behavior {
        size,
        seed,
        documents: docs(&[("/file.minisig", MINISIGN_SIG.as_bytes().to_vec())]),
        ..Default::default()
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let mut s = spec(dir.path(), &[srv.url()]);
    s.minisign_key = Some(MINISIGN_KEY.into());
    let r = run_with(s, cfg_lookups()).await;
    assert_file(&r, seed, size);
    let p = proof_of(&r);
    assert!(has(&p.findings, Kind::Broken, "checked with the key you entered"), "{p:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_new_requests_stay_off_with_the_switch_and_carry_nothing_of_the_link() {
    let (size, seed) = (MIB, 104);
    let srv = Server::local(Behavior {
        size,
        seed,
        token: Some("s3cret".into()),
        documents: docs(&[
            ("/file.sigstore.json", COSIGN_BUNDLE.to_vec()),
            ("/file.minisig", MINISIGN_SIG.as_bytes().to_vec()),
        ]),
        ..Default::default()
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let mut s = spec(dir.path(), &[format!("{}?t=s3cret", srv.url())]);
    s.headers = vec![("Cookie".into(), "session=abc".into())];
    s.minisign_key = Some(MINISIGN_KEY.into());
    let _ = run_with(s, cfg_lookups()).await;
    let seen = srv.stats().seen.lock().unwrap().clone();
    let asked: Vec<&String> =
        seen.iter().filter(|l| l.contains(".sigstore.json") || l.contains(".minisig")).collect();
    assert_eq!(asked.len(), 2, "{seen:?}");
    for l in asked {
        assert!(l.contains("cookie=false") && l.contains("auth=false") && !l.contains("s3cret"), "{l}");
    }
    let before = srv.stats().seen.lock().unwrap().len();
    let dir2 = tempfile::tempdir().unwrap();
    let mut s2 = spec(dir2.path(), &[format!("{}?t=s3cret", srv.url())]);
    s2.minisign_key = Some(MINISIGN_KEY.into());
    let _ = run_with(s2, Config { lookups: false, ..cfg() }).await;
    let after = srv.stats().seen.lock().unwrap().clone();
    assert!(after[before..].iter().all(|l| l.starts_with("/file?t=s3cret")), "{:?}", &after[before..]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn github_is_asked_with_the_hash_only_and_a_refusal_is_worded() {
    use confluo_engine::proof::lookup;
    let srv =
        Server::local(Behavior { fail_paths: [("/attest".to_string(), 429)].into(), ..Default::default() })
            .await;
    let api = Url::parse(&format!("http://{}/attest", srv.addr)).unwrap();
    let opts = lookup::options_for(&confluo_engine::http::RequestOptions::default());
    let got = lookup::attestations(&repo("o", "r"), &"ab".repeat(32), Some(&api), None, &opts).await;
    assert_eq!(got, Attest::Problem("GitHub refused the question (too many today from this address)".into()));
    // An inline bundle in the answer is picked up as it is.
    let inline = format!(r#"{{"attestations":[{{"bundle":{}}}]}}"#, String::from_utf8(cli_bundle()).unwrap());
    let srv2 = Server::local(Behavior {
        documents: docs(&[("/attest", inline.into_bytes())]),
        ..Default::default()
    })
    .await;
    let api2 = Url::parse(&format!("http://{}/attest", srv2.addr)).unwrap();
    let got = lookup::attestations(&repo("cli", "cli"), &hex_sha(CLI_FILE), Some(&api2), None, &opts).await;
    let Attest::Bundles(b) = got else { panic!("{got:?}") };
    assert_eq!(b.len(), 1);
    assert_eq!(
        sigstore::verify(&b[0], &hex_sha(CLI_FILE), Some(&repo("cli", "cli"))),
        Outcome::Published { repo: "cli/cli".into() }
    );
}

// ---- Authenticode ----

#[cfg(windows)]
mod windows {
    use confluo_engine::proof::authenticode::{self, Verdict};
    use std::path::{Path, PathBuf};

    /// A program carrying an embedded signature, copied out of the way: never the owner's own file.
    fn signed_program(dir: &Path) -> Option<PathBuf> {
        for c in [r"C:\Program Files\Python314\python.exe", r"C:\Program Files\dotnet\dotnet.exe"] {
            let from = Path::new(c);
            if from.exists() {
                let to = dir.join("signed-program.exe");
                std::fs::copy(from, &to).ok()?;
                return Some(to);
            }
        }
        None
    }

    #[test]
    fn a_file_without_a_signature_says_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("own.exe");
        std::fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
        assert_eq!(authenticode::check(&exe, false), Some(Verdict::Unsigned));
        let text = dir.path().join("notes.exe");
        std::fs::write(&text, b"not a program").unwrap();
        assert!(matches!(authenticode::check(&text, false), Some(Verdict::Unsigned | Verdict::Unknown)));
    }

    #[test]
    fn bytes_changed_after_signing_are_a_plain_warning() {
        let dir = tempfile::tempdir().unwrap();
        let Some(p) = signed_program(dir.path()) else { return eprintln!("no signed program here: skipped") };
        let mut b = std::fs::read(&p).unwrap();
        b[2000] ^= 0xff;
        std::fs::write(&p, b).unwrap();
        match authenticode::check(&p, false) {
            Some(Verdict::Broken { why, .. }) => {
                assert!(why.contains("changed after it was signed"), "{why}")
            }
            other => panic!("{other:?}"),
        }
    }

    /// With the lookup switch off Windows may use only its own cache: the answer is a signature
    /// that holds, or "not checked" with the reason, and never a warning for an honest file.
    #[test]
    fn an_untouched_signed_program_is_signed_or_not_checked_never_a_warning() {
        let dir = tempfile::tempdir().unwrap();
        let Some(p) = signed_program(dir.path()) else { return eprintln!("no signed program here: skipped") };
        match authenticode::check(&p, false) {
            Some(Verdict::Signed { subject }) => assert!(!subject.is_empty()),
            Some(Verdict::NotChecked { why, .. }) => {
                assert!(why.contains("revoked") || why.contains("turned off"), "{why}")
            }
            other => panic!("{other:?}"),
        }
    }

    /// Real service, one program: Windows asks the certificate authority about revocation.
    #[test]
    #[ignore = "asks the network (Windows contacts the certificate authority)"]
    fn windows_checks_a_real_signed_program_online() {
        let dir = tempfile::tempdir().unwrap();
        let Some(p) = signed_program(dir.path()) else { return };
        println!("{:?}", authenticode::check(&p, true));
    }

    #[test]
    fn windows_that_does_not_answer_in_time_is_not_checked() {
        let dir = tempfile::tempdir().unwrap();
        let Some(p) = signed_program(dir.path()) else { return };
        let v = authenticode::check_within(&p, true, std::time::Duration::from_nanos(1));
        assert!(matches!(v, Some(Verdict::NotChecked { .. }) | Some(Verdict::Signed { .. })));
    }
}
