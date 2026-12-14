//! Sigstore bundles and GitHub attestations: who built a file, when the link says where
//! it should have been built.
//!
//! What is accepted as an identity is narrow and written in the README: for a link to a
//! GitHub release of `owner/name`, a bundle whose signing certificate was issued to a
//! GitHub Actions run (issuer `https://token.actions.githubusercontent.com`) of the
//! repository `https://github.com/owner/name`, that checks against the Sigstore public root
//! this program carries, whose transparency-log entry checks, and that was made for exactly
//! the bytes of this file. Anything else, a valid bundle for another file, another
//! repository or an unknown issuer included, is never shown as a proof for this file.
//!
//! The Sigstore roots are shipped inside the program and its hash is checked before every use;
//! nothing is fetched at run time. Everything a server sends is hostile input: size limits
//! before parsing, a fixed number of attestations looked at, no panic.

use std::sync::OnceLock;

use sigstore_trust_root::TrustedRoot;
use sigstore_types::{Bundle, Sha256Hash};
use sigstore_verify::{Error as Why, VerificationPolicy, Verifier};
use url::Url;

/// The trusted roots this program carries (certificate authorities, log and time-stamp keys):
/// the Sigstore public-good instance, and GitHub's own Sigstore instance, which signs the
/// attestations GitHub Actions makes today. Each is the one its operator publishes through its
/// TUF repository, copied when this version was made, with its SHA-256 recorded here.
const ROOTS: [(&str, &str, &str); 2] = [
    (
        "Sigstore",
        include_str!("../../assets/sigstore-trusted-root.json"),
        "6494e21ea73fa7ee769f85f57d5a3e6a08725eae1e38c755fc3517c9e6bc0b66",
    ),
    (
        "GitHub",
        include_str!("../../assets/sigstore-trusted-root-github.json"),
        "4e8b69449ee442962b292ec1826d30d88b38790a2c4a2c9df4ca1bffdfbd1d61",
    ),
];
/// The day the roots were copied: what "too old" is measured from.
pub const ROOT_DATE: &str = "2026-12-14";
/// A bundle is a few KiB; one over this is not one.
pub const MAX_BUNDLE_BYTES: usize = 256 * 1024;
/// At most this many attestations of an answer are looked at.
pub const MAX_ATTESTATIONS: usize = 8;
pub const GITHUB_ISSUER: &str = "https://token.actions.githubusercontent.com";

/// The repository a link says the file was built in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repo {
    pub owner: String,
    pub name: String,
}

impl Repo {
    pub fn slug(&self) -> String {
        format!("{}/{}", self.owner, self.name)
    }
}

fn plain(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 100
        && s != "."
        && s != ".."
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// The repository named by a GitHub release link, else `None`.
pub fn repo_of(link: &Url) -> Option<Repo> {
    if link.scheme() != "https"
        || link.port().is_some()
        || !link.host_str()?.eq_ignore_ascii_case("github.com")
    {
        return None;
    }
    let segs: Vec<&str> = link.path_segments()?.collect();
    match segs.as_slice() {
        [owner, name, "releases", ..] if plain(owner) && plain(name) => {
            Some(Repo { owner: (*owner).to_string(), name: (*name).to_string() })
        }
        _ => None,
    }
}

/// What a bundle came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Signed by a workflow of this repository on GitHub, for exactly this file. What the
    /// workflow said about the file is in `made`: only a build provenance says it built it.
    Built { repo: String, made: Made },
    /// GitHub's own signed release record: this file is an asset of a release of this
    /// repository, under this tag when the record names one. Says where it was published,
    /// not how it was built.
    Published { repo: String, tag: Option<String> },
    /// A valid bundle for this file, but its signer is not the one the link names (or the
    /// link names none): never a proof for this file.
    OtherSigner { who: String },
    /// The bundle is for other bytes than this file.
    OtherBytes,
    /// The signature in the bundle does not hold.
    BadSignature,
    /// It could not be checked, for this reason.
    NotChecked(String),
}

/// What a workflow's signed statement says about the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Made {
    /// A build provenance (SLSA, version 1 or 0.2): the workflow says it built the file.
    Provenance,
    /// Some other statement about the file (tested, scanned, listed ...), of this predicate type.
    Statement(String),
    /// A signature over the bare file, with no statement.
    Bare,
}

/// Reads what kind of statement a bundle that has already been verified carries.
pub fn made_by(bundle: &[u8]) -> Made {
    use base64::Engine as _;
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(bundle) else { return Made::Bare };
    let Some(payload) = v["dsseEnvelope"]["payload"].as_str() else { return Made::Bare };
    let kind = base64::engine::general_purpose::STANDARD
        .decode(payload)
        .ok()
        .and_then(|raw| serde_json::from_slice::<serde_json::Value>(&raw).ok())
        .and_then(|st| st["predicateType"].as_str().map(str::to_owned));
    match kind.as_deref() {
        Some("https://slsa.dev/provenance/v1" | "https://slsa.dev/provenance/v0.2") => Made::Provenance,
        Some(other) => Made::Statement(tidy(other).chars().take(120).collect()),
        None => Made::Statement("no type given".into()),
    }
}

fn roots() -> &'static [Result<TrustedRoot, String>] {
    static ROOTS_READ: OnceLock<Vec<Result<TrustedRoot, String>>> = OnceLock::new();
    ROOTS_READ.get_or_init(|| {
        use sha2::{Digest, Sha256};
        ROOTS
            .iter()
            .map(|(name, json, want)| {
                let got: String =
                    Sha256::digest(json.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
                if got != *want {
                    return Err(format!(
                        "the {name} root carried by this program does not match its recorded hash"
                    ));
                }
                TrustedRoot::from_json(json)
                    .map_err(|_| format!("the {name} root carried by this program cannot be read"))
            })
            .collect()
    })
}

/// Text from a certificate, shown as stated but without characters that hide or reorder text.
fn tidy(s: &str) -> String {
    super::authenticode::tidy_name(s)
}

fn too_old() -> String {
    format!(
        "its certificate or log entry did not check against the Sigstore root this version carries (from {ROOT_DATE}); a newer Confluo may carry newer keys"
    )
}

/// How a verification error is worded: a signature that does not hold is a warning; what
/// cannot be told with the root at hand is "not checked".
fn explain(e: &Why) -> Outcome {
    match e {
        Why::ArtifactMismatch { .. } => Outcome::OtherBytes,
        Why::SignatureInvalid { .. } => Outcome::BadSignature,
        Why::Certificate(_) | Why::TransparencyLog(_) | Why::Timestamp(_) => Outcome::NotChecked(too_old()),
        Why::InvalidBundle(_) | Why::UnsupportedBundle(_) | Why::Types(_) | Why::Bundle(_) => {
            Outcome::NotChecked("the bundle could not be read".into())
        }
        _ => Outcome::NotChecked("the bundle could not be checked".into()),
    }
}

/// Checks one bundle against the file (given by its SHA-256, 64 hex digits). `expect` is the
/// repository the link names, if it names one.
pub fn verify(bundle: &[u8], sha256_hex: &str, expect: Option<&Repo>) -> Outcome {
    if bundle.len() > MAX_BUNDLE_BYTES {
        return Outcome::NotChecked("the bundle is far larger than any real one".into());
    }
    let bundle_bytes = bundle;
    let parsed = std::str::from_utf8(bundle).ok().and_then(|t| Bundle::from_json(t).ok());
    let Some(bundle) = parsed else {
        return Outcome::NotChecked("the bundle could not be read".into());
    };
    let Ok(digest) = Sha256Hash::from_hex(sha256_hex) else {
        return Outcome::NotChecked("the file's hash is not known".into());
    };
    // GitHub's own certificate authority issues only to GitHub Actions and puts no issuer in
    // its certificates; the public-good one must state it.
    let base = |github: bool| {
        let policy = VerificationPolicy::any_identity();
        if expect.is_some() && !github { policy.require_issuer(GITHUB_ISSUER) } else { policy }
    };
    // The bundle names no root: it is checked against each in turn, and what is said is what
    // the first root that knows its keys says.
    let mut why_not = Outcome::NotChecked("none of the roots this program carries could be used".into());
    let mut found = None;
    for (at, root) in roots().iter().enumerate() {
        // GitHub's own instance keeps no public log: its proof of time is the signed time-stamp
        // of its time-stamping authority, which has to be there and to check.
        let github = at == 1;
        let policy = if github { base(true).skip_tlog_unsafe().skip_sct() } else { base(false) };
        let root = match root {
            Ok(r) => r,
            Err(m) => {
                why_not = Outcome::NotChecked(m.clone());
                continue;
            }
        };
        let Ok(verifier) = Verifier::new(root) else { continue };
        match verifier.verify(digest, &bundle, &policy) {
            Ok(r) => {
                if github && r.verified_timestamps().is_empty() {
                    return Outcome::NotChecked("the bundle carries no checked time-stamp".into());
                }
                found = Some((r, github));
                break;
            }
            Err(e) => match explain(&e) {
                // This root cannot say: the next one may know the keys.
                Outcome::NotChecked(m) => {
                    if m == too_old() || matches!(why_not, Outcome::NotChecked(_)) {
                        why_not = Outcome::NotChecked(m);
                    }
                }
                definite => return definite,
            },
        }
    }
    let Some((result, github)) = found else { return why_not };
    // Everything the crate reports about itself is checked again here: a proof needs the
    // certificate and the log entry both verified, not skipped.
    if !result.certificate_verified() || !(result.tlog_verified() || github) {
        return Outcome::NotChecked("the bundle did not carry everything that has to be checked".into());
    }
    let san = result.identity().map(|i| i.as_str().to_string()).unwrap_or_default();
    let claimed = result.certificate().and_then(|c| c.ci_claims.source_repository_uri.clone());
    let issuer = result.issuer().unwrap_or_default().to_string();
    // GitHub's release record: signed by GitHub itself, naming the release by its package url.
    if github && san == RELEASES_IDENTITY {
        let named = release_in(bundle_bytes);
        return match (expect, named) {
            (Some(want), Some((got, tag))) if got.eq_ignore_ascii_case(&want.slug()) => {
                Outcome::Published { repo: want.slug(), tag: tag.map(|t| tidy(&t)) }
            }
            (_, Some((got, _))) => Outcome::OtherSigner { who: tidy(&got) },
            (_, None) => Outcome::NotChecked("the release record does not name a repository".into()),
        };
    }
    match expect {
        Some(repo) => {
            let want = format!("https://github.com/{}/{}", repo.owner, repo.name);
            let by_repo = claimed.as_deref().is_some_and(|c| c.eq_ignore_ascii_case(&want));
            let by_workflow = san.starts_with("https://github.com/") && san.contains("/.github/workflows/");
            if (issuer == GITHUB_ISSUER || github) && by_repo && by_workflow {
                Outcome::Built { repo: repo.slug(), made: made_by(bundle_bytes) }
            } else {
                let who = claimed
                    .map(|c| c.trim_start_matches("https://github.com/").to_string())
                    .filter(|c| !c.is_empty())
                    .unwrap_or(san);
                Outcome::OtherSigner { who: tidy(&who) }
            }
        }
        None => Outcome::OtherSigner { who: tidy(&san) },
    }
}

/// The identity GitHub's release service signs with.
const RELEASES_IDENTITY: &str = "https://dotcom.releases.github.com";

/// The repository (`owner/name`) and tag a release record names: the `pkg:github/owner/name@tag`
/// subject of the signed statement. Called only for a bundle whose signature has held.
fn release_in(bundle: &[u8]) -> Option<(String, Option<String>)> {
    use base64::Engine as _;
    let v: serde_json::Value = serde_json::from_slice(bundle).ok()?;
    let payload = v["dsseEnvelope"]["payload"].as_str()?;
    let raw = base64::engine::general_purpose::STANDARD.decode(payload).ok()?;
    let st: serde_json::Value = serde_json::from_slice(&raw).ok()?;
    let mut found: Option<String> = None;
    let mut tag: Option<Option<String>> = None;
    for sub in st["subject"].as_array()?.iter().take(4096) {
        if let Some(rest) = sub["uri"].as_str().and_then(|u| u.strip_prefix("pkg:github/")) {
            let (slug, at) = match rest.split_once('@') {
                Some((slug, at)) => (slug, Some(at)),
                None => (rest, None),
            };
            let at =
                at.map(|t| percent_decode(t.split(['?', '#']).next().unwrap_or(t))).filter(|t| !t.is_empty());
            // Two subjects that name different tags: the record does not say which one.
            tag = Some(match tag {
                Some(before) if before != at => None,
                _ => at,
            });
            let mut parts = slug.split('/');
            let (o, n) = (parts.next()?, parts.next()?);
            if parts.next().is_some() || o.is_empty() || n.is_empty() {
                return None;
            }
            let slug = format!("{o}/{n}");
            // Two different repositories in one record is not something to pick from.
            if found.as_ref().is_some_and(|f| !f.eq_ignore_ascii_case(&slug)) {
                return None;
            }
            found = Some(slug);
        }
    }
    found.map(|f| (f, tag.flatten()))
}

fn percent_decode(s: &str) -> String {
    percent_encoding::percent_decode_str(s).decode_utf8_lossy().into_owned()
}

/// The tag a GitHub release link names (`.../releases/download/<tag>/<file>`); none for
/// `latest`, which names no tag.
pub fn tag_of(link: &Url) -> Option<String> {
    let segs: Vec<&str> = link.path_segments()?.collect();
    match segs.as_slice() {
        [_, _, "releases", "download", tag, _, ..] => Some(tidy(&percent_decode(tag))),
        _ => None,
    }
}

/// Where an attestation's bundle is, in a GitHub answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Listed {
    /// The answer carries the bundle itself (older attestations).
    Inline(Vec<u8>),
    /// The answer names an address to fetch it from (newer ones): GitHub's own storage.
    At(Url),
}

/// The storage GitHub keeps bundles on. A hostile answer cannot send the lookup anywhere else.
pub fn is_bundle_storage(u: &Url) -> bool {
    u.scheme() == "https"
        && u.port().is_none()
        && u.username().is_empty()
        && u.password().is_none()
        && u.host_str().is_some_and(|h| h.to_ascii_lowercase().ends_with(".blob.core.windows.net"))
}

/// The attestations in a GitHub answer (`{"attestations":[{"bundle":{..}}]}` or, newer,
/// `{"bundle_url":"https://..."}`): at most [`MAX_ATTESTATIONS`], each inline bundle at most
/// [`MAX_BUNDLE_BYTES`] when written out again, each address on GitHub's storage only.
pub fn attestations_in(answer: &[u8]) -> Vec<Listed> {
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(answer) else { return Vec::new() };
    let Some(list) = v["attestations"].as_array() else { return Vec::new() };
    list.iter()
        .take(MAX_ATTESTATIONS)
        .filter_map(|a| {
            if let Some(b) = a.get("bundle").filter(|b| b.is_object()) {
                let bytes = serde_json::to_vec(b).ok()?;
                return (bytes.len() <= MAX_BUNDLE_BYTES).then_some(Listed::Inline(bytes));
            }
            let u = Url::parse(a.get("bundle_url")?.as_str()?).ok()?;
            is_bundle_storage(&u).then_some(Listed::At(u))
        })
        .collect()
}

/// A bundle as GitHub's storage serves it: JSON, or the same compressed with Snappy (what it
/// sends now). A compressed one is refused before it is expanded if it claims to be larger
/// than any real bundle.
pub fn unpack(bytes: &[u8]) -> Option<Vec<u8>> {
    if bytes.first() == Some(&b'{') {
        return (bytes.len() <= MAX_BUNDLE_BYTES).then(|| bytes.to_vec());
    }
    let claimed = snap::raw::decompress_len(bytes).ok()?;
    if claimed > MAX_BUNDLE_BYTES {
        return None;
    }
    snap::raw::Decoder::new().decompress_vec(bytes).ok().filter(|b| b.len() <= MAX_BUNDLE_BYTES)
}

/// The question to ask GitHub about a file: its attestations for this digest.
pub fn attestations_url(repo: &Repo, sha256_hex: &str) -> Option<Url> {
    if sha256_hex.len() != 64 || !sha256_hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Url::parse(&format!(
        "https://api.github.com/repos/{}/{}/attestations/sha256:{}",
        repo.owner,
        repo.name,
        sha256_hex.to_ascii_lowercase()
    ))
    .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_roots_in_the_program_are_the_ones_whose_hashes_are_recorded() {
        use sha2::{Digest, Sha256};
        for (r, (name, json, want)) in roots().iter().zip(ROOTS.iter()) {
            let got: String = Sha256::digest(json.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
            assert_eq!(&got, want, "{name}");
            assert!(r.is_ok(), "{name}");
        }
    }

    #[test]
    fn only_a_github_release_link_names_a_repository() {
        let r = |u: &str| repo_of(&Url::parse(u).unwrap());
        assert_eq!(r("https://github.com/o/r/releases/download/v1/a.zip").unwrap().slug(), "o/r");
        assert_eq!(r("https://github.com/o/r/releases/latest/download/a.zip").unwrap().slug(), "o/r");
        assert!(r("https://github.com/o/r/archive/main.zip").is_none());
        assert!(r("http://github.com/o/r/releases/download/v1/a.zip").is_none());
        assert!(r("https://github.com.evil.example/o/r/releases/download/v1/a.zip").is_none());
        assert!(r("https://example.org/o/r/releases/download/v1/a.zip").is_none());
        assert!(r("https://github.com/o%2Fx/r/releases/download/v1/a.zip").is_none());
    }

    #[test]
    fn attestation_answers_are_cut_down_to_a_few_small_bundles_on_githubs_storage() {
        let many: Vec<String> = (0..20).map(|i| format!(r#"{{"bundle":{{"n":{i}}}}}"#)).collect();
        let body = format!(r#"{{"attestations":[{}]}}"#, many.join(","));
        assert_eq!(attestations_in(body.as_bytes()).len(), MAX_ATTESTATIONS);
        let huge =
            format!(r#"{{"attestations":[{{"bundle":{{"x":"{}"}}}}]}}"#, "a".repeat(MAX_BUNDLE_BYTES + 10));
        assert!(attestations_in(huge.as_bytes()).is_empty());
        assert!(attestations_in(b"not json").is_empty() && attestations_in(b"{}").is_empty());
        let urls = br#"{"attestations":[
            {"bundle":null,"bundle_url":"https://tmaproduction.blob.core.windows.net/a/b.json.sn?sig=x"},
            {"bundle":null,"bundle_url":"https://evil.example/a.json"},
            {"bundle":null,"bundle_url":"http://x.blob.core.windows.net/a"},
            {"bundle":null,"bundle_url":"https://u:p@x.blob.core.windows.net/a"},
            {"bundle":null,"bundle_url":"https://blob.core.windows.net.evil.example/a"}]}"#;
        let got = attestations_in(urls);
        assert_eq!(got.len(), 1, "{got:?}");
    }

    #[test]
    fn a_compressed_bundle_is_expanded_only_within_the_limit() {
        let json = br#"{"mediaType":"x"}"#.to_vec();
        let packed = snap::raw::Encoder::new().compress_vec(&json).unwrap();
        assert_eq!(unpack(&packed).unwrap(), json);
        assert_eq!(unpack(&json).unwrap(), json);
        let bomb = snap::raw::Encoder::new().compress_vec(&vec![b'a'; MAX_BUNDLE_BYTES + 1]).unwrap();
        assert!(bomb.len() < MAX_BUNDLE_BYTES / 4, "it packs small");
        assert!(unpack(&bomb).is_none(), "but it is not expanded");
        assert!(unpack(&[0xff, 0xff, 0xff, 0xff, 0x0f, 1, 2]).is_none());
    }

    #[test]
    fn the_question_names_the_digest_and_nothing_else() {
        let repo = Repo { owner: "o".into(), name: "r".into() };
        let u = attestations_url(&repo, &"AB".repeat(32)).unwrap();
        assert_eq!(
            u.as_str(),
            format!("https://api.github.com/repos/o/r/attestations/sha256:{}", "ab".repeat(32))
        );
        assert!(attestations_url(&repo, "short").is_none());
    }

    #[test]
    fn a_huge_or_cut_off_bundle_is_not_checked_and_never_passed() {
        let sha = "ab".repeat(32);
        let big = vec![b'{'; MAX_BUNDLE_BYTES + 1];
        assert!(matches!(verify(&big, &sha, None), Outcome::NotChecked(_)));
        assert!(matches!(
            verify(br#"{"mediaType":"application/vnd.dev.sigstore.bundle.v0.3+json","verif"#, &sha, None),
            Outcome::NotChecked(_)
        ));
        assert!(matches!(verify(b"", &sha, None), Outcome::NotChecked(_)));
    }
}
