//! The receiver: dials the addresses in the code, proves the secret, shows the offer, takes pieces.
//!
//! Everything that arrives is checked before it is used: the offer against its limits, each piece
//! against its own hash (and its index against the request it answers), the whole against the
//! hash over all piece hashes, which the sender checks too. Nothing a sender says is used as a path:
//! the name goes through the cleaner the downloads use, and the file is made in the folder the
//! person chose, never over a file that is there.
//!
//! Limits here: reaching the sender [`REACH_TIME`]; one piece frame as large as the offer's piece
//! size and not larger; [`MAX_DEPTH`] requests on a connection; a dead connection after
//! [`LINK_IDLE`], and a lane gives up after [`LANE_RETRY`] without a connection.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpSocket, TcpStream};
use tokio::sync::{Notify, watch};
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::ClientConfig;

use super::crypto::{self, Role};
use super::wire::{self, Frame, Offer, WireError};
use super::{Code, Error, Result, same_bytes};
use super::{LINK_IDLE, MAX_CONNECTIONS, MAX_DEPTH, PROOF_TIME, REACH_TIME, STALL};
use crate::disk::{self, DiskWriter};
use crate::name;
use crate::ranges::RangeSet;

/// A lane gives up when it has had no connection for this long.
pub const LANE_RETRY: Duration = Duration::from_secs(4);
const CONNECT_TIMEOUT: Duration = Duration::from_millis(1500);
const LIST_MAGIC: &[u8; 5] = b"CHND\x01";

/// Which of this PC's networks a connection leaves through.
#[derive(Debug, Clone)]
pub enum Via {
    /// Let the system choose.
    Default,
    /// From this local address (tests; one 127.0.0.x for each pretend network).
    Source(IpAddr),
    /// Pinned to one network interface.
    Interface(confluo_net::BindSpec),
}

impl Via {
    pub fn label(&self) -> String {
        match self {
            Via::Default => "system".into(),
            Via::Source(ip) => ip.to_string(),
            Via::Interface(b) => b.name.clone(),
        }
    }

    fn supports(&self, to: &SocketAddr) -> bool {
        match self {
            Via::Default => true,
            Via::Source(ip) => ip.is_ipv4() == to.is_ipv4(),
            Via::Interface(b) => b.supports(to),
        }
    }
}

pub struct ReceiveOptions {
    pub dir: PathBuf,
    pub via: Vec<Via>,
    /// Connections for each pair of networks.
    pub lanes: usize,
    pub progress: Option<watch::Sender<Progress>>,
    pub cancel: Option<watch::Receiver<bool>>,
    #[doc(hidden)]
    pub client: Option<Arc<ClientConfig>>,
}

impl ReceiveOptions {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir, via: vec![Via::Default], lanes: 3, progress: None, cancel: None, client: None }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct LaneInfo {
    pub network: String,
    pub address: String,
    pub bytes: u64,
    pub alive: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Progress {
    pub total: u64,
    pub done: u64,
    pub lanes: Vec<LaneInfo>,
}

/// What the person is shown before saying yes: the cleaned name, never the raw one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asked {
    pub name: String,
    pub size: u64,
    pub pieces: u32,
    /// Free bytes in the folder, if the system says.
    pub free: Option<u64>,
    /// What the name claims the file is ("a picture"), if it claims anything.
    pub claims: Option<&'static str>,
    /// The same as a word for a window to put in its own language (`picture`, `document`, ...).
    pub claim_code: Option<&'static str>,
    /// What the name alone gives away: a program or shortcut ending behind a harmless one.
    pub notices: Vec<crate::mismatch::Notice>,
    /// What the check after arrival will do.
    pub check: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Accept,
    Decline,
}

#[derive(Debug, Clone)]
pub struct Received {
    pub path: PathBuf,
    pub size: u64,
    /// What was and was not checked, in a sentence.
    pub record: String,
    /// What to tell the person about the file: a program behind the name of a picture, document,
    /// archive or film, a name that hides a program ending, and a look that could not be made.
    /// Empty only when it was looked at and nothing was found.
    pub notices: Vec<crate::mismatch::Notice>,
    /// The key exchange the connections used.
    pub group: String,
}

pub const CHECK_WORDS: &str = "When it has arrived, Confluo looks inside the file and tells you if it is not what its name says. \
It is marked as coming from another PC, so Windows asks before running it.";
pub const RECORD: &str = "Came from another PC by Hand over. Every piece matched what the sender read from its file; \
nobody's signature checked who made the file.";

/// The name that is safe to create, whatever the sender wrote.
pub fn clean_name(raw: &str) -> String {
    name::sanitize(raw)
}

pub(super) enum Dial {
    /// Not reached: no route, refused, timed out.
    Reach,
    /// Reached, but the proof, the key exchange or the answer was not right.
    Refused,
}

pub(super) type Client = tokio_rustls::client::TlsStream<TcpStream>;

pub(super) struct Pair {
    pub via: Via,
    pub addr: SocketAddr,
}

async fn tcp(via: &Via, to: SocketAddr) -> std::io::Result<TcpStream> {
    match via {
        Via::Default => confluo_net::connect(None, to, CONNECT_TIMEOUT).await,
        Via::Interface(b) => confluo_net::connect(Some(b), to, CONNECT_TIMEOUT).await,
        Via::Source(ip) => {
            let socket = confluo_net::bound_socket(None, &to)?;
            socket.bind(&SocketAddr::new(*ip, 0).into())?;
            let socket = TcpSocket::from_std_stream(socket.into());
            tokio::time::timeout(CONNECT_TIMEOUT, socket.connect(to))
                .await
                .map_err(|_| std::io::Error::from(std::io::ErrorKind::TimedOut))?
        }
    }
}

/// One connection: TCP, TLS 1.3 with the hybrid key exchange, the proof both ways. `token` is
/// `None` for the first connection of the transfer; it returns the token the sender gave.
pub(super) async fn dial(
    pair: &Pair,
    code: &Code,
    cfg: &Arc<ClientConfig>,
    token: Option<[u8; 32]>,
) -> std::result::Result<(Client, [u8; 32]), Dial> {
    let stream = tcp(&pair.via, pair.addr).await.map_err(|_| Dial::Reach)?;
    let name = crypto::dns_name(&crypto::server_name(code.secret())).map_err(|_| Dial::Refused)?;
    let mut tls = tokio::time::timeout(PROOF_TIME, TlsConnector::from(cfg.clone()).connect(name, stream))
        .await
        .map_err(|_| Dial::Reach)?
        .map_err(|_| Dial::Refused)?;
    if !crypto::group_is_right(tls.get_ref().1.negotiated_key_exchange_group().map(|g| g.name())) {
        return Err(Dial::Refused);
    }
    let exporter = crypto::exporter(tls.get_ref().1).map_err(|_| Dial::Refused)?;
    let (kind, key_token) = match token {
        None => (0u8, [0u8; 32]),
        Some(t) => (1, t),
    };
    let proof = crypto::proof(Role::Receiver, code.secret(), &key_token, kind, &exporter, &key_token);
    wire::write_frame(&mut tls, wire::HELLO, &[&proof, &[kind], &key_token])
        .await
        .map_err(|_| Dial::Reach)?;
    let welcome = wire::read_frame(&mut tls, &[wire::WELCOME], 0, Some(64), Some(PROOF_TIME))
        .await
        .map_err(|_| Dial::Refused)?;
    let carried: [u8; 32] = welcome.body[32..64].try_into().map_err(|_| Dial::Refused)?;
    let got_token = if kind == 0 { carried } else { key_token };
    let expected = crypto::proof(Role::Sender, code.secret(), &key_token, kind, &exporter, &got_token);
    if !same_bytes(&expected, &welcome.body[..32]) || (kind == 0 && same_bytes(&carried, &[0u8; 32])) {
        return Err(Dial::Refused);
    }
    Ok((tls, got_token))
}

/// Every pair of (this PC's network, address in the code) that can work, tried one after the other
/// 250 ms apart until one connects, for at most [`REACH_TIME`].
async fn first_connection(
    pairs: &[Pair],
    code: &Code,
    cfg: &Arc<ClientConfig>,
) -> Result<(usize, Client, [u8; 32])> {
    let deadline = Instant::now() + REACH_TIME;
    let mut refusals = 0u32;
    let mut set = tokio::task::JoinSet::new();
    let mut next = 0usize;
    let mut round = 0usize;
    loop {
        if next < pairs.len() * 8 && set.len() < pairs.len() {
            let i = next % pairs.len();
            let (code, cfg) = (code.clone(), cfg.clone());
            let pair = Pair { via: pairs[i].via.clone(), addr: pairs[i].addr };
            set.spawn(async move { (i, dial(&pair, &code, &cfg, None).await) });
            next += 1;
            round += 1;
        }
        let wait = deadline.saturating_duration_since(Instant::now()).min(Duration::from_millis(250));
        if wait.is_zero() {
            break;
        }
        match tokio::time::timeout(wait, set.join_next()).await {
            Ok(Some(Ok((i, Ok((tls, token)))))) => return Ok((i, tls, token)),
            Ok(Some(Ok((_, Err(Dial::Refused))))) => {
                // A refusal does not change by asking again; a connection dropped to make room
                // for another is told apart by trying a few times.
                refusals += 1;
                if refusals >= 3 {
                    return Err(Error::Refused);
                }
            }
            Ok(Some(_)) => tokio::time::sleep(Duration::from_millis(150)).await,
            Ok(None) | Err(_) => {}
        }
        let _ = round;
    }
    Err(Error::Unreachable)
}

/// What the receiver knows of one lane: how fast it brings bytes now and how many bytes it has been asked for.
#[derive(Clone, Copy, Default)]
struct Book {
    /// Bytes a second, from the last pieces; 0 until a piece has come.
    rate: f64,
    /// Bytes asked for on this lane that have not arrived.
    queued: u64,
}

/// Longest a lane's asked pieces are allowed to take to arrive. A lane asks ahead by its rate times this.
const AHEAD: Duration = Duration::from_millis(500);
/// A copy asked for again must be expected to come this much sooner than the first one.
const END_MARGIN: Duration = Duration::from_millis(100);

/// The pieces still to ask for, the ones asked for, and the ones that have arrived.
struct Pile {
    todo: VecDeque<u32>,
    /// Piece, then for each lane that was asked for it: the lane and when it is expected to arrive.
    flight: HashMap<u32, Vec<(usize, Instant)>>,
    have: Vec<bool>,
    /// A copy of the piece is being written, or was: no second copy is written into the file.
    claimed: Vec<bool>,
    hashes: Vec<[u8; 32]>,
    left: u32,
    lanes: Vec<Book>,
    piece: u64,
    size: u64,
}

impl Pile {
    fn new(offer: &Offer, lanes: usize) -> Self {
        let count = offer.count();
        Self {
            todo: (0..count).collect(),
            flight: HashMap::new(),
            have: vec![false; count as usize],
            claimed: vec![false; count as usize],
            hashes: vec![[0; 32]; count as usize],
            left: count,
            lanes: vec![Book::default(); lanes],
            piece: u64::from(offer.piece),
            size: offer.size,
        }
    }

    fn len(&self, i: u32) -> u64 {
        (self.size - u64::from(i) * self.piece).min(self.piece)
    }

    /// How many pieces a lane asks for ahead: what it brings in [`AHEAD`], at least two so that the
    /// next one is on its way while one arrives, at most [`MAX_DEPTH`].
    fn depth(&self, lane: usize) -> usize {
        let r = self.lanes[lane].rate;
        if r <= 0.0 {
            return 2;
        }
        ((r * AHEAD.as_secs_f64() / self.piece as f64).ceil() as usize).clamp(2, MAX_DEPTH)
    }

    /// When a piece of `len` bytes asked for now on this lane is expected; `None` while its rate is unknown.
    fn eta(&self, lane: usize, len: u64) -> Option<Instant> {
        let b = self.lanes[lane];
        (b.rate > 0.0).then(|| Instant::now() + Duration::from_secs_f64((b.queued + len) as f64 / b.rate))
    }

    /// The next piece for a lane. New ones first. When nothing is new, the end game: a piece that
    /// another lane holds, if this lane is expected to bring it clearly sooner than they do; the first
    /// whole copy wins and the other is dropped on arrival (`claim`).
    fn take(&mut self, lane: usize) -> Option<u32> {
        let now = Instant::now();
        let pick = if let Some(i) = self.todo.pop_front() {
            i
        } else {
            let pick = self
                .flight
                .iter()
                .filter(|(_, v)| !v.iter().any(|(l, _)| *l == lane))
                .filter_map(|(i, v)| {
                    let mine = self.eta(lane, self.len(*i))?;
                    // The soonest of theirs; one that is overdue is slower than it was expected to be.
                    let theirs =
                        v.iter()
                            .map(|(_, due)| {
                                if *due > now {
                                    *due
                                } else {
                                    now + (now - *due) + Duration::from_millis(200)
                                }
                            })
                            .min()?;
                    let gain = theirs.checked_duration_since(mine)?;
                    (gain > END_MARGIN).then_some((*i, gain))
                })
                .max_by_key(|(_, g)| *g)?;
            pick.0
        };
        let due = self.eta(lane, self.len(pick)).unwrap_or(now + Duration::from_secs(1));
        self.flight.entry(pick).or_default().push((lane, due));
        self.lanes[lane].queued += self.len(pick);
        Some(pick)
    }

    /// A piece asked for on this lane has come (or its copy was dropped): the lane no longer holds it,
    /// and its rate is what the bytes brought over the time they took.
    fn arrived(&mut self, lane: usize, i: u32, took: Duration) {
        let len = self.len(i);
        let b = &mut self.lanes[lane];
        b.queued = b.queued.saturating_sub(len);
        let sample = len as f64 / took.as_secs_f64().max(0.001);
        b.rate = if b.rate <= 0.0 { sample } else { (b.rate + sample) / 2.0 };
        if let Some(v) = self.flight.get_mut(&i) {
            v.retain(|(l, _)| *l != lane);
            if v.is_empty() {
                self.flight.remove(&i);
            }
        }
    }

    /// Whether this copy is the one to write: nobody has written or is writing the piece.
    fn claim(&mut self, i: u32) -> bool {
        if self.have[i as usize] || self.claimed[i as usize] {
            return false;
        }
        self.claimed[i as usize] = true;
        true
    }

    /// Pieces the disk does not hold whole (after a sync) are wanted again; returns the bytes taken back.
    fn requeue(&mut self, offer: &Offer, durable: &RangeSet) -> u64 {
        let mut lost = 0;
        for i in 0..offer.count() {
            let at = u64::from(i) * u64::from(offer.piece);
            let len = offer.piece_len(i) as u64;
            if self.have[i as usize] && !durable.contains(at, at + len) {
                self.have[i as usize] = false;
                self.claimed[i as usize] = false;
                self.left += 1;
                self.todo.push_back(i);
                lost += len;
            }
        }
        lost
    }

    fn finish(&mut self, i: u32, hash: [u8; 32]) -> bool {
        if self.have[i as usize] {
            return false;
        }
        self.have[i as usize] = true;
        self.hashes[i as usize] = hash;
        self.left -= 1;
        self.flight.remove(&i);
        true
    }

    /// A lane is gone: what it had asked for and nobody else has goes back on the pile.
    fn lost(&mut self, lane: usize) {
        self.lanes[lane].queued = 0;
        let mut back = Vec::new();
        for (i, v) in &mut self.flight {
            v.retain(|(l, _)| *l != lane);
            if v.is_empty() {
                back.push(*i);
            }
        }
        for i in back {
            self.flight.remove(&i);
            if !self.have[i as usize] {
                self.todo.push_front(i);
            }
        }
    }
}

struct Run {
    code: Code,
    cfg: Arc<ClientConfig>,
    offer: Offer,
    token: [u8; 32],
    pile: Mutex<Pile>,
    changed: Notify,
    writer: DiskWriter,
    done: AtomicU64,
    lane_bytes: Vec<AtomicU64>,
    lane_alive: Vec<std::sync::atomic::AtomicBool>,
    /// For the timeline: pieces, and microseconds since `t0` of the connection and of the last piece, for each lane.
    lane_pieces: Vec<AtomicU64>,
    lane_up: Vec<AtomicU64>,
    lane_last: Vec<AtomicU64>,
    /// Second copies that came and were dropped (the end game).
    dropped: AtomicU64,
    t0: Instant,
    corrupt: std::sync::atomic::AtomicBool,
    /// The first error the disk gave: it ends the transfer at once.
    fatal: Mutex<Option<(std::io::ErrorKind, String)>>,
}

impl Run {
    fn all_done(&self) -> bool {
        self.pile.lock().unwrap().left == 0
    }
}

/// Dials the code, asks `decide` about the offer, and fetches the file into `opts.dir`. When the
/// person stops it (`opts.cancel`), the part and its list are removed, as a stopped download's are.
pub async fn receive<F, Fut>(code: &Code, opts: ReceiveOptions, decide: F) -> Result<Received>
where
    F: FnOnce(Asked) -> Fut,
    Fut: Future<Output = Decision>,
{
    run(code, opts, decide).await
}

type Cancel = Option<watch::Receiver<bool>>;

/// Resolves when the person has stopped the transfer; never when there is nobody to stop it.
async fn stopped(c: &mut Cancel) {
    match c {
        Some(c) => loop {
            if *c.borrow_and_update() {
                return;
            }
            if c.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
        },
        None => std::future::pending().await,
    }
}

/// Runs `f` unless the person stops first.
async fn unless_stopped<T>(c: &mut Cancel, f: impl Future<Output = T>) -> Result<T> {
    tokio::select! {
        v = f => Ok(v),
        () = stopped(c) => Err(Error::Stopped),
    }
}

/// A connection that breaks is "gone"; a frame that is not allowed is a breach of the protocol.
fn wire_error(e: WireError) -> Error {
    if e == WireError::Bad { Error::Protocol } else { Error::Gone }
}

/// A disk that stops is said as it is: a full one has its own words, and nothing dials again.
fn disk_failure(kind: std::io::ErrorKind, message: String) -> Error {
    if kind == std::io::ErrorKind::StorageFull {
        Error::NoSpace
    } else {
        Error::Disk(std::io::Error::new(kind, message))
    }
}

async fn run<F, Fut>(code: &Code, opts: ReceiveOptions, decide: F) -> Result<Received>
where
    F: FnOnce(Asked) -> Fut,
    Fut: Future<Output = Decision>,
{
    super::timeline::mark("receive: begin");
    let mut cancel = opts.cancel.clone();
    let cfg = match &opts.client {
        Some(c) => c.clone(),
        None => crypto::client_config()?,
    };
    let vias = if opts.via.is_empty() { vec![Via::Default] } else { opts.via.clone() };
    let pairs: Vec<Pair> = vias
        .iter()
        .flat_map(|v| code.addrs().iter().map(move |a| Pair { via: v.clone(), addr: *a }))
        .filter(|p| p.via.supports(&p.addr))
        .collect();
    if pairs.is_empty() {
        return Err(Error::Unreachable);
    }
    let (first_pair, mut first, token) =
        unless_stopped(&mut cancel, first_connection(&pairs, code, &cfg)).await??;
    super::timeline::mark("first connection: TLS and proof done");
    // The offer: limits first, then the person.
    let frame =
        unless_stopped(&mut cancel, wire::read_frame(&mut first, &[wire::OFFER], 0, None, Some(PROOF_TIME)))
            .await?
            .map_err(wire_error)?;
    let offer = Offer::parse(&frame.body)?;
    super::timeline::mark("offer read");
    let clean = clean_name(&offer.name);
    let free = disk::free_space(&opts.dir);
    let asked = Asked {
        name: clean.clone(),
        size: offer.size,
        pieces: offer.count(),
        free,
        claims: crate::mismatch::claim_of(&clean).map(|c| c.words()),
        claim_code: crate::mismatch::claim_of(&clean).map(|c| c.code()),
        notices: crate::mismatch::notices_of_name(&clean),
        check: CHECK_WORDS,
    };
    if free.is_some_and(|f| f < offer.size) && !resumable(&opts.dir, &clean, &offer) {
        let _ = wire::write_frame(&mut first, wire::DECLINE, &[]).await;
        return Err(Error::NoSpace);
    }
    // While the person reads the offer, the connection may break: that is "gone", not a breach.
    let answer = unless_stopped(&mut cancel, decide(asked)).await?;
    if answer == Decision::Decline {
        let _ = wire::write_frame(&mut first, wire::DECLINE, &[]).await;
        return Err(Error::Declined);
    }
    // From the yes until the end the PC stays awake.
    let _awake = crate::awake::keep();
    std::fs::create_dir_all(&opts.dir)?;
    let part = Part::open(&opts.dir, &clean, &offer)?;
    if wire::write_frame(&mut first, wire::ACCEPT, &[]).await.is_err() {
        part.remove_if_empty();
        return Err(Error::Gone);
    }
    super::timeline::mark("accepted");
    let result =
        transfer(code, &cfg, &opts, &pairs, first_pair, first, token, offer.clone(), &part, &mut cancel)
            .await;
    match result {
        Ok(done) => {
            finish(code, &cfg, &pairs, first_pair, token, &offer, done, part, &opts.dir, &mut cancel).await
        }
        Err(e) => {
            // A piece that arrived wrong was never written. The pieces that were checked and are
            // on the disk stay (and are listed), so the next code fetches only the rest.
            let verified =
                read_list(&list_path(&part.dir, &part.name), &offer).is_some_and(|l| !l.is_empty());
            if matches!(e, Error::Stopped | Error::Declined) || (matches!(e, Error::Corrupt) && !verified) {
                part.remove();
            }
            Err(e)
        }
    }
}

fn resumable(dir: &Path, clean: &str, offer: &Offer) -> bool {
    read_list(&list_path(dir, clean), offer).is_some() && name::part_path(dir, clean).exists()
}

fn list_path(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}.confluo-hand"))
}

/// The list of verified pieces beside a part file, for resuming. It says which pieces to check
/// again, never which are good: each is hashed and compared with the sender's answer first.
/// At most 21 + 36 * 2^20 bytes; anything else is ignored.
fn read_list(path: &Path, offer: &Offer) -> Option<Vec<(u32, [u8; 32])>> {
    let meta = std::fs::metadata(path).ok()?;
    if meta.len() > 21 + 36 * (1 << 20) {
        return None;
    }
    parse_list(&std::fs::read(path).ok()?, offer)
}

fn parse_list(b: &[u8], offer: &Offer) -> Option<Vec<(u32, [u8; 32])>> {
    if b.len() < 21 || &b[..5] != LIST_MAGIC {
        return None;
    }
    let piece = u32::from_be_bytes(b[5..9].try_into().ok()?);
    let size = u64::from_be_bytes(b[9..17].try_into().ok()?);
    let n = u32::from_be_bytes(b[17..21].try_into().ok()?) as usize;
    if piece != offer.piece || size != offer.size || n > offer.count() as usize || b.len() != 21 + n * 36 {
        return None;
    }
    let mut out = Vec::with_capacity(n);
    for e in b[21..].as_chunks::<36>().0 {
        let i = u32::from_be_bytes(e[..4].try_into().ok()?);
        if i >= offer.count() {
            return None;
        }
        out.push((i, e[4..].try_into().ok()?));
    }
    Some(out)
}

fn write_list(path: &Path, offer: &Offer, have: &[(u32, [u8; 32])]) -> std::io::Result<()> {
    let b = encode_list(offer, have);
    let tmp = path.with_extension("confluo-hand.tmp");
    std::fs::write(&tmp, b)?;
    disk::replace_file(&tmp, path)
}

fn encode_list(offer: &Offer, have: &[(u32, [u8; 32])]) -> Vec<u8> {
    let mut b = Vec::with_capacity(21 + have.len() * 36);
    b.extend_from_slice(LIST_MAGIC);
    b.extend_from_slice(&offer.piece.to_be_bytes());
    b.extend_from_slice(&offer.size.to_be_bytes());
    b.extend_from_slice(&(have.len() as u32).to_be_bytes());
    for (i, h) in have {
        b.extend_from_slice(&i.to_be_bytes());
        b.extend_from_slice(h);
    }
    b
}

/// For the fuzzers: any bytes beside a part either are refused or are a list that reads back as
/// itself, with every index inside the file.
#[doc(hidden)]
pub fn fuzz_list(data: &[u8]) {
    // The offer comes from the header of the input when it makes a valid one, so that the
    // parser is reached past its first check.
    let size = data.get(9..17).and_then(|b| b.try_into().ok()).map_or(5 << 20, u64::from_be_bytes);
    let Ok(offer) = Offer::new("a.bin".into(), size) else { return };
    if let Some(list) = parse_list(data, &offer) {
        assert!(list.len() <= offer.count() as usize && list.iter().all(|(i, _)| *i < offer.count()));
        assert_eq!(parse_list(&encode_list(&offer, &list), &offer), Some(list));
    }
}

/// For the fuzzers: whatever a sender that has proven the secret sends after a request, the
/// receiver's use of it returns, and every piece it counts as there is on the disk, whole.
#[doc(hidden)]
pub fn fuzz_lane(data: &[u8]) {
    thread_local! {
        static RT: tokio::runtime::Runtime =
            tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
        static FILE: std::fs::File = {
            let dir = std::env::temp_dir().join(format!("hand-fuzz-lane-{}", std::process::id()));
            std::fs::create_dir_all(&dir).expect("dir");
            let f = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(true)
                .open(dir.join("p"))
                .expect("file");
            f.set_len(FUZZ_PIECE + 10).expect("size");
            f
        };
    }
    RT.with(|rt| {
        rt.block_on(async {
            let file = FILE.with(|f| f.try_clone().expect("clone"));
            // Two pieces: a whole one and a short one at the end. Small ones: what is tried is how a lane
            // meets a frame, and the size of the piece does not change that; a megabyte per run would
            // make the fuzzer slow by hashing and writing.
            let offer = Offer { name: "a.bin".into(), size: FUZZ_PIECE + 10, piece: FUZZ_PIECE as u32 };
            let count = offer.count();
            let run = Arc::new(Run {
                code: Code::new([1; 16], vec!["127.0.0.1:9".parse().expect("address")]).expect("code"),
                cfg: crypto::client_config().expect("config"),
                offer: offer.clone(),
                token: [2; 32],
                pile: Mutex::new(Pile::new(&offer, 1)),
                changed: Notify::new(),
                writer: DiskWriter::start(file.try_clone().expect("clone"), RangeSet::new()),
                done: AtomicU64::new(0),
                lane_bytes: vec![AtomicU64::new(0)],
                lane_alive: vec![std::sync::atomic::AtomicBool::new(true)],
                lane_pieces: vec![AtomicU64::new(0)],
                lane_up: vec![AtomicU64::new(u64::MAX)],
                lane_last: vec![AtomicU64::new(0)],
                dropped: AtomicU64::new(0),
                t0: Instant::now(),
                corrupt: std::sync::atomic::AtomicBool::new(false),
                fatal: Mutex::new(None),
            });
            // Frames of the right shape, spoiled as the first bytes of the input say (a wrong index,
            // a wrong hash, a cut), then the raw input: the lane meets both.
            let mut input = Vec::new();
            for want in 0..count {
                let ctl = data.get(want as usize).copied().unwrap_or(0);
                let len = offer.piece_len(want);
                let seed = data.get(3..).filter(|d| !d.is_empty()).unwrap_or(&[0]);
                let body: Vec<u8> = (0..len).map(|k| seed[k % seed.len()] ^ (k as u8)).collect();
                let index = if ctl & 1 != 0 { want ^ (1 + u32::from(ctl >> 4)) } else { want };
                let mut hash = *blake3::hash(&body).as_bytes();
                if ctl & 2 != 0 {
                    hash[usize::from(ctl >> 2) % 32] ^= 1;
                }
                input.push(wire::PIECE);
                input.extend_from_slice(&((36 + len) as u32).to_be_bytes());
                input.extend_from_slice(&index.to_be_bytes());
                input.extend_from_slice(&hash);
                input.extend_from_slice(&body);
                if ctl & 4 != 0 {
                    input.truncate(input.len() - 1 - usize::from(ctl >> 3));
                    break;
                }
            }
            input.extend_from_slice(data);
            let mut io = super::send::FuzzIo::new(&input);
            let _ = tokio::time::timeout(Duration::from_secs(2), serve_lane(&run, 0, &mut io)).await;
            let durable = run.writer.sync().await.expect("sync");
            for (i, hash) in verified(&run, None) {
                let at = u64::from(i) * u64::from(offer.piece);
                assert!(
                    durable.contains(at, at + offer.piece_len(i) as u64),
                    "piece {i} is counted, not written"
                );
                let mut buf = vec![0u8; offer.piece_len(i)];
                super::read_exact_at(&file, &mut buf, at).expect("read");
                assert_eq!(blake3::hash(&buf).as_bytes(), &hash, "piece {i} is not what was counted");
            }
            run.writer.close().await;
        })
    });
}

/// The piece size of the fuzzer of lanes.
const FUZZ_PIECE: u64 = 4096;

/// The file being made: `<name>.confluo` and the list beside it.
struct Part {
    name: String,
    dir: PathBuf,
    file: std::fs::File,
    listed: Vec<(u32, [u8; 32])>,
}

impl Part {
    fn open(dir: &Path, clean: &str, offer: &Offer) -> Result<Self> {
        let resumed =
            resumable(dir, clean, offer).then(|| read_list(&list_path(dir, clean), offer)).flatten();
        let (name, listed, fresh) = match resumed {
            Some(l) => (clean.to_string(), l, false),
            None => {
                // The name is taken if the final file, the part or the list is there.
                let taken = |p: &Path| {
                    let n = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    p.exists() || name::part_path(dir, &n).exists() || list_path(dir, &n).exists()
                };
                (name::unique(dir, clean, taken), Vec::new(), true)
            }
        };
        let file = disk::open_part(&name::part_path(dir, &name), Some(offer.size), fresh).map_err(|e| {
            if disk::too_large_for_drive(&e, offer.size) { Error::NoSpace } else { Error::Disk(e) }
        })?;
        Ok(Self { name, dir: dir.to_path_buf(), file, listed })
    }

    fn part_path(&self) -> PathBuf {
        name::part_path(&self.dir, &self.name)
    }

    /// A part this run made and has put nothing in yet.
    fn remove_if_empty(&self) {
        if self.listed.is_empty() {
            self.remove();
        }
    }

    fn remove(&self) {
        let _ = std::fs::remove_file(self.part_path());
        let _ = std::fs::remove_file(list_path(&self.dir, &self.name));
    }
}

/// What a finished transfer hands on: the hash over all piece hashes, and the pieces that are on
/// the disk with their hashes.
struct Done {
    root: [u8; 32],
    list: Vec<(u32, [u8; 32])>,
}

#[allow(clippy::too_many_arguments)]
async fn transfer(
    code: &Code,
    cfg: &Arc<ClientConfig>,
    opts: &ReceiveOptions,
    pairs: &[Pair],
    first_pair: usize,
    mut first: Client,
    token: [u8; 32],
    offer: Offer,
    part: &Part,
    cancel: &mut Cancel,
) -> Result<Done> {
    let lanes_wanted = (pairs.len() * opts.lanes.max(1)).clamp(1, MAX_CONNECTIONS - 1);
    let mut pile = Pile::new(&offer, lanes_wanted);
    // Pieces on the disk are never trusted from the list: hashed again, and compared with what
    // the sender says today.
    let reader = Arc::new(part.file.try_clone()?);
    let mut checked: Vec<(u32, [u8; 32])> = Vec::new();
    for chunk in part.listed.chunks(MAX_DEPTH) {
        if is_stopped(cancel) {
            return Err(Error::Stopped);
        }
        let mut mine = Vec::new();
        for (i, saved) in chunk {
            let (r, o, i, saved) = (reader.clone(), offer.clone(), *i, *saved);
            let disk_hash = tokio::task::spawn_blocking(move || -> std::io::Result<[u8; 32]> {
                let mut buf = vec![0u8; o.piece_len(i)];
                super::read_exact_at(&r, &mut buf, u64::from(i) * u64::from(o.piece))?;
                Ok(*blake3::hash(&buf).as_bytes())
            })
            .await
            .map_err(|_| Error::Protocol)?;
            if disk_hash.is_ok_and(|h| same_bytes(&h, &saved)) {
                mine.push((i, saved));
            }
        }
        for (i, _) in &mine {
            let mut req = [wire::WANT_HASH, 0, 0, 0, 0];
            req[1..].copy_from_slice(&i.to_be_bytes());
            wire::write_frame(&mut first, wire::WANT, &[&req]).await.map_err(wire_error)?;
        }
        for (i, saved) in mine {
            let f = wire::read_frame(&mut first, &[wire::HASH], offer.piece, Some(36), Some(STALL))
                .await
                .map_err(wire_error)?;
            if u32::from_be_bytes([f.body[0], f.body[1], f.body[2], f.body[3]]) != i {
                return Err(Error::Protocol);
            }
            if same_bytes(&f.body[4..], &saved) {
                checked.push((i, saved));
            }
        }
    }
    // What was checked is on the disk, and the writer knows it: it counts bytes only that it has written.
    let (mut already, mut on_disk) = (0u64, RangeSet::new());
    for (i, h) in &checked {
        if pile.finish(*i, *h) {
            let at = u64::from(*i) * u64::from(offer.piece);
            let len = offer.piece_len(*i) as u64;
            on_disk.insert(at, at + len);
            already += len;
        }
    }
    pile.todo.retain(|i| !pile.have[*i as usize]);
    let writer = DiskWriter::start(part.file.try_clone()?, on_disk);
    let run = Arc::new(Run {
        code: code.clone(),
        cfg: cfg.clone(),
        offer: offer.clone(),
        token,
        pile: Mutex::new(pile),
        changed: Notify::new(),
        writer,
        done: AtomicU64::new(already),
        lane_bytes: (0..lanes_wanted).map(|_| AtomicU64::new(0)).collect(),
        lane_alive: (0..lanes_wanted).map(|_| std::sync::atomic::AtomicBool::new(true)).collect(),
        lane_pieces: (0..lanes_wanted).map(|_| AtomicU64::new(0)).collect(),
        lane_up: (0..lanes_wanted).map(|_| AtomicU64::new(u64::MAX)).collect(),
        lane_last: (0..lanes_wanted).map(|_| AtomicU64::new(0)).collect(),
        dropped: AtomicU64::new(0),
        t0: Instant::now(),
        corrupt: std::sync::atomic::AtomicBool::new(false),
        fatal: Mutex::new(None),
    });
    let labels: Vec<(String, String)> = (0..lanes_wanted)
        .map(|lane| {
            let p = &pairs[if lane == 0 { first_pair } else { lane % pairs.len() }];
            (p.via.label(), p.addr.to_string())
        })
        .collect();
    let mut first_stream = Some(first);
    let mut last_list = Instant::now();
    let mut last_snapshot = 0usize;
    let mut tick = tokio::time::interval(Duration::from_millis(100));
    let mut rounds = 0u32;
    // A round ends when every piece is marked. A piece is marked only after the writer has taken
    // it, and the proof is what the disk says (`sync`): if bytes are missing there, those pieces
    // are asked for again, as the downloads do, and nothing is called whole before the disk agrees.
    let outcome: Result<RangeSet> = loop {
        for a in &run.lane_alive {
            a.store(true, Ordering::Relaxed);
        }
        let mut set = tokio::task::JoinSet::new();
        for lane in 0..lanes_wanted {
            let pair_i = if lane == 0 { first_pair } else { lane % pairs.len() };
            let pair = Pair { via: pairs[pair_i].via.clone(), addr: pairs[pair_i].addr };
            let (run, stream) = (run.clone(), if lane == 0 { first_stream.take() } else { None });
            set.spawn(async move { lane_task(run, lane, pair, stream).await });
        }
        let inner: Result<()> = loop {
            tokio::select! {
                _ = tick.tick() => {}
                _ = run.changed.notified() => {}
                () = stopped(cancel) => break Err(Error::Stopped),
            }
            let failed = run.fatal.lock().unwrap().take();
            if let Some((kind, message)) = failed {
                break Err(disk_failure(kind, message));
            }
            if run.corrupt.load(Ordering::Relaxed) {
                break Err(Error::Corrupt);
            }
            if run.all_done() {
                break Ok(());
            }
            if let Some(p) = &opts.progress {
                p.send_replace(Progress {
                    total: offer.size,
                    done: run.done.load(Ordering::Relaxed),
                    lanes: labels
                        .iter()
                        .enumerate()
                        .map(|(i, (n, a))| LaneInfo {
                            network: n.clone(),
                            address: a.clone(),
                            bytes: run.lane_bytes[i].load(Ordering::Relaxed),
                            alive: run.lane_alive[i].load(Ordering::Relaxed),
                        })
                        .collect(),
                });
            }
            if run.lane_alive.iter().all(|a| !a.load(Ordering::Relaxed)) {
                break Err(Error::LinksDown);
            }
            if last_list.elapsed() > Duration::from_secs(2) {
                last_list = Instant::now();
                let have = verified(&run, Some(&run.writer.done()));
                if have.len() != last_snapshot {
                    last_snapshot = have.len();
                    let _ = write_list(&list_path(&part.dir, &part.name), &offer, &have);
                }
            }
        };
        // Safe: a piece is marked only after the writer has it queued, in order before the sync below.
        set.abort_all();
        while set.join_next().await.is_some() {}
        if let Err(e) = inner {
            break Err(e);
        }
        let synced = run.writer.sync().await;
        super::timeline::mark("file synced");
        match synced {
            Err(e) => break Err(disk_failure(e.kind(), e.to_string())),
            Ok(durable) => {
                if durable.complement(offer.size).is_empty() {
                    break Ok(durable);
                }
                rounds += 1;
                if rounds > 3 {
                    break Err(Error::Disk(std::io::Error::other(
                        "pieces that were queued for the disk are not on it",
                    )));
                }
                let lost = run.pile.lock().unwrap().requeue(&offer, &durable);
                run.done.fetch_sub(lost, Ordering::Relaxed);
            }
        }
    };
    match outcome {
        Err(e) => {
            // What is on the disk is listed for the next code; a stop by the person removes it anyway.
            let durable = if matches!(e, Error::Stopped) {
                None
            } else {
                tokio::time::timeout(Duration::from_secs(10), run.writer.sync())
                    .await
                    .ok()
                    .and_then(|r| r.ok())
            };
            let have = verified(&run, durable.as_ref());
            let _ = write_list(&list_path(&part.dir, &part.name), &offer, &have);
            let _ = tokio::time::timeout(Duration::from_secs(3), run.writer.close()).await;
            Err(e)
        }
        Ok(durable) => {
            if super::timeline::on() {
                super::timeline::mark(&format!(
                    "second copies dropped: {}",
                    run.dropped.load(Ordering::Relaxed)
                ));
                let end = run.lane_last.iter().map(|l| l.load(Ordering::Relaxed)).max().unwrap_or(0);
                for lane in 0..lanes_wanted {
                    let (up, last) = (
                        run.lane_up[lane].load(Ordering::Relaxed),
                        run.lane_last[lane].load(Ordering::Relaxed),
                    );
                    super::timeline::mark(&format!(
                        "lane {lane}: {} bytes, {} pieces, connected {} ms after the yes, idle at the end {} ms",
                        run.lane_bytes[lane].load(Ordering::Relaxed),
                        run.lane_pieces[lane].load(Ordering::Relaxed),
                        if up == u64::MAX { 0 } else { up / 1000 },
                        end.saturating_sub(last) / 1000
                    ));
                }
            }
            let list = verified(&run, Some(&durable));
            run.writer.close().await;
            let mut h = blake3::Hasher::new();
            for x in &run.pile.lock().unwrap().hashes {
                h.update(x);
            }
            if let Some(p) = &opts.progress {
                p.send_replace(Progress { total: offer.size, done: offer.size, lanes: Vec::new() });
            }
            Ok(Done { root: *h.finalize().as_bytes(), list })
        }
    }
}

fn is_stopped(c: &Cancel) -> bool {
    c.as_ref().is_some_and(|c| *c.borrow())
}

/// The pieces that are marked, and, when `durable` is known, only those the disk holds whole.
fn verified(run: &Run, durable: Option<&RangeSet>) -> Vec<(u32, [u8; 32])> {
    let p = run.pile.lock().unwrap();
    (0..p.have.len())
        .filter(|i| p.have[*i])
        .filter(|i| {
            durable.is_none_or(|d| {
                let at = *i as u64 * u64::from(run.offer.piece);
                d.contains(at, at + run.offer.piece_len(*i as u32) as u64)
            })
        })
        .map(|i| (i as u32, p.hashes[i]))
        .collect()
}

async fn lane_task(run: Arc<Run>, lane: usize, pair: Pair, first: Option<Client>) {
    let mut stream = first;
    let mut broke = Instant::now();
    loop {
        if run.all_done() {
            break;
        }
        let tls = match stream.take() {
            Some(s) => s,
            None => match dial(&pair, &run.code, &run.cfg, Some(run.token)).await {
                Ok((s, _)) => s,
                Err(_) => {
                    if broke.elapsed() > LANE_RETRY {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    continue;
                }
            },
        };
        run.lane_up[lane].fetch_min(run.t0.elapsed().as_micros() as u64, Ordering::Relaxed);
        super::timeline::mark(&format!("lane {lane}: connected"));
        let end = serve_lane(&run, lane, tls).await;
        run.pile.lock().unwrap().lost(lane);
        run.changed.notify_one();
        match end {
            Ok(()) => break,
            Err(Error::Corrupt) => {
                run.corrupt.store(true, Ordering::Relaxed);
                break;
            }
            // A disk that fails is not a broken line: dialling again would fetch everything for nothing.
            Err(Error::Disk(e)) => {
                run.fatal.lock().unwrap().get_or_insert((e.kind(), e.to_string()));
                break;
            }
            Err(_) => broke = Instant::now(),
        }
    }
    run.lane_alive[lane].store(false, Ordering::Relaxed);
    run.changed.notify_one();
}

async fn serve_lane<S: AsyncRead + AsyncWrite + Unpin>(run: &Arc<Run>, lane: usize, mut s: S) -> Result<()> {
    let offer = &run.offer;
    // Pieces asked for on this connection, with when each was asked.
    let mut queue: VecDeque<(u32, Instant)> = VecDeque::new();
    // When the piece at the head of the queue began to be waited for: the last arrival, or its request.
    let mut last = Instant::now();
    loop {
        loop {
            let (i, depth) = {
                let mut p = run.pile.lock().unwrap();
                let depth = p.depth(lane);
                if queue.len() >= depth {
                    break;
                }
                match p.take(lane) {
                    Some(i) => (i, depth),
                    None => break,
                }
            };
            let _ = depth;
            let mut req = [wire::WANT_PIECE, 0, 0, 0, 0];
            req[1..].copy_from_slice(&i.to_be_bytes());
            wire::write_frame(&mut s, wire::WANT, &[&req]).await.map_err(|_| Error::Stalled)?;
            if queue.is_empty() {
                last = Instant::now();
            }
            queue.push_back((i, Instant::now()));
        }
        if run.all_done() {
            return Ok(());
        }
        let Some(&(want, _)) = queue.front() else {
            // Nothing to ask for now: wait for the others to finish or for a piece to be given back.
            let _ = tokio::time::timeout(Duration::from_millis(100), run.changed.notified()).await;
            continue;
        };
        let expect = 36 + offer.piece_len(want);
        let f: Frame = match wire::read_frame(
            &mut s,
            &[wire::PIECE],
            offer.piece,
            Some(expect),
            Some(LINK_IDLE),
        )
        .await
        {
            Ok(f) => f,
            Err(WireError::Bad) => return Err(Error::Corrupt),
            Err(_) => return Err(Error::Stalled),
        };
        queue.pop_front();
        let now = Instant::now();
        run.pile.lock().unwrap().arrived(lane, want, now - last);
        last = now;
        let body = Bytes::from(f.body);
        let index = u32::from_be_bytes([body[0], body[1], body[2], body[3]]);
        let hash: [u8; 32] = body[4..36].try_into().map_err(|_| Error::Corrupt)?;
        let data = body.slice(36..);
        // The piece must be the one asked for and match its own hash before it is written.
        if index != want || !same_bytes(blake3::hash(&data).as_bytes(), &hash) {
            return Err(Error::Corrupt);
        }
        // The first whole copy is the one written; a second copy of a piece (the end game asks for
        // some twice) is dropped here, so nothing is written into the file twice.
        if run.pile.lock().unwrap().claim(index) {
            let at = u64::from(index) * u64::from(offer.piece);
            let len = data.len() as u64;
            // The writer first, the mark after: a piece that counts as there has been handed to
            // the one thread that writes, ahead of the sync that proves it (`transfer`).
            run.writer.write(at, data).await.map_err(Error::Disk)?;
            let (won, left) = {
                let mut p = run.pile.lock().unwrap();
                (p.finish(index, hash), p.left)
            };
            if won {
                let before = run.done.fetch_add(len, Ordering::Relaxed);
                run.lane_bytes[lane].fetch_add(len, Ordering::Relaxed);
                run.lane_pieces[lane].fetch_add(1, Ordering::Relaxed);
                run.lane_last[lane].store(run.t0.elapsed().as_micros() as u64, Ordering::Relaxed);
                if before == 0 {
                    super::timeline::mark("first piece in");
                }
                if left == 0 {
                    super::timeline::mark("last piece in");
                }
                run.changed.notify_one();
            }
        } else {
            run.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// The last step: the sender is told what the whole file hashes to, and says if it agrees.
#[allow(clippy::too_many_arguments)]
async fn finish(
    code: &Code,
    cfg: &Arc<ClientConfig>,
    pairs: &[Pair],
    first_pair: usize,
    token: [u8; 32],
    offer: &Offer,
    done: Done,
    part: Part,
    dir: &Path,
    cancel: &mut Cancel,
) -> Result<Received> {
    let root = done.root;
    let ask = async {
        let until = Instant::now() + Duration::from_secs(5);
        while Instant::now() < until {
            for k in 0..pairs.len() {
                let p = &pairs[(first_pair + k) % pairs.len()];
                let pair = Pair { via: p.via.clone(), addr: p.addr };
                if let Ok((mut s, _)) = dial(&pair, code, cfg, Some(token)).await
                    && wire::write_frame(&mut s, wire::DONE, &[&root]).await.is_ok()
                    && let Ok(f) =
                        wire::read_frame(&mut s, &[wire::VERDICT], offer.piece, Some(1), Some(STALL)).await
                {
                    // The connection stays open: the sender hears from it when the file is in place.
                    return Some((f.body[0] == 1, s));
                }
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        None
    };
    let (verdict, mut to_sender) = match unless_stopped(cancel, ask).await {
        Ok(Some((v, s))) => (Some(v), Some(s)),
        Ok(None) => (None, None),
        Err(e) => {
            part.remove();
            return Err(e);
        }
    };
    super::timeline::mark("whole-file check done");
    match verdict {
        Some(true) => {}
        Some(false) => {
            part.remove();
            return Err(Error::NotWhole);
        }
        None => {
            // Everything is on the disk and listed: the next code fetches nothing again.
            let _ = write_list(&list_path(dir, &part.name), offer, &done.list);
            return Err(Error::Stalled);
        }
    }
    // A slow disk or a scanner holding the file, for the test that says "done" waits for the move.
    #[cfg(test)]
    if part.name == "placed-late.bin" {
        tokio::time::sleep(Duration::from_millis(800)).await;
    }
    // A disk that refuses to take the file in its place: the sender must not say it is done.
    #[cfg(test)]
    if part.name == "placed-never.bin" {
        return Err(Error::Disk(std::io::Error::other("test: the file cannot be put in its place")));
    }
    let part_path = part.part_path();
    disk::mark_from_other_pc(&part_path);
    let (from, to_dir, name) = (part_path, dir.to_path_buf(), part.name.clone());
    let dest = tokio::task::spawn_blocking(move || disk::place_new(&from, &to_dir, &name))
        .await
        .map_err(|e| Error::Disk(std::io::Error::other(e)))??;
    if !disk::has_mark(&dest) {
        disk::mark_from_other_pc(&dest);
    }
    let _ = std::fs::remove_file(list_path(dir, &part.name));
    // The file is in its place: now the sender may say it is done.
    if let Some(s) = to_sender.as_mut() {
        let _ = wire::write_frame(s, wire::PLACED, &[]).await;
    }
    drop(to_sender);
    let check = dest.clone();
    let shown = dest.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let notices = tokio::task::spawn_blocking(move || {
        let n = check.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        crate::mismatch::notices_of_file(&check, &n)
    })
    .await
    .unwrap_or_else(|_| vec![crate::mismatch::unlooked_notice(&shown, "the look did not finish")]);
    Ok(Received {
        path: dest,
        size: offer.size,
        record: RECORD.into(),
        notices,
        group: "X25519MLKEM768".into(),
    })
}

#[cfg(test)]
mod pile_tests {
    use super::*;

    fn pile(pieces: u32, lanes: usize) -> Pile {
        let offer = Offer { name: "a.bin".into(), size: u64::from(pieces) << 20, piece: 1 << 20 };
        Pile::new(&offer, lanes)
    }

    /// The end game on a 10:1 pair of links: nothing new is left, the slow lane holds pieces it will
    /// need seconds for, and the fast lane, free, is given the one the slow lane will bring last.
    #[test]
    fn a_lane_with_nothing_to_do_asks_again_for_what_a_much_slower_lane_holds() {
        let mut p = pile(4, 2);
        p.lanes[0].rate = 5.0 * 1048576.0; // fast
        p.lanes[1].rate = 0.5 * 1048576.0; // slow
        assert_eq!(p.take(1), Some(0));
        assert_eq!(p.take(1), Some(1)); // behind the first on the slow lane: 4 s away
        assert_eq!(p.take(0), Some(2));
        assert_eq!(p.take(0), Some(3));
        p.arrived(0, 2, Duration::from_millis(200));
        p.arrived(0, 3, Duration::from_millis(200));
        p.finish(2, [2; 32]);
        p.finish(3, [3; 32]);
        // Nothing new; the fast lane is expected to bring piece 1 in 0.2 s, the slow lane in 4 s.
        assert_eq!(p.take(0), Some(1), "the piece at the back of the slow lane is the one to ask again for");
        // The slow lane does not ask again for what the fast lane now holds: it would not be sooner.
        assert_eq!(p.take(1), None);
        // The first whole copy wins: the second is not written.
        assert!(p.claim(1));
        assert!(!p.claim(1), "a second copy must not be written into the file");
        assert!(p.finish(1, [1; 32]));
        assert!(!p.claim(1));
    }

    #[test]
    fn a_lane_does_not_ask_again_when_it_would_not_be_sooner() {
        let mut p = pile(2, 2);
        p.lanes[0].rate = 1048576.0;
        p.lanes[1].rate = 1048576.0;
        assert_eq!(p.take(0), Some(0));
        assert_eq!(p.take(0), Some(1));
        // Piece 0 comes in 1 s either way: no gain. Piece 1 is two deep behind it: 1 s sooner here.
        assert_eq!(p.take(1), Some(1));
        assert_eq!(p.take(1), None, "piece 0 would not come sooner now that this lane has a piece queued");
    }

    #[test]
    fn a_lane_asks_ahead_by_its_rate_and_never_by_more_than_the_limit() {
        let mut p = pile(4, 1);
        assert_eq!(p.depth(0), 2, "unknown rate: two pieces");
        p.lanes[0].rate = 0.5 * 1048576.0;
        assert_eq!(p.depth(0), 2);
        p.lanes[0].rate = 8.0 * 1048576.0;
        assert_eq!(p.depth(0), 4);
        p.lanes[0].rate = 1000.0 * 1048576.0;
        assert_eq!(p.depth(0), MAX_DEPTH);
    }
}
