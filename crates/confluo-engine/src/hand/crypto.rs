//! The connection and the proof.
//!
//! TLS 1.3 only, `X25519MLKEM768` only (a peer that cannot do it is refused), no early data,
//! no tickets, no resumption. The certificate is a throw-away self-signed one and is trusted for
//! nothing: what authenticates is the proof, a keyed BLAKE3 hash of this connection's TLS
//! exporter under a key made from the secret (and, after the first receiver, the token). The
//! proof cannot be replayed on another connection, and nothing in it depends on elliptic curves.

use std::sync::Arc;

use tokio_rustls::rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use tokio_rustls::rustls::crypto::{CryptoProvider, aws_lc_rs};
use tokio_rustls::rustls::pki_types::{
    CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime,
};
use tokio_rustls::rustls::server::NoServerSessionStorage;
use tokio_rustls::rustls::version::TLS13;
use tokio_rustls::rustls::{
    ClientConfig, DigitallySignedStruct, Error as TlsError, NamedGroup, ServerConfig, SignatureScheme,
};

use super::{Error, Result};

const LABEL_NAME: &str = "confluo hand 1 name";
const LABEL_PROOF: &str = "confluo hand 1 proof";
const EXPORTER: &[u8] = b"EXPORTER-confluo-hand-1";
pub(super) const GROUP: NamedGroup = NamedGroup::X25519MLKEM768;

#[derive(Clone, Copy)]
pub(super) enum Role {
    Receiver,
    Sender,
}

pub(super) fn provider() -> Arc<CryptoProvider> {
    let mut p = aws_lc_rs::default_provider();
    p.kx_groups = vec![aws_lc_rs::kx_group::X25519MLKEM768];
    Arc::new(p)
}

pub(super) fn random<const N: usize>() -> Result<[u8; N]> {
    let mut out = [0u8; N];
    provider().secure_random.fill(&mut out).map_err(|_| Error::Local("no random numbers".into()))?;
    Ok(out)
}

/// The name that goes into the ClientHello; derived from the secret, so that only those who
/// know the code can pass the first gate.
pub(super) fn server_name(secret: &[u8; 16]) -> String {
    let key = blake3::derive_key(LABEL_NAME, secret);
    let h = blake3::keyed_hash(&key, b"server name");
    let hex: String = h.as_bytes()[..16].iter().map(|b| format!("{b:02x}")).collect();
    format!("{hex}.hand.invalid")
}

/// The proof one side sends. `kind` 0 is the first connection, 1 a further one. `token` goes into
/// the key: all zeros for the first connection, the real token for the others, so that after the
/// first receiver the secret alone proves nothing. `carried` is the token the message itself
/// holds (the sender's welcome to the first receiver), which the proof then covers too.
pub(super) fn proof(
    role: Role,
    secret: &[u8; 16],
    token: &[u8; 32],
    kind: u8,
    exporter: &[u8; 32],
    carried: &[u8; 32],
) -> [u8; 32] {
    let mut material = secret.to_vec();
    material.extend_from_slice(token);
    let key = blake3::derive_key(LABEL_PROOF, &material);
    let mut h = blake3::Hasher::new_keyed(&key);
    h.update(match role {
        Role::Receiver => b"receiver",
        Role::Sender => b"sender  ",
    });
    h.update(exporter);
    h.update(&[kind]);
    h.update(carried);
    *h.finalize().as_bytes()
}

/// What this very connection says about itself; both ends get the same 32 bytes.
pub(super) fn exporter<D>(conn: &tokio_rustls::rustls::ConnectionCommon<D>) -> Result<[u8; 32]> {
    conn.export_keying_material([0u8; 32], EXPORTER, None).map_err(|_| Error::Protocol)
}

/// The key exchange must have been the hybrid one: a handshake that ended otherwise is refused.
pub(super) fn group_is_right(name: Option<NamedGroup>) -> bool {
    name == Some(GROUP)
}

pub(super) fn server_config() -> Result<Arc<ServerConfig>> {
    let made = rcgen::generate_simple_self_signed(vec!["confluo.hand.invalid".to_string()])
        .map_err(|_| Error::Local("no certificate".into()))?;
    let cert = made.cert.der().clone();
    let key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(made.signing_key.serialize_der()));
    let mut cfg = ServerConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&TLS13])
        .map_err(|_| Error::Local("no TLS 1.3".into()))?
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .map_err(|_| Error::Local("no certificate".into()))?;
    cfg.send_tls13_tickets = 0;
    cfg.session_storage = Arc::new(NoServerSessionStorage {});
    cfg.max_early_data_size = 0;
    Ok(Arc::new(cfg))
}

#[derive(Debug)]
struct AnyCertificate(Arc<CryptoProvider>);

impl ServerCertVerifier for AnyCertificate {
    // The certificate says nothing; the proof after the handshake does.
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, TlsError> {
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, TlsError> {
        Err(TlsError::General("TLS 1.2 is not used".into()))
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, TlsError> {
        tokio_rustls::rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

pub(super) fn client_config() -> Result<Arc<ClientConfig>> {
    client_config_with(provider())
}

pub(super) fn client_config_with(p: Arc<CryptoProvider>) -> Result<Arc<ClientConfig>> {
    let mut cfg = ClientConfig::builder_with_provider(p.clone())
        .with_protocol_versions(&[&TLS13])
        .map_err(|_| Error::Local("no TLS 1.3".into()))?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AnyCertificate(p)))
        .with_no_client_auth();
    cfg.resumption = tokio_rustls::rustls::client::Resumption::disabled();
    cfg.enable_early_data = false;
    Ok(Arc::new(cfg))
}

pub(super) fn dns_name(name: &str) -> Result<ServerName<'static>> {
    ServerName::try_from(name.to_string()).map_err(|_| Error::Protocol)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proofs_differ_by_role_secret_token_kind_and_connection() {
        let (s, t0, t1, ex) = ([1u8; 16], [0u8; 32], [9u8; 32], [5u8; 32]);
        let base = proof(Role::Receiver, &s, &t0, 0, &ex, &t0);
        assert_ne!(base, proof(Role::Sender, &s, &t0, 0, &ex, &t0));
        assert_ne!(base, proof(Role::Receiver, &[2; 16], &t0, 0, &ex, &t0));
        assert_ne!(base, proof(Role::Receiver, &s, &t1, 0, &ex, &t0));
        assert_ne!(base, proof(Role::Receiver, &s, &t0, 1, &ex, &t0));
        assert_ne!(base, proof(Role::Receiver, &s, &t0, 0, &[6; 32], &t0));
        assert_ne!(base, proof(Role::Receiver, &s, &t0, 0, &ex, &t1));
        assert_eq!(base, proof(Role::Receiver, &s, &t0, 0, &ex, &t0));
    }

    #[test]
    fn only_the_hybrid_key_exchange_is_right() {
        assert!(group_is_right(Some(NamedGroup::X25519MLKEM768)));
        assert!(!group_is_right(Some(NamedGroup::X25519)));
        assert!(!group_is_right(Some(NamedGroup::secp256r1)));
        assert!(!group_is_right(None));
    }

    #[test]
    fn the_name_depends_on_the_secret_and_is_a_valid_host_name() {
        let a = server_name(&[1; 16]);
        assert_ne!(a, server_name(&[2; 16]));
        assert!(dns_name(&a).is_ok() && a.len() < 63 + 13);
    }
}
