//! Authenticode: whether a Windows program or installer carries a signature that Windows
//! itself accepts, and whose it is. Windows does the verification (`WinVerifyTrust`, with
//! no window of its own, on a thread with a time limit, on the finished file only; the
//! file is never run or opened by anything else). This reads its answer and words it.
//!
//! What is said: "Signed by <name>, as Windows checked it". The name is the one the
//! certificate states, shown as stated (control and direction characters removed, a
//! length limit). A signature says who, never whether the program is harmless.
//!
//! No signature is normal and says nothing. A signature that does not match the file
//! (the bytes changed after signing) is a plain warning. A signer that cannot be checked
//! now (the revocation server cannot be reached, the certificate has expired and nothing
//! time-stamps the signature, the chain does not end in a root Windows trusts) is "Not
//! checked" with the reason, never passed.
//!
//! Revocation is looked up on the network only when the lookup switch is on; with it off
//! Windows may use only what its own cache already holds, and a certificate whose status
//! the cache does not know is "Not checked".

use std::path::Path;
use std::time::Duration;

/// What Windows said about the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// A valid signature of a publisher Windows trusts, revocation included.
    Signed { subject: String },
    /// The file carries no signature: normal, nothing is said.
    Unsigned,
    /// The kind of file cannot carry a signature, or Windows could not tell: nothing is said.
    Unknown,
    /// A signature is there and does not hold: a plain warning.
    Broken { subject: Option<String>, why: &'static str },
    /// A signature whose certificate no authority Windows trusts stands behind: the name in it
    /// is only what its maker wrote, so it is never worded as "signed by".
    Unvouched { name: Option<String>, why: &'static str },
    /// The signer cannot be checked now, for this reason.
    NotChecked { subject: Option<String>, why: String },
}

/// How long Windows may take for a small file (a revocation server can be slow).
pub const TIME_LIMIT: Duration = Duration::from_secs(25);

/// How long Windows may take for a file of this size: the time for a small one, and one more
/// second for every 50 MiB, because Windows reads the whole file to hash it (a 5 GB installer on a
/// hard disk takes longer than a 5 MB one).
pub fn limit_for(size: u64) -> Duration {
    TIME_LIMIT + Duration::from_secs(size / (50 << 20))
}

/// Extensions of files that carry Authenticode signatures.
pub fn applies_to(name: &str) -> bool {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase());
    matches!(
        ext.as_deref(),
        Some("exe" | "dll" | "msi" | "msix" | "msp" | "appx" | "sys" | "cab" | "ocx" | "scr" | "ps1" | "msu")
    )
}

// HRESULTs of WinVerifyTrust, from winerror.h.
const TRUST_E_PROVIDER_UNKNOWN: u32 = 0x800B_0001;
const TRUST_E_SUBJECT_FORM_UNKNOWN: u32 = 0x800B_0003;
const TRUST_E_SUBJECT_NOT_TRUSTED: u32 = 0x800B_0004;
const TRUST_E_NOSIGNATURE: u32 = 0x800B_0100;
const TRUST_E_BAD_DIGEST: u32 = 0x8009_6010;
const TRUST_E_CERT_SIGNATURE: u32 = 0x8009_6004;
const TRUST_E_TIME_STAMP: u32 = 0x8009_6005;
const TRUST_E_EXPLICIT_DISTRUST: u32 = 0x800B_0111;
const CERT_E_EXPIRED: u32 = 0x800B_0101;
const CERT_E_PURPOSE: u32 = 0x800B_0106;
const CERT_E_UNTRUSTEDROOT: u32 = 0x800B_0109;
const CERT_E_CHAINING: u32 = 0x800B_010A;
const CERT_E_REVOKED: u32 = 0x800B_010C;
const CERT_E_UNTRUSTEDCA: u32 = 0x800B_0112;
const CRYPT_E_NO_REVOCATION_CHECK: u32 = 0x8009_2012;
const CRYPT_E_REVOCATION_OFFLINE: u32 = 0x8009_2013;

/// Words a `WinVerifyTrust` answer. `last_error` is what `GetLastError` said right after the
/// call, which tells "no signature" from "a signature that cannot be read". `network` is
/// whether revocation could be looked up on the network.
pub fn classify(code: i32, last_error: u32, subject: Option<String>, network: bool) -> Verdict {
    let c = code as u32;
    let not_checked = |why: &str| Verdict::NotChecked { subject: subject.clone(), why: why.to_string() };
    match c {
        0 => match subject {
            Some(subject) => Verdict::Signed { subject },
            // Valid, but the certificate could not be read: no name to say, so none is claimed.
            None => Verdict::NotChecked { subject: None, why: "its signer's name could not be read".into() },
        },
        TRUST_E_NOSIGNATURE => {
            if matches!(
                last_error,
                TRUST_E_NOSIGNATURE | TRUST_E_SUBJECT_FORM_UNKNOWN | TRUST_E_PROVIDER_UNKNOWN
            ) {
                Verdict::Unsigned
            } else {
                Verdict::Broken { subject, why: "Windows could not read it" }
            }
        }
        TRUST_E_SUBJECT_FORM_UNKNOWN | TRUST_E_PROVIDER_UNKNOWN => Verdict::Unknown,
        TRUST_E_BAD_DIGEST => Verdict::Broken {
            subject,
            why: "the file does not match it: the bytes were changed after it was signed, or the file is damaged",
        },
        TRUST_E_CERT_SIGNATURE => Verdict::Broken { subject, why: "the signature in the file is damaged" },
        CERT_E_REVOKED => Verdict::Broken { subject, why: "the certificate it was signed with was revoked" },
        CERT_E_EXPIRED => Verdict::Unvouched {
            name: subject,
            why: "its certificate has expired and nothing time-stamps the signature, so no authority Windows trusts stands behind it now",
        },
        CRYPT_E_REVOCATION_OFFLINE => not_checked(if network {
            "Windows could not reach the server that says whether the signing certificate was revoked"
        } else {
            "looking things up is turned off, and Windows had no earlier answer on whether the signing certificate was revoked"
        }),
        CRYPT_E_NO_REVOCATION_CHECK => {
            not_checked("the signing certificate gives no way to check whether it was revoked")
        }
        CERT_E_UNTRUSTEDROOT | CERT_E_UNTRUSTEDCA => {
            Verdict::Unvouched { name: subject, why: "no authority Windows trusts stands behind it" }
        }
        CERT_E_CHAINING => Verdict::Unvouched {
            name: subject,
            why: "its certificates do not lead to an authority Windows trusts",
        },
        // Windows itself says no: an answer, not a gap.
        TRUST_E_EXPLICIT_DISTRUST | TRUST_E_SUBJECT_NOT_TRUSTED => {
            Verdict::Broken { subject, why: "Windows does not trust the publisher of this signature" }
        }
        CERT_E_PURPOSE => {
            Verdict::Unvouched { name: subject, why: "its certificate is not meant for signing programs" }
        }
        TRUST_E_TIME_STAMP => {
            Verdict::Unvouched { name: subject, why: "the time stamp on the signature is not valid" }
        }
        other => Verdict::NotChecked {
            subject,
            why: format!("Windows did not accept the signature (code 0x{other:08X})"),
        },
    }
}

/// A name from a certificate, as the certificate states it: control and direction
/// characters are dropped (they can hide or reorder text), runs of spaces collapse,
/// and the length is limited.
pub fn tidy_name(raw: &str) -> String {
    let kept: String = raw
        .chars()
        .filter(|c| {
            !c.is_control()
                && !matches!(*c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2069}' | '\u{FEFF}')
        })
        .collect();
    let mut out = kept.split_whitespace().collect::<Vec<_>>().join(" ");
    if out.chars().count() > 120 {
        out = out.chars().take(120).collect::<String>() + "...";
    }
    out
}

/// The organisation (else the common name) in a certificate's subject, tidied.
pub fn subject_of(der: &[u8]) -> Option<String> {
    use x509_parser::prelude::*;
    let (_, cert) = X509Certificate::from_der(der).ok()?;
    let s = cert.subject();
    let pick = |it: &mut dyn Iterator<Item = &AttributeTypeAndValue<'_>>| {
        it.next().and_then(|a| a.as_str().ok().map(tidy_name)).filter(|n| !n.is_empty())
    };
    pick(&mut s.iter_organization()).or_else(|| pick(&mut s.iter_common_name()))
}

/// Asks Windows about the file at `path`, with a time limit. `network`: whether revocation
/// may be looked up on the network (the lookup switch). `None` where there is no Windows.
pub fn check(path: &Path, network: bool) -> Option<Verdict> {
    let size = std::fs::metadata(path).map_or(0, |m| m.len());
    check_within(path, network, limit_for(size))
}

#[cfg(windows)]
pub fn check_within(path: &Path, network: bool, limit: Duration) -> Option<Verdict> {
    let (tx, rx) = std::sync::mpsc::channel();
    let path = path.to_path_buf();
    // A thread of its own: Windows may wait on a revocation server, and nothing here waits for it
    // longer than `limit`. The thread ends by itself when Windows answers.
    std::thread::Builder::new()
        .name("authenticode".into())
        .spawn(move || {
            let _ = tx.send(imp::check(&path, network));
        })
        .ok()?;
    Some(match rx.recv_timeout(limit) {
        Ok(v) => v,
        Err(_) => Verdict::NotChecked { subject: None, why: "Windows did not answer in time".into() },
    })
}

#[cfg(not(windows))]
pub fn check_within(_path: &Path, _network: bool, _limit: Duration) -> Option<Verdict> {
    None
}

#[cfg(windows)]
pub use imp::open_shared;

#[cfg(windows)]
mod imp {
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    use windows_sys::Win32::Foundation::{GetLastError, SetLastError};
    use windows_sys::Win32::Security::WinTrust::*;

    use super::{Verdict, classify};

    pub fn check(path: &Path, network: bool) -> Verdict {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        // The file is opened here, letting everybody else read, write, rename and delete it
        // meanwhile: Windows would open it without letting anyone move it.
        let held = open_shared(path).ok();
        // SAFETY: plain C structs for which all-zero is the documented empty value.
        let mut file: WINTRUST_FILE_INFO = unsafe { std::mem::zeroed() };
        file.cbStruct = std::mem::size_of::<WINTRUST_FILE_INFO>() as u32;
        file.pcwszFilePath = wide.as_ptr();
        if let Some(f) = &held {
            use std::os::windows::io::AsRawHandle;
            file.hFile = f.as_raw_handle().cast();
        }
        let mut data: WINTRUST_DATA = unsafe { std::mem::zeroed() };
        data.cbStruct = std::mem::size_of::<WINTRUST_DATA>() as u32;
        // No window, ever.
        data.dwUIChoice = WTD_UI_NONE;
        data.dwUnionChoice = WTD_CHOICE_FILE;
        data.Anonymous.pFile = &mut file;
        data.dwStateAction = WTD_STATEACTION_VERIFY;
        data.fdwRevocationChecks = WTD_REVOKE_WHOLECHAIN;
        data.dwProvFlags = if network { 0 } else { WTD_CACHE_ONLY_URL_RETRIEVAL };
        let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
        // SAFETY: `data`, `file` and `wide` outlive both calls; the state kept in `data` is
        // read once and closed below whatever the answer was.
        let (code, last) = unsafe {
            SetLastError(0);
            let code =
                WinVerifyTrust(std::ptr::null_mut(), &mut action, (&mut data as *mut WINTRUST_DATA).cast());
            (code, GetLastError())
        };
        // SAFETY: the state handle is that of the call above and is not closed yet.
        let subject = unsafe { signer_subject(data.hWVTStateData) };
        data.dwStateAction = WTD_STATEACTION_CLOSE;
        // SAFETY: as above.
        unsafe {
            WinVerifyTrust(std::ptr::null_mut(), &mut action, (&mut data as *mut WINTRUST_DATA).cast())
        };
        classify(code, last, subject, network)
    }

    /// Opens the file for reading with every kind of sharing, so that the owner can still move,
    /// rename or open it while Windows reads it.
    pub fn open_shared(path: &Path) -> std::io::Result<std::fs::File> {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE
        std::fs::OpenOptions::new().read(true).share_mode(7).open(path)
    }

    /// The signer's name from the state Windows kept.
    unsafe fn signer_subject(state: windows_sys::Win32::Foundation::HANDLE) -> Option<String> {
        if state.is_null() {
            return None;
        }
        // SAFETY: `state` is the live state handle of a verification that has not been closed;
        // every pointer Windows hands back is checked before it is read.
        unsafe {
            let prov = WTHelperProvDataFromStateData(state);
            if prov.is_null() {
                return None;
            }
            let signer = WTHelperGetProvSignerFromChain(prov, 0, 0, 0);
            if signer.is_null() || (*signer).csCertChain == 0 {
                return None;
            }
            let cert = WTHelperGetProvCertFromChain(signer, 0);
            if cert.is_null() || (*cert).pCert.is_null() {
                return None;
            }
            let ctx = &*(*cert).pCert;
            if ctx.pbCertEncoded.is_null() || ctx.cbCertEncoded == 0 || ctx.cbCertEncoded > 1 << 20 {
                return None;
            }
            let der = std::slice::from_raw_parts(ctx.pbCertEncoded, ctx.cbCertEncoded as usize);
            super::subject_of(der)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(code: u32, last: u32, name: Option<&str>, network: bool) -> Verdict {
        classify(code as i32, last, name.map(str::to_owned), network)
    }

    #[test]
    fn a_valid_signature_names_the_signer_as_the_certificate_states_it() {
        assert_eq!(v(0, 0, Some("Example Corp"), true), Verdict::Signed { subject: "Example Corp".into() });
        // Valid, but no name could be read: nothing is claimed.
        assert!(matches!(v(0, 0, None, true), Verdict::NotChecked { .. }));
    }

    #[test]
    fn no_signature_is_normal_and_a_damaged_one_is_not() {
        assert_eq!(v(TRUST_E_NOSIGNATURE, TRUST_E_NOSIGNATURE, None, true), Verdict::Unsigned);
        assert_eq!(v(TRUST_E_NOSIGNATURE, TRUST_E_SUBJECT_FORM_UNKNOWN, None, true), Verdict::Unsigned);
        assert!(matches!(v(TRUST_E_NOSIGNATURE, 0x8009_2002, None, true), Verdict::Broken { .. }));
        assert_eq!(v(TRUST_E_SUBJECT_FORM_UNKNOWN, 0, None, true), Verdict::Unknown);
    }

    #[test]
    fn changed_bytes_are_a_plain_warning_and_never_a_pass() {
        let Verdict::Broken { why, subject } = v(TRUST_E_BAD_DIGEST, 0, Some("Example Corp"), true) else {
            panic!("a changed file must be a warning")
        };
        assert!(why.contains("changed after it was signed"));
        assert_eq!(subject.as_deref(), Some("Example Corp"));
    }

    #[test]
    fn an_expired_or_revoked_certificate_is_never_passed() {
        let Verdict::Unvouched { why, name } = v(CERT_E_EXPIRED, 0, Some("X"), true) else { panic!() };
        assert!(why.contains("expired") && why.contains("time-stamps"), "{why}");
        assert_eq!(name.as_deref(), Some("X"));
        assert!(
            matches!(v(CERT_E_REVOKED, 0, Some("X"), true), Verdict::Broken { why, .. } if why.contains("revoked"))
        );
    }

    #[test]
    fn an_unreachable_revocation_server_is_not_checked_and_says_which_reason() {
        let Verdict::NotChecked { why, .. } = v(CRYPT_E_REVOCATION_OFFLINE, 0, Some("X"), true) else {
            panic!()
        };
        assert!(why.contains("could not reach"), "{why}");
        let Verdict::NotChecked { why, .. } = v(CRYPT_E_REVOCATION_OFFLINE, 0, Some("X"), false) else {
            panic!()
        };
        assert!(why.contains("turned off"), "{why}");
    }

    #[test]
    fn an_untrusted_root_and_every_unknown_code_are_not_checked_not_passed() {
        assert!(matches!(v(CERT_E_UNTRUSTEDROOT, 0, Some("X"), true), Verdict::Unvouched { .. }));
        assert!(matches!(v(CERT_E_CHAINING, 0, Some("X"), true), Verdict::Unvouched { .. }));
        let Verdict::NotChecked { why, .. } = v(0x8007_0005, 0, None, true) else { panic!() };
        assert!(why.contains("0x80070005"), "{why}");
    }

    /// Windows saying no is an answer, not a gap in what was checked.
    #[test]
    fn windows_refusing_a_publisher_is_a_plain_warning() {
        for code in [TRUST_E_EXPLICIT_DISTRUST, TRUST_E_SUBJECT_NOT_TRUSTED] {
            let Verdict::Broken { why, subject } = v(code, 0, Some("Example Corp"), true) else {
                panic!("{code:#x}")
            };
            assert_eq!(why, "Windows does not trust the publisher of this signature");
            assert_eq!(subject.as_deref(), Some("Example Corp"));
        }
    }

    #[test]
    fn the_time_allowed_grows_with_the_size_of_the_file() {
        assert_eq!(limit_for(0), TIME_LIMIT);
        assert_eq!(limit_for(5 << 20), TIME_LIMIT);
        let five_gb = limit_for(5 << 30);
        assert!(five_gb >= Duration::from_secs(120) && five_gb <= Duration::from_secs(140), "{five_gb:?}");
        assert!(limit_for(u64::MAX) < Duration::from_secs(1 << 40));
    }

    #[test]
    fn a_name_is_shown_as_stated_but_cannot_hide_or_reorder_text() {
        assert_eq!(tidy_name("Example\u{202E}pxe Corp\n"), "Examplepxe Corp");
        assert_eq!(tidy_name("  A   B  "), "A B");
        assert!(tidy_name(&"x".repeat(500)).chars().count() <= 123);
    }

    #[test]
    fn only_kinds_of_files_that_carry_signatures_are_asked() {
        assert!(applies_to("Setup.EXE") && applies_to("a.msi"));
        assert!(!applies_to("movie.mkv") && !applies_to("exe") && !applies_to("a.zip"));
    }
}
