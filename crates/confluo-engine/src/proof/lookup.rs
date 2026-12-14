//! The lookups: small documents fetched from the host of the user's link (a checksum list
//! beside the file, a Metalink) or from a store's own API.
//!
//! What these requests may do, and the code below keeps to it: they carry no cookie,
//! login or header of the link, and none of its query; they are never followed to another
//! host; they use the same proxy and the same "only post-quantum" setting as the download;
//! each answer is size-limited and each request time-limited; and they run beside the
//! download, which never waits for them for longer than a few seconds at the end.

use std::time::Duration;

use confluo_net::BindSpec;
use http_body_util::BodyExt;
use url::Url;

use super::lists::{self, Said};
use super::stores::{self, Plan};
use super::{Discovery, Listed, Trust, metalink};
use crate::http::{self, Ask, Conn, RequestOptions};

const ONE_REQUEST: Duration = Duration::from_secs(8);
const LIST_LIMIT: usize = lists::MAX_LIST_BYTES;
const STORE_LIMIT: usize = 2 * 1024 * 1024;
/// Signature files are small; a bundle with a certificate chain and a log entry is a few KiB.
pub const SIGNATURE_LIMIT: usize = 256 * 1024;

/// What a lookup wants besides hashes.
#[derive(Debug, Clone, Default)]
pub struct Wants {
    /// Look for a Sigstore bundle beside the file.
    pub bundle: bool,
    /// Look for a minisign signature beside the file (only when a key is known).
    pub minisig: bool,
}

pub enum Got {
    Body(Vec<u8>),
    /// The document is not there (or not for us to see): not a problem.
    Absent,
    /// The question could not be answered.
    Failed(String),
}

/// The options for a lookup: nothing of the link's own, and the download's own settings.
pub fn options_for(base: &RequestOptions) -> RequestOptions {
    RequestOptions {
        user_agent: base.user_agent.clone(),
        headers: Vec::new(),
        connect_timeout: base.connect_timeout.min(Duration::from_secs(6)),
        header_timeout: base.header_timeout.min(Duration::from_secs(6)),
        secrets_for: None,
        tls: base.tls.clone(),
        proxy: base.proxy.clone(),
        confine: true,
        post_quantum_only: base.post_quantum_only,
        travel: None,
    }
}

/// `link` with its login, query and fragment taken off, and the last path segment replaced
/// by `name` or extended by `suffix`.
pub fn sibling(link: &Url, name: Option<&str>, suffix: Option<&str>) -> Option<Url> {
    let mut u = link.clone();
    u.set_query(None);
    u.set_fragment(None);
    let _ = u.set_username("");
    let _ = u.set_password(None);
    let mut segs: Vec<String> = u.path_segments()?.map(str::to_owned).collect();
    let last = segs.pop()?;
    if last.is_empty() {
        return None;
    }
    match (name, suffix) {
        (Some(n), _) => segs.push(n.to_string()),
        (None, Some(s)) => segs.push(format!("{last}{s}")),
        _ => return None,
    }
    u.set_path(&segs.join("/"));
    Some(u)
}

/// Fetches one small document.
pub async fn small(
    slot: &mut Option<Conn>,
    bind: Option<&BindSpec>,
    url: &Url,
    opts: &RequestOptions,
    cap: usize,
) -> Got {
    let fetched =
        match tokio::time::timeout(ONE_REQUEST, http::get(slot, bind, url, opts, &Ask::default())).await {
            Err(_) => {
                *slot = None;
                return Got::Failed("it took too long".into());
            }
            // A release host that hands the file to another host answers the same way for its
            // lists; the lookup does not follow, and that is not a problem to report.
            Ok(Err(crate::Error::Protocol(m))) if m.starts_with("a lookup is not followed") => {
                *slot = None;
                return Got::Absent;
            }
            Ok(Err(e)) => {
                *slot = None;
                return Got::Failed(e.to_string());
            }
            Ok(Ok(f)) => f,
        };
    let code = fetched.response.status().as_u16();
    match code {
        200 => {
            if http::content_length(&fetched.response).is_some_and(|n| n > cap as u64) {
                *slot = None;
                return Got::Absent;
            }
            let body = http_body_util::Limited::new(fetched.response.into_body(), cap);
            match tokio::time::timeout(ONE_REQUEST, body.collect()).await {
                Ok(Ok(b)) => Got::Body(b.to_bytes().to_vec()),
                // Longer than any real list: not one.
                Ok(Err(_)) => {
                    *slot = None;
                    Got::Absent
                }
                Err(_) => {
                    *slot = None;
                    Got::Failed("it took too long".into())
                }
            }
        }
        401 | 403 | 404 | 405 | 410 | 451 => {
            *slot = None;
            Got::Absent
        }
        c => {
            *slot = None;
            Got::Failed(format!("it answered {c}"))
        }
    }
}

fn describe(u: &Url) -> String {
    u.host_str().unwrap_or("the server").to_string()
}

/// Looks for published hashes (and what `wants` asks for) for the file at `link`.
/// `names` are the names the file may be listed under, the link's own first.
pub async fn discover(
    link: &Url,
    names: &[String],
    link_header: Option<&str>,
    bind: Option<BindSpec>,
    base: &RequestOptions,
    wants: &Wants,
) -> Discovery {
    let opts = options_for(base);
    let bind = bind.as_ref();
    let mut d = Discovery::default();
    let mut slot: Option<Conn> = None;
    let host = describe(link);

    if let Some(plan) = stores::plan(link) {
        ask_store(&plan, bind, &opts, &mut slot, &mut d).await;
    }

    let mut host_failed = false;
    let mut found_hash = d.listed.iter().any(|l| l.trust == Trust::Store);
    let first = names.first().cloned().unwrap_or_default();
    // A list beside the file: `file.sha256`, then `SHA256SUMS` in the same folder.
    if !found_hash && !first.is_empty() {
        if let Some(u) = sibling(link, None, Some(".sha256")) {
            match small(&mut slot, bind, &u, &opts, LIST_LIMIT).await {
                Got::Body(b) => {
                    for n in names {
                        if let Said::Hash(c) = lists::sha256_sidecar(&b, n) {
                            d.listed.push(Listed {
                                checksum: c,
                                trust: Trust::SameServer,
                                at: format!("{first}.sha256 on {host}"),
                            });
                            found_hash = true;
                            break;
                        }
                    }
                }
                Got::Absent => {}
                Got::Failed(e) => {
                    host_failed = true;
                    d.problems.push(format!("{host} could not be asked for a published hash ({e})"));
                }
            }
        }
        if !found_hash
            && !host_failed
            && let Some(u) = sibling(link, Some("SHA256SUMS"), None)
        {
            match small(&mut slot, bind, &u, &opts, LIST_LIMIT).await {
                Got::Body(b) => {
                    for n in names {
                        match lists::sha256_of(&b, n) {
                            Said::Hash(c) => {
                                d.listed.push(Listed {
                                    checksum: c,
                                    trust: Trust::SameServer,
                                    at: format!("SHA256SUMS on {host}"),
                                });
                                break;
                            }
                            Said::Contradiction => {
                                d.problems.push(format!("the list SHA256SUMS on {host} gives two different hashes for this file, so it was not used"));
                                break;
                            }
                            Said::NotListed => {}
                        }
                    }
                }
                Got::Absent => {}
                Got::Failed(e) => {
                    host_failed = true;
                    d.problems.push(format!("{host} could not be asked for a published hash ({e})"));
                }
            }
        }
    }

    // A Metalink: the one the response points to, else `file.meta4` beside it.
    if !host_failed && !first.is_empty() {
        let target = match link_header.and_then(metalink::described_by) {
            Some(t) => link.join(&t).ok().filter(|u| u.host_str() == link.host_str()),
            None => sibling(link, None, Some(".meta4")),
        };
        if let Some(mut u) = target {
            u.set_query(None);
            u.set_fragment(None);
            if let Got::Body(b) = small(&mut slot, bind, &u, &opts, metalink::MAX_DOC_BYTES).await {
                for n in names {
                    if let Some(e) = metalink::entry_for(&b, n) {
                        let at = format!("the Metalink on {host}");
                        if let Some(w) = e.whole {
                            d.listed.push(Listed { checksum: w, trust: Trust::SameServer, at: at.clone() });
                        }
                        if let Some(p) = e.pieces {
                            d.pieces = Some((p, at));
                        }
                        break;
                    }
                }
            }
        }
    }

    if !host_failed && !first.is_empty() {
        if wants.bundle {
            for suffix in [".sigstore.json", ".sigstore"] {
                let Some(u) = sibling(link, None, Some(suffix)) else { continue };
                if let Got::Body(b) = small(&mut slot, bind, &u, &opts, SIGNATURE_LIMIT).await {
                    d.bundle = Some(b);
                    break;
                }
            }
        }
        if wants.minisig
            && let Some(u) = sibling(link, None, Some(".minisig"))
            && let Got::Body(b) = small(&mut slot, bind, &u, &opts, SIGNATURE_LIMIT).await
        {
            d.minisig = Some(b);
        }
    }
    d
}

async fn ask_store(
    plan: &Plan,
    bind: Option<&BindSpec>,
    opts: &RequestOptions,
    slot: &mut Option<Conn>,
    d: &mut Discovery,
) {
    let name = plan.store.name();
    match small(slot, bind, &plan.api, opts, STORE_LIMIT).await {
        Got::Body(b) => {
            if let Some(c) = stores::hash_in(plan, &b) {
                d.listed.push(Listed { checksum: c, trust: Trust::Store, at: name.to_string() });
            }
        }
        Got::Absent => {}
        Got::Failed(e) => d.problems.push(format!("{name} could not be asked about the file ({e})")),
    }
}
