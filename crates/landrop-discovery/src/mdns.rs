use std::collections::HashMap;
use std::net::IpAddr;

use anyhow::Result;
use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use tokio::sync::mpsc;
use uuid::Uuid;

use landrop_protocol::Capabilities;

const SERVICE_TYPE: &str = "_lanfile._tcp.local.";

#[derive(Debug, Clone)]
pub struct MdnsPeer {
    pub device_id: Uuid,
    pub device_name: String,
    pub addr: IpAddr,
    pub port: u16,
}

pub enum MdnsEvent {
    Found(MdnsPeer),
    Removed(Uuid),
}

pub struct MdnsDiscovery {
    daemon: ServiceDaemon,
    service_name: String,
}

fn service_info(device_id: Uuid, device_name: &str, port: u16) -> Result<ServiceInfo> {
    let instance_name = format!("landrop-{device_id}");
    let mut properties = HashMap::new();
    properties.insert("device_id".to_string(), device_id.to_string());
    properties.insert("name".to_string(), device_name.to_string());
    properties.insert(
        "version".to_string(),
        Capabilities::default().protocol_version.to_string(),
    );

    Ok(ServiceInfo::new(
        SERVICE_TYPE,
        &instance_name,
        &format!("{instance_name}.local."),
        (),
        port,
        Some(properties),
    )?
    .enable_addr_auto())
}

fn resolved_peer(info: &ServiceInfo, my_id: Uuid) -> Option<MdnsPeer> {
    let props = info.get_properties();
    let id = Uuid::parse_str(props.get("device_id")?.val_str()).ok()?;
    if id == my_id || id.is_nil() || info.get_port() == 0 {
        return None;
    }
    let name = props
        .get("name")
        .map(|p| p.val_str().to_string())
        .unwrap_or_else(|| info.get_hostname().to_string());

    // The transfer listener is IPv4 only. Prefer a normal LAN address to
    // link-local addresses and never depend on HashSet iteration order.
    let addr = info
        .get_addresses()
        .iter()
        .filter_map(|addr| match addr {
            IpAddr::V4(ip)
                if !ip.is_unspecified()
                    && !ip.is_loopback()
                    && !ip.is_multicast()
                    && !ip.is_broadcast() =>
            {
                Some(*ip)
            }
            _ => None,
        })
        .min_by_key(|ip| (ip.is_link_local(), *ip))?;
    Some(MdnsPeer {
        device_id: id,
        device_name: name,
        addr: IpAddr::V4(addr),
        port: info.get_port(),
    })
}

impl MdnsDiscovery {
    pub fn new(
        device_id: Uuid,
        device_name: &str,
        port: u16,
    ) -> Result<(Self, mpsc::UnboundedReceiver<MdnsEvent>)> {
        let service = service_info(device_id, device_name, port)?;
        let discovery = Self {
            daemon: ServiceDaemon::new()?,
            service_name: service.get_fullname().to_owned(),
        };
        discovery.daemon.register(service)?;
        let receiver = discovery.daemon.browse(SERVICE_TYPE)?;
        let (tx, rx) = mpsc::unbounded_channel();

        tokio::spawn(async move {
            let mut known = HashMap::new();
            while let Ok(event) = receiver.recv_async().await {
                let evt = match event {
                    ServiceEvent::ServiceResolved(info) => {
                        let Some(peer) = resolved_peer(&info, device_id) else {
                            continue;
                        };
                        known.insert(info.get_fullname().to_ascii_lowercase(), peer.device_id);
                        MdnsEvent::Found(peer)
                    }
                    ServiceEvent::ServiceRemoved(_, fullname) => {
                        let Some(id) = known.remove(&fullname.to_ascii_lowercase()) else {
                            continue;
                        };
                        MdnsEvent::Removed(id)
                    }
                    _ => continue,
                };
                if tx.send(evt).is_err() {
                    break;
                }
            }
        });

        Ok((discovery, rx))
    }
}

impl Drop for MdnsDiscovery {
    fn drop(&mut self) {
        let _ = self.daemon.unregister(&self.service_name);
        let _ = self.daemon.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn advertises_actual_port_and_auto_addresses() {
        let service = service_info(Uuid::new_v4(), "Mac", 23456).unwrap();
        assert_eq!(service.get_port(), 23456);
        assert!(service.is_addr_auto());
    }

    #[test]
    fn ignores_self_and_selects_usable_ipv4() {
        let id = Uuid::new_v4();
        let properties = [("device_id".to_string(), id.to_string())]
            .into_iter()
            .collect::<HashMap<_, _>>();
        let info = ServiceInfo::new(
            SERVICE_TYPE,
            "lan",
            "lan.local.",
            "fe80::2,169.254.0.2,127.0.0.1,192.168.1.5",
            12345,
            Some(properties),
        )
        .unwrap();
        assert!(resolved_peer(&info, id).is_none());
        let peer = resolved_peer(&info, Uuid::new_v4()).unwrap();
        assert_eq!(peer.device_id, id);
        assert_eq!(peer.addr.to_string(), "192.168.1.5");
        assert_eq!(peer.port, 12345);
    }
}
