//! The one question this program puts to a network: Windows asks it, through the interface given.
//!
//! `DnsQueryEx` takes the index of an interface. Windows then asks the servers of that interface
//! and nobody else's, and does what it does for every program: encrypted DNS where the owner
//! switched it on, the Name Resolution Policy Table, the hosts file, its cache. This file reads
//! the records it returns (a list of records in Windows' own memory, bounded here) and nothing
//! else; no DNS message of ours ever travels the network.

use std::net::IpAddr;

pub const TYPE_A: u16 = 1;
pub const TYPE_AAAA: u16 = 28;
pub const TYPE_HTTPS: u16 = 65;

/// Addresses taken from one answer.
pub const MAX_ADDRS: usize = 16;
/// An ECH configuration list is a few hundred bytes.
const MAX_ECH: usize = 2048;
/// Records of one answer that are looked at.
#[cfg_attr(not(windows), allow(dead_code))]
const MAX_RECORDS: usize = 64;

/// Whether this system can ask through a given network.
pub const CAN_ASK: bool = cfg!(windows);

/// What came back.
#[derive(Debug, Clone, Default)]
pub struct Found {
    pub addrs: Vec<IpAddr>,
    /// An ECH configuration list (with its two-byte length) from an HTTPS record.
    pub ech: Option<Vec<u8>>,
}

/// Why there is no usable answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reject {
    /// Nothing came back in time.
    NotAnswered,
    /// The server failed or refused, or the question could not be put.
    Failed,
    NoSuchName,
    Empty,
    TooMany,
    Inward,
    Bogus,
}

impl Reject {
    pub fn words(self) -> &'static str {
        match self {
            Reject::NotAnswered => "the network did not answer",
            Reject::Failed => "the network's server failed or refused",
            Reject::NoSuchName => "the network does not know the name",
            Reject::Empty => "the network has no address for the name",
            Reject::TooMany => "the answer carried more than any real one",
            Reject::Inward => "a public name was answered with an address inside the network",
            Reject::Bogus => "the answer held an address no server should name",
        }
    }
}

/// Asks through interface `index` for `qtype` of `name`. Blocks until Windows has an answer.
#[cfg(windows)]
pub fn ask(index: u32, name: &str, qtype: u16) -> Result<Found, Reject> {
    use std::ffi::c_void;
    use std::ptr;
    use windows_sys::Win32::NetworkManagement::Dns::{
        DNS_QUERY_NO_MULTICAST, DNS_QUERY_REQUEST, DNS_QUERY_REQUEST_VERSION1, DNS_QUERY_RESULT,
        DNS_QUERY_RESULTS_VERSION1, DNS_RECORDA, DnsFree, DnsFreeRecordList, DnsQueryEx,
    };

    let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
    let request = DNS_QUERY_REQUEST {
        Version: DNS_QUERY_REQUEST_VERSION1,
        QueryName: wide.as_ptr(),
        QueryType: qtype,
        // Never multicast: names meant for the local link are the system resolver's.
        QueryOptions: u64::from(DNS_QUERY_NO_MULTICAST),
        pDnsServerList: ptr::null_mut(),
        InterfaceIndex: index,
        pQueryCompletionCallback: None,
        pQueryContext: ptr::null_mut(),
    };
    // SAFETY: a zeroed result with its version set is what the call expects; the request outlives it.
    let mut result: DNS_QUERY_RESULT = unsafe { std::mem::zeroed() };
    result.Version = DNS_QUERY_RESULTS_VERSION1;
    // SAFETY: both structures are valid for the call, and with no callback it returns when done.
    let status = unsafe { DnsQueryEx(&request, &mut result, ptr::null_mut()) };
    let head: *mut DNS_RECORDA = result.pQueryRecords;
    let out = read_records(status, result.QueryStatus, head, qtype, name);
    if !head.is_null() {
        // SAFETY: the list came from this call and is freed once.
        unsafe { DnsFree(head as *const c_void, DnsFreeRecordList) };
    }
    out
}

#[cfg(windows)]
fn read_records(
    status: i32,
    query_status: i32,
    head: *mut windows_sys::Win32::NetworkManagement::Dns::DNS_RECORDA,
    qtype: u16,
    name: &str,
) -> Result<Found, Reject> {
    use windows_sys::Win32::NetworkManagement::Dns::{DNS_TYPE_A, DNS_TYPE_AAAA, DNS_TYPE_HTTPS};

    const ERROR_TIMEOUT: i32 = 1460;
    const NAME_ERROR: i32 = 9003;
    const NO_RECORDS: i32 = 9501;
    let code = if status != 0 { status } else { query_status };
    if code != 0 {
        return Err(match code {
            NAME_ERROR => Reject::NoSuchName,
            NO_RECORDS => Reject::Empty,
            ERROR_TIMEOUT => Reject::NotAnswered,
            _ => Reject::Failed,
        });
    }
    let mut found = Found::default();
    let mut best: Option<u16> = None;
    let mut p = head;
    let mut seen = 0usize;
    while !p.is_null() && seen < MAX_RECORDS {
        seen += 1;
        // SAFETY: a list Windows returned, valid until it is freed by the caller.
        let r = unsafe { &*p };
        p = r.pNext;
        if r.wType != qtype {
            continue;
        }
        // SAFETY: the union member read is the one the record's type names.
        match r.wType {
            t if t == DNS_TYPE_A => {
                let a = unsafe { r.Data.A.IpAddress };
                found.addrs.push(IpAddr::from(a.to_ne_bytes()));
            }
            t if t == DNS_TYPE_AAAA => {
                let a = unsafe { r.Data.AAAA.Ip6Address.IP6Byte };
                found.addrs.push(IpAddr::from(a));
            }
            t if t == DNS_TYPE_HTTPS => {
                // The data is either the record as it came on the wire or Windows' parsed structure;
                // its length says which (see `https_record`).
                // SAFETY: `wDataLength` bytes of the record's own data follow the header.
                let raw = unsafe {
                    std::slice::from_raw_parts(
                        std::ptr::addr_of!(r.Data).cast::<u8>(),
                        usize::from(r.wDataLength),
                    )
                };
                if let Some((priority, ech)) = https_record(raw, name, &read_memory)
                    && best.is_none_or(|b| priority < b)
                {
                    found.ech = Some(ech);
                    best = Some(priority);
                }
            }
            _ => {}
        }
        if found.addrs.len() > MAX_ADDRS {
            return Err(Reject::TooMany);
        }
    }
    if found.addrs.is_empty() && found.ech.is_none() {
        return Err(Reject::Empty);
    }
    Ok(found)
}

/// Reads memory of this process without ever faulting: false where it cannot be read.
#[cfg(windows)]
fn read_memory(addr: usize, out: &mut [u8]) -> bool {
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut got = 0usize;
    // SAFETY: the call checks the address itself and reports failure; `out` is valid for its length.
    let ok = unsafe {
        ReadProcessMemory(GetCurrentProcess(), addr as *const _, out.as_mut_ptr().cast(), out.len(), &mut got)
    };
    ok != 0 && got == out.len()
}

/// Windows' parsed form of an HTTPS record (`DNS_SVCB_DATA`) and its parameters, as C lays them out.
#[repr(C)]
struct SvcbData {
    priority: u16,
    target: usize,
    n_params: u16,
    params: usize,
}

#[repr(C)]
struct SvcbParam {
    key: u16,
    value: usize,
}

const SVCB_PARAMS_MAX: usize = 32;

/// The data of an HTTPS record in either shape Windows may hand over. The wire form (RFC 9460) is
/// what Windows 11 gives today. The Windows SDK also documents a parsed structure whose data is
/// exactly `size_of::<SvcbData>()` bytes of pointers; a record of that length is read as that
/// structure, every pointer through `read` (which must fail instead of faulting), and anything
/// that does not look right gives no ECH at all. A wire record of exactly that length is thereby
/// lost too: no ECH is the safe side of the doubt.
pub fn https_record(
    raw: &[u8],
    name: &str,
    read: &dyn Fn(usize, &mut [u8]) -> bool,
) -> Option<(u16, Vec<u8>)> {
    if raw.len() != std::mem::size_of::<SvcbData>() {
        return https_rdata(raw, name);
    }
    use std::mem::{align_of, offset_of, size_of};
    let word = |at: usize| -> usize {
        let mut b = [0u8; size_of::<usize>()];
        b.copy_from_slice(&raw[at..at + size_of::<usize>()]);
        usize::from_ne_bytes(b)
    };
    let priority =
        u16::from_ne_bytes([raw[offset_of!(SvcbData, priority)], raw[offset_of!(SvcbData, priority) + 1]]);
    let n = usize::from(u16::from_ne_bytes([
        raw[offset_of!(SvcbData, n_params)],
        raw[offset_of!(SvcbData, n_params) + 1],
    ]));
    let (target, params) = (word(offset_of!(SvcbData, target)), word(offset_of!(SvcbData, params)));
    let sane = |p: usize| p >= 0x10000 && p.is_multiple_of(align_of::<usize>());
    if priority == 0 || n == 0 || n > SVCB_PARAMS_MAX || !sane(params) {
        return None;
    }
    if target != 0 {
        let mut text = Vec::new();
        loop {
            let mut b = [0u8; 1];
            if text.len() > 253 || !read(target + text.len(), &mut b) {
                return None;
            }
            if b[0] == 0 {
                break;
            }
            text.push(b[0]);
        }
        let text = String::from_utf8_lossy(&text);
        let text = text.trim_end_matches('.');
        if !text.is_empty() && !text.eq_ignore_ascii_case(name.trim_end_matches('.')) {
            return None;
        }
    }
    for i in 0..n {
        let mut one = [0u8; size_of::<SvcbParam>()];
        if !read(params + i * size_of::<SvcbParam>(), &mut one) {
            return None;
        }
        let key = u16::from_ne_bytes([one[0], one[1]]);
        if key != 5 {
            continue;
        }
        let mut v = [0u8; size_of::<usize>()];
        v.copy_from_slice(&one[offset_of!(SvcbParam, value)..][..size_of::<usize>()]);
        let value = usize::from_ne_bytes(v);
        let mut len = [0u8; 2];
        if !sane(value) || !read(value, &mut len) {
            return None;
        }
        let len = usize::from(u16::from_ne_bytes(len));
        if len == 0 || len > MAX_ECH {
            return None;
        }
        let mut list = vec![0u8; len];
        return read(value + 2, &mut list).then(|| (priority, ech_list(&list)));
    }
    None
}

/// Reads an HTTPS record (RFC 9460) as it is on the wire: its priority and its ECH configuration
/// list (with its own two-byte length), only for a record in service mode (priority not zero)
/// that speaks for the name itself (its target is empty or the name). Bounded: no length is
/// followed past the end, no list longer than 2048 bytes is taken.
pub fn https_rdata(raw: &[u8], name: &str) -> Option<(u16, Vec<u8>)> {
    let priority = u16::from_be_bytes([*raw.first()?, *raw.get(1)?]);
    if priority == 0 {
        return None;
    }
    let mut at = 2;
    let mut target = String::new();
    loop {
        let n = usize::from(*raw.get(at)?);
        at += 1;
        if n == 0 {
            break;
        }
        // Names in this record are not compressed; a pointer or a label this long is not one.
        if n > 63 {
            return None;
        }
        let label = raw.get(at..at + n)?;
        at += n;
        if !target.is_empty() {
            target.push('.');
        }
        target.push_str(&String::from_utf8_lossy(label));
        if target.len() > 253 {
            return None;
        }
    }
    if !target.is_empty() && !target.eq_ignore_ascii_case(name.trim_end_matches('.')) {
        return None;
    }
    while at < raw.len() {
        let key = u16::from_be_bytes([*raw.get(at)?, *raw.get(at + 1)?]);
        let n = usize::from(u16::from_be_bytes([*raw.get(at + 2)?, *raw.get(at + 3)?]));
        let value = raw.get(at + 4..at + 4 + n)?;
        at += 4 + n;
        if key == 5 && !value.is_empty() && value.len() <= MAX_ECH {
            return Some((priority, ech_list(value)));
        }
    }
    None
}

/// The value of the ECH parameter is the configuration list with its own two-byte length; a value
/// without that length gets it.
pub fn ech_list(value: &[u8]) -> Vec<u8> {
    if value.len() > 2 && usize::from(u16::from_be_bytes([value[0], value[1]])) == value.len() - 2 {
        return value.to_vec();
    }
    let mut list = (value.len() as u16).to_be_bytes().to_vec();
    list.extend_from_slice(value);
    list
}

/// Other systems cannot ask through a given network: the system resolver answers.
#[cfg(not(windows))]
pub fn ask(_index: u32, _name: &str, _qtype: u16) -> Result<Found, Reject> {
    Err(Reject::Failed)
}
