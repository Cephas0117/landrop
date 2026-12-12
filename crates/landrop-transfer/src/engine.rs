use std::future::Future;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{ensure, Context, Result};
use dashmap::{mapref::entry::Entry, DashMap};
use futures::StreamExt;
use landrop_fs::ManifestBuilder;
use landrop_protocol::{
    codec::FrameCodec, Capabilities, CapsAck, Hello, Manifest, PairAccept, PairRequest, WireMessage,
};
use landrop_security::{verifier::TofuVerifier, CertFingerprint, DeviceIdentity, TrustStore};
use landrop_state::transfer::TransferProgress;
use parking_lot::RwLock;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;
use tokio_rustls::{TlsAcceptor, TlsConnector};
use tokio_util::codec::Framed;
use uuid::Uuid;

use crate::{
    read_message, read_with_timeout, receiver::Receiver, send_message, sender::Sender,
    CONFIRM_TIMEOUT,
};

const LISTEN_PORT: u16 = 7878;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const PIN_LABEL: &[u8] = b"EXPORTER-LANDrop-pair-v1";
type ServerFramed<T> = Framed<tokio_rustls::server::TlsStream<T>, FrameCodec>;
type Pending = Arc<DashMap<Uuid, oneshot::Sender<bool>>>;

pub struct TransferEvent {
    pub transfer_id: Uuid,
    pub event: TransferEventKind,
}

pub enum TransferEventKind {
    IncomingRequest {
        peer_id: Uuid,
        transfer_name: String,
        files_total: u32,
        total_bytes: u64,
    },
    Queued {
        peer_id: Uuid,
        peer_name: String,
        transfer_name: String,
        direction: TransferDirection,
        files_total: u32,
        total_bytes: u64,
    },
    Progress(TransferProgress),
    Completed,
    Cancelled,
    Failed(String),
}

#[derive(Debug, Clone, Copy)]
pub enum TransferDirection {
    Send,
    Receive,
}

pub enum PairingEvent {
    IncomingRequest {
        peer_id: Uuid,
        session_id: Uuid,
        pin: String,
        peer_fingerprint: String,
    },
    OutgoingResolved {
        session_id: Uuid,
        accepted: bool,
    },
}

#[derive(Clone)]
pub struct TransferEngine {
    identity: Arc<DeviceIdentity>,
    device_name: String,
    trust_store: Arc<RwLock<TrustStore>>,
    receive_dir: Arc<RwLock<PathBuf>>,
    event_tx: mpsc::UnboundedSender<TransferEvent>,
    pairing_tx: mpsc::UnboundedSender<PairingEvent>,
    cancel_senders: Arc<DashMap<Uuid, oneshot::Sender<()>>>,
    pending_pairs: Pending,
    pending_transfers: Pending,
}

impl TransferEngine {
    pub fn new(
        identity: Arc<DeviceIdentity>,
        trust_store: Arc<RwLock<TrustStore>>,
        receive_dir: PathBuf,
    ) -> (
        Self,
        mpsc::UnboundedReceiver<TransferEvent>,
        mpsc::UnboundedReceiver<PairingEvent>,
    ) {
        let (event_tx, event_rx) = mpsc::unbounded_channel();
        let (pairing_tx, pairing_rx) = mpsc::unbounded_channel();
        (
            Self {
                device_name: identity.device_id.to_string(),
                identity,
                trust_store,
                receive_dir: Arc::new(RwLock::new(receive_dir)),
                event_tx,
                pairing_tx,
                cancel_senders: Arc::new(DashMap::new()),
                pending_pairs: Arc::new(DashMap::new()),
                pending_transfers: Arc::new(DashMap::new()),
            },
            event_rx,
            pairing_rx,
        )
    }

    pub fn set_device_name(&mut self, name: String) {
        self.device_name = name;
    }

    pub fn cancel(&self, id: Uuid) -> bool {
        self.cancel_senders
            .remove(&id)
            .is_some_and(|(_, tx)| tx.send(()).is_ok())
    }

    pub fn set_receive_dir(&self, dir: PathBuf) {
        *self.receive_dir.write() = dir;
    }

    pub fn resolve_pairing(&self, session_id: Uuid, accepted: bool) -> bool {
        self.pending_pairs
            .remove(&session_id)
            .is_some_and(|(_, tx)| tx.send(accepted).is_ok())
    }

    pub fn resolve_incoming(&self, id: Uuid, accepted: bool) -> bool {
        self.pending_transfers
            .remove(&id)
            .is_some_and(|(_, tx)| tx.send(accepted).is_ok())
    }

    async fn connect(
        &self,
        addr: SocketAddr,
        trusted_peer: Option<Uuid>,
    ) -> Result<tokio_rustls::client::TlsStream<TcpStream>> {
        let verifier = TofuVerifier::new(self.trust_store.clone());
        if let Some(id) = trusted_peer {
            verifier.set_peer_id_hint(id);
        }
        let connector = TlsConnector::from(self.identity.client_config(verifier)?);
        let stream = timeout(CONNECT_TIMEOUT, TcpStream::connect(addr))
            .await
            .context("连接设备超时，请检查对方应用、防火墙和局域网")?
            .context("无法连接对方设备")?;
        stream.set_nodelay(true)?;
        let server_name = rustls::pki_types::ServerName::try_from("landrop")?;
        let tls = timeout(CONNECT_TIMEOUT, connector.connect(server_name, stream))
            .await
            .context("加密连接超时")?
            .context("加密连接失败，请检查设备身份，并将两端应用升级至 0.1.7 或以上")?;
        check_protocol(tls.get_ref().1)?;
        Ok(tls)
    }

    /// A TCP port alone does not identify a LANDrop device.
    pub async fn probe_peer(&self, addr: SocketAddr) -> Result<(Uuid, String)> {
        let stream = self.connect(addr, None).await?;
        self.probe_on(stream).await
    }

    async fn probe_on<T: AsyncRead + AsyncWrite + Unpin>(
        &self,
        stream: tokio_rustls::client::TlsStream<T>,
    ) -> Result<(Uuid, String)> {
        let fingerprint = peer_fingerprint(stream.get_ref().1)?;
        let mut framed = Framed::new(stream, FrameCodec);
        let session_id = Uuid::new_v4();
        send_message(
            &mut framed,
            WireMessage::Hello(Hello {
                device_id: self.identity.device_id,
                session_id,
                device_name: self.device_name.clone(),
                os: std::env::consts::OS.into(),
                cert_fingerprint: self.identity.fingerprint.0.clone(),
                capabilities: Capabilities::default(),
            }),
        )
        .await?;
        let WireMessage::CapsAck(ack) =
            read_with_timeout(&mut framed, "CapsAck", CONNECT_TIMEOUT).await?
        else {
            anyhow::bail!("对方未返回 LANDrop 设备信息");
        };
        ensure!(
            ack.session_id == session_id
                && ack.cert_fingerprint == fingerprint
                && ack.accepted_version == Capabilities::default().protocol_version,
            "对方设备身份或协议版本不匹配"
        );
        ensure!(
            ack.device_id != self.identity.device_id && !ack.device_id.is_nil(),
            "无法添加本机或无效设备"
        );
        let trust = self.trust_store.read();
        ensure!(
            !trust.contains(ack.device_id) || trust.is_trusted(ack.device_id, &fingerprint),
            "设备证书已变化"
        );
        Ok((ack.device_id, ack.device_name))
    }

    pub async fn initiate_pairing(
        &self,
        peer_addr: SocketAddr,
        peer_id: Uuid,
    ) -> Result<(Uuid, String)> {
        ensure!(
            !peer_id.is_nil() && peer_id != self.identity.device_id,
            "无法与本机或无效设备配对"
        );
        let stream = self.connect(peer_addr, None).await?;
        self.pair_on(stream, peer_id).await
    }

    async fn pair_on<T: AsyncRead + AsyncWrite + Unpin + Send + 'static>(
        &self,
        stream: tokio_rustls::client::TlsStream<T>,
        peer_id: Uuid,
    ) -> Result<(Uuid, String)> {
        let fingerprint = peer_fingerprint(stream.get_ref().1)?;
        let session_id = Uuid::new_v4();
        // Both screens derive the PIN independently from this authenticated
        // TLS connection. A relayed request cannot dictate the displayed PIN.
        let pin = format_pin(stream.get_ref().1.export_keying_material(
            [0u8; 8],
            PIN_LABEL,
            Some(session_id.as_bytes()),
        )?);
        let mut framed = Framed::new(stream, FrameCodec);
        send_message(
            &mut framed,
            WireMessage::PairRequest(PairRequest {
                device_id: self.identity.device_id,
                session_id,
                pin: String::new(),
                peer_fingerprint: self.identity.fingerprint.0.clone(),
            }),
        )
        .await?;

        let engine = self.clone();
        tokio::spawn(async move {
            let accepted = match read_with_timeout(
                &mut framed,
                "PairAccept",
                CONFIRM_TIMEOUT + Duration::from_secs(5),
            )
            .await
            {
                Ok(WireMessage::PairAccept(ack))
                    if ack.accepted
                        && ack.session_id == session_id
                        && ack.device_id == peer_id
                        && ack.peer_fingerprint == fingerprint =>
                {
                    engine.remember_peer(peer_id, fingerprint)
                }
                _ => false,
            };
            let _ = engine.pairing_tx.send(PairingEvent::OutgoingResolved {
                session_id,
                accepted,
            });
        });
        Ok((session_id, pin))
    }

    fn remember_peer(&self, id: Uuid, fingerprint: String) -> bool {
        match self.trust_store.write().persist_peer(id, fingerprint) {
            Ok(()) => true,
            Err(e) => {
                tracing::error!("cannot save paired device: {e}");
                false
            }
        }
    }

    pub async fn listen(&self) -> Result<u16> {
        self.listen_on(([0, 0, 0, 0], LISTEN_PORT).into()).await
    }

    pub async fn listen_on(&self, addr: SocketAddr) -> Result<u16> {
        let acceptor = TlsAcceptor::from(self.identity.server_config()?);
        let listener = TcpListener::bind(addr).await?;
        let bound_port = listener.local_addr()?.port();
        let engine = self.clone();
        tokio::spawn(async move {
            loop {
                let (stream, _) = match listener.accept().await {
                    Ok(pair) => pair,
                    Err(e) => {
                        tracing::warn!("TCP accept error: {e}");
                        tokio::time::sleep(Duration::from_millis(250)).await;
                        continue;
                    }
                };
                // Small EOF/ack frames should not wait for TCP's Nagle timer.
                if let Err(e) = stream.set_nodelay(true) {
                    tracing::debug!("TCP_NODELAY unavailable: {e}");
                }
                let acceptor = acceptor.clone();
                let engine = engine.clone();
                tokio::spawn(async move {
                    match timeout(CONNECT_TIMEOUT, acceptor.accept(stream)).await {
                        Ok(Ok(tls)) => {
                            if let Err(e) =
                                engine.handle_connection(Framed::new(tls, FrameCodec)).await
                            {
                                tracing::warn!("incoming connection failed: {e}");
                            }
                        }
                        Ok(Err(e)) => tracing::warn!("TLS accept error: {e}"),
                        Err(_) => tracing::warn!("TLS accept timeout"),
                    }
                });
            }
        });
        Ok(bound_port)
    }

    async fn handle_connection<T: AsyncRead + AsyncWrite + Unpin + Send + 'static>(
        &self,
        mut framed: ServerFramed<T>,
    ) -> Result<()> {
        check_protocol(framed.get_ref().get_ref().1)?;
        let fingerprint = peer_fingerprint(framed.get_ref().get_ref().1)?;
        match read_message(&mut framed, "Hello / PairRequest / Manifest").await? {
            WireMessage::Hello(hello) => {
                ensure!(
                    hello.cert_fingerprint == fingerprint,
                    "Hello certificate mismatch"
                );
                let requires_pairing = !self
                    .trust_store
                    .read()
                    .is_trusted(hello.device_id, &fingerprint);
                send_message(
                    &mut framed,
                    WireMessage::CapsAck(CapsAck {
                        device_id: self.identity.device_id,
                        session_id: hello.session_id,
                        device_name: self.device_name.clone(),
                        cert_fingerprint: self.identity.fingerprint.0.clone(),
                        accepted_version: Capabilities::default().protocol_version,
                        requires_pairing,
                    }),
                )
                .await
            }
            WireMessage::PairRequest(req) => {
                ensure!(
                    req.peer_fingerprint == fingerprint
                        && !req.device_id.is_nil()
                        && req.device_id != self.identity.device_id,
                    "invalid pairing identity"
                );
                let session_id = req.session_id;
                let pin = format_pin(framed.get_ref().get_ref().1.export_keying_material(
                    [0u8; 8],
                    PIN_LABEL,
                    Some(session_id.as_bytes()),
                )?);
                let (tx, rx) = oneshot::channel();
                match self.pending_pairs.entry(session_id) {
                    Entry::Vacant(slot) => {
                        slot.insert(tx);
                    }
                    Entry::Occupied(_) => anyhow::bail!("duplicate pairing session"),
                }
                let notified = self
                    .pairing_tx
                    .send(PairingEvent::IncomingRequest {
                        peer_id: req.device_id,
                        session_id,
                        pin,
                        peer_fingerprint: fingerprint.clone(),
                    })
                    .is_ok();
                let consent = notified
                    && matches!(
                        wait_for_consent(&mut framed, rx, CONFIRM_TIMEOUT).await,
                        Some(true)
                    );
                self.pending_pairs.remove(&session_id);
                // Persist before acknowledging so an immediate first send is trusted.
                let accepted = consent && self.remember_peer(req.device_id, fingerprint);
                let reply = send_message(
                    &mut framed,
                    WireMessage::PairAccept(PairAccept {
                        device_id: self.identity.device_id,
                        session_id,
                        accepted,
                        peer_fingerprint: self.identity.fingerprint.0.clone(),
                    }),
                )
                .await;
                let _ = self.pairing_tx.send(PairingEvent::OutgoingResolved {
                    session_id,
                    accepted,
                });
                reply
            }
            WireMessage::Manifest(manifest) => {
                let peer = self.trust_store.read().peer_for_fingerprint(&fingerprint);
                let Some(peer_id) = peer else {
                    return send_message(
                        &mut framed,
                        WireMessage::Reject {
                            session_id: manifest.session_id,
                            reason: "设备未配对，请先核对 PIN 码".into(),
                        },
                    )
                    .await;
                };
                self.receive(framed, manifest, peer_id).await
            }
            _ => anyhow::bail!("unexpected initial message"),
        }
    }

    async fn receive<T: AsyncRead + AsyncWrite + Unpin + Send + 'static>(
        &self,
        mut framed: ServerFramed<T>,
        manifest: Manifest,
        peer_id: Uuid,
    ) -> Result<()> {
        let transfer_id = Uuid::new_v4();
        let files_total = manifest.files.iter().filter(|f| !f.is_dir).count() as u32;
        let (tx, rx) = oneshot::channel();
        self.pending_transfers.insert(transfer_id, tx);
        let notified = self
            .event_tx
            .send(TransferEvent {
                transfer_id,
                event: TransferEventKind::IncomingRequest {
                    peer_id,
                    transfer_name: manifest.transfer_name.clone(),
                    files_total,
                    total_bytes: manifest.total_bytes,
                },
            })
            .is_ok();
        let decision = if notified {
            wait_for_consent(&mut framed, rx, CONFIRM_TIMEOUT).await
        } else {
            Some(false)
        };
        self.pending_transfers.remove(&transfer_id);
        if decision != Some(true) {
            let reason = if decision.is_none() {
                "等待确认超时或连接已断开"
            } else {
                "已拒绝接收"
            };
            let _ = self.event_tx.send(TransferEvent {
                transfer_id,
                event: if decision.is_none() {
                    TransferEventKind::Failed(reason.into())
                } else {
                    TransferEventKind::Cancelled
                },
            });
            return send_message(
                &mut framed,
                WireMessage::Reject {
                    session_id: manifest.session_id,
                    reason: reason.into(),
                },
            )
            .await;
        }

        // No filesystem changes until the authenticated sender is approved.
        let dir = self.receive_dir.read().clone();
        self.start_transfer(
            transfer_id,
            TransferEventKind::Queued {
                peer_id,
                peer_name: peer_id.to_string(),
                transfer_name: manifest.transfer_name.clone(),
                direction: TransferDirection::Receive,
                files_total,
                total_bytes: manifest.total_bytes,
            },
            move |progress| async move {
                Receiver::run_from_manifest(framed, manifest, dir, progress)
                    .await
                    .map(|_| ())
            },
        );
        Ok(())
    }

    pub async fn send(
        &self,
        peer_addr: SocketAddr,
        peer_id: Uuid,
        peer_name: String,
        paths: Vec<PathBuf>,
    ) -> Result<Uuid> {
        ensure!(
            self.trust_store.read().contains(peer_id),
            "请先点击设备卡片上的“配对”，确认 PIN 码后再发送文件"
        );
        let (manifest, sources) =
            tokio::task::spawn_blocking(move || ManifestBuilder::build_with_sources(&paths))
                .await??;
        let stream = self.connect(peer_addr, Some(peer_id)).await?;
        let transfer_id = Uuid::new_v4();
        self.start_transfer(
            transfer_id,
            TransferEventKind::Queued {
                peer_id,
                peer_name,
                transfer_name: manifest.transfer_name.clone(),
                direction: TransferDirection::Send,
                files_total: manifest.files.iter().filter(|f| !f.is_dir).count() as u32,
                total_bytes: manifest.total_bytes,
            },
            move |progress| Sender::transfer(stream, sources, manifest, progress),
        );
        Ok(transfer_id)
    }

    /// Register cancellation before Queued and drain progress before the sole
    /// terminal event. Both transfer directions follow the same ordering.
    fn start_transfer<F>(
        &self,
        transfer_id: Uuid,
        queued: TransferEventKind,
        run: impl FnOnce(mpsc::Sender<TransferProgress>) -> F,
    ) where
        F: Future<Output = Result<()>> + Send + 'static,
    {
        let (cancel_tx, cancel_rx) = oneshot::channel();
        self.cancel_senders.insert(transfer_id, cancel_tx);
        let event_tx = self.event_tx.clone();
        let _ = event_tx.send(TransferEvent {
            transfer_id,
            event: queued,
        });
        let (progress_tx, mut progress_rx) = mpsc::channel::<TransferProgress>(32);
        let progress_events = event_tx.clone();
        let progress_task = tokio::spawn(async move {
            let mut last_update = None::<std::time::Instant>;
            while let Some(p) = progress_rx.recv().await {
                // Coalesce high-throughput updates before the unbounded UI queue.
                // Always forward the first and final snapshots.
                if p.files_done != p.files_total
                    && last_update.is_some_and(|last| last.elapsed() < Duration::from_millis(100))
                {
                    continue;
                }
                last_update = Some(std::time::Instant::now());
                let _ = progress_events.send(TransferEvent {
                    transfer_id,
                    event: TransferEventKind::Progress(p),
                });
            }
        });
        let transfer = run(progress_tx);
        let cancel_senders = self.cancel_senders.clone();
        tokio::spawn(async move {
            let event = tokio::select! {
                biased;
                Ok(()) = cancel_rx => TransferEventKind::Cancelled,
                result = transfer => match result {
                    Ok(()) => TransferEventKind::Completed,
                    Err(e) => TransferEventKind::Failed(e.to_string()),
                },
            };
            cancel_senders.remove(&transfer_id);
            let _ = progress_task.await;
            let _ = event_tx.send(TransferEvent { transfer_id, event });
        });
    }
}

async fn wait_for_consent<T: AsyncRead + AsyncWrite + Unpin>(
    framed: &mut Framed<T, FrameCodec>,
    decision: oneshot::Receiver<bool>,
    max_wait: Duration,
) -> Option<bool> {
    // A disconnect (including cancellation) must dismiss the prompt immediately.
    tokio::select! {
        biased;
        _ = framed.next() => None,
        response = timeout(max_wait, decision) => response.ok()?.ok(),
    }
}

fn check_protocol(connection: &rustls::CommonState) -> Result<()> {
    ensure!(
        connection.alpn_protocol() == Some(landrop_security::ALPN_PROTOCOL),
        "传输协议不兼容，请将两端应用升级至 0.1.7 或以上"
    );
    Ok(())
}

fn peer_fingerprint(connection: &rustls::CommonState) -> Result<String> {
    let certificate = connection
        .peer_certificates()
        .and_then(|chain| chain.first())
        .context("missing peer certificate")?;
    Ok(CertFingerprint::from_der(certificate.as_ref()).0)
}

fn format_pin(bytes: [u8; 8]) -> String {
    format!("{:06}", u64::from_be_bytes(bytes) % 1_000_000)
}

#[cfg(test)]
mod tests;
