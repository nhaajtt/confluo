//! Proof of what was downloaded: what a file was checked against, who made it, and how it
//! travelled. The sentence under a file says exactly what was shown and by whom, and no
//! more. A hash that the same server states proves a complete transfer, not an honest
//! publisher, and the words keep those two apart. A check that could not run is said so
//! and is never shown as passed.

pub mod authenticode;
pub mod lists;
pub mod lookup;
pub mod metalink;
pub mod minisign;
pub mod repair;
pub mod signed;
pub mod sigstore;
pub mod stores;
pub mod travel;

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::hash::{self, Algorithm, Checksum};

/// How much a finding means, for the colour of its chip. Never "safe".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// The file is the one a hash lists, and whoever lists it is not the server that sent it.
    Matches,
    /// The file matches a hash the same server states: a complete transfer, nothing about who made it.
    MatchesSameServer,
    /// The user's own checksum.
    MatchesEntered,
    /// A published hash exists and the file is not what it says.
    Differs,
    /// Pieces that arrived wrong were fetched again.
    Repaired,
    /// A signature or attestation was checked and holds.
    Signed,
    /// A signature is there and does not hold (the bytes were changed after signing).
    Broken,
    /// A check that could not run.
    NotChecked,
    /// Nothing exists to check it against.
    Nothing,
    /// How the connections were encrypted.
    Travelled,
    /// What the name calls the file and what it is contradict each other where opening could hurt.
    Mismatch,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    pub kind: Kind,
    pub text: String,
}

impl Finding {
    pub fn new(kind: Kind, text: impl Into<String>) -> Self {
        Self { kind, text: text.into() }
    }
}

/// Everything shown under a finished file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Proof {
    pub findings: Vec<Finding>,
}

/// Who states a hash, which decides what a match shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trust {
    /// The server that sent the file also states the hash.
    SameServer,
    /// A store's own index (its API), a different service from the download address.
    Store,
}

/// A hash found for the file, and where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub checksum: Checksum,
    pub trust: Trust,
    /// In words: "SHA256SUMS on example.org", "the Hugging Face file list".
    pub at: String,
    /// The server that states it (`host` or `host:port`), for a list beside the file.
    pub host: Option<String>,
}

/// How a server is named in words and in the record of who sent what: `host` or `host:port`.
pub fn label(u: &url::Url) -> String {
    format!("{}{}", u.host_str().unwrap_or(""), u.port().map(|p| format!(":{p}")).unwrap_or_default())
}

/// What the lookups found. Lookups never hold up the download and never fail it.
#[derive(Debug, Clone, Default)]
pub struct Discovery {
    pub listed: Vec<Listed>,
    pub pieces: Option<(metalink::Pieces, String)>,
    /// Checks that could not run, in words ("example.org did not answer").
    pub problems: Vec<String>,
    /// A Sigstore bundle found beside the file.
    pub bundle: Option<Vec<u8>>,
    /// A minisign signature found beside the file.
    pub minisig: Option<Vec<u8>>,
    /// Whether lookups were off, so that "nothing to check it against" can say why.
    pub off: bool,
}

/// What is known about the file after the download, for the sentences.
pub struct Have<'a> {
    pub path: &'a Path,
    /// SHA-256 of the file, when it was hashed on the way.
    pub sha256: Option<String>,
    /// The checksum the user typed, which matched (or none was given).
    pub entered_matched: bool,
    /// The hash the server sent with the file matched.
    pub header_matched: bool,
    /// The server the link names (`host` or `host:port`): the one that sent the hash header.
    pub host: &'a str,
    /// Every server that sent a byte of the file, and whether that list is complete.
    pub senders: Vec<String>,
    pub senders_known: bool,
}

/// Whether a server that states a hash is the one that sent the bytes.
enum Sent {
    /// Every server that sent bytes is the one stating the hash.
    Same,
    /// None of the senders is the one stating it, or only some are: they are named.
    Other { all: bool, others: Vec<String> },
    /// Some of the bytes came in a run that did not note who sent them.
    Unknown,
}

fn who_sent(states: &str, have: &Have<'_>) -> Sent {
    if !have.senders_known {
        return Sent::Unknown;
    }
    let others: Vec<String> =
        have.senders.iter().filter(|s| !s.eq_ignore_ascii_case(states)).cloned().collect();
    if others.is_empty() {
        Sent::Same
    } else {
        Sent::Other { all: others.len() == have.senders.len(), others }
    }
}

/// The weak-hash note for the words, when the hash is one that proves little.
fn weak(a: Algorithm) -> &'static str {
    match a {
        Algorithm::Sha1 => " (SHA-1, a weak hash)",
        Algorithm::Md5 => " (MD5, a weak hash)",
        _ => "",
    }
}

fn matched(kind_same: Sent, what: String, states: &str, alg: Algorithm) -> Finding {
    let weak = weak(alg);
    match kind_same {
        Sent::Same => Finding::new(
            Kind::MatchesSameServer,
            format!(
                "Matches {what}{weak}. That shows the whole file arrived, not who made it: the same server states both."
            ),
        ),
        Sent::Other { all, others } => Finding::new(
            Kind::Matches,
            format!(
                "Matches {what}{weak}, which is {} server that sent the file ({}). That shows this copy is the one {states} lists, not who made it.",
                if all { "not the" } else { "not the only" },
                others.join(", ")
            ),
        ),
        Sent::Unknown => Finding::new(
            Kind::MatchesSameServer,
            format!(
                "Matches {what}{weak}. That shows the whole file arrived, not who made it. Part of the file came in an earlier run, and it is not known which server sent it."
            ),
        ),
    }
}

/// Compares the finished file with every hash that was found. A mismatch with a found
/// hash is reported, not made into a failure: a list beside a file can be stale.
pub fn judge(have: &Have<'_>, found: &Discovery) -> std::io::Result<Vec<Finding>> {
    let mut out = Vec::new();
    if have.entered_matched {
        out.push(Finding::new(Kind::MatchesEntered, "Matches the checksum you entered."));
    }
    if have.header_matched {
        out.push(matched(
            who_sent(have.host, have),
            format!("the hash sent with the file by {}", have.host),
            have.host,
            Algorithm::Sha256,
        ));
    }
    let mut own: Vec<(Algorithm, String)> = Vec::new();
    if let Some(h) = &have.sha256 {
        own.push((Algorithm::Sha256, h.clone()));
    }
    let mut said: Vec<&Listed> = Vec::new();
    for l in &found.listed {
        if !said.iter().any(|s| s.checksum == l.checksum && s.trust == l.trust) {
            said.push(l);
        }
    }
    for l in said {
        let alg = l.checksum.algorithm;
        let actual = match own.iter().find(|(a, _)| *a == alg) {
            Some((_, h)) => h.clone(),
            None => {
                let h = hash::file_digest(have.path, alg, |_| {})?;
                own.push((alg, h.clone()));
                h
            }
        };
        out.push(if actual == l.checksum.hex {
            match l.trust {
                Trust::SameServer => {
                    let states = l.host.as_deref().unwrap_or(have.host);
                    matched(who_sent(states, have), format!("the hash listed in {}", l.at), states, alg)
                }
                Trust::Store => Finding::new(
                    Kind::Matches,
                    format!("Matches the hash {} lists for this file{}.", l.at, weak(alg)),
                ),
            }
        } else {
            Finding::new(
                Kind::Differs,
                format!(
                    "Does not match the hash listed in {}. Either the file or the list is wrong; do not rely on this copy until you know which.",
                    l.at
                ),
            )
        });
    }
    for p in &found.problems {
        out.push(Finding::new(Kind::NotChecked, format!("Not checked: {p}.")));
    }
    Ok(out)
}

/// The closing line when nothing at all was shown about the file.
pub fn nothing_line(off: bool) -> Finding {
    if off {
        Finding::new(
            Kind::Nothing,
            "Nothing to check it against. Looking for published hashes is turned off.",
        )
    } else {
        Finding::new(Kind::Nothing, "Nothing to check it against.")
    }
}

/// Whether the findings show anything about the file itself (not only about how it travelled).
pub fn shows_something(f: &[Finding]) -> bool {
    f.iter().any(|f| !matches!(f.kind, Kind::NotChecked | Kind::Nothing | Kind::Travelled | Kind::Mismatch))
}

/// Whether a check could not run. Then nobody knows that nothing exists, and "Nothing to
/// check it against" is not said.
pub fn could_not_ask(f: &[Finding]) -> bool {
    f.iter().any(|f| f.kind == Kind::NotChecked)
}

/// Wording that belongs to no one source.
pub mod words {
    use super::{Finding, Kind, repair::Report};

    /// What repair by piece did, naming the address that sent bad pieces.
    pub fn repair(r: &Report, at: &str) -> Vec<Finding> {
        let pieces = |n: usize| if n == 1 { "1 piece".to_string() } else { format!("{n} pieces") };
        if r.stale {
            return vec![Finding::new(
                Kind::Differs,
                format!(
                    "{} of {} do not match the piece hashes in {at}, more than half. That list does not fit this file, so nothing was fetched again.",
                    pieces(r.bad),
                    pieces(r.pieces)
                ),
            )];
        }
        if r.bad == 0 {
            return Vec::new();
        }
        let who = if r.culprits.is_empty() {
            "an earlier run of this download".to_string()
        } else {
            r.culprits.iter().map(|(h, n)| format!("{h} ({n})")).collect::<Vec<_>>().join(", ")
        };
        let mut out = Vec::new();
        if r.fixed > 0 {
            out.push(Finding::new(
                Kind::Repaired,
                format!(
                    "{} did not match the piece hashes in {at} and {} fetched again: the bad ones came from {who}.",
                    pieces(r.fixed),
                    if r.fixed == 1 { "was" } else { "were" }
                ),
            ));
        }
        if r.fixed < r.bad {
            out.push(Finding::new(
                Kind::Differs,
                format!(
                    "{} still do not match the piece hashes in {at} (sent by {who}). The file or the list is wrong.{}",
                    pieces(r.bad - r.fixed),
                    if r.gave_up {
                        " No source could deliver three pieces in a row, so the rest was not tried."
                    } else {
                        ""
                    }
                ),
            ));
        }
        out
    }
}
