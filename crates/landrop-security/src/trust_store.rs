use std::collections::HashMap;
use std::path::PathBuf;

use anyhow::{ensure, Context, Result};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TrustStore {
    peers: HashMap<Uuid, String>, // device_id -> fingerprint
    #[serde(skip)]
    path: PathBuf,
}

impl TrustStore {
    pub fn load() -> Result<Self> {
        Self::load_from(store_path()?)
    }

    pub fn load_from(path: PathBuf) -> Result<Self> {
        if !path.try_exists()? {
            return Ok(Self {
                path,
                ..Default::default()
            });
        }
        let raw = std::fs::read(&path)
            .with_context(|| format!("failed to read trust store: {}", path.display()))?;
        let mut store: TrustStore = serde_json::from_slice(&raw)
            .with_context(|| format!("failed to parse trust store: {}", path.display()))?;
        store.path = path;
        Ok(store)
    }

    pub fn save(&self) -> Result<()> {
        let parent = self.path.parent().context("missing trust store path")?;
        std::fs::create_dir_all(parent)?;
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer_pretty(&mut file, self)?;
        file.as_file().sync_all()?;
        file.persist(&self.path)
            .with_context(|| format!("failed to replace trust store: {}", self.path.display()))?;
        Ok(())
    }

    pub fn is_trusted(&self, id: Uuid, fingerprint: &str) -> bool {
        self.peers
            .get(&id)
            .map(|fp| fp == fingerprint)
            .unwrap_or(false)
    }

    pub fn peer_for_fingerprint(&self, fingerprint: &str) -> Option<Uuid> {
        let mut ids = self.peers.iter().filter(|(_, fp)| *fp == fingerprint);
        let (&id, _) = ids.next()?;
        // Older stores did not enforce uniqueness. Never guess an identity.
        (ids.next().is_none() && !id.is_nil()).then_some(id)
    }

    pub fn add_peer(&mut self, id: Uuid, fingerprint: String) -> Result<()> {
        ensure!(
            !id.is_nil() && !fingerprint.is_empty(),
            "invalid peer identity"
        );
        ensure!(
            !self.contains(id) || self.is_trusted(id, &fingerprint),
            "the certificate for this device has changed"
        );
        ensure!(
            !self
                .peers
                .iter()
                .any(|(other, fp)| *other != id && *fp == fingerprint),
            "certificate already paired with another device"
        );
        self.peers.insert(id, fingerprint);
        Ok(())
    }

    pub fn persist_peer(&mut self, id: Uuid, fingerprint: String) -> Result<()> {
        let mut updated = self.clone();
        updated.add_peer(id, fingerprint)?;
        updated.save()?;
        *self = updated;
        Ok(())
    }

    pub fn remove_peer(&mut self, id: Uuid) {
        self.peers.remove(&id);
    }

    pub fn contains(&self, id: Uuid) -> bool {
        self.peers.contains_key(&id)
    }
}

fn store_path() -> Result<PathBuf> {
    let dirs = ProjectDirs::from("com", "landrop", "LANDrop")
        .context("cannot determine data directory")?;
    Ok(dirs.data_dir().join("trust_store.json"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trust_is_unique_and_survives_atomic_replacement() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("trust_store.json");
        let mut store = TrustStore::load_from(path.clone())?;
        let (alice, bob) = (Uuid::new_v4(), Uuid::new_v4());
        store.persist_peer(alice, "first".into())?;
        store.persist_peer(bob, "second".into())?;
        store.persist_peer(alice, "first".into())?;
        assert!(store.persist_peer(alice, "changed".into()).is_err());
        assert!(store.persist_peer(Uuid::new_v4(), "first".into()).is_err());
        assert!(store.is_trusted(alice, "first"));
        let loaded = TrustStore::load_from(path)?;
        assert_eq!(loaded.peer_for_fingerprint("first"), Some(alice));
        assert_eq!(loaded.peer_for_fingerprint("second"), Some(bob));
        assert_eq!(loaded.peer_for_fingerprint("changed"), None);
        Ok(())
    }

    #[test]
    fn failed_save_does_not_grant_trust() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("trust_store.json");
        let mut store = TrustStore::load_from(path.clone())?;
        let id = Uuid::new_v4();
        std::fs::create_dir(&path)?;
        assert!(store.persist_peer(id, "first".into()).is_err());
        assert!(!store.contains(id));
        assert!(path.is_dir());
        Ok(())
    }
}
