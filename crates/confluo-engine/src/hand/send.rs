//! The sender: listens on the networks the person ticked, lets in one receiver, serves pieces.
//!
//! What the receiver can ask for, and nothing else: piece numbers (5 bytes) and the hash of a
//! piece, over a connection that has proven the secret (and, after the first, the token). The
//! sender reads the one file it opened, by offset. No name, path or length from the receiver is
//! ever used. Limits and where they are enforced:
//!
//! * connections waiting for a proof: [`MAX_PENDING`], [`MAX_PER_ADDRESS`], [`PROOF_TIME`] (`Admission`, `meet`)
//! * proven connections: [`MAX_CONNECTIONS`] (`Shared::enter`)
//! * a request frame: 5 bytes, whole within [`FRAME_TIME`] (`wire::read_frame`)
//! * pieces held in memory at once, over all connections: [`MAX_INFLIGHT`] (`Shared::budget`)
//! * the wait for a next request: the transfer's stall time; no progress for that long ends it
//! * the table of piece hashes: 32 bytes a piece, at most 2^20 pieces, so at most 32 MiB

use std::fs::File;
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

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
    FileChanged,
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
    state: watch::Sender<State>,
    budget: Arc<Semaphore>,
    admission: Admission,
    ids: AtomicU64,
}

/// A running offer. Dropping it closes every port.
pub struct Offering {
    code: Code,
    offer: Offer,
    state: watch::Receiver<State>,
    stop: Arc<Notify>,
    deadline: Instant,
    task: tokio::task::JoinHandle<()>,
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
            last_progress: Instant::now(),
            ending: None,
        }),
        offer: offer.clone(),
        end: Notify::new(),
        state: tx,
        budget: Arc::new(Semaphore::new(MAX_INFLIGHT / BUDGET_UNIT)),
        admission: Admission::default(),
        ids: AtomicU64::new(1),
    });
    STARTED.fetch_add(1, Ordering::Relaxed);
    let stop = Arc::new(Notify::new());
    let deadline = Instant::now() + cfg.life;
    let task = tokio::spawn(supervise(shared, listeners, cfg, stop.clone()));
    Ok(Offering { code, offer, state: rx, stop, deadline, task })
}

const BUDGET_UNIT: usize = 64 * 1024;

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
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    let reason = loop {
        tokio::select! {
            () = &mut life => break EndReason::Expired,
            () = stop.notified() => break EndReason::Stopped,
            () = shared.end.notified() => {
                if let Some(r) = shared.inner.lock().unwrap().ending { break r }
            }
            _ = tick.tick() => {
                let g = shared.inner.lock().unwrap();
                if g.claim.as_ref().is_some_and(|c| c.accepted) && g.last_progress.elapsed() > cfg.stall {
                    break EndReason::Stalled;
                }
            }
        }
    };
    // Close the ports first; only then say it ended, so that whoever sees the state can rely on it.
    set.shutdown().await;
    shared.state.send_replace(State::Ended(reason));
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
                let Some(slot) = shared.enter(peer.ip()) else { continue };
                let shared = shared.clone();
                conns.spawn(handle(shared, stream, peer, slot));
            }
            // Finished connections are collected so that the set does not grow.
            Some(_) = conns.join_next(), if !conns.is_empty() => {}
        }
    }
}

/// Connections that have been accepted and have not proven the secret yet.
#[derive(Default)]
struct Admission {
    waiting: Mutex<Vec<(u64, IpAddr, Arc<Notify>)>>,
    next: AtomicU64,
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
        if w.iter().filter(|(_, a, _)| *a == ip).count() >= MAX_PER_ADDRESS {
            return None;
        }
        if w.len() >= MAX_PENDING {
            let (_, _, oldest) = w.remove(0);
            oldest.notify_one();
        }
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let cancel = Arc::new(Notify::new());
        w.push((id, ip, cancel.clone()));
        Some((id, cancel))
    }

    fn leave(&self, id: u64) {
        self.waiting.lock().unwrap().retain(|(i, _, _)| *i != id);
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

type Tls = tokio_rustls::server::TlsStream<TcpStream>;

struct Met {
    stream: Tls,
    kind: u8,
    id: u64,
    _live: Live,
}

async fn handle(shared: Arc<Shared>, stream: TcpStream, peer: SocketAddr, slot: Slot) {
    let cancel = slot.cancel.clone();
    let id = shared.ids.fetch_add(1, Ordering::Relaxed);
    let met = tokio::select! {
        r = tokio::time::timeout(PROOF_TIME, meet(&shared, stream, peer.ip(), id)) => r,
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
async fn meet(shared: &Arc<Shared>, stream: TcpStream, peer: IpAddr, id: u64) -> Option<Met> {
    let start = LazyConfigAcceptor::new(Acceptor::default(), stream).await.ok()?;
    // The gate: a name that is not the one the secret makes gets no answer at all.
    let named =
        start.client_hello().server_name().is_some_and(|n| same_bytes(n.as_bytes(), shared.sni.as_bytes()));
    if !named {
        return None;
    }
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
            if g.claim.is_some() {
                return None;
            }
            g.claim = Some(Claim { token: fresh, first: id, accepted: false });
            drop(g);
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
    if kind == 0 && !first_exchange(shared, &mut stream, id).await {
        return;
    }
    requests(shared, &mut stream).await;
}

/// The first receiver gets the offer and says yes or no. The person may take as long as the code lives.
async fn first_exchange(shared: &Arc<Shared>, s: &mut Tls, id: u64) -> bool {
    let sent = wire::write_frame(s, wire::OFFER, &[&shared.offer.encode()]).await;
    let answer = match sent {
        Ok(()) => {
            wire::read_frame(s, &[wire::ACCEPT, wire::DECLINE], shared.offer.piece, None, None).await.ok()
        }
        Err(_) => None,
    };
    match answer {
        Some(f) if f.ty == wire::ACCEPT => {
            let mut g = shared.inner.lock().unwrap();
            if let Some(c) = g.claim.as_mut() {
                c.accepted = true;
            }
            g.last_progress = Instant::now();
            drop(g);
            shared.state.send_replace(State::Sending { sent: 0, total: shared.offer.size });
            true
        }
        Some(_) => {
            shared.end(EndReason::Declined);
            false
        }
        None => {
            release_claim(shared, id);
            false
        }
    }
}

async fn requests(shared: &Arc<Shared>, s: &mut Tls) {
    let offer = &shared.offer;
    while let Ok(f) = wire::read_frame(s, &[wire::WANT, wire::DONE], offer.piece, None, Some(STALL)).await {
        if f.ty == wire::DONE {
            let ok = finish(shared, &f.body).await;
            let _ = wire::write_frame(s, wire::VERDICT, &[&[u8::from(ok)]]).await;
            shared.end(if ok { EndReason::Done } else { EndReason::FileChanged });
            return;
        }
        let (what, index) = (f.body[0], u32::from_be_bytes([f.body[1], f.body[2], f.body[3], f.body[4]]));
        if what > wire::WANT_HASH || index >= offer.count() {
            return; // not something a receiver of this offer asks
        }
        let len = offer.piece_len(index);
        let Ok(permit) = shared.budget.clone().acquire_many_owned(len.div_ceil(BUDGET_UNIT) as u32).await
        else {
            return;
        };
        let file_shared = shared.clone();
        let read = tokio::task::spawn_blocking(move || read_piece(&file_shared, index)).await;
        drop(permit);
        let Ok(Ok((data, hash))) = read else {
            shared.end(EndReason::FileChanged);
            return;
        };
        remember(shared, index, hash, what == wire::WANT_PIECE);
        let idx = index.to_be_bytes();
        let sent = if what == wire::WANT_PIECE {
            wire::write_frame(s, wire::PIECE, &[&idx, &hash, &data]).await
        } else {
            wire::write_frame(s, wire::HASH, &[&idx, &hash]).await
        };
        if sent.is_err() {
            return;
        }
    }
}

fn read_piece(shared: &Shared, index: u32) -> std::io::Result<(Vec<u8>, [u8; 32])> {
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
        g.sent = (g.sent + shared.offer.piece_len(index) as u64).min(shared.offer.size);
        let total = shared.offer.size;
        let sent = g.sent;
        drop(g);
        shared.state.send_replace(State::Sending { sent, total });
    }
}

/// The receiver says what it believes the whole file hashes to; the sender reads what it has
/// not hashed yet and compares, and the file must be the one it started with.
async fn finish(shared: &Arc<Shared>, theirs: &[u8]) -> bool {
    let missing: Vec<u32> = {
        let g = shared.inner.lock().unwrap();
        (0..shared.offer.count()).filter(|i| g.hashes[*i as usize].is_none()).collect()
    };
    for i in missing {
        let s = shared.clone();
        let Ok(Ok((_, h))) = tokio::task::spawn_blocking(move || read_piece(&s, i)).await else {
            return false;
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
    shared.unchanged() && same_bytes(&root, theirs)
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
        let id_old = a.waiting.lock().unwrap()[0].0;
        assert!(a.admit(ip(8)).is_some());
        assert_eq!(a.len(), MAX_PENDING);
        assert!(a.waiting.lock().unwrap().iter().all(|(i, _, _)| *i != id_old));
    }

    #[test]
    fn frames_and_time_limits_are_the_documented_ones() {
        assert_eq!((MAX_PENDING, MAX_PER_ADDRESS, PROOF_TIME), (8, 2, Duration::from_secs(5)));
        assert_eq!(CODE_LIFE, Duration::from_secs(900));
        assert_eq!(super::super::FRAME_TIME, Duration::from_secs(5));
    }
}
