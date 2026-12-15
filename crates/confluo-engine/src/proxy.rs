//! Going through a proxy: the one Windows is set to use (a fixed one, or one a PAC
//! script or automatic detection names), the one named in environment variables
//! elsewhere, or one the user types in.
//!
//! Plain `http` links ask the proxy for the whole address; `https` links ask it for a
//! tunnel (`CONNECT`) and speak TLS through that, so the proxy never sees what is
//! inside. Both start from a connection pinned to the network interface of the route,
//! like any other. Addresses on this computer or the local network are never sent to a proxy.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use base64::Engine as _;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use url::Url;

use crate::error::{Error, Result};

/// The most a proxy's answer to `CONNECT` may hold before it is not read any further.
const MAX_REPLY: usize = 16 * 1024;
/// How long a system answer (which may have run a PAC script) is reused.
const CACHE_FOR: Duration = Duration::from_secs(60);
/// The longest a proxy script (or automatic detection) may take to answer.
const SCRIPT_TIMEOUT: Duration = Duration::from_secs(20);

/// A proxy to send a request through.
#[derive(Clone, PartialEq, Eq)]
pub struct ProxyTarget {
    pub host: String,
    pub port: u16,
    /// The `Proxy-Authorization` value, when the proxy wants a name and password.
    pub auth: Option<String>,
}

/// The login is never written out: a panic message or a log line must not hold it.
impl std::fmt::Debug for ProxyTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProxyTarget")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("auth", &self.auth.as_ref().map(|_| "(hidden)"))
            .finish()
    }
}

impl ProxyTarget {
    /// `http://[user[:password]@]host[:port]`, or just `host[:port]`.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let with_scheme = if text.contains("://") { text.to_string() } else { format!("http://{text}") };
        let url = Url::parse(&with_scheme).ok()?;
        if url.scheme() != "http" {
            // HTTPS proxies and SOCKS are not spoken here.
            return None;
        }
        let host = url.host_str()?.trim_matches(['[', ']']).to_string();
        let port = url.port().unwrap_or(80);
        let auth = (!url.username().is_empty()).then(|| {
            let user = percent_encoding::percent_decode_str(url.username()).decode_utf8_lossy().into_owned();
            let pass = percent_encoding::percent_decode_str(url.password().unwrap_or(""))
                .decode_utf8_lossy()
                .into_owned();
            basic(&user, &pass)
        });
        Some(Self { host, port, auth })
    }

    /// The same proxy with this name and password.
    pub fn with_login(mut self, user: &str, password: &str) -> Self {
        self.auth = Some(basic(user, password));
        self
    }
}

/// A proxy entry that exists but that Confluo cannot speak to (SOCKS, a proxy that wants TLS, a
/// scheme it does not know). Going direct instead would do what the person set a proxy to prevent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unusable {
    /// The kind of proxy: `SOCKS`, `HTTPS`, the unknown scheme, or `unreadable`.
    pub kind: String,
    /// Where the entry was found, in words: `the ALL_PROXY setting`, `the Windows proxy settings`.
    pub found_in: String,
}

impl Unusable {
    /// One sentence for the person: which kind, where, and that nothing went around it.
    pub fn sentence(&self) -> String {
        format!(
            "the {} proxy set in {} cannot be used (only http:// proxies work), so the download did not go around it",
            self.kind, self.found_in
        )
    }
}

/// What the settings say about the proxy for one link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Choice {
    /// No proxy is set (or the host is on the bypass list): connect directly.
    Direct,
    /// Go through this one.
    Through(ProxyTarget),
    /// A proxy is set, and cannot be used: nothing may go out.
    Unusable(Unusable),
}

impl Choice {
    /// The proxy to use, when there is a usable one.
    pub fn target(&self) -> Option<&ProxyTarget> {
        match self {
            Choice::Through(t) => Some(t),
            _ => None,
        }
    }

    /// The same answer with the place its entry came from.
    fn placed(self, place: &str) -> Self {
        match self {
            Choice::Unusable(u) => Choice::Unusable(Unusable { found_in: place.to_string(), ..u }),
            other => other,
        }
    }

    /// Reads one entry (`host:port`, `http://...`, `socks5://...`).
    fn of_entry(text: &str, place: &str) -> Self {
        let text = text.trim();
        let scheme = text.split_once("://").map(|(s, _)| s.to_ascii_lowercase());
        if let Some(t) = ProxyTarget::parse(text) {
            return Choice::Through(t);
        }
        let kind = match scheme.as_deref() {
            Some(s) if s.starts_with("socks") => "SOCKS".to_string(),
            Some("https") => "HTTPS".to_string(),
            Some(s)
                if s != "http"
                    && !s.is_empty()
                    && s.len() <= 12
                    && s.chars().all(|c| c.is_ascii_alphanumeric()) =>
            {
                format!("{s}://")
            }
            _ => "unreadable".to_string(),
        };
        Choice::Unusable(Unusable { kind, found_in: place.to_string() })
    }
}

fn basic(user: &str, password: &str) -> String {
    format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{user}:{password}")))
}

#[derive(Debug)]
enum Kind {
    Direct,
    Fixed {
        target: ProxyTarget,
        bypass: Vec<String>,
    },
    System,
    /// A proxy was asked for and its address makes no sense: nothing may go out.
    Unusable,
}

/// Which proxy, if any, a link goes through.
#[derive(Debug)]
pub struct Proxies {
    kind: Kind,
    cache: Mutex<Cache>,
}

/// Answers per (host, secure), with when they were found.
type Cache = HashMap<(String, bool), (Instant, std::result::Result<Choice, ()>)>;

impl Proxies {
    fn of(kind: Kind) -> Self {
        Self { kind, cache: Mutex::new(HashMap::new()) }
    }

    /// No proxy at all.
    pub fn direct() -> Self {
        Self::of(Kind::Direct)
    }

    /// What the system says: Windows' own settings (also a PAC script or automatic
    /// detection), the proxy environment variables elsewhere.
    pub fn system() -> Self {
        Self::of(Kind::System)
    }

    /// One proxy for everything, except the hosts in `bypass` (the form of `NO_PROXY`).
    pub fn fixed(target: ProxyTarget, bypass: Vec<String>) -> Self {
        Self::of(Kind::Fixed { target, bypass })
    }

    /// A proxy was chosen but cannot be used. Every link fails with that reason, since
    /// going around the proxy would do what the person wanted to prevent.
    pub fn unusable() -> Self {
        Self::of(Kind::Unusable)
    }

    /// The proxy `url` goes through, or `None` for a direct connection.
    pub async fn for_url(&self, url: &Url) -> crate::Result<Option<ProxyTarget>> {
        if crate::http::is_this_machine(url) {
            return Ok(None);
        }
        let Some(host) = url.host_str().map(str::to_ascii_lowercase) else { return Ok(None) };
        match &self.kind {
            Kind::Direct => Ok(None),
            Kind::Unusable => {
                Err(Error::Proxy("the address in Settings cannot be used; only http:// proxies work".into()))
            }
            // Addresses inside the network stay off a proxy that was typed in by hand.
            Kind::Fixed { target, bypass } => {
                let inside = host.trim_matches(['[', ']']).parse().is_ok_and(crate::http::is_local_ip);
                Ok((!inside && !bypassed(&host, bypass)).then(|| target.clone()))
            }
            Kind::System => {
                let https = url.scheme() == "https";
                if let Some((at, found)) = self.cache.lock().unwrap().get(&(host.clone(), https))
                    && at.elapsed() < CACHE_FOR
                {
                    return found.clone().map_err(|()| script_failed()).and_then(usable);
                }
                let asked = origin_only(url);
                let again = asked.clone();
                // A script that never answers must not hold a download for ever, and must not
                // be taken as "no proxy" either: that would send the download around it.
                let found = match tokio::time::timeout(
                    SCRIPT_TIMEOUT,
                    tokio::task::spawn_blocking(move || system_proxy(&asked)),
                )
                .await
                {
                    Ok(Ok(found)) => Ok(found),
                    _ => without_script(&again).ok_or(()),
                };
                let mut cache = self.cache.lock().unwrap();
                if cache.len() > 512 {
                    cache.clear();
                }
                cache.insert((host, https), (Instant::now(), found.clone()));
                found.map_err(|()| script_failed()).and_then(usable)
            }
        }
    }
}

/// The link as a proxy script may see it: scheme, host and port. Scripts come from the
/// network and can send what they see away, so paths, queries and logins stay here
/// (browsers do the same for HTTPS).
fn origin_only(url: &Url) -> Url {
    let mut u = url.clone();
    let _ = u.set_username("");
    let _ = u.set_password(None);
    u.set_path("/");
    u.set_query(None);
    u.set_fragment(None);
    u
}

/// The answer when detection ran out of time and no script was named: detection is on by
/// default and usually finds nothing, so the rest of the settings decide. `None` when a
/// script was named.
#[cfg(windows)]
fn without_script(url: &Url) -> Option<Choice> {
    let settings = win::Settings::current()?;
    if settings.script_url.is_some() {
        return None;
    }
    Some(win::resolve(&win::Settings { auto_detect: false, ..settings }, url))
}

#[cfg(not(windows))]
fn without_script(_url: &Url) -> Option<Choice> {
    None
}

/// The proxy of an answer, or the error that stops the download when the answer is unusable.
fn usable(choice: Choice) -> Result<Option<ProxyTarget>> {
    match choice {
        Choice::Direct => Ok(None),
        Choice::Through(t) => Ok(Some(t)),
        Choice::Unusable(u) => Err(Error::Proxy(u.sentence())),
    }
}

fn script_failed() -> crate::Error {
    crate::Error::Proxy("the proxy script did not answer in time".into())
}

/// Whether `host` is on a bypass list: `*` for everything, `<local>` for names with no
/// dot, `.example.com` or `example.com` for a domain and its subdomains, `*` anywhere
/// as a wildcard (`10.*`, `*.corp.example`), `10.0.0.0/8` for a block of IPv4 addresses.
pub fn bypassed(host: &str, list: &[String]) -> bool {
    let host = host.trim_matches(['[', ']']).trim_end_matches('.').to_ascii_lowercase();
    let ip: Option<IpAddr> = host.parse().ok();
    list.iter().map(|e| e.trim().to_ascii_lowercase()).filter(|e| !e.is_empty()).any(|entry| {
        if entry == "*" {
            return true;
        }
        if entry == "<local>" {
            return !host.contains('.') && ip.is_none();
        }
        if let (Some((net, bits)), Some(IpAddr::V4(addr))) = (entry.split_once('/'), ip) {
            return match (net.parse::<std::net::Ipv4Addr>(), bits.parse::<u32>()) {
                (Ok(net), Ok(bits)) if bits <= 32 => {
                    let mask = if bits == 0 { 0 } else { u32::MAX << (32 - bits) };
                    u32::from(net) & mask == u32::from(addr) & mask
                }
                _ => false,
            };
        }
        let entry = entry.strip_prefix("*.").map_or(entry.clone(), |rest| format!(".{rest}"));
        if entry.contains('*') {
            return glob(&entry, &host);
        }
        match entry.strip_prefix('.') {
            Some(domain) => host == domain || host.ends_with(&entry),
            None => host == entry || host.ends_with(&format!(".{entry}")),
        }
    })
}

/// `*` matches any run of characters.
fn glob(pattern: &str, text: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    let (first, last) = (parts[0], parts[parts.len() - 1]);
    if !text.starts_with(first)
        || !text[first.len()..].ends_with(last)
        || text.len() < first.len() + last.len()
    {
        return false;
    }
    let mut at = first.len();
    let end = text.len() - last.len();
    for mid in &parts[1..parts.len() - 1] {
        match text[at..end].find(mid) {
            Some(i) => at += i + mid.len(),
            None => return false,
        }
    }
    true
}

/// The proxy for a link in a list such as Windows gives (`host:port`, or
/// `http=host:port;https=host:port`; entries for protocols other than the link's are skipped).
/// An entry that names SOCKS or a proxy that wants TLS is not skipped silently: when no entry
/// can be used, the answer says so (`Choice::Unusable`), it is not "no proxy".
pub fn from_list(list: &str, https: bool) -> Choice {
    let want = if https { "https" } else { "http" };
    let place = "the Windows proxy settings";
    let mut unusable = None;
    for token in list.split([';', ' ', ',', '\t']).filter(|t| !t.is_empty()) {
        let (scheme, rest) = match token.split_once('=') {
            Some((s, r)) => (Some(s.to_ascii_lowercase()), r),
            None => (None, token),
        };
        let socks = scheme.as_deref() == Some("socks") || rest.to_ascii_lowercase().starts_with("socks");
        if scheme.as_deref().is_some_and(|s| s != want && s != "socks") {
            continue;
        }
        if socks {
            unusable
                .get_or_insert(Choice::Unusable(Unusable { kind: "SOCKS".into(), found_in: place.into() }));
            continue;
        }
        match Choice::of_entry(rest, place) {
            found @ Choice::Through(_) => return found,
            other => {
                unusable.get_or_insert(other);
            }
        }
    }
    unusable.unwrap_or(Choice::Direct)
}

/// The proxy from environment variables (`HTTPS_PROXY`, `HTTP_PROXY`, `ALL_PROXY`, `NO_PROXY`).
pub fn from_environment(url: &Url, var: impl Fn(&str) -> Option<String>) -> Choice {
    let get = |names: [&'static str; 2]| {
        names.iter().find_map(|n| var(n).filter(|v| !v.trim().is_empty()).map(|v| (*n, v)))
    };
    let https = url.scheme() == "https";
    let chosen = if https { get(["HTTPS_PROXY", "https_proxy"]) } else { get(["HTTP_PROXY", "http_proxy"]) }
        .or_else(|| get(["ALL_PROXY", "all_proxy"]));
    let Some((name, chosen)) = chosen else { return Choice::Direct };
    let no_proxy = get(["NO_PROXY", "no_proxy"]).map(|(_, v)| v).unwrap_or_default();
    let list: Vec<String> = no_proxy.split([',', ' ']).map(str::to_string).collect();
    let Some(host) = url.host_str() else { return Choice::Direct };
    if bypassed(&host.to_ascii_lowercase(), &list) {
        return Choice::Direct;
    }
    Choice::of_entry(&chosen, &format!("the {} setting", name.to_ascii_uppercase()))
}

#[cfg(not(windows))]
fn system_proxy(url: &Url) -> Choice {
    from_environment(url, |n| std::env::var(n).ok())
}

#[cfg(windows)]
fn system_proxy(url: &Url) -> Choice {
    win::Settings::current().map_or(Choice::Direct, |s| win::resolve(&s, url))
}

/// Windows' own proxy settings, through WinHTTP: what Internet Options says, including a
/// PAC script and automatic detection.
#[cfg(windows)]
pub mod win {
    use super::{Choice, bypassed, from_list};
    use url::Url;
    use windows_sys::Win32::Foundation::{FALSE, GlobalFree, TRUE};
    use windows_sys::Win32::Networking::WinHttp::{
        WINHTTP_ACCESS_TYPE_NO_PROXY, WINHTTP_AUTO_DETECT_TYPE_DHCP, WINHTTP_AUTO_DETECT_TYPE_DNS_A,
        WINHTTP_AUTOPROXY_AUTO_DETECT, WINHTTP_AUTOPROXY_CONFIG_URL, WINHTTP_AUTOPROXY_OPTIONS,
        WINHTTP_CURRENT_USER_IE_PROXY_CONFIG, WINHTTP_PROXY_INFO, WinHttpCloseHandle,
        WinHttpGetIEProxyConfigForCurrentUser, WinHttpGetProxyForUrl, WinHttpOpen, WinHttpSetTimeouts,
    };

    /// What Internet Options holds.
    #[derive(Debug, Clone, Default)]
    pub struct Settings {
        pub auto_detect: bool,
        pub script_url: Option<String>,
        pub proxy: Option<String>,
        pub bypass: Option<String>,
    }

    /// # Safety
    /// `p` must be null or a NUL-terminated UTF-16 string from the system, which is freed here.
    unsafe fn take(p: *mut u16) -> Option<String> {
        if p.is_null() {
            return None;
        }
        // SAFETY: guaranteed by the caller; the buffer is the system's and is freed once.
        unsafe {
            let mut len = 0;
            while *p.add(len) != 0 {
                len += 1;
            }
            let s = String::from_utf16_lossy(std::slice::from_raw_parts(p, len));
            GlobalFree(p.cast());
            Some(s).filter(|s| !s.is_empty())
        }
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    impl Settings {
        /// The current user's settings.
        pub fn current() -> Option<Self> {
            let mut cfg = WINHTTP_CURRENT_USER_IE_PROXY_CONFIG {
                fAutoDetect: FALSE,
                lpszAutoConfigUrl: std::ptr::null_mut(),
                lpszProxy: std::ptr::null_mut(),
                lpszProxyBypass: std::ptr::null_mut(),
            };
            // SAFETY: `cfg` is a valid out structure; its strings are taken and freed below.
            unsafe {
                if WinHttpGetIEProxyConfigForCurrentUser(&raw mut cfg) == FALSE {
                    return None;
                }
                Some(Self {
                    auto_detect: cfg.fAutoDetect != FALSE,
                    script_url: take(cfg.lpszAutoConfigUrl),
                    proxy: take(cfg.lpszProxy),
                    bypass: take(cfg.lpszProxyBypass),
                })
            }
        }
    }

    /// The proxy these settings give `url`: direct, one to go through, or one that cannot be used.
    pub fn resolve(settings: &Settings, url: &Url) -> Choice {
        let https = url.scheme() == "https";
        if settings.auto_detect || settings.script_url.is_some() {
            // A script or detection that says nothing useful falls back to the fixed proxy, as browsers do.
            if let Some(answer) = script(settings, url) {
                return answer
                    .map_or(Choice::Direct, |list| from_list(&list, https).placed("the proxy script"));
            }
        }
        let Some(list) = settings.proxy.as_deref() else { return Choice::Direct };
        if let Some(bypass) = &settings.bypass {
            let entries: Vec<String> = bypass.split([';', ',', ' ']).map(str::to_string).collect();
            match url.host_str() {
                Some(host) if bypassed(&host.to_ascii_lowercase(), &entries) => return Choice::Direct,
                None => return Choice::Direct,
                _ => {}
            }
        }
        from_list(list, https)
    }

    /// Runs the script (or detection) for `url`. `None`: could not ask; `Some(None)`: the
    /// answer is "direct"; `Some(Some(list))`: go through one of these.
    fn script(settings: &Settings, url: &Url) -> Option<Option<String>> {
        let agent = wide("Confluo");
        let target = wide(super::origin_only(url).as_str());
        let script_url = settings.script_url.as_deref().map(wide);
        // SAFETY: every pointer handed to WinHTTP outlives the calls below; the session
        // is closed on every path; the strings in the answer are taken and freed.
        unsafe {
            let session = WinHttpOpen(
                agent.as_ptr(),
                WINHTTP_ACCESS_TYPE_NO_PROXY,
                std::ptr::null(),
                std::ptr::null(),
                0,
            );
            if session.is_null() {
                return None;
            }
            // A script server that accepts and never answers must not hold this call for the default 30 s a step.
            WinHttpSetTimeouts(session, 3000, 3000, 3000, 5000);
            let mut options: WINHTTP_AUTOPROXY_OPTIONS = std::mem::zeroed();
            options.fAutoLogonIfChallenged = TRUE;
            match &script_url {
                Some(u) => {
                    options.dwFlags = WINHTTP_AUTOPROXY_CONFIG_URL;
                    options.lpszAutoConfigUrl = u.as_ptr();
                }
                None => {
                    options.dwFlags = WINHTTP_AUTOPROXY_AUTO_DETECT;
                    options.dwAutoDetectFlags =
                        WINHTTP_AUTO_DETECT_TYPE_DHCP | WINHTTP_AUTO_DETECT_TYPE_DNS_A;
                }
            }
            let mut info: WINHTTP_PROXY_INFO = std::mem::zeroed();
            let ok =
                WinHttpGetProxyForUrl(session, target.as_ptr(), &raw mut options, &raw mut info) != FALSE;
            WinHttpCloseHandle(session);
            if !ok {
                return None;
            }
            let list = take(info.lpszProxy);
            let _ = take(info.lpszProxyBypass);
            Some(if info.dwAccessType == WINHTTP_ACCESS_TYPE_NO_PROXY { None } else { list })
        }
    }
}

/// What a proxy answered to `CONNECT`.
pub(crate) fn parse_connect_reply(head: &[u8]) -> Result<()> {
    let text = std::str::from_utf8(head).map_err(|_| Error::Proxy("answer was not text".into()))?;
    let status = text.lines().next().unwrap_or("");
    let mut parts = status.split_whitespace();
    let (version, code) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    if !version.starts_with("HTTP/1.") {
        return Err(Error::Proxy("answer was not HTTP".into()));
    }
    match code.parse::<u16>() {
        Ok(200..=299) => Ok(()),
        Ok(407) => Err(Error::ProxyAuth),
        Ok(code) => Err(Error::Proxy(format!("refused the tunnel with {code}"))),
        Err(_) => Err(Error::Proxy("answer had no status".into())),
    }
}

/// Asks the proxy on `stream` for a tunnel to `host:port`. Reads the answer only up to
/// the end of its head, so nothing meant for the tunnel is taken.
pub(crate) async fn connect_tunnel<S>(
    stream: &mut S,
    host: &str,
    port: u16,
    auth: Option<&str>,
    within: Duration,
) -> Result<()>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let authority = if host.contains(':') { format!("[{host}]:{port}") } else { format!("{host}:{port}") };
    let mut request =
        format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\nProxy-Connection: keep-alive\r\n");
    if let Some(a) = auth {
        request.push_str(&format!("Proxy-Authorization: {a}\r\n"));
    }
    request.push_str("\r\n");
    let run = async {
        stream.write_all(request.as_bytes()).await?;
        let mut head = Vec::with_capacity(256);
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            if head.len() >= MAX_REPLY {
                return Err(Error::Proxy("answer too long".into()));
            }
            if stream.read(&mut byte).await? == 0 {
                return Err(Error::Proxy("closed the connection".into()));
            }
            head.push(byte[0]);
        }
        parse_connect_reply(&head)
    };
    tokio::time::timeout(within, run).await.map_err(|_| Error::Timeout("proxy"))?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strs(v: &[&str]) -> Vec<String> {
        v.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn proxy_lists_in_the_forms_windows_uses() {
        let p = |l, https| from_list(l, https).target().map(|t| (t.host.clone(), t.port));
        assert_eq!(p("proxy.corp:8080", true), Some(("proxy.corp".into(), 8080)));
        assert_eq!(p("http=a:1;https=b:2", true), Some(("b".into(), 2)));
        assert_eq!(p("http=a:1;https=b:2", false), Some(("a".into(), 1)));
        assert_eq!(p("http=a:1", true), None, "an entry for another protocol is not used");
        assert_eq!(p("socks=s:1080;http=a:3", false), Some(("a".into(), 3)));
        assert_eq!(p("http://p.example", false), Some(("p.example".into(), 80)));
        assert_eq!(p("", false), None);
        assert_eq!(p("[::1]:3128", false), Some(("::1".into(), 3128)));
    }

    #[test]
    fn an_entry_that_cannot_be_used_is_said_and_never_read_as_no_proxy() {
        let https = Url::parse("https://files.example.com/x").unwrap();
        let var =
            |name: &'static str, value: &'static str| move |n: &str| (n == name).then(|| value.to_string());
        let kinds = [
            ("ALL_PROXY", "socks5://127.0.0.1:9050", "SOCKS", "the ALL_PROXY setting"),
            ("https_proxy", "https://p:8443", "HTTPS", "the HTTPS_PROXY setting"),
            ("HTTPS_PROXY", "ftp://p:21", "ftp://", "the HTTPS_PROXY setting"),
            ("HTTPS_PROXY", "http://", "unreadable", "the HTTPS_PROXY setting"),
        ];
        for (name, value, kind, place) in kinds {
            let Choice::Unusable(u) = from_environment(&https, var(name, value)) else {
                panic!("{name}={value} was not called unusable");
            };
            assert_eq!((u.kind.as_str(), u.found_in.as_str()), (kind, place), "{name}={value}");
            let said = u.sentence();
            assert!(said.contains(kind) && said.contains(place), "{said}");
        }
        // The same entry on the NO_PROXY list is still not sent anywhere.
        let both = |n: &str| match n {
            "ALL_PROXY" => Some("socks5://h:1".to_string()),
            "NO_PROXY" => Some("files.example.com".to_string()),
            _ => None,
        };
        assert_eq!(from_environment(&https, both), Choice::Direct);
        // A list with a usable entry beside a SOCKS one uses the usable one.
        assert_eq!(from_list("socks=s:1080;http=a:3", false).target().map(|t| t.port), Some(3));
        assert!(matches!(from_list("socks=s:1080", false), Choice::Unusable(u) if u.kind == "SOCKS"));
        assert!(matches!(from_list("socks5://s:1080", true), Choice::Unusable(_)));
        assert!(matches!(from_list("https://p:1", true), Choice::Unusable(u) if u.kind == "HTTPS"));
    }

    #[test]
    fn logins_in_a_proxy_address_become_the_header_and_nothing_else() {
        let t = ProxyTarget::parse("http://me:p%40ss@proxy:3128").unwrap();
        assert_eq!((t.host.as_str(), t.port), ("proxy", 3128));
        assert_eq!(t.auth.as_deref(), Some("Basic bWU6cEBzcw=="));
        assert!(ProxyTarget::parse("socks5://p:1080").is_none());
        assert!(ProxyTarget::parse("https://p:443").is_none());
    }

    #[test]
    fn bypass_lists() {
        let l = strs(&[
            "<local>",
            "*.corp.example",
            ".lab.test",
            "intranet.example",
            "10.*",
            "192.168.0.0/16",
            "172.16.0.0/12",
        ]);
        for yes in [
            "printer",
            "a.corp.example",
            "x.lab.test",
            "lab.test",
            "intranet.example",
            "www.intranet.example",
            "10.1.2.3",
            "192.168.9.9",
            "172.20.0.1",
        ] {
            assert!(bypassed(yes, &l), "{yes}");
        }
        for no in ["example.com", "corp.example.org", "172.32.0.1", "11.0.0.1", "notlab.test"] {
            assert!(!bypassed(no, &l), "{no}");
        }
        assert!(bypassed("anything.example", &strs(&["*"])));
        assert!(!bypassed("anything.example", &[]));
    }

    #[test]
    fn environment_variables() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |n: &str| pairs.iter().find(|(k, _)| *k == n).map(|(_, v)| v.to_string())
        };
        let https = Url::parse("https://files.example.com/x").unwrap();
        let http = Url::parse("http://files.example.com/x").unwrap();
        let e = env(&[
            ("HTTPS_PROXY", "http://s:3128"),
            ("HTTP_PROXY", "http://p:8080"),
            ("NO_PROXY", "internal.example"),
        ]);
        assert_eq!(from_environment(&https, e).target().unwrap().port, 3128);
        assert_eq!(from_environment(&http, e).target().unwrap().port, 8080);
        assert_eq!(from_environment(&Url::parse("https://a.internal.example/").unwrap(), e), Choice::Direct);
        assert_eq!(from_environment(&https, env(&[("all_proxy", "q:1")])).target().unwrap().host, "q");
        assert_eq!(from_environment(&https, env(&[])), Choice::Direct);
    }

    #[test]
    fn answers_to_connect() {
        assert!(parse_connect_reply(b"HTTP/1.1 200 Connection established\r\n\r\n").is_ok());
        assert!(matches!(
            parse_connect_reply(b"HTTP/1.1 407 Proxy Authentication Required\r\n\r\n"),
            Err(Error::ProxyAuth)
        ));
        assert!(matches!(parse_connect_reply(b"HTTP/1.0 403 Forbidden\r\n\r\n"), Err(Error::Proxy(_))));
        for junk in [&b""[..], b"\r\n\r\n", b"SSH-2.0\r\n\r\n", b"HTTP/1.1 abc\r\n\r\n", b"\xff\xfe\r\n\r\n"]
        {
            assert!(parse_connect_reply(junk).is_err());
        }
    }
}
