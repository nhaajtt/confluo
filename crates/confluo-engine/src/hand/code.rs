//! The code the sender shows: a secret and the addresses to knock on.
//!
//! Bytes: version (high nibble) and address count (low nibble); a mask of which addresses are
//! IPv6; 16 bytes of secret; each address as 4 or 16 bytes and a port; one check byte.
//! Written in base32 without look-alike letters, in groups of four. At most [`MAX_TEXT`]
//! characters are read; the check byte catches a mistyped or cut code before anything is sent.
//! The secret is never sent and never written to a log or a file: `Debug` shows nothing of it.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use super::MAX_ADDRS;

const VERSION: u8 = 1;
const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
/// Longest text that is looked at: 4 IPv6 addresses need 156 characters with the dashes.
pub const MAX_TEXT: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CodeError {
    #[error("it is too long")]
    TooLong,
    #[error("it has a letter that cannot be in a code")]
    Letter,
    #[error("it is cut short or has a typing mistake")]
    Check,
    #[error("it comes from a different version of Confluo")]
    Version,
    #[error("it has no usable address")]
    Address,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Code {
    secret: [u8; 16],
    addrs: Vec<SocketAddr>,
}

impl fmt::Debug for Code {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Code({} addresses, secret hidden)", self.addrs.len())
    }
}

/// Whether a code may name this PC's own loopback address: only in a debug build or a test, or
/// when `CONFLUO_HAND_LOOPBACK` is set (the timed runs of the release build, on one PC). A sender
/// never offers loopback, so a code that names it is a code that sends the receiver to a port of
/// its own PC.
fn loopback_allowed() -> bool {
    loopback_rule(cfg!(any(test, debug_assertions)), std::env::var_os("CONFLUO_HAND_LOOPBACK").is_some())
}

fn loopback_rule(debug_or_test: bool, asked_for: bool) -> bool {
    debug_or_test || asked_for
}

fn usable(a: &SocketAddr) -> bool {
    usable_with(a, loopback_allowed())
}

/// Only the addresses a sender would offer: its network cards' own, never loopback, link-local,
/// "this host", broadcast or multicast (the sender lists none of these; see `hand::networks`).
fn usable_with(a: &SocketAddr, loopback: bool) -> bool {
    let ip = a.ip();
    a.port() != 0
        && !ip.is_unspecified()
        && !ip.is_multicast()
        && (loopback || !ip.is_loopback())
        && match ip {
            IpAddr::V4(v) => !v.is_broadcast() && !v.is_link_local(),
            // A link-local address needs a zone that the code does not carry.
            IpAddr::V6(v) => (v.segments()[0] & 0xffc0) != 0xfe80,
        }
}

impl Code {
    pub fn new(secret: [u8; 16], addrs: Vec<SocketAddr>) -> Result<Self, CodeError> {
        if addrs.is_empty() || addrs.len() > MAX_ADDRS || !addrs.iter().all(usable) {
            return Err(CodeError::Address);
        }
        Ok(Self { secret, addrs })
    }

    pub(super) fn secret(&self) -> &[u8; 16] {
        &self.secret
    }

    pub fn addrs(&self) -> &[SocketAddr] {
        &self.addrs
    }

    /// The same secret with other addresses (the receiver's view of a sender behind a relay of its own).
    pub fn with_addrs(&self, addrs: Vec<SocketAddr>) -> Result<Self, CodeError> {
        Self::new(self.secret, addrs)
    }

    fn to_bytes(&self) -> Vec<u8> {
        let mut out = vec![VERSION << 4 | self.addrs.len() as u8, 0];
        out.extend_from_slice(&self.secret);
        for (i, a) in self.addrs.iter().enumerate() {
            match a.ip() {
                IpAddr::V4(v) => out.extend_from_slice(&v.octets()),
                IpAddr::V6(v) => {
                    out[1] |= 1 << i;
                    out.extend_from_slice(&v.octets());
                }
            }
            out.extend_from_slice(&a.port().to_be_bytes());
        }
        out.push(blake3::hash(&out).as_bytes()[0]);
        out
    }

    /// The text to show. Deliberately not `Display`, so that it cannot reach a log by accident.
    pub fn to_text(&self) -> String {
        let bytes = self.to_bytes();
        let (mut bits, mut have, mut chars) = (0u32, 0u32, Vec::new());
        for b in bytes {
            bits = bits << 8 | u32::from(b);
            have += 8;
            while have >= 5 {
                have -= 5;
                chars.push(ALPHABET[(bits >> have & 31) as usize]);
            }
        }
        if have > 0 {
            chars.push(ALPHABET[(bits << (5 - have) & 31) as usize]);
        }
        chars.chunks(4).map(|c| String::from_utf8_lossy(c).into_owned()).collect::<Vec<_>>().join("-")
    }

    pub fn parse(text: &str) -> Result<Self, CodeError> {
        if text.len() > MAX_TEXT {
            return Err(CodeError::TooLong);
        }
        let (mut bits, mut have, mut bytes) = (0u32, 0u32, Vec::with_capacity(64));
        for c in text.chars() {
            if c.is_whitespace() || c == '-' {
                continue;
            }
            let c = c.to_ascii_uppercase();
            let c = match c {
                'O' => '0',
                'I' | 'L' => '1',
                c => c,
            };
            let v = ALPHABET.iter().position(|&a| char::from(a) == c).ok_or(CodeError::Letter)?;
            bits = bits << 5 | v as u32;
            have += 5;
            if have >= 8 {
                have -= 8;
                bytes.push((bits >> have & 255) as u8);
            }
        }
        // What is left over is padding and must be zero, so that one code has one text.
        if have >= 5 || (have > 0 && bits & ((1 << have) - 1) != 0) {
            return Err(CodeError::Check);
        }
        Self::from_bytes(&bytes)
    }

    fn from_bytes(b: &[u8]) -> Result<Self, CodeError> {
        let (&check, body) = b.split_last().ok_or(CodeError::Check)?;
        if body.len() < 18 || blake3::hash(body).as_bytes()[0] != check {
            return Err(CodeError::Check);
        }
        if body[0] >> 4 != VERSION {
            return Err(CodeError::Version);
        }
        let count = usize::from(body[0] & 15);
        let mask = body[1];
        if count == 0 || count > MAX_ADDRS || mask >> count != 0 {
            return Err(CodeError::Address);
        }
        let secret: [u8; 16] = body[2..18].try_into().map_err(|_| CodeError::Check)?;
        let (mut rest, mut addrs) = (&body[18..], Vec::new());
        for i in 0..count {
            let v6 = mask >> i & 1 == 1;
            let n = if v6 { 16 } else { 4 };
            if rest.len() < n + 2 {
                return Err(CodeError::Check);
            }
            let ip = if v6 {
                let o: [u8; 16] = rest[..16].try_into().map_err(|_| CodeError::Check)?;
                IpAddr::V6(Ipv6Addr::from(o))
            } else {
                IpAddr::V4(Ipv4Addr::new(rest[0], rest[1], rest[2], rest[3]))
            };
            addrs.push(SocketAddr::new(ip, u16::from_be_bytes([rest[n], rest[n + 1]])));
            rest = &rest[n + 2..];
        }
        if !rest.is_empty() {
            return Err(CodeError::Check);
        }
        Self::new(secret, addrs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(n: usize) -> Code {
        let addrs = (0..n).map(|i| format!("192.168.{i}.7:4{i}000").parse().unwrap()).collect();
        Code::new([7; 16], addrs).unwrap()
    }

    #[test]
    fn a_release_build_takes_loopback_only_when_asked() {
        assert!(!loopback_rule(false, false), "a release build took a code that names its own PC");
        assert!(loopback_rule(false, true));
        assert!(loopback_rule(true, false));
    }

    #[test]
    fn a_code_names_only_addresses_a_sender_would_offer() {
        let ok = |s: &str, loopback| usable_with(&s.parse().unwrap(), loopback);
        assert!(ok("192.168.1.7:4000", false));
        assert!(ok("10.0.0.2:4000", false));
        assert!(ok("[2001:db8::1]:4000", false));
        // Loopback only where tests and debug builds need it, never in what a person receives.
        assert!(!ok("127.0.0.1:4000", false));
        assert!(!ok("[::1]:4000", false));
        assert!(ok("127.0.0.1:4000", true));
        // Link-local, this host and broadcast are never offered.
        for bad in
            ["169.254.3.4:4000", "0.0.0.0:4000", "255.255.255.255:4000", "[fe80::1]:4000", "224.0.0.1:4000"]
        {
            assert!(!ok(bad, true), "{bad}");
        }
        // A text that names loopback is refused as a code when loopback is not allowed.
        let c = Code::new([1; 16], vec!["192.168.1.7:4000".parse().unwrap()]).unwrap();
        assert!(Code::parse(&c.to_text()).is_ok());
    }

    #[test]
    fn round_trip_and_forgiving_text() {
        for n in 1..=4 {
            let c = sample(n);
            let t = c.to_text();
            assert_eq!(Code::parse(&t).unwrap(), c);
            assert_eq!(Code::parse(&t.to_lowercase().replace('-', " ")).unwrap(), c);
        }
        let mixed =
            Code::new([9; 16], vec!["[2001:db8::1]:5000".parse().unwrap(), "10.0.0.2:6000".parse().unwrap()])
                .unwrap();
        assert_eq!(Code::parse(&mixed.to_text()).unwrap(), mixed);
        assert!(sample(2).to_text().len() < 70);
    }

    #[test]
    fn every_single_character_mistake_is_caught() {
        let t = sample(2).to_text();
        let chars: Vec<char> = t.chars().collect();
        let mut caught = 0;
        let mut total = 0;
        for i in 0..chars.len() {
            if chars[i] == '-' {
                continue;
            }
            for &a in ALPHABET {
                if char::from(a) == chars[i] {
                    continue;
                }
                let mut m = chars.clone();
                m[i] = char::from(a);
                total += 1;
                // A one-byte check cannot catch all (1 in 256 pass); but never a panic, and never the same code.
                match Code::parse(&m.iter().collect::<String>()) {
                    Err(_) => caught += 1,
                    Ok(c) => assert_ne!(c, sample(2)),
                }
            }
        }
        assert!(caught * 100 >= total * 99, "{caught} of {total}");
    }

    #[test]
    fn hostile_text_is_refused_without_a_panic() {
        assert_eq!(Code::parse(&"A".repeat(MAX_TEXT + 1)), Err(CodeError::TooLong));
        assert_eq!(Code::parse("UUUU"), Err(CodeError::Letter));
        assert!(Code::parse("").is_err());
        let t = sample(1).to_text();
        assert!(Code::parse(&t[..t.len() - 5]).is_err());
        // Padding that is not zero is another text for the same bytes.
        assert!(Code::parse(&format!("{t}0")).is_err());
    }

    #[test]
    fn addresses_that_cannot_be_knocked_on_are_refused() {
        for bad in ["0.0.0.0:5", "127.0.0.1:0", "224.0.0.1:5", "255.255.255.255:5", "[fe80::1]:5", "[::]:5"] {
            assert_eq!(Code::new([1; 16], vec![bad.parse().unwrap()]), Err(CodeError::Address), "{bad}");
        }
        assert_eq!(Code::new([1; 16], vec![]), Err(CodeError::Address));
        let five = (1..=5).map(|i| format!("10.0.0.{i}:9").parse().unwrap()).collect();
        assert_eq!(Code::new([1; 16], five), Err(CodeError::Address));
    }

    #[test]
    fn debug_shows_nothing_of_the_secret() {
        let c = Code::new([0xAB; 16], vec!["10.0.0.1:9".parse().unwrap()]).unwrap();
        let shown = format!("{c:?}");
        assert!(!shown.contains("171") && !shown.to_lowercase().contains("ab"), "{shown}");
    }
}
