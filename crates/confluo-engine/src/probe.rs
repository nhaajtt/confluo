//! Asking a server what a link points to and what it supports.

use std::time::Duration;

use confluo_net::BindSpec;
use http_body_util::BodyExt;
use hyper::body::Incoming;
use hyper::{Response, StatusCode};
use url::Url;

use crate::error::{Error, Result};
use crate::http::{self, Ask, Conn, Fetched, RequestOptions};
use crate::name;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Probe {
    /// The URL after redirects.
    pub url: Url,
    pub size: Option<u64>,
    /// The server answers byte-range requests correctly.
    pub ranges: bool,
    /// Strong ETag as sent with the probe response.
    pub etag: Option<String>,
    /// Whether the ETag was seen to be the same for two different ranges. Some
    /// servers compute an ETag per range; comparing those across requests would
    /// look like the file changing.
    pub etag_checked: bool,
    pub last_modified: Option<String>,
    pub file_name: Option<String>,
    /// SHA-256 advertised by the server, lowercase hex.
    pub sha256: Option<String>,
    /// The `Link` header, which may name a Metalink that describes the file.
    pub link: Option<String>,
}

/// A response that is already delivering the file from byte 0, with its connection.
pub struct Head {
    pub conn: Conn,
    pub response: Response<Incoming>,
}

pub(crate) fn strong_etag(v: Option<&str>) -> Option<String> {
    let v = v?.trim();
    (!v.starts_with("W/") && v.len() >= 2).then(|| v.to_string())
}

/// The SHA-256 of the whole file as the server states it, from the two places that mean
/// exactly that: `Repr-Digest` (RFC 9530, a digest of the representation, so the same
/// in a 206 as in a 200) and `X-Checksum-Sha256` (what Artifactory and Nexus send).
///
/// Not trusted: the older `Digest` header, whose meaning on a partial answer is not
/// settled, and `x-amz-meta-*` / `x-goog-meta-*`, which are free text anyone who owns
/// the bucket puts there, including a digest of something else.
fn advertised_sha256(resp: &Response<Incoming>) -> Option<String> {
    let hex_ok = |s: &str| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit());
    if let Some(v) = http::header_str(resp, "repr-digest").and_then(repr_digest_sha256) {
        return Some(v);
    }
    http::header_str(resp, "x-checksum-sha256")
        .map(str::trim)
        .filter(|v| hex_ok(v))
        .map(str::to_ascii_lowercase)
}

/// `sha-256=:base64:` among the items of a `Repr-Digest` value, as lowercase hex.
pub(crate) fn repr_digest_sha256(v: &str) -> Option<String> {
    use base64::Engine as _;
    for item in v.split(',') {
        let Some((alg, val)) = item.trim().split_once('=') else { continue };
        if !alg.trim().eq_ignore_ascii_case("sha-256") {
            continue;
        }
        // The value is a structured-field byte sequence: base64 between colons.
        let Some(raw) = val.trim().strip_prefix(':').and_then(|r| r.strip_suffix(':')) else { continue };
        if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(raw)
            && bytes.len() == 32
        {
            return Some(bytes.iter().map(|b| format!("{b:02x}")).collect());
        }
    }
    None
}

/// Extensions of files that are web pages themselves; a page is what they should be.
const PAGE_EXTENSIONS: &[&str] =
    &["html", "htm", "xhtml", "shtml", "php", "asp", "aspx", "jsp", "cgi", "cfm", "txt"];

/// Whether the file named `name` is something other than a web page, so that a web
/// page in its place is not the file.
pub(crate) fn expects_a_file(name: Option<&str>) -> bool {
    let ext = name.and_then(|n| n.rsplit_once('.')).map(|(_, e)| e.to_ascii_lowercase());
    ext.is_some_and(|e| !e.is_empty() && e.len() <= 8 && !PAGE_EXTENSIONS.contains(&e.as_str()))
}

/// A network that wants a sign-in answers every request with its own page (or with 511,
/// "network authentication required"). A web page where a file of another kind was
/// asked for is taken as that; it is never written into the file.
pub(crate) fn is_sign_in_page(resp: &Response<Incoming>, file_name: Option<&str>) -> bool {
    if resp.status().as_u16() == 511 {
        return true;
    }
    let html = http::header_str(resp, "content-type")
        .is_some_and(|t| t.trim_start().to_ascii_lowercase().starts_with("text/html"));
    html && expects_a_file(file_name)
}

/// Sends the probing GET. Many file hosts answer HEAD differently from GET, so
/// a ranged GET is used; hosts that reject ranges outright get a plain GET.
async fn ask(
    slot: &mut Option<Conn>,
    bind: Option<&BindSpec>,
    url: &Url,
    opts: &RequestOptions,
    last: Option<u64>,
) -> Result<Fetched> {
    let fetched = http::get(slot, bind, url, opts, &Ask { range: Some((0, last)), if_range: None }).await?;
    if matches!(fetched.response.status().as_u16(), 400 | 403 | 405 | 501) {
        *slot = None;
        return http::get(slot, bind, url, opts, &Ask::default()).await;
    }
    Ok(fetched)
}

/// Reads what the response says about the file. `last` is the last byte asked for.
fn describe(requested: &Url, fetched: &Fetched, last: Option<u64>) -> Result<Probe> {
    let resp = &fetched.response;
    let status = resp.status();
    let file_name = http::header_text(resp, "content-disposition")
        .and_then(|v| name::from_content_disposition(&v))
        .or_else(|| name::from_url(&fetched.url))
        .or_else(|| name::from_url(requested));
    let mut out = Probe {
        url: fetched.url.clone(),
        size: None,
        ranges: false,
        etag: strong_etag(http::header_str(resp, "etag")),
        etag_checked: false,
        last_modified: http::header_str(resp, "last-modified").map(str::to_owned),
        file_name,
        sha256: advertised_sha256(resp),
        link: http::header_text(resp, "link").filter(|l| l.len() <= 4096),
    };
    if status == StatusCode::RANGE_NOT_SATISFIABLE {
        // `bytes */0`: an empty file cannot satisfy any range.
        let total =
            http::header_str(resp, "content-range").and_then(|v| v.rsplit('/').next()?.trim().parse().ok());
        if total == Some(0u64) {
            out.size = Some(0);
            return Ok(out);
        }
    }
    if is_sign_in_page(resp, out.file_name.as_deref()) {
        return Err(Error::SignInNeeded);
    }
    http::check_status(resp)?;
    if status == StatusCode::PARTIAL_CONTENT {
        match http::content_range(resp) {
            Some((0, b, Some(total))) if total > 0 && b == last.unwrap_or(total - 1).min(total - 1) => {
                out.size = Some(total);
                out.ranges = true;
            }
            // A 206 that does not describe what was asked for cannot be trusted.
            _ => return Err(Error::Protocol("unusable Content-Range in probe".into())),
        }
    } else {
        out.size = http::content_length(resp);
    }
    Ok(out)
}

/// Most a probe answer may hold and still be read to its end for the connection's sake.
const DRAIN_LIMIT: usize = 64 * 1024;

/// Reads a (tiny) response body to its end so the connection can be used again.
/// A body that is not tiny is abandoned with its connection instead.
async fn drain(resp: Response<Incoming>) -> bool {
    let body = http_body_util::Limited::new(resp.into_body(), DRAIN_LIMIT);
    matches!(tokio::time::timeout(Duration::from_secs(2), body.collect()).await, Ok(Ok(_)))
}

/// Probes `url` through `bind` by asking for its first byte, then a second
/// byte to learn whether the ETag can be trusted across ranges.
pub async fn probe(bind: Option<&BindSpec>, url: &Url, opts: &RequestOptions) -> Result<Probe> {
    let mut slot = None;
    let fetched = ask(&mut slot, bind, url, opts, Some(0)).await?;
    let mut out = describe(url, &fetched, Some(0))?;
    if !out.ranges {
        return Ok(out);
    }
    if !drain(fetched.response).await {
        slot = None;
    }
    if out.etag.is_some() && out.size.is_some_and(|s| s > 1) {
        let second = Ask { range: Some((1, Some(1))), if_range: None };
        match http::get(&mut slot, bind, &out.url, opts, &second).await {
            Ok(f) if strong_etag(http::header_str(&f.response, "etag")) == out.etag => {
                out.etag_checked = true
            }
            Ok(_) => out.etag = None,
            Err(_) => {}
        }
    }
    Ok(out)
}

/// Probes `url` by asking for the whole file from byte 0. The answer both
/// describes the file and *is* the first data stream, so no time is spent on a
/// separate round trip before the download starts.
pub async fn probe_stream(
    bind: Option<&BindSpec>,
    url: &Url,
    opts: &RequestOptions,
) -> Result<(Probe, Option<Head>)> {
    let mut slot = None;
    let fetched = ask(&mut slot, bind, url, opts, None).await?;
    let out = describe(url, &fetched, None)?;
    let head = match (slot, fetched.response.status()) {
        (Some(conn), StatusCode::OK | StatusCode::PARTIAL_CONTENT) if out.size != Some(0) => {
            Some(Head { conn, response: fetched.response })
        }
        _ => None,
    };
    Ok((out, head))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_well_formed_repr_digest_counts() {
        // sha-256 of the empty string.
        let hex = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        let b64 = "47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
        assert_eq!(repr_digest_sha256(&format!("sha-256=:{b64}:")).as_deref(), Some(hex));
        assert_eq!(repr_digest_sha256(&format!("md5=:AAAA:, sha-256=:{b64}:")).as_deref(), Some(hex));
        // The old `Digest` spelling, with no colons, is not RFC 9530.
        assert_eq!(repr_digest_sha256(&format!("sha-256={b64}")), None);
        assert_eq!(repr_digest_sha256("sha-256=:AAAA:"), None);
        assert_eq!(repr_digest_sha256(""), None);
    }
}
