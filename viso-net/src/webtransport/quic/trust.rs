//! What a session's server is trusted by: the system's trust, or the
//! hashes of the certificates the app names.

use std::sync::Arc;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{CertificateError, DigitallySignedStruct, SignatureScheme};

use crate::{Error, Result};

/// TLS 1.3 offering HTTP/3, trusting the server by `hashes` where there
/// are any, else as the system does.
pub(super) fn config(hashes: &[[u8; 32]]) -> Result<rustls::ClientConfig> {
    // ring: built with a C compiler alone for every target, though without
    // post-quantum key exchange.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let verifier: Arc<dyn ServerCertVerifier> = if hashes.is_empty() {
        system(provider.clone())?
    } else {
        Arc::new(Hashes {
            hashes: hashes.to_vec(),
            provider: provider.clone(),
        })
    };
    let mut config = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(tls)?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    config.alpn_protocols = vec![b"h3".to_vec()];
    Ok(config)
}

fn tls(error: rustls::Error) -> Error {
    Error::Tls(error.to_string())
}

/// The system's own verifier: its roots, and its policy where it has one.
#[cfg(not(target_os = "android"))]
fn system(provider: Arc<CryptoProvider>) -> Result<Arc<dyn ServerCertVerifier>> {
    Ok(Arc::new(
        rustls_platform_verifier::Verifier::new(provider).map_err(tls)?,
    ))
}

/// The system's roots, read where Android keeps them: the updatable
/// store first, else the system image's.
#[cfg(target_os = "android")]
fn system(provider: Arc<CryptoProvider>) -> Result<Arc<dyn ServerCertVerifier>> {
    use rustls::pki_types::pem::PemObject;

    let mut roots = rustls::RootCertStore::empty();
    for dir in [
        "/apex/com.android.conscrypt/cacerts",
        "/system/etc/security/cacerts",
    ] {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(certificates) = CertificateDer::pem_file_iter(entry.path()) else {
                continue;
            };
            for certificate in certificates.flatten() {
                let _ = roots.add(certificate);
            }
        }
        if !roots.is_empty() {
            break;
        }
    }
    let verifier =
        rustls::client::WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider)
            .build()
            .map_err(|error| Error::Tls(error.to_string()))?;
    Ok(verifier)
}

/// Trusts a server whose certificate hashes, in SHA-256, to one of those
/// named, as the browser's `serverCertificateHashes` does.
#[derive(Debug)]
struct Hashes {
    hashes: Vec<[u8; 32]>,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for Hashes {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        let hash = sha256(end_entity);
        if self.hashes.iter().any(|named| named[..] == hash[..]) {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::InvalidCertificate(
                CertificateError::UnknownIssuer,
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// `bytes` hashed in SHA-256, by the TLS provider's own hash.
fn sha256(bytes: &[u8]) -> Vec<u8> {
    let suite = rustls::crypto::ring::cipher_suite::TLS13_AES_128_GCM_SHA256
        .tls13()
        .expect("a TLS 1.3 suite");
    suite.common.hash_provider.hash(bytes).as_ref().to_vec()
}

#[cfg(test)]
mod tests {
    #[test]
    fn sha256_hashes_as_specified() {
        let hash = super::sha256(b"abc");
        assert_eq!(hash[..8], [0xba, 0x78, 0x16, 0xbf, 0x8f, 0x01, 0xcf, 0xea]);
    }
}
