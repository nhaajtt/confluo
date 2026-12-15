//! The networks a hand over may listen on, and which of them are ticked by default.
//!
//! Ticked: private addresses (10/8, 172.16/12, 192.168/16) of real network cards that Windows does
//! not call public. Not ticked, with the reason beside them: public addresses, networks Windows
//! calls public (a cafe's Wi-Fi with a private address), VPN and Tailscale, virtual adapters
//! (Hyper-V, WSL, Docker, VMs) and carrier-grade ranges. Never 0.0.0.0, never loopback, IPv4 only here.

use std::net::{IpAddr, Ipv4Addr};

use confluo_net::{Medium, Profile};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Network {
    pub label: String,
    pub ip: IpAddr,
    /// Whether it is ticked when the person has not chosen.
    pub ticked: bool,
    /// Why it is not ticked.
    pub note: Option<&'static str>,
    /// The same reason as a word for a window to put in its own language: `tunnel`, `virtual`,
    /// `public_address` or `public_network`.
    pub reason: Option<&'static str>,
    /// How Windows reads this network (read only, never changed); `None` when it does not say.
    pub profile: Option<Profile>,
}

impl Network {
    /// What to tell the person when the system calls this network public: its firewall then usually
    /// keeps the other PC out, whatever Confluo does.
    pub fn public_warning(&self) -> Option<String> {
        (self.profile == Some(Profile::Public)).then(|| {
            format!(
                "Windows calls {} a public network and usually keeps other PCs out of it. If the other PC cannot connect, \
                 set this network to private in Windows Settings > Network, if you trust it.",
                self.label
            )
        })
    }
}

const VIRTUAL: &[&str] =
    &["hyper-v", "vethernet", "wsl", "docker", "virtualbox", "vmware", "virtual", "vbox", "podman", "bridge"];
const TUNNEL: &[&str] =
    &["tailscale", "wireguard", "vpn", "zerotier", "tap-", "tun", "openvpn", "nordlynx", "wintun", "proton"];

fn private(v: Ipv4Addr) -> bool {
    v.is_private()
}

fn carrier_grade(v: Ipv4Addr) -> bool {
    v.octets()[0] == 100 && (v.octets()[1] & 0xc0) == 64
}

/// Why a network is not ticked: the code for a window and the words for the places that speak English.
pub(super) type Why = (&'static str, &'static str);

pub(super) fn classify(
    medium: Medium,
    text: &str,
    ip: Ipv4Addr,
    profile: Option<Profile>,
) -> (bool, Option<Why>) {
    let text = text.to_lowercase();
    if medium == Medium::Tunnel || TUNNEL.iter().any(|w| text.contains(w)) || carrier_grade(ip) {
        return (false, Some(("tunnel", "a VPN or tunnel: the other PC is probably not on it")));
    }
    if VIRTUAL.iter().any(|w| text.contains(w)) {
        return (false, Some(("virtual", "a virtual adapter, not a network card")));
    }
    if !private(ip) {
        return (
            false,
            Some(("public_address", "a public address: anyone on the internet could knock on it")),
        );
    }
    // A private address on a network Windows calls public (a cafe, a hotel): strangers are on it.
    if profile == Some(Profile::Public) {
        return (
            false,
            Some((
                "public_network",
                "a network Windows calls public: strangers may be on it, so tick it only if you trust it",
            )),
        );
    }
    (true, None)
}

/// Every address of every network that is up, with its default tick.
pub fn networks() -> Vec<Network> {
    let Ok(all) = confluo_net::list_interfaces() else { return Vec::new() };
    let mut out = Vec::new();
    for i in all.iter().filter(|i| i.up && i.medium != Medium::Loopback) {
        for a in &i.addrs {
            let IpAddr::V4(v) = a else { continue };
            if v.is_loopback() || v.is_link_local() || v.is_unspecified() {
                continue;
            }
            let text = format!("{} {} {}", i.label, i.name, i.description);
            let (ticked, why) = classify(i.medium, &text, *v, i.profile);
            out.push(Network {
                label: i.label.clone(),
                ip: *a,
                ticked,
                note: why.map(|w| w.1),
                reason: why.map(|w| w.0),
                profile: i.profile,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_private_addresses_of_real_cards_are_ticked() {
        let t = |m, s: &str, ip: &str| classify(m, s, ip.parse().unwrap(), Some(Profile::Private)).0;
        assert!(t(Medium::Ethernet, "Ethernet Intel I225", "192.168.1.20"));
        assert!(t(Medium::Wifi, "Wi-Fi", "10.1.2.3"));
        assert!(t(Medium::Ethernet, "Ethernet", "172.20.0.4"));
        assert!(!t(Medium::Ethernet, "Ethernet", "8.8.8.8"));
        assert!(!t(Medium::Ethernet, "vEthernet (WSL)", "172.28.0.1"));
        assert!(!t(Medium::Ethernet, "Hyper-V Virtual Ethernet Adapter", "192.168.50.1"));
        assert!(!t(Medium::Other, "Tailscale", "100.101.102.103"));
        assert!(!t(Medium::Tunnel, "Local", "10.8.0.2"));
        assert!(!t(Medium::Ethernet, "Docker", "172.17.0.1"));
        assert!(classify(Medium::Ethernet, "Ethernet", "1.2.3.4".parse().unwrap(), None).1.is_some());
        // Nothing said about the network (not Windows, or no answer): as before.
        assert!(classify(Medium::Wifi, "Wi-Fi", "192.168.1.5".parse().unwrap(), None).0);
        assert!(classify(Medium::Wifi, "Wi-Fi", "192.168.1.5".parse().unwrap(), Some(Profile::Domain)).0);
    }

    #[test]
    fn a_network_windows_calls_public_is_not_ticked_even_with_a_private_address() {
        let public = classify(Medium::Wifi, "Wi-Fi", "192.168.1.5".parse().unwrap(), Some(Profile::Public));
        assert!(!public.0, "a public-profile network was ticked");
        assert_eq!(public.1.map(|w| w.0), Some("public_network"));
    }

    #[test]
    fn a_network_windows_calls_public_comes_with_a_warning_and_the_others_do_not() {
        let n = |profile| Network {
            label: "Wi-Fi".into(),
            ip: "192.168.1.5".parse().unwrap(),
            ticked: true,
            note: None,
            reason: None,
            profile,
        };
        assert!(n(Some(Profile::Public)).public_warning().unwrap().contains("Wi-Fi"));
        assert!(n(Some(Profile::Private)).public_warning().is_none());
        assert!(n(Some(Profile::Domain)).public_warning().is_none());
        assert!(n(None).public_warning().is_none());
    }
}
