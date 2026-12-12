use std::io::Write;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result};
use directories::ProjectDirs;
use rcgen::{generate_simple_self_signed, CertifiedKey, KeyPair};
use rustls::client::danger::ServerCertVerifier;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::{ClientConfig, ServerConfig};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct CertFingerprint(pub String);

impl CertFingerprint {
    pub fn from_der(der: &[u8]) -> Self {
        let hash = Sha256::digest(der);
        Self(encode_hex(&hash))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

pub struct DeviceIdentity {
    pub cert: CertificateDer<'static>,
    pub fingerprint: CertFingerprint,
    pub device_id: Uuid,
    key_pair: KeyPair,
}

#[derive(Serialize, Deserialize)]
struct StoredIdentity {
    device_id: Uuid,
    certificate: Vec<u8>,
    private_key: Vec<u8>,
}

impl DeviceIdentity {
    pub fn load_or_create() -> Result<Self> {
        let dirs = ProjectDirs::from("com", "landrop", "LANDrop")
            .context("cannot determine data directory")?;
        Self::load_or_create_at(&dirs.data_dir().join("identity.json"))
    }

    pub fn load_or_create_at(path: &Path) -> Result<Self> {
        match std::fs::read(path) {
            Ok(bytes) => Self::from_stored(&bytes),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let identity = Self::generate()?;
                let parent = path.parent().context("identity path has no parent")?;
                std::fs::create_dir_all(parent)?;
                let stored = StoredIdentity {
                    device_id: identity.device_id,
                    certificate: identity.cert_der(),
                    private_key: identity.key_pair.serialize_der(),
                };
                // NamedTempFile uses private permissions; publishing without
                // clobbering keeps concurrent launches on the same identity.
                let mut file = tempfile::NamedTempFile::new_in(parent)?;
                file.write_all(&serde_json::to_vec(&stored)?)?;
                file.as_file().sync_all()?;
                match file.persist_noclobber(path) {
                    Ok(_) => Ok(identity),
                    Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => {
                        Self::from_stored(&std::fs::read(path)?)
                    }
                    Err(e) => Err(e.error.into()),
                }
            }
            Err(e) => Err(e).context("failed to read device identity"),
        }
    }

    fn from_stored(bytes: &[u8]) -> Result<Self> {
        let stored: StoredIdentity =
            serde_json::from_slice(bytes).context("saved device identity is invalid")?;
        let identity = Self {
            fingerprint: CertFingerprint::from_der(&stored.certificate),
            cert: CertificateDer::from(stored.certificate),
            device_id: stored.device_id,
            key_pair: KeyPair::try_from(stored.private_key)?,
        };
        identity
            .server_config()
            .context("saved certificate/key is invalid")?;
        Ok(identity)
    }

    pub fn generate() -> Result<Self> {
        let device_id = Uuid::new_v4();
        let subject_alt_names = vec!["localhost".to_string(), format!("landrop-{}", device_id)];
        let CertifiedKey { cert, key_pair } = generate_simple_self_signed(subject_alt_names)?;
        let der = cert.der().to_vec();
        let fingerprint = CertFingerprint::from_der(&der);

        Ok(Self {
            cert: cert.der().clone(),
            fingerprint,
            device_id,
            key_pair,
        })
    }

    pub fn cert_der(&self) -> Vec<u8> {
        self.cert.to_vec()
    }

    pub fn server_config(&self) -> Result<Arc<ServerConfig>> {
        let mut config =
            ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_protocol_versions(&[&rustls::version::TLS13])?
                .with_client_cert_verifier(Arc::new(crate::verifier::DeviceCertVerifier))
                .with_single_cert(
                    vec![self.cert.clone()],
                    PrivateKeyDer::from(PrivatePkcs8KeyDer::from(self.key_pair.serialize_der())),
                )?;
        config.alpn_protocols = vec![crate::ALPN_PROTOCOL.to_vec()];
        Ok(Arc::new(config))
    }

    pub fn client_config(
        &self,
        verifier: Arc<dyn ServerCertVerifier>,
    ) -> Result<Arc<ClientConfig>> {
        let mut config =
            ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_protocol_versions(&[&rustls::version::TLS13])?
                .dangerous()
                .with_custom_certificate_verifier(verifier)
                .with_client_auth_cert(
                    vec![self.cert.clone()],
                    PrivateKeyDer::from(PrivatePkcs8KeyDer::from(self.key_pair.serialize_der())),
                )?;
        config.alpn_protocols = vec![crate::ALPN_PROTOCOL.to_vec()];
        Ok(Arc::new(config))
    }
}

fn encode_hex(bytes: &[u8]) -> String {
    const LUT: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(LUT[(byte >> 4) as usize] as char);
        out.push(LUT[(byte & 0x0f) as usize] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{verifier::TofuVerifier, TrustStore};
    use parking_lot::RwLock;
    use tokio_rustls::{TlsAcceptor, TlsConnector};

    #[tokio::test]
    async fn both_endpoints_receive_the_other_device_certificate() -> Result<()> {
        let client = DeviceIdentity::generate()?;
        let server = DeviceIdentity::generate()?;
        let mut trust = TrustStore::default();
        trust.add_peer(server.device_id, server.fingerprint.0.clone())?;
        let verifier = TofuVerifier::new(Arc::new(RwLock::new(trust)));
        verifier.set_peer_id_hint(server.device_id);
        let connector = TlsConnector::from(client.client_config(verifier)?);
        let acceptor = TlsAcceptor::from(server.server_config()?);
        let (a, b) = tokio::io::duplex(16 * 1024);
        let (outgoing, incoming) = tokio::join!(
            connector.connect("landrop".try_into()?, a),
            acceptor.accept(b),
        );
        let outgoing = outgoing?;
        let incoming = incoming?;
        assert_eq!(
            outgoing.get_ref().1.alpn_protocol(),
            Some(crate::ALPN_PROTOCOL)
        );
        assert_eq!(
            incoming.get_ref().1.alpn_protocol(),
            Some(crate::ALPN_PROTOCOL)
        );
        assert_eq!(
            outgoing.get_ref().1.peer_certificates().unwrap()[0],
            server.cert
        );
        assert_eq!(
            incoming.get_ref().1.peer_certificates().unwrap()[0],
            client.cert
        );
        Ok(())
    }

    #[tokio::test]
    async fn rejects_missing_client_certificate_even_during_pairing() -> Result<()> {
        let verifier = TofuVerifier::new(Arc::new(RwLock::new(TrustStore::default())));
        let config =
            ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_protocol_versions(&[&rustls::version::TLS13])?
                .dangerous()
                .with_custom_certificate_verifier(verifier)
                .with_no_client_auth();
        let connector = TlsConnector::from(Arc::new(config));
        let acceptor = TlsAcceptor::from(DeviceIdentity::generate()?.server_config()?);
        let (a, b) = tokio::io::duplex(16 * 1024);
        let (_, incoming) = tokio::join!(
            connector.connect("landrop".try_into()?, a),
            acceptor.accept(b),
        );
        assert!(incoming.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn rejects_changed_server_certificate() -> Result<()> {
        let client = DeviceIdentity::generate()?;
        let paired = DeviceIdentity::generate()?;
        let mut trust = TrustStore::default();
        trust.add_peer(paired.device_id, paired.fingerprint.0)?;
        let verifier = TofuVerifier::new(Arc::new(RwLock::new(trust)));
        verifier.set_peer_id_hint(paired.device_id);
        let connector = TlsConnector::from(client.client_config(verifier)?);
        let acceptor = TlsAcceptor::from(DeviceIdentity::generate()?.server_config()?);
        let (a, b) = tokio::io::duplex(16 * 1024);
        let (outgoing, _) = tokio::join!(
            connector.connect("landrop".try_into()?, a),
            acceptor.accept(b),
        );
        assert!(outgoing.is_err());
        Ok(())
    }

    #[test]
    fn generates_stable_fingerprint_format() {
        let identity = DeviceIdentity::generate().unwrap();
        assert_eq!(identity.fingerprint.0.len(), 64);
    }

    #[test]
    fn identity_survives_restart_with_private_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("identity.json");
        let first = DeviceIdentity::load_or_create_at(&path).unwrap();
        let second = DeviceIdentity::load_or_create_at(&path).unwrap();
        assert_eq!(first.device_id, second.device_id);
        assert_eq!(first.cert_der(), second.cert_der());
        assert_eq!(first.fingerprint.0, second.fingerprint.0);
        assert_eq!(
            first.key_pair.serialize_der(),
            second.key_pair.serialize_der()
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn corrupt_identity_is_not_silently_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("identity.json");
        std::fs::write(&path, b"invalid").unwrap();
        assert!(DeviceIdentity::load_or_create_at(&path).is_err());
        assert_eq!(std::fs::read(path).unwrap(), b"invalid");
    }
}
