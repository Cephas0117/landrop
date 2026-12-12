use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use landrop_discovery::{DiscoveryEvent, DiscoveryManager};
use landrop_security::{DeviceIdentity, PairingManager, TrustStore};
use landrop_state::app::AppState;
use landrop_transfer::{PairingEvent, TransferEngine, TransferEvent};
use parking_lot::{Mutex, RwLock};
use tokio::sync::mpsc;

pub struct ServiceContainer {
    pub app_state: Arc<AppState>,
    pub identity: Arc<DeviceIdentity>,
    pub trust_store: Arc<RwLock<TrustStore>>,
    pub discovery: Arc<DiscoveryManager>,
    pub transfer: Arc<TransferEngine>,
    pub pairing: Arc<PairingManager>,
    // Taken once by event bridges on startup
    discovery_rx: Mutex<Option<mpsc::UnboundedReceiver<DiscoveryEvent>>>,
    transfer_rx: Mutex<Option<mpsc::UnboundedReceiver<TransferEvent>>>,
    pairing_rx: Mutex<Option<mpsc::UnboundedReceiver<PairingEvent>>>,
}

impl ServiceContainer {
    pub async fn init(device_name: String, receive_dir: PathBuf) -> Result<Arc<Self>> {
        let identity = Arc::new(DeviceIdentity::load_or_create()?);
        let trust_store = Arc::new(RwLock::new(TrustStore::load()?));
        let pairing = Arc::new(PairingManager::new());

        let app_state = Arc::new(AppState::load(
            identity.device_id,
            device_name.clone(),
            receive_dir,
        )?);

        let (discovery, discovery_rx) = DiscoveryManager::new(identity.device_id, device_name);

        let (mut transfer, transfer_rx, pairing_rx) = TransferEngine::new(
            identity.clone(),
            trust_store.clone(),
            app_state.receive_dir(),
        );
        transfer.set_device_name(app_state.device_name.clone());

        Ok(Arc::new(Self {
            app_state,
            identity,
            trust_store,
            pairing,
            discovery: Arc::new(discovery),
            transfer: Arc::new(transfer),
            discovery_rx: Mutex::new(Some(discovery_rx)),
            transfer_rx: Mutex::new(Some(transfer_rx)),
            pairing_rx: Mutex::new(Some(pairing_rx)),
        }))
    }

    pub fn take_discovery_rx(&self) -> Option<mpsc::UnboundedReceiver<DiscoveryEvent>> {
        self.discovery_rx.lock().take()
    }

    pub fn take_transfer_rx(&self) -> Option<mpsc::UnboundedReceiver<TransferEvent>> {
        self.transfer_rx.lock().take()
    }

    pub fn take_pairing_rx(&self) -> Option<mpsc::UnboundedReceiver<PairingEvent>> {
        self.pairing_rx.lock().take()
    }
}
