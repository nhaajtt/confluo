//! Links that carry a secret: a password in front of the host, or a signature or token
//! in the query. They are shown and written to disk with the secret left out; the
//! whole link is kept only in memory and, where the system can seal it, sealed.

use url::Url;

/// What replaces a secret in a link that is shown or stored in the clear.
pub const MASK: &str = "hidden";

/// Query names whose values grant access, in any case, as parts of a longer name
/// too (`X-Amz-Signature`, `access_token`, `apiKey`).
const SECRET_NAMES: &[&str] = &[
    "sig",
    "signature",
    "token",
    "key",
    "secret",
    "pass",
    "pwd",
    "auth",
    "credential",
    "session",
    "jwt",
    "bearer",
    "code",
    "policy",
    "expires",
    "ticket",
    "sas",
];

fn secret_name(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    // A short name matches as a whole word or as the end of a longer one (`apikey`,
    // `zipcode`); matching it anywhere inside would catch `design` for `sig`. A false
    // alarm only hides a harmless value from the display, a miss shows a secret.
    SECRET_NAMES.iter().any(|s| {
        if s.len() <= 4 { n.ends_with(s) || n.split(['-', '_', '.']).any(|w| w == *s) } else { n.contains(s) }
    }) || n.starts_with("x-amz-")
        || n.starts_with("x-goog-")
        || n == "se"
        || n == "sp"
        || n == "sv"
        || n == "sr"
}

/// Whether showing or storing this link in the clear would give something away.
pub fn has_secret(url: &Url) -> bool {
    !url.username().is_empty()
        || url.password().is_some()
        || url.query_pairs().any(|(k, v)| !v.is_empty() && secret_name(&k))
}

/// The link with every secret replaced by [`MASK`]. A link without secrets comes back unchanged.
pub fn redact(url: &Url) -> String {
    if !has_secret(url) {
        return url.to_string();
    }
    let mut out = url.clone();
    if !url.username().is_empty() || url.password().is_some() {
        let _ = out.set_username(MASK);
        let _ = out.set_password(None);
    }
    if url.query().is_some() {
        let pairs: Vec<(String, String)> = url
            .query_pairs()
            .map(|(k, v)| {
                let hide = !v.is_empty() && secret_name(&k);
                (k.into_owned(), if hide { MASK.to_string() } else { v.into_owned() })
            })
            .collect();
        out.query_pairs_mut().clear().extend_pairs(pairs);
    }
    out.to_string()
}

/// [`redact`] for text that may not even parse as a link: what cannot be read is not shown.
pub fn redact_text(link: &str) -> String {
    Url::parse(link.trim()).map_or_else(|_| "(unreadable link)".to_string(), |u| redact(&u))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(s: &str) -> String {
        redact(&Url::parse(s).unwrap())
    }

    #[test]
    fn passwords_and_signatures_are_hidden_and_the_rest_is_kept() {
        assert_eq!(r("https://u:p%40ss@example.com/a/b.zip"), "https://hidden@example.com/a/b.zip");
        assert_eq!(
            r("https://example.com/f.bin?X-Amz-Signature=abc123&X-Amz-Date=20260101&name=f"),
            "https://example.com/f.bin?X-Amz-Signature=hidden&X-Amz-Date=hidden&name=f"
        );
        assert_eq!(
            r("https://example.com/f?token=s3cr3t&page=2"),
            "https://example.com/f?token=hidden&page=2"
        );
        assert_eq!(
            r("https://example.com/f?sv=2024&sig=AbC%2Bd&sp=r"),
            "https://example.com/f?sv=hidden&sig=hidden&sp=hidden"
        );
        // Plain links stay as they are, to the byte.
        for plain in [
            "https://example.com/a%20b.iso",
            "https://example.com/d?id=7&lang=en",
            "http://[::1]:8080/x#frag",
            "https://example.com/design?q=1",
        ] {
            assert_eq!(r(plain), Url::parse(plain).unwrap().to_string());
            assert!(!has_secret(&Url::parse(plain).unwrap()), "{plain}");
        }
        assert_eq!(redact_text("not a link"), "(unreadable link)");
    }

    #[test]
    fn no_secret_value_survives() {
        for (link, secret) in [
            ("https://me:hunter2@host.example/x", "hunter2"),
            ("https://me:hunter2@host.example/x", "me:"),
            ("https://h.example/x?api_key=ZZZ999&a=1", "ZZZ999"),
            ("https://h.example/x?AccessToken=ZZZ999", "ZZZ999"),
            ("https://h.example/x?a=1&jwt=eyJhbGci.eyJzdWIi.sig", "eyJhbGci"),
            ("https://h.example/x?X-Goog-Signature=0f0f0f&X-Goog-Credential=a%2Fb", "0f0f0f"),
        ] {
            let shown = r(link);
            assert!(!shown.contains(secret), "{link} -> {shown}");
        }
    }
}
