//! Metalink documents (RFC 5854 version 4, and the older version 3 layout): the whole-file
//! hash and the piece hashes of one named file.
//!
//! The document is hostile. It is size-limited, parsed without any DTD or entity, and only
//! the entry whose `name` is exactly the downloaded file's is read. The mirror addresses in
//! it are never used (that would be a destination nobody chose), and no name in it is
//! ever used as a path.

use crate::hash::{Algorithm, Checksum};

pub const MAX_DOC_BYTES: usize = 4 * 1024 * 1024;
const MAX_PIECES: usize = 250_000;
const MIN_PIECE: u64 = 16 * 1024;
const MAX_PIECE: u64 = 64 << 20;

/// Hashes of consecutive pieces of the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pieces {
    pub length: u64,
    pub algorithm: Algorithm,
    /// Lowercase hex, one per piece; the last piece may be short.
    pub hashes: Vec<String>,
}

impl Pieces {
    /// The byte range of piece `i` in a file of `size` bytes.
    pub fn span(&self, i: usize, size: u64) -> (u64, u64) {
        let a = (i as u64).saturating_mul(self.length).min(size);
        (a, a.saturating_add(self.length).min(size))
    }

    /// Whether this many pieces cover a file of `size` bytes exactly.
    pub fn covers(&self, size: u64) -> bool {
        size > 0 && (self.hashes.len() as u64) == size.div_ceil(self.length)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Entry {
    pub size: Option<u64>,
    pub whole: Option<Checksum>,
    pub pieces: Option<Pieces>,
}

fn algorithm(name: &str) -> Option<Algorithm> {
    match name.trim().to_ascii_lowercase().replace('-', "").as_str() {
        "sha256" => Some(Algorithm::Sha256),
        "sha1" => Some(Algorithm::Sha1),
        "sha512" => Some(Algorithm::Sha512),
        "md5" => Some(Algorithm::Md5),
        _ => None,
    }
}

fn hex_for(a: Algorithm, s: &str) -> Option<String> {
    let s = s.trim();
    let n = match a {
        Algorithm::Sha256 => 64,
        Algorithm::Sha1 => 40,
        Algorithm::Md5 => 32,
        Algorithm::Sha512 => 128,
    };
    (s.len() == n && s.bytes().all(|b| b.is_ascii_hexdigit())).then(|| s.to_ascii_lowercase())
}

/// Rank for choosing among whole-file hashes: stronger first. MD5 and SHA-1 are not used
/// as proof of anything when a stronger one is there.
fn rank(a: Algorithm) -> u8 {
    match a {
        Algorithm::Sha512 => 3,
        Algorithm::Sha256 => 2,
        Algorithm::Sha1 => 1,
        Algorithm::Md5 => 0,
    }
}

/// The entry for `file_name`, if the document has exactly one.
pub fn entry_for(doc: &[u8], file_name: &str) -> Option<Entry> {
    if doc.len() > MAX_DOC_BYTES || file_name.is_empty() {
        return None;
    }
    let text = std::str::from_utf8(doc).ok()?;
    let opts = roxmltree::ParsingOptions { allow_dtd: false, nodes_limit: 1_000_000, ..Default::default() };
    let tree = roxmltree::Document::parse_with_options(text, opts).ok()?;
    let root = tree.root_element();
    if !root.tag_name().name().eq_ignore_ascii_case("metalink") {
        return None;
    }
    let mut hits = root.descendants().filter(|n| {
        n.is_element() && n.tag_name().name() == "file" && n.attribute("name") == Some(file_name)
    });
    let file = hits.next()?;
    if hits.next().is_some() {
        // Two entries for one name: nobody can say which is meant.
        return None;
    }
    let mut out = Entry::default();
    for n in file.descendants().filter(roxmltree::Node::is_element) {
        match n.tag_name().name() {
            "size" => out.size = n.text().and_then(|t| t.trim().parse().ok()),
            "hash" if n.parent().is_some_and(|p| p.tag_name().name() != "pieces") => {
                let Some(a) = n.attribute("type").and_then(algorithm) else { continue };
                let Some(hex) = n.text().and_then(|t| hex_for(a, t)) else { continue };
                if out.whole.as_ref().is_none_or(|w| rank(a) > rank(w.algorithm)) {
                    out.whole = Some(Checksum { algorithm: a, hex });
                }
            }
            "pieces" => {
                let Some(a) = n.attribute("type").and_then(algorithm) else { continue };
                let Some(length) = n.attribute("length").and_then(|l| l.trim().parse::<u64>().ok()) else {
                    continue;
                };
                if !(MIN_PIECE..=MAX_PIECE).contains(&length) || rank(a) < 2 {
                    continue;
                }
                let mut hashes = Vec::new();
                for h in n.children().filter(|c| c.is_element() && c.tag_name().name() == "hash") {
                    match h.text().and_then(|t| hex_for(a, t)) {
                        Some(x) if hashes.len() < MAX_PIECES => hashes.push(x),
                        _ => {
                            hashes.clear();
                            break;
                        }
                    }
                }
                if !hashes.is_empty() && out.pieces.is_none() {
                    out.pieces = Some(Pieces { length, algorithm: a, hashes });
                }
            }
            _ => {}
        }
    }
    // Hashes of the whole file in a weak algorithm only: not offered as proof.
    if out.whole.as_ref().is_some_and(|w| rank(w.algorithm) < 2) {
        out.whole = None;
    }
    // Piece hashes that do not add up to the size the document itself states are dropped.
    if let (Some(p), Some(size)) = (&out.pieces, out.size)
        && !p.covers(size)
    {
        out.pieces = None;
    }
    (out.whole.is_some() || out.pieces.is_some()).then_some(out)
}

/// The address of a Metalink named by a `Link` header (`rel=describedby`, type
/// `application/metalink4+xml` or `application/metalink+xml`), as written there.
pub fn described_by(link_header: &str) -> Option<String> {
    for item in split_links(link_header) {
        let Some((target, params)) = item.split_once('>') else { continue };
        let Some(target) = target.trim().strip_prefix('<') else { continue };
        let p = params.to_ascii_lowercase();
        let describes = p.contains("rel=\"describedby\"") || p.contains("rel=describedby");
        let metalink = p.contains("metalink");
        if describes && metalink && !target.is_empty() && target.len() <= 2048 {
            return Some(target.to_string());
        }
    }
    None
}

/// Splits on the commas that separate link values, not those inside `<...>` or quotes.
fn split_links(h: &str) -> Vec<&str> {
    let (mut out, mut start, mut angle, mut quote) = (Vec::new(), 0, false, false);
    for (i, c) in h.char_indices() {
        match c {
            '<' if !quote => angle = true,
            '>' if !quote => angle = false,
            '"' => quote = !quote,
            ',' if !angle && !quote => {
                out.push(&h[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&h[start..]);
    out.truncate(64);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(c: char) -> String {
        c.to_string().repeat(64)
    }

    fn v4(name: &str, size: u64, piece: u64, n: usize) -> String {
        let pieces: String =
            (0..n).map(|i| format!("<hash>{}</hash>", h(char::from(b'a' + i as u8)))).collect();
        format!(
            r#"<?xml version="1.0"?><metalink xmlns="urn:ietf:params:xml:ns:metalink">
<file name="{name}"><size>{size}</size><hash type="sha-256">{}</hash><pieces length="{piece}" type="sha-256">{pieces}</pieces>
<url>https://elsewhere.example/{name}</url></file></metalink>"#,
            h('f')
        )
    }

    #[test]
    fn reads_the_entry_for_the_exact_name() {
        let doc = v4("a.iso", 40_000, 16_384, 3);
        let e = entry_for(doc.as_bytes(), "a.iso").unwrap();
        assert_eq!(e.whole.unwrap().hex, h('f'));
        let p = e.pieces.unwrap();
        assert!(p.covers(40_000));
        assert_eq!(p.span(2, 40_000), (32_768, 40_000));
        assert!(entry_for(doc.as_bytes(), "b.iso").is_none(), "another file's entry is not an answer");
        assert!(entry_for(doc.as_bytes(), "A.iso").is_none());
    }

    #[test]
    fn pieces_that_do_not_cover_the_stated_size_are_dropped() {
        let doc = v4("a.iso", 100_000, 16_384, 3);
        let e = entry_for(doc.as_bytes(), "a.iso").unwrap();
        assert!(e.pieces.is_none());
        assert!(e.whole.is_some());
    }

    #[test]
    fn weak_only_and_hostile_documents_give_nothing() {
        let weak = r#"<metalink><file name="a"><hash type="md5">d41d8cd98f00b204e9800998ecf8427e</hash></file></metalink>"#;
        assert!(entry_for(weak.as_bytes(), "a").is_none());
        let dtd = format!(
            r#"<!DOCTYPE x [<!ENTITY a "{}">]><metalink><file name="a"/></metalink>"#,
            "&a;".repeat(10)
        );
        assert!(entry_for(dtd.as_bytes(), "a").is_none());
        assert!(entry_for(b"\xff\xfe<metalink/>", "a").is_none());
        let twice = format!(
            r#"<metalink><file name="a"><hash type="sha-256">{}</hash></file><file name="a"><hash type="sha-256">{}</hash></file></metalink>"#,
            h('1'),
            h('2')
        );
        assert!(entry_for(twice.as_bytes(), "a").is_none());
    }

    #[test]
    fn version_3_layout() {
        let doc = format!(
            r#"<metalink version="3.0"><files><file name="a.bin"><size>32768</size><verification><hash type="sha256">{}</hash>
<pieces type="sha256" length="16384"><hash piece="0">{}</hash><hash piece="1">{}</hash></pieces></verification></file></files></metalink>"#,
            h('c'),
            h('1'),
            h('2')
        );
        let e = entry_for(doc.as_bytes(), "a.bin").unwrap();
        assert_eq!(e.whole.unwrap().hex, h('c'));
        assert_eq!(e.pieces.unwrap().hashes.len(), 2);
    }

    #[test]
    fn the_link_header_names_a_metalink_only_when_it_describes_the_file() {
        let v = r#"<https://mirror.example/a.meta4>; rel=duplicate, </a.iso.meta4>; rel="describedby"; type="application/metalink4+xml""#;
        assert_eq!(described_by(v).as_deref(), Some("/a.iso.meta4"));
        assert_eq!(described_by(r#"</next>; rel="next""#), None);
        assert_eq!(described_by(r#"</x.meta4>; rel="duplicate"; type="application/metalink4+xml""#), None);
        assert_eq!(described_by("<<<>>>,,,\"\""), None);
    }
}
