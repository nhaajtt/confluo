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
    /// A store refused the question (sign-in needed, or too many questions from this address).
    Refused(u16),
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
        resolver: base.resolver.clone(),
        ech: base.ech,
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
    small_for(slot, bind, url, opts, cap, false).await
}

/// `small`, where for a store 401, 403 and 429 are a refusal to answer, not "nothing there".
pub async fn small_for(
    slot: &mut Option<Conn>,
    bind: Option<&BindSpec>,
    url: &Url,
    opts: &RequestOptions,
    cap: usize,
    store: bool,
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
        401 | 403 | 429 if store => {
            *slot = None;
            Got::Refused(code)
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

/// What lookups remember about a folder, so that 500 files from one folder do not mean
/// 1,500 questions. Bounded in entries and bytes, forgotten after a while.
mod memory {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex, OnceLock};
    use std::time::{Duration, Instant};

    const KEEP_FOR: Duration = Duration::from_secs(10 * 60);
    const MAX_ENTRIES: usize = 64;
    const MAX_BYTES: usize = 8 * 1024 * 1024;
    /// Files of a folder in a row without a given companion, after which nobody asks there any more.
    pub const GIVE_UP_AFTER: u8 = 3;

    /// Which companion file is meant.
    #[derive(Clone, Copy)]
    pub enum Beside {
        Sha256 = 0,
        Meta4 = 1,
        Sigstore = 2,
        Minisig = 3,
    }

    /// An answer worth remembering: the list (or document), or that it is not there, or
    /// that the store refused.
    #[derive(Clone)]
    pub enum Said {
        Body(Arc<Vec<u8>>),
        Absent,
        Refused(u16),
    }

    struct Folder {
        at: Instant,
        misses: [u8; 4],
    }

    struct Answer {
        at: Instant,
        said: Said,
    }

    #[derive(Default)]
    struct Memory {
        folders: HashMap<String, Folder>,
        answers: HashMap<String, Answer>,
        bytes: usize,
    }

    fn lock() -> std::sync::MutexGuard<'static, Memory> {
        static M: OnceLock<Mutex<Memory>> = OnceLock::new();
        M.get_or_init(Mutex::default).lock().unwrap_or_else(|e| e.into_inner())
    }

    fn size_of(s: &Said) -> usize {
        match s {
            Said::Body(b) => b.len(),
            _ => 0,
        }
    }

    fn trim(m: &mut Memory) {
        let now = Instant::now();
        m.answers.retain(|_, a| now.duration_since(a.at) < KEEP_FOR);
        m.folders.retain(|_, f| now.duration_since(f.at) < KEEP_FOR);
        while m.answers.len() > MAX_ENTRIES
            || m.answers.values().map(|a| size_of(&a.said)).sum::<usize>() > MAX_BYTES
        {
            let Some(oldest) = m.answers.iter().min_by_key(|(_, a)| a.at).map(|(k, _)| k.clone()) else {
                break;
            };
            m.answers.remove(&oldest);
        }
        while m.folders.len() > MAX_ENTRIES {
            let Some(oldest) = m.folders.iter().min_by_key(|(_, f)| f.at).map(|(k, _)| k.clone()) else {
                break;
            };
            m.folders.remove(&oldest);
        }
        m.bytes = m.answers.values().map(|a| size_of(&a.said)).sum();
    }

    pub fn recall(key: &str) -> Option<Said> {
        let mut m = lock();
        trim(&mut m);
        m.answers.get(key).map(|a| a.said.clone())
    }

    pub fn forget(key: &str) {
        let mut m = lock();
        m.answers.remove(key);
    }

    pub fn remember(key: String, said: Said) {
        let mut m = lock();
        m.answers.insert(key, Answer { at: Instant::now(), said });
        trim(&mut m);
    }

    /// Whether to ask for this companion in `folder` at all.
    pub fn worth_asking(folder: &str, what: Beside) -> bool {
        let mut m = lock();
        trim(&mut m);
        m.folders.get(folder).is_none_or(|f| f.misses[what as usize] < GIVE_UP_AFTER)
    }

    /// Notes that a file of `folder` had (or had not) this companion.
    pub fn note(folder: &str, what: Beside, found: bool) {
        let mut m = lock();
        let f = m
            .folders
            .entry(folder.to_string())
            .or_insert_with(|| Folder { at: Instant::now(), misses: [0; 4] });
        f.at = Instant::now();
        let n = &mut f.misses[what as usize];
        *n = if found { 0 } else { n.saturating_add(1) };
        trim(&mut m);
    }
}
use memory::Beside;

/// The folder a link sits in, as a key: scheme, host, port and the path up to the file.
fn folder_key(u: &Url) -> String {
    let path = u.path();
    let dir = path.rsplit_once('/').map_or("", |(d, _)| d);
    format!("{}://{}/{}", u.scheme(), super::label(u), dir)
}

/// `small`, with the folder's memory: a list asked for once is kept, and a companion that
/// three files of the folder did not have is not asked for again.
#[allow(clippy::too_many_arguments)]
async fn small_remembered(
    slot: &mut Option<Conn>,
    bind: Option<&BindSpec>,
    url: &Url,
    opts: &RequestOptions,
    cap: usize,
    folder: &str,
    what: Beside,
    list: bool,
) -> Option<Got> {
    if list && let Some(said) = memory::recall(url.as_str()) {
        return Some(match said {
            memory::Said::Body(b) => Got::Body(b.to_vec()),
            memory::Said::Absent => Got::Absent,
            memory::Said::Refused(c) => Got::Refused(c),
        });
    }
    // A signature file is only ever asked for when the user gave a key: that is always worth asking.
    if !list && !matches!(what, Beside::Minisig) && !memory::worth_asking(folder, what) {
        return None;
    }
    let got = small(slot, bind, url, opts, cap).await;
    match &got {
        Got::Body(b) => {
            if !list {
                memory::note(folder, what, true);
            }
            if list {
                memory::remember(
                    url.as_str().to_string(),
                    memory::Said::Body(std::sync::Arc::new(b.clone())),
                );
            }
        }
        Got::Absent => {
            if !list {
                memory::note(folder, what, false);
            }
            if list {
                memory::remember(url.as_str().to_string(), memory::Said::Absent);
            }
        }
        _ => {}
    }
    Some(got)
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
    store: Option<Plan>,
) -> Discovery {
    let opts = options_for(base);
    let bind = bind.as_ref();
    let mut d = Discovery::default();
    let mut slot: Option<Conn> = None;
    let host = describe(link);
    let states = super::label(link);
    let folder = folder_key(link);

    if let Some(plan) = store.or_else(|| stores::plan(link)) {
        ask_store(&plan, bind, &opts, &mut slot, &mut d).await;
    }

    let mut host_failed = false;
    let mut found_hash = d.listed.iter().any(|l| l.trust == Trust::Store);
    let first = names.first().cloned().unwrap_or_default();
    // A list beside the file: `file.sha256`, then `SHA256SUMS` in the same folder.
    if !found_hash && !first.is_empty() {
        if let Some(u) = sibling(link, None, Some(".sha256")) {
            match small_remembered(&mut slot, bind, &u, &opts, LIST_LIMIT, &folder, Beside::Sha256, false)
                .await
                .unwrap_or(Got::Absent)
            {
                Got::Body(b) => {
                    for n in names {
                        if let Said::Hash(c) = lists::sha256_sidecar(&b, n) {
                            d.listed.push(Listed {
                                checksum: c,
                                trust: Trust::SameServer,
                                at: format!("{first}.sha256 on {host}"),
                                host: Some(states.clone()),
                            });
                            found_hash = true;
                            break;
                        }
                    }
                }
                Got::Absent | Got::Refused(_) => {}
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
            match small_remembered(&mut slot, bind, &u, &opts, LIST_LIMIT, &folder, Beside::Sha256, true)
                .await
                .unwrap_or(Got::Absent)
            {
                Got::Body(b) => {
                    for n in names {
                        match lists::sha256_of(&b, n) {
                            Said::Hash(c) => {
                                d.listed.push(Listed {
                                    checksum: c,
                                    trust: Trust::SameServer,
                                    at: format!("SHA256SUMS on {host}"),
                                    host: Some(states.clone()),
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
                Got::Absent | Got::Refused(_) => {}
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
            if let Some(Got::Body(b)) = small_remembered(
                &mut slot,
                bind,
                &u,
                &opts,
                metalink::MAX_DOC_BYTES,
                &folder,
                Beside::Meta4,
                false,
            )
            .await
            {
                for n in names {
                    if let Some(e) = metalink::entry_for(&b, n) {
                        let at = format!("the Metalink on {host}");
                        if let Some(w) = e.whole {
                            d.listed.push(Listed {
                                checksum: w,
                                trust: Trust::SameServer,
                                at: at.clone(),
                                host: Some(states.clone()),
                            });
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
                if let Some(Got::Body(b)) = small_remembered(
                    &mut slot,
                    bind,
                    &u,
                    &opts,
                    SIGNATURE_LIMIT,
                    &folder,
                    Beside::Sigstore,
                    false,
                )
                .await
                {
                    d.bundle = Some(b);
                    break;
                }
            }
        }
        if wants.minisig
            && let Some(u) = sibling(link, None, Some(".minisig"))
            && let Some(Got::Body(b)) =
                small_remembered(&mut slot, bind, &u, &opts, SIGNATURE_LIMIT, &folder, Beside::Minisig, false)
                    .await
        {
            d.minisig = Some(b);
        }
    }
    d
}

/// What a store said, in words, when it could not be asked.
fn refusal(store: stores::Store, code: u16) -> String {
    match (store, code) {
        (stores::Store::GitHub, 403 | 429) => {
            "GitHub refused the question (too many today from this address)".to_string()
        }
        (_, 429) => format!("{} refused the question (too many from this address)", store.name()),
        (_, 401) => {
            format!("{} refused the question (it wants a sign-in, which Confluo never sends)", store.name())
        }
        (_, c) => format!("{} refused the question (it answered {c})", store.name()),
    }
}

/// Asks a store about the file. One answer covers every asset of a release, and a refusal
/// is remembered too, so a used-up allowance is not asked against again.
pub async fn ask_store(
    plan: &Plan,
    bind: Option<&BindSpec>,
    opts: &RequestOptions,
    slot: &mut Option<Conn>,
    d: &mut Discovery,
) {
    let name = plan.store.name();
    let key = plan.api.as_str().to_string();
    let got = match memory::recall(&key) {
        Some(memory::Said::Body(b)) => Got::Body(b.to_vec()),
        Some(memory::Said::Absent) => Got::Absent,
        Some(memory::Said::Refused(c)) => Got::Refused(c),
        None => {
            let g = small_for(slot, bind, &plan.api, opts, STORE_LIMIT, true).await;
            match &g {
                Got::Body(b) => memory::remember(key, memory::Said::Body(std::sync::Arc::new(b.clone()))),
                Got::Absent => memory::remember(key, memory::Said::Absent),
                Got::Refused(c) => memory::remember(key, memory::Said::Refused(*c)),
                Got::Failed(_) => {}
            }
            g
        }
    };
    match got {
        Got::Body(b) => {
            if let Some(c) = stores::hash_in(plan, &b) {
                d.listed.push(Listed { checksum: c, trust: Trust::Store, at: name.to_string(), host: None });
            }
        }
        Got::Absent => {}
        Got::Refused(c) => d.problems.push(refusal(plan.store, c)),
        Got::Failed(e) => d.problems.push(format!("{name} could not be asked about the file ({e})")),
    }
}

/// Forgets what was said about this store question, so that the next ask goes out.
pub fn forget_store(plan: &Plan) {
    memory::forget(plan.api.as_str());
}

/// Looks for GitHub's attestations of a file by its SHA-256. The answer names, for each, an
/// address on GitHub's own storage (or carries the bundle); only that storage is asked, a
/// few times at most. No login, cookie or query of the user's link is sent; the question
/// carries the file's hash and the repository the link names, nothing else.
pub async fn attestations(
    repo: &super::sigstore::Repo,
    sha256: &str,
    api: Option<&Url>,
    bind: Option<&BindSpec>,
    base: &RequestOptions,
) -> super::signed::Attest {
    use super::signed::Attest;
    use super::sigstore::{self, Listed};
    let opts = options_for(base);
    let url = match api {
        Some(u) => u.clone(),
        None => match sigstore::attestations_url(repo, sha256) {
            Some(u) => u,
            None => return Attest::NotAsked,
        },
    };
    let mut slot: Option<Conn> = None;
    let answer = match small_for(&mut slot, bind, &url, &opts, ATTESTATION_ANSWER_LIMIT, true).await {
        Got::Body(b) => b,
        Got::Absent => return Attest::Absent,
        Got::Refused(c) => return Attest::Problem(refusal(stores::Store::GitHub, c)),
        Got::Failed(e) => return Attest::Problem(format!("GitHub could not be asked about the file ({e})")),
    };
    let mut bundles = Vec::new();
    let mut fetched = 0;
    let mut failed: Option<String> = None;
    for l in sigstore::attestations_in(&answer) {
        match l {
            Listed::Inline(b) => bundles.push(b),
            Listed::At(u) if fetched < MAX_BUNDLE_FETCHES => {
                fetched += 1;
                // GitHub's own storage is another host than the one asked first; the address carries
                // GitHub's own signature in its query, which is why that query is kept here.
                match small_for(&mut None, bind, &u, &opts, sigstore::MAX_BUNDLE_BYTES, false).await {
                    Got::Body(b) => {
                        if let Some(j) = sigstore::unpack(&b) {
                            bundles.push(j);
                        }
                    }
                    Got::Failed(e) => {
                        failed =
                            Some(format!("GitHub's storage could not be asked for the attestation ({e})"))
                    }
                    _ => {}
                }
            }
            Listed::At(_) => {}
        }
    }
    match (bundles.is_empty(), failed) {
        (false, _) => Attest::Bundles(bundles),
        (true, Some(f)) => Attest::Problem(f),
        (true, None) => Attest::Absent,
    }
}

const ATTESTATION_ANSWER_LIMIT: usize = 1024 * 1024;
const MAX_BUNDLE_FETCHES: usize = 3;
