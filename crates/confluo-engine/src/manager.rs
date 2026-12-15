//! The download list: queueing, running a few at a time, remembering across restarts.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, broadcast, watch};
use url::Url;

use crate::download::{Command, Config, Outcome, Route, Snapshot, Spec, download};
use crate::error::Error;
use crate::hash::Checksum;
use crate::limit::Limiter;
use crate::link;
use crate::proxy::{Proxies, ProxyTarget};
use crate::routes::{RouteBook, Selection, watch_routes};
use crate::secret;

/// Which networks downloads may use.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "mode", content = "names", rename_all = "snake_case")]
pub enum Networks {
    /// Every network with its own way out, unless a VPN is up.
    #[default]
    Auto,
    /// Whatever the operating system routes through.
    System,
    /// Only the named interfaces.
    Only(Vec<String>),
}

impl From<&Networks> for Selection {
    fn from(n: &Networks) -> Self {
        match n {
            Networks::Auto => Selection::Auto,
            Networks::System => Selection::System,
            Networks::Only(names) => Selection::Only(names.clone()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub download_dir: PathBuf,
    /// Downloads running at the same time.
    pub max_concurrent: usize,
    /// Most connections one network may open for one download.
    pub connections_per_network: usize,
    /// Bytes per second for everything together; 0 is unlimited.
    pub speed_limit: u64,
    /// Bytes per second per network, by interface name; 0 or absent is unlimited.
    pub network_limits: HashMap<String, u64>,
    pub networks: Networks,
    /// Metered networks (by name) the user let automatic mode use.
    pub allow_metered: Vec<String>,
    pub proxy: ProxySettings,
    /// Look for published hashes and signatures beside a file or in its store's own index
    /// (see the README, "What Confluo asks besides your link").
    pub proof_lookups: bool,
    /// Refuse every connection that does not use a post-quantum key exchange.
    pub post_quantum_only: bool,
    /// Ask the DNS servers of the network a connection leaves through (the ones the system lists
    /// for it), instead of leaving every name to the system resolver.
    pub own_dns: bool,
    /// Minisign public keys pinned for sites: a signature file beside a download from that
    /// host is checked with the key.
    pub minisign_pins: Vec<MinisignPin>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MinisignPin {
    pub host: String,
    pub key: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            download_dir: PathBuf::from("."),
            max_concurrent: 3,
            connections_per_network: 32,
            speed_limit: 0,
            network_limits: HashMap::new(),
            networks: Networks::Auto,
            allow_metered: Vec::new(),
            proxy: ProxySettings::default(),
            proof_lookups: true,
            post_quantum_only: false,
            own_dns: true,
            minisign_pins: Vec::new(),
        }
    }
}

/// Where downloads get their proxy from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ProxyMode {
    /// What the system says: Windows' settings (a PAC script included), the proxy
    /// environment variables elsewhere. What a browser would do.
    #[default]
    System,
    /// No proxy, whatever the system says.
    Off,
    /// The one in `ProxySettings::url`.
    Manual,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ProxySettings {
    pub mode: ProxyMode,
    /// `host:port`, or `http://user@host:port`. A password typed after the name is
    /// taken out and sealed.
    pub url: String,
    /// The password for `url`, sealed for this user on this PC.
    pub sealed_password: Option<String>,
}

/// The password is sealed, and the sealed text is not written out either.
impl std::fmt::Debug for ProxySettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProxySettings")
            .field("mode", &self.mode)
            .field("url", &link::redact_text(&self.url))
            .field("sealed_password", &self.sealed_password.as_ref().map(|_| "(sealed)"))
            .finish()
    }
}

/// What the user (or the browser extension) asks for.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct NewDownload {
    /// The link, then optional mirrors of the same file.
    pub urls: Vec<String>,
    pub dir: Option<PathBuf>,
    pub file_name: Option<String>,
    pub headers: Vec<(String, String)>,
    pub checksum: Option<String>,
    /// A minisign public key to check a signature file beside the download with.
    pub minisign_key: Option<String>,
    /// Add it paused instead of starting when a slot is free.
    pub paused: bool,
}

/// The links and headers may hold the person's login: neither is written out in full.
impl std::fmt::Debug for NewDownload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let links: Vec<String> = self.urls.iter().map(|u| link::redact_text(u)).collect();
        f.debug_struct("NewDownload")
            .field("urls", &links)
            .field("dir", &self.dir)
            .field("file_name", &self.file_name)
            .field("headers", &link::headers_for_debug(&self.headers))
            .field("checksum", &self.checksum)
            .field("paused", &self.paused)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Queued,
    Running,
    Paused,
    Completed,
    Failed,
}

/// One row of the download list, as shown to the user.
#[derive(Debug, Clone, Serialize)]
pub struct ItemView {
    pub id: u64,
    pub urls: Vec<String>,
    pub dir: PathBuf,
    pub file_name: String,
    pub status: Status,
    pub error: Option<String>,
    /// Where the finished file is.
    pub path: Option<PathBuf>,
    pub size: Option<u64>,
    pub done: u64,
    pub added_at: u64,
    pub finished_at: Option<u64>,
    /// Live details while running.
    pub snapshot: Option<Snapshot>,
    /// A finished file that did not match its checksum, kept under a name that says so.
    pub kept: Option<PathBuf>,
    pub proof: crate::proof::Proof,
}

#[derive(Debug, Clone)]
pub enum Event {
    /// An item was added or changed (status or progress).
    Item(Box<ItemView>),
    Removed(u64),
    Settings(Box<Settings>),
}

/// What is written to disk for each item. Cookies and credentials are sealed.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Record {
    id: u64,
    /// The links with their secrets hidden (see [`link::redact`]).
    urls: Vec<String>,
    /// The whole links, sealed, when any of them carries a secret.
    #[serde(default)]
    sealed_urls: Option<String>,
    dir: PathBuf,
    file_name: Option<String>,
    #[serde(default)]
    headers: Vec<(String, String)>,
    #[serde(default)]
    sealed_headers: Option<String>,
    #[serde(default)]
    checksum: Option<String>,
    #[serde(default)]
    minisign_key: Option<String>,
    status: Status,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    path: Option<PathBuf>,
    #[serde(default)]
    size: Option<u64>,
    #[serde(default)]
    done: u64,
    added_at: u64,
    #[serde(default)]
    finished_at: Option<u64>,
    #[serde(default)]
    shown_name: String,
    #[serde(default)]
    kept: Option<PathBuf>,
    /// What the finished file was checked against, and how it travelled.
    #[serde(default)]
    proof: crate::proof::Proof,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Saved {
    #[serde(default)]
    settings: Settings,
    #[serde(default)]
    next_id: u64,
    #[serde(default)]
    items: Vec<Record>,
    /// Rows this version could not read (written by another version, say). They are
    /// written back untouched, so nothing in the list is ever lost by reading it.
    #[serde(default)]
    skipped: Vec<serde_json::Value>,
}

struct Item {
    rec: Record,
    /// The whole links. Only in memory (and sealed on disk when they carry secrets).
    urls: Vec<String>,
    /// Headers that are never written to disk in the clear.
    secret_headers: Vec<(String, String)>,
    snapshot: Option<Snapshot>,
    control: Option<watch::Sender<Command>>,
    /// Remove the item (and optionally its file) once its task has stopped.
    remove_when_stopped: bool,
    /// Resume arrived while a pause was still stopping the download.
    resume_when_stopped: bool,
}

impl Item {
    fn view(&self) -> ItemView {
        let r = &self.rec;
        ItemView {
            id: r.id,
            urls: r.urls.clone(),
            dir: r.dir.clone(),
            file_name: r.shown_name.clone(),
            status: r.status,
            error: r.error.clone(),
            path: r.path.clone(),
            size: r.size,
            done: r.done,
            added_at: r.added_at,
            finished_at: r.finished_at,
            snapshot: self.snapshot.clone(),
            kept: r.kept.clone(),
            proof: r.proof.clone(),
        }
    }
}

struct State {
    settings: Settings,
    next_id: u64,
    items: Vec<Item>,
    skipped: Vec<serde_json::Value>,
}

struct Inner {
    state: Mutex<State>,
    file: PathBuf,
    /// Held while the list is written, so two saves never share the temporary file.
    saving: Mutex<()>,
    book: Arc<RouteBook>,
    limiter: Arc<Limiter>,
    selection: watch::Sender<Selection>,
    routes: watch::Receiver<Vec<Route>>,
    events: broadcast::Sender<Event>,
    wake: Notify,
    /// Where new downloads get their proxy from, rebuilt when the setting changes.
    proxies: Mutex<Arc<Proxies>>,
    /// A proxy password that could not be sealed (no way to on this system) lives only here.
    proxy_password: Mutex<Option<String>>,
    /// Asks each network's own DNS servers.
    resolver: Arc<crate::dns::Resolver>,
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Whether `dir` may be used as a download folder: a full path, with no `..` and
/// no device or `\\?\` namespace that would get round the usual name checks.
/// Network shares (`\\server\share`) are allowed.
pub fn check_folder(dir: &Path) -> Result<(), String> {
    use std::path::{Component, Prefix};
    if !dir.is_absolute() {
        return Err("the download folder must be a full path".into());
    }
    for c in dir.components() {
        match c {
            Component::ParentDir => return Err("the download folder must not contain \"..\"".into()),
            Component::Prefix(p)
                if matches!(
                    p.kind(),
                    Prefix::Verbatim(_)
                        | Prefix::VerbatimDisk(_)
                        | Prefix::VerbatimUNC(..)
                        | Prefix::DeviceNS(_)
                ) =>
            {
                return Err("the download folder must be an ordinary folder path".into());
            }
            _ => {}
        }
    }
    Ok(())
}

/// Takes a password out of the proxy address and returns it.
fn take_proxy_password(p: &mut ProxySettings) -> Option<String> {
    let text = p.url.trim();
    let with_scheme = if text.contains("://") { text.to_string() } else { format!("http://{text}") };
    let mut url = Url::parse(&with_scheme).ok()?;
    let pw =
        url.password().map(|pw| percent_encoding::percent_decode_str(pw).decode_utf8_lossy().into_owned())?;
    let _ = url.set_password(None);
    p.url = url.to_string().trim_end_matches('/').to_string();
    Some(pw)
}

/// The proxies a setting means.
fn build_proxies(p: &ProxySettings, memory_password: Option<&str>) -> Proxies {
    match p.mode {
        ProxyMode::System => Proxies::system(),
        ProxyMode::Off => Proxies::direct(),
        ProxyMode::Manual => {
            let Some(mut target) = ProxyTarget::parse(&p.url) else { return Proxies::unusable() };
            let password = p
                .sealed_password
                .as_deref()
                .and_then(|b64| base64::engine::general_purpose::STANDARD.decode(b64).ok())
                .and_then(|sealed| secret::open(&sealed))
                .and_then(|plain| String::from_utf8(plain).ok())
                .or_else(|| memory_password.map(str::to_string));
            if let (Some(pw), Ok(url)) =
                (password, Url::parse(&format!("http://{}", p.url.trim_start_matches("http://"))))
            {
                target = target.with_login(
                    &percent_encoding::percent_decode_str(url.username()).decode_utf8_lossy(),
                    &pw,
                );
            }
            Proxies::fixed(target, Vec::new())
        }
    }
}

/// The largest saved list that is read.
const MAX_LIST_BYTES: u64 = 128 << 20;

/// What follows the name of a file that failed its checksum.
const KEPT_SUFFIX: &str = ".does-not-match";

/// Reads a saved list the way [`Manager::open`] does and returns how many rows were
/// understood and how many were set aside; `None` if the text is not a list at all.
#[doc(hidden)]
pub fn check_saved(bytes: &[u8]) -> Option<(usize, usize)> {
    parse_saved(bytes).map(|s| (s.items.len(), s.skipped.len()))
}

/// Reads the saved list piece by piece, so that one row or one setting that this
/// version cannot read costs nothing else. Returns `None` only for text that is not a list at all.
fn parse_saved(bytes: &[u8]) -> Option<Saved> {
    let value: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    let obj = value.as_object()?;
    let settings = obj.get("settings").map(lenient_settings).unwrap_or_default();
    let mut items = Vec::new();
    let mut skipped: Vec<serde_json::Value> =
        obj.get("skipped").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    for raw in obj.get("items").and_then(|v| v.as_array()).into_iter().flatten() {
        match serde_json::from_value::<Record>(raw.clone()) {
            Ok(rec) => items.push(rec),
            Err(_) => skipped.push(raw.clone()),
        }
    }
    let highest = items
        .iter()
        .map(|r| r.id)
        .chain(skipped.iter().filter_map(|v| v.get("id")?.as_u64()))
        .max()
        .unwrap_or(0);
    let next_id =
        obj.get("next_id").and_then(serde_json::Value::as_u64).unwrap_or(0).max(highest.saturating_add(1));
    Some(Saved { settings, next_id, items, skipped })
}

/// Settings with every value this version understands kept and the rest left at their defaults.
fn lenient_settings(v: &serde_json::Value) -> Settings {
    if let Ok(s) = serde_json::from_value(v.clone()) {
        return s;
    }
    let Ok(serde_json::Value::Object(mut base)) = serde_json::to_value(Settings::default()) else {
        return Settings::default();
    };
    for (key, val) in v.as_object().into_iter().flatten() {
        let mut trial = base.clone();
        trial.insert(key.clone(), val.clone());
        if serde_json::from_value::<Settings>(serde_json::Value::Object(trial.clone())).is_ok() {
            base = trial;
        }
    }
    serde_json::from_value(serde_json::Value::Object(base)).unwrap_or_default()
}

/// The links as they are shown and written (secrets hidden), and the whole links
/// sealed when any carries a secret and this system can seal them.
fn hide_links(urls: &[String]) -> (Vec<String>, Option<String>) {
    let parsed: Vec<Option<Url>> = urls.iter().map(|u| Url::parse(u).ok()).collect();
    if !parsed.iter().flatten().any(link::has_secret) {
        return (urls.to_vec(), None);
    }
    let shown = urls.iter().map(|u| link::redact_text(u)).collect();
    let sealed = serde_json::to_vec(urls)
        .ok()
        .and_then(|plain| secret::seal(&plain))
        .map(|sealed| base64::engine::general_purpose::STANDARD.encode(sealed));
    (shown, sealed)
}

/// The whole links of a saved row. A row written before links were sealed is converted
/// (the flag says so); a sealed one that cannot be opened here fails with a plain reason.
fn restore_links(rec: &mut Record) -> (Vec<String>, bool) {
    if let Some(b64) = &rec.sealed_urls {
        let opened = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .ok()
            .and_then(|sealed| secret::open(&sealed))
            .and_then(|plain| serde_json::from_slice::<Vec<String>>(&plain).ok());
        return match opened {
            Some(urls) if rec.status != Status::Completed => (urls, false),
            Some(_) => (rec.urls.clone(), false),
            None => {
                if !matches!(rec.status, Status::Completed) {
                    rec.status = Status::Failed;
                    rec.error = Some("the link carried a password or signature that cannot be read here; add the link again".into());
                }
                (rec.urls.clone(), false)
            }
        };
    }
    let parsed: Vec<Option<Url>> = rec.urls.iter().map(|u| Url::parse(u).ok()).collect();
    if !parsed.iter().flatten().any(link::has_secret) {
        return (rec.urls.clone(), false);
    }
    // An old list: the secrets are in the clear. Seal them (if the row still needs the
    // links) and write only the hidden form from now on.
    let full = rec.urls.clone();
    if rec.status == Status::Completed {
        rec.urls = full.iter().map(|u| link::redact_text(u)).collect();
        return (rec.urls.clone(), true);
    }
    let (shown, sealed) = hide_links(&full);
    rec.urls = shown;
    if sealed.is_none() {
        rec.status = Status::Failed;
        rec.error = Some("the link carried a password or signature, which this system cannot keep safely; add the link again".into());
    }
    rec.sealed_urls = sealed;
    if rec.shown_name.starts_with("http") {
        rec.shown_name = link::redact_text(&rec.shown_name);
    }
    (full, true)
}

fn is_secret(name: &str) -> bool {
    matches!(name.to_ascii_lowercase().as_str(), "cookie" | "authorization" | "proxy-authorization")
}

/// The list of downloads. Cheap to clone; all clones share one list.
#[derive(Clone)]
pub struct Manager {
    inner: Arc<Inner>,
}

impl Manager {
    /// Opens the list stored in `state_dir` (created if missing) and continues
    /// whatever was running when the program last stopped. Needs a Tokio runtime.
    pub fn open(state_dir: &Path, default_download_dir: &Path) -> std::io::Result<Self> {
        std::fs::create_dir_all(state_dir)?;
        let file = state_dir.join("downloads.json");
        // A list is a few kilobytes; one beyond this cannot be ours and is not read into memory.
        let on_disk = std::fs::metadata(&file)
            .ok()
            .filter(|m| m.len() <= MAX_LIST_BYTES)
            .and_then(|_| std::fs::read(&file).ok())
            .or_else(|| std::fs::metadata(&file).ok().map(|_| Vec::from(*b"\0")));
        let parsed: Option<Saved> = on_disk.as_deref().and_then(parse_saved);
        if parsed.is_none() && on_disk.is_some_and(|b| !b.is_empty()) {
            // An unreadable list is set aside, not overwritten: it may still be repaired by hand.
            let _ = std::fs::rename(&file, file.with_extension("json.unreadable"));
        }
        let mut saved: Saved = parsed.unwrap_or_else(|| Saved {
            settings: Settings { download_dir: default_download_dir.into(), ..Settings::default() },
            ..Saved::default()
        });
        if saved.settings.download_dir == Path::new(".") {
            saved.settings.download_dir = default_download_dir.into();
        }
        saved.settings.max_concurrent = saved.settings.max_concurrent.clamp(1, 16);
        saved.settings.connections_per_network = saved.settings.connections_per_network.clamp(1, 64);
        let mut converted = false;
        let items = saved
            .items
            .into_iter()
            .map(|mut rec| {
                // Whatever was running when the program stopped carries on by itself.
                if rec.status == Status::Running {
                    rec.status = Status::Queued;
                }
                // A file that was already in its place when the program stopped is finished: only
                // the lines about who made it were still on their way. It is never downloaded again.
                if matches!(rec.status, Status::Queued | Status::Paused)
                    && let Some(path) = rec.path.clone()
                {
                    if path.is_file() {
                        rec.status = Status::Completed;
                        rec.error = None;
                        rec.done = rec.size.unwrap_or(rec.done);
                        rec.finished_at.get_or_insert_with(now);
                        rec.sealed_urls = None;
                        rec.proof.findings.push(crate::proof::Finding::new(
                            crate::proof::Kind::NotChecked,
                            "Not checked: Confluo closed before it had finished looking into who made this file.",
                        ));
                    } else {
                        rec.path = None;
                    }
                }
                let secret_headers = rec
                    .sealed_headers
                    .as_deref()
                    .and_then(|b64| base64::engine::general_purpose::STANDARD.decode(b64).ok())
                    .and_then(|sealed| secret::open(&sealed))
                    .and_then(|plain| serde_json::from_slice(&plain).ok())
                    .unwrap_or_default();
                let (urls, changed) = restore_links(&mut rec);
                converted |= changed;
                Item {
                    rec,
                    urls,
                    secret_headers,
                    snapshot: None,
                    control: None,
                    remove_when_stopped: false,
                    resume_when_stopped: false,
                }
            })
            .collect();
        let initial_own_dns = saved.settings.own_dns;
        let book = Arc::new(RouteBook::default());
        book.allow_metered(saved.settings.allow_metered.clone());
        let limiter = Arc::new(Limiter::new(saved.settings.speed_limit));
        for (id, rate) in &saved.settings.network_limits {
            book.limiter(id).set_rate(*rate);
        }
        let (selection, selection_rx) = watch::channel(Selection::from(&saved.settings.networks));
        let routes = watch_routes(book.clone(), selection_rx);
        let (events, _) = broadcast::channel(256);
        let inner = Arc::new(Inner {
            state: Mutex::new(State {
                settings: saved.settings,
                next_id: saved.next_id.max(1),
                items,
                skipped: saved.skipped,
            }),
            file,
            saving: Mutex::new(()),
            book,
            limiter,
            selection,
            routes,
            events,
            wake: Notify::new(),
            proxies: Mutex::new(Arc::new(Proxies::system())),
            proxy_password: Mutex::new(None),
            resolver: crate::dns::Resolver::new(initial_own_dns),
        });
        {
            // The per-network DNS question is for two or more networks in use.
            let mut rx = inner.routes.clone();
            let resolver = inner.resolver.clone();
            resolver.set_networks_in_use(rx.borrow().len());
            tokio::spawn(async move {
                while rx.changed().await.is_ok() {
                    resolver.set_networks_in_use(rx.borrow().len());
                }
            });
        }
        {
            let settings = inner.state.lock().unwrap().settings.proxy.clone();
            *inner.proxies.lock().unwrap() = Arc::new(build_proxies(&settings, None));
        }
        if converted {
            // A list from before links were sealed is rewritten at once, so that the
            // old text with its secrets does not stay on disk.
            inner.save();
        }
        let pump = inner.clone();
        tokio::spawn(async move {
            loop {
                Inner::start_queued(&pump);
                pump.wake.notified().await;
            }
        });
        Ok(Self { inner })
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.inner.events.subscribe()
    }

    pub fn list(&self) -> Vec<ItemView> {
        self.inner.state.lock().unwrap().items.iter().map(Item::view).collect()
    }

    pub fn settings(&self) -> Settings {
        self.inner.state.lock().unwrap().settings.clone()
    }

    /// The routes downloads are using right now.
    pub fn routes(&self) -> Vec<Route> {
        self.inner.routes.borrow().clone()
    }

    pub fn set_settings(&self, mut settings: Settings) {
        // A password typed into the proxy address is sealed and taken out of the text.
        let typed = take_proxy_password(&mut settings.proxy);
        if let Some(pw) = typed {
            match secret::seal(pw.as_bytes()) {
                Some(sealed) => {
                    settings.proxy.sealed_password =
                        Some(base64::engine::general_purpose::STANDARD.encode(sealed));
                    *self.inner.proxy_password.lock().unwrap() = None;
                }
                None => {
                    settings.proxy.sealed_password = None;
                    *self.inner.proxy_password.lock().unwrap() = Some(pw);
                }
            }
        }
        self.inner.resolver.set_on(settings.own_dns);
        let memory = self.inner.proxy_password.lock().unwrap().clone();
        *self.inner.proxies.lock().unwrap() = Arc::new(build_proxies(&settings.proxy, memory.as_deref()));
        // Pinned signature keys: a host and a valid minisign key each, no repeats, a sane number.
        settings.minisign_pins = settings
            .minisign_pins
            .into_iter()
            .map(|p| MinisignPin { host: p.host.trim().to_ascii_lowercase(), key: p.key.trim().to_string() })
            .filter(|p| {
                !p.host.is_empty()
                    && p.host.len() <= 253
                    && !p.host.contains(['/', ':', ' ', '@'])
                    && crate::proof::minisign::key_is_valid(&p.key)
            })
            .fold(Vec::new(), |mut v: Vec<MinisignPin>, p| {
                if !v.iter().any(|q| q.host == p.host) {
                    v.push(p);
                }
                v
            })
            .into_iter()
            .take(64)
            .collect();
        settings.max_concurrent = settings.max_concurrent.clamp(1, 16);
        settings.connections_per_network = settings.connections_per_network.clamp(1, 64);
        self.inner.limiter.set_rate(settings.speed_limit);
        {
            let mut st = self.inner.state.lock().unwrap();
            // A limit that was removed has to be lifted, not just forgotten.
            for id in st.settings.network_limits.keys() {
                if !settings.network_limits.contains_key(id) {
                    self.inner.book.limiter(id).set_rate(0);
                }
            }
            for (id, rate) in &settings.network_limits {
                self.inner.book.limiter(id).set_rate(*rate);
            }
            st.settings = settings.clone();
        }
        self.inner.book.allow_metered(settings.allow_metered.clone());
        let _ = self.inner.selection.send(Selection::from(&settings.networks));
        self.inner.save();
        let _ = self.inner.events.send(Event::Settings(Box::new(settings)));
        self.inner.wake.notify_one();
    }

    /// Adds a download. Only `http` and `https` links are accepted.
    pub fn add(&self, new: NewDownload) -> Result<u64, String> {
        if new.urls.is_empty() {
            return Err("no link given".into());
        }
        for u in &new.urls {
            let url = Url::parse(u.trim()).map_err(|e| format!("{}: {e}", link::redact_text(u)))?;
            if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
                return Err(format!("{}: only http and https links are supported", link::redact_text(u)));
            }
        }
        if let Some(dir) = &new.dir {
            check_folder(dir)?;
        }
        if let Some(c) = &new.checksum
            && !c.trim().is_empty()
            && Checksum::parse(c).is_none()
        {
            return Err("the checksum is not a valid sha256, sha1 or md5 value".into());
        }
        if let Some(k) = &new.minisign_key
            && !k.trim().is_empty()
            && !crate::proof::minisign::key_is_valid(k)
        {
            return Err("the signature key is not a minisign public key".into());
        }
        let (public, secret_headers): (Vec<_>, Vec<_>) =
            new.headers.into_iter().partition(|(k, _)| !is_secret(k));
        let sealed_headers = (!secret_headers.is_empty())
            .then(|| serde_json::to_vec(&secret_headers).ok())
            .flatten()
            .and_then(|plain| secret::seal(&plain))
            .map(|sealed| base64::engine::general_purpose::STANDARD.encode(sealed));
        let view = {
            let mut st = self.inner.state.lock().unwrap();
            let id = st.next_id;
            st.next_id = st.next_id.saturating_add(1);
            let urls: Vec<String> = new.urls.iter().map(|u| u.trim().to_string()).collect();
            let shown_name = new
                .file_name
                .clone()
                .or_else(|| Url::parse(&urls[0]).ok().and_then(|u| crate::name::from_url(&u)))
                .unwrap_or_else(|| link::redact_text(&urls[0]));
            let (shown_urls, sealed_urls) = hide_links(&urls);
            let rec = Record {
                id,
                urls: shown_urls,
                sealed_urls,
                kept: None,
                proof: Default::default(),
                dir: new.dir.unwrap_or_else(|| st.settings.download_dir.clone()),
                file_name: new.file_name.filter(|n| !n.trim().is_empty()),
                headers: public,
                sealed_headers,
                checksum: new.checksum.filter(|c| !c.trim().is_empty()),
                minisign_key: new.minisign_key.filter(|k| !k.trim().is_empty()).map(|k| k.trim().to_string()),
                status: if new.paused { Status::Paused } else { Status::Queued },
                error: None,
                path: None,
                size: None,
                done: 0,
                added_at: now(),
                finished_at: None,
                shown_name,
            };
            let item = Item {
                rec,
                urls,
                secret_headers,
                snapshot: None,
                control: None,
                remove_when_stopped: false,
                resume_when_stopped: false,
            };
            let view = item.view();
            st.items.push(item);
            view
        };
        let id = view.id;
        self.inner.save();
        let _ = self.inner.events.send(Event::Item(Box::new(view)));
        self.inner.wake.notify_one();
        Ok(id)
    }

    /// Pauses a queued or running download. Progress is kept.
    pub fn pause(&self, id: u64) {
        self.inner.change(id, |item| match item.rec.status {
            // A removal under way must not be turned into a pause: the row would go
            // and its partial file would stay behind for good.
            Status::Running if item.remove_when_stopped => {}
            Status::Running => {
                item.resume_when_stopped = false;
                if let Some(c) = &item.control {
                    let _ = c.send(Command::Pause);
                }
            }
            Status::Queued => item.rec.status = Status::Paused,
            _ => {}
        });
    }

    /// Drops what the first link gave and starts again from the other link (a spare), when the
    /// download has one. Does nothing otherwise.
    pub fn other_link(&self, id: u64) {
        self.inner.change(id, |item| {
            if item.rec.status == Status::Running
                && !item.remove_when_stopped
                && let Some(c) = &item.control
            {
                let _ = c.send(Command::OtherLink);
            }
        });
    }

    /// Queues a paused or failed download again.
    pub fn resume(&self, id: u64) {
        self.inner.change(id, |item| {
            if matches!(item.rec.status, Status::Paused | Status::Failed) {
                item.rec.status = Status::Queued;
                item.rec.error = None;
            } else if item.rec.status == Status::Running
                && item.control.as_ref().is_some_and(|c| *c.borrow() == Command::Pause)
            {
                // The pause is still stopping the download: queue it again once it has.
                item.resume_when_stopped = true;
            }
        });
    }

    /// Fetches a file again that did not match its checksum: the kept copy is deleted
    /// and the download starts from nothing.
    pub fn fetch_again(&self, id: u64) {
        self.inner.change(id, |item| {
            if item.rec.status != Status::Failed {
                return;
            }
            if let Some(kept) = item.rec.kept.take()
                && kept.parent() == Some(item.rec.dir.as_path())
                && kept.file_name().is_some_and(|n| n.to_string_lossy().ends_with(KEPT_SUFFIX))
            {
                let _ = std::fs::remove_file(kept);
            }
            item.rec.status = Status::Queued;
            item.rec.error = None;
        });
    }

    /// Takes a download off the list. A partial file is always deleted; the
    /// finished file only when `delete_file` is set.
    pub fn remove(&self, id: u64, delete_file: bool) {
        let mut removed = false;
        {
            let mut st = self.inner.state.lock().unwrap();
            let Some(pos) = st.items.iter().position(|i| i.rec.id == id) else { return };
            let item = &mut st.items[pos];
            if let Some(c) = &item.control {
                // Running: the task deletes its partial file and then drops the row.
                item.remove_when_stopped = true;
                let _ = c.send(Command::Cancel);
            } else {
                let item = st.items.remove(pos);
                removed = true;
                // Only a file in the download's own folder is ever deleted, whatever
                // the saved list claims.
                if delete_file
                    && let Some(p) = &item.rec.path
                    && p.parent() == Some(item.rec.dir.as_path())
                {
                    let _ = std::fs::remove_file(p);
                }
                // A paused or failed download leaves its partial file behind. The file is
                // found by name, so it is only deleted when it is this download's: its journal
                // names this link, and no other row of the list could resume from it.
                let part_of = |i: &Item| {
                    let name =
                        i.snapshot.as_ref().map_or(i.rec.shown_name.as_str(), |s| s.file_name.as_str());
                    (!name.is_empty())
                        .then(|| crate::name::part_path(&i.rec.dir, &crate::name::sanitize(name)))
                };
                if item.rec.status != Status::Completed
                    && let Some(part) = part_of(&item)
                    && !st.items.iter().any(|other| part_of(other).as_ref() == Some(&part))
                {
                    let journal = crate::journal::journal_path(&part);
                    let ours = crate::journal::load(&journal).is_none_or(|j| {
                        match (j.urls.first(), item.urls.first().and_then(|u| Url::parse(u).ok())) {
                            (Some(recorded), Some(url)) => crate::journal::same_link(recorded, url.as_str()),
                            _ => false,
                        }
                    });
                    if ours {
                        let _ = std::fs::remove_file(journal);
                        let _ = std::fs::remove_file(part);
                    }
                }
            }
        }
        if removed {
            self.inner.save();
            let _ = self.inner.events.send(Event::Removed(id));
        }
    }

    /// Moves a download to `index` in the list. Queued downloads start in list order.
    pub fn move_to(&self, id: u64, index: usize) {
        {
            let mut st = self.inner.state.lock().unwrap();
            let Some(pos) = st.items.iter().position(|i| i.rec.id == id) else { return };
            let item = st.items.remove(pos);
            let index = index.min(st.items.len());
            st.items.insert(index, item);
        }
        self.inner.save();
        self.inner.wake.notify_one();
    }

    /// Forgets every finished download (the files stay).
    pub fn clear_completed(&self) {
        let gone: Vec<u64> = {
            let mut st = self.inner.state.lock().unwrap();
            let ids =
                st.items.iter().filter(|i| i.rec.status == Status::Completed).map(|i| i.rec.id).collect();
            st.items.retain(|i| i.rec.status != Status::Completed);
            ids
        };
        self.inner.save();
        for id in gone {
            let _ = self.inner.events.send(Event::Removed(id));
        }
    }
}

impl Inner {
    fn save(&self) {
        // The state is read under the same lock that orders the writes, so the
        // file on disk is never older than a save that finished earlier.
        let _writing = self.saving.lock().unwrap();
        let saved = {
            let st = self.state.lock().unwrap();
            Saved {
                settings: st.settings.clone(),
                next_id: st.next_id,
                items: st.items.iter().map(|i| i.rec.clone()).collect(),
                skipped: st.skipped.clone(),
            }
        };
        let Ok(bytes) = serde_json::to_vec_pretty(&saved) else { return };
        let tmp = self.file.with_extension("json.tmp");
        // Written in full and flushed before it replaces the old list: a crash or a
        // power cut leaves either the old list or the new one, never half of one.
        let written = (|| {
            use std::io::Write;
            let mut f = std::fs::File::create(&tmp)?;
            f.write_all(&bytes)?;
            f.sync_all()
        })();
        if written.is_ok() {
            // If even the patient move fails, the next change saves again; the list in
            // memory stays the truth meanwhile.
            let _ = crate::disk::replace_file(&tmp, &self.file);
        }
    }

    fn change(self: &Arc<Self>, id: u64, f: impl FnOnce(&mut Item)) {
        let view = {
            let mut st = self.state.lock().unwrap();
            let Some(item) = st.items.iter_mut().find(|i| i.rec.id == id) else { return };
            f(item);
            item.view()
        };
        self.save();
        let _ = self.events.send(Event::Item(Box::new(view)));
        self.wake.notify_one();
    }

    /// Starts queued downloads, in list order, while slots are free.
    fn start_queued(self: &Arc<Self>) {
        loop {
            let (spec, cfg, id, control_rx) = {
                let mut st = self.state.lock().unwrap();
                let running = st.items.iter().filter(|i| i.rec.status == Status::Running).count();
                if running >= st.settings.max_concurrent {
                    return;
                }
                let conns = st.settings.connections_per_network;
                let (lookups, post_quantum_only) = (st.settings.proof_lookups, st.settings.post_quantum_only);
                let pins: Vec<(String, String)> =
                    st.settings.minisign_pins.iter().map(|p| (p.host.clone(), p.key.clone())).collect();
                let Some(item) = st.items.iter_mut().find(|i| i.rec.status == Status::Queued) else { return };
                let urls: Vec<Url> = item.urls.iter().filter_map(|u| Url::parse(u).ok()).collect();
                let mut headers = item.rec.headers.clone();
                headers.extend(item.secret_headers.iter().cloned());
                let spec = Spec {
                    urls,
                    dir: item.rec.dir.clone(),
                    file_name: item.rec.file_name.clone(),
                    headers,
                    checksum: item.rec.checksum.as_deref().and_then(Checksum::parse),
                    minisign_key: item.rec.minisign_key.clone(),
                };
                let cfg = Config {
                    conns_max: conns.max(1),
                    conns_initial: Config::default().conns_initial.min(conns.max(1)),
                    limiter: self.limiter.clone(),
                    proxy: Some(self.proxies.lock().unwrap().clone()),
                    lookups,
                    post_quantum_only,
                    resolver: Some(self.resolver.clone()),
                    minisign_pins: pins,
                    ..Config::default()
                };
                let (tx, rx) = watch::channel(Command::Run);
                item.control = Some(tx);
                item.rec.status = Status::Running;
                item.rec.error = None;
                (spec, cfg, item.rec.id, rx)
            };
            self.save();
            let me = self.clone();
            let routes = self.routes.clone();
            tokio::spawn(async move {
                let progress = me.clone();
                let mut on_snapshot = move |snap: Snapshot| {
                    let mut placed_now = false;
                    let view = {
                        let mut st = progress.state.lock().unwrap();
                        let Some(item) = st.items.iter_mut().find(|i| i.rec.id == id) else { return };
                        if let Some(placed) = &snap.placed {
                            item.rec.path = Some(placed.clone());
                            placed_now = true;
                        }
                        item.rec.done = snap.done;
                        item.rec.size = snap.size.or(item.rec.size);
                        if !snap.file_name.is_empty() {
                            item.rec.shown_name.clone_from(&snap.file_name);
                        }
                        item.snapshot = Some(snap);
                        item.view()
                    };
                    if placed_now {
                        // Written at once: from here on a restart finds a finished file.
                        progress.save();
                    }
                    let _ = progress.events.send(Event::Item(Box::new(view)));
                };
                let result = download(spec, cfg, routes, control_rx, &mut on_snapshot).await;
                let mut dropped = false;
                let view = {
                    let mut st = me.state.lock().unwrap();
                    let Some(pos) = st.items.iter().position(|i| i.rec.id == id) else { return };
                    let item = &mut st.items[pos];
                    item.control = None;
                    item.snapshot = None;
                    match result {
                        Ok(Outcome::Completed { path, size, proof }) => {
                            item.rec.proof = proof;
                            item.rec.status = Status::Completed;
                            // A finished file has no more use for the whole link.
                            item.rec.sealed_urls = None;
                            item.urls.clone_from(&item.rec.urls);
                            item.rec.shown_name = path
                                .file_name()
                                .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                            item.rec.path = Some(path);
                            item.rec.size = Some(size);
                            item.rec.done = size;
                            item.rec.finished_at = Some(now());
                        }
                        Ok(Outcome::Paused) if item.resume_when_stopped => item.rec.status = Status::Queued,
                        Ok(Outcome::Paused) => item.rec.status = Status::Paused,
                        Ok(Outcome::Cancelled) => item.rec.status = Status::Paused,
                        Err(e) => {
                            item.rec.status = Status::Failed;
                            item.rec.error = Some(e.to_string());
                            if let Error::Integrity { kept, .. } | Error::SignatureMismatch { kept, .. } = &e
                            {
                                item.rec.kept.clone_from(kept);
                            }
                        }
                    }
                    item.resume_when_stopped = false;
                    if item.remove_when_stopped {
                        st.items.remove(pos);
                        dropped = true;
                        None
                    } else {
                        Some(st.items[pos].view())
                    }
                };
                me.save();
                let _ = match (view, dropped) {
                    (Some(v), _) => me.events.send(Event::Item(Box::new(v))),
                    _ => me.events.send(Event::Removed(id)),
                };
                me.wake.notify_one();
            });
        }
    }
}
