//! DNS messages as the per-network resolver sends and reads them.
//!
//! An answer is hostile input: anyone who can guess a source port and an id, or who sits on the
//! path, can send one. So a query carries a random id and leaves from a random port, an answer
//! is read only if it is the answer to exactly that question, and what it may carry is bounded
//! before any of it is believed. The message itself is read by the `simple-dns` crate (which
//! stops compression loops); what this file adds is the checking of what it says.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::Duration;

use simple_dns::Packet;
use simple_dns::rdata::RData;

pub const TYPE_A: u16 = 1;
pub const TYPE_AAAA: u16 = 28;
pub const TYPE_HTTPS: u16 = 65;

/// The size of answer asked for (EDNS), a size every path carries without fragmenting.
pub const UDP_SIZE: u16 = 1232;
/// No answer longer than this is read, whatever it claims.
pub const MAX_MESSAGE: usize = 1500;
/// Records of each section an answer may carry before it is refused.
const MAX_RECORDS: u16 = 48;
/// Steps of a chain of aliases followed.
const MAX_CHAIN: usize = 8;
/// Addresses taken from one answer.
const MAX_ADDRS: usize = 16;
/// An ECH configuration list is a few hundred bytes.
const MAX_ECH: usize = 2048;
const MIN_TTL: u32 = 10;
const MAX_TTL: u32 = 3600;

/// A question as sent, and what an answer to it has to repeat.
#[derive(Debug, Clone)]
pub struct Query {
    pub id: u16,
    /// Lower case, no trailing dot.
    pub name: String,
    pub qtype: u16,
    pub bytes: Vec<u8>,
}

/// Why an answer was not believed (the resolver then asks the system instead).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reject {
    Malformed,
    NotOurAnswer,
    Truncated,
    ServerFailure,
    Refused,
    NoSuchName,
    Empty,
    TooMany,
    Inward,
    Bogus,
}

impl Reject {
    pub fn words(self) -> &'static str {
        match self {
            Reject::Malformed => "the answer could not be read",
            Reject::NotOurAnswer => "the answer was not for this question",
            Reject::Truncated => "the answer did not fit",
            Reject::ServerFailure => "the server failed",
            Reject::Refused => "the server refused",
            Reject::NoSuchName => "the server does not know the name",
            Reject::Empty => "the server has no address for the name",
            Reject::TooMany => "the answer carried more than any real one",
            Reject::Inward => "a public name was answered with an address inside the network",
            Reject::Bogus => "the answer held an address no server should name",
        }
    }
}

fn valid_label(l: &str) -> bool {
    !l.is_empty()
        && l.len() <= 63
        && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        && !l.starts_with('-')
}

/// A name that may be sent: letters, digits, hyphen and underscore labels (internationalised
/// names arrive already in their `xn--` form), at most 253 characters.
pub fn clean_name(name: &str) -> Option<String> {
    let n = name.trim_end_matches('.').to_ascii_lowercase();
    (!n.is_empty() && n.len() <= 253 && n.split('.').all(valid_label)).then_some(n)
}

/// The question for `name`, with the given random `id`, and a size limit for the answer.
pub fn query(name: &str, qtype: u16, id: u16) -> Option<Query> {
    let name = clean_name(name)?;
    let mut b = Vec::with_capacity(64);
    b.extend_from_slice(&id.to_be_bytes());
    b.extend_from_slice(&[0x01, 0x00]); // recursion desired
    b.extend_from_slice(&[0, 1, 0, 0, 0, 0, 0, 1]); // one question, one additional (OPT)
    for l in name.split('.') {
        b.push(l.len() as u8);
        b.extend_from_slice(l.as_bytes());
    }
    b.push(0);
    b.extend_from_slice(&qtype.to_be_bytes());
    b.extend_from_slice(&1u16.to_be_bytes()); // class IN
    // EDNS0: root name, type OPT, our UDP size, no flags, no options.
    b.extend_from_slice(&[0, 0, 41]);
    b.extend_from_slice(&UDP_SIZE.to_be_bytes());
    b.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
    Some(Query { id, name, qtype, bytes: b })
}

fn name_text(n: &simple_dns::Name<'_>) -> String {
    n.to_string().trim_end_matches('.').to_ascii_lowercase()
}

/// A cheap test whether `reply` could be the answer to `q`: it is a response with the id, and its
/// one question is ours. Used while waiting, so a spoof that gets the id wrong is skipped.
pub fn is_reply_to(q: &Query, reply: &[u8]) -> bool {
    if reply.len() < 12
        || reply.len() > MAX_MESSAGE
        || reply[0..2] != q.id.to_be_bytes()
        || reply[2] & 0x80 == 0
    {
        return false;
    }
    let Ok(p) = Packet::parse(reply) else { return false };
    p.questions.len() == 1
        && name_text(&p.questions[0].qname) == q.name
        && match p.questions[0].qtype {
            simple_dns::QTYPE::TYPE(t) => u16::from(t),
            _ => 0,
        } == q.qtype
}

/// What an answer holds that is worth keeping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub addrs: Vec<IpAddr>,
    /// An ECH configuration list from an HTTPS record, when the answer carries one.
    pub ech: Option<Vec<u8>>,
    pub ttl: Duration,
}

fn clamp_ttl(t: u32) -> Duration {
    Duration::from_secs(u64::from(t.clamp(MIN_TTL, MAX_TTL)))
}

/// Addresses no name has a reason to resolve to; `inward_ok` is whether the link itself was
/// already inside the network (then a private address is no surprise).
fn judge_addrs(addrs: &[IpAddr], inward_ok: bool) -> Result<(), Reject> {
    for a in addrs {
        let bogus = match a {
            IpAddr::V4(v) => v.is_unspecified() || v.is_multicast() || v.is_broadcast(),
            IpAddr::V6(v) => v.is_unspecified() || v.is_multicast(),
        };
        if bogus {
            return Err(Reject::Bogus);
        }
        if !inward_ok && crate::http::is_local_ip(*a) {
            return Err(Reject::Inward);
        }
    }
    Ok(())
}

/// Reads `reply` as the answer to `q`. Believed only if it is a complete, non-truncated response
/// with the id and the one question of `q`, with no more records than a real answer has; only
/// records that belong to the name asked (or to a chain of aliases starting there, at most eight
/// long) are taken, whatever else the message carries.
pub fn read(q: &Query, reply: &[u8], inward_ok: bool) -> Result<Found, Reject> {
    if reply.len() < 12 || reply.len() > MAX_MESSAGE {
        return Err(Reject::Malformed);
    }
    if reply[0..2] != q.id.to_be_bytes() || reply[2] & 0x80 == 0 || (reply[2] >> 3) & 0x0f != 0 {
        return Err(Reject::NotOurAnswer);
    }
    let counts = |at: usize| u16::from_be_bytes([reply[at], reply[at + 1]]);
    if counts(4) != 1 {
        return Err(Reject::NotOurAnswer);
    }
    if counts(6) > MAX_RECORDS || counts(8) > MAX_RECORDS || counts(10) > MAX_RECORDS {
        return Err(Reject::TooMany);
    }
    if reply[2] & 0x02 != 0 {
        return Err(Reject::Truncated);
    }
    match reply[3] & 0x0f {
        0 => {}
        2 => return Err(Reject::ServerFailure),
        3 => return Err(Reject::NoSuchName),
        5 => return Err(Reject::Refused),
        _ => return Err(Reject::ServerFailure),
    }
    let p = Packet::parse(reply).map_err(|_| Reject::Malformed)?;
    if p.questions.len() != 1 || name_text(&p.questions[0].qname) != q.name {
        return Err(Reject::NotOurAnswer);
    }
    match p.questions[0].qtype {
        simple_dns::QTYPE::TYPE(t) if u16::from(t) == q.qtype => {}
        _ => return Err(Reject::NotOurAnswer),
    }
    // The names an answer may speak for: the one asked, and each alias that leads on from it.
    let mut chain = vec![q.name.clone()];
    for _ in 0..MAX_CHAIN {
        let mut grew = false;
        for rr in &p.answers {
            if let RData::CNAME(target) = &rr.rdata
                && chain.contains(&name_text(&rr.name))
            {
                let t = name_text(&target.0);
                if !chain.contains(&t) && chain.len() <= MAX_CHAIN {
                    chain.push(t);
                    grew = true;
                }
            }
        }
        if !grew {
            break;
        }
    }
    let mut addrs: Vec<IpAddr> = Vec::new();
    let mut ech: Option<(u16, Vec<u8>)> = None;
    let mut ttl = u32::MAX;
    for rr in &p.answers {
        if !chain.contains(&name_text(&rr.name)) {
            continue;
        }
        match (&rr.rdata, q.qtype) {
            (RData::A(a), TYPE_A) => {
                ttl = ttl.min(rr.ttl);
                addrs.push(IpAddr::V4(Ipv4Addr::from(a.address)));
            }
            (RData::AAAA(a), TYPE_AAAA) => {
                ttl = ttl.min(rr.ttl);
                addrs.push(IpAddr::V6(Ipv6Addr::from(a.address)));
            }
            (RData::HTTPS(h), TYPE_HTTPS) => {
                ttl = ttl.min(rr.ttl);
                let svc = &h.0;
                // Service mode for the name itself only (an alias or another target says
                // nothing that can be used here).
                let own = svc.target.to_string().trim_end_matches('.').is_empty()
                    || name_text(&svc.target) == q.name;
                if svc.priority != 0
                    && own
                    && let Some(simple_dns::rdata::SVCParam::Ech(bytes)) = svc.get_param(5)
                    && bytes.len() <= MAX_ECH
                    && !bytes.is_empty()
                    && ech.as_ref().is_none_or(|(prio, _)| svc.priority < *prio)
                {
                    // The crate hands over the list without its own two-byte length; the whole list is
                    // what a TLS library takes.
                    let mut list = (bytes.len() as u16).to_be_bytes().to_vec();
                    list.extend_from_slice(bytes);
                    ech = Some((svc.priority, list));
                }
            }
            _ => {}
        }
        if addrs.len() > MAX_ADDRS {
            return Err(Reject::TooMany);
        }
    }
    if q.qtype == TYPE_HTTPS {
        return Ok(Found { addrs: Vec::new(), ech: ech.map(|(_, b)| b), ttl: clamp_ttl(ttl) });
    }
    if addrs.is_empty() {
        return Err(Reject::Empty);
    }
    judge_addrs(&addrs, inward_ok)?;
    Ok(Found { addrs, ech: None, ttl: clamp_ttl(ttl) })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An answer to `q` with these address records (built by hand, as a server would).
    pub fn answer(q: &Query, owner: &str, addrs: &[Ipv4Addr], rcode: u8, flags2: u8) -> Vec<u8> {
        let mut m = q.bytes[..q.bytes.len() - 11].to_vec(); // header + question, without OPT
        m[2] = 0x81 | flags2;
        m[3] = 0x80 | rcode;
        m[6..8].copy_from_slice(&(addrs.len() as u16).to_be_bytes());
        m[10..12].copy_from_slice(&0u16.to_be_bytes());
        for a in addrs {
            for l in owner.split('.') {
                m.push(l.len() as u8);
                m.extend_from_slice(l.as_bytes());
            }
            m.push(0);
            m.extend_from_slice(&[0, 1, 0, 1, 0, 0, 1, 0, 0, 4]);
            m.extend_from_slice(&a.octets());
        }
        m
    }

    fn q() -> Query {
        query("Files.Example.com.", TYPE_A, 0x1234).unwrap()
    }

    #[test]
    fn a_good_answer_is_read_and_a_question_is_clean() {
        let q = q();
        assert_eq!(q.name, "files.example.com");
        let m = answer(&q, "files.example.com", &[Ipv4Addr::new(93, 184, 216, 34)], 0, 0);
        let f = read(&q, &m, false).unwrap();
        assert_eq!(f.addrs, vec![IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34))]);
        assert!(is_reply_to(&q, &m));
        assert!(query("bad name.example", TYPE_A, 1).is_none() && query("", TYPE_A, 1).is_none());
        assert!(query(&format!("{}.com", "a".repeat(64)), TYPE_A, 1).is_none());
    }

    #[test]
    fn an_answer_for_another_id_question_or_owner_is_not_ours() {
        let q = q();
        let m = answer(&q, "files.example.com", &[Ipv4Addr::new(93, 184, 216, 34)], 0, 0);
        let mut other_id = m.clone();
        other_id[1] ^= 1;
        assert_eq!(read(&q, &other_id, false), Err(Reject::NotOurAnswer));
        assert!(!is_reply_to(&q, &other_id));
        let other_q = query("evil.example.com", TYPE_A, 0x1234).unwrap();
        assert_eq!(read(&other_q, &m, false), Err(Reject::NotOurAnswer));
        // A record for a name nobody asked about is ignored, never taken.
        let planted = answer(&q, "bank.example.net", &[Ipv4Addr::new(93, 184, 216, 34)], 0, 0);
        assert_eq!(read(&q, &planted, false), Err(Reject::Empty));
        // Not a response at all.
        let mut asked = m.clone();
        asked[2] &= 0x7f;
        assert_eq!(read(&q, &asked, false), Err(Reject::NotOurAnswer));
    }

    #[test]
    fn failures_truncation_and_oversize_are_refused() {
        let q = q();
        let ip = [Ipv4Addr::new(93, 184, 216, 34)];
        assert_eq!(read(&q, &answer(&q, "files.example.com", &ip, 2, 0), false), Err(Reject::ServerFailure));
        assert_eq!(read(&q, &answer(&q, "files.example.com", &ip, 3, 0), false), Err(Reject::NoSuchName));
        assert_eq!(read(&q, &answer(&q, "files.example.com", &ip, 5, 0), false), Err(Reject::Refused));
        assert_eq!(read(&q, &answer(&q, "files.example.com", &ip, 0, 2), false), Err(Reject::Truncated));
        assert_eq!(read(&q, &vec![0u8; MAX_MESSAGE + 1], false), Err(Reject::Malformed));
        assert_eq!(read(&q, &[], false), Err(Reject::Malformed));
        let mut many = answer(&q, "files.example.com", &ip, 0, 0);
        many[6..8].copy_from_slice(&5000u16.to_be_bytes());
        assert_eq!(read(&q, &many, false), Err(Reject::TooMany));
    }

    #[test]
    fn a_public_name_answered_with_an_inside_address_is_judged_like_a_redirect() {
        let q = q();
        for bad in [[127, 0, 0, 1], [10, 0, 0, 7], [192, 168, 1, 1], [169, 254, 1, 1], [100, 64, 1, 1]] {
            let m = answer(&q, "files.example.com", &[Ipv4Addr::from(bad)], 0, 0);
            assert_eq!(read(&q, &m, false), Err(Reject::Inward), "{bad:?}");
            // A link that started inside may resolve inside.
            assert!(read(&q, &m, true).is_ok(), "{bad:?}");
        }
        let mixed = answer(
            &q,
            "files.example.com",
            &[Ipv4Addr::new(93, 184, 216, 34), Ipv4Addr::new(10, 0, 0, 7)],
            0,
            0,
        );
        assert_eq!(read(&q, &mixed, false), Err(Reject::Inward), "a public answer with a private one in it");
        let zero = answer(&q, "files.example.com", &[Ipv4Addr::UNSPECIFIED], 0, 0);
        assert_eq!(read(&q, &zero, true), Err(Reject::Bogus), "0.0.0.0 is how a blocker says no");
    }

    /// Every one-byte change of a good answer, to every other value that matters, is read or
    /// refused, and what is read stays within bounds.
    #[test]
    fn every_single_byte_change_of_a_good_answer_is_read_or_refused() {
        let q = q();
        let good = answer(
            &q,
            "files.example.com",
            &[Ipv4Addr::new(93, 184, 216, 34), Ipv4Addr::new(93, 184, 216, 35)],
            0,
            0,
        );
        for at in 0..good.len() {
            for v in [0u8, 1, 0x7f, 0x80, 0xc0, 0xff, good[at] ^ 1] {
                let mut m = good.clone();
                m[at] = v;
                if let Ok(f) = read(&q, &m, false) {
                    assert!(f.addrs.len() <= 17 && !f.addrs.is_empty());
                    assert!(f.addrs.iter().all(|a| !crate::http::is_local_ip(*a)), "{at} {v}: {f:?}");
                }
            }
        }
    }

    #[test]
    fn an_https_record_gives_its_ech_keys_for_service_mode_only() {
        let q = query("ech.example.com", TYPE_HTTPS, 7).unwrap();
        let mut m = q.bytes[..q.bytes.len() - 11].to_vec();
        m[2] = 0x81;
        m[3] = 0x80;
        m[6..8].copy_from_slice(&1u16.to_be_bytes());
        m[10..12].copy_from_slice(&0u16.to_be_bytes());
        let mut owner = Vec::new();
        for l in "ech.example.com".split('.') {
            owner.push(l.len() as u8);
            owner.extend_from_slice(l.as_bytes());
        }
        owner.push(0);
        let rr = |rd: &[u8]| {
            let mut r = m.clone();
            r.extend_from_slice(&owner);
            r.extend_from_slice(&[0, 65, 0, 1, 0, 0, 0, 60]);
            r.extend_from_slice(&(rd.len() as u16).to_be_bytes());
            r.extend_from_slice(rd);
            r
        };
        let service = rr(&[0, 1, 0, 0, 5, 0, 6, 0, 4, 1, 2, 3, 4]);
        assert_eq!(read(&q, &service, false).unwrap().ech, Some(vec![0, 4, 1, 2, 3, 4]));
        // Alias mode (priority 0) says nothing that can be used.
        let alias = rr(&[0, 0, 0, 0, 5, 0, 6, 0, 4, 1, 2, 3, 4]);
        assert_eq!(read(&q, &alias, false).unwrap().ech, None);
    }

    #[test]
    fn a_compression_loop_and_garbage_never_panic() {
        let q = q();
        let mut m = answer(&q, "files.example.com", &[Ipv4Addr::new(93, 184, 216, 34)], 0, 0);
        // The owner name of the answer points at itself.
        let at = m.len() - 16;
        m[at] = 0xc0;
        m[at + 1] = at as u8;
        let _ = read(&q, &m, false);
        for n in 0..m.len() {
            let _ = read(&q, &m[..n], false);
        }
        let junk: Vec<u8> = (0..300u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
        let _ = read(&q, &junk, false);
    }
}
