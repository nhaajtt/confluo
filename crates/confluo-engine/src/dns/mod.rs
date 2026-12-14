//! Each network speaks for itself: with two or more networks in use, a name is asked through the
//! network the connection will leave through, so a provider's nearest server is the one that
//! answers.
//!
//! Windows does the asking (`DnsQueryEx` with the index of the interface, see [`os`]). It obeys
//! what the owner set up for that network: encrypted DNS (per network or per server), the Name
//! Resolution Policy Table, the hosts file and its own cache. Nothing here sends a DNS question
//! of its own, so nothing here can undo a privacy setting. Where the system cannot ask through a
//! given network (every other system), the system resolver answers, as it always did.
//!
//! The rules, in the order they matter:
//!
//! - It never makes a download fail that works today. Anything that is not a clean, believable
//!   answer (no answer, a failure, "no such name", a public name answered with an address inside
//!   the network) sends the question to the system resolver at once. The system resolver is also
//!   started when the network has not answered in [`FALLBACK_AFTER`], and whichever answers
//!   first is used, so connecting is never slower than the system alone by more than that.
//! - With one network in use nothing changes: the system resolver answers. Only the HTTPS record
//!   (the keys for Encrypted ClientHello) is asked of Windows, through that network.
//! - Behind a proxy no name is looked up here at all (the caller does not ask).
//! - A network is put aside for a minute only after [`SEVERAL`] questions in a row got no answer
//!   at all. A name that does not exist is an answer.
//! - The off switch means exactly today's behaviour.

pub mod os;

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use confluo_net::BindSpec;

use crate::Result;

pub use os::{Found, Reject, TYPE_A, TYPE_AAAA, TYPE_HTTPS};

/// How long the network has before the system resolver is asked too.
pub const FALLBACK_AFTER: Duration = Duration::from_millis(150);
/// How long one network may take in all.
const ASK_FOR: Duration = Duration::from_millis(700);
/// After this many questions in a row without any answer, a network is left alone for a while.
pub const SEVERAL: u32 = 3;
const ASIDE_FOR: Duration = Duration::from_secs(60);

/// What stands in for the system resolver in tests.
pub type SystemStub = Arc<dyn Fn(&str, u16) -> Result<Vec<SocketAddr>> + Send + Sync>;
/// What stands in for Windows' question through an interface in tests: interface index, name, type.
pub type AskStub = Arc<dyn Fn(u32, &str, u16) -> std::result::Result<Found, Reject> + Send + Sync>;

/// Where an answer came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Via {
    /// The system, asked through the network the connection leaves through.
    Network,
    /// The system resolver, and why.
    System(&'static str),
}

#[derive(Debug, Clone)]
pub struct Resolved {
    pub addrs: Vec<SocketAddr>,
    /// ECH configuration list from the HTTPS record, only when it was asked for and came.
    pub ech: Option<Vec<u8>>,
    pub via: Via,
}

#[derive(Debug, Default)]
pub struct Counts {
    pub network: AtomicU64,
    pub system: AtomicU64,
}

#[derive(Default)]
struct Silence {
    in_a_row: u32,
    aside_until: Option<Instant>,
}

/// Most questions that may wait inside Windows at once.
pub const MAX_WAITING: usize = 12;

/// One question waiting inside Windows; given back when the call returns, not when we stop waiting.
struct Slot(Arc<AtomicUsize>);

impl Slot {
    fn take(n: &Arc<AtomicUsize>) -> Self {
        n.fetch_add(1, Ordering::Relaxed);
        Self(n.clone())
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Resolves names per network. Cheap to share.
pub struct Resolver {
    on: AtomicBool,
    /// How many networks downloads use right now.
    networks: AtomicUsize,
    silence: Mutex<HashMap<u32, Silence>>,
    /// Questions now waiting inside a blocking call.
    waiting: Arc<AtomicUsize>,
    ask_override: Mutex<Option<AskStub>>,
    system_override: Mutex<Option<SystemStub>>,
    pub counts: Counts,
}

impl std::fmt::Debug for Resolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Resolver").field("on", &self.on.load(Ordering::Relaxed)).finish_non_exhaustive()
    }
}

/// A name that may be asked: letters, digits, hyphen and underscore labels (internationalised
/// names arrive already in their `xn--` form), at most 253 characters.
pub fn clean_name(name: &str) -> Option<String> {
    let n = name.trim_end_matches('.').to_ascii_lowercase();
    let label = |l: &str| {
        !l.is_empty()
            && l.len() <= 63
            && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            && !l.starts_with('-')
    };
    (!n.is_empty() && n.len() <= 253 && n.split('.').all(label)).then_some(n)
}

/// Addresses no name has a reason to resolve to; `inward_ok` is whether the link itself was
/// already inside the network (then a private address is no surprise).
fn judge(addrs: &[IpAddr], inward_ok: bool) -> std::result::Result<(), Reject> {
    for a in addrs {
        let bogus = match a {
            IpAddr::V4(v) => v.is_unspecified() || v.is_multicast() || v.is_broadcast(),
            IpAddr::V6(v) => v.is_unspecified() || v.is_multicast(),
        };
        if bogus {
            return Err(Reject::Bogus);
        }
        if !inward_ok && crate::http::is_local_ip(*a) {
            return Err(Reject::Inward);
        }
    }
    Ok(())
}

impl Resolver {
    pub fn new(on: bool) -> Arc<Self> {
        Arc::new(Self {
            on: AtomicBool::new(on),
            networks: AtomicUsize::new(1),
            silence: Mutex::new(HashMap::new()),
            waiting: Arc::new(AtomicUsize::new(0)),
            ask_override: Mutex::new(None),
            system_override: Mutex::new(None),
            counts: Counts::default(),
        })
    }

    /// The switch in Setup.
    pub fn set_on(&self, on: bool) {
        self.on.store(on, Ordering::Relaxed);
    }

    /// How many networks downloads use at the moment; the per-network question is for two or more.
    pub fn set_networks_in_use(&self, n: usize) {
        self.networks.store(n, Ordering::Relaxed);
    }

    /// For tests: answer the question through an interface with this function.
    #[doc(hidden)]
    pub fn with_asker(self: &Arc<Self>, f: AskStub) -> Arc<Self> {
        *self.ask_override.lock().unwrap() = Some(f);
        self.clone()
    }

    /// For tests: answer what the system would answer with this function.
    #[doc(hidden)]
    pub fn with_system(self: &Arc<Self>, f: SystemStub) -> Arc<Self> {
        *self.system_override.lock().unwrap() = Some(f);
        self.clone()
    }

    fn asker(&self) -> Option<AskStub> {
        if let Some(f) = self.ask_override.lock().unwrap().clone() {
            return Some(f);
        }
        os::CAN_ASK.then(|| -> AskStub { Arc::new(os::ask) })
    }

    fn aside(&self, index: u32) -> bool {
        self.silence
            .lock()
            .unwrap()
            .get(&index)
            .and_then(|s| s.aside_until)
            .is_some_and(|until| until > Instant::now())
    }

    /// A question was answered, or not at all.
    fn note(&self, index: u32, answered: bool) {
        let mut all = self.silence.lock().unwrap();
        let s = all.entry(index).or_default();
        if answered {
            *s = Silence::default();
        } else {
            s.in_a_row += 1;
            if s.in_a_row >= SEVERAL {
                s.aside_until = Some(Instant::now() + ASIDE_FOR);
                s.in_a_row = 0;
            }
        }
    }

    fn network_answer(&self, found: Found, port: u16) -> Resolved {
        self.counts.network.fetch_add(1, Ordering::Relaxed);
        Resolved {
            addrs: found.addrs.iter().map(|ip| SocketAddr::new(*ip, port)).collect(),
            ech: found.ech,
            via: Via::Network,
        }
    }

    /// Resolves `host`. `bind` is the interface the connection will leave through; `None` (the
    /// system's own route), an address written as such and anything the system answers by itself
    /// go to the system resolver. `started_local` is whether the link itself was inside the
    /// network. `want_ech` also asks for the HTTPS record.
    pub async fn resolve(
        &self,
        bind: Option<&BindSpec>,
        host: &str,
        port: u16,
        started_local: bool,
        want_ech: bool,
    ) -> Result<Resolved> {
        let system = |why: &'static str| async move {
            self.counts.system.fetch_add(1, Ordering::Relaxed);
            let stub = self.system_override.lock().unwrap().clone();
            let addrs = match stub {
                Some(f) => f(host, port),
                None => crate::http::resolve_host(host, port).await,
            };
            addrs.map(|addrs| Resolved { addrs, ech: None, via: Via::System(why) })
        };
        let Some(bind) = bind.filter(|_| self.on.load(Ordering::Relaxed)) else {
            return system("not used").await;
        };
        if host.trim_matches(['[', ']']).parse::<IpAddr>().is_ok() {
            return system("an address").await;
        }
        let Some(name) = clean_name(host) else { return system("odd name").await };
        // Names the system answers from its own kind of source (single labels, .local and the
        // endings of home and company names) are the system's, whatever Windows would do.
        if crate::http::is_local_name(&name) || name.ends_with(".arpa") {
            return system("the system answers it from its own sources").await;
        }
        let several = self.networks.load(Ordering::Relaxed) >= 2;
        if !several && !want_ech {
            return system("one network in use").await;
        }
        let Some(asker) = self.asker() else {
            return system("this system cannot ask through a network").await;
        };
        // A call into Windows holds a pool thread until Windows gives up; a dead network must not
        // use the pool up, so beyond a few waiting questions the system answers at once.
        if self.waiting.load(Ordering::Relaxed) + 3 > MAX_WAITING {
            return system("many questions were still waiting on Windows").await;
        }
        if self.aside(bind.index) {
            return system("this network gave no answer a moment ago").await;
        }
        // With one network the system answers for the addresses; only the HTTPS record is asked.
        let types: Vec<u16> = match (several, want_ech) {
            (true, true) => vec![TYPE_A, TYPE_AAAA, TYPE_HTTPS],
            (true, false) => vec![TYPE_A, TYPE_AAAA],
            (false, _) => vec![TYPE_HTTPS],
        };
        let index = bind.index;
        let ask = self.ask(asker, index, &name, &types, started_local);
        tokio::pin!(ask);
        if !several {
            let (sys, asked) = tokio::join!(system("one network in use"), &mut ask);
            let mut sys = sys?;
            match asked {
                Ok(found) => {
                    self.note(index, true);
                    sys.ech = found.ech;
                }
                Err(why) => self.note(index, answered(why)),
            }
            return Ok(sys);
        }
        let early = tokio::sync::Notify::new();
        let fallback = async {
            tokio::select! {
                () = tokio::time::sleep(FALLBACK_AFTER) => {}
                () = early.notified() => {}
            }
            system("this network did not answer in time").await
        };
        tokio::pin!(fallback);
        tokio::select! {
            biased;
            r = &mut ask => match r {
                Ok(found) => {
                    self.note(index, true);
                    Ok(self.network_answer(found, port))
                }
                Err(why) => {
                    self.note(index, answered(why));
                    early.notify_one();
                    fallback.await.map(|mut r| {
                        if let Via::System(_) = r.via {
                            r.via = Via::System(why.words());
                        }
                        r
                    })
                }
            },
            r = &mut fallback => match r {
                // The system answered while the network had not: that counts as one silence.
                Ok(r) => {
                    self.note(index, false);
                    Ok(r)
                }
                // The system has no answer either: the network may still have one.
                Err(e) => match ask.await {
                    Ok(found) => {
                        self.note(index, true);
                        Ok(self.network_answer(found, port))
                    }
                    Err(_) => Err(e),
                },
            },
        }
    }

    /// Asks through the interface for the name's addresses (and its HTTPS record when wanted).
    async fn ask(
        &self,
        asker: AskStub,
        index: u32,
        name: &str,
        types: &[u16],
        started_local: bool,
    ) -> std::result::Result<Found, Reject> {
        let jobs = types.iter().map(|t| {
            let (asker, name, t) = (asker.clone(), name.to_owned(), *t);
            let slot = Slot::take(&self.waiting);
            async move {
                tokio::task::spawn_blocking(move || {
                    let _slot = slot;
                    asker(index, &name, t)
                })
                .await
                .unwrap_or(Err(Reject::Failed))
            }
        });
        let results =
            tokio::time::timeout(ASK_FOR, futures_join(jobs)).await.map_err(|_| Reject::NotAnswered)?;
        let mut addrs: Vec<IpAddr> = Vec::new();
        let (mut ech, mut last): (Option<Vec<u8>>, Option<Reject>) = (None, None);
        for (t, r) in types.iter().zip(results) {
            match r {
                Ok(f) => {
                    addrs.extend(f.addrs);
                    if *t == TYPE_HTTPS {
                        ech = f.ech;
                    }
                }
                // A name with no AAAA is normal; an HTTPS record is optional.
                Err(Reject::Empty) => {}
                Err(_) if *t == TYPE_HTTPS => {}
                Err(e) => last = Some(e),
            }
        }
        if addrs.len() > os::MAX_ADDRS {
            return Err(Reject::TooMany);
        }
        if types == [TYPE_HTTPS] {
            return if ech.is_some() { Ok(Found { addrs, ech }) } else { Err(last.unwrap_or(Reject::Empty)) };
        }
        // One family refused as inward or bogus spoils the whole answer.
        judge(&addrs, started_local)?;
        if addrs.is_empty() {
            return Err(last.unwrap_or(Reject::Empty));
        }
        // The A answer is what a connection can always use: a failure of the AAAA question alone
        // does not throw it away.
        Ok(Found { addrs, ech })
    }
}

/// Whether a refusal still means that the network answered (a name it does not know, an answer to
/// distrust): such a network is not silent.
fn answered(why: Reject) -> bool {
    matches!(why, Reject::Empty | Reject::NoSuchName | Reject::Inward | Reject::Bogus)
}

/// Runs the futures together and returns their results in order.
async fn futures_join<F: std::future::Future>(jobs: impl Iterator<Item = F>) -> Vec<F::Output> {
    let mut pinned: Vec<std::pin::Pin<Box<F>>> = jobs.map(Box::pin).collect();
    let mut out: Vec<Option<F::Output>> = pinned.iter().map(|_| None).collect();
    std::future::poll_fn(|cx| {
        let mut all = true;
        for (i, f) in pinned.iter_mut().enumerate() {
            if out[i].is_none() {
                match f.as_mut().poll(cx) {
                    std::task::Poll::Ready(v) => out[i] = Some(v),
                    std::task::Poll::Pending => all = false,
                }
            }
        }
        if all { std::task::Poll::Ready(()) } else { std::task::Poll::Pending }
    })
    .await;
    out.into_iter().flatten().collect()
}
