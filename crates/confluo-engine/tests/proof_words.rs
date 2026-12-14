//! What is said about who made a file: the words, read together, and the rules that keep a
//! sentence from claiming more than was shown.

mod support;

use std::collections::HashMap;

use confluo_engine::proof::authenticode::{self, Verdict};
use confluo_engine::proof::signed::{self, Attest, Inputs, KeyFrom};
use confluo_engine::proof::sigstore::{self, Made, Repo};
use confluo_engine::proof::{Finding, Kind, lookup, minisign};
use confluo_engine::{Config, Error};
use confluo_testsrv::{Behavior, Proxy, Server};
use sha2::{Digest, Sha256};
use support::*;
use url::Url;

const CLI_BUNDLE: &[u8] = include_bytes!("data/github/cli-checksums.bundle.sn");
const CLI_FILE: &[u8] = include_bytes!("data/github/cli-checksums.txt");
const COSIGN_BUNDLE: &[u8] = include_bytes!("data/sigstore/cosign-v3-blob.sigstore.json");
const MINISIGN_KEY: &str = "RWQf6LRCGA9i53mlYecO4IzT51TGPpvWucNSCh1CBM0QTaLn73Y7GFO3";
const MINISIGN_SIG: &str = "untrusted comment: signature from minisign secret key
RUQf6LRCGA9i559r3g7V1qNyJDApGip8MfqcadIgT9CuhV3EMhHoN1mGTkUidF/z7SrlQgXdy8ofjb7bNJJylDOocrCo8KLzZwo=
trusted comment: timestamp:1556193335\tfile:test
y/rUw2y8/hOUYjZU71eHp/Wo1KZ40fGy2VJEDl34XMJM+TX48Ss/17u3IvIfbVR1FkZZSNCisQbuQY+bHwhEBg==";

fn hex_sha(b: &[u8]) -> String {
    Sha256::digest(b).iter().map(|x| format!("{x:02x}")).collect()
}

fn cli_bundle() -> Vec<u8> {
    sigstore::unpack(CLI_BUNDLE).unwrap()
}

fn repo(o: &str, n: &str) -> Repo {
    Repo { owner: o.into(), name: n.into() }
}

fn docs(list: &[(&str, Vec<u8>)]) -> HashMap<String, Vec<u8>> {
    list.iter().map(|(k, v)| ((*k).to_string(), v.clone())).collect()
}

fn base<'a>(path: &'a std::path::Path, link: &'a Url, attest: Attest) -> Inputs<'a> {
    Inputs {
        path,
        name: "x.txt",
        link,
        sha256: None,
        beside_bundle: None,
        beside_minisig: None,
        key: None,
        lookups: true,
        attest,
        minisign_done: None,
    }
}

// ---- 3: what a workflow's signature says ----

/// A bundle shell with a signed statement of the given predicate type (the signature is not
/// looked at: `made_by` is only called for a bundle that already verified).
fn statement_bundle(predicate_type: &str) -> Vec<u8> {
    use base64::Engine as _;
    let st = serde_json::json!({"_type": "https://in-toto.io/Statement/v1", "predicateType": predicate_type,
        "subject": [{"name": "a", "digest": {"sha256": "ab"}}]});
    let payload = base64::engine::general_purpose::STANDARD.encode(serde_json::to_vec(&st).unwrap());
    serde_json::to_vec(&serde_json::json!({"dsseEnvelope": {"payload": payload, "payloadType": "application/vnd.in-toto+json"}}))
        .unwrap()
}

#[test]
fn only_a_build_provenance_is_worded_as_built() {
    assert_eq!(sigstore::made_by(&statement_bundle("https://slsa.dev/provenance/v1")), Made::Provenance);
    assert_eq!(sigstore::made_by(&statement_bundle("https://slsa.dev/provenance/v0.2")), Made::Provenance);
    // A real record from GitHub's release service: a statement, not a build.
    let Made::Statement(kind) = sigstore::made_by(&cli_bundle()) else {
        panic!("the release record is a statement")
    };
    assert!(kind.contains("release"), "{kind}");
    // A real signature over the bare file, with no statement.
    assert_eq!(sigstore::made_by(COSIGN_BUNDLE), Made::Bare);
    assert_eq!(sigstore::made_by(b"not json"), Made::Bare);
    let Made::Statement(t) = sigstore::made_by(&statement_bundle("https://example.org/tested/v1")) else {
        panic!()
    };
    assert_eq!(t, "https://example.org/tested/v1");

    let r = "o/r";
    let (a, built) = signed::built_line(r, &Made::Provenance);
    let (b, attested) = signed::built_line(r, &Made::Statement("https://example.org/tested/v1".into()));
    let (c, bare) = signed::built_line(r, &Made::Bare);
    assert!(a > b && b > c, "built wins over attested, attested over a bare signature");
    assert!(built.starts_with("Built by the repository o/r"), "{built}");
    assert!(
        attested.starts_with("Attested by a workflow of the repository o/r") && !attested.contains("Built")
    );
    assert!(attested.contains("https://example.org/tested/v1"), "{attested}");
    assert!(bare.starts_with("Signed by a workflow of the repository o/r") && !bare.contains("Built"));
}

// ---- 4: the release record and its tag ----

fn cli_findings(link: &str, bundles: Vec<Vec<u8>>) -> Vec<Finding> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("x.txt");
    std::fs::write(&path, CLI_FILE).unwrap();
    let link = Url::parse(link).unwrap();
    let sha = hex_sha(CLI_FILE);
    let mut i = base(&path, &link, Attest::Bundles(bundles));
    i.sha256 = Some(&sha);
    signed::findings(&i)
}

#[test]
fn a_release_record_names_its_tag_and_a_link_to_another_tag_gets_no_proof() {
    let f = cli_findings("https://github.com/cli/cli/releases/download/v2.107.0/x.txt", vec![cli_bundle()]);
    assert_eq!(f.len(), 1, "{f:?}");
    assert_eq!(
        f[0].text,
        "Published in release v2.107.0 of the repository cli/cli on GitHub, as GitHub's own signed release record shows."
    );
    // A link to "latest" names no tag, so the record's own tag is said.
    let f = cli_findings("https://github.com/cli/cli/releases/latest/download/x.txt", vec![cli_bundle()]);
    assert!(f[0].text.starts_with("Published in release v2.107.0 of"), "{f:?}");
    // An old file under a new name: the record is for another release than the link names.
    let f = cli_findings("https://github.com/cli/cli/releases/download/v9.9.9/x.txt", vec![cli_bundle()]);
    assert!(!f.iter().any(|f| f.kind == Kind::Signed), "{f:?}");
    assert!(
        f.iter().any(|f| f.kind == Kind::NotChecked
            && f.text.contains("release v2.107.0")
            && f.text.contains("the link names release v9.9.9")
            && f.text.contains("not a proof for this link")),
        "{f:?}"
    );
}

#[test]
fn with_several_attestations_all_are_looked_at_and_what_holds_is_said() {
    // A bundle of someone else first, the release record second: the record is still found.
    let f = cli_findings(
        "https://github.com/cli/cli/releases/download/v2.107.0/x.txt",
        vec![COSIGN_BUNDLE.to_vec(), cli_bundle()],
    );
    assert_eq!(f.iter().filter(|f| f.kind == Kind::Signed).count(), 1, "{f:?}");
    assert!(f[0].text.starts_with("Published in release"), "{f:?}");
    // Only the first eight of an answer are looked at.
    assert_eq!(sigstore::MAX_ATTESTATIONS, 8);
}

// ---- 5 and 6: what Windows says, and a name nobody vouches for ----

fn lines(v: Verdict) -> Vec<Finding> {
    signed::authenticode_lines(v)
}

const UNTRUSTED: u32 = 0x800B_0109;
const EXPIRED: u32 = 0x800B_0101;
const DISTRUST: u32 = 0x800B_0111;
const NOT_TRUSTED: u32 = 0x800B_0004;

fn said(code: u32, name: Option<&str>) -> Vec<Finding> {
    lines(authenticode::classify(code as i32, 0, name.map(str::to_owned), true))
}

#[test]
fn windows_saying_no_is_a_plain_warning_not_a_gap() {
    for code in [DISTRUST, NOT_TRUSTED] {
        let f = said(code, Some("Example Corp"));
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].kind, Kind::Broken, "{f:?}");
        assert!(f[0].text.contains("Windows does not trust the publisher of this signature"), "{f:?}");
    }
}

#[test]
fn a_name_nobody_vouches_for_is_never_signed_by() {
    let f = said(UNTRUSTED, Some("Microsoft Corporation"));
    assert_eq!(
        f[0].text,
        "It carries a signature that names itself Microsoft Corporation, but no authority Windows trusts stands behind it."
    );
    assert_ne!(f[0].kind, Kind::Signed);
    let f = said(EXPIRED, Some("Microsoft Corporation"));
    assert!(
        f[0].text.starts_with("It carries a signature that names itself Microsoft Corporation, but"),
        "{f:?}"
    );
    assert!(f.iter().all(|f| f.kind == Kind::NotChecked && !f.text.contains("Signed by")));
    // No name could be read: nothing is claimed about one.
    let f = said(UNTRUSTED, None);
    assert!(f[0].text.starts_with("It carries a signature, but"), "{f:?}");
}

/// A certificate made here, signing a script: Windows must not call its holder a signer.
#[cfg(windows)]
#[test]
fn a_certificate_nobody_vouches_for_is_not_a_signer_in_windows_either() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("make.ps1");
    std::fs::write(
        &script,
        r#"param($f)
$rsa = [System.Security.Cryptography.RSA]::Create(2048)
$req = New-Object System.Security.Cryptography.X509Certificates.CertificateRequest("CN=Microsoft Corporation", $rsa, [System.Security.Cryptography.HashAlgorithmName]::SHA256, [System.Security.Cryptography.RSASignaturePadding]::Pkcs1)
$oids = New-Object System.Security.Cryptography.OidCollection; [void]$oids.Add((New-Object System.Security.Cryptography.Oid("1.3.6.1.5.5.7.3.3")))
$req.CertificateExtensions.Add((New-Object System.Security.Cryptography.X509Certificates.X509EnhancedKeyUsageExtension($oids,$false)))
$cert = $req.CreateSelfSigned([DateTimeOffset]::UtcNow.AddDays(-2), [DateTimeOffset]::UtcNow.AddDays(30))
$pfx = $cert.Export([System.Security.Cryptography.X509Certificates.X509ContentType]::Pfx, "x")
$c2 = New-Object System.Security.Cryptography.X509Certificates.X509Certificate2($pfx, "x", [System.Security.Cryptography.X509Certificates.X509KeyStorageFlags]::EphemeralKeySet)
[void](Set-AuthenticodeSignature -FilePath $f -Certificate $c2)
"#,
    )
    .unwrap();
    let target = dir.path().join("installer.ps1");
    std::fs::write(&target, "Write-Output 'hello'\r\n").unwrap();
    let made = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(&script)
        .arg("-f")
        .arg(&target)
        .output();
    let Ok(out) = made else { return eprintln!("no PowerShell: skipped") };
    if !out.status.success() || !std::fs::read_to_string(&target).unwrap_or_default().contains("SIG # Begin")
    {
        return eprintln!(
            "could not make a signed script here: skipped ({:?} {})",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let v = authenticode::check(&target, false).unwrap();
    let f = signed::authenticode_lines(v.clone());
    assert!(matches!(v, Verdict::Unvouched { .. }), "{v:?}");
    assert!(
        f[0].text
            .starts_with("It carries a signature that names itself Microsoft Corporation, but no authority"),
        "{f:?}"
    );
    assert!(f.iter().all(|f| f.kind != Kind::Signed));
}

// ---- 7: every sentence, together ----

#[test]
fn every_sentence_reads_aloud() {
    let mut all: Vec<String> = Vec::new();
    for code in [
        0x800B_0100u32,
        0x8009_6010,
        0x8009_6004,
        0x800B_010C,
        0x800B_0101,
        0x8009_2013,
        0x8009_2012,
        0x800B_0109,
        0x800B_010A,
        DISTRUST,
        NOT_TRUSTED,
        0x800B_0106,
        0x8009_6005,
        0x8007_0005,
    ] {
        for last in [0u32, 0x8009_2002] {
            for name in [Some("Example Corp".to_string()), None] {
                let v = authenticode::classify(code as i32, last, name, true);
                all.extend(signed::authenticode_lines(v).into_iter().map(|f| f.text));
            }
        }
    }
    all.extend(
        signed::authenticode_lines(Verdict::Signed { subject: "Example Corp".into() })
            .into_iter()
            .map(|f| f.text),
    );
    for made in [Made::Provenance, Made::Statement("https://example.org/x/v1".into()), Made::Bare] {
        all.push(signed::built_line("o/r", &made).1);
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("x.txt");
    std::fs::write(&path, CLI_FILE).unwrap();
    let link = Url::parse("https://github.com/cli/cli/releases/download/v2.107.0/x.txt").unwrap();
    let sha = hex_sha(CLI_FILE);
    let legacy = legacy_signature();
    let cut = b"untrusted comment: x\nRWQ".to_vec();
    for from in [KeyFrom::Entered, KeyFrom::Pinned("example.org".into())] {
        for lookups in [true, false] {
            for sig in [None, Some(MINISIGN_SIG.as_bytes().to_vec()), Some(legacy.clone()), Some(cut.clone())]
            {
                let mut i = base(&path, &link, Attest::NotAsked);
                i.sha256 = Some(&sha);
                i.lookups = lookups;
                i.key = Some((MINISIGN_KEY, from.clone()));
                i.beside_minisig = sig.as_deref();
                all.extend(signed::findings(&i).into_iter().map(|f| f.text));
            }
        }
    }
    for att in [
        Attest::Problem("GitHub refused the question (too many today from this address)".into()),
        Attest::Bundles(vec![cli_bundle()]),
        Attest::Bundles(vec![COSIGN_BUNDLE.to_vec()]),
    ] {
        let mut i = base(&path, &link, att);
        i.sha256 = Some(&sha);
        all.extend(signed::findings(&i).into_iter().map(|f| f.text));
    }
    all.sort();
    all.dedup();
    for s in &all {
        println!("{s}");
        assert!(s.ends_with('.'), "no full stop: {s}");
        assert!(
            !s.contains("  ") && !s.contains(", but it carries") && !s.contains("you gave the key"),
            "{s}"
        );
        assert!(!s.contains("a signature that it") && !s.contains("signature, but it carries"), "{s}");
        assert!(s.chars().next().unwrap().is_uppercase(), "{s}");
    }
}

// ---- 8: Windows is given time by size and the owner can still move the file ----

#[cfg(windows)]
#[test]
fn the_file_can_be_moved_renamed_and_opened_while_windows_reads_it() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.bin");
    std::fs::write(&a, b"bytes").unwrap();
    let held = authenticode::open_shared(&a).unwrap();
    let b = dir.path().join("b.bin");
    std::fs::rename(&a, &b).expect("a rename while the handle is held");
    assert_eq!(std::fs::read(&b).unwrap(), b"bytes");
    let _again = std::fs::File::open(&b).unwrap();
    std::fs::remove_file(&b).expect("a delete while the handle is held");
    drop(held);
}

// ---- 9: minisign ----

/// The same bytes as a signature in minisign's old format (algorithm "Ed" instead of "ED").
fn legacy_signature() -> Vec<u8> {
    use base64::Engine as _;
    let b64 = base64::engine::general_purpose::STANDARD;
    let mut lines: Vec<String> = MINISIGN_SIG.lines().map(str::to_owned).collect();
    let mut raw = b64.decode(&lines[1]).unwrap();
    raw[0] = b'E';
    raw[1] = b'd';
    lines[1] = b64.encode(raw);
    lines.join("\n").into_bytes()
}

#[test]
fn the_old_minisign_format_is_named_as_not_read() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test");
    std::fs::write(&path, b"test").unwrap();
    let minisign::Outcome::NotChecked(why) = minisign::verify(&legacy_signature(), MINISIGN_KEY, &path)
    else {
        panic!("the old format must not be checked")
    };
    assert_eq!(why, "it was made in minisign's old format, which Confluo does not read");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn with_a_key_the_signature_is_asked_for_in_every_file_of_a_folder() {
    let srv = Server::local(Behavior { size: 64 * 1024, seed: 311, ..Default::default() }).await;
    for n in 0..6 {
        let dir = tempfile::tempdir().unwrap();
        let mut s = spec(dir.path(), &[srv.url()]);
        s.minisign_key = Some(MINISIGN_KEY.into());
        let r = run_with(s, Config { lookups: true, ..cfg() }).await;
        let Ok(confluo_engine::Outcome::Completed { proof, .. }) = &r.result else {
            panic!("{:?}", r.result)
        };
        assert!(
            proof.findings.iter().any(|f| f.text.contains("no signature file was found beside the file")),
            "file {n}: {proof:?}"
        );
    }
    let seen = srv.stats().seen.lock().unwrap().clone();
    assert_eq!(seen.iter().filter(|l| l.contains(".minisig")).count(), 6, "{seen:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_signature_that_does_not_hold_for_a_key_you_gave_keeps_the_file_aside_before_it_has_its_name() {
    let (size, seed) = (64 * 1024, 312);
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
    let r = run_with(s, Config { lookups: true, ..cfg() }).await;
    let Err(e @ Error::SignatureMismatch { kept: Some(k), .. }) = &r.result else { panic!("{:?}", r.result) };
    assert!(k.to_string_lossy().ends_with("file.does-not-match") && k.exists(), "{k:?}");
    assert!(!dir.path().join("file").exists(), "the file got its name before the check");
    assert_eq!(
        e.to_string(),
        "the file does not match the signature beside it, checked with the key you entered"
    );
    // A signature nobody asked to be checked is only said, as before.
    let dir2 = tempfile::tempdir().unwrap();
    let r = run_with(spec(dir2.path(), &[srv.url()]), Config { lookups: true, ..cfg() }).await;
    assert!(matches!(r.result, Ok(confluo_engine::Outcome::Completed { .. })), "{:?}", r.result);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn with_lookups_off_and_a_key_given_it_says_it_was_not_checked_and_why() {
    let srv = Server::local(Behavior { size: 64 * 1024, seed: 313, ..Default::default() }).await;
    let dir = tempfile::tempdir().unwrap();
    let mut s = spec(dir.path(), &[srv.url()]);
    s.minisign_key = Some(MINISIGN_KEY.into());
    let r = run_with(s, Config { lookups: false, ..cfg() }).await;
    let Ok(confluo_engine::Outcome::Completed { proof, .. }) = &r.result else { panic!("{:?}", r.result) };
    let f = proof.findings.iter().find(|f| f.text.contains("minisign key")).expect("a line about the key");
    assert_eq!(f.kind, Kind::NotChecked);
    assert_eq!(
        f.text,
        "Not checked: you entered a minisign key for this download, but looking things up is turned off, so no signature file was asked for."
    );
}

// ---- 10: whose digest ----

#[test]
fn a_digest_of_a_store_names_the_store() {
    let e = Error::Integrity {
        expected: "ab".into(),
        actual: "cd".into(),
        whose: Some("GitHub".into()),
        kept: None,
    };
    assert_eq!(e.to_string(), "GitHub lists another hash for this file: it lists ab, the file has cd");
    let e = Error::Integrity { expected: "ab".into(), actual: "cd".into(), whose: None, kept: None };
    assert_eq!(e.to_string(), "the file does not match its checksum: expected ab, got cd");
}

// ---- 11: the questions about attestations obey the same rules as the download ----

fn api(srv: &Server) -> Url {
    Url::parse(&format!("http://{}/attest", srv.addr)).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_question_to_github_obeys_post_quantum_only() {
    let srv = Server::local(Behavior::default()).await;
    let opts = lookup::options_for(&confluo_engine::http::RequestOptions {
        post_quantum_only: true,
        ..Default::default()
    });
    let got = lookup::attestations(&repo("o", "r"), &"ab".repeat(32), Some(&api(&srv)), None, &opts).await;
    assert!(matches!(got, Attest::Problem(_)), "{got:?}");
    assert!(srv.stats().seen.lock().unwrap().is_empty(), "a request went out that was not post-quantum");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_question_to_github_goes_through_the_proxy_when_there_is_one() {
    let srv = Server::local(Behavior::default()).await;
    let proxy = Proxy::start(None).await;
    let mut target = confluo_engine::proxy::ProxyTarget::parse(&proxy.url()).unwrap();
    target = target.with_login("u", "p");
    let base = confluo_engine::http::RequestOptions {
        proxy: Some(std::sync::Arc::new(confluo_engine::proxy::Proxies::fixed(target, Vec::new()))),
        ..Default::default()
    };
    let opts = lookup::options_for(&base);
    let url = Url::parse(&format!("http://attest.example.test:{}/attest", srv.addr.port())).unwrap();
    let _ = lookup::attestations(&repo("o", "r"), &"ab".repeat(32), Some(&url), None, &opts).await;
    let (tunnels, forwards) = proxy.counts();
    assert!(forwards + tunnels > 0, "the question did not use the proxy");
    assert!(proxy.targets().iter().any(|t| t.contains("attest.example.test")), "{:?}", proxy.targets());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_question_to_github_leaves_only_by_the_network_it_was_given() {
    let srv = Server::local(Behavior::default()).await;
    let dead = confluo_net::BindSpec {
        index: 0x00FF_FFF0,
        name: "nope0".into(),
        v4: Some([203, 0, 113, 9].into()),
        v6: None,
    };
    let opts = lookup::options_for(&confluo_engine::http::RequestOptions::default());
    let got =
        lookup::attestations(&repo("o", "r"), &"ab".repeat(32), Some(&api(&srv)), Some(&dead), &opts).await;
    assert!(matches!(got, Attest::Problem(_)), "{got:?}");
    assert!(srv.stats().seen.lock().unwrap().is_empty(), "the question left by another network");
}
