//! Network interface discovery and interface-bound TCP connections.
//!
//! Binding a socket to a *source address* is not enough to pick the outgoing
//! interface: on Windows and macOS the routing table still decides, so with
//! several default routes every connection can leave through the same adapter.
//! This crate pins the socket to the interface itself:
//!
//! * Windows: `IP_UNICAST_IF` / `IPV6_UNICAST_IF`
//! * Linux:   `SO_BINDTODEVICE`
//! * macOS:   `IP_BOUND_IF` / `IPV6_BOUND_IF`

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use socket2::{Domain, Protocol, Socket, TcpKeepalive, Type};
use tokio::net::{TcpSocket, TcpStream};

mod sys;
mod watch;

pub use watch::watch_changes;

/// Physical medium of an interface, as far as the OS reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Medium {
    Ethernet,
    Wifi,
    Cellular,
    Tunnel,
    Loopback,
    Other,
}

/// A network interface as seen by the operating system.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Interface {
    /// OS interface index (stable while the adapter exists).
    pub index: u32,
    /// OS name: adapter GUID on Windows, `eth0`-style name elsewhere.
    pub name: String,
    /// Human label ("Ethernet 5", "Wi-Fi").
    pub label: String,
    /// Driver / hardware description when available.
    pub description: String,
    pub medium: Medium,
    pub up: bool,
    /// Whether a default route goes through this interface.
    pub has_gateway: bool,
    /// Default gateways reached through this interface.
    pub gateways: Vec<IpAddr>,
    /// Link speed in bits per second, 0 if unknown.
    pub link_bps: u64,
    pub addrs: Vec<IpAddr>,
    /// DNS servers configured for this interface (may be empty).
    pub dns: Vec<IpAddr>,
    /// The name the system gives the network this adapter is on (a Wi-Fi name), if it says.
    pub network: Option<String>,
    /// Why the system treats this network as one that costs money or has a data cap
    /// (`None` when it says nothing of the kind).
    pub metered: Option<String>,
}

impl Interface {
    /// First routable IPv4 address.
    pub fn v4(&self) -> Option<Ipv4Addr> {
        self.addrs.iter().find_map(|a| match a {
            IpAddr::V4(v) if !v.is_link_local() && !v.is_loopback() => Some(*v),
            _ => None,
        })
    }

    /// First routable (non link-local) IPv6 address.
    pub fn v6(&self) -> Option<Ipv6Addr> {
        self.addrs.iter().find_map(|a| match a {
            IpAddr::V6(v) if !v.is_loopback() && (v.segments()[0] & 0xffc0) != 0xfe80 => Some(*v),
            _ => None,
        })
    }

    /// True when the interface can carry traffic to somewhere else.
    pub fn usable(&self) -> bool {
        self.up && self.medium != Medium::Loopback && (self.v4().is_some() || self.v6().is_some())
    }

    /// What a choice about this network is remembered under: its name when the system
    /// gives one (the same Wi-Fi on another adapter is the same network), else the adapter.
    pub fn key(&self) -> String {
        self.network.clone().unwrap_or_else(|| self.name.clone())
    }

    pub fn bind_spec(&self) -> BindSpec {
        BindSpec { index: self.index, name: self.name.clone(), v4: self.v4(), v6: self.v6() }
    }
}

/// What a socket needs to be pinned to an interface.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct BindSpec {
    pub index: u32,
    pub name: String,
    pub v4: Option<Ipv4Addr>,
    pub v6: Option<Ipv6Addr>,
}

impl BindSpec {
    /// Whether this interface can reach a remote address of that family.
    pub fn supports(&self, remote: &SocketAddr) -> bool {
        match remote {
            SocketAddr::V4(_) => self.v4.is_some(),
            SocketAddr::V6(_) => self.v6.is_some(),
        }
    }
}

/// Lists every interface the OS knows about, including down and loopback ones.
pub fn list_interfaces() -> io::Result<Vec<Interface>> {
    let mut list = sys::list_interfaces()?;
    for i in &mut list {
        // A mobile-data adapter is metered whatever else is known about it.
        if i.metered.is_none() && i.medium == Medium::Cellular {
            i.metered = Some("mobile data".into());
        }
    }
    Ok(list)
}

/// The plain reason behind a Windows connection cost (`NLM_CONNECTION_COST` bits), or
/// `None` for an unrestricted or unknown one.
pub fn metered_reason(cost: u32) -> Option<&'static str> {
    const FIXED: u32 = 2;
    const VARIABLE: u32 = 4;
    const OVER_LIMIT: u32 = 0x1_0000;
    const ROAMING: u32 = 0x4_0000;
    const NEAR_LIMIT: u32 = 0x8_0000;
    if cost & ROAMING != 0 {
        Some("roaming")
    } else if cost & OVER_LIMIT != 0 {
        Some("over its data limit")
    } else if cost & NEAR_LIMIT != 0 {
        Some("close to its data limit")
    } else if cost & VARIABLE != 0 {
        Some("charged by the amount of data")
    } else if cost & FIXED != 0 {
        Some("has a data allowance")
    } else {
        None
    }
}

/// Lists interfaces that are up and have a routable address.
pub fn usable_interfaces() -> io::Result<Vec<Interface>> {
    Ok(list_interfaces()?.into_iter().filter(Interface::usable).collect())
}

/// Creates an unconnected, non-blocking TCP socket pinned to `bind` (if any).
pub fn bound_socket(bind: Option<&BindSpec>, remote: &SocketAddr) -> io::Result<Socket> {
    let domain = if remote.is_ipv4() { Domain::IPV4 } else { Domain::IPV6 };
    let socket = Socket::new(domain, Type::STREAM, Some(Protocol::TCP))?;
    socket.set_nonblocking(true)?;
    socket.set_tcp_nodelay(true)?;
    let keepalive =
        TcpKeepalive::new().with_time(Duration::from_secs(30)).with_interval(Duration::from_secs(10));
    socket.set_tcp_keepalive(&keepalive)?;
    if let Some(bind) = bind {
        if !bind.supports(remote) {
            return Err(io::Error::new(
                io::ErrorKind::AddrNotAvailable,
                "interface has no address of the remote's family",
            ));
        }
        sys::bind_to_interface(&socket, bind, remote.is_ipv4())?;
        let local: SocketAddr = match remote {
            SocketAddr::V4(_) => SocketAddr::new(IpAddr::V4(bind.v4.unwrap_or(Ipv4Addr::UNSPECIFIED)), 0),
            SocketAddr::V6(_) => SocketAddr::new(IpAddr::V6(bind.v6.unwrap_or(Ipv6Addr::UNSPECIFIED)), 0),
        };
        socket.bind(&local.into())?;
    }
    Ok(socket)
}

/// Opens a TCP connection that leaves through `bind` (or the OS default route).
pub async fn connect(
    bind: Option<&BindSpec>,
    remote: SocketAddr,
    timeout: Duration,
) -> io::Result<TcpStream> {
    let socket = bound_socket(bind, &remote)?;
    let socket = TcpSocket::from_std_stream(socket.into());
    match tokio::time::timeout(timeout, socket.connect(remote)).await {
        Ok(r) => r,
        Err(_) => Err(io::Error::new(io::ErrorKind::TimedOut, "connect timed out")),
    }
}

/// Sends one datagram from a UDP socket pinned to `bind` (if any) to `server` and returns the
/// first reply that `accept` takes, within `timeout`. The socket is connected, so only the
/// server's own address can answer, from a source port the system picked at random; replies that
/// `accept` refuses (a wrong id, say) are skipped and the wait goes on.
pub async fn udp_exchange(
    bind: Option<&BindSpec>,
    server: SocketAddr,
    query: &[u8],
    timeout: Duration,
    accept: impl Fn(&[u8]) -> bool,
) -> io::Result<Vec<u8>> {
    let domain = if server.is_ipv4() { Domain::IPV4 } else { Domain::IPV6 };
    let socket = Socket::new(domain, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_nonblocking(true)?;
    let local: SocketAddr = match bind {
        Some(b) => {
            if !b.supports(&server) {
                return Err(io::Error::new(
                    io::ErrorKind::AddrNotAvailable,
                    "interface has no address of the server's family",
                ));
            }
            sys::bind_to_interface(&socket, b, server.is_ipv4())?;
            match server {
                SocketAddr::V4(_) => SocketAddr::new(IpAddr::V4(b.v4.unwrap_or(Ipv4Addr::UNSPECIFIED)), 0),
                SocketAddr::V6(_) => SocketAddr::new(IpAddr::V6(b.v6.unwrap_or(Ipv6Addr::UNSPECIFIED)), 0),
            }
        }
        None => match server {
            SocketAddr::V4(_) => SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
            SocketAddr::V6(_) => SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0),
        },
    };
    socket.bind(&local.into())?;
    socket.connect(&server.into())?;
    let socket = tokio::net::UdpSocket::from_std(socket.into())?;
    socket.send(query).await?;
    let mut buf = vec![0u8; 4096];
    let wait = async {
        loop {
            let n = socket.recv(&mut buf).await?;
            if accept(&buf[..n]) {
                return Ok(buf[..n].to_vec());
            }
        }
    };
    match tokio::time::timeout(timeout, wait).await {
        Ok(r) => r,
        Err(_) => Err(io::Error::new(io::ErrorKind::TimedOut, "no answer in time")),
    }
}

/// Connects to the first reachable address, racing families (RFC 8305 style):
/// each next attempt starts after a short stagger unless the previous one already failed.
pub async fn connect_any(
    bind: Option<&BindSpec>,
    addrs: &[SocketAddr],
    timeout: Duration,
) -> io::Result<(TcpStream, SocketAddr)> {
    const STAGGER: Duration = Duration::from_millis(250);
    let candidates: Vec<SocketAddr> =
        interleave_families(addrs).into_iter().filter(|a| bind.is_none_or(|b| b.supports(a))).collect();
    // Without a routable IPv6 address, every IPv6 attempt only costs the stagger delay.
    let candidates: Vec<SocketAddr> =
        if bind.is_none() && candidates.iter().any(SocketAddr::is_ipv4) && !has_global_v6() {
            candidates.into_iter().filter(SocketAddr::is_ipv4).collect()
        } else {
            candidates
        };
    if candidates.is_empty() {
        return Err(io::Error::new(io::ErrorKind::AddrNotAvailable, "no address usable on this interface"));
    }
    let mut set = tokio::task::JoinSet::new();
    let mut last_err = None;
    let mut next = 0usize;
    loop {
        if next < candidates.len() {
            let addr = candidates[next];
            let bind = bind.cloned();
            set.spawn(async move { (connect(bind.as_ref(), addr, timeout).await, addr) });
            next += 1;
        }
        if set.is_empty() {
            break;
        }
        let wait = if next < candidates.len() { STAGGER } else { timeout + Duration::from_secs(1) };
        match tokio::time::timeout(wait, set.join_next()).await {
            Ok(Some(Ok((Ok(stream), addr)))) => return Ok((stream, addr)),
            Ok(Some(Ok((Err(e), _)))) => last_err = Some(e),
            Ok(Some(Err(e))) => last_err = Some(io::Error::other(e)),
            Ok(None) => break,
            Err(_) => {} // stagger elapsed: start the next candidate
        }
    }
    Err(last_err.unwrap_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "connect timed out")))
}

/// Whether any interface has a routable IPv6 address (cached for a few seconds).
fn has_global_v6() -> bool {
    use std::sync::Mutex;
    use std::time::Instant;
    static CACHE: Mutex<Option<(Instant, bool)>> = Mutex::new(None);
    let mut cache = CACHE.lock().unwrap();
    if let Some((at, value)) = *cache
        && at.elapsed() < Duration::from_secs(5)
    {
        return value;
    }
    let global = |i: &Interface| i.v6().is_some_and(|a| (a.segments()[0] & 0xe000) == 0x2000);
    let value = usable_interfaces().is_ok_and(|l| l.iter().any(global));
    *cache = Some((Instant::now(), value));
    value
}

fn interleave_families(addrs: &[SocketAddr]) -> Vec<SocketAddr> {
    let first_v6 = addrs.first().is_some_and(SocketAddr::is_ipv6);
    let (first, second): (Vec<SocketAddr>, Vec<SocketAddr>) =
        addrs.iter().partition(|a| a.is_ipv6() == first_v6);
    let mut out = Vec::with_capacity(addrs.len());
    let (mut a, mut b) = (first.into_iter(), second.into_iter());
    loop {
        match (a.next(), b.next()) {
            (None, None) => break,
            (x, y) => {
                out.extend(x);
                out.extend(y);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_at_least_loopback() {
        let all = list_interfaces().unwrap();
        assert!(all.iter().any(|i| i.medium == Medium::Loopback), "{all:#?}");
    }

    #[test]
    fn interleaves() {
        let a: Vec<SocketAddr> =
            ["1.1.1.1:1", "2.2.2.2:1", "[::1]:1"].iter().map(|s| s.parse().unwrap()).collect();
        let out = interleave_families(&a);
        assert!(out[0].is_ipv4() && out[1].is_ipv6() && out[2].is_ipv4());
    }

    /// A socket pinned to an interface must carry that interface's address as
    /// its source when it reaches a listener on the same interface.
    #[tokio::test]
    async fn bound_connect_uses_interface_address() {
        let ifaces = usable_interfaces().unwrap();
        for iface in ifaces.iter().filter(|i| i.v4().is_some()) {
            let ip = iface.v4().unwrap();
            let Ok(listener) = tokio::net::TcpListener::bind((ip, 0)).await else { continue };
            let addr = listener.local_addr().unwrap();
            let spec = iface.bind_spec();
            let (client, server) =
                tokio::join!(connect(Some(&spec), addr, Duration::from_secs(3)), listener.accept());
            let client = client.unwrap_or_else(|e| panic!("{}: {e}", iface.label));
            let (_, peer) = server.unwrap();
            assert_eq!(peer.ip(), IpAddr::V4(ip));
            assert_eq!(client.local_addr().unwrap().ip(), IpAddr::V4(ip));
        }
    }
}

#[cfg(test)]
mod cost_tests {
    use super::*;

    #[test]
    fn connection_costs_have_plain_reasons() {
        assert_eq!(metered_reason(1), None, "unrestricted");
        assert_eq!(metered_reason(0), None, "unknown");
        assert_eq!(metered_reason(1 | 0x2_0000), None, "congested is not a cost");
        assert_eq!(metered_reason(4), Some("charged by the amount of data"));
        assert_eq!(metered_reason(2), Some("has a data allowance"));
        assert_eq!(metered_reason(4 | 0x4_0000), Some("roaming"));
        assert_eq!(metered_reason(2 | 0x1_0000), Some("over its data limit"));
    }

    #[test]
    fn the_network_name_outranks_the_adapter() {
        let mut i = Interface {
            index: 1,
            name: "{GUID}".into(),
            label: "Wi-Fi".into(),
            description: String::new(),
            medium: Medium::Wifi,
            up: true,
            has_gateway: true,
            gateways: Vec::new(),
            link_bps: 0,
            addrs: Vec::new(),
            dns: Vec::new(),
            network: None,
            metered: None,
        };
        assert_eq!(i.key(), "{GUID}");
        i.network = Some("Cafe".into());
        assert_eq!(i.key(), "Cafe");
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    /// The system's network list can be read without crashing and names the networks
    /// that are up (a machine without any network up is not an error).
    #[test]
    fn the_network_list_manager_answers() {
        let list = super::list_interfaces().unwrap();
        for i in list.iter().filter(|i| i.up && i.has_gateway) {
            println!("{} -> network {:?}, metered {:?}", i.label, i.network, i.metered);
        }
        assert!(list.iter().all(|i| i.network.as_deref() != Some("")));
    }
}
