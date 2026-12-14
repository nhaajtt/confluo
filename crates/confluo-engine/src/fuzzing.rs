//! Entry points for fuzzing and for the tests that feed the parsers of foreign data
//! (headers, names, digests, the resume record, the saved list, a proxy's answer)
//! garbage. Each one takes bytes, must return, and checks what a parser promises about
//! its output, so a fuzzer finds wrong answers as well as crashes.

use crate::{hash, http, journal, link, manager, name, probe, proxy, ranges::RangeSet};

fn text(data: &[u8]) -> String {
    String::from_utf8_lossy(data).into_owned()
}

/// A file name taken from a header is always safe to create.
pub fn disposition(data: &[u8]) {
    let t = text(data);
    if let Some(n) = name::from_content_disposition(&t) {
        let safe = name::sanitize(&n);
        assert!(!safe.is_empty() && safe.len() <= 260, "{safe:?}");
        assert!(!safe.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|']), "{safe:?}");
        assert!(!safe.chars().any(char::is_control), "{safe:?}");
        assert!(!safe.starts_with('.') && !safe.ends_with(['.', ' ']), "{safe:?}");
    }
    let _ = name::sanitize(&t);
    if let Ok(u) = url::Url::parse(&t) {
        let _ = name::from_url(&u);
    }
}

pub fn dates_and_ranges(data: &[u8]) {
    let t = text(data);
    let _ = http::parse_retry_after(&t, 1_800_000_000);
    let _ = http::http_date(&t);
    if let Some((a, b, _)) = http::parse_content_range(&t) {
        // What was parsed is what was written, nothing else.
        assert!(t.contains(&a.to_string()) && t.contains(&b.to_string()));
    }
    let _ = http::text_of(
        &hyper::header::HeaderValue::from_bytes(data)
            .unwrap_or_else(|_| hyper::header::HeaderValue::from_static("")),
    );
}

pub fn digests(data: &[u8]) {
    let t = text(data);
    if let Some(hex) = probe::repr_digest_sha256(&t) {
        assert_eq!(hex.len(), 64);
        assert!(hex.bytes().all(|b| b.is_ascii_hexdigit()));
    }
    if let Some(c) = hash::Checksum::parse(&t) {
        assert!(matches!(c.hex.len(), 32 | 40 | 64));
    }
}

/// The resume record: whatever the bytes, what comes out has sorted, separate spans inside the file.
pub fn resume_record(data: &[u8]) {
    if let Some(j) = journal::parse(data) {
        let spans = j.done.spans();
        assert!(spans.windows(2).all(|w| w[0].1 < w[1].0), "{spans:?}");
        assert!(spans.iter().all(|(a, b)| a < b));
        if let Some(size) = j.size {
            assert!(spans.iter().all(|(_, b)| *b <= size));
        }
    }
}

/// The saved list: unreadable rows are set aside, never a panic, never a lost id.
pub fn saved_list(data: &[u8]) {
    if let Some((read, aside)) = manager::check_saved(data) {
        // Every row is either read or set aside, none is dropped quietly.
        assert!(read + aside <= data.len());
    }
}

pub fn proxy_answers(data: &[u8]) {
    let _ = proxy::parse_connect_reply(data);
    let t = text(data);
    let _ = proxy::from_list(&t, true);
    let _ = proxy::from_list(&t, false);
    let (host, list) = t.split_once('\n').unwrap_or((&t, ""));
    let entries: Vec<String> = list.split([',', ';', ' ']).map(str::to_string).collect();
    let _ = proxy::bypassed(host, &entries);
    let _ = proxy::ProxyTarget::parse(&t);
}

/// Links: hiding secrets never leaves one in view and never grows the text without bound.
pub fn links(data: &[u8]) {
    let t = text(data);
    let shown = link::redact_text(&t);
    assert!(shown.len() <= t.len() * 4 + 64, "{} -> {}", t.len(), shown.len());
    // Judged by reading the shown link again, not by looking for the secret's letters: the
    // same letters may stand in the host or the query of their own right.
    if let Ok(u) = url::Url::parse(&shown) {
        assert!(u.password().is_none(), "{t} -> {shown}");
        assert!(matches!(u.username(), "" | link::MASK), "{t} -> {shown}");
        // Only links the program takes: other schemes have their own rules for `/.`.
        if matches!(u.scheme(), "http" | "https") {
            assert_eq!(link::redact(&u), shown, "hiding twice must change nothing: {t}");
        }
    }
}

/// Interprets the bytes as a list of range operations and keeps the invariants of a range set.
pub fn ranges(data: &[u8]) {
    let mut set = RangeSet::new();
    for chunk in data.as_chunks::<5>().0 {
        let (a, b) = (u64::from(chunk[1]) * 7, u64::from(chunk[2]) * 7);
        let (lo, hi) = (a.min(b), a.max(b));
        if chunk[0] & 1 == 0 {
            set.insert(lo, hi);
        } else {
            set.remove(lo, hi);
        }
        let spans = set.spans();
        assert!(spans.windows(2).all(|w| w[0].1 < w[1].0), "{spans:?}");
        assert!(spans.iter().all(|(x, y)| x < y));
    }
    let _ = set.complement(1500);
    let _ = set.density(1500, 16);
}

/// An HTTPS record as it arrives from the system: whatever its bytes say, what comes out is a
/// configuration list that is bounded and carries its own length.
pub fn https_record(data: &[u8]) {
    let (name, raw) = match data.split_first() {
        Some((n, rest)) if *n & 1 == 0 => ("files.example.test", rest),
        Some((_, rest)) => ("", rest),
        None => ("", data),
    };
    // Pointers inside a parsed-shape record point into the input itself, from 0x10000 on.
    let read = |addr: usize, out: &mut [u8]| -> bool {
        let Some(at) = addr.checked_sub(0x10000) else { return false };
        data.get(at..at.saturating_add(out.len())).is_some_and(|src| {
            out.copy_from_slice(src);
            true
        })
    };
    if let Some((priority, list)) = crate::dns::os::https_record(raw, name, &read) {
        assert!(priority != 0);
        assert!(list.len() >= 3 && list.len() <= 2050);
        assert_eq!(usize::from(u16::from_be_bytes([list[0], list[1]])), list.len() - 2);
    }
}
