//! Checksum lists that sit beside a file (`SHA256SUMS`, `file.sha256`).
//!
//! The text comes from a server and is hostile: it is size-limited, and a hash is taken
//! only from a line that names exactly the file that was downloaded. "The first hash in
//! the list" is never an answer.

use crate::hash::{Algorithm, Checksum};

/// Most a list may hold and still be read.
pub const MAX_LIST_BYTES: usize = 512 * 1024;
const MAX_LINES: usize = 20_000;
const MAX_LINE: usize = 4096;

/// What a list says about one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Said {
    /// Exactly one hash, on a line naming the file.
    Hash(Checksum),
    /// The file is not named in the list.
    NotListed,
    /// The file is named more than once with different hashes: nothing is believed.
    Contradiction,
}

fn hex_ok(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The name on a line of a `sha256sum` list: a leading `*` (binary mode) and `./` are
/// not part of it. Nothing else is touched, so `a/b.zip` does not match `b.zip`.
fn plain_name(n: &str) -> &str {
    let n = n.strip_prefix('*').unwrap_or(n);
    n.strip_prefix("./").unwrap_or(n)
}

/// One line as `(hex, name)`: `hex  name`, `hex *name`, or BSD style `SHA256 (name) = hex`.
fn line(l: &str) -> Option<(String, &str)> {
    let l = l.trim_end_matches(['\r', '\n']);
    if let Some(rest) = l.strip_prefix("SHA256 (").or_else(|| l.strip_prefix("SHA256(")) {
        let (name, hex) = rest.rsplit_once(") = ")?;
        return Some((hex.trim().to_ascii_lowercase(), name));
    }
    let l = l.trim_start();
    let (hex, rest) = l.split_once([' ', '\t'])?;
    let rest = rest.strip_prefix([' ', '*']).unwrap_or(rest);
    let rest = rest.trim_start_matches(' ');
    Some((hex.to_ascii_lowercase(), plain_name(rest)))
}

/// What a SHA-256 list says about `file_name`.
pub fn sha256_of(list: &[u8], file_name: &str) -> Said {
    if list.len() > MAX_LIST_BYTES || file_name.is_empty() {
        return Said::NotListed;
    }
    let text = String::from_utf8_lossy(list);
    let mut found: Option<String> = None;
    for l in text.lines().take(MAX_LINES) {
        if l.len() > MAX_LINE {
            continue;
        }
        let Some((hex, name)) = line(l) else { continue };
        if name != file_name || !hex_ok(&hex, 64) {
            continue;
        }
        match &found {
            Some(prev) if *prev != hex => return Said::Contradiction,
            _ => found = Some(hex),
        }
    }
    match found {
        Some(hex) => Said::Hash(Checksum { algorithm: Algorithm::Sha256, hex }),
        None => Said::NotListed,
    }
}

/// What the one-file list `file.sha256` says: a bare hash, or a line naming the file.
/// A line naming another file is not an answer.
pub fn sha256_sidecar(body: &[u8], file_name: &str) -> Said {
    if body.len() > MAX_LIST_BYTES {
        return Said::NotListed;
    }
    let text = String::from_utf8_lossy(body);
    let t = text.trim();
    if hex_ok(t, 64) {
        return Said::Hash(Checksum { algorithm: Algorithm::Sha256, hex: t.to_ascii_lowercase() });
    }
    sha256_of(body, file_name)
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "a3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    const B: &str = "b3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

    fn hash(h: &str) -> Said {
        Said::Hash(Checksum { algorithm: Algorithm::Sha256, hex: h.into() })
    }

    #[test]
    fn the_line_that_names_the_file_is_the_answer_not_the_first_line() {
        let list = format!("{B}  other.zip\n{A} *tool-1.2.zip\n{B}  tool-1.2.zip.sig\n");
        assert_eq!(sha256_of(list.as_bytes(), "tool-1.2.zip"), hash(A));
        assert_eq!(sha256_of(list.as_bytes(), "tool-1.3.zip"), Said::NotListed);
    }

    #[test]
    fn a_hash_of_another_file_is_not_taken_and_a_path_is_not_a_name() {
        let list = format!("{A}  dist/tool.zip\n");
        assert_eq!(sha256_of(list.as_bytes(), "tool.zip"), Said::NotListed);
        assert_eq!(sha256_sidecar(format!("{A}  another.zip").as_bytes(), "tool.zip"), Said::NotListed);
    }

    #[test]
    fn bare_and_bsd_forms_and_crlf() {
        assert_eq!(sha256_sidecar(format!("{}\r\n", A.to_uppercase()).as_bytes(), "x"), hash(A));
        assert_eq!(sha256_of(format!("SHA256 (x.iso) = {A}\r\n").as_bytes(), "x.iso"), hash(A));
        assert_eq!(sha256_of(format!("{A}  ./x.iso\n").as_bytes(), "x.iso"), hash(A));
    }

    #[test]
    fn two_different_hashes_for_one_name_are_believed_by_nobody() {
        let list = format!("{A}  x.zip\n{B}  x.zip\n");
        assert_eq!(sha256_of(list.as_bytes(), "x.zip"), Said::Contradiction);
        let same = format!("{A}  x.zip\n{A}  x.zip\n");
        assert_eq!(sha256_of(same.as_bytes(), "x.zip"), hash(A));
    }

    #[test]
    fn junk_and_oversized_lists_say_nothing() {
        assert_eq!(sha256_of(b"<html>not found</html>", "x.zip"), Said::NotListed);
        assert_eq!(sha256_sidecar(b"<html>sign in</html>", "x.zip"), Said::NotListed);
        assert_eq!(sha256_of(&vec![b'a'; MAX_LIST_BYTES + 1], "x"), Said::NotListed);
        assert_eq!(sha256_of(format!("{}  x.zip", &A[..63]).as_bytes(), "x.zip"), Said::NotListed);
    }
}
