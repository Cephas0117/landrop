use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use directories::ProjectDirs;
use serde::{de::DeserializeOwned, Serialize};
use tempfile::NamedTempFile;

pub(crate) fn data_dir() -> Result<PathBuf> {
    Ok(ProjectDirs::from("com", "landrop", "LANDrop")
        .context("无法确定应用数据目录")?
        .data_dir()
        .to_path_buf())
}

// Settings and history are independent of the identity and trust store. A
// malformed preferences file should never prevent the receiver from starting.
pub(crate) fn read<T: DeserializeOwned>(path: &Path) -> Option<T> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => {
            tracing::warn!("Could not read {}: {e}", path.display());
            return None;
        }
    };
    serde_json::from_slice(&bytes)
        .map_err(|e| tracing::warn!("Invalid {}: {e}", path.display()))
        .ok()
}

pub(crate) fn write(path: &Path, data: &impl Serialize) -> Result<()> {
    let dir = path.parent().context("缺少配置目录")?;
    std::fs::create_dir_all(dir)?;
    let mut temp = NamedTempFile::new_in(dir)?;
    temp.write_all(&serde_json::to_vec(data)?)?;
    temp.as_file().sync_all()?;
    temp.persist(path)?;
    Ok(())
}
