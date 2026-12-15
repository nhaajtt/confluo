//! One download from start to finish: probe, plan, fetch over every network, recover, verify.

use std::collections::HashMap;
use std::hash::{BuildHasher, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use bytes::BytesMut;
use confluo_net::BindSpec;
use http_body_util::BodyExt;
use hyper::StatusCode;
use serde::Serialize;
use tokio::sync::watch;
use tokio::task::{AbortHandle, Id, JoinSet};
use url::Url;

use crate::disk::{self, DiskWriter};
use crate::error::{Error, Result};
use crate::hash::{self, Algorithm, Checksum};
use crate::http::{self, Ask, Conn, RequestOptions};
use crate::journal::{self, Journal};
use crate::limit::{Limiter, RateMeter};
use crate::name;
use crate::probe::{Head, Probe, probe, probe_stream};
use crate::ranges::RangeSet;
use crate::sched::{Lease, SchedConfig, Scheduler};
use crate::tuner::Tuner;

mod paths;
mod samples;
mod types;

use paths::*;
use samples::*;
pub use types::*;

/// Whether the wall clock moved so far past one tick that the machine was probably
/// suspended (or the clock was set forward). A clock set backwards, or a small step,
/// is nothing. Either way only the connections are renewed; no data is touched.
fn suspended(last: SystemTime, now: SystemTime, tick: Duration) -> bool {
    now.duration_since(last).is_ok_and(|d| d > tick + Duration::from_secs(5))
}

/// Stand-in end offset while the size of a file is not known.
const UNKNOWN_END: u64 = u64::MAX / 4;
const SAMPLE_LEN: u64 = 4096;
/// Failed requests in a row after which a link counts as down and a spare may take over.
const SPARE_AFTER_FAILURES: u32 = 3;
/// A spare with nothing to judge the whole file by takes over without asking only while less than
/// this is done: starting again costs little. With more, the person decides.
const SPARE_RESTART_BELOW: u64 = 64 << 20;
const ETAG_UNKNOWN: u8 = 0;
const ETAG_TRUSTED: u8 = 1;
const ETAG_IGNORED: u8 = 2;
/// How long a connection with nothing to do stays open waiting for work.
const PARK_FOR: Duration = Duration::from_secs(4);

struct Source {
    requested: Url,
    current: Mutex<Url>,
    etag: Option<String>,
    last_modified: Option<String>,
    active: AtomicUsize,
    dead: AtomicBool,
    /// A link that only looks like the same file: used when the others fail, never
    /// alongside them (see [`Sameness`]).
    reserve: bool,
    /// Requests in a row that failed on this link.
    fail_streak: AtomicU32,
    /// Counts link refreshes, so a failure can tell whether it used the old link.
    generation: AtomicU64,
    /// Whether the ETag may be compared across ranges: `ETAG_UNKNOWN` until two
    /// different ranges have been seen, then trusted or ignored for good.
    etag_state: AtomicU8,
}

impl Source {
    fn new(requested: Url, p: &Probe, reserve: bool) -> Self {
        Self {
            requested,
            current: Mutex::new(p.url.clone()),
            etag: p.etag.clone(),
            last_modified: p.last_modified.clone(),
            active: AtomicUsize::new(0),
            dead: AtomicBool::new(false),
            reserve,
            fail_streak: AtomicU32::new(0),
            generation: AtomicU64::new(0),
            etag_state: AtomicU8::new(if p.etag_checked { ETAG_TRUSTED } else { ETAG_UNKNOWN }),
        }
    }

    /// The validator for `If-Range`: the ETag once it is known to name the file, else the date.
    fn validator(&self) -> Option<&str> {
        let etag = self.etag.as_deref().filter(|_| self.etag_state.load(Ordering::Acquire) == ETAG_TRUSTED);
        etag.or(self.last_modified.as_deref())
    }
}

struct RouteShared {
    route: Route,
    bytes: AtomicU64,
    active: AtomicUsize,
    target: AtomicUsize,
}

struct Ctx {
    cfg: Config,
    opts: RequestOptions,
    sched: Mutex<Scheduler>,
    writer: DiskWriter,
    sources: Vec<Source>,
    size: Option<u64>,
    /// Size learned at end of stream when the server did not announce one.
    final_size: AtomicU64,
    /// Shortest time a request took to be answered, in microseconds.
    first_byte_micros: AtomicU64,
    /// The server cannot serve ranges: one connection, from byte 0.
    whole: bool,
    /// The connection the probe used, still open, for whichever worker starts first on that route.
    spare: Mutex<Vec<(Option<BindSpec>, Conn)>>,
    /// The authority behind a connection that is not a public one, once seen.
    read_by: Mutex<Option<String>>,
    /// Which link wrote which stretch of the file (for repair by piece).
    provenance: Mutex<crate::proof::repair::Provenance>,
    /// The file is not a web page, so a web page in its place is a sign-in page of a network.
    guard_sign_in: bool,
}

/// Keeps the per-route and per-source connection counts right however a worker ends.
struct ActiveGuard {
    ctx: Arc<Ctx>,
    route: Arc<RouteShared>,
    source: usize,
}

impl ActiveGuard {
    fn new(ctx: Arc<Ctx>, route: Arc<RouteShared>, source: usize) -> Self {
        route.active.fetch_add(1, Ordering::AcqRel);
        ctx.sources[source].active.fetch_add(1, Ordering::AcqRel);
        Self { ctx, route, source }
    }
}

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        self.route.active.fetch_sub(1, Ordering::AcqRel);
        self.ctx.sources[self.source].active.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Returns a lease to the scheduler however the fetch ends (including task abort).
struct LeaseGuard<'a> {
    ctx: &'a Ctx,
    id: u64,
}

impl Drop for LeaseGuard<'_> {
    fn drop(&mut self) {
        // Runs during unwinding too: a second panic here would abort the process.
        self.ctx.sched.lock().unwrap_or_else(std::sync::PoisonError::into_inner).release(self.id);
    }
}

enum Exit {
    /// Nothing left to fetch.
    NoWork,
    /// The route has more connections than it should.
    Surplus,
    Failed {
        source: usize,
        /// The link generation the failed request used.
        generation: u64,
        error: Error,
    },
}

/// One connection: take a lease, fetch it, repeat. `first` is a lease whose
/// response is already arriving (the request the probe made).
async fn worker(guard: ActiveGuard, mut first: Option<(Lease, Head)>) -> Exit {
    let ctx = guard.ctx.clone();
    let route = guard.route.clone();
    let source = guard.source;
    let mut conn: Option<Conn> = if first.is_some() {
        None
    } else {
        let mut spare = ctx.spare.lock().unwrap();
        let found = spare.iter().position(|(bind, _)| *bind == route.route.bind);
        found.map(|i| spare.swap_remove(i).1)
    };
    let mut meter = RateMeter::new(Duration::from_millis(500), Instant::now());
    let mut idle_since: Option<Instant> = None;
    loop {
        let (lease, head) = if let Some((lease, head)) = first.take() {
            (lease, Some(head))
        } else {
            if route.active.load(Ordering::Acquire) > route.target.load(Ordering::Acquire) {
                return Exit::Surplus;
            }
            if ctx.sources[source].dead.load(Ordering::Acquire) {
                return Exit::NoWork;
            }
            let rate = meter.rate(Instant::now());
            let Some(lease) = ctx.sched.lock().unwrap().acquire(rate) else {
                // Nothing to do right now, but a lease may come back (a failed connection,
                // a slow one worth splitting). Wait with the connection still warm rather
                // than paying for a new handshake later.
                let since = *idle_since.get_or_insert_with(Instant::now);
                if conn.is_none() || since.elapsed() > PARK_FOR {
                    return Exit::NoWork;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            };
            (lease, None)
        };
        idle_since = None;
        let generation = ctx.sources[source].generation.load(Ordering::Acquire);
        let release = LeaseGuard { ctx: &ctx, id: lease.id };
        let result = fetch(&ctx, &route, source, &mut conn, &lease, &mut meter, head).await;
        if ctx.whole && result.is_err() {
            // No ranges: whatever arrived is useless, the next attempt starts at byte 0.
            let _ = ctx.writer.truncate().await;
            lease.pos.store(lease.start, Ordering::Release);
        }
        drop(release);
        match result {
            Ok(true) => ctx.sources[source].fail_streak.store(0, Ordering::Release),
            Ok(false) => {
                ctx.sources[source].fail_streak.store(0, Ordering::Release);
                conn = None;
            }
            Err(error) => {
                ctx.sources[source].fail_streak.fetch_add(1, Ordering::AcqRel);
                return Exit::Failed { source, generation, error };
            }
        }
    }
}

/// The link a new connection goes to: the least busy of those that are known to be the
/// file and are working; a spare only when none of those is.
fn pick_source(sources: &[Source]) -> usize {
    let alive = |s: &Source| !s.dead.load(Ordering::Acquire);
    let working = |s: &Source| alive(s) && s.fail_streak.load(Ordering::Acquire) < SPARE_AFTER_FAILURES;
    let best = |pred: &dyn Fn(&Source) -> bool| {
        sources
            .iter()
            .enumerate()
            .filter(|(_, s)| pred(s))
            .min_by_key(|(_, s)| s.active.load(Ordering::Acquire))
            .map(|(i, _)| i)
    };
    best(&|s| working(s) && !s.reserve)
        .or_else(|| best(&|s| working(s)))
        .or_else(|| best(&alive))
        .unwrap_or(0)
}

/// The first link (or a mirror proven to be the same file), when only a spare would be picked.
fn pick_first_link(sources: &[Source]) -> usize {
    sources
        .iter()
        .enumerate()
        .filter(|(_, s)| !s.reserve)
        .min_by_key(|(_, s)| (s.dead.load(Ordering::Acquire), s.active.load(Ordering::Acquire)))
        .map_or(0, |(i, _)| i)
}

fn strong(v: Option<&str>) -> Option<&str> {
    v.map(str::trim).filter(|v| !v.starts_with("W/"))
}

/// Fetches one lease. Returns whether the connection can serve another request.
async fn fetch(
    ctx: &Ctx,
    route: &RouteShared,
    source: usize,
    conn: &mut Option<Conn>,
    lease: &Lease,
    meter: &mut RateMeter,
    head: Option<Head>,
) -> Result<bool> {
    let src = &ctx.sources[source];
    let url = src.current.lock().unwrap().clone();
    let start = lease.start;
    let want_end = lease.end();
    let ask = if ctx.whole {
        Ask::default()
    } else {
        Ask { range: Some((start, Some(want_end - 1))), if_range: src.validator() }
    };
    let from_probe = head.is_some();
    let resp = match head {
        // The probe asked for everything from byte 0 and its answer is still arriving.
        Some(head) => {
            *conn = Some(head.conn);
            head.response
        }
        None => {
            // Only a request on an open connection times the server alone.
            let reused = conn.is_some();
            let asked = Instant::now();
            let response = http::get(conn, route.route.bind.as_ref(), &url, &ctx.opts, &ask).await?.response;
            if reused {
                let micros = asked.elapsed().as_micros().min(u128::from(u64::MAX / 2)) as u64;
                ctx.first_byte_micros.fetch_min(micros, Ordering::Relaxed);
            }
            response
        }
    };
    if let Some(who) = conn.as_ref().and_then(|c| c.read_by.clone()) {
        ctx.read_by.lock().unwrap().get_or_insert(who);
    }
    if resp.status().as_u16() == 511
        || (ctx.guard_sign_in
            && http::header_str(&resp, "content-type")
                .is_some_and(|t| t.trim_start().to_ascii_lowercase().starts_with("text/html")))
    {
        return Err(Error::SignInNeeded);
    }
    http::check_status(&resp)?;
    let mut resp_end = UNKNOWN_END;
    if ctx.whole {
        if resp.status() != StatusCode::OK {
            return Err(Error::Protocol(format!("expected 200, got {}", resp.status())));
        }
        if let (Some(len), Some(size)) = (http::content_length(&resp), ctx.size)
            && len != size
        {
            return Err(Error::FileChanged);
        }
    } else {
        if resp.status() != StatusCode::PARTIAL_CONTENT {
            // With If-Range, a 200 means the validator no longer matches.
            return Err(if src.validator().is_some() {
                Error::FileChanged
            } else {
                Error::Protocol("server ignored the range request".into())
            });
        }
        let Some((a, b, total)) = http::content_range(&resp) else {
            return Err(Error::Protocol("206 without Content-Range".into()));
        };
        // A range reaching past the end of the file cannot be about this file (and
        // `b + 1` must not wrap).
        if a != start || b < a || ctx.size.is_some_and(|s| b >= s) || b == u64::MAX {
            return Err(Error::Protocol(format!("asked for byte {start}, server sent {a}-{b}")));
        }
        if let (Some(total), Some(size)) = (total, ctx.size)
            && total != size
        {
            return Err(Error::FileChanged);
        }
        if let (Some(ours), Some(theirs)) = (src.etag.as_deref(), strong(http::header_str(&resp, "etag")))
            && !from_probe
        {
            match src.etag_state.load(Ordering::Acquire) {
                ETAG_TRUSTED if ours != theirs => return Err(Error::FileChanged),
                // The first answer for a different range shows whether this ETag names
                // the file (comparable from now on) or the range (never comparable).
                ETAG_UNKNOWN => {
                    let verdict = if ours == theirs { ETAG_TRUSTED } else { ETAG_IGNORED };
                    src.etag_state.store(verdict, Ordering::Release);
                }
                _ => {}
            }
        }
        if let (Some(ours), Some(theirs)) =
            (src.last_modified.as_deref(), http::header_str(&resp, "last-modified"))
            && ours != theirs
        {
            return Err(Error::FileChanged);
        }
        resp_end = b + 1;
    }

    let mut body = resp.into_body();
    let chunk = ctx.cfg.write_chunk.max(16 * 1024);
    let mut buf = BytesMut::with_capacity(chunk + 64 * 1024);
    let mut buf_at = start;
    let mut received = start;
    let mut clean_eof = false;
    let mut flushed_at = Instant::now();

    // Hands the buffered bytes to the disk thread, never past the lease's current end
    // (it moves down when another connection takes over the tail).
    async fn flush(
        ctx: &Ctx,
        lease: &Lease,
        buf: &mut BytesMut,
        buf_at: &mut u64,
        rate: f64,
        source: usize,
    ) -> Result<()> {
        let mut data = buf.split().freeze();
        let keep = lease.end().saturating_sub(*buf_at).min(data.len() as u64) as usize;
        data.truncate(keep);
        if keep > 0 {
            ctx.writer.write(*buf_at, data).await.map_err(Error::Disk)?;
            let sender = crate::proof::label(&ctx.sources[source].current.lock().unwrap());
            ctx.provenance.lock().unwrap().note(*buf_at, keep as u64, &sender);
            *buf_at += keep as u64;
            lease.pos.store(*buf_at, Ordering::Release);
        }
        ctx.sched.lock().unwrap().set_rate(lease.id, rate);
        Ok(())
    }

    let streamed: Result<()> = async {
        loop {
            let limit = lease.end().min(resp_end);
            if received >= limit {
                // The response goes on past this lease. If the next bytes are still
                // unassigned, keep reading them from this response: no new request.
                if received < resp_end
                    && received == lease.end()
                    && ctx.sched.lock().unwrap().extend(lease.id)
                {
                    continue;
                }
                break;
            }
            let frame = match tokio::time::timeout(ctx.cfg.stall_timeout, body.frame()).await {
                Err(_) => return Err(Error::Timeout("data")),
                Ok(None) => {
                    clean_eof = true;
                    break;
                }
                Ok(Some(Err(e))) => return Err(e.into()),
                Ok(Some(Ok(f))) => f,
            };
            let Ok(mut data) = frame.into_data() else { continue };
            // A frame can reach past the lease. Bytes cut off here are gone from the
            // stream for good, so the lease has to grow first if this response is to
            // be read any further.
            let mut limit = limit;
            while received + data.len() as u64 > limit
                && limit < resp_end
                && limit == lease.end()
                && ctx.sched.lock().unwrap().extend(lease.id)
            {
                limit = lease.end().min(resp_end);
            }
            data.truncate((limit - received).min(data.len() as u64) as usize);
            let n = data.len();
            if n == 0 {
                continue;
            }
            if let (Some(t), Some(c)) = (&ctx.opts.travel, conn.as_mut()) {
                c.brought_bytes(t);
            }
            ctx.cfg.limiter.take(n).await;
            route.route.limiter.take(n).await;
            route.bytes.fetch_add(n as u64, Ordering::Relaxed);
            meter.add(n as u64, Instant::now());
            received += n as u64;
            buf.extend_from_slice(&data);
            // A slow connection would take a long time to fill a chunk. Until it
            // reports, the scheduler neither knows its speed nor can hand its tail to
            // a faster one, so it reports on the clock as well.
            let now = Instant::now();
            if buf.len() >= chunk || now.duration_since(flushed_at) >= Duration::from_millis(500) {
                flushed_at = now;
                flush(ctx, lease, &mut buf, &mut buf_at, meter.rate(now), source).await?;
            }
        }
        Ok(())
    }
    .await;
    // Keep what arrived even when the stream broke: those bytes need not be fetched again.
    let flushed = flush(ctx, lease, &mut buf, &mut buf_at, meter.rate(Instant::now()), source).await;
    streamed?;
    flushed?;

    if ctx.whole && ctx.size.is_none() {
        // Without a declared length, end of stream is the only end there is.
        ctx.final_size.store(received, Ordering::Release);
        lease.end.store(received, Ordering::Release);
        return Ok(false);
    }
    let limit = lease.end().min(resp_end);
    if received < limit {
        return Err(Error::Io(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "connection closed before the range was complete",
        )));
    }
    if received < resp_end {
        // Stopped early on purpose (the tail was taken over); the rest of this
        // response is still in flight, so the connection is not reusable.
        return Ok(false);
    }
    if !clean_eof {
        // Let the HTTP layer see the end of the body so the connection can be reused.
        clean_eof = matches!(tokio::time::timeout(Duration::from_millis(200), body.frame()).await, Ok(None));
    }
    Ok(clean_eof)
}

fn jitter(base: Duration) -> Duration {
    let r = std::collections::hash_map::RandomState::new().build_hasher().finish();
    base.mul_f64(0.8 + (r % 1000) as f64 / 2500.0)
}

/// Back-off after the server said "too many requests": longer, because every
/// retry is itself a request that counts against the limit.
fn refusal_backoff(failures: u32) -> Duration {
    jitter(Duration::from_secs(2u64.saturating_mul(1 << failures.min(5)).min(60)))
}

fn backoff(failures: u32) -> Duration {
    jitter(Duration::from_millis(500u64.saturating_mul(1 << failures.min(5)).min(15_000)))
}

struct RouteRun {
    shared: Arc<RouteShared>,
    tuner: Tuner,
    meter: RateMeter,
    last_bytes: u64,
    failures: u32,
    /// When the last failure was counted, and how much the route had delivered then.
    failed_at: Option<(Instant, u64)>,
    next_spawn: Instant,
    /// Until when the user's speed limit counts as what holds this route back.
    limited_until: Instant,
    error: Option<String>,
    /// The network answers with a sign-in page: it is left out, with the reason shown.
    blocked: bool,
}

/// Either the receiver's next change, or never (once the sender is gone).
async fn changed<T>(rx: &mut watch::Receiver<T>, closed: &mut bool) {
    if *closed {
        return std::future::pending().await;
    }
    if rx.changed().await.is_err() {
        *closed = true;
        std::future::pending::<()>().await;
    }
}

/// Runs one download until it completes, is paused or cancelled, or fails for good.
///
/// `routes` may change at any time (interfaces appearing and disappearing);
/// `on_snapshot` receives progress about four times a second.
pub async fn download(
    spec: Spec,
    cfg: Config,
    routes_rx: watch::Receiver<Vec<Route>>,
    mut command: watch::Receiver<Command>,
    on_snapshot: &mut (dyn FnMut(Snapshot) + Send),
) -> Result<Outcome> {
    let mut spec = spec;
    let mut said: Vec<String> = Vec::new();
    loop {
        let again =
            download_once(spec.clone(), cfg.clone(), routes_rx.clone(), command.clone(), on_snapshot, &said)
                .await;
        match again {
            // The first link's bytes are gone; the spare is now the only link, and so the first.
            Err(Error::OtherLink(link)) => {
                let Ok(link) = Url::parse(&link) else { return Err(Error::InvalidUrl(link)) };
                said.push(format!(
                    "started again from the beginning on {}: nothing proved it is the same file as the first link, so nothing of the first link was kept",
                    link.host_str().unwrap_or("the other link")
                ));
                spec.urls = vec![link];
                command.borrow_and_update();
            }
            other => return other,
        }
    }
}

/// One run of [`download`] against the links in `spec`. Ends with `Error::OtherLink` when the
/// download is to start again on a spare; `said` are notes of earlier runs.
async fn download_once(
    spec: Spec,
    cfg: Config,
    mut routes_rx: watch::Receiver<Vec<Route>>,
    mut command: watch::Receiver<Command>,
    on_snapshot: &mut (dyn FnMut(Snapshot) + Send),
    said: &[String],
) -> Result<Outcome> {
    let primary_url = spec.urls.first().cloned().ok_or_else(|| Error::InvalidUrl("no url".into()))?;
    let travel = Arc::new(crate::proof::travel::Travel::default());
    let opts = RequestOptions {
        user_agent: cfg.user_agent.clone(),
        headers: spec.headers.clone(),
        secrets_for: Some(primary_url.clone()),
        tls: cfg.tls.clone(),
        proxy: cfg.proxy.clone(),
        connect_timeout: cfg.connect_timeout,
        header_timeout: cfg.header_timeout,
        confine: false,
        post_quantum_only: cfg.post_quantum_only,
        travel: Some(travel.clone()),
        resolver: cfg.resolver.clone(),
        ech: cfg.resolver.is_some(),
    };
    let (mut cmd_closed, mut routes_closed) = (false, false);
    let mut notes: Vec<String> = Vec::new();
    let blank = |phase: Phase, notes: &[String]| Snapshot {
        phase,
        file_name: spec.file_name.clone().or_else(|| name::from_url(&primary_url)).unwrap_or_default(),
        size: None,
        done: 0,
        rate: 0.0,
        eta_secs: None,
        connections: 0,
        routes: Vec::new(),
        map: Vec::new(),
        verdict: Verdict::Network,
        shared_uplink: false,
        resumable: true,
        sources: 1,
        steals: 0,
        flush_ms: 0,
        notes: notes.to_vec(),
        other_link: false,
        read_by: None,
        placed: None,
    };

    // ---- Probe, retrying over every route until one answers. ----
    let started = Instant::now();
    let mut attempt = 0u32;
    let mut spare: Vec<(Option<BindSpec>, Conn)> = Vec::new();
    let mut head: Option<(Option<BindSpec>, Head)> = None;
    let resuming = journal::exists_for(&spec.dir, primary_url.as_str());
    let primary = loop {
        match *command.borrow() {
            Command::Pause => return Ok(Outcome::Paused),
            Command::Cancel => return Ok(Outcome::Cancelled),
            Command::Run | Command::OtherLink => {}
        }
        let routes = routes_rx.borrow_and_update().clone();
        if routes.is_empty() {
            on_snapshot(blank(Phase::WaitingForNetwork, &notes));
            tokio::select! {
                () = changed(&mut routes_rx, &mut routes_closed) => {}
                () = changed(&mut command, &mut cmd_closed) => {}
                () = tokio::time::sleep(Duration::from_secs(1)), if routes_closed => return Err(Error::NoRoute),
            }
            continue;
        }
        on_snapshot(blank(Phase::Probing, &notes));
        let mut last = None;
        let mut found = None;
        for (i, r) in routes.iter().enumerate() {
            // While the probe is on its way, open the connections the download will
            // start with. On a long path this saves a full handshake before the first byte.
            let warm: Vec<_> = (1..if i == 0 && attempt == 0 { cfg.conns_initial } else { 1 })
                .map(|_| {
                    let (bind, url, opts) = (r.bind.clone(), primary_url.clone(), opts.clone());
                    tokio::spawn(async move { Conn::open(bind.as_ref(), &url, &opts).await })
                })
                .collect();
            // A fresh download lets the answer to the probe double as the first data
            // stream. A resumed one already has the start of the file: it asks for one byte.
            let probed = if resuming {
                probe(r.bind.as_ref(), &primary_url, &opts).await.map(|p| (p, None))
            } else {
                probe_stream(r.bind.as_ref(), &primary_url, &opts).await
            };
            let usable = probed.as_ref().is_ok_and(|(p, _)| p.ranges && p.size.is_some());
            for handle in warm {
                if usable && handle.is_finished() {
                    if let Ok(Ok(conn)) = handle.await {
                        spare.push((r.bind.clone(), conn));
                    }
                } else {
                    handle.abort();
                }
            }
            match probed {
                Ok((p, stream)) => {
                    head = stream.map(|h| (r.bind.clone(), h));
                    found = Some(p);
                    break;
                }
                Err(e) => last = Some(e),
            }
        }
        if let Some(p) = found {
            break p;
        }
        let e = last.unwrap_or(Error::NoRoute);
        if !e.transient() {
            return Err(e);
        }
        if cfg.give_up_after.is_some_and(|d| started.elapsed() > d) {
            return Err(Error::GaveUp(e.to_string()));
        }
        attempt += 1;
        notes = vec![format!("probe failed: {e}")];
        on_snapshot(blank(Phase::Retrying, &notes));
        tokio::select! {
            () = tokio::time::sleep(e.retry_after().unwrap_or_else(|| backoff(attempt))) => {}
            () = changed(&mut command, &mut cmd_closed) => {}
        }
    };
    notes.clear();
    notes.extend(said.iter().cloned());
    // Lookups for published hashes run beside the download and never hold it up.
    let key =
        crate::proof::signed::resolve_key(spec.minisign_key.as_deref(), &cfg.minisign_pins, &primary_url);
    let lookup = cfg.lookups.then(|| {
        let names: Vec<String> = [name::from_url(&primary_url), primary.file_name.clone()]
            .into_iter()
            .flatten()
            .fold(Vec::new(), |mut v, n| {
                if !v.contains(&n) {
                    v.push(n);
                }
                v
            });
        let (link, header, base) = (primary_url.clone(), primary.link.clone(), opts.clone());
        let bind = head
            .as_ref()
            .map(|(b, _)| b.clone())
            .unwrap_or_else(|| routes_rx.borrow().first().and_then(|r| r.bind.clone()));
        let store = cfg.store_plan.clone();
        let minisig = key.is_some();
        tokio::spawn(async move {
            let wants = crate::proof::lookup::Wants { bundle: true, minisig };
            tokio::time::timeout(
                Duration::from_secs(25),
                crate::proof::lookup::discover(&link, &names, header.as_deref(), bind, &base, &wants, store),
            )
            .await
            .ok()
        })
    });

    std::fs::create_dir_all(&spec.dir).map_err(Error::Disk)?;
    let (paths, mut resumed) = plan_paths(&spec, &primary);
    let size = primary.size;
    let whole = !primary.ranges || size.is_none();
    if whole && size.is_some() {
        notes.push("server does not support resuming; using one connection".into());
    }

    // ---- Mirrors: mixed in only with an equal strong digest; a look-alike (same size and version, no digest) serves as a spare. ----
    let first_bind = routes_rx.borrow().first().and_then(|r| r.bind.clone());
    let mut sources = vec![Source::new(primary_url.clone(), &primary, false)];
    if !whole {
        for url in spec.urls.iter().skip(1) {
            let host = url.host_str().unwrap_or("");
            let checked = async {
                let p = probe(first_bind.as_ref(), url, &opts).await?;
                Ok::<_, Error>((same_content(first_bind.as_ref(), &primary, &p, &opts).await?, p))
            }
            .await;
            match checked {
                Ok((Sameness::Proven, p)) => sources.push(Source::new(url.clone(), &p, false)),
                Ok((Sameness::Plausible, p)) => {
                    let judged = spec.checksum.is_some() || primary.sha256.is_some();
                    notes.push(if judged {
                        format!(
                            "{host} is kept as a spare: nothing proves it serves the same file, so it is used only if the first link fails, and the checksum at the end decides"
                        )
                    } else {
                        format!(
                            "{host} is kept as a spare: nothing proves it serves the same file, so it is used only if the first link fails, and then the file starts again from the beginning"
                        )
                    });
                    sources.push(Source::new(url.clone(), &p, true));
                }
                Ok((Sameness::Different, _)) => {
                    notes.push(format!("mirror skipped (different file): {host}"));
                }
                Err(e) => notes.push(format!("mirror skipped ({e}): {host}")),
            }
        }
    }

    // A server that names no version of the file cannot say whether it changed while
    // the download was stopped. What is on disk is compared with what it serves now.
    if let Some(j) = &resumed
        && !vouched_for(j, &primary)
        && !still_the_same(first_bind.as_ref(), &primary, &opts, &paths.part, &j.done).await
    {
        notes.push("the file changed on the server since the download stopped; starting over".into());
        std::fs::remove_file(&paths.part).map_err(Error::Disk)?;
        journal::remove(&paths.journal);
        resumed = None;
    }

    let done = resumed.as_ref().map(|j| j.done.clone()).unwrap_or_default();
    let fresh = resumed.is_none();
    // How the earlier run's bytes travelled, and who sent them, is carried on; where an
    // older record kept neither, it is not known and the words say so.
    let had_bytes = !done.is_empty();
    travel.seed(resumed.as_ref().and_then(|j| j.travel.clone()), had_bytes);
    let earlier_senders = crate::proof::repair::Provenance::resumed(
        resumed.as_ref().and_then(|j| j.wrote.as_deref()),
        had_bytes,
    );
    if let Some(size) = size {
        let need = size - done.total();
        if let Some(free) = disk::free_space(&spec.dir)
            && free < need
        {
            return Err(Error::DiskFull { need, free });
        }
    }
    let file = match disk::open_part(&paths.part, size, fresh) {
        Ok(file) => file,
        Err(e) => {
            if let Some(size) = size.filter(|s| disk::too_large_for_drive(&e, *s)) {
                if fresh {
                    let _ = std::fs::remove_file(&paths.part);
                }
                return Err(Error::TooBigForDrive { size });
            }
            return Err(Error::Disk(e));
        }
    };
    let writer = DiskWriter::start(file, done.clone());
    let pending = match size {
        Some(size) => done.complement(size),
        None => RangeSet::from_spans([(0, UNKNOWN_END)]),
    };
    let mut sched_cfg = cfg.sched.clone();
    if whole {
        // One request for everything, never split.
        sched_cfg.first_piece = u64::MAX;
        sched_cfg.max_piece = u64::MAX;
        sched_cfg.min_steal = u64::MAX / 2;
    }
    let ctx = Arc::new(Ctx {
        opts,
        sched: Mutex::new(Scheduler::new(sched_cfg, pending)),
        writer: writer.clone(),
        sources,
        size,
        final_size: AtomicU64::new(u64::MAX),
        first_byte_micros: AtomicU64::new(u64::MAX),
        whole,
        spare: Mutex::new(spare),
        read_by: Mutex::new(None),
        provenance: Mutex::new(earlier_senders),
        guard_sign_in: crate::probe::expects_a_file(Some(&paths.name)),
        cfg: cfg.clone(),
    });

    let journal_of = |done: RangeSet| Journal {
        version: journal::VERSION,
        urls: spec.urls.iter().map(|u| journal::link_key(u.as_str())).collect(),
        size,
        etag: primary.etag.clone(),
        last_modified: primary.last_modified.clone(),
        file_name: paths.name.clone(),
        done,
        travel: Some(travel.tally()),
        wrote: ctx.provenance.lock().unwrap().to_record(),
    };
    if !whole && fresh {
        journal::save(&paths.journal, &journal_of(RangeSet::new())).map_err(Error::Disk)?;
    }
    // What the finished file must hash to, if anything says so. The digest is built
    // while the download runs, from the front of the file as it becomes durable.
    let expected = spec
        .checksum
        .clone()
        .or_else(|| primary.sha256.clone().map(|hex| Checksum { algorithm: Algorithm::Sha256, hex }));
    // With lookups on, the SHA-256 of the file is taken on the way even when nothing says what
    // it should be yet: what the lookups find is compared with it at the end.
    let hash_alg = expected.as_ref().map(|c| c.algorithm).or(cfg.lookups.then_some(Algorithm::Sha256));
    let mut hasher = hash_alg.filter(|_| !whole).map(hash::Incremental::new);
    let mut hash_job: Option<tokio::task::JoinHandle<std::io::Result<hash::Incremental>>> = None;

    // ---- Supervise. ----
    let mut workers: JoinSet<Exit> = JoinSet::new();
    let mut tasks: HashMap<Id, (String, AbortHandle)> = HashMap::new();
    let mut runs: HashMap<String, RouteRun> = HashMap::new();
    let mut order: Vec<String> = Vec::new();
    let mut tick = tokio::time::interval(cfg.tick);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut total_meter = RateMeter::new(Duration::from_millis(500), Instant::now());
    let mut last_done = writer.done_bytes();
    let mut last_progress = Instant::now();
    let mut last_wall = SystemTime::now();
    let mut next_journal = Instant::now() + cfg.journal_interval;
    let mut journal_gap = cfg.journal_interval;
    let mut pressure_ticks = 0u32;
    let mut flush_ms = 0u32;
    let mut refreshes: Vec<Instant> = Vec::new();
    let mut last_error: Option<String> = None;
    let mut routes_dirty = true;
    // The PC stays awake while bytes move, and for `awake_for` after the last one; a download
    // that only retries holds nothing. Let go when this ends, however it ends.
    let mut awake: Option<crate::awake::Awake> = None;
    let mut moved_at: Option<Instant> = None;
    // A spare is ready and the person is the one to say whether to start again from it.
    let mut other_link = false;

    // The routes as they were at the last tick, so the snapshots after it still show them.
    let mut last_routes: Vec<RouteSnapshot> = Vec::new();
    let stop: Result<Command> = 'run: loop {
        if routes_dirty {
            routes_dirty = false;
            let now = Instant::now();
            let current = routes_rx.borrow_and_update().clone();
            // A route whose addresses changed is a different route as far as sockets go.
            let gone: Vec<String> = runs
                .iter()
                .filter(|(id, run)| !current.iter().any(|r| &r.id == *id && r.bind == run.shared.route.bind))
                .map(|(id, _)| id.clone())
                .collect();
            for id in gone {
                for (rid, handle) in tasks.values() {
                    if rid == &id {
                        handle.abort();
                    }
                }
                runs.remove(&id);
            }
            order = current.iter().map(|r| r.id.clone()).collect();
            for r in current {
                runs.entry(r.id.clone()).or_insert_with(|| RouteRun {
                    shared: Arc::new(RouteShared {
                        route: r,
                        bytes: AtomicU64::new(0),
                        active: AtomicUsize::new(0),
                        target: AtomicUsize::new(1),
                    }),
                    tuner: Tuner::new(
                        if whole { 1 } else { cfg.conns_initial },
                        if whole { 1 } else { cfg.conns_max },
                        now,
                    ),
                    // Shorter than a tick, so that every tick closes a sample.
                    meter: RateMeter::new(cfg.tick.mul_f64(0.8), now),
                    last_bytes: 0,
                    failures: 0,
                    failed_at: None,
                    next_spawn: now,
                    limited_until: now,
                    error: None,
                    blocked: false,
                });
            }
        }

        tokio::select! {
            _ = tick.tick() => {}
            Some(joined) = workers.join_next_with_id(), if !workers.is_empty() => {
                let now = Instant::now();
                let (id, exit) = match joined {
                    Ok((id, exit)) => (id, Some(exit)),
                    Err(e) => (e.id(), None),
                };
                let Some((route_id, _)) = tasks.remove(&id) else { continue };
                let Some(run) = runs.get_mut(&route_id) else { continue };
                match exit {
                    None | Some(Exit::Surplus) => {}
                    Some(Exit::NoWork) => run.next_spawn = now + cfg.tick,
                    Some(Exit::Failed { source, generation, error }) => {
                        if error.maybe_expired() && generation < ctx.sources[source].generation.load(Ordering::Acquire) {
                            // It used a link that has been replaced since: just go again.
                            run.next_spawn = now;
                            continue;
                        }
                        let text = error.to_string();
                        last_error = Some(text.clone());
                        run.error = Some(text);
                        if matches!(error, Error::Disk(_) | Error::FileChanged) {
                            break 'run Err(error);
                        }
                        if matches!(error, Error::SignInNeeded) {
                            // That network is left out; the download goes on over the others.
                            run.blocked = true;
                            let note = format!("{} asks you to sign in first, so it is left out", run.shared.route.label);
                            if !notes.contains(&note) {
                                notes.push(note);
                            }
                            if runs.values().all(|r| r.blocked) {
                                break 'run Err(error);
                            }
                            continue;
                        }
                        if error.maybe_expired() {
                            // A signed link ran out: ask the original link for a fresh one.
                            refreshes.retain(|t| now.duration_since(*t) < Duration::from_secs(60));
                            let src = &ctx.sources[source];
                            let healthy_others = ctx.sources.iter().enumerate().any(|(i, s)| i != source && !s.dead.load(Ordering::Acquire));
                            let fresh_probe = if refreshes.len() < 3 {
                                refreshes.push(now);
                                probe(run.shared.route.bind.as_ref(), &src.requested, &ctx.opts).await
                            } else {
                                Err(Error::LinkExpired)
                            };
                            match fresh_probe {
                                Ok(p) if p.size == size && p.ranges == !whole => {
                                    *src.current.lock().unwrap() = p.url;
                                    src.generation.fetch_add(1, Ordering::AcqRel);
                                    run.next_spawn = now;
                                    continue;
                                }
                                Ok(_) => break 'run Err(Error::FileChanged),
                                Err(e) if e.transient() => {}
                                Err(_) if healthy_others => {
                                    src.dead.store(true, Ordering::Release);
                                    notes.push("a mirror stopped working and was dropped".into());
                                }
                                Err(_) => break 'run Err(if refreshes.len() >= 3 { Error::LinkExpired } else { error }),
                            }
                        } else if !error.transient() {
                            break 'run Err(error);
                        }
                        let rate_limited = matches!(error, Error::Status { code: 429, .. });
                        let still_active = run.shared.active.load(Ordering::Acquire);
                        if error.refusal() {
                            run.tuner.refused(now, still_active + 1, rate_limited);
                        }
                        // Several connections failing in the same instant are one event, and a
                        // route that delivered data since its last failure starts over at one.
                        let delivered = run.shared.bytes.load(Ordering::Relaxed);
                        match run.failed_at {
                            Some((at, _)) if now.duration_since(at) < Duration::from_millis(300) => {}
                            Some((_, bytes)) if delivered > bytes => run.failures = 1,
                            _ => run.failures += 1,
                        }
                        run.failures = run.failures.max(1);
                        run.failed_at = Some((now, delivered));
                        let wait = if !error.refusal() {
                            backoff(run.failures)
                        } else if !rate_limited && still_active > 0 {
                            // One connection too many while the others carry on: the tuner
                            // decides when to test the limit again, nothing else has to wait.
                            jitter(Duration::from_millis(500))
                        } else {
                            refusal_backoff(run.failures)
                        };
                        run.next_spawn = now + error.retry_after().map_or(wait, |r| r.max(Duration::from_secs(1)));
                        if rate_limited {
                            ctx.sched.lock().unwrap().prefer_few_requests();
                            if !notes.iter().any(|n| n.contains("limits requests")) {
                                notes.push("server limits requests; using fewer, longer ones".into());
                            }
                        }
                    }
                }
                continue;
            }
            () = changed(&mut command, &mut cmd_closed) => {
                let c = *command.borrow();
                if c == Command::OtherLink {
                    if let Some(spare) = ctx.sources.iter().find(|s| s.reserve && !s.dead.load(Ordering::Acquire)) {
                        break 'run Err(Error::OtherLink(spare.requested.to_string()));
                    }
                } else if c.halts() {
                    break 'run Ok(c);
                }
                continue;
            }
            () = changed(&mut routes_rx, &mut routes_closed) => {
                routes_dirty = true;
                continue;
            }
        }

        // ---- Housekeeping, once per tick. ----
        let now = Instant::now();
        let wall = SystemTime::now();
        let slept = suspended(last_wall, wall, cfg.tick);
        last_wall = wall;
        if slept {
            // The machine was suspended: every socket is dead whatever TCP still believes.
            for (_, handle) in tasks.values() {
                handle.abort();
            }
            for run in runs.values_mut() {
                run.failures = 0;
                run.next_spawn = now;
            }
            last_progress = now;
            continue;
        }

        let done_bytes = writer.done_bytes();
        if done_bytes > last_done {
            last_progress = now;
            moved_at = Some(now);
            if awake.is_none() {
                awake = Some(crate::awake::keep());
            }
        } else if moved_at.is_some_and(|at| now.duration_since(at) > cfg.awake_for) {
            awake = None;
        }
        total_meter.add(done_bytes.saturating_sub(last_done), now);
        last_done = done_bytes;

        // Disk falling behind: fewer parallel streams make the writes more sequential.
        pressure_ticks = if writer.pressure() > 0.9 { pressure_ticks + 1 } else { 0 };
        let disk_slow = pressure_ticks >= 4;
        if disk_slow {
            pressure_ticks = 0;
        }

        let parallel: usize = runs.values().map(|r| r.tuner.target()).sum();
        let capped = runs.values().any(|r| r.tuner.per_connection_capped());
        let (unassigned, stealable, steals, in_flight) = {
            let mut s = ctx.sched.lock().unwrap();
            s.set_parallel(parallel.min(cfg.conns_total));
            s.set_even_thieves(capped);
            s.age((Duration::from_secs(2).as_millis() / cfg.tick.as_millis().max(1)).clamp(2, 200) as u8);
            let micros = ctx.first_byte_micros.load(Ordering::Relaxed);
            if micros != u64::MAX {
                s.set_request_cost(micros as f64 / 1e6);
            }
            (s.unassigned(), s.stealable(), s.steals(), s.in_flight())
        };
        // Close to the end a new connection would still be in its handshake when the
        // others finish; only connections that are already open take over tails then.
        let nearly_done = unassigned == 0 && {
            let rate = total_meter.rate(now);
            rate > 0.0 && in_flight as f64 / rate < 1.5
        };
        let total_rate = total_meter.rate(now);
        let mut total_active: usize = runs.values().map(|r| r.shared.active.load(Ordering::Acquire)).sum();
        let mut budget = if unassigned > 0 {
            unassigned.div_ceil(ctx.cfg.sched.min_piece.max(1)).min(1024) as usize
        } else if nearly_done {
            0
        } else {
            // One new connection for every lease that is worth splitting.
            stealable
        };
        let conns_total = if whole { 1 } else { cfg.conns_total };
        if let Some((bind, stream)) = head.take()
            && let Some((id, run)) = runs.iter().find(|(_, r)| r.shared.route.bind == bind)
        {
            // The answer to the probe is the file arriving from byte 0. Give it the
            // first lease before any other connection can take those bytes.
            let lease = ctx.sched.lock().unwrap().acquire_front(0.0);
            match lease {
                Some(lease) if lease.start == 0 => {
                    let guard = ActiveGuard::new(ctx.clone(), run.shared.clone(), 0);
                    let handle = workers.spawn(worker(guard, Some((lease, stream))));
                    tasks.insert(handle.id(), (id.clone(), handle));
                    total_active += 1;
                    budget = budget.saturating_sub(1);
                }
                // Resuming somewhere else in the file: that stream is no use.
                Some(lease) => ctx.sched.lock().unwrap().release(lease.id),
                None => {}
            }
        }
        // Networks behind one router share one connection to the internet and one
        // router that has to keep track of every connection: each tuning itself up to
        // the limit would ask it for that many times the number.
        let mut per_gateway: HashMap<String, usize> = HashMap::new();
        for r in runs.values() {
            if let Some(u) = &r.shared.route.uplink {
                *per_gateway.entry(u.clone()).or_default() += r.shared.active.load(Ordering::Acquire);
            }
        }
        for id in &order {
            let Some(run) = runs.get_mut(id) else { continue };
            let bytes = run.shared.bytes.load(Ordering::Relaxed);
            // Only bytes that arrived after the last failure show the route works again;
            // the ones counted here for the first time may have come just before it.
            if bytes > run.last_bytes && run.failed_at.is_none_or(|(_, at)| bytes > at) {
                run.failures = 0;
                run.error = None;
            }
            run.meter.add(bytes - run.last_bytes, now);
            run.last_bytes = bytes;
            let active = run.shared.active.load(Ordering::Acquire);
            if disk_slow {
                run.tuner.disk_slow(now);
            }
            let rate = run.meter.rate(now);
            // Under a speed limit set by the user more connections cannot add anything;
            // they would only cut the file into more and slower pieces.
            let own_limit = run.shared.route.limiter.rate();
            let at_limit = (own_limit > 0 && rate.max(run.meter.sample()) >= own_limit as f64 * 0.6)
                || (cfg.limiter.rate() > 0 && total_rate >= cfg.limiter.rate() as f64 * 0.6);
            if at_limit {
                // One reading below the limit does not mean the limit stopped mattering.
                run.limited_until = now + Duration::from_secs(3);
            }
            let limited = now < run.limited_until;
            run.tuner.tick(now, rate, run.meter.sample(), active, budget == 0 || limited);
            let target = run.tuner.target();
            run.shared.target.store(target, Ordering::Release);
            if now < run.next_spawn || run.blocked {
                continue;
            }
            // While a route is failing, one connection keeps testing it.
            let want = if run.failures > 0 { 1 } else { target };
            let mut active = active;
            let gateway = run.shared.route.uplink.clone();
            while active < want
                && total_active < conns_total
                && budget > 0
                && gateway.as_ref().is_none_or(|g| per_gateway.get(g).copied().unwrap_or(0) < cfg.conns_max)
            {
                let mut source = pick_source(&ctx.sources);
                if ctx.sources[source].reserve {
                    // Only a spare is left to work with. What the bytes of the first link and of a
                    // look-alike add up to is not known unless something names the whole file.
                    if expected.is_some() {
                        let note = "finished from another link: the checksum at the end decides".to_string();
                        if !notes.contains(&note) {
                            notes.push(note);
                        }
                    } else if cfg.restart_on_spare || writer.done_bytes() < SPARE_RESTART_BELOW {
                        break 'run Err(Error::OtherLink(ctx.sources[source].requested.to_string()));
                    } else {
                        // Much is done: keep trying the first link, and say that the other is ready.
                        other_link = true;
                        let note = "another link of this file is ready, but nothing proves it is the same file; it is not mixed in. You can start again from it".to_string();
                        if !notes.contains(&note) {
                            notes.push(note);
                        }
                        source = pick_first_link(&ctx.sources);
                    }
                }
                let guard = ActiveGuard::new(ctx.clone(), run.shared.clone(), source);
                let handle = workers.spawn(worker(guard, None));
                tasks.insert(handle.id(), (id.clone(), handle));
                active += 1;
                total_active += 1;
                budget -= 1;
                if let Some(g) = &gateway {
                    *per_gateway.entry(g.clone()).or_default() += 1;
                }
            }
        }

        // ---- Finished? ----
        let final_size =
            size.or_else(|| Some(ctx.final_size.load(Ordering::Acquire)).filter(|s| *s != u64::MAX));
        if ctx.sched.lock().unwrap().is_idle()
            && let Some(total) = final_size
        {
            // Every lease is closed. Wait for the disk thread to catch up before judging.
            let missing = match writer.sync().await {
                Ok(durable) => durable.complement(total),
                Err(e) => break 'run Err(Error::Disk(e)),
            };
            if missing.is_empty() {
                break 'run Ok(Command::Run);
            }
            let mut s = ctx.sched.lock().unwrap();
            for &(a, b) in missing.spans() {
                s.requeue(a, b);
            }
        }

        if !whole && now >= next_journal {
            let t = Instant::now();
            match writer.sync().await {
                // The journal only speeds up a later resume: a write that fails (a virus
                // scanner holding the file, say) is tried again next time, and the
                // download goes on.
                Ok(durable) => {
                    // Hash whatever new stretch at the front of the file is safely on disk.
                    if hash_job.as_ref().is_some_and(|j| j.is_finished())
                        && let Some(job) = hash_job.take()
                    {
                        hasher = job.await.ok().and_then(|r| r.ok());
                    }
                    if let Some(mut h) = hasher.take() {
                        let front = durable.front();
                        if front > h.fed {
                            let part = paths.part.clone();
                            hash_job = Some(tokio::task::spawn_blocking(move || {
                                h.advance(&part, front)?;
                                Ok(h)
                            }));
                        } else {
                            hasher = Some(h);
                        }
                    }
                    if let Err(e) = journal::save(&paths.journal, &journal_of(durable)) {
                        let note = format!("progress could not be saved for resuming: {e}");
                        if !notes.contains(&note) {
                            notes.push(note);
                        }
                    }
                }
                Err(e) => break 'run Err(Error::Disk(e)),
            }
            // A slow flush (spinning disk) must not eat the disk's time: back off.
            flush_ms = t.elapsed().as_millis().min(u128::from(u32::MAX)) as u32;
            journal_gap = cfg.journal_interval.max(t.elapsed() * 5).min(Duration::from_secs(30));
            next_journal = Instant::now() + journal_gap;
        }

        if let Some(limit) = cfg.give_up_after
            && now.duration_since(last_progress) > limit
        {
            break 'run Err(Error::GaveUp(last_error.clone().unwrap_or_else(|| "no data received".into())));
        }

        // ---- Report. ----
        let rate = total_meter.rate(now);
        let any_limit = cfg.limiter.rate() > 0 || runs.values().any(|r| r.shared.route.limiter.rate() > 0);
        let limit_sum = {
            let per: u64 = runs.values().map(|r| r.shared.route.limiter.rate()).sum();
            match (cfg.limiter.rate(), per) {
                (0, p) => p,
                (g, 0) => g,
                (g, p) => g.min(p),
            }
        };
        let verdict = if whole {
            Verdict::ServerSingleStream
        } else if runs.values().any(|r| r.tuner.disk_limited(now)) {
            Verdict::Disk
        } else if any_limit && limit_sum > 0 && rate >= limit_sum as f64 * 0.85 {
            Verdict::UserLimit
        } else if runs.values().any(|r| r.tuner.refusing()) {
            Verdict::ServerRefusing
        } else if runs.values().any(|r| r.tuner.per_connection_capped()) {
            Verdict::ServerPerConnection
        } else {
            Verdict::Network
        };
        let mut uplinks: Vec<&str> = runs
            .values()
            .filter(|r| r.shared.active.load(Ordering::Acquire) > 0)
            .filter_map(|r| r.shared.route.uplink.as_deref())
            .collect();
        let before = uplinks.len();
        uplinks.sort_unstable();
        uplinks.dedup();
        let shared_uplink = uplinks.len() < before;
        let phase = if runs.is_empty() {
            Phase::WaitingForNetwork
        } else if total_active == 0 && runs.values().all(|r| r.failures > 0) {
            Phase::Retrying
        } else {
            Phase::Downloading
        };
        let mut route_snaps = Vec::with_capacity(order.len());
        for id in &order {
            let Some(r) = runs.get_mut(id) else { continue };
            let connections = r.shared.active.load(Ordering::Acquire);
            route_snaps.push(RouteSnapshot {
                id: r.shared.route.id.clone(),
                label: r.shared.route.label.clone(),
                bytes: r.last_bytes,
                rate: r.meter.rate(now),
                connections,
                target: r.tuner.target(),
                health: if r.failures > 0 {
                    RouteHealth::Retrying
                } else if connections > 0 {
                    RouteHealth::Active
                } else {
                    RouteHealth::Idle
                },
                error: r.error.clone(),
            });
        }
        last_routes = route_snaps.clone();
        on_snapshot(Snapshot {
            phase,
            file_name: paths.name.clone(),
            size: final_size,
            done: done_bytes,
            rate,
            eta_secs: final_size.filter(|_| rate > 1.0).map(|s| s.saturating_sub(done_bytes) as f64 / rate),
            connections: total_active,
            routes: route_snaps,
            map: size.map(|s| writer.done().density(s, cfg.map_cells)).unwrap_or_default(),
            verdict,
            shared_uplink,
            resumable: !whole,
            sources: ctx.sources.iter().filter(|s| !s.dead.load(Ordering::Acquire)).count(),
            steals,
            flush_ms,
            notes: notes.clone(),
            other_link,
            read_by: ctx.read_by.lock().unwrap().clone(),
            placed: None,
        });
    };

    // ---- Wind down: stop every connection before touching the file. ----
    workers.shutdown().await;
    drop(tasks);
    if matches!(stop, Ok(Command::Run)) {
        // Checking a whole file can take a while: the PC stays up for it.
        awake.get_or_insert_with(crate::awake::keep);
    }
    let _ = journal_gap;

    let finish = |snapshot_phase: Phase,
                  on_snapshot: &mut (dyn FnMut(Snapshot) + Send),
                  done: u64,
                  total: Option<u64>| {
        let mut s = blank(snapshot_phase, &notes);
        s.file_name = paths.name.clone();
        s.size = total;
        s.done = done;
        s.resumable = !whole;
        on_snapshot(s);
    };

    match stop {
        Ok(Command::Run) => {
            let total = size.unwrap_or_else(|| ctx.final_size.load(Ordering::Acquire));
            writer.sync().await.map_err(Error::Disk)?;
            writer.close().await;
            let mut found = collect(lookup, &cfg).await;
            let io = |e: tokio::task::JoinError| Error::Disk(std::io::Error::other(e));

            // The digest of the finished file: the front was hashed on the way, only the rest is read now.
            let mut actual: Option<String> = None;
            if let Some(alg) = hash_alg {
                finish(Phase::Verifying, on_snapshot, total, Some(total));
                let part = paths.part.clone();
                let carried = match hash_job.take() {
                    Some(job) => job.await.map_err(io)?.ok(),
                    None => hasher.take(),
                };
                let incremental = carried.is_some();
                let part2 = part.clone();
                let mut digest = tokio::task::spawn_blocking(move || match carried {
                    Some(mut h) => h.advance(&part2, total).map(|()| h.finish()),
                    None => hash::file_digest(&part2, alg, |_| {}),
                })
                .await
                .map_err(io)?
                .or_else(|e| if incremental { Ok(String::new()) } else { Err(e) })
                .map_err(Error::Disk)?;
                if expected.as_ref().is_some_and(|c| c.hex != digest) && incremental {
                    // Bytes that were hashed may have been written over since: look again
                    // from the start before calling a file wrong.
                    digest = tokio::task::spawn_blocking(move || hash::file_digest(&part, alg, |_| {}))
                        .await
                        .map_err(io)?
                        .map_err(Error::Disk)?;
                }
                actual = Some(digest);
            }

            // Whatever says something about the whole file is compared first. A file one of
            // them shows right is not taken apart by piece: a stale list of pieces and an
            // old mirror would turn a good new file into the old one.
            let shown_right =
                whole_file_matches(&paths.part, hash_alg, actual.as_deref(), expected.as_ref(), &found)
                    .await
                    .map_err(Error::Disk)?;
            let mut repair_findings = Vec::new();
            if !shown_right
                && let (Some((pieces, at)), Some(total)) = (&found.pieces, size.filter(|_| !whole))
                && pieces.covers(total)
            {
                let items: Vec<crate::proof::repair::Item> = ctx
                    .sources
                    .iter()
                    .filter(|s| !s.reserve && !s.dead.load(Ordering::Relaxed))
                    .map(|s| {
                        let url = s.current.lock().unwrap().clone();
                        crate::proof::repair::Item { host: crate::proof::label(&url), url }
                    })
                    .collect();
                let prov = ctx.provenance.lock().unwrap().clone();
                let bind = routes_rx.borrow().first().and_then(|r| r.bind.clone());
                let mut progress = |done: u64| {
                    let mut s = blank(Phase::Verifying, &notes);
                    s.file_name = paths.name.clone();
                    s.size = Some(total);
                    s.done = done.min(total);
                    s.resumable = !whole;
                    on_snapshot(s);
                };
                progress(0);
                let report = crate::proof::repair::run(
                    &paths.part,
                    total,
                    pieces,
                    &items,
                    &prov,
                    bind,
                    &ctx.opts,
                    &mut crate::proof::repair::Ctl { command: &mut command, progress: &mut progress },
                )
                .await
                .map_err(Error::Disk)?;
                match report.stopped {
                    Some(Command::Cancel) => {
                        journal::remove(&paths.journal);
                        let _ = std::fs::remove_file(&paths.part);
                        return Ok(Outcome::Cancelled);
                    }
                    Some(_) => {
                        // Every byte is on disk; the next run checks again.
                        let all = RangeSet::from_spans([(0, total)]);
                        let _ = journal::save(&paths.journal, &journal_of(all));
                        return Ok(Outcome::Paused);
                    }
                    None => {}
                }
                if report.changed {
                    // The front that was hashed on the way is no longer what is on disk.
                    if let Some(alg) = hash_alg {
                        let part = paths.part.clone();
                        actual = Some(
                            tokio::task::spawn_blocking(move || hash::file_digest(&part, alg, |_| {}))
                                .await
                                .map_err(io)?
                                .map_err(Error::Disk)?,
                        );
                    }
                }
                repair_findings = crate::proof::words::repair(&report, at);
            }
            if let Some(expected) =
                expected.as_ref().filter(|c| actual.as_deref().is_some_and(|a| c.hex != a))
            {
                return Err(not_the_file(
                    &spec,
                    &paths,
                    expected.hex.clone(),
                    actual.unwrap_or_default(),
                    None,
                ));
            }
            // A store's own digest is made from the file itself, not a list beside it that
            // can be stale: a file that does not match is a failure, after one more ask.
            let ask_bind = routes_rx.borrow().first().and_then(|r| r.bind.clone());
            if let Some((hex, got, store)) = store_disagrees(
                &paths.part,
                hash_alg,
                actual.as_deref(),
                &mut found,
                cfg.store_plan.clone().or_else(|| crate::proof::stores::plan(&primary_url)),
                &ctx.opts,
                ask_bind,
            )
            .await
            {
                return Err(not_the_file(&spec, &paths, hex, got, Some(store.to_string())));
            }
            let file_sha256 = actual.filter(|_| hash_alg == Some(Algorithm::Sha256));
            let beside_bundle = found.bundle.take();
            let beside_minisig = found.minisig.take();
            let sha_for_signers = file_sha256.clone();
            let bind_for_signers = routes_rx.borrow().first().and_then(|r| r.bind.clone());
            let (senders, senders_known) = ctx.provenance.lock().unwrap().senders();
            let proof = settle(
                &spec,
                &primary,
                &paths.part,
                file_sha256,
                found,
                repair_findings,
                &travel,
                senders,
                senders_known,
            )
            .await?;
            // A minisign key the user gave is a check the user asked for: a signature that does
            // not hold keeps the file aside, like a wrong checksum, before it gets its name.
            let minisign_done = match (&key, beside_minisig.as_deref()) {
                (Some((k, _)), Some(sig)) => {
                    let (sig, k, part) = (sig.to_vec(), k.clone(), paths.part.clone());
                    tokio::task::spawn_blocking(move || crate::proof::minisign::verify(&sig, &k, &part))
                        .await
                        .ok()
                }
                _ => None,
            };
            if let (Some(crate::proof::minisign::Outcome::Broken), Some((_, from))) = (&minisign_done, &key) {
                return Err(not_the_signature(&spec, &paths, crate::proof::signed::whose_key(from)));
            }
            // From the Internet, before the file has its final name: a move keeps the mark, so there is
            // no moment in which the finished file can be opened without the warning of Windows.
            disk::mark_from_internet(&paths.part, &primary.url);
            // The name was free when the download started; it may not be any more, and
            // another program may take it this very moment. The move never replaces.
            let (from, dir, name) = (paths.part.clone(), spec.dir.clone(), paths.name.clone());
            let dest = tokio::task::spawn_blocking(move || disk::place_new(&from, &dir, &name))
                .await
                .map_err(|e| Error::Disk(std::io::Error::other(e)))?
                .map_err(Error::Disk)?;
            // A file system that dropped the mark on the move gets it again, before anything else.
            if !disk::has_mark(&dest) {
                disk::mark_from_internet(&dest, &primary.url);
            }
            // The file is finished from here on: a quit or a crash in the next seconds must not
            // start a second download, so the journal goes and the row is told where the file is.
            journal::remove(&paths.journal);
            {
                let mut s = blank(Phase::Verifying, &notes);
                s.file_name = dest.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                s.size = Some(total);
                s.done = total;
                s.resumable = !whole;
                s.notes.push("Checking who made the file".into());
                s.placed = Some(dest.clone());
                s.routes = last_routes.clone();
                on_snapshot(s);
            }
            // Who made it: asked of the finished file under its final name, away from the async threads.
            let signed = signers(
                &cfg,
                &primary_url,
                &dest,
                sha_for_signers,
                beside_bundle,
                beside_minisig,
                minisign_done,
                key,
                &ctx.opts,
                bind_for_signers,
            )
            .await;
            let mut proof = proof;
            crate::proof::signed::merge(&mut proof, signed);
            for notice in notices_of(&dest).await.into_iter().rev() {
                use crate::proof::Kind;
                let at = proof
                    .findings
                    .iter()
                    .position(|f| f.kind == Kind::Travelled)
                    .unwrap_or(proof.findings.len());
                // A look that could not be made is not "clean": it is a check that did not run.
                let kind = if notice.code == "unlooked" { Kind::NotChecked } else { Kind::Mismatch };
                proof.findings.insert(at, crate::proof::Finding::new(kind, notice.sentence));
            }
            Ok(Outcome::Completed { path: dest, size: total, proof })
        }
        Ok(Command::Cancel) => {
            if let Some(l) = &lookup {
                l.abort();
            }
            writer.close().await;
            journal::remove(&paths.journal);
            let _ = std::fs::remove_file(&paths.part);
            Ok(Outcome::Cancelled)
        }
        Err(Error::OtherLink(link)) => {
            if let Some(l) = &lookup {
                l.abort();
            }
            // What the first link gave is dropped: it is never joined with the spare's bytes.
            writer.close().await;
            journal::remove(&paths.journal);
            let _ = std::fs::remove_file(&paths.part);
            Err(Error::OtherLink(link))
        }
        Ok(Command::Pause | Command::OtherLink) | Err(_) => {
            if let Some(l) = &lookup {
                l.abort();
            }
            // Keep everything that is safely on disk so the next run continues from here.
            if !whole && let Ok(durable) = writer.sync().await {
                let _ = journal::save(&paths.journal, &journal_of(durable));
            }
            writer.close().await;
            if whole {
                let _ = std::fs::remove_file(&paths.part);
            }
            stop.map(|_| Outcome::Paused)
        }
    }
}

/// What the lookups found. Lookups not done a few seconds after the last byte are given up on.
async fn collect(
    lookup: Option<tokio::task::JoinHandle<Option<crate::proof::Discovery>>>,
    cfg: &Config,
) -> crate::proof::Discovery {
    let mut found = crate::proof::Discovery { off: !cfg.lookups, ..Default::default() };
    if let Some(handle) = lookup {
        let abort = handle.abort_handle();
        match tokio::time::timeout(Duration::from_secs(6), handle).await {
            Ok(Ok(Some(d))) => found = d,
            _ => {
                abort.abort();
                found.problems.push("the lookups for published hashes did not finish in time".into());
            }
        }
    }
    found
}

/// Whether anything that states a hash for the whole file shows this file right: the
/// checksum the user typed or the server sent, or a hash listed beside the file or in a store.
async fn whole_file_matches(
    part: &Path,
    alg: Option<Algorithm>,
    actual: Option<&str>,
    expected: Option<&Checksum>,
    found: &crate::proof::Discovery,
) -> std::io::Result<bool> {
    if let (Some(e), Some(a)) = (expected, actual)
        && e.hex == a
    {
        return Ok(true);
    }
    let listed: Vec<Checksum> = found.listed.iter().map(|l| l.checksum.clone()).collect();
    let (part, own) = (part.to_path_buf(), actual.map(str::to_owned));
    tokio::task::spawn_blocking(move || {
        for c in listed {
            let got = match (&own, alg) {
                (Some(h), Some(a)) if a == c.algorithm => h.clone(),
                _ => hash::file_digest(&part, c.algorithm, |_| {})?,
            };
            if got == c.hex {
                return Ok(true);
            }
        }
        Ok(false)
    })
    .await
    .map_err(std::io::Error::other)?
}

/// The file does not match a hash that was meant for it as a whole: it is not thrown away,
/// but kept under a name that cannot be opened by mistake, and the list offers to fetch it again.
fn not_the_file(
    spec: &Spec,
    paths: &Paths,
    expected: String,
    actual: String,
    whose: Option<String>,
) -> Error {
    Error::Integrity { expected, actual, whose, kept: keep_aside(spec, paths) }
}

/// A signature the user asked to be checked does not hold: the file is kept aside.
fn not_the_signature(spec: &Spec, paths: &Paths, whose: String) -> Error {
    Error::SignatureMismatch { whose, kept: keep_aside(spec, paths) }
}

/// Moves a file that failed a check the user asked for out of the way, under a name that says so.
fn keep_aside(spec: &Spec, paths: &Paths) -> Option<PathBuf> {
    journal::remove(&paths.journal);
    let kept_name = name::unique(&spec.dir, &format!("{}.does-not-match", paths.name), Path::exists);
    let kept = spec.dir.join(kept_name);
    let kept = disk::replace_file(&paths.part, &kept).ok().map(|()| kept);
    if kept.is_none() {
        let _ = std::fs::remove_file(&paths.part);
    }
    kept
}

/// `Some((the store's hash, the file's))` when a store's own digest for this file does not
/// match it, after the store was asked once more (the file may have been replaced meanwhile).
async fn store_disagrees(
    part: &Path,
    alg: Option<Algorithm>,
    actual: Option<&str>,
    found: &mut crate::proof::Discovery,
    plan: Option<crate::proof::stores::Plan>,
    opts: &RequestOptions,
    bind: Option<BindSpec>,
) -> Option<(String, String, &'static str)> {
    use crate::proof::Trust;
    async fn digest(
        part: &Path,
        alg: Option<Algorithm>,
        actual: Option<&str>,
        c: &Checksum,
    ) -> Option<String> {
        match (alg, actual) {
            (Some(a), Some(h)) if a == c.algorithm => Some(h.to_string()),
            _ => {
                let part = part.to_path_buf();
                let a = c.algorithm;
                tokio::task::spawn_blocking(move || hash::file_digest(&part, a, |_| {})).await.ok()?.ok()
            }
        }
    }
    let said = found.listed.iter().find(|l| l.trust == Trust::Store)?.checksum.clone();
    let got = digest(part, alg, actual, &said).await?;
    if got == said.hex {
        return None;
    }
    // Ask the store again before judging.
    let plan = plan?;
    let store = plan.store.name();
    crate::proof::lookup::forget_store(&plan);
    let mut again = crate::proof::Discovery::default();
    let mut slot = None;
    let o = crate::proof::lookup::options_for(opts);
    let _ = tokio::time::timeout(
        Duration::from_secs(10),
        crate::proof::lookup::ask_store(&plan, bind.as_ref(), &o, &mut slot, &mut again),
    )
    .await;
    match again.listed.iter().find(|l| l.trust == Trust::Store).map(|l| l.checksum.clone()) {
        Some(now) => {
            let got_now = digest(part, alg, actual, &now).await?;
            if got_now == now.hex {
                found.listed.retain(|l| l.trust != Trust::Store);
                found.listed.extend(again.listed);
                None
            } else {
                Some((now.hex, got_now, store))
            }
        }
        // The store cannot be asked now: the first answer stands.
        None => Some((said.hex, got, store)),
    }
}

/// What to say about the finished file: a program behind the name of a picture, document,
/// archive or film, a name that hides a program ending, a look that could not be made. Looked at
/// only for names that claim something, on a blocking thread, and never a reason to fail a download.
async fn notices_of(dest: &Path) -> Vec<crate::mismatch::Notice> {
    let path = dest.to_path_buf();
    let shown = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    tokio::task::spawn_blocking(move || crate::mismatch::notices_of_file(&path, &shown))
        .await
        .unwrap_or_default()
}

/// Who made the finished file: what Windows says about its signature, what a Sigstore
/// attestation or a minisign signature shows. Bounded in time; never fails the download.
#[allow(clippy::too_many_arguments)]
async fn signers(
    cfg: &Config,
    link: &Url,
    dest: &Path,
    sha256: Option<String>,
    beside_bundle: Option<Vec<u8>>,
    beside_minisig: Option<Vec<u8>>,
    minisign_done: Option<crate::proof::minisign::Outcome>,
    key: Option<(String, crate::proof::signed::KeyFrom)>,
    opts: &RequestOptions,
    bind: Option<BindSpec>,
) -> Vec<crate::proof::Finding> {
    use crate::proof::signed::{self, Attest};
    let attest = match (crate::proof::sigstore::repo_of(link), sha256.as_deref(), cfg.lookups) {
        (Some(repo), Some(hash), true) => tokio::time::timeout(
            Duration::from_secs(14),
            crate::proof::lookup::attestations(
                &repo,
                hash,
                cfg.attestations_api.as_ref(),
                bind.as_ref(),
                opts,
            ),
        )
        .await
        .unwrap_or_else(|_| Attest::Problem("GitHub did not answer in time".into())),
        _ => Attest::NotAsked,
    };
    let (path, link, lookups) = (dest.to_path_buf(), link.clone(), cfg.lookups);
    tokio::task::spawn_blocking(move || {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        signed::findings(&signed::Inputs {
            path: &path,
            name: &name,
            link: &link,
            sha256: sha256.as_deref(),
            beside_bundle: beside_bundle.as_deref(),
            beside_minisig: beside_minisig.as_deref(),
            minisign_done,
            key: key.as_ref().map(|(k, f)| (k.as_str(), f.clone())),
            lookups,
            attest,
        })
    })
    .await
    .unwrap_or_default()
}

/// Compares the finished file with every hash that was found, and words the result.
#[allow(clippy::too_many_arguments)]
async fn settle(
    spec: &Spec,
    primary: &Probe,
    part: &Path,
    file_sha256: Option<String>,
    found: crate::proof::Discovery,
    repaired: Vec<crate::proof::Finding>,
    travel: &crate::proof::travel::Travel,
    senders: Vec<String>,
    senders_known: bool,
) -> Result<crate::proof::Proof> {
    use crate::proof::{self, Finding, Kind};
    let host = proof::label(&primary.url);
    let (path, entered, header) =
        (part.to_path_buf(), spec.checksum.is_some(), spec.checksum.is_none() && primary.sha256.is_some());
    let (mut findings, off) = tokio::task::spawn_blocking(move || {
        let have = proof::Have {
            path: &path,
            sha256: file_sha256,
            entered_matched: entered,
            header_matched: header,
            host: &host,
            senders,
            senders_known,
        };
        proof::judge(&have, &found).map(|f| (f, found.off))
    })
    .await
    .map_err(|e| Error::Disk(std::io::Error::other(e)))?
    .map_err(Error::Disk)?;
    findings.splice(0..0, repaired);
    if !proof::shows_something(&findings) && !proof::could_not_ask(&findings) {
        findings.insert(0, proof::nothing_line(off));
    }
    if let Some(t) = travel.tally().sentence() {
        findings.push(Finding::new(Kind::Travelled, t));
    }
    Ok(proof::Proof { findings })
}

#[cfg(test)]
mod clock_tests {
    use super::*;

    #[test]
    fn only_a_big_step_forward_counts_as_a_suspend() {
        let t = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let tick = Duration::from_millis(50);
        assert!(!suspended(t, t + Duration::from_millis(60), tick));
        assert!(!suspended(t, t - Duration::from_secs(3600), tick), "a clock set back is not a suspend");
        assert!(!suspended(t, t - Duration::from_secs(1), tick));
        assert!(suspended(t, t + Duration::from_secs(3600), tick));
    }

    /// A server's `Retry-After` date against a clock that is wrong in either direction never
    /// makes a download wait more than the cap, nor wrap around.
    #[test]
    fn a_wrong_clock_cannot_stretch_a_retry_after() {
        let date = "Sun, 06 Nov 1994 08:49:37 GMT";
        for now in [0, 784_111_777, 1_800_000_000, u64::MAX / 2, u64::MAX] {
            let d = crate::http::parse_retry_after(date, now).unwrap();
            assert!(d <= Duration::from_secs(120), "{now}: {d:?}");
        }
        let future = "Fri, 31 Dec 9999 23:59:59 GMT";
        assert!(crate::http::parse_retry_after(future, 1_800_000_000).unwrap() <= Duration::from_secs(120));
    }
}
