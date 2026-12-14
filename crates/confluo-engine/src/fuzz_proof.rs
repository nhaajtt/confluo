//! Fuzz entry points for the parsers of what servers send as proof: checksum lists,
//! Metalink documents, store answers. Each takes bytes, must return, and checks what the
//! parser promises about its output.

use crate::proof::{lists, metalink, stores};

pub fn checksum_lists(data: &[u8]) {
    let name = "tool-1.0.zip";
    for said in [lists::sha256_of(data, name), lists::sha256_sidecar(data, name)] {
        if let lists::Said::Hash(c) = said {
            assert_eq!(c.hex.len(), 64);
            // A hash is only ever taken from text that holds it, and the name.
            assert!(String::from_utf8_lossy(data).to_ascii_lowercase().contains(&c.hex));
        }
    }
}

pub fn metalink_docs(data: &[u8]) {
    if let Some(e) = metalink::entry_for(data, "a.iso") {
        if let Some(p) = &e.pieces {
            assert!(!p.hashes.is_empty() && p.length >= 16 * 1024);
            if let Some(size) = e.size {
                assert!(p.covers(size));
            }
        }
        assert!(e.whole.is_some() || e.pieces.is_some());
    }
    let t = String::from_utf8_lossy(data);
    let _ = metalink::described_by(&t);
}

pub fn store_answers(data: &[u8]) {
    for u in [
        "https://github.com/o/r/releases/download/v1/a.zip",
        "https://huggingface.co/o/m/resolve/main/d/a.bin",
        "https://files.pythonhosted.org/packages/a/b/pkg-1.0.tar.gz",
        "https://registry.npmjs.org/pkg/-/pkg-1.0.0.tgz",
    ] {
        let plan = stores::plan(&url::Url::parse(u).unwrap()).unwrap();
        if let Some(c) = stores::hash_in(&plan, data) {
            assert!(c.hex.bytes().all(|b| b.is_ascii_hexdigit()));
        }
    }
    if let Ok(u) = url::Url::parse(&String::from_utf8_lossy(data)) {
        let _ = stores::plan(&u);
    }
}
