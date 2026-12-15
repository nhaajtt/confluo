//! The sender: listens on the networks the person ticked, lets in one receiver, serves pieces.
//!
//! What the receiver can ask for, and nothing else: piece numbers (5 bytes) and the hash of a
//! piece, over a connection that has proven the secret (and, after the first, the token). The
//! sender reads the one file it opened, by offset. No name, path or length from the receiver is
//! ever used. Limits and where they are enforced:
//!
//! * connections waiting for a proof: [`MAX_PENDING`], [`MAX_PER_ADDRESS`], [`PROOF_TIME`] (`Admission`, `meet`);
//!   when the table is full, the oldest connection that has not shown the right name goes first
//! * the first bytes of a connection are read by `read_hello`, which never answers: not one byte
//!   is written to anything that is not a ClientHello with the right name
//! * proven connections: [`MAX_CONNECTIONS`] (`Shared::enter`)
//! * a request frame: 5 bytes, whole within [`FRAME_TIME`] (`wire::read_frame`)
//! * pieces held in memory at once, over all connections: [`MAX_INFLIGHT`] (`Shared::budget`); a
//!   connection holds at most one piece, from its read until its last byte is written, and a
//!   reader that takes it slower than [`MIN_RATE`] is dropped (`wire::frame_budget`)
//! * the wait for a next request: the transfer's stall time; no progress for that long ends it
//! * the table of piece hashes: 32 bytes a piece, at most 2^20 pieces, so at most 32 MiB

use std::fs::File;
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, Semaphore, watch};
use tokio::task::JoinSet;
use tokio_rustls::LazyConfigAcceptor;
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::rustls::server::Acceptor;

use super::crypto::{self, Role};
use super::wire::{self, Offer};
use super::{CODE_LIFE, MAX_CONNECTIONS, MAX_INFLIGHT, MAX_PENDING, MAX_PER_ADDRESS, PROOF_TIME, STALL};
use super::{Code, Error, Result, read_exact_at, same_bytes};

static STARTED: AtomicUsize = AtomicUsize::new(0);

/// How many offers this process has started. Only a person's own action starts one; the test
/// that the browser bridge cannot start one reads this.
pub fn offerings_started() -> usize {
    STARTED.load(Ordering::Relaxed)
}

#[derive(Debug, Clone)]
pub struct SendConfig {
    /// Addresses to listen on, one listener each, on a port the system picks. Never 0.0.0.0.
    pub networks: Vec<IpAddr>,
    pub life: Duration,
    pub stall: Duration,
}

impl SendConfig {
    pub fn new(networks: Vec<IpAddr>) -> Self {
        Self { networks, life: CODE_LIFE, stall: STALL }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndReason {
    Done,
    Declined,
    Stopped,
    Expired,
    Stalled,
    /// The file on this PC changed while it was sent.
    FileChanged,
    /// The receiver's hash over the whole did not match what this PC read.
    NotWhole,
    /// The receiver agreed that it has the whole file, but did not say it put the file in its place.
    NotPlaced,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    Waiting,
    /// A receiver proved the code; this is the address that took it.
    Claimed {
        from: IpAddr,
    },
    Sending {
        sent: u64,
        total: u64,
    },
    Ended(EndReason),
}

struct Claim {
    token: [u8; 32],
    first: u64,
    accepted: bool,
}

struct Inner {
    claim: Option<Claim>,
    live: usize,
    hashes: Vec<Option<[u8; 32]>>,
    sent: u64,
    /// Pieces that have been sent at least once (a piece asked for twice counts once in `sent`).
    given: Vec<bool>,
    last_progress: Instant,
    ending: Option<EndReason>,
}

struct Shared {
    secret: [u8; 16],
    sni: String,
    tls: Arc<ServerConfig>,
    file: File,
    offer: Offer,
    stamp: (u64, Option<std::time::SystemTime>),
    inner: Mutex<Inner>,
    end: Notify,
    /// Told when a newly proven first connection took the claim of one that had not been
    /// accepted, so that the old one stops waiting for the person's answer.
    taken_over: Notify,
    state: watch::Sender<State>,
    budget: Arc<Semaphore>,
    admission: Admission,
    ids: AtomicU64,
}

impl Shared {
    /// Bytes of pieces held right now (tests and measurements).
    #[cfg(test)]
    fn held(&self) -> usize {
        (MAX_INFLIGHT / BUDGET_UNIT - self.budget.available_permits()) * BUDGET_UNIT
    }
}

/// A running offer. Dropping it closes every port.
pub struct Offering {
    code: Code,
    offer: Offer,
    state: watch::Receiver<State>,
    stop: Arc<Notify>,
    deadline: Instant,
    task: tokio::task::JoinHandle<()>,
    #[cfg(test)]
    shared: Arc<Shared>,
}

impl Drop for Offering {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Offering {
    pub fn code(&self) -> &Code {
        &self.code
    }

    pub fn offer(&self) -> &Offer {
        &self.offer
    }

    /// The addresses in the code, each one a listener.
    pub fn listening(&self) -> &[SocketAddr] {
        self.code.addrs()
    }

    pub fn state(&self) -> State {
        self.state.borrow().clone()
    }

    #[cfg(test)]
    pub(super) fn held(&self) -> usize {
        self.shared.held()
    }

    /// Bytes of pieces the sender has sent (tests).
    #[cfg(test)]
    pub(super) fn pieces_sent(&self) -> u64 {
        self.shared.inner.lock().unwrap().sent
    }

    pub fn time_left(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }

    /// Waits until the state changes, and returns the new one.
    pub async fn changed(&mut self) -> State {
        let _ = self.state.changed().await;
        self.state()
    }

    /// Ends the offer now: the code stops working and the ports close.
    pub fn stop(&self) {
        self.stop.notify_one();
    }

    pub async fn finished(&mut self) -> EndReason {
        loop {
            if let State::Ended(r) = self.state() {
                return r;
            }
            if self.state.changed().await.is_err() {
                return EndReason::Stopped;
            }
        }
    }
}

/// Starts listening and returns the code to show. Called only by the person's own action.
pub async fn start(path: &Path, cfg: SendConfig) -> Result<Offering> {
    if cfg.networks.is_empty() || cfg.networks.len() > super::MAX_ADDRS {
        return Err(Error::Local("choose between one and four networks".into()));
    }
    if cfg.networks.iter().any(|ip| ip.is_unspecified() || ip.is_multicast()) {
        return Err(Error::Local("a network address is needed, not all networks".into()));
    }
    let file = open_shared(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(Error::Local("only a file can be handed over".into()));
    }
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let offer = Offer::new(name, meta.len())?;
    let secret = crypto::random::<16>()?;
    let mut listeners = Vec::new();
    for ip in &cfg.networks {
        let l = std::net::TcpListener::bind(SocketAddr::new(*ip, 0))?;
        l.set_nonblocking(true)?;
        listeners.push(TcpListener::from_std(l)?);
    }
    let addrs: Vec<SocketAddr> = listeners.iter().map(|l| l.local_addr()).collect::<std::io::Result<_>>()?;
    let code = Code::new(secret, addrs)?;
    let (shared, rx) = new_shared(file, &meta, &offer, secret)?;
    STARTED.fetch_add(1, Ordering::Relaxed);
    let stop = Arc::new(Notify::new());
    let deadline = Instant::now() + cfg.life;
    #[cfg(test)]
    let kept = shared.clone();
    let task = tokio::spawn(supervise(shared, listeners, cfg, stop.clone()));
    Ok(Offering {
        code,
        offer,
        state: rx,
        stop,
        deadline,
        task,
        #[cfg(test)]
        shared: kept,
    })
}

const BUDGET_UNIT: usize = 64 * 1024;

fn new_shared(
    file: File,
    meta: &std::fs::Metadata,
    offer: &Offer,
    secret: [u8; 16],
) -> Result<(Arc<Shared>, watch::Receiver<State>)> {
    let (tx, rx) = watch::channel(State::Waiting);
    let shared = Arc::new(Shared {
        secret,
        sni: crypto::server_name(&secret),
        tls: crypto::server_config()?,
        file,
        stamp: (meta.len(), meta.modified().ok()),
        inner: Mutex::new(Inner {
            claim: None,
            live: 0,
            hashes: vec![None; offer.count() as usize],
            sent: 0,
            given: vec![false; offer.count() as usize],
            last_progress: Instant::now(),
            ending: None,
        }),
        offer: offer.clone(),
        end: Notify::new(),
        taken_over: Notify::new(),
        state: tx,
        budget: Arc::new(Semaphore::new(MAX_INFLIGHT / BUDGET_UNIT)),
        admission: Admission::default(),
        ids: AtomicU64::new(1),
    });
    Ok((shared, rx))
}

/// Bytes that a receiver can read from a fuzzer's input and a place to put what is written.
pub(super) struct FuzzIo<'a>(&'a [u8]);

impl<'a> FuzzIo<'a> {
    pub(super) fn new(data: &'a [u8]) -> Self {
        Self(data)
    }
}

impl AsyncRead for FuzzIo<'_> {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let n = self.0.len().min(buf.remaining());
        buf.put_slice(&self.0[..n]);
        self.0 = &self.0[n..];
        std::task::Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for FuzzIo<'_> {
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        std::task::Poll::Ready(Ok(buf.len()))
    }
    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }
    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }
}

/// For the fuzzers: whatever a receiver that has proven the secret sends, the code that uses the
/// frames returns (no panic, no index out of range) and never sends more than the file holds.
#[doc(hidden)]
pub fn fuzz_requests(data: &[u8]) {
    use std::sync::OnceLock;
    static SHARED: OnceLock<Arc<Shared>> = OnceLock::new();
    let shared = SHARED
        .get_or_init(|| {
            let path = std::env::temp_dir().join(format!("hand-fuzz-{}.bin", std::process::id()));
            std::fs::write(&path, vec![7u8; 3 * 4096 + 5]).expect("fuzz file");
            let file = File::open(&path).expect("fuzz file");
            let meta = file.metadata().expect("fuzz file");
            // Small pieces: what is tried is how a request is read, not how much a piece weighs.
            let offer = Offer { name: "a.bin".into(), size: meta.len(), piece: 4096 };
            new_shared(file, &meta, &offer, [4; 16]).expect("shared").0
        })
        .clone();
    thread_local! {
        static RT: tokio::runtime::Runtime =
            tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    }
    RT.with(|rt| {
        rt.block_on(async {
            let mut io = FuzzIo(data);
            requests(&shared, &mut io).await;
        });
    });
    // No piece is left counted after the connection ends.
    assert_eq!(shared.budget.available_permits(), MAX_INFLIGHT / BUDGET_UNIT);
}

/// Opens the file for reading; where Windows allows it, nobody else can write to it meanwhile.
fn open_shared(path: &Path) -> Result<File> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_SHARE_READ: others may read, nobody may write or delete while it is sent.
        if let Ok(f) = std::fs::OpenOptions::new().read(true).share_mode(1).open(path) {
            return Ok(f);
        }
    }
    Ok(File::open(path)?)
}

async fn supervise(shared: Arc<Shared>, listeners: Vec<TcpListener>, cfg: SendConfig, stop: Arc<Notify>) {
    let mut set = JoinSet::new();
    for l in listeners {
        set.spawn(accept_loop(shared.clone(), l));
    }
    let life = tokio::time::sleep(cfg.life);
    tokio::pin!(life);
    let mut life_over = false;
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    // Held from the receiver's yes until the end, then given back.
    let mut awake = None;
    let reason = loop {
        tokio::select! {
            // The life of a code is the time in which a receiver may begin. After the yes only
            // the stall time ends a transfer: 100 GB over Wi-Fi takes an hour.
            () = &mut life, if !life_over => {
                if shared.inner.lock().unwrap().claim.as_ref().is_some_and(|c| c.accepted) {
                    life_over = true;
                } else {
                    break EndReason::Expired;
                }
            }
            () = stop.notified() => break EndReason::Stopped,
            () = shared.end.notified() => {
                if let Some(r) = shared.inner.lock().unwrap().ending { break r }
            }
            _ = tick.tick() => {
                let g = shared.inner.lock().unwrap();
                if awake.is_none() && g.claim.as_ref().is_some_and(|c| c.accepted) {
                    awake = Some(crate::awake::keep());
                }
                if g.claim.as_ref().is_some_and(|c| c.accepted) && g.last_progress.elapsed() > cfg.stall {
                    break EndReason::Stalled;
                }
            }
        }
    };
    // Close the ports first; only then say it ended, so that whoever sees the state can rely on it.
    set.shutdown().await;
    shared.state.send_replace(State::Ended(reason));
    drop(awake);
}

async fn accept_loop(shared: Arc<Shared>, listener: TcpListener) {
    let mut conns = JoinSet::new();
    loop {
        tokio::select! {
            r = listener.accept() => {
                let Ok((stream, peer)) = r else {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                };
                let _ = confluo_net::keep_alive(&stream);
                let Some(slot) = shared.enter(peer.ip()) else { continue };
                let shared = shared.clone();
                conns.spawn(handle(shared, stream, slot));
            }
            // Finished connections are collected so that the set does not grow.
            Some(_) = conns.join_next(), if !conns.is_empty() => {}
        }
    }
}

/// Connections that have been accepted and have not proven the secret yet.
#[derive(Default)]
struct Admission {
    waiting: Mutex<Vec<Waiting>>,
    next: AtomicU64,
}

/// One connection in the table: its number, address, how to tell it to go, and whether it has
/// shown the name the secret makes.
struct Waiting {
    id: u64,
    ip: IpAddr,
    cancel: Arc<Notify>,
    named: bool,
}

struct Slot {
    id: u64,
    cancel: Arc<Notify>,
    from: Arc<Shared>,
}

impl Admission {
    /// A place among those waiting, or `None` when this address has [`MAX_PER_ADDRESS`] already.
    /// When [`MAX_PENDING`] wait, the oldest is told to go.
    fn admit(&self, ip: IpAddr) -> Option<(u64, Arc<Notify>)> {
        let mut w = self.waiting.lock().unwrap();
        if w.iter().filter(|x| x.ip == ip).count() >= MAX_PER_ADDRESS {
            return None;
        }
        if w.len() >= MAX_PENDING {
            // A connection that has shown the right name is not put out by strangers who have not.
            let at = w.iter().position(|x| !x.named).unwrap_or(0);
            w.remove(at).cancel.notify_one();
        }
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let cancel = Arc::new(Notify::new());
        w.push(Waiting { id, ip, cancel: cancel.clone(), named: false });
        Some((id, cancel))
    }

    fn name_shown(&self, id: u64) {
        if let Some(x) = self.waiting.lock().unwrap().iter_mut().find(|x| x.id == id) {
            x.named = true;
        }
    }

    fn leave(&self, id: u64) {
        self.waiting.lock().unwrap().retain(|x| x.id != id);
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.waiting.lock().unwrap().len()
    }
}

impl Shared {
    fn enter(self: &Arc<Self>, ip: IpAddr) -> Option<Slot> {
        let (id, cancel) = self.admission.admit(ip)?;
        Some(Slot { id, cancel, from: self.clone() })
    }

    fn end(&self, reason: EndReason) {
        self.inner.lock().unwrap().ending.get_or_insert(reason);
        self.end.notify_one();
    }

    fn unchanged(&self) -> bool {
        self.file.metadata().is_ok_and(|m| (m.len(), m.modified().ok()) == self.stamp)
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.from.admission.leave(self.id);
    }
}

/// A proven connection; counted while it lives, so that a cancelled task cannot leak it.
struct Live(Arc<Shared>);

impl Live {
    fn enter(shared: &Arc<Shared>, join: bool) -> Option<Self> {
        let mut g = shared.inner.lock().unwrap();
        if join && g.live >= MAX_CONNECTIONS {
            return None;
        }
        g.live += 1;
        Some(Self(shared.clone()))
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        self.0.inner.lock().unwrap().live -= 1;
    }
}

/// A connection that hands back the bytes already read from it before it reads on.
struct Replay {
    head: Vec<u8>,
    at: usize,
    io: TcpStream,
}

impl AsyncRead for Replay {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let me = &mut *self;
        if me.at < me.head.len() {
            let n = (me.head.len() - me.at).min(buf.remaining());
            buf.put_slice(&me.head[me.at..me.at + n]);
            me.at += n;
            return std::task::Poll::Ready(Ok(()));
        }
        std::pin::Pin::new(&mut me.io).poll_read(cx, buf)
    }
}

impl AsyncWrite for Replay {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        std::pin::Pin::new(&mut self.io).poll_write(cx, buf)
    }
    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.io).poll_flush(cx)
    }
    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.io).poll_shutdown(cx)
    }
}

/// The most a ClientHello may take before the connection is closed (ours is under 2 KiB).
const MAX_HELLO: usize = 16 * 1024;

/// Reads the first record of a connection without writing one byte: rustls answers something
/// that is not TLS with an alert, and that alert would tell a port scanner that a TLS server
/// listens here. Returns what was read and the name the ClientHello asks for, or `None` (close
/// without a byte) for anything else.
async fn read_hello(stream: &mut TcpStream) -> Option<(Vec<u8>, Option<String>)> {
    let mut acceptor = Acceptor::default();
    let mut all = Vec::new();
    let mut chunk = [0u8; 2048];
    loop {
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        all.extend_from_slice(&chunk[..n]);
        if all.len() > MAX_HELLO {
            return None;
        }
        let mut rest = &chunk[..n];
        while !rest.is_empty() {
            acceptor.read_tls(&mut rest).ok()?;
        }
        match acceptor.accept() {
            Ok(Some(accepted)) => {
                let name = accepted.client_hello().server_name().map(str::to_owned);
                return Some((all, name));
            }
            Ok(None) => {}
            Err(_) => return None, // the alert rustls would send is dropped
        }
    }
}

type Tls = tokio_rustls::server::TlsStream<Replay>;

struct Met {
    stream: Tls,
    kind: u8,
    id: u64,
    _live: Live,
}

async fn handle(shared: Arc<Shared>, stream: TcpStream, slot: Slot) {
    let cancel = slot.cancel.clone();
    let id = shared.ids.fetch_add(1, Ordering::Relaxed);
    let met = tokio::select! {
        r = tokio::time::timeout(PROOF_TIME, meet(&shared, stream, id, &slot)) => r,
        () = cancel.notified() => { release_claim(&shared, id); return }
    };
    drop(slot);
    let Ok(Some(met)) = met else {
        // A claim made by a connection that did not get through is given back.
        release_claim(&shared, id);
        return;
    };
    serve(&shared, met).await;
}

/// From the first byte to a proven secret. Anything that is not right ends with `None` and
/// without one byte written, except that a handshake that has started is answered as TLS does.
async fn meet(shared: &Arc<Shared>, mut stream: TcpStream, id: u64, slot: &Slot) -> Option<Met> {
    let peer = stream.peer_addr().ok()?.ip();
    // The gate: not a ClientHello, or a name that is not the one the secret makes, gets no answer.
    let (head, name) = read_hello(&mut stream).await?;
    if !name.is_some_and(|n| same_bytes(n.as_bytes(), shared.sni.as_bytes())) {
        return None;
    }
    shared.admission.name_shown(slot.id);
    let start =
        LazyConfigAcceptor::new(Acceptor::default(), Replay { head, at: 0, io: stream }).await.ok()?;
    let mut tls = start.into_stream(shared.tls.clone()).await.ok()?;
    if !crypto::group_is_right(tls.get_ref().1.negotiated_key_exchange_group().map(|g| g.name())) {
        return None;
    }
    let exporter = crypto::exporter(tls.get_ref().1).ok()?;
    let hello = wire::read_frame(&mut tls, &[wire::HELLO], shared.offer.piece, Some(65), Some(PROOF_TIME))
        .await
        .ok()?;
    let proof: [u8; 32] = hello.body[..32].try_into().ok()?;
    let kind = hello.body[32];
    let carried: [u8; 32] = hello.body[33..65].try_into().ok()?;
    let zero = [0u8; 32];
    let (token, welcome_token) = match kind {
        0 => {
            if !same_bytes(&carried, &zero)
                || !same_bytes(
                    &proof,
                    &crypto::proof(Role::Receiver, &shared.secret, &zero, 0, &exporter, &zero),
                )
            {
                return None;
            }
            let fresh = crypto::random::<32>().ok()?;
            let mut g = shared.inner.lock().unwrap();
            // The secret was proven just now. A claim that the person has not accepted yet may
            // belong to a receiver whose PC went away without a goodbye: the one that proves the
            // secret now takes it over. After the yes nothing changes.
            if g.claim.as_ref().is_some_and(|c| c.accepted) {
                return None;
            }
            let replaced = g.claim.replace(Claim { token: fresh, first: id, accepted: false }).is_some();
            drop(g);
            if replaced {
                shared.taken_over.notify_waiters();
            }
            shared.state.send_replace(State::Claimed { from: peer });
            (zero, fresh)
        }
        1 => {
            let (token, accepted) = {
                let g = shared.inner.lock().unwrap();
                let c = g.claim.as_ref()?;
                (c.token, c.accepted)
            };
            if !accepted
                || !same_bytes(&carried, &token)
                || !same_bytes(
                    &proof,
                    &crypto::proof(Role::Receiver, &shared.secret, &token, 1, &exporter, &token),
                )
            {
                return None;
            }
            (token, zero)
        }
        _ => return None,
    };
    // From here the first connection owns the claim: if it fails before the offer is accepted,
    // the claim is given back (see `handle` and `first_exchange`).
    let live = Live::enter(shared, kind == 1)?;
    let mine = crypto::proof(
        Role::Sender,
        &shared.secret,
        &token,
        kind,
        &exporter,
        &(if kind == 0 { welcome_token } else { token }),
    );
    wire::write_frame(&mut tls, wire::WELCOME, &[&mine, &welcome_token]).await.ok()?;
    Some(Met { stream: tls, kind, id, _live: live })
}

/// How long the receiver has to put the whole file in its place after the verdict.
const PLACED_TIME: Duration = Duration::from_secs(30);

fn release_claim(shared: &Shared, id: u64) {
    let mut g = shared.inner.lock().unwrap();
    if g.claim.as_ref().is_some_and(|c| c.first == id && !c.accepted) {
        g.claim = None;
        drop(g);
        shared.state.send_replace(State::Waiting);
    }
}

async fn serve(shared: &Arc<Shared>, met: Met) {
    let Met { mut stream, kind, id, _live } = met;
    super::timeline::mark(if kind == 0 { "first connection proven" } else { "further connection proven" });
    if kind == 0 && !first_exchange(shared, &mut stream, id).await {
        return;
    }
    requests(shared, &mut stream).await;
}

/// The first receiver gets the offer and says yes or no. The person may take as long as the code lives.
async fn first_exchange<S: AsyncRead + AsyncWrite + Unpin>(shared: &Arc<Shared>, s: &mut S, id: u64) -> bool {
    let sent = wire::write_frame(s, wire::OFFER, &[&shared.offer.encode()]).await;
    let mut taken = std::pin::pin!(shared.taken_over.notified());
    taken.as_mut().enable();
    let answer = match sent {
        Ok(()) => tokio::select! {
            r = wire::read_frame(s, &[wire::ACCEPT, wire::DECLINE], shared.offer.piece, None, None) => r.ok(),
            // Another receiver proved the secret and took the claim: this one is not waited for.
            () = &mut taken => return false,
        },
        Err(_) => None,
    };
    match answer {
        Some(f) if f.ty == wire::ACCEPT => {
            let mut g = shared.inner.lock().unwrap();
            match g.claim.as_mut() {
                Some(c) if c.first == id => c.accepted = true,
                // The claim went to another receiver while the answer was on its way.
                _ => return false,
            }
            g.last_progress = Instant::now();
            drop(g);
            shared.state.send_replace(State::Sending { sent: 0, total: shared.offer.size });
            true
        }
        Some(_) => {
            // A receiver that lost the claim has no say any more.
            if shared.inner.lock().unwrap().claim.as_ref().is_some_and(|c| c.first == id) {
                shared.end(EndReason::Declined);
            }
            false
        }
        None => {
            release_claim(shared, id);
            false
        }
    }
}

async fn requests<S: AsyncRead + AsyncWrite + Unpin>(shared: &Arc<Shared>, s: &mut S) {
    let offer = &shared.offer;
    while let Ok(f) = wire::read_frame(s, &[wire::WANT, wire::DONE], offer.piece, None, Some(STALL)).await {
        if f.ty == wire::DONE {
            super::timeline::mark("check begins");
            let verdict = finish(shared, &f.body).await;
            super::timeline::mark("check done");
            let _ = wire::write_frame(s, wire::VERDICT, &[&[u8::from(verdict.is_none())]]).await;
            if let Some(reason) = verdict {
                shared.end(reason);
                return;
            }
            // Done is said when the other PC has put the file in its place, not before: until then
            // a full disk or a scanner there could still keep it from being a file.
            let placed = wire::read_frame(s, &[wire::PLACED], offer.piece, Some(0), Some(PLACED_TIME)).await;
            shared.end(if placed.is_ok() { EndReason::Done } else { EndReason::NotPlaced });
            return;
        }
        // A request is five bytes; the table of frames says so, and nothing here indexes a body.
        let Ok([what, a, b, c, d]) = <[u8; 5]>::try_from(&f.body[..]) else { return };
        let index = u32::from_be_bytes([a, b, c, d]);
        if what > wire::WANT_HASH || index >= offer.count() {
            return; // not something a receiver of this offer asks
        }
        let len = offer.piece_len(index);
        // Held until the last byte of the piece is written, so that what is in memory is what the
        // limit says; one piece at a time for each connection.
        let Ok(permit) = shared.budget.clone().acquire_many_owned(len.div_ceil(BUDGET_UNIT) as u32).await
        else {
            return;
        };
        let file_shared = shared.clone();
        let read = tokio::task::spawn_blocking(move || read_piece(&file_shared, index)).await;
        let Ok(Ok((data, hash))) = read else {
            shared.end(EndReason::FileChanged);
            return;
        };
        remember(shared, index, hash, what == wire::WANT_PIECE);
        let idx = index.to_be_bytes();
        let sent = if what == wire::WANT_PIECE {
            wire::write_frame_within(
                s,
                wire::PIECE,
                &[&idx, &hash, &data],
                wire::frame_budget(36 + data.len()),
            )
            .await
        } else {
            wire::write_frame(s, wire::HASH, &[&idx, &hash]).await
        };
        drop(data);
        drop(permit);
        if sent.is_err() {
            return;
        }
    }
}

/// A disk that sleeps: reads of the file called `sleepy.bin` wait until this long after the first one.
#[cfg(test)]
pub(super) static DISK_SLEEP: std::sync::Mutex<Option<(Duration, Option<Instant>)>> =
    std::sync::Mutex::new(None);

fn read_piece(shared: &Shared, index: u32) -> std::io::Result<(Vec<u8>, [u8; 32])> {
    #[cfg(test)]
    if shared.offer.name == "sleepy.bin" {
        let wake = DISK_SLEEP.lock().unwrap().as_mut().map(|(d, at)| *at.get_or_insert(Instant::now() + *d));
        if let Some(w) = wake {
            std::thread::sleep(w.saturating_duration_since(Instant::now()));
        }
    }
    if !shared.unchanged() {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    let mut buf = vec![0u8; shared.offer.piece_len(index)];
    read_exact_at(&shared.file, &mut buf, u64::from(index) * u64::from(shared.offer.piece))?;
    let hash = *blake3::hash(&buf).as_bytes();
    Ok((buf, hash))
}

fn remember(shared: &Shared, index: u32, hash: [u8; 32], piece: bool) {
    let mut g = shared.inner.lock().unwrap();
    g.hashes[index as usize] = Some(hash);
    g.last_progress = Instant::now();
    if piece {
        let was = g.sent;
        if !std::mem::replace(&mut g.given[index as usize], true) {
            g.sent += shared.offer.piece_len(index) as u64;
        }
        let total = shared.offer.size;
        let sent = g.sent;
        if was == 0 {
            super::timeline::mark("first piece read");
        }
        if was < total && sent == total {
            super::timeline::mark("every piece read once");
        }
        drop(g);
        shared.state.send_replace(State::Sending { sent, total });
    }
}

/// The receiver says what it believes the whole file hashes to; the sender reads what it has
/// not hashed yet and compares, and the file must be the one it started with. `None` is a whole
/// file; otherwise why not.
async fn finish(shared: &Arc<Shared>, theirs: &[u8]) -> Option<EndReason> {
    let missing: Vec<u32> = {
        let g = shared.inner.lock().unwrap();
        (0..shared.offer.count()).filter(|i| g.hashes[*i as usize].is_none()).collect()
    };
    for i in missing {
        let s = shared.clone();
        let Ok(Ok((_, h))) = tokio::task::spawn_blocking(move || read_piece(&s, i)).await else {
            return Some(EndReason::FileChanged);
        };
        shared.inner.lock().unwrap().hashes[i as usize] = Some(h);
    }
    let root = {
        let g = shared.inner.lock().unwrap();
        let mut hasher = blake3::Hasher::new();
        for h in g.hashes.iter().flatten() {
            hasher.update(h);
        }
        *hasher.finalize().as_bytes()
    };
    if !shared.unchanged() {
        Some(EndReason::FileChanged)
    } else if !same_bytes(&root, theirs) {
        Some(EndReason::NotWhole)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admission_keeps_two_per_address_and_drops_the_oldest_of_eight() {
        let a = Admission::default();
        let ip = |n: u8| IpAddr::from([127, 0, 0, n]);
        assert!(a.admit(ip(1)).is_some() && a.admit(ip(1)).is_some());
        assert!(a.admit(ip(1)).is_none(), "a third from one address is refused");
        for n in 2..=7u8 {
            assert!(a.admit(ip(n)).is_some());
        }
        assert_eq!(a.len(), MAX_PENDING);
        // The ninth: the oldest (the first of address 1) is told to go, the table stays at eight.
        let id_old = a.waiting.lock().unwrap()[0].id;
        assert!(a.admit(ip(8)).is_some());
        assert_eq!(a.len(), MAX_PENDING);
        assert!(a.waiting.lock().unwrap().iter().all(|x| x.id != id_old));
    }

    #[test]
    fn a_connection_that_showed_the_right_name_outlives_strangers() {
        let a = Admission::default();
        let ip = |n: u8| IpAddr::from([127, 0, 0, n]);
        let (honest, _) = a.admit(ip(1)).unwrap();
        a.name_shown(honest);
        for n in 2..=8u8 {
            assert!(a.admit(ip(n)).is_some());
        }
        // Fifty more strangers: the oldest of them goes each time, the honest one stays.
        for n in 9..=60u8 {
            assert!(a.admit(ip(n)).is_some());
            assert_eq!(a.len(), MAX_PENDING);
            assert!(a.waiting.lock().unwrap().iter().any(|x| x.id == honest));
        }
    }

    #[test]
    fn frames_and_time_limits_are_the_documented_ones() {
        assert_eq!((MAX_PENDING, MAX_PER_ADDRESS, PROOF_TIME), (8, 2, Duration::from_secs(5)));
        assert_eq!(CODE_LIFE, Duration::from_secs(900));
        assert_eq!(super::super::FRAME_TIME, Duration::from_secs(5));
    }
}
