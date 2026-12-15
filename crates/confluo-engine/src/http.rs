//! A deliberately small HTTP/1.1 client: one request at a time per connection,
//! every connection pinned to a network interface.
//!
//! HTTP/2 is not negotiated on purpose. It multiplexes all streams over a single
//! TCP connection, which defeats both per-interface routing and parallel TCP flows.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use bytes::Bytes;
use confluo_net::BindSpec;
use http_body_util::Empty;
use hyper::body::Incoming;
use hyper::client::conn::http1::SendRequest;
use hyper::header::{self, HeaderName, HeaderValue};
use hyper::{Request, Response};
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::ClientConfig;
use tokio_rustls::rustls::pki_types::ServerName;
use url::{Host, Url};

use crate::error::{Error, Result};

const MAX_REDIRECTS: usize = 10;

trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

/// Per-request settings shared by every connection of a download.
#[derive(Clone)]
pub struct RequestOptions {
    pub user_agent: String,
    /// Extra headers (Referer, Cookie, Authorization, ...).
    pub headers: Vec<(String, String)>,
    pub connect_timeout: Duration,
    /// Time allowed between sending a request and receiving response headers.
    pub header_timeout: Duration,
    /// The link the user gave. Cookies and credentials go only to that site, whatever
    /// address later requests are sent to. `None` means the URL of each call.
    pub secrets_for: Option<Url>,
    /// How HTTPS servers are verified; `None` is the system's trust (see [`crate::tls`]).
    pub tls: Option<Arc<ClientConfig>>,
    /// Which proxy a link goes through; `None` connects directly.
    pub proxy: Option<Arc<crate::proxy::Proxies>>,
    /// Never follow a redirect to another host or port (the lookups of proofs stay on the
    /// host the user's link names).
    pub confine: bool,
    /// Connections that do not use a post-quantum key exchange are refused, before anything
    /// is sent over them.
    pub post_quantum_only: bool,
    /// Where each connection records how it was encrypted.
    pub travel: Option<Arc<crate::proof::travel::Travel>>,
    /// Asks each network's own DNS servers when a connection is pinned to a network; `None` is
    /// the system resolver only.
    pub resolver: Option<Arc<crate::dns::Resolver>>,
    /// Use the Encrypted ClientHello keys of a server's HTTPS record, when the resolver finds them.
    pub ech: bool,
}

/// The headers and the link may hold the person's login: neither is written out in full.
impl std::fmt::Debug for RequestOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RequestOptions")
            .field("user_agent", &self.user_agent)
            .field("headers", &crate::link::headers_for_debug(&self.headers))
            .field("secrets_for", &self.secrets_for.as_ref().map(crate::link::redact))
            .field("proxy", &self.proxy)
            .field("confine", &self.confine)
            .field("post_quantum_only", &self.post_quantum_only)
            .finish_non_exhaustive()
    }
}

impl Default for RequestOptions {
    fn default() -> Self {
        Self {
            user_agent: concat!("Confluo/", env!("CARGO_PKG_VERSION")).to_string(),
            headers: Vec::new(),
            connect_timeout: Duration::from_secs(10),
            header_timeout: Duration::from_secs(20),
            secrets_for: None,
            tls: None,
            proxy: None,
            confine: false,
            post_quantum_only: false,
            travel: None,
            resolver: None,
            ech: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Origin {
    https: bool,
    host: String,
    port: u16,
}

impl Origin {
    fn of(url: &Url) -> Result<Self> {
        let https = match url.scheme() {
            "https" => true,
            "http" => false,
            other => return Err(Error::InvalidUrl(format!("unsupported scheme {other}"))),
        };
        let host = url.host_str().ok_or_else(|| Error::InvalidUrl("missing host".into()))?.to_string();
        let port = url.port_or_known_default().unwrap_or(if https { 443 } else { 80 });
        Ok(Self { https, host, port })
    }
}

impl Origin {
    /// Whether secrets given for `home` may be sent here: the same host on the same
    /// port (or its HTTPS port after an upgrade), and never from HTTPS down to HTTP.
    fn may_carry_secrets_of(&self, home: &Origin) -> bool {
        let same_port =
            self.port == home.port || (!home.https && self.https && home.port == 80 && self.port == 443);
        self.host.eq_ignore_ascii_case(&home.host) && same_port && (self.https || !home.https)
    }
}

/// True for this computer and for addresses of the local network.
pub fn is_local_ip(ip: IpAddr) -> bool {
    // Shared address space (100.64.0.0/10, carrier NAT and VPN overlays such as
    // Tailscale) and "this network" (0.0.0.0/8) reach machines nearby too.
    let local_v4 = |ip: std::net::Ipv4Addr| {
        let [a, b, ..] = ip.octets();
        ip.is_loopback() || ip.is_private() || ip.is_link_local() || a == 0 || (a == 100 && b & 0xc0 == 64)
    };
    match ip {
        IpAddr::V4(ip) => local_v4(ip),
        IpAddr::V6(ip) => {
            ip.to_ipv4_mapped().is_some_and(local_v4)
                || ip.is_loopback()
                || ip.is_unspecified()
                || (ip.segments()[0] & 0xfe00) == 0xfc00
                || (ip.segments()[0] & 0xffc0) == 0xfe80
        }
    }
}

/// True for this computer and private or link-local addresses written as such.
/// (A public name that resolves to a private address is not caught here.)
pub fn is_local(url: &Url) -> bool {
    match url.host() {
        Some(url::Host::Ipv4(ip)) => is_local_ip(IpAddr::V4(ip)),
        Some(url::Host::Ipv6(ip)) => is_local_ip(IpAddr::V6(ip)),
        Some(url::Host::Domain(d)) => is_local_name(d),
        None => false,
    }
}

/// Names that mean this computer or one nearby: `localhost`, a single label (`nas`,
/// `router`), and the endings people use at home and at work.
pub fn is_local_name(name: &str) -> bool {
    let d = name.trim_end_matches('.').to_ascii_lowercase();
    !d.contains('.')
        || [
            ".localhost",
            ".local",
            ".lan",
            ".home.arpa",
            ".internal",
            ".localdomain",
            ".intranet",
            ".home",
            ".corp",
        ]
        .iter()
        .any(|end| d.ends_with(end))
}

/// This computer itself, or an address that only means something on its own link. No
/// proxy, whatever the settings say, can be meant for these.
pub fn is_this_machine(url: &Url) -> bool {
    let own = |ip: IpAddr| match ip {
        IpAddr::V4(ip) => ip.is_loopback() || ip.is_link_local(),
        IpAddr::V6(ip) => {
            ip.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback() || v4.is_link_local())
                || ip.is_loopback()
                || (ip.segments()[0] & 0xffc0) == 0xfe80
        }
    };
    match url.host() {
        Some(url::Host::Ipv4(ip)) => own(IpAddr::V4(ip)),
        Some(url::Host::Ipv6(ip)) => own(IpAddr::V6(ip)),
        Some(url::Host::Domain(d)) => {
            let d = d.trim_end_matches('.').to_ascii_lowercase();
            d == "localhost" || d.ends_with(".localhost")
        }
        None => false,
    }
}

/// Resolves a host name (or address) with the system resolver.
pub async fn resolve_host(host: &str, port: u16) -> Result<Vec<SocketAddr>> {
    if let Ok(ip) = host.trim_matches(['[', ']']).parse::<IpAddr>() {
        return Ok(vec![SocketAddr::new(ip, port)]);
    }
    let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host, port)).await?.collect();
    if addrs.is_empty() {
        return Err(Error::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("no address for {host}"),
        )));
    }
    Ok(addrs)
}

/// Resolves a URL's host with the system resolver.
pub async fn resolve(url: &Url) -> Result<Vec<SocketAddr>> {
    let port = url.port_or_known_default().unwrap_or(80);
    match url.host() {
        Some(Host::Ipv4(ip)) => Ok(vec![SocketAddr::new(IpAddr::V4(ip), port)]),
        Some(Host::Ipv6(ip)) => Ok(vec![SocketAddr::new(IpAddr::V6(ip), port)]),
        Some(Host::Domain(name)) => {
            let addrs: Vec<SocketAddr> = tokio::net::lookup_host((name, port)).await?.collect();
            if addrs.is_empty() {
                return Err(Error::Io(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!("no address for {name}"),
                )));
            }
            Ok(addrs)
        }
        None => Err(Error::InvalidUrl("missing host".into())),
    }
}

/// One keep-alive connection to one origin.
pub struct Conn {
    origin: Origin,
    sender: SendRequest<Empty<Bytes>>,
    task: tokio::task::JoinHandle<()>,
    /// Requests already sent on this connection.
    used: u32,
    pub remote: SocketAddr,
    /// Who vouches for this connection when it is not a public authority.
    pub read_by: Option<String>,
    /// The name of the server went to it inside an encrypted hello (ECH), not in the clear.
    pub ech: bool,
    /// Set when plain `http` goes through a proxy: requests then name the whole address
    /// and carry the proxy's login. (A tunnelled `https` connection needs neither.)
    plain_via: Option<crate::proxy::ProxyTarget>,
    /// Set when `https` goes through a `CONNECT` tunnel.
    tunnelled: bool,
    /// How this connection is encrypted, read from its handshake.
    how: crate::proof::travel::Handshake,
    /// Whether it has been counted as one that brought bytes of the file.
    counted: bool,
}

impl Drop for Conn {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Conn {
    /// Opens a connection (TCP and, for https, TLS) without sending a request.
    pub async fn open(bind: Option<&BindSpec>, url: &Url, opts: &RequestOptions) -> Result<Self> {
        let origin = Origin::of(url)?;
        let proxy = match &opts.proxy {
            Some(p) => p.for_url(url).await?,
            None => None,
        };
        // An Encrypted ClientHello configuration for this server, from its HTTPS record: only
        // ever found by the per-network resolver, never behind a proxy.
        let mut ech_list: Option<Vec<u8>> = None;
        let (mut tcp, remote) = match &proxy {
            Some(p) => {
                // The way to the proxy is pinned to the route's interface like any other,
                // except a proxy on this computer, which no interface leads to.
                let addrs = resolve_host(&p.host, p.port).await?;
                let local = addrs.iter().all(|a| a.ip().is_loopback());
                let bind = if local { None } else { bind };
                confluo_net::connect_any(bind, &addrs, opts.connect_timeout).await?
            }
            None => {
                let addrs = match (&opts.resolver, url.host()) {
                    (Some(r), Some(Host::Domain(name))) => {
                        let port = url.port_or_known_default().unwrap_or(80);
                        let want_ech = origin.https && opts.tls.is_none() && opts.ech;
                        let got = r.resolve(bind, name, port, is_local(url), want_ech).await?;
                        ech_list = got.ech;
                        got.addrs
                    }
                    _ => resolve(url).await?,
                };
                confluo_net::connect_any(bind, &addrs, opts.connect_timeout).await?
            }
        };
        let mut plain_via = None;
        let tunnelled = proxy.is_some() && origin.https;
        if let Some(p) = &proxy {
            if origin.https {
                crate::proxy::connect_tunnel(
                    &mut tcp,
                    origin.host.trim_matches(['[', ']']),
                    origin.port,
                    p.auth.as_deref(),
                    opts.connect_timeout,
                )
                .await?;
            } else {
                plain_via = Some(p.clone());
            }
        }
        let mut ech_hidden = false;
        let mut read_by = None;
        let mut how = crate::proof::travel::Handshake::Plain;
        if !origin.https && opts.post_quantum_only {
            return Err(Error::NotPostQuantum("this link is not encrypted".into()));
        }
        let io: Box<dyn Io> = if origin.https {
            let name = ServerName::try_from(origin.host.trim_matches(['[', ']']).to_string())
                .map_err(|e| Error::Tls(e.to_string()))?;
            // With the server's own ECH keys the name goes inside the encrypted hello. If that
            // handshake fails for any reason, the connection is made again as usual: ECH never makes
            // a download fail that works without it.
            let private = ech_list
                .as_deref()
                .and_then(crate::tls::client_config_with_ech)
                .filter(|_| opts.tls.is_none());
            let mut tcp = Some(tcp);
            let mut hidden = false;
            let mut stream = None;
            if let Some(cfg) = private {
                let first = tcp.take().expect("connected");
                match tokio::time::timeout(
                    opts.connect_timeout,
                    TlsConnector::from(cfg).connect(name.clone(), first),
                )
                .await
                {
                    Ok(Ok(s)) => {
                        hidden = matches!(
                            s.get_ref().1.ech_status(),
                            tokio_rustls::rustls::client::EchStatus::Accepted
                        );
                        stream = Some(s);
                    }
                    _ => tcp = Some(confluo_net::connect_any(bind, &[remote], opts.connect_timeout).await?.0),
                }
            }
            let stream = match stream {
                Some(s) => s,
                None => {
                    let tls = TlsConnector::from(opts.tls.clone().unwrap_or_else(crate::tls::default_config));
                    tokio::time::timeout(
                        opts.connect_timeout,
                        tls.connect(name, tcp.take().expect("connected")),
                    )
                    .await
                    .map_err(|_| Error::Timeout("TLS handshake"))?
                    .map_err(|e| Error::Tls(e.to_string()))?
                }
            };
            ech_hidden = hidden;
            if let Some(chain) = stream.get_ref().1.peer_certificates() {
                read_by = crate::tls::read_by(chain);
            }
            let group = stream
                .get_ref()
                .1
                .negotiated_key_exchange_group()
                .map(|g| crate::proof::travel::Group::of(g.name()));
            if opts.post_quantum_only && !group.as_ref().is_some_and(|g| g.post_quantum) {
                // Nothing has been sent yet but the server's name; the connection ends here.
                let named = group.map_or_else(|| "an unknown key exchange".to_string(), |g| g.name);
                return Err(Error::NotPostQuantum(format!("{} chose {named}", origin.host)));
            }
            how = crate::proof::travel::Handshake::Tls(group);
            Box::new(stream)
        } else {
            Box::new(tcp)
        };
        let (sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(io)).await?;
        let task = tokio::spawn(async move {
            let _ = conn.await;
        });
        Ok(Self {
            origin,
            sender,
            task,
            used: 0,
            remote,
            read_by,
            ech: ech_hidden,
            plain_via,
            tunnelled,
            how,
            counted: false,
        })
    }

    /// Counts this connection, once, as one that brought bytes of the file. Probes and
    /// lookups never call this, so they are not in the tally under a file.
    pub fn brought_bytes(&mut self, travel: &crate::proof::travel::Travel) {
        if !self.counted {
            self.counted = true;
            travel.record(&self.how);
        }
    }

    /// Whether this connection reaches its origin through a proxy.
    fn proxied(&self) -> bool {
        self.plain_via.is_some() || self.tunnelled
    }

    fn alive(&self) -> bool {
        !self.sender.is_closed() && !self.task.is_finished()
    }
}

/// What to ask for.
#[derive(Debug, Clone, Default)]
pub struct Ask<'a> {
    /// `(first byte, last byte inclusive)`; `None` end means "to the end".
    pub range: Option<(u64, Option<u64>)>,
    /// Validator for `If-Range` (a strong ETag or a Last-Modified date).
    pub if_range: Option<&'a str>,
}

fn build(
    url: &Url,
    opts: &RequestOptions,
    ask: &Ask<'_>,
    send_secrets: bool,
    plain_via: Option<&crate::proxy::ProxyTarget>,
) -> Result<Request<Empty<Bytes>>> {
    let origin = Origin::of(url)?;
    let mut target = url.path().to_string();
    if let Some(q) = url.query() {
        target.push('?');
        target.push_str(q);
    }
    let default_port = if origin.https { 443 } else { 80 };
    let host = if origin.port == default_port {
        origin.host.clone()
    } else {
        format!("{}:{}", origin.host, origin.port)
    };
    let bad = |what: &str| Error::InvalidUrl(format!("bad {what}"));
    // A proxy is asked for the whole address; a server only for the path.
    let target = if plain_via.is_some() {
        let mut whole = url.clone();
        let _ = whole.set_username("");
        let _ = whole.set_password(None);
        whole.set_fragment(None);
        whole.to_string()
    } else {
        target
    };
    let mut req = Request::builder().method("GET").uri(target).body(Empty::new()).map_err(|_| bad("path"))?;
    let h = req.headers_mut();
    if let Some(auth) = plain_via.and_then(|p| p.auth.as_deref())
        && let Ok(v) = HeaderValue::from_str(auth)
    {
        h.insert(header::PROXY_AUTHORIZATION, v);
    }
    h.insert(header::HOST, HeaderValue::from_str(&host).map_err(|_| bad("host"))?);
    h.insert(header::ACCEPT, HeaderValue::from_static("*/*"));
    // Byte offsets only mean something on the unencoded representation.
    h.insert(header::ACCEPT_ENCODING, HeaderValue::from_static("identity"));
    if let Ok(v) = HeaderValue::from_str(&opts.user_agent) {
        h.insert(header::USER_AGENT, v);
    }
    if !url.username().is_empty() && send_secrets {
        let raw = format!("{}:{}", url.username(), url.password().unwrap_or(""));
        let v = format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(raw));
        if let Ok(v) = HeaderValue::from_str(&v) {
            h.insert(header::AUTHORIZATION, v);
        }
    }
    for (name, value) in &opts.headers {
        let Ok(name) = HeaderName::from_bytes(name.as_bytes()) else { continue };
        let secret =
            name == header::COOKIE || name == header::AUTHORIZATION || name == header::PROXY_AUTHORIZATION;
        if name == header::HOST
            || name == header::RANGE
            || name == header::ACCEPT_ENCODING
            || (secret && !send_secrets)
            // The proxy's login is ours to give; a header of that name from outside never replaces it.
            || (plain_via.is_some() && name == header::PROXY_AUTHORIZATION)
        {
            continue;
        }
        if let Ok(v) = HeaderValue::from_str(value) {
            h.insert(name, v);
        }
    }
    if let Some((start, end)) = ask.range {
        let v = match end {
            Some(end) => format!("bytes={start}-{end}"),
            None => format!("bytes={start}-"),
        };
        h.insert(header::RANGE, HeaderValue::from_str(&v).map_err(|_| bad("range"))?);
        if let Some(v) = ask.if_range.and_then(|v| HeaderValue::from_str(v).ok()) {
            h.insert(header::IF_RANGE, v);
        }
    }
    Ok(req)
}

/// A response plus the URL that finally produced it.
pub struct Fetched {
    pub url: Url,
    pub response: Response<Incoming>,
}

/// Sends a GET, following redirects. `slot` holds the connection to reuse and is
/// left holding the connection the response body is arriving on.
///
/// Cookies and credentials are only sent to the host they were given for.
pub async fn get(
    slot: &mut Option<Conn>,
    bind: Option<&BindSpec>,
    url: &Url,
    opts: &RequestOptions,
    ask: &Ask<'_>,
) -> Result<Fetched> {
    let home = Origin::of(opts.secrets_for.as_ref().unwrap_or(url))?;
    // Each address answers for itself: a first link inside the network does not let a
    // public mirror beside it send the download inside.
    let mut started_local = is_local(url);
    let mut redirected = false;
    let mut url = url.clone();
    for _ in 0..=MAX_REDIRECTS {
        let origin = Origin::of(&url)?;
        let send_secrets = origin.may_carry_secrets_of(&home);
        let mut attempt = 0;
        let response = loop {
            attempt += 1;
            let reused = match slot {
                Some(c) if c.origin == origin && c.alive() => c.used > 0,
                _ => {
                    *slot = Some(Conn::open(bind, &url, opts).await?);
                    false
                }
            };
            let conn = slot.as_mut().expect("connection just ensured");
            // Whether an address is local is judged by where the connection really
            // went, not by a name lookup a hostile name server could answer
            // differently from one moment to the next. A link that itself reaches a
            // machine nearby (`nas`, `printer.lan`) may be redirected within the
            // local network; a public site must not point the downloader there.
            // Through a proxy the connection says where the proxy is, not where the file is.
            let went_local = !conn.proxied() && is_local_ip(conn.remote.ip());
            if !redirected {
                started_local |= went_local;
            } else if !started_local && went_local {
                *slot = None;
                return Err(Error::Protocol("refused a redirect to a local address".into()));
            }
            let req = build(&url, opts, ask, send_secrets, conn.plain_via.as_ref())?;
            let sent = tokio::time::timeout(opts.header_timeout, async {
                conn.sender.ready().await?;
                conn.sender.send_request(req).await
            })
            .await;
            match sent {
                Ok(Ok(r)) => {
                    conn.used += 1;
                    break r;
                }
                // A kept-alive connection the server closed while idle: retry once on a fresh one.
                Ok(Err(_)) if reused && attempt == 1 => *slot = None,
                Ok(Err(e)) => {
                    *slot = None;
                    return Err(e.into());
                }
                Err(_) => {
                    *slot = None;
                    return Err(Error::Timeout("response headers"));
                }
            }
        };
        if response.status().is_redirection()
            && let Some(loc) = response.headers().get(header::LOCATION).map(text_of)
        {
            let next = url.join(&loc).map_err(|e| Error::InvalidUrl(e.to_string()))?;
            // Judged by the address itself, so it holds through a proxy too, where the
            // connection shows the proxy and not the server. A public name is not looked
            // up here: behind a proxy this PC often cannot resolve it, or gets a wrong
            // answer, and the question alone would tell the local network about it.
            if !started_local && is_local(&next) {
                return Err(Error::Protocol("refused a redirect to a local address".into()));
            }
            if opts.confine
                && (next.host_str() != url.host_str()
                    || next.port_or_known_default() != url.port_or_known_default())
            {
                *slot = None;
                return Err(Error::Protocol("a lookup is not followed to another host".into()));
            }
            redirected = true;
            // The redirect body is not read, so this connection cannot be reused.
            *slot = None;
            url = next;
            continue;
        }
        return Ok(Fetched { url, response });
    }
    Err(Error::TooManyRedirects)
}

/// A header value as text. Servers do send raw UTF-8 (file names, redirect targets)
/// although only ASCII is allowed; anything that is not UTF-8 is read as Latin-1,
/// which is what the old rules said such bytes were.
pub fn text_of(v: &HeaderValue) -> String {
    match std::str::from_utf8(v.as_bytes()) {
        Ok(s) => s.to_string(),
        Err(_) => v.as_bytes().iter().map(|&b| char::from(b)).collect(),
    }
}

pub fn header_text(resp: &Response<Incoming>, name: &str) -> Option<String> {
    resp.headers().get(name).map(text_of)
}

/// The longest a server's `Retry-After` is obeyed.
const MAX_RETRY_AFTER: u64 = 120;

/// `Retry-After` as seconds or as an HTTP date, measured from `now` (seconds since 1970).
pub fn parse_retry_after(v: &str, now: u64) -> Option<Duration> {
    let v = v.trim();
    let secs = match v.parse::<u64>() {
        Ok(s) => s,
        Err(_) => http_date(v)?.saturating_sub(now),
    };
    Some(Duration::from_secs(secs.min(MAX_RETRY_AFTER)))
}

/// Seconds since 1970 of an HTTP date such as `Sun, 06 Nov 1994 08:49:37 GMT`
/// (the only form servers are allowed to send now) or the older `Sunday, 06-Nov-94 08:49:37 GMT`.
pub fn http_date(v: &str) -> Option<u64> {
    const MONTHS: [&str; 12] =
        ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    let (_, rest) = v.split_once(',')?;
    let mut it = rest.split([' ', '-']).filter(|p| !p.is_empty());
    let d: u64 = it.next()?.parse().ok()?;
    let name = it.next()?;
    let m = MONTHS.iter().position(|m| name.get(..3).is_some_and(|x| x.eq_ignore_ascii_case(m)))? as u64 + 1;
    let mut y: u64 = it.next()?.parse().ok()?;
    if y < 100 {
        y += if y < 70 { 2000 } else { 1900 };
    }
    let mut hms = it.next()?.split(':');
    let mut field = || -> Option<u64> { hms.next()?.parse().ok() };
    let (h, mi, s) = (field()?, field()?, field()?);
    if !(1..=31).contains(&d)
        || h > 23
        || mi > 59
        || s > 60
        || it.next()? != "GMT"
        || !(1970..=9999).contains(&y)
    {
        return None;
    }
    // Days from the civil date (proleptic Gregorian), counted from 1970-01-01.
    let (yy, mm) = if m <= 2 { (y - 1, m + 9) } else { (y, m - 3) };
    let (era, yoe) = (yy / 400, yy % 400);
    let doy = (153 * mm + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = (era * 146_097 + doe).checked_sub(719_468)?;
    Some(days * 86_400 + h * 3600 + mi * 60 + s)
}

/// Parses `Retry-After`, given in seconds or as a date.
pub fn retry_after(resp: &Response<Incoming>) -> Option<Duration> {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    parse_retry_after(resp.headers().get(header::RETRY_AFTER)?.to_str().ok()?, now)
}

/// Turns a non-success status into an error.
pub fn check_status(resp: &Response<Incoming>) -> Result<()> {
    let code = resp.status().as_u16();
    if (200..300).contains(&code) {
        Ok(())
    } else if code == 407 {
        // Only a proxy asks for this login.
        Err(Error::ProxyAuth)
    } else {
        Err(Error::Status { code, retry_after: retry_after(resp) })
    }
}

/// `Content-Range: bytes a-b/total` as `(a, b, total)`; total is `None` for `*`.
pub fn content_range(resp: &Response<Incoming>) -> Option<(u64, u64, Option<u64>)> {
    parse_content_range(resp.headers().get(header::CONTENT_RANGE)?.to_str().ok()?)
}

/// The text form of [`content_range`].
pub fn parse_content_range(v: &str) -> Option<(u64, u64, Option<u64>)> {
    let rest = v.trim().strip_prefix("bytes")?.trim_start_matches([' ', '=']);
    let (span, total) = rest.split_once('/')?;
    let (a, b) = span.trim().split_once('-')?;
    Some((a.trim().parse().ok()?, b.trim().parse().ok()?, total.trim().parse().ok()))
}

pub fn content_length(resp: &Response<Incoming>) -> Option<u64> {
    resp.headers().get(header::CONTENT_LENGTH)?.to_str().ok()?.trim().parse().ok()
}

pub fn header_str<'a>(resp: &'a Response<Incoming>, name: &str) -> Option<&'a str> {
    resp.headers().get(name)?.to_str().ok()
}

#[cfg(test)]
mod header_tests {
    use super::*;

    #[test]
    fn retry_after_in_seconds_or_as_a_date() {
        assert_eq!(parse_retry_after("7", 0), Some(Duration::from_secs(7)));
        assert_eq!(parse_retry_after("100000", 0), Some(Duration::from_secs(120)));
        // 1994-11-06 08:49:37 UTC is 784111777.
        assert_eq!(http_date("Sun, 06 Nov 1994 08:49:37 GMT"), Some(784_111_777));
        assert_eq!(http_date("Sunday, 06-Nov-94 08:49:37 GMT"), Some(784_111_777));
        // A year no calendar has is not a date, and must not overflow the sum.
        assert_eq!(http_date("0,2 sep-21011102122121-6:9:0-GMT"), None);
        assert_eq!(http_date("Fri, 31 Dec 9999 23:59:59 GMT"), Some(253_402_300_799));
        assert_eq!(
            parse_retry_after("Sun, 06 Nov 1994 08:49:37 GMT", 784_111_767),
            Some(Duration::from_secs(10))
        );
        // A date in the past means "now", not a huge wait from wrapping.
        assert_eq!(parse_retry_after("Sun, 06 Nov 1994 08:49:37 GMT", 900_000_000), Some(Duration::ZERO));
        for bad in [
            "",
            "soon",
            "Sun, 32 Nov 1994 08:49:37 GMT",
            "Sun, 06 Foo 1994 08:49:37 GMT",
            "Sun, 06 Nov 1994 08:49:37 PST",
            "-5",
        ] {
            assert_eq!(parse_retry_after(bad, 0), None, "{bad}");
        }
    }

    #[test]
    fn header_bytes_that_are_not_ascii_are_kept() {
        let utf8 =
            HeaderValue::from_bytes("attachment; filename=\"r\u{e9}sum\u{e9}.pdf\"".as_bytes()).unwrap();
        assert_eq!(text_of(&utf8), "attachment; filename=\"r\u{e9}sum\u{e9}.pdf\"");
        let latin1 = HeaderValue::from_bytes(b"/caf\xe9").unwrap();
        assert_eq!(text_of(&latin1), "/caf\u{e9}");
    }
}

#[cfg(test)]
mod secret_tests {
    use super::*;

    fn origin(u: &str) -> Origin {
        Origin::of(&Url::parse(u).unwrap()).unwrap()
    }

    #[test]
    fn secrets_stay_with_the_site_they_were_given_for() {
        let home = origin("https://files.example.com/a");
        assert!(origin("https://files.example.com/b?x=1").may_carry_secrets_of(&home));
        assert!(origin("https://FILES.example.com/b").may_carry_secrets_of(&home));
        // Another site, the same site without TLS, another port on the same host.
        assert!(!origin("https://cdn.example.net/a").may_carry_secrets_of(&home));
        assert!(!origin("http://files.example.com/a").may_carry_secrets_of(&home));
        assert!(!origin("https://files.example.com:8443/a").may_carry_secrets_of(&home));
        // An upgrade from plain HTTP to HTTPS on the same host keeps them.
        let plain = origin("http://files.example.com/a");
        assert!(origin("https://files.example.com/a").may_carry_secrets_of(&plain));
        assert!(!origin("https://files.example.com:8443/a").may_carry_secrets_of(&plain));
    }

    #[test]
    fn local_addresses_are_recognised() {
        for u in [
            "http://127.0.0.1/x",
            "http://localhost:8080/x",
            "http://printer.localhost/x",
            "http://192.168.1.1/x",
            "http://10.0.0.7/x",
            "http://172.16.4.4/x",
            "http://169.254.169.254/latest/meta-data",
            "http://[::1]/x",
            "http://[fd00::1]/x",
            "http://[fe80::1]/x",
            "http://[::ffff:127.0.0.1]/x",
            "http://[::ffff:192.168.0.1]/x",
            "http://100.64.0.1/x",
            "http://100.127.255.254/x",
            "http://0.1.2.3/x",
        ] {
            assert!(is_local(&Url::parse(u).unwrap()), "{u}");
        }
        for u in
            ["https://example.com/x", "http://8.8.8.8/x", "http://172.32.0.1/x", "http://[2001:db8::1]/x"]
        {
            assert!(!is_local(&Url::parse(u).unwrap()), "{u}");
        }
    }
}
