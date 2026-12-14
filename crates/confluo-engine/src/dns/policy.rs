//! Which names the system alone may answer.
//!
//! A computer answers some names from other sources than the DNS server of a network: its hosts
//! file, `.local` and single-label names, the search suffixes of the company or the router, and on
//! Windows the Name Resolution Policy Table (NRPT: group policy and DirectAccess rules that send
//! a namespace to servers of their own). A per-network resolver that asked the wrong server for
//! such a name would get "no such name" or, worse, an outsider's answer. So these always go to the
//! system resolver, and where the policy cannot be read for certain, everything does.

use std::collections::HashSet;

/// What the system answers by itself.
#[derive(Debug, Clone, Default)]
pub struct Policy {
    /// Names (lower case) written in the hosts file.
    hosts: HashSet<String>,
    /// Suffixes (lower case, no leading dot) of the search list and the connections' domains.
    suffixes: Vec<String>,
    /// Namespaces of NRPT rules (lower case, no leading dot); `.` means every name.
    nrpt: Vec<String>,
    /// The policy could not be read for certain: nothing is resolved here.
    pub unsure: bool,
}

fn lower(s: &str) -> String {
    s.trim().trim_matches('.').to_ascii_lowercase()
}

impl Policy {
    /// Builds a policy from what was read: the text of a hosts file, search suffixes, NRPT namespaces.
    pub fn from_parts(hosts_text: &str, suffixes: &[String], nrpt: &[String], unsure: bool) -> Self {
        let mut hosts = HashSet::new();
        for line in hosts_text.lines().take(100_000) {
            let line = line.split('#').next().unwrap_or("");
            let mut it = line.split_whitespace();
            if it.next().is_none() {
                continue;
            }
            hosts.extend(it.map(lower).filter(|n| !n.is_empty()));
        }
        let suffixes = suffixes.iter().map(|s| lower(s)).filter(|s| !s.is_empty()).collect();
        let nrpt = nrpt.iter().map(|s| lower(s)).collect();
        Self { hosts, suffixes, nrpt, unsure }
    }

    /// Whether the system alone must answer for `name`.
    pub fn system_only(&self, name: &str) -> bool {
        let n = lower(name);
        if self.unsure
            || n.is_empty()
            || crate::http::is_local_name(&n)
            || n.parse::<std::net::IpAddr>().is_ok()
        {
            return true;
        }
        if n.ends_with(".arpa") || self.hosts.contains(&n) {
            return true;
        }
        let under = |suffix: &str| n == suffix || n.ends_with(&format!(".{suffix}"));
        // A rule for ".", or one that names nothing, covers everything.
        self.nrpt.iter().any(|ns| ns.is_empty() || under(ns)) || self.suffixes.iter().any(|s| under(s))
    }
}

#[cfg(windows)]
mod windows {
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_LOCAL_MACHINE, KEY_READ, REG_EXPAND_SZ, REG_MULTI_SZ, REG_SZ, RegCloseKey, RegEnumKeyExW,
        RegOpenKeyExW, RegQueryValueExW,
    };

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn open(path: &str) -> Option<HKEY> {
        let mut key: HKEY = std::ptr::null_mut();
        // SAFETY: `path` is NUL-terminated and `key` is written only on success.
        let rc = unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, wide(path).as_ptr(), 0, KEY_READ, &mut key) };
        (rc == 0).then_some(key)
    }

    /// `Ok(None)` when the key does not exist at all, `Err` when it exists and could not be read.
    pub fn subkeys(path: &str) -> Result<Option<Vec<String>>, ()> {
        let Some(key) = open(path) else { return Ok(None) };
        let mut out = Vec::new();
        for i in 0..4096u32 {
            let mut buf = [0u16; 256];
            let mut len = buf.len() as u32;
            // SAFETY: the buffer and its length are ours and match.
            let rc = unsafe {
                RegEnumKeyExW(
                    key,
                    i,
                    buf.as_mut_ptr(),
                    &mut len,
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            match rc {
                0 => out.push(String::from_utf16_lossy(&buf[..len as usize])),
                259 => break, // ERROR_NO_MORE_ITEMS
                _ => {
                    // SAFETY: `key` is open.
                    unsafe { RegCloseKey(key) };
                    return Err(());
                }
            }
        }
        // SAFETY: `key` is open.
        unsafe { RegCloseKey(key) };
        Ok(Some(out))
    }

    /// The strings of a value: one for a text value, several for a list. `None` if it is not there.
    pub fn strings(path: &str, name: &str) -> Option<Vec<String>> {
        let key = open(path)?;
        let mut kind = 0u32;
        let mut size = 0u32;
        let n = wide(name);
        // SAFETY: first call only asks for the size.
        let rc = unsafe {
            RegQueryValueExW(key, n.as_ptr(), std::ptr::null(), &mut kind, std::ptr::null_mut(), &mut size)
        };
        let mut result = None;
        if rc == 0 && size > 0 && size <= 1 << 20 && matches!(kind, REG_SZ | REG_EXPAND_SZ | REG_MULTI_SZ) {
            let mut buf = vec![0u8; size as usize];
            // SAFETY: `buf` holds `size` bytes.
            let rc2 = unsafe {
                RegQueryValueExW(key, n.as_ptr(), std::ptr::null(), &mut kind, buf.as_mut_ptr(), &mut size)
            };
            if rc2 == 0 {
                let units: Vec<u16> =
                    buf[..size as usize].as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
                let list: Vec<String> = units
                    .split(|&u| u == 0)
                    .map(String::from_utf16_lossy)
                    .filter(|s| !s.trim().is_empty())
                    .collect();
                result = Some(list);
            }
        }
        // SAFETY: `key` is open.
        unsafe { RegCloseKey(key) };
        result
    }
}

/// Reads the policy of this computer. Where it cannot be read for certain, the answer says so.
pub fn read() -> Policy {
    #[cfg(windows)]
    {
        read_windows()
    }
    #[cfg(not(windows))]
    {
        read_unix()
    }
}

#[cfg(windows)]
fn read_windows() -> Policy {
    use windows as reg;
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let (hosts_text, mut unsure) =
        match std::fs::read_to_string(format!(r"{root}\System32\drivers\etc\hosts")) {
            Ok(t) => (t, false),
            Err(e) => (String::new(), e.kind() != std::io::ErrorKind::NotFound),
        };
    let mut nrpt: Vec<String> = Vec::new();
    // The two places Windows keeps NRPT rules: group policy, and the local store (DirectAccess,
    // VPN profiles). Every rule is a subkey with a `Name` list of namespaces.
    for base in [
        r"SOFTWARE\Policies\Microsoft\Windows NT\DNSClient\DnsPolicyConfig",
        r"SYSTEM\CurrentControlSet\Services\Dnscache\Parameters\DnsPolicyConfig",
    ] {
        match reg::subkeys(base) {
            Ok(None) => {}
            Err(()) => unsure = true,
            Ok(Some(rules)) => {
                for rule in rules {
                    match reg::strings(&format!(r"{base}\{rule}"), "Name") {
                        Some(names) if !names.is_empty() => nrpt.extend(names),
                        // A rule whose namespace cannot be read may be a rule for everything.
                        _ => unsure = true,
                    }
                }
            }
        }
    }
    let tcpip = r"SYSTEM\CurrentControlSet\Services\Tcpip\Parameters";
    let mut suffixes: Vec<String> = Vec::new();
    for value in ["Domain", "NV Domain", "SearchList"] {
        for s in reg::strings(tcpip, value).unwrap_or_default() {
            suffixes.extend(s.split([',', ' ']).map(str::to_owned));
        }
    }
    if let Ok(Some(adapters)) = reg::subkeys(&format!(r"{tcpip}\Interfaces")) {
        for a in adapters {
            for value in ["Domain", "DhcpDomain", "SearchList"] {
                for s in reg::strings(&format!(r"{tcpip}\Interfaces\{a}"), value).unwrap_or_default() {
                    suffixes.extend(s.split([',', ' ']).map(str::to_owned));
                }
            }
        }
    }
    Policy::from_parts(&hosts_text, &suffixes, &nrpt, unsure)
}

#[cfg(not(windows))]
fn read_unix() -> Policy {
    let hosts = std::fs::read_to_string("/etc/hosts").unwrap_or_default();
    let mut suffixes = Vec::new();
    let mut unsure = false;
    match std::fs::read_to_string("/etc/resolv.conf") {
        Ok(t) => {
            for l in t.lines() {
                let mut it = l.split_whitespace();
                if matches!(it.next(), Some("search" | "domain")) {
                    suffixes.extend(it.map(str::to_owned));
                }
            }
        }
        Err(e) => unsure = e.kind() != std::io::ErrorKind::NotFound,
    }
    Policy::from_parts(&hosts, &suffixes, &[], unsure)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(hosts: &str, suffixes: &[&str], nrpt: &[&str], unsure: bool) -> Policy {
        let s: Vec<String> = suffixes.iter().map(|s| (*s).to_string()).collect();
        let n: Vec<String> = nrpt.iter().map(|s| (*s).to_string()).collect();
        Policy::from_parts(hosts, &s, &n, unsure)
    }

    #[test]
    fn names_the_system_knows_from_other_sources_go_to_the_system() {
        let pol = p(
            "127.0.0.1 localhost\n10.0.0.5 build.example.com tools.example.com # a comment\n",
            &["corp.example"],
            &[],
            false,
        );
        for n in [
            "build.example.com",
            "TOOLS.example.com.",
            "localhost",
            "nas",
            "printer.local",
            "router.lan",
            "x.home.arpa",
            "wiki.corp.example",
            "corp.example",
            "4.3.2.1.in-addr.arpa",
            "10.0.0.1",
        ] {
            assert!(pol.system_only(n), "{n}");
        }
        for n in ["example.com", "files.example.com", "notcorp.example", "cdn.example.org"] {
            assert!(!pol.system_only(n), "{n}");
        }
    }

    #[test]
    fn a_namespace_rule_of_the_policy_table_covers_its_names_and_a_dot_covers_all() {
        let pol = p("", &[], &[".contoso.com", "intranet.example"], false);
        assert!(pol.system_only("app.contoso.com") && pol.system_only("contoso.com"));
        assert!(pol.system_only("intranet.example") && pol.system_only("a.intranet.example"));
        assert!(!pol.system_only("files.example.com"));
        let all = p("", &[], &["."], false);
        assert!(all.system_only("files.example.com"));
        // A policy that could not be read for certain leaves everything to the system.
        assert!(p("", &[], &[], true).system_only("files.example.com"));
    }

    /// What this computer says, read for real: it must read without panic and say what it found.
    #[test]
    fn this_computers_policy_can_be_read() {
        let pol = read();
        assert!(pol.system_only("localhost"));
        println!(
            "unsure={} hosts={} suffixes={:?} nrpt={:?}",
            pol.unsure,
            pol.hosts.len(),
            pol.suffixes,
            pol.nrpt
        );
    }
}
