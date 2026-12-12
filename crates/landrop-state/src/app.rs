use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{ensure, Context, Result};
use dashmap::DashMap;
use parking_lot::RwLock;
use uuid::Uuid;

use crate::peer::Peer;
use crate::storage;
use crate::transfer::{Transfer, TransferStatus};

const HISTORY_LIMIT: usize = 100;

pub struct AppState {
    pub device_id: Uuid,
    pub device_name: String,
    pub peers: Arc<DashMap<Uuid, Peer>>,
    pub transfers: Arc<DashMap<Uuid, Transfer>>,
    history: RwLock<Vec<Transfer>>,
    data_dir: PathBuf,
    pub receive_dir: Arc<RwLock<PathBuf>>,
}

impl AppState {
    pub fn load(device_id: Uuid, device_name: String, default_dir: PathBuf) -> Result<Self> {
        Ok(Self::load_at(
            device_id,
            device_name,
            default_dir,
            storage::data_dir()?,
        ))
    }

    fn load_at(
        device_id: Uuid,
        device_name: String,
        default_dir: PathBuf,
        data_dir: PathBuf,
    ) -> Self {
        let receive_dir = storage::read::<PathBuf>(&data_dir.join("receive_dir.json"))
            .filter(|p| p.is_absolute() && p.is_dir())
            .unwrap_or(default_dir);
        let mut history: Vec<Transfer> =
            storage::read(&data_dir.join("history.json")).unwrap_or_default();
        history.drain(..history.len().saturating_sub(HISTORY_LIMIT));
        Self {
            device_id,
            device_name,
            peers: Arc::new(DashMap::new()),
            transfers: Arc::new(DashMap::new()),
            history: RwLock::new(history),
            receive_dir: Arc::new(RwLock::new(receive_dir)),
            data_dir,
        }
    }

    pub fn upsert_peer(&self, peer: Peer) {
        self.peers.insert(peer.id, peer);
    }

    pub fn remove_peer(&self, id: Uuid) {
        self.peers.remove(&id);
    }

    pub fn get_peers(&self) -> Vec<Peer> {
        self.peers.iter().map(|e| e.value().clone()).collect()
    }

    pub fn add_transfer(&self, t: Transfer) -> Uuid {
        let id = t.id;
        self.transfers.insert(id, t);
        id
    }

    pub fn update_transfer<F>(&self, id: Uuid, f: F)
    where
        F: FnOnce(&mut Transfer),
    {
        if let Some(mut t) = self.transfers.get_mut(&id) {
            f(&mut t);
        }
    }

    pub fn complete_transfer(&self, id: Uuid, status: TransferStatus) -> Result<()> {
        if let Some((_, mut t)) = self.transfers.remove(&id) {
            t.finish(status);
            let mut history = self.history.write();
            history.push(t);
            if history.len() > HISTORY_LIMIT {
                history.remove(0);
            }
            storage::write(&self.data_dir.join("history.json"), &*history)?;
        }
        Ok(())
    }

    pub fn get_transfers(&self) -> Vec<Transfer> {
        self.transfers.iter().map(|e| e.value().clone()).collect()
    }

    pub fn get_history(&self) -> Vec<Transfer> {
        self.history.read().clone()
    }

    pub fn receive_dir(&self) -> PathBuf {
        self.receive_dir.read().clone()
    }

    pub fn set_receive_dir(&self, path: PathBuf) -> Result<()> {
        ensure!(
            path.is_absolute() && path.is_dir(),
            "请选择已有的接收文件夹"
        );
        let mut current = self.receive_dir.write();
        // Check actual write access rather than trusting filesystem mode bits.
        tempfile::NamedTempFile::new_in(&path).context("接收目录不可写")?;
        storage::write(&self.data_dir.join("receive_dir.json"), &path)
            .context("无法保存接收目录")?;
        *current = path;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transfer::TransferDirection;

    #[test]
    fn completed_failed_and_canceled_survive_restart_without_duplicate_entries() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let load = || {
            AppState::load_at(
                Uuid::new_v4(),
                "Mac".into(),
                dir.path().into(),
                dir.path().into(),
            )
        };
        let state = load();
        let statuses = [
            TransferStatus::Completed,
            TransferStatus::Failed("连接中断".into()),
            TransferStatus::Canceled,
        ];
        for status in &statuses {
            let id = state.add_transfer(Transfer::queued(
                Uuid::new_v4(),
                Uuid::new_v4(),
                "PC".into(),
                "文件.zip".into(),
                TransferDirection::Receive,
                1,
                100,
            ));
            state.update_transfer(id, |t| t.progress.bytes_sent = 32);
            state.complete_transfer(id, status.clone())?;
            state.complete_transfer(id, TransferStatus::Completed)?;
        }
        assert!(state.get_transfers().is_empty());
        let history = load().get_history();
        assert_eq!(history.len(), statuses.len());
        for (t, status) in history.iter().zip(statuses) {
            assert_eq!(t.status, status);
            assert!(t.finished_at_ms.is_some());
            assert_eq!(t.transfer_name, "文件.zip");
        }
        assert_eq!(history[0].progress.bytes_sent, 100);
        assert_eq!(history[1].progress.bytes_sent, 32);
        Ok(())
    }

    #[test]
    fn receive_directory_is_checked_and_restored_independently_of_history() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let load = || {
            AppState::load_at(
                Uuid::new_v4(),
                "PC".into(),
                dir.path().into(),
                dir.path().into(),
            )
        };
        let incoming = tempfile::tempdir_in(dir.path())?;
        let state = load();
        state.set_receive_dir(incoming.path().into())?;
        assert!(state.set_receive_dir(dir.path().join("missing")).is_err());
        assert_eq!(state.receive_dir(), incoming.path());
        std::fs::write(dir.path().join("history.json"), b"bad json")?;
        assert_eq!(load().receive_dir(), incoming.path());
        assert!(load().get_history().is_empty());
        drop(incoming);
        assert_eq!(load().receive_dir(), dir.path());
        Ok(())
    }
}
