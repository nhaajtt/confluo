//! The networks a hand over may listen on, and which of them are ticked by default.
//!
//! Ticked: private addresses (10/8, 172.16/12, 192.168/16) of real network cards. Not ticked,
//! with the reason beside them: public addresses, VPN and Tailscale, virtual adapters (Hyper-V,
//! WSL, Docker, VMs) and carrier-grade ranges. Never 0.0.0.0, never loopback, IPv4 only here.

use std::net::{IpAddr, Ipv4Addr};

use confluo_net::Medium;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Network {
    pub label: String,
    pub ip: IpAddr,
    /// Whether it is ticked when the person has not chosen.
    pub ticked: bool,
    /// Why it is not ticked.
    pub note: Option<&'static str>,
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

pub(super) fn classify(medium: Medium, text: &str, ip: Ipv4Addr) -> (bool, Option<&'static str>) {
    let text = text.to_lowercase();
    if medium == Medium::Tunnel || TUNNEL.iter().any(|w| text.contains(w)) || carrier_grade(ip) {
        return (false, Some("a VPN or tunnel: the other PC is probably not on it"));
    }
    if VIRTUAL.iter().any(|w| text.contains(w)) {
        return (false, Some("a virtual adapter, not a network card"));
    }
    if !private(ip) {
        return (false, Some("a public address: anyone on the internet could knock on it"));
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
            let (ticked, note) = classify(i.medium, &text, *v);
            out.push(Network { label: i.label.clone(), ip: *a, ticked, note });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_private_addresses_of_real_cards_are_ticked() {
        let t = |m, s: &str, ip: &str| classify(m, s, ip.parse().unwrap()).0;
        assert!(t(Medium::Ethernet, "Ethernet Intel I225", "192.168.1.20"));
        assert!(t(Medium::Wifi, "Wi-Fi", "10.1.2.3"));
        assert!(t(Medium::Ethernet, "Ethernet", "172.20.0.4"));
        assert!(!t(Medium::Ethernet, "Ethernet", "8.8.8.8"));
        assert!(!t(Medium::Ethernet, "vEthernet (WSL)", "172.28.0.1"));
        assert!(!t(Medium::Ethernet, "Hyper-V Virtual Ethernet Adapter", "192.168.50.1"));
        assert!(!t(Medium::Other, "Tailscale", "100.101.102.103"));
        assert!(!t(Medium::Tunnel, "Local", "10.8.0.2"));
        assert!(!t(Medium::Ethernet, "Docker", "172.17.0.1"));
        assert!(classify(Medium::Ethernet, "Ethernet", "1.2.3.4".parse().unwrap()).1.is_some());
    }
}
