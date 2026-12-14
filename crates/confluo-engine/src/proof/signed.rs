//! Who made it: what Windows says about a program's signature, what a Sigstore bundle or a
//! GitHub attestation shows, and what a minisign signature shows with the key the user
//! gave. The sentences say exactly what was proven and by whom:
//!
//! - "Signed by <name>, as Windows checked it."
//! - "Built by the repository <owner/name> on GitHub, as its Sigstore attestation shows."
//! - "Published as a release of the repository <owner/name> on GitHub, as GitHub's own signed
//!   release record shows."
//! - "Signed with the key you entered."
//!
//! Never "safe": a signature says who, not whether the program is harmless. A file without a
//! signature is normal and gets no line. A signature that does not hold is a plain warning.
//! What could not be checked now is "Not checked: ..." with the reason.

use std::path::Path;

use url::Url;

use super::{Finding, Kind, authenticode, minisign, sigstore};

/// Where a minisign key came from, for the words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyFrom {
    /// Typed for this download.
    Entered,
    /// Pinned for this site (the host).
    Pinned(String),
}

/// What GitHub answered about the file's attestations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Attest {
    /// Not asked (lookups off, not a GitHub release link, or the file's hash is unknown).
    NotAsked,
    /// None exist (or the answer held none).
    Absent,
    /// These bundles (at most a few, each small).
    Bundles(Vec<Vec<u8>>),
    /// The question could not be answered or was refused, in words.
    Problem(String),
}

pub struct Inputs<'a> {
    /// The finished file under its final name.
    pub path: &'a Path,
    pub name: &'a str,
    pub link: &'a Url,
    /// The file's SHA-256 (64 hex digits), when known.
    pub sha256: Option<&'a str>,
    /// A Sigstore bundle found beside the file.
    pub beside_bundle: Option<&'a [u8]>,
    /// A minisign signature found beside the file.
    pub beside_minisig: Option<&'a [u8]>,
    /// The minisign key to check with, and where it came from.
    pub key: Option<(&'a str, KeyFrom)>,
    /// Whether looking things up on the network is allowed (the lookup switch).
    pub lookups: bool,
    pub attest: Attest,
}

fn sentence(s: &str) -> String {
    let s = s.trim_end_matches('.');
    format!("{s}.")
}

/// All "who made it" lines for the file. Runs Windows' check (on a thread of its own, with a
/// time limit), so call it away from the async threads.
pub fn findings(i: &Inputs<'_>) -> Vec<Finding> {
    let mut out = Vec::new();
    if authenticode::applies_to(i.name)
        && let Some(v) = authenticode::check(i.path, i.lookups)
    {
        out.extend(authenticode_lines(v));
    }
    out.extend(sigstore_lines(i));
    out.extend(minisign_lines(i));
    out
}

pub fn authenticode_lines(v: authenticode::Verdict) -> Vec<Finding> {
    use authenticode::Verdict as V;
    match v {
        V::Signed { subject } => {
            vec![Finding::new(Kind::Signed, format!("Signed by {subject}, as Windows checked it."))]
        }
        V::Unsigned | V::Unknown => Vec::new(),
        V::Broken { subject, why } => {
            let by = subject.map(|s| format!(" by {s}")).unwrap_or_default();
            vec![Finding::new(Kind::Broken, sentence(&format!("It carries a signature{by}, but {why}")))]
        }
        V::NotChecked { subject, why } => {
            let by = subject.map(|s| format!(" by {s}")).unwrap_or_default();
            vec![Finding::new(
                Kind::NotChecked,
                sentence(&format!("Not checked: it carries a signature{by}, but {why}")),
            )]
        }
    }
}

fn sigstore_lines(i: &Inputs<'_>) -> Vec<Finding> {
    let expect = sigstore::repo_of(i.link);
    let mut sources: Vec<(&[u8], bool)> = Vec::new();
    if let Attest::Bundles(list) = &i.attest {
        sources.extend(list.iter().map(|b| (b.as_slice(), false)));
    }
    if let Some(b) = i.beside_bundle {
        sources.push((b, true));
    }
    let mut out: Vec<Finding> = Vec::new();
    if let Attest::Problem(p) = &i.attest {
        out.push(Finding::new(Kind::NotChecked, sentence(&format!("Not checked: {p}"))));
    }
    if sources.is_empty() {
        return out;
    }
    let Some(sha) = i.sha256 else {
        out.push(Finding::new(
            Kind::NotChecked,
            "Not checked: a Sigstore bundle was found, but the file's hash is not known.",
        ));
        return out;
    };
    let mut said: Vec<Finding> = Vec::new();
    let push = |said: &mut Vec<Finding>, f: Finding| {
        if !said.contains(&f) && said.len() < 3 {
            said.push(f);
        }
    };
    for (bundle, beside) in sources {
        let place = if beside { "beside this file" } else { "listed by GitHub" };
        match sigstore::verify(bundle, sha, expect.as_ref()) {
            sigstore::Outcome::Built { repo } => {
                return vec![Finding::new(
                    Kind::Signed,
                    format!("Built by the repository {repo} on GitHub, as its Sigstore attestation shows."),
                )];
            }
            sigstore::Outcome::Published { repo } => {
                return vec![Finding::new(
                    Kind::Signed,
                    format!(
                        "Published as a release of the repository {repo} on GitHub, as GitHub's own signed release record shows."
                    ),
                )];
            }
            sigstore::Outcome::OtherSigner { who } => {
                let f = match &expect {
                    Some(r) => format!(
                        "Not checked: the Sigstore bundle {place} was made by {who}, not by the repository {} the link names, so it is not shown as a proof for this file.",
                        r.slug()
                    ),
                    None => format!(
                        "Not checked: the Sigstore bundle {place} was signed by {who}, and nothing in the link says that is who should have made this file, so it is not shown as a proof."
                    ),
                };
                push(&mut said, Finding::new(Kind::NotChecked, f));
            }
            sigstore::Outcome::OtherBytes => push(
                &mut said,
                Finding::new(
                    Kind::Broken,
                    format!(
                        "The Sigstore bundle {place} is for other bytes than this file, so it says nothing about who made this copy."
                    ),
                ),
            ),
            sigstore::Outcome::BadSignature => push(
                &mut said,
                Finding::new(
                    Kind::Broken,
                    format!("The signature in the Sigstore bundle {place} does not hold."),
                ),
            ),
            sigstore::Outcome::NotChecked(r) => push(
                &mut said,
                Finding::new(
                    Kind::NotChecked,
                    sentence(&format!("Not checked: the Sigstore bundle {place}: {r}")),
                ),
            ),
        }
    }
    out.extend(said);
    out
}

fn minisign_lines(i: &Inputs<'_>) -> Vec<Finding> {
    let Some((key, from)) = &i.key else { return Vec::new() };
    let whose = match from {
        KeyFrom::Entered => "the key you entered".to_string(),
        KeyFrom::Pinned(host) => format!("the key you pinned for {host}"),
    };
    let Some(sig) = i.beside_minisig else {
        if i.lookups {
            return vec![Finding::new(
                Kind::NotChecked,
                format!("Not checked: you gave {whose}, but no signature file was found beside the file."),
            )];
        }
        return Vec::new();
    };
    vec![match minisign::verify(sig, key, i.path) {
        minisign::Outcome::Signed => Finding::new(Kind::Signed, format!("Signed with {whose}.")),
        minisign::Outcome::Broken => Finding::new(
            Kind::Broken,
            format!(
                "It does not match the signature beside it, checked with {whose}: the bytes were changed after signing, or the signature belongs to another file."
            ),
        ),
        minisign::Outcome::NotChecked(r) => Finding::new(
            Kind::NotChecked,
            sentence(&format!("Not checked: the signature beside the file: {r}")),
        ),
    }]
}

/// Puts the signer lines into a proof: before the line about how the file travelled, and
/// without "Nothing to check it against" once something was shown or could not be checked.
pub fn merge(proof: &mut super::Proof, extra: Vec<Finding>) {
    if extra.is_empty() {
        return;
    }
    if super::shows_something(&extra) || super::could_not_ask(&extra) {
        proof.findings.retain(|f| f.kind != Kind::Nothing);
    }
    let at = proof.findings.iter().position(|f| f.kind == Kind::Travelled).unwrap_or(proof.findings.len());
    for (n, f) in extra.into_iter().enumerate() {
        proof.findings.insert(at + n, f);
    }
}

/// The minisign key to use for a download: the one typed for it, else the one pinned for the
/// site its link names (the host, compared without regard to case). A key that is not a valid
/// minisign public key is ignored.
pub fn resolve_key(typed: Option<&str>, pins: &[(String, String)], link: &Url) -> Option<(String, KeyFrom)> {
    if let Some(k) = typed.map(str::trim).filter(|k| !k.is_empty())
        && minisign::key_is_valid(k)
    {
        return Some((k.to_string(), KeyFrom::Entered));
    }
    let host = link.host_str()?.to_ascii_lowercase();
    pins.iter()
        .find(|(h, k)| h.trim().eq_ignore_ascii_case(&host) && minisign::key_is_valid(k))
        .map(|(h, k)| (k.trim().to_string(), KeyFrom::Pinned(h.trim().to_ascii_lowercase())))
}
