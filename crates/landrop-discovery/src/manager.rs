use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{ensure, Result};
use dashmap::DashMap;
use tokio::sync::{mpsc, Mutex};
use tokio::task::JoinHandle;
use uuid::Uuid;

use crate::broadcast::BroadcastDiscovery;
use crate::mdns::{MdnsDiscovery, MdnsEvent};

const PEER_TTL: Duration = Duration::from_secs(8);

#[derive(Debug, Clone)]
pub struct DiscoveredPeer {
    pub device_id: Uuid,
    pub device_name: String,
    pub addr: SocketAddr,
    pub last_seen_ms: u64,
}

impl DiscoveredPeer {
    fn new(device_id: Uuid, device_name: String, addr: SocketAddr) -> Self {
        Self {
            device_id,
            device_name,
            addr,
            last_seen_ms: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64,
        }
    }
}

#[derive(Debug, Clone)]
pub enum DiscoveryEvent {
    PeerAdded(DiscoveredPeer),
    PeerUpdated(DiscoveredPeer),
    PeerExpired(Uuid),
}

// Only broadcast uses heartbeats. mDNS has its own TTL and removal events.
// A manually verified address stays available for the whole discovery session.
#[derive(Default)]
struct Sources {
    manual: Option<DiscoveredPeer>,
    broadcast: Option<(Instant, DiscoveredPeer)>,
    mdns: Option<DiscoveredPeer>,
}

impl Sources {
    fn current(&self) -> Option<&DiscoveredPeer> {
        self.manual
            .as_ref()
            .or_else(|| self.broadcast.as_ref().map(|(_, p)| p))
            .or(self.mdns.as_ref())
    }
}

struct Registry {
    peers: DashMap<Uuid, Sources>,
    event_tx: mpsc::UnboundedSender<DiscoveryEvent>,
}

impl Registry {
    fn update(&self, id: Uuid, change: impl FnOnce(&mut Sources)) {
        let mut sources = self.peers.entry(id).or_default();
        let old = sources.current().cloned();
        change(&mut sources);
        let event = match (old, sources.current()) {
            (None, Some(p)) => Some(DiscoveryEvent::PeerAdded(p.clone())),
            (Some(prev), Some(p)) if prev.addr != p.addr || prev.device_name != p.device_name => {
                Some(DiscoveryEvent::PeerUpdated(p.clone()))
            }
            (Some(_), None) => Some(DiscoveryEvent::PeerExpired(id)),
            _ => None,
        };
        if let Some(event) = event {
            let _ = self.event_tx.send(event);
        }
        if sources.current().is_none() {
            drop(sources);
            self.peers.remove_if(&id, |_, s| s.current().is_none());
        }
    }

    fn expire_broadcasts(&self, now: Instant) {
        let expired: Vec<_> = self
            .peers
            .iter()
            .filter_map(|e| {
                let (seen, _) = e.broadcast.as_ref()?;
                (now.duration_since(*seen) >= PEER_TTL).then_some(*e.key())
            })
            .collect();
        for id in expired {
            self.update(id, |s| s.broadcast = None);
        }
    }
}

pub struct DiscoveryManager {
    device_id: Uuid,
    device_name: String,
    registry: Arc<Registry>,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl DiscoveryManager {
    pub fn new(
        device_id: Uuid,
        device_name: String,
    ) -> (Self, mpsc::UnboundedReceiver<DiscoveryEvent>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (
            Self {
                device_id,
                device_name,
                registry: Arc::new(Registry {
                    peers: DashMap::new(),
                    event_tx: tx,
                }),
                task: Mutex::new(None),
            },
            rx,
        )
    }

    pub async fn start(&self, tcp_port: u16) -> Result<()> {
        let mut task = self.task.lock().await;
        if task.as_ref().is_some_and(|t| !t.is_finished()) {
            return Ok(());
        }
        ensure!(tcp_port != 0, "无效的传输端口");
        let broadcast =
            BroadcastDiscovery::new(self.device_id, self.device_name.clone(), tcp_port).await;
        let mdns = MdnsDiscovery::new(self.device_id, &self.device_name, tcp_port);
        if let (Err(udp), Err(dns)) = (&broadcast, &mdns) {
            anyhow::bail!("设备发现启动失败：UDP {udp}, mDNS {dns}");
        }
        let (broadcast, mut broadcast_rx) = optional_source("UDP", broadcast);
        let (mdns, mut mdns_rx) = optional_source("mDNS", mdns);
        let registry = self.registry.clone();
        *task = Some(tokio::spawn(async move {
            // Keep both services alive only while this task is running.
            let _services = (broadcast, mdns);
            let mut ticker = tokio::time::interval(Duration::from_secs(1));
            loop {
                tokio::select! {
                    Some(p) = broadcast_rx.recv() => {
                        let addr = SocketAddr::new(p.addr, p.tcp_port);
                        let peer = DiscoveredPeer::new(p.device_id, p.device_name, addr);
                        registry.update(p.device_id, |s| s.broadcast = Some((Instant::now(), peer)));
                    }
                    Some(event) = mdns_rx.recv() => match event {
                        MdnsEvent::Found(p) => {
                            let addr = SocketAddr::new(p.addr, p.port);
                            let peer = DiscoveredPeer::new(p.device_id, p.device_name, addr);
                            registry.update(p.device_id, |s| s.mdns = Some(peer));
                        }
                        MdnsEvent::Removed(id) => {
                            registry.update(id, |s| s.mdns = None);
                        }
                    },
                    _ = ticker.tick() => registry.expire_broadcasts(Instant::now()),
                }
            }
        }));
        Ok(())
    }

    pub async fn stop(&self) {
        let mut task = self.task.lock().await;
        if let Some(handle) = task.take() {
            handle.abort();
            let _ = handle.await;
        }
        self.registry.peers.retain(|id, _| {
            let _ = self
                .registry
                .event_tx
                .send(DiscoveryEvent::PeerExpired(*id));
            false
        });
    }

    pub fn get_peers(&self) -> Vec<DiscoveredPeer> {
        self.registry
            .peers
            .iter()
            .filter_map(|e| e.current().cloned())
            .collect()
    }

    /// Called only after the remote LANDrop service answered the TLS probe.
    pub fn register_manual(
        &self,
        device_id: Uuid,
        device_name: String,
        addr: SocketAddr,
    ) -> Result<DiscoveredPeer> {
        ensure!(device_id != self.device_id, "不能添加本机");
        ensure!(!device_id.is_nil() && addr.port() != 0, "无效的设备信息");
        let peer = DiscoveredPeer::new(device_id, device_name, addr);
        self.registry
            .update(device_id, |s| s.manual = Some(peer.clone()));
        Ok(peer)
    }
}

impl Drop for DiscoveryManager {
    fn drop(&mut self) {
        if let Some(task) = self.task.get_mut().take() {
            task.abort();
        }
    }
}

fn optional_source<T, E>(
    name: &str,
    source: Result<(T, mpsc::UnboundedReceiver<E>)>,
) -> (Option<T>, mpsc::UnboundedReceiver<E>) {
    match source {
        Ok((service, rx)) => (Some(service), rx),
        Err(err) => {
            tracing::warn!("{name} discovery unavailable: {err}");
            (None, mpsc::unbounded_channel().1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peer(id: Uuid, host: u8) -> DiscoveredPeer {
        DiscoveredPeer::new(id, "PC".into(), ([192, 168, 1, host], 9876).into())
    }

    #[test]
    fn heartbeat_refreshes_without_duplicate_events_and_expires_once() {
        let (manager, mut events) = DiscoveryManager::new(Uuid::new_v4(), "Mac".into());
        let id = Uuid::new_v4();
        let registry = &manager.registry;
        let now = Instant::now();
        for seen in [now, now + Duration::from_secs(2)] {
            registry.update(id, |s| s.broadcast = Some((seen, peer(id, 1))));
        }
        registry.expire_broadcasts(now + PEER_TTL);
        assert_eq!(manager.get_peers().len(), 1);
        assert!(matches!(
            events.try_recv(),
            Ok(DiscoveryEvent::PeerAdded(_))
        ));
        assert!(events.try_recv().is_err());
        registry.expire_broadcasts(now + PEER_TTL + Duration::from_secs(3));
        assert!(manager.get_peers().is_empty());
        assert!(matches!(events.try_recv(), Ok(DiscoveryEvent::PeerExpired(x)) if x == id));
        assert!(events.try_recv().is_err());
    }

    #[test]
    fn uses_udp_source_then_falls_back_to_mdns_until_removed() {
        let (manager, mut events) = DiscoveryManager::new(Uuid::new_v4(), "Mac".into());
        let id = Uuid::new_v4();
        let registry = &manager.registry;
        let now = Instant::now();
        registry.update(id, |s| s.broadcast = Some((now, peer(id, 1))));
        registry.update(id, |s| s.mdns = Some(peer(id, 2)));
        assert_eq!(manager.get_peers()[0].addr, peer(id, 1).addr);
        registry.expire_broadcasts(now + PEER_TTL);
        assert_eq!(manager.get_peers()[0].addr, peer(id, 2).addr);
        registry.update(id, |s| s.mdns = None);
        assert!(matches!(
            events.try_recv(),
            Ok(DiscoveryEvent::PeerAdded(_))
        ));
        assert!(matches!(
            events.try_recv(),
            Ok(DiscoveryEvent::PeerUpdated(_))
        ));
        assert!(matches!(
            events.try_recv(),
            Ok(DiscoveryEvent::PeerExpired(_))
        ));
        assert!(manager.get_peers().is_empty());
    }

    #[tokio::test]
    async fn verified_manual_peer_survives_automatic_expiration_until_stopped() {
        let me = Uuid::new_v4();
        let (manager, mut events) = DiscoveryManager::new(me, "Mac".into());
        let id = Uuid::new_v4();
        let addr = peer(id, 3).addr;
        assert!(manager.register_manual(me, "Mac".into(), addr).is_err());
        manager.register_manual(id, "PC".into(), addr).unwrap();
        let now = Instant::now();
        manager
            .registry
            .update(id, |s| s.broadcast = Some((now, peer(id, 4))));
        manager.registry.expire_broadcasts(now + PEER_TTL);
        let peers = manager.get_peers();
        assert_eq!(peers.len(), 1);
        assert_eq!((peers[0].device_id, peers[0].addr), (id, addr));
        manager.stop().await;
        manager.stop().await;
        assert!(manager.get_peers().is_empty());
        assert!(matches!(
            events.try_recv(),
            Ok(DiscoveryEvent::PeerAdded(_))
        ));
        assert!(matches!(
            events.try_recv(),
            Ok(DiscoveryEvent::PeerExpired(_))
        ));
        assert!(events.try_recv().is_err());
    }
}
