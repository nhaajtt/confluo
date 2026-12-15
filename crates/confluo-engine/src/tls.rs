//! How HTTPS connections are verified.
//!
//! The operating system's own certificate store decides whom to trust (through
//! `rustls-platform-verifier`), so a download works wherever a browser works:
//! behind antivirus that reads HTTPS, on a company network with its own authority,
//! with a private CA installed. Where the system gives no roots at all, the
//! Mozilla list bundled in `webpki-roots` is used instead.

use std::sync::{Arc, OnceLock};

use rustls_platform_verifier::Verifier;
use tokio_rustls::rustls::client::danger::ServerCertVerifier;
use tokio_rustls::rustls::crypto::CryptoProvider;
use tokio_rustls::rustls::pki_types::CertificateDer;
use tokio_rustls::rustls::{ClientConfig, RootCertStore};

fn provider() -> Arc<CryptoProvider> {
    Arc::new(tokio_rustls::rustls::crypto::aws_lc_rs::default_provider())
}

/// A client configuration that trusts what the system trusts plus `extra_roots`.
pub fn client_config(extra_roots: Vec<CertificateDer<'static>>) -> Arc<ClientConfig> {
    build_config(extra_roots, None).expect("default TLS versions")
}

/// The same, for one server that published an Encrypted ClientHello configuration list (RFC 9849)
/// in its HTTPS record: the real name goes inside the encrypted part of the hello. `None` when the
/// list cannot be used here (no suite of it is supported); the connection then goes as usual.
pub fn client_config_with_ech(list: &[u8]) -> Option<Arc<ClientConfig>> {
    use tokio_rustls::rustls::client::{EchConfig, EchMode};
    use tokio_rustls::rustls::pki_types::EchConfigListBytes;
    let ech = EchConfig::new(
        EchConfigListBytes::from(list.to_vec()),
        tokio_rustls::rustls::crypto::aws_lc_rs::hpke::ALL_SUPPORTED_SUITES,
    )
    .ok()?;
    build_config(Vec::new(), Some(EchMode::Enable(ech)))
}

fn build_config(
    extra_roots: Vec<CertificateDer<'static>>,
    ech: Option<tokio_rustls::rustls::client::EchMode>,
) -> Option<Arc<ClientConfig>> {
    let provider = provider();
    let verifier: Arc<dyn ServerCertVerifier> =
        match Verifier::new_with_extra_roots(extra_roots.clone(), provider.clone()) {
            Ok(v) => Arc::new(v),
            Err(_) => {
                // The system offered no roots: the bundled public list is the fallback.
                let mut roots = RootCertStore::empty();
                roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
                for r in extra_roots {
                    let _ = roots.add(r);
                }
                let built = tokio_rustls::rustls::client::WebPkiServerVerifier::builder_with_provider(
                    roots.into(),
                    provider.clone(),
                )
                .build();
                match built {
                    Ok(v) => v,
                    Err(e) => unreachable!("the bundled roots are never empty: {e}"),
                }
            }
        };
    let builder = ClientConfig::builder_with_provider(provider);
    let builder = match ech {
        Some(mode) => builder.with_ech(mode).ok()?,
        None => builder.with_safe_default_protocol_versions().ok()?,
    };
    let mut cfg = builder.dangerous().with_custom_certificate_verifier(verifier).with_no_client_auth();
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    Some(Arc::new(cfg))
}

/// The configuration every download shares.
pub fn default_config() -> Arc<ClientConfig> {
    static CFG: OnceLock<Arc<ClientConfig>> = OnceLock::new();
    CFG.get_or_init(|| client_config(Vec::new())).clone()
}

/// Where the root of a chain comes from.
pub enum RootOrigin {
    /// A public authority: Microsoft's own list of roots has it.
    Public,
    /// Not on that list: put on this PC by a person or a program. Holds the root (DER).
    AddedHere(Vec<u8>),
    /// Cannot be told: nothing is claimed.
    Unknown,
}

/// Who vouches for a connection when the root was put on this PC by a person or a
/// program (antivirus that reads HTTPS, a company, a debugging proxy): the name of
/// that root.
///
/// On Windows the root of the chain is asked about in Microsoft's own root program
/// (Windows marks the roots it took from there), so a public authority that
/// Mozilla's list lacks is not mistaken for a stranger. Where that cannot be asked
/// (other systems, a chain Windows cannot complete) nothing is said.
pub fn read_by(chain: &[CertificateDer<'_>]) -> Option<String> {
    read_by_judged(chain, root_origin)
}

/// [`read_by`] with the judge given.
pub fn read_by_judged(
    chain: &[CertificateDer<'_>],
    judge: impl Fn(&[CertificateDer<'_>]) -> RootOrigin,
) -> Option<String> {
    use x509_parser::prelude::{FromDer, X509Certificate};
    let RootOrigin::AddedHere(root) = judge(chain) else { return None };
    let (_, cert) = X509Certificate::from_der(&root).ok()?;
    let name = cert
        .subject()
        .iter_common_name()
        .next()
        .and_then(|cn| cn.as_str().ok())
        .or_else(|| cert.subject().iter_organization().next().and_then(|o| o.as_str().ok()))
        .map_or_else(|| "an unnamed authority".to_string(), printable);
    Some(name)
}

#[cfg(not(windows))]
pub fn root_origin(_chain: &[CertificateDer<'_>]) -> RootOrigin {
    RootOrigin::Unknown
}

/// Builds the chain the way Windows does, takes its root, and asks whether Microsoft's
/// public root program lists it.
#[cfg(windows)]
pub fn root_origin(chain: &[CertificateDer<'_>]) -> RootOrigin {
    use windows_sys::Win32::Security::Cryptography::{
        CERT_AUTH_ROOT_SHA256_HASH_PROP_ID, CERT_CHAIN_CACHE_ONLY_URL_RETRIEVAL, CERT_CHAIN_PARA,
        CERT_STORE_ADD_ALWAYS, CERT_STORE_PROV_MEMORY, CERT_TRUST_IS_PARTIAL_CHAIN,
        CertAddEncodedCertificateToStore, CertCloseStore, CertCreateCertificateContext,
        CertFreeCertificateChain, CertFreeCertificateContext, CertGetCertificateChain,
        CertGetCertificateContextProperty, CertOpenStore, X509_ASN_ENCODING,
    };
    let Some(leaf) = chain.first() else { return RootOrigin::Unknown };
    let Ok(leaf_len) = u32::try_from(leaf.len()) else { return RootOrigin::Unknown };
    // SAFETY: every handle made here is released on every path; the buffers outlive the calls.
    unsafe {
        let ctx = CertCreateCertificateContext(X509_ASN_ENCODING, leaf.as_ref().as_ptr(), leaf_len);
        if ctx.is_null() {
            return RootOrigin::Unknown;
        }
        let store = CertOpenStore(CERT_STORE_PROV_MEMORY, 0, 0, 0, std::ptr::null());
        let mut answer = RootOrigin::Unknown;
        if !store.is_null() {
            for c in chain.iter().skip(1) {
                CertAddEncodedCertificateToStore(
                    store,
                    X509_ASN_ENCODING,
                    c.as_ref().as_ptr(),
                    u32::try_from(c.len()).unwrap_or(0),
                    CERT_STORE_ADD_ALWAYS,
                    std::ptr::null_mut(),
                );
            }
            let mut para: CERT_CHAIN_PARA = std::mem::zeroed();
            para.cbSize = std::mem::size_of::<CERT_CHAIN_PARA>() as u32;
            let mut built = std::ptr::null_mut();
            let made = CertGetCertificateChain(
                std::ptr::null_mut(),
                ctx,
                std::ptr::null(),
                store,
                &raw const para,
                // Only what this PC already has: asking must not cause traffic of its own.
                CERT_CHAIN_CACHE_ONLY_URL_RETRIEVAL,
                std::ptr::null(),
                &raw mut built,
            ) != 0;
            if made && !built.is_null() && (*built).cChain > 0 {
                let simple = *(*built).rgpChain;
                if (*built).TrustStatus.dwErrorStatus & CERT_TRUST_IS_PARTIAL_CHAIN == 0
                    && !simple.is_null()
                    && (*simple).cElement > 0
                {
                    let root = (**(*simple).rgpElement.add((*simple).cElement as usize - 1)).pCertContext;
                    // Windows marks every root that comes from Microsoft's public root program
                    // with the hash that program lists it by (CERT_AUTH_ROOT_SHA256_HASH_PROP_ID).
                    // Measured on this PC: all 54 public roots in the ROOT store carry it; the ones
                    // without are Microsoft's own signing roots and what people and programs added.
                    let mut size = 0u32;
                    let public = CertGetCertificateContextProperty(
                        root,
                        CERT_AUTH_ROOT_SHA256_HASH_PROP_ID,
                        std::ptr::null_mut(),
                        &raw mut size,
                    ) != 0;
                    let der =
                        std::slice::from_raw_parts((*root).pbCertEncoded, (*root).cbCertEncoded as usize)
                            .to_vec();
                    answer = if public { RootOrigin::Public } else { RootOrigin::AddedHere(der) };
                }
                CertFreeCertificateChain(built);
            }
            CertCloseStore(store, 0);
        }
        CertFreeCertificateContext(ctx);
        answer
    }
}

/// A name from a certificate is foreign text: short, printable, one line.
fn printable(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).take(80).collect()
}

#[cfg(test)]
mod read_by_tests {
    use super::*;

    /// The chain a public site (letsencrypt.org) sent in December 2026: leaf and three intermediates.
    #[cfg(windows)]
    fn lets_encrypt() -> Vec<CertificateDer<'static>> {
        [
            &include_bytes!("../tests/data/le-chain-1.der")[..],
            &include_bytes!("../tests/data/le-chain-2.der")[..],
            &include_bytes!("../tests/data/le-chain-3.der")[..],
            &include_bytes!("../tests/data/le-chain-4.der")[..],
        ]
        .iter()
        .map(|d| CertificateDer::from(d.to_vec()))
        .collect()
    }

    fn isrg() -> Vec<CertificateDer<'static>> {
        vec![CertificateDer::from(include_bytes!("../tests/data/isrg-root-x1.der").to_vec())]
    }

    #[test]
    fn only_a_root_known_to_be_added_here_is_named() {
        let root = include_bytes!("../tests/data/isrg-root-x1.der").to_vec();
        assert_eq!(
            read_by_judged(&isrg(), |_| RootOrigin::AddedHere(root.clone())).as_deref(),
            Some("ISRG Root X1")
        );
        assert_eq!(read_by_judged(&isrg(), |_| RootOrigin::Public), None);
        assert_eq!(
            read_by_judged(&isrg(), |_| RootOrigin::Unknown),
            None,
            "what cannot be told is not claimed"
        );
    }

    /// Windows' own answer for a real public root (Let's Encrypt's, in Microsoft's list):
    /// never "added here". It may be `Unknown` on a PC that has not fetched the list yet.
    #[cfg(windows)]
    #[test]
    fn windows_does_not_call_a_public_root_a_stranger() {
        let origin = root_origin(&lets_encrypt());
        eprintln!(
            "Let's Encrypt chain on this PC: {}",
            match &origin {
                RootOrigin::Public => "public",
                RootOrigin::Unknown => "unknown",
                RootOrigin::AddedHere(_) => "added here",
            }
        );
        assert!(!matches!(origin, RootOrigin::AddedHere(_)), "a public root must never be called a stranger");
        assert_eq!(read_by(&lets_encrypt()), None);
    }
}
