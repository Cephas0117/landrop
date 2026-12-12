use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::UdpSocket;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use uuid::Uuid;

const BROADCAST_PORT: u16 = 7777;
const BROADCAST_ADDR: Ipv4Addr = Ipv4Addr::new(255, 255, 255, 255);
const ANNOUNCE_INTERVAL: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum BroadcastMessage {
    Discover {
        device_id: Uuid,
        device_name: String,
        tcp_port: u16,
    },
    Here {
        device_id: Uuid,
        device_name: String,
        tcp_port: u16,
        version: u16,
    },
}

#[derive(Debug, Clone)]
pub struct BroadcastPeer {
    pub device_id: Uuid,
    pub device_name: String,
    pub addr: IpAddr,
    pub tcp_port: u16,
}

pub struct BroadcastDiscovery {
    worker: JoinHandle<()>,
}

impl Drop for BroadcastDiscovery {
    fn drop(&mut self) {
        self.worker.abort();
    }
}

fn decode_peer(data: &[u8], addr: IpAddr, my_id: Uuid) -> Option<(BroadcastPeer, bool)> {
    let (device_id, device_name, tcp_port, needs_reply) =
        match rmp_serde::from_slice::<BroadcastMessage>(data).ok()? {
            BroadcastMessage::Discover {
                device_id,
                device_name,
                tcp_port,
            } => (device_id, device_name, tcp_port, true),
            BroadcastMessage::Here {
                device_id,
                device_name,
                tcp_port,
                ..
            } => (device_id, device_name, tcp_port, false),
        };
    if device_id == my_id || device_id.is_nil() || tcp_port == 0 {
        return None;
    }
    Some((
        BroadcastPeer {
            device_id,
            device_name,
            addr,
            tcp_port,
        },
        needs_reply,
    ))
}

impl BroadcastDiscovery {
    pub async fn new(
        device_id: Uuid,
        device_name: String,
        tcp_port: u16,
    ) -> Result<(Self, mpsc::UnboundedReceiver<BroadcastPeer>)> {
        let std_sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
        std_sock.set_reuse_address(true)?;
        #[cfg(target_os = "macos")]
        std_sock.set_reuse_port(true)?;
        std_sock.set_broadcast(true)?;
        std_sock.set_nonblocking(true)?;
        std_sock.bind(&SocketAddr::from((Ipv4Addr::UNSPECIFIED, BROADCAST_PORT)).into())?;

        let socket = UdpSocket::from_std(std_sock.into())?;
        let (tx, rx) = mpsc::unbounded_channel();
        let probe = rmp_serde::to_vec(&BroadcastMessage::Discover {
            device_id,
            device_name: device_name.clone(),
            tcp_port,
        })?;
        let reply = rmp_serde::to_vec(&BroadcastMessage::Here {
            device_id,
            device_name,
            tcp_port,
            version: landrop_protocol::Capabilities::default().protocol_version,
        })?;

        let worker = tokio::spawn(async move {
            let mut buf = vec![0u8; 4096];
            let mut interval = tokio::time::interval(ANNOUNCE_INTERVAL);
            loop {
                let packet = tokio::select! {
                    _ = interval.tick() => {
                        let _ = socket.send_to(&probe, (BROADCAST_ADDR, BROADCAST_PORT)).await;
                        continue;
                    }
                    packet = socket.recv_from(&mut buf) => packet,
                };
                let (len, src) = match packet {
                    Ok(packet) => packet,
                    Err(err) => {
                        // Transient UDP errors can occur when an earlier reply was blocked.
                        tracing::warn!("UDP discovery receive failed: {err}");
                        tokio::time::sleep(Duration::from_millis(250)).await;
                        continue;
                    }
                };
                let Some((peer, needs_reply)) = decode_peer(&buf[..len], src.ip(), device_id)
                else {
                    continue;
                };
                // Register incoming Discover packets even if the reply cannot get through.
                if tx.send(peer).is_err() {
                    break;
                }
                if needs_reply {
                    let _ = socket.send_to(&reply, src).await;
                }
            }
        });
        Ok((Self { worker }, rx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registers_one_way_discovery_using_source_ip_and_advertised_tcp_port() {
        let me = Uuid::new_v4();
        let remote = Uuid::new_v4();
        let addr = IpAddr::from([192, 168, 1, 2]);
        let probe = |device_id, tcp_port| {
            rmp_serde::to_vec(&BroadcastMessage::Discover {
                device_id,
                device_name: "PC".into(),
                tcp_port,
            })
            .unwrap()
        };
        let (peer, reply) = decode_peer(&probe(remote, 9123), addr, me).unwrap();
        assert!(reply);
        assert_eq!(
            (peer.device_id, peer.addr, peer.tcp_port),
            (remote, addr, 9123)
        );
        assert!(decode_peer(&probe(me, 9123), addr, me).is_none());
        assert!(decode_peer(&probe(remote, 0), addr, me).is_none());
        assert!(decode_peer(b"invalid", addr, me).is_none());
    }
}
