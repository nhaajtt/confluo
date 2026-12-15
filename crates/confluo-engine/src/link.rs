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

/// Whether a second link with a login sits inside this text, as in an archive's
/// `/web/2020/https://me:secret@host/`: something with a colon right before an `@`.
fn nested_login(text: &str) -> bool {
    text.match_indices('@').any(|(at, _)| {
        let before = text[..at].rsplit(['/', '\\', ' ', '\t', '\n']).next().unwrap_or("");
        before.split_once(':').is_some_and(|(_, secret)| !secret.is_empty())
    })
}

fn nested_in_path(url: &Url) -> bool {
    nested_login(&percent_encoding::percent_decode_str(url.path()).decode_utf8_lossy())
}

fn secret_pair(name: &str, value: &str) -> bool {
    !value.is_empty() && (secret_name(name) || nested_login(value))
}

/// The part after `#` never reaches a server; some sites keep the key of a file there.
fn secret_fragment(url: &Url) -> bool {
    url.fragment().is_some_and(|f| f.len() >= 20 || f.split_once('=').is_some_and(|(k, _)| secret_name(k)))
}

/// Whether showing or storing this link in the clear would give something away.
pub fn has_secret(url: &Url) -> bool {
    !url.username().is_empty()
        || url.password().is_some()
        || url.query_pairs().any(|(k, v)| secret_pair(&k, &v))
        || nested_in_path(url)
        || secret_fragment(url)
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
                let hide = secret_pair(&k, &v);
                (k.into_owned(), if hide { MASK.to_string() } else { v.into_owned() })
            })
            .collect();
        out.query_pairs_mut().clear().extend_pairs(pairs);
    }
    if nested_in_path(url) {
        out.set_path(MASK);
    }
    if secret_fragment(url) {
        out.set_fragment(Some(MASK));
    }
    out.to_string()
}

/// The headers of a request for a log line or a panic message: the names, never the values
/// (Cookie and Authorization carry the person's login).
pub fn headers_for_debug(headers: &[(String, String)]) -> String {
    let names: Vec<&str> = headers.iter().map(|(k, _)| k.as_str()).collect();
    format!("{names:?} (values hidden)")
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

    #[test]
    fn logins_written_without_double_slashes_are_hidden_too() {
        for link in [
            "http:alice:hunter2@host.example/x",
            "http:/alice:hunter2@host.example/x",
            "http:\\\\alice:hunter2@host.example/x",
            "HTTPS:alice:hunter2@host.example/x",
            "ws:alice:hunter2@host.example/x",
            "ht\ttp:alice:hun\nter2@host.example/x",
            "https://alice:hunter%32@host.example/x",
            "https://alice:p%40ss%3Aword@host.example/x",
            "  http:alice:hunter2@host.example/x  ",
        ] {
            let shown = redact_text(link);
            for secret in ["hunter2", "hunter%32", "p%40ss", "p@ss", "alice"] {
                assert!(!shown.contains(secret), "{link:?} -> {shown}");
            }
        }
        // Two links in one text: the second ends up inside the first, and is not shown either.
        let shown = redact_text("http:a:pw1@h.example/x http:b:pw2@h.example/y");
        assert!(!shown.contains("pw1") && !shown.contains("pw2"), "{shown}");
    }

    #[test]
    fn a_login_in_a_link_inside_a_link_is_hidden() {
        for link in [
            "https://archive.example/web/2020/https://me:hunter2@host.example/x",
            "https://archive.example/web/https%3A%2F%2Fme%3Ahunter2%40host.example%2Fx",
            "https://go.example/r?to=https://me:hunter2@host.example/x",
            "https://go.example/r?to=https%3A%2F%2Fme%3Ahunter2%40host.example",
            "https://drop.example/file/abc#hunter2hunter2hunter2",
            "https://drop.example/cb#access_token=hunter2",
        ] {
            assert!(has_secret(&Url::parse(link).unwrap()), "{link}");
            assert!(!r(link).contains("hunter2"), "{link} -> {}", r(link));
        }
        for plain in [
            "https://registry.example/@scope/pkg/-/pkg-1.0.tgz",
            "https://blog.example/@someone/post",
            "https://example.com/10:30/photo.jpg",
            "https://example.com/mail?to=me@host.example",
            "https://example.com/doc.pdf#page=12",
        ] {
            assert!(!has_secret(&Url::parse(plain).unwrap()), "{plain}");
            assert_eq!(r(plain), plain);
        }
    }
}
