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
    let mut cfg = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("default TLS versions")
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    Arc::new(cfg)
}

/// The configuration every download shares.
pub fn default_config() -> Arc<ClientConfig> {
    static CFG: OnceLock<Arc<ClientConfig>> = OnceLock::new();
    CFG.get_or_init(|| client_config(Vec::new())).clone()
}

/// Who vouches for a connection when that is not a root of the public list: the
/// issuer of the top certificate of the chain, if no public root has that name.
///
/// This is how a certificate authority added on this PC (antivirus that reads
/// HTTPS, a company, a debugging proxy) shows itself. It cannot tell such an
/// authority from a real public one that is missing from the bundled list, so the
/// words shown to the user say what is known and no more.
pub fn read_by(chain: &[CertificateDer<'_>]) -> Option<String> {
    use x509_parser::prelude::{FromDer, X509Certificate};
    let top = chain.last()?;
    let (_, cert) = X509Certificate::from_der(top.as_ref()).ok()?;
    let issuer = cert.issuer().as_raw();
    if webpki_roots::TLS_SERVER_ROOTS.iter().any(|a| a.subject.as_ref() == issuer) {
        return None;
    }
    let name = cert
        .issuer()
        .iter_common_name()
        .next()
        .and_then(|cn| cn.as_str().ok())
        .or_else(|| cert.issuer().iter_organization().next().and_then(|o| o.as_str().ok()))
        .map_or_else(|| "an unnamed authority".to_string(), printable);
    Some(name)
}

/// A name from a certificate is foreign text: short, printable, one line.
fn printable(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).take(80).collect()
}
