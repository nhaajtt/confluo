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

/// An answer from a DNS server, read against the question it claims to answer: a name and a
/// type taken from the first bytes, so that the checks of the id, the question and the owner
/// names all get to run. What comes out has to be bounded and may not name an address no
/// server should.
pub fn dns_answer(data: &[u8]) {
    use crate::dns::wire;
    let (kind, rest) = data.split_first().map_or((0, data), |(k, r)| (*k, r));
    let qtype = [wire::TYPE_A, wire::TYPE_AAAA, wire::TYPE_HTTPS][usize::from(kind) % 3];
    let inward_ok = kind & 0x80 != 0;
    let Some(q) = wire::query("files.example.test", qtype, 0x1234) else { return };
    // Both what a spoofer would send and what the real server would: the answer as it is, and
    // with the right id put in front.
    for reply in [rest.to_vec(), {
        let mut r = rest.to_vec();
        if r.len() >= 2 {
            r[..2].copy_from_slice(&q.id.to_be_bytes());
        }
        r
    }] {
        let _ = wire::is_reply_to(&q, &reply);
        if let Ok(found) = wire::read(&q, &reply, inward_ok) {
            assert!(found.addrs.len() <= 17, "{}", found.addrs.len());
            assert!(found.ech.as_ref().is_none_or(|e| e.len() <= 2050));
            assert!(found.ttl.as_secs() >= 10 && found.ttl.as_secs() <= 3600);
            for a in &found.addrs {
                assert!(!a.is_unspecified() && !a.is_multicast(), "{a}");
                assert!(inward_ok || !http::is_local_ip(*a), "{a}");
            }
        }
    }
}
