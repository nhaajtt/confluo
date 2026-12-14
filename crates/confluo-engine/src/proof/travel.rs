//! How the connections of a file were encrypted: a fact read from the TLS library after
//! each handshake, never guessed from the server's name or the link.

use std::sync::Mutex;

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

/// Counts of connections by how they were encrypted.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Tally {
    pub post_quantum: usize,
    pub classical: usize,
    pub plain: usize,
    /// Distinct key exchanges seen, in the order first seen.
    pub groups: Vec<String>,
}

#[derive(Debug, Default)]
pub struct Travel {
    inner: Mutex<Tally>,
}

impl Travel {
    pub fn record(&self, group: Option<Group>) {
        let mut t = self.inner.lock().unwrap();
        match group {
            Some(g) => {
                if g.post_quantum {
                    t.post_quantum += 1;
                } else {
                    t.classical += 1;
                }
                if !t.groups.contains(&g.name) {
                    t.groups.push(g.name);
                }
            }
            None => t.classical += 1,
        }
    }

    pub fn record_plain(&self) {
        self.inner.lock().unwrap().plain += 1;
    }

    pub fn tally(&self) -> Tally {
        self.inner.lock().unwrap().clone()
    }
}

impl Tally {
    pub fn total(&self) -> usize {
        self.post_quantum + self.classical + self.plain
    }

    /// The sentence under the file, or `None` when no connection was made.
    pub fn sentence(&self) -> Option<String> {
        let n = self.total();
        let list = self.groups.join(", ");
        Some(match (self.post_quantum, self.classical, self.plain) {
            (0, 0, 0) => return None,
            (p, 0, 0) => format!(
                "Every connection that brought this file ({p}) used a post-quantum key exchange ({list})."
            ),
            (0, c, 0) => format!(
                "No connection that brought this file used a post-quantum key exchange: {c} used {list}. The server chose it."
            ),
            (0, 0, x) => {
                format!("Not encrypted: {x} of the connections that brought this file were plain http.")
            }
            (p, c, x) => format!(
                "{p} of {n} connections that brought this file used a post-quantum key exchange; {} did not ({list}).",
                c + x
            ),
        })
    }

    /// Whether the claim holds for every connection: the only reason to say "all".
    pub fn all_post_quantum(&self) -> bool {
        self.post_quantum > 0 && self.classical == 0 && self.plain == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sentence_says_what_was_read_and_nothing_more() {
        let t = Travel::default();
        assert!(t.tally().sentence().is_none());
        t.record(Some(Group::of(NamedGroup::X25519MLKEM768)));
        t.record(Some(Group::of(NamedGroup::X25519MLKEM768)));
        let s = t.tally().sentence().unwrap();
        assert!(
            s.starts_with("Every connection") && s.contains("X25519MLKEM768") && s.contains("(2)"),
            "{s}"
        );
        assert!(t.tally().all_post_quantum());
        t.record(Some(Group::of(NamedGroup::X25519)));
        let s = t.tally().sentence().unwrap();
        assert!(s.starts_with("2 of 3") && s.contains("X25519"), "{s}");
        assert!(!t.tally().all_post_quantum(), "one classical connection ends the claim");
    }

    #[test]
    fn plain_and_classical_only_are_not_dressed_up() {
        let t = Travel::default();
        t.record_plain();
        assert!(t.tally().sentence().unwrap().starts_with("Not encrypted"));
        assert!(!t.tally().all_post_quantum());
        let c = Travel::default();
        c.record(Some(Group::of(NamedGroup::secp256r1)));
        assert!(c.tally().sentence().unwrap().starts_with("No connection"));
    }
}
