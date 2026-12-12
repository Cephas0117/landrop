// Transfer-level tests use bounded, full-duplex I/O with the production TLS
// configuration. Engine-level tests exercise TCP listening and connection setup.
use std::sync::Arc;

use anyhow::Result;
use landrop_security::{verifier::TofuVerifier, DeviceIdentity, TrustStore};
use parking_lot::RwLock;
use tokio::io::{duplex, DuplexStream};
use tokio_rustls::{TlsAcceptor, TlsConnector};

pub async fn make_tls_pair() -> Result<(
    tokio_rustls::server::TlsStream<DuplexStream>,
    tokio_rustls::client::TlsStream<DuplexStream>,
)> {
    let server = DeviceIdentity::generate()?;
    let client = DeviceIdentity::generate()?;
    let acceptor = TlsAcceptor::from(server.server_config()?);
    let mut trust = TrustStore::default();
    trust.add_peer(server.device_id, server.fingerprint.0)?;
    let verifier = TofuVerifier::new(Arc::new(RwLock::new(trust)));
    verifier.set_peer_id_hint(server.device_id);
    let connector = TlsConnector::from(client.client_config(verifier)?);
    let (server_io, client_io) = duplex(64 * 1024);
    Ok(tokio::try_join!(
        acceptor.accept(server_io),
        connector.connect("localhost".try_into()?, client_io)
    )?)
}
