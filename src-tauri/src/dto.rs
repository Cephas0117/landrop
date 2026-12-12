use landrop_discovery::DiscoveredPeer;
use landrop_security::TrustStore;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerDto {
    pub id: String,
    pub name: String,
    pub os: String,
    pub addr: String,
    pub fingerprint: String,
    pub state: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransferDto {
    pub id: String,
    pub peer_id: String,
    pub peer_name: String,
    pub transfer_name: String,
    pub error: Option<String>,
    pub direction: String,
    pub status: String,
    pub bytes_sent: u64,
    pub total_bytes: u64,
    pub speed_bps: f64,
    pub eta_secs: f64,
    pub files_done: u32,
    pub files_total: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppInfoDto {
    pub device_id: String,
    pub device_name: String,
    pub fingerprint: String,
    pub receive_dir: String,
}

#[allow(dead_code)]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairingRequestDto {
    pub peer_id: String,
    pub peer_name: String,
    pub peer_fingerprint: String,
    pub pin: String,
}

impl PeerDto {
    pub fn from_peer(p: DiscoveredPeer, trust: &TrustStore) -> Self {
        Self {
            id: p.device_id.to_string(),
            name: p.device_name,
            os: "unknown".into(),
            addr: p.addr.to_string(),
            fingerprint: String::new(),
            state: if trust.contains(p.device_id) {
                "Paired"
            } else {
                "Discovered"
            }
            .into(),
        }
    }
}
