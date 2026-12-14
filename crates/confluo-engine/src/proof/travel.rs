//! How the connections of a file were encrypted: a fact read from the TLS library after
//! each handshake, never guessed from the server's name or the link.

use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use tokio_rustls::rustls::NamedGroup;

/// The key exchange of one connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    pub name: String,
    pub post_quantum: bool,
}

impl Group {
    pub fn of(g: NamedGroup) -> Self {
        let post_quantum = matches!(
            g,
            NamedGroup::X25519MLKEM768
                | NamedGroup::secp256r1MLKEM768
                | NamedGroup::MLKEM512
                | NamedGroup::MLKEM768
                | NamedGroup::MLKEM1024
        );
        Self { name: format!("{g:?}"), post_quantum }
    }
}

/// What a handshake showed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Handshake {
    /// Not encrypted (plain http).
    Plain,
    /// Encrypted; the key exchange the library reported, if it named one.
    Tls(Option<Group>),
}

/// Counts of connections that brought bytes of the file, by how they were encrypted.
/// Kept in the resume record, so a file fetched over several runs is told about whole.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tally {
    pub post_quantum: usize,
    pub classical: usize,
    pub plain: usize,
    /// Connections that did not report which key exchange they used.
    #[serde(default)]
    pub unnamed: usize,
    /// Distinct key exchanges seen, in the order first seen.
    pub groups: Vec<String>,
    /// Bytes came in an earlier run that left no tally: for that part it is not known.
    #[serde(default)]
    pub unknown_before: bool,
}

/// Most distinct key exchanges kept (a record read back from disk is not trusted).
const MAX_GROUPS: usize = 16;

impl Tally {
    /// Reads a tally back from a resume record, trusting nothing in it.
    pub fn sanitized(mut self) -> Self {
        self.groups.truncate(MAX_GROUPS);
        for g in &mut self.groups {
            g.truncate(64);
        }
        self
    }
}

#[derive(Debug, Default)]
pub struct Travel {
    inner: Mutex<Tally>,
}

impl Travel {
    /// A tally that continues an earlier run's. A resumed download whose record holds no
    /// tally (an older version wrote it) is marked: for the part before, it is not known.
    pub fn resumed(earlier: Option<Tally>, had_bytes: bool) -> Self {
        let tally = match earlier {
            Some(t) => t.sanitized(),
            None => Tally { unknown_before: had_bytes, ..Tally::default() },
        };
        Self { inner: Mutex::new(tally) }
    }

    /// Continues an earlier run's tally (see [`Travel::resumed`]).
    pub fn seed(&self, earlier: Option<Tally>, had_bytes: bool) {
        *self.inner.lock().unwrap() = Self::resumed(earlier, had_bytes).tally();
    }

    pub fn record(&self, how: &Handshake) {
        let mut t = self.inner.lock().unwrap();
        match how {
            Handshake::Plain => t.plain += 1,
            Handshake::Tls(Some(g)) => {
                if g.post_quantum {
                    t.post_quantum += 1;
                } else {
                    t.classical += 1;
                }
                if !t.groups.contains(&g.name) && t.groups.len() < MAX_GROUPS {
                    t.groups.push(g.name.clone());
                }
            }
            Handshake::Tls(None) => t.unnamed += 1,
        }
    }

    pub fn tally(&self) -> Tally {
        self.inner.lock().unwrap().clone()
    }
}

fn connections(n: usize) -> String {
    if n == 1 { "1 connection".to_string() } else { format!("{n} connections") }
}

impl Tally {
    pub fn total(&self) -> usize {
        self.post_quantum + self.classical + self.plain + self.unnamed
    }

    /// The sentence under the file, or `None` when no connection brought bytes.
    pub fn sentence(&self) -> Option<String> {
        let n = self.total();
        let list = self.groups.join(", ");
        let (p, c, x, u) = (self.post_quantum, self.classical, self.plain, self.unnamed);
        let mut s = match (p, c, x, u) {
            (0, 0, 0, 0) => {
                if self.unknown_before {
                    return Some(
                        "How the part fetched before the pause was encrypted is not known.".to_string(),
                    );
                }
                return None;
            }
            (p, 0, 0, 0) => {
                format!(
                    "Every connection that brought this file ({p}) used a post-quantum key exchange ({list})."
                )
            }
            (0, c, 0, 0) => format!(
                "No connection that brought this file used a post-quantum key exchange: {} used {list}. The server chose it.",
                connections(c)
            ),
            (0, 0, x, 0) => {
                format!(
                    "Not encrypted: {} that brought this file {} plain http.",
                    connections(x),
                    if x == 1 { "was" } else { "were" }
                )
            }
            _ => {
                let mut rest = Vec::new();
                if c > 0 {
                    rest.push(format!(
                        "{c} used {}",
                        if list.is_empty() { "a classical exchange".to_string() } else { list.clone() }
                    ));
                }
                if x > 0 {
                    rest.push(format!("{x} were plain http"));
                }
                if u > 0 {
                    rest.push(format!("{u} did not report which key exchange they used"));
                }
                if p == 0 {
                    format!(
                        "No connection that brought this file is known to have used a post-quantum key exchange ({} in all): {}.",
                        n,
                        rest.join(", ")
                    )
                } else {
                    format!(
                        "{p} of {} that brought this file used a post-quantum key exchange; {}.",
                        connections(n),
                        rest.join(", ")
                    )
                }
            }
        };
        if self.unknown_before {
            s = format!("How the part fetched before the pause was encrypted is not known. Since then: {s}");
        }
        Some(s)
    }

    /// Whether the claim holds for every connection: the only reason to say "all".
    pub fn all_post_quantum(&self) -> bool {
        self.post_quantum > 0
            && self.classical == 0
            && self.plain == 0
            && self.unnamed == 0
            && !self.unknown_before
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sentence_says_what_was_read_and_nothing_more() {
        let t = Travel::default();
        assert!(t.tally().sentence().is_none());
        let pq = Handshake::Tls(Some(Group::of(NamedGroup::X25519MLKEM768)));
        t.record(&pq);
        t.record(&pq);
        let s = t.tally().sentence().unwrap();
        assert!(
            s.starts_with("Every connection") && s.contains("X25519MLKEM768") && s.contains("(2)"),
            "{s}"
        );
        assert!(t.tally().all_post_quantum());
        t.record(&Handshake::Tls(Some(Group::of(NamedGroup::X25519))));
        let s = t.tally().sentence().unwrap();
        assert!(s.starts_with("2 of 3 connections") && s.contains("X25519"), "{s}");
        assert!(!t.tally().all_post_quantum(), "one classical connection ends the claim");
    }

    #[test]
    fn plain_and_classical_only_are_not_dressed_up() {
        let t = Travel::default();
        t.record(&Handshake::Plain);
        assert!(t.tally().sentence().unwrap().starts_with("Not encrypted"));
        assert!(!t.tally().all_post_quantum());
        let c = Travel::default();
        c.record(&Handshake::Tls(Some(Group::of(NamedGroup::secp256r1))));
        assert!(c.tally().sentence().unwrap().starts_with("No connection"));
    }

    #[test]
    fn a_connection_that_names_no_group_is_worded_not_left_blank() {
        let t = Travel::default();
        t.record(&Handshake::Tls(None));
        let s = t.tally().sentence().unwrap();
        assert!(!s.contains(" ."), "{s}");
        assert!(s.contains("did not report"), "{s}");
        assert!(!t.tally().all_post_quantum());
    }

    #[test]
    fn a_pause_does_not_turn_a_mixed_file_into_a_post_quantum_one() {
        // 90 % came yesterday over a classical connection (tally kept), 10 % today over a post-quantum one.
        let yesterday = Travel::default();
        yesterday.record(&Handshake::Tls(Some(Group::of(NamedGroup::X25519))));
        let today = Travel::resumed(Some(yesterday.tally()), true);
        today.record(&Handshake::Tls(Some(Group::of(NamedGroup::X25519MLKEM768))));
        let s = today.tally().sentence().unwrap();
        assert!(s.starts_with("1 of 2 connections"), "{s}");
        assert!(!today.tally().all_post_quantum());
        // An earlier version left no tally: the part before is not known, and "every" is never said.
        let old = Travel::resumed(None, true);
        old.record(&Handshake::Tls(Some(Group::of(NamedGroup::X25519MLKEM768))));
        let s = old.tally().sentence().unwrap();
        assert!(!s.starts_with("Every") && s.contains("not known"), "{s}");
        assert!(!old.tally().all_post_quantum());
        // A fresh download has nothing unknown.
        assert!(!Travel::resumed(None, false).tally().unknown_before);
    }
}
