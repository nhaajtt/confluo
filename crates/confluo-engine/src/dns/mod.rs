//! Each network speaks for itself: a name is asked of the DNS servers of the network the
//! connection will leave through, so a provider's nearest server is the one that answers.
//!
//! The rules, in the order they matter:
//!
//! - It never makes a download fail that works today. Anything that is not a clean, believable
//!   answer (a timeout, SERVFAIL, REFUSED, "no such name", a truncated or mismatched answer, a
//!   public name answered with an address inside the network) sends the question to the system
//!   resolver at once. The system resolver is also started when the network's own server has not
//!   answered in [`FALLBACK_AFTER`], and whichever answers first is used, so connecting is never
//!   slower than the system alone by more than that.
//! - Names the system answers from other sources (hosts file, `.local`, single labels, search
//!   suffixes, the Windows policy table) always go to the system ([`policy`]).
//! - Behind a proxy no name is looked up here at all (the caller does not ask).
//! - Nothing new is asked: only the DNS servers the system itself lists for that network.
//! - The off switch means exactly today's behaviour.

pub mod policy;
pub mod wire;

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use confluo_net::BindSpec;

use crate::Result;

/// How long the network's own server has before the system resolver is asked too.
pub const FALLBACK_AFTER: Duration = Duration::from_millis(150);
/// How long one network's server may take in all.
const ASK_FOR: Duration = Duration::from_millis(700);
/// After a network's servers failed, this long nothing is asked of them.
const BROKEN_FOR: Duration = Duration::from_secs(60);
const POLICY_FOR: Duration = Duration::from_secs(30);
const INTERFACES_FOR: Duration = Duration::from_secs(10);
const MAX_CACHED: usize = 2048;

/// What stands in for the system resolver in tests.
pub type SystemStub = Arc<dyn Fn(&str, u16) -> Result<Vec<SocketAddr>> + Send + Sync>;

/// Where an answer came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Via {
    /// The DNS servers of the network the connection leaves through.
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

struct Cached {
    addrs: Vec<IpAddr>,
    ech: Option<Vec<u8>>,
    until: Instant,
}

/// Resolves names per network. Cheap to share.
pub struct Resolver {
    on: AtomicBool,
    cache: Mutex<HashMap<(u32, String, bool), Cached>>,
    broken: Mutex<HashMap<u32, Instant>>,
    policy: Mutex<Option<(Instant, Arc<policy::Policy>)>>,
    interfaces: Mutex<Option<(Instant, Vec<confluo_net::Interface>)>>,
    /// Servers to use instead of the interface's own (tests with made-up servers).
    servers: Mutex<Option<Vec<SocketAddr>>>,
    policy_override: Mutex<Option<policy::Policy>>,
    /// The system resolver replaced by this (tests).
    system_override: Mutex<Option<SystemStub>>,
    pub counts: Counts,
}

impl std::fmt::Debug for Resolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Resolver").field("on", &self.on.load(Ordering::Relaxed)).finish_non_exhaustive()
    }
}

impl Resolver {
    pub fn new(on: bool) -> Arc<Self> {
        Arc::new(Self {
            on: AtomicBool::new(on),
            cache: Mutex::new(HashMap::new()),
            broken: Mutex::new(HashMap::new()),
            policy: Mutex::new(None),
            interfaces: Mutex::new(None),
            servers: Mutex::new(None),
            policy_override: Mutex::new(None),
            system_override: Mutex::new(None),
            counts: Counts::default(),
        })
    }

    /// The switch in Setup.
    pub fn set_on(&self, on: bool) {
        self.on.store(on, Ordering::Relaxed);
        if !on {
            self.cache.lock().unwrap().clear();
        }
    }

    /// For tests: ask these servers (unpinned) whatever interface is asked about, with this policy.
    #[doc(hidden)]
    pub fn with_servers(self: &Arc<Self>, servers: Vec<SocketAddr>, policy: policy::Policy) -> Arc<Self> {
        *self.servers.lock().unwrap() = Some(servers);
        *self.policy_override.lock().unwrap() = Some(policy);
        self.clone()
    }

    /// For tests: answer what the system would answer with this function.
    #[doc(hidden)]
    pub fn with_system(self: &Arc<Self>, f: SystemStub) -> Arc<Self> {
        *self.system_override.lock().unwrap() = Some(f);
        self.clone()
    }

    fn policy(&self) -> Arc<policy::Policy> {
        if let Some(p) = self.policy_override.lock().unwrap().clone() {
            return Arc::new(p);
        }
        let mut slot = self.policy.lock().unwrap();
        if let Some((at, p)) = slot.as_ref()
            && at.elapsed() < POLICY_FOR
        {
            return p.clone();
        }
        let p = Arc::new(policy::read());
        *slot = Some((Instant::now(), p.clone()));
        p
    }

    /// The DNS servers the system lists for the interface, those that can be reached through it.
    fn servers_for(&self, bind: &BindSpec) -> Vec<SocketAddr> {
        if let Some(s) = self.servers.lock().unwrap().clone() {
            return s;
        }
        let mut slot = self.interfaces.lock().unwrap();
        if slot.as_ref().is_none_or(|(at, _)| at.elapsed() >= INTERFACES_FOR) {
            *slot = Some((Instant::now(), confluo_net::list_interfaces().unwrap_or_default()));
        }
        let list = &slot.as_ref().unwrap().1;
        let Some(iface) = list.iter().find(|i| i.index == bind.index) else { return Vec::new() };
        iface
            .dns
            .iter()
            .filter(|ip| match ip {
                // Servers on this computer cannot be reached through an interface; a link-local
                // IPv6 server needs a scope this does not carry.
                IpAddr::V4(v) => !v.is_loopback() && !v.is_unspecified() && !v.is_multicast(),
                IpAddr::V6(v) => {
                    !v.is_loopback()
                        && !v.is_unspecified()
                        && !v.is_multicast()
                        && (v.segments()[0] & 0xffc0) != 0xfe80
                }
            })
            .filter(|ip| bind.supports(&SocketAddr::new(**ip, 53)))
            .take(2)
            .map(|ip| SocketAddr::new(*ip, 53))
            .collect()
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
        let Some(name) = wire::clean_name(host) else { return system("odd name").await };
        if self.policy().system_only(&name) {
            return system("the system answers it from its own sources").await;
        }
        if self.broken.lock().unwrap().get(&bind.index).is_some_and(|at| at.elapsed() < BROKEN_FOR) {
            return system("this network's servers failed a moment ago").await;
        }
        let servers = self.servers_for(bind);
        if servers.is_empty() {
            return system("the network lists no server").await;
        }
        let key = (bind.index, name.clone(), want_ech);
        if let Some(c) = self.cache.lock().unwrap().get(&key).filter(|c| c.until > Instant::now()) {
            self.counts.network.fetch_add(1, Ordering::Relaxed);
            return Ok(Resolved {
                addrs: c.addrs.iter().map(|ip| SocketAddr::new(*ip, port)).collect(),
                ech: c.ech.clone(),
                via: Via::Network,
            });
        }
        let early = tokio::sync::Notify::new();
        let fallback = async {
            tokio::select! {
                () = tokio::time::sleep(FALLBACK_AFTER) => {}
                () = early.notified() => {}
            }
            system("this network's server did not answer in time").await
        };
        tokio::pin!(fallback);
        let ask = self.ask(bind, &servers, &name, started_local, want_ech);
        tokio::pin!(ask);
        let found = tokio::select! {
            biased;
            r = &mut ask => match r {
                Ok(found) => Some(found),
                Err(why) => {
                    // A server that answered (the name is unknown to it, or the answer was one to
                    // distrust) is not down; one that did not, or failed, is left alone for a while.
                    if !matches!(
                        why,
                        wire::Reject::Empty | wire::Reject::NoSuchName | wire::Reject::Inward | wire::Reject::Bogus
                    ) {
                        self.broken.lock().unwrap().insert(bind.index, Instant::now());
                    }
                    early.notify_one();
                    return fallback.await.map(|mut r| {
                        if let Via::System(_) = r.via {
                            r.via = Via::System(why.words());
                        }
                        r
                    });
                }
            },
            r = &mut fallback => {
                return match r {
                    // The system answered while the network's server had not: it is left alone for a
                    // while, so the next names do not each wait for it.
                    Ok(r) => {
                        self.broken.lock().unwrap().insert(bind.index, Instant::now());
                        Ok(r)
                    }
                    // The system has no answer either: the network's server may still have one.
                    Err(e) => match ask.await {
                        Ok(found) => Ok(self.keep(&key, port, found)),
                        Err(_) => Err(e),
                    },
                };
            }
        };
        Ok(self.keep(&key, port, found.unwrap()))
    }

    fn keep(&self, key: &(u32, String, bool), port: u16, found: wire::Found) -> Resolved {
        self.counts.network.fetch_add(1, Ordering::Relaxed);
        let mut cache = self.cache.lock().unwrap();
        if cache.len() >= MAX_CACHED {
            let now = Instant::now();
            cache.retain(|_, c| c.until > now);
            if cache.len() >= MAX_CACHED {
                cache.clear();
            }
        }
        cache.insert(
            key.clone(),
            Cached { addrs: found.addrs.clone(), ech: found.ech.clone(), until: Instant::now() + found.ttl },
        );
        Resolved {
            addrs: found.addrs.iter().map(|ip| SocketAddr::new(*ip, port)).collect(),
            ech: found.ech,
            via: Via::Network,
        }
    }

    /// Asks the network's servers for the name's addresses (and its HTTPS record when wanted).
    async fn ask(
        &self,
        bind: &BindSpec,
        servers: &[SocketAddr],
        name: &str,
        started_local: bool,
        want_ech: bool,
    ) -> std::result::Result<wire::Found, wire::Reject> {
        let pinned = self.servers.lock().unwrap().is_none();
        let bind = pinned.then_some(bind);
        let mut types = vec![wire::TYPE_A, wire::TYPE_AAAA];
        if want_ech {
            types.push(wire::TYPE_HTTPS);
        }
        let jobs = types.iter().map(|t| self.ask_one(bind, servers, name, *t, started_local));
        let results = tokio::time::timeout(ASK_FOR, futures_join(jobs))
            .await
            .map_err(|_| wire::Reject::NotOurAnswer)?;
        let mut addrs: Vec<IpAddr> = Vec::new();
        let (mut ech, mut ttl, mut last): (Option<Vec<u8>>, Option<Duration>, Option<wire::Reject>) =
            (None, None, None);
        for (t, r) in types.iter().zip(results) {
            match r {
                Ok(f) => {
                    ttl = Some(ttl.map_or(f.ttl, |x| x.min(f.ttl)));
                    addrs.extend(f.addrs);
                    if *t == wire::TYPE_HTTPS {
                        ech = f.ech;
                    }
                }
                // A name with no AAAA is normal; an HTTPS record is optional.
                Err(wire::Reject::Empty) => {}
                // The HTTPS record is optional: a failure of its question changes nothing.
                Err(_) if *t == wire::TYPE_HTTPS => {}
                Err(e) => last = Some(e),
            }
        }
        // One family refused as inward or bogus spoils the whole answer.
        if let Some(e @ (wire::Reject::Inward | wire::Reject::Bogus)) = last {
            return Err(e);
        }
        if addrs.is_empty() {
            return Err(last.unwrap_or(wire::Reject::Empty));
        }
        // The A answer is what a connection can always use: a failure of the AAAA question alone
        // does not throw it away.
        Ok(wire::Found { addrs, ech, ttl: ttl.unwrap_or(Duration::from_secs(30)) })
    }

    async fn ask_one(
        &self,
        bind: Option<&BindSpec>,
        servers: &[SocketAddr],
        name: &str,
        qtype: u16,
        started_local: bool,
    ) -> std::result::Result<wire::Found, wire::Reject> {
        let mut id = [0u8; 2];
        rustls::crypto::aws_lc_rs::default_provider()
            .secure_random
            .fill(&mut id)
            .map_err(|_| wire::Reject::Malformed)?;
        let q = wire::query(name, qtype, u16::from_be_bytes(id)).ok_or(wire::Reject::Malformed)?;
        let mut last = wire::Reject::NotOurAnswer;
        for (n, server) in servers.iter().enumerate() {
            // The second server is only tried after the first failed or was slow.
            let wait = if n == 0 { Duration::from_millis(350) } else { Duration::from_millis(300) };
            let got =
                confluo_net::udp_exchange(bind, *server, &q.bytes, wait, |r| wire::is_reply_to(&q, r)).await;
            match got {
                Ok(reply) => match wire::read(&q, &reply, started_local) {
                    Ok(found) => return Ok(found),
                    Err(e) => {
                        // An answer that says the name does not exist is the server's whole answer.
                        if matches!(
                            e,
                            wire::Reject::NoSuchName
                                | wire::Reject::Empty
                                | wire::Reject::Inward
                                | wire::Reject::Bogus
                        ) {
                            return Err(e);
                        }
                        last = e;
                    }
                },
                Err(_) => last = wire::Reject::NotOurAnswer,
            }
        }
        Err(last)
    }
}

/// Runs the futures together and returns their results in order.
async fn futures_join<F: std::future::Future>(jobs: impl Iterator<Item = F>) -> Vec<F::Output> {
    // The jobs borrow the resolver, so they are polled here rather than spawned.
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
