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
    /// What the minisign check already said, when it was made before the file got its name.
    pub minisign_done: Option<minisign::Outcome>,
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
        // A name written into a certificate nobody vouches for says nothing about who made the
        // file: never "signed by".
        V::Unvouched { name, why } => {
            let text = match name {
                Some(n) => format!("It carries a signature that names itself {n}, but {why}"),
                None => format!("It carries a signature, but {why}"),
            };
            vec![Finding::new(Kind::NotChecked, sentence(&text))]
        }
        V::NotChecked { subject, why } => {
            let by = subject.map(|s| format!(" that names {s}")).unwrap_or_default();
            vec![Finding::new(
                Kind::NotChecked,
                sentence(&format!("Not checked: it carries a signature{by}, but {why}")),
            )]
        }
    }
}

/// What a workflow's signature says, and how strongly: only a build provenance says "built".
pub fn built_line(repo: &str, made: &sigstore::Made) -> (u8, String) {
    match made {
        sigstore::Made::Provenance => {
            (3, format!("Built by the repository {repo} on GitHub, as its Sigstore attestation shows."))
        }
        sigstore::Made::Statement(kind) => (
            2,
            format!(
                "Attested by a workflow of the repository {repo} on GitHub (statement type {kind}), as its Sigstore attestation shows; the statement does not say the workflow built this file."
            ),
        ),
        sigstore::Made::Bare => (
            1,
            format!(
                "Signed by a workflow of the repository {repo} on GitHub, as its Sigstore signature shows."
            ),
        ),
    }
}

fn sigstore_lines(i: &Inputs<'_>) -> Vec<Finding> {
    let expect = sigstore::repo_of(i.link);
    let link_tag = sigstore::tag_of(i.link);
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
    // What the signed statements show, over every bundle that was found: the strongest
    // statement of a workflow wins, and the release record is said as well.
    let mut best: Option<(u8, Finding)> = None;
    let mut published: Option<Finding> = None;
    for (bundle, beside) in sources {
        let place = if beside { "beside this file" } else { "listed by GitHub" };
        match sigstore::verify(bundle, sha, expect.as_ref()) {
            sigstore::Outcome::Built { repo, made } => {
                let (rank, text) = built_line(&repo, &made);
                if best.as_ref().is_none_or(|(r, _)| *r < rank) {
                    best = Some((rank, Finding::new(Kind::Signed, text)));
                }
            }
            sigstore::Outcome::Published { repo, tag } => match (&tag, &link_tag) {
                (Some(rec), Some(link)) if rec != link => push(
                    &mut said,
                    Finding::new(
                        Kind::NotChecked,
                        format!(
                            "Not checked: GitHub's release record {place} is for release {rec} of the repository {repo}, but the link names release {link}, so it is not a proof for this link."
                        ),
                    ),
                ),
                _ => {
                    let what = match &tag {
                        Some(t) => format!("Published in release {t} of the repository {repo}"),
                        None => format!("Published as a release of the repository {repo}"),
                    };
                    published.get_or_insert(Finding::new(
                        Kind::Signed,
                        format!("{what} on GitHub, as GitHub's own signed release record shows."),
                    ));
                }
            },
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
    if best.is_some() || published.is_some() {
        return best.map(|(_, f)| f).into_iter().chain(published).collect();
    }
    out.extend(said);
    out
}

/// Whose key it was, for the words.
pub fn whose_key(from: &KeyFrom) -> String {
    match from {
        KeyFrom::Entered => "the key you entered".to_string(),
        KeyFrom::Pinned(host) => format!("the key you pinned for {host}"),
    }
}

fn minisign_lines(i: &Inputs<'_>) -> Vec<Finding> {
    let Some((key, from)) = &i.key else { return Vec::new() };
    let whose = whose_key(from);
    let gave = match from {
        KeyFrom::Entered => "you entered a minisign key for this download".to_string(),
        KeyFrom::Pinned(host) => format!("you pinned a minisign key for {host}"),
    };
    let Some(sig) = i.beside_minisig else {
        return vec![Finding::new(
            Kind::NotChecked,
            if i.lookups {
                format!("Not checked: {gave}, but no signature file was found beside the file.")
            } else {
                format!(
                    "Not checked: {gave}, but looking things up is turned off, so no signature file was asked for."
                )
            },
        )];
    };
    let outcome = i.minisign_done.clone().unwrap_or_else(|| minisign::verify(sig, key, i.path));
    vec![match outcome {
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
