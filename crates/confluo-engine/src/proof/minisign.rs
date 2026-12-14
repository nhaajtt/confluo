//! minisign: a signature file beside the download (`<file>.minisig`) checked with a public
//! key that the user typed, or pinned for the site the link names. No key, no check: a
//! signature found next to a file by a stranger says nothing about who should have made it.
//!
//! Only signatures over the BLAKE2b hash of the file (what `minisign` writes by default) are
//! accepted (and the post-quantum SLH-DSA ones of minisign 2), which lets a file of any size be
//! checked in constant memory; the old format, which signs the whole file in memory, is "not checked". The trusted comment in the
//! signature is never shown: it is text from the server.

use std::io::Read;
use std::path::Path;

use minisign_verify::{PublicKey, Signature};

/// A signature file is a few hundred bytes.
pub const MAX_SIGNATURE_BYTES: usize = 8 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Signed with the key given, for exactly this file.
    Signed,
    /// The signature is by the key but not for these bytes.
    Broken,
    /// It could not be checked, for this reason.
    NotChecked(String),
}

/// The key as typed: the base64 line (`RWQ...`), or a whole `.pub` file with its comment line.
pub fn parse_key(text: &str) -> Option<PublicKey> {
    let t = text.trim();
    if t.len() > 512 {
        return None;
    }
    PublicKey::from_base64(t).ok().or_else(|| PublicKey::decode(t).ok())
}

/// Whether `text` is a usable key (checked when the user enters it).
pub fn key_is_valid(text: &str) -> bool {
    parse_key(text).is_some()
}

pub fn verify(sig_file: &[u8], key_text: &str, file: &Path) -> Outcome {
    if sig_file.len() > MAX_SIGNATURE_BYTES {
        return Outcome::NotChecked("the signature file is far larger than any real one".into());
    }
    let Some(key) = parse_key(key_text) else {
        return Outcome::NotChecked("the key is not a minisign public key".into());
    };
    let Ok(text) = std::str::from_utf8(sig_file) else {
        return Outcome::NotChecked("the signature file could not be read".into());
    };
    let Ok(sig) = Signature::decode(text) else {
        return Outcome::NotChecked("the signature file could not be read".into());
    };
    let mut stream = match key.verify_stream(&sig) {
        Ok(s) => s,
        Err(minisign_verify::Error::UnsupportedLegacyMode) => {
            return Outcome::NotChecked(
                "the signature is in minisign's old format, which signs the whole file in memory".into(),
            );
        }
        Err(minisign_verify::Error::UnexpectedAlgorithm) => {
            return Outcome::NotChecked("the signature uses another algorithm than the key".into());
        }
        Err(_) => {
            return Outcome::NotChecked("the signature was made with another key than the one given".into());
        }
    };
    let Ok(mut f) = std::fs::File::open(file) else {
        return Outcome::NotChecked("the file could not be read".into());
    };
    let mut buf = vec![0u8; 1 << 20];
    loop {
        match f.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => stream.update(&buf[..n]),
            Err(_) => return Outcome::NotChecked("the file could not be read".into()),
        }
    }
    match stream.finalize() {
        Ok(()) => Outcome::Signed,
        Err(_) => Outcome::Broken,
    }
}
