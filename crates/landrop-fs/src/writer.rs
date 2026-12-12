use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{ensure, Context, Result};
use landrop_protocol::{FileAck, FileDecision, Manifest, ManifestAck};
use tempfile::{NamedTempFile, TempPath};
use tokio::fs::File;
use tokio::io::AsyncWriteExt;
use tokio::task::spawn_blocking;
use uuid::Uuid;

use crate::{numbered_path, validate_relative_path};

pub struct FileWriter {
    receive_dir: PathBuf,
    handles: HashMap<Uuid, FileHandle>,
}

struct FileHandle {
    relative_path: PathBuf,
    // Open only the active file. Dropping a failed transfer cleans up its
    // temporary data instead of leaving a partial file under the final name.
    output: Option<(File, TempPath)>,
    written: u64,
    expected_size: u64,
}

impl FileWriter {
    pub fn new(receive_dir: PathBuf) -> Self {
        Self {
            receive_dir,
            handles: HashMap::new(),
        }
    }

    pub async fn prepare_manifest(&mut self, manifest: &Manifest) -> Result<ManifestAck> {
        ensure!(self.handles.is_empty(), "another transfer is in progress");
        ensure!(!manifest.files.is_empty(), "empty manifest");
        let mut ids = HashSet::new();
        let mut dirs = HashSet::new();
        let mut handles = HashMap::new();
        let mut file_acks = Vec::new();
        let mut total = 0u64;

        for entry in &manifest.files {
            validate_relative_path(&entry.relative_path)?;
            ensure!(ids.insert(entry.file_id), "duplicate file ID");
            let path = PathBuf::from(&entry.relative_path);
            let decision = if entry.is_dir {
                ensure!(entry.size == 0, "nonzero directory size");
                dirs.insert(path);
                FileDecision::SkipAlreadyPresent
            } else {
                total = total
                    .checked_add(entry.size)
                    .context("manifest size overflow")?;
                dirs.insert(path.parent().context("missing parent")?.to_path_buf());
                handles.insert(
                    entry.file_id,
                    FileHandle {
                        relative_path: path,
                        output: None,
                        written: 0,
                        expected_size: entry.size,
                    },
                );
                FileDecision::Send
            };
            file_acks.push(FileAck {
                file_id: entry.file_id,
                decision,
            });
        }
        ensure!(total == manifest.total_bytes, "manifest size mismatch");

        // Validate all entries before creating anything, including empty dirs.
        let root = self.receive_dir.clone();
        self.receive_dir = spawn_blocking(move || -> Result<PathBuf> {
            fs::create_dir_all(&root)?;
            let root = fs::canonicalize(root)?;
            for dir in dirs {
                ensure_directory(&root, &dir)?;
            }
            Ok(root)
        })
        .await??;
        self.handles = handles;

        Ok(ManifestAck {
            session_id: manifest.session_id,
            files: file_acks,
        })
    }

    pub async fn write_chunk(&mut self, file_id: Uuid, data: &[u8]) -> Result<u64> {
        let handle = self
            .handles
            .get_mut(&file_id)
            .ok_or_else(|| anyhow::anyhow!("no open handle for file {}", file_id))?;
        ensure!(
            data.len() as u64 <= handle.expected_size - handle.written,
            "chunk exceeds declared file size"
        );
        if handle.output.is_none() {
            let root = self.receive_dir.clone();
            let parent = handle
                .relative_path
                .parent()
                .context("missing parent")?
                .to_path_buf();
            let temp = spawn_blocking(move || -> Result<NamedTempFile> {
                ensure_directory(&root, &parent)?;
                Ok(NamedTempFile::new_in(root.join(parent))?)
            })
            .await??;
            let (file, path) = temp.into_parts();
            handle.output = Some((File::from_std(file), path));
        }
        let (file, _) = handle.output.as_mut().context("missing temporary file")?;
        file.write_all(data).await?;
        handle.written += data.len() as u64;
        Ok(handle.written)
    }

    pub async fn write_chunk_at(&mut self, file_id: Uuid, offset: u64, data: &[u8]) -> Result<u64> {
        let handle = self
            .handles
            .get(&file_id)
            .ok_or_else(|| anyhow::anyhow!("no open handle for file {file_id}"))?;
        ensure!(offset == handle.written, "chunk offset mismatch");
        self.write_chunk(file_id, data).await
    }

    pub async fn finalize_file(&mut self, file_id: Uuid) -> Result<()> {
        let handle = self.handles.get(&file_id).context("unknown file")?;
        ensure!(
            handle.written == handle.expected_size,
            "incomplete file at EOF"
        );
        if handle.output.is_none() {
            self.write_chunk(file_id, &[]).await?;
        }
        let handle = self.handles.remove(&file_id).context("unknown file")?;
        let (mut file, temp) = handle.output.context("missing temporary file")?;
        file.flush().await?;
        file.sync_all().await?;
        drop(file);

        let root = self.receive_dir.clone();
        spawn_blocking(move || {
            ensure_directory(
                &root,
                handle.relative_path.parent().context("missing parent")?,
            )?;
            publish(temp, &root.join(handle.relative_path))
        })
        .await?
    }

    pub async fn finalize_all(&mut self) -> Result<()> {
        let ids: Vec<Uuid> = self.handles.keys().copied().collect();
        for id in ids {
            self.finalize_file(id).await?;
        }
        Ok(())
    }
}

// Check each existing component before descending into it. In particular, do
// not call create_dir_all on a path containing names supplied by the sender.
fn ensure_directory(root: &Path, relative: &Path) -> Result<()> {
    let mut current = root.to_path_buf();
    for part in relative {
        current.push(part);
        let meta = match fs::symlink_metadata(&current) {
            Ok(meta) => meta,
            Err(e) if e.kind() == ErrorKind::NotFound => match fs::create_dir(&current) {
                Ok(()) => continue,
                Err(e) if e.kind() == ErrorKind::AlreadyExists => fs::symlink_metadata(&current)?,
                Err(e) => return Err(e.into()),
            },
            Err(e) => return Err(e.into()),
        };
        ensure!(
            meta.is_dir() && !meta.is_symlink(),
            "无效的接收目录：{}",
            current.display()
        );
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            // Junctions, like symlinks, may redirect writes outside the root.
            ensure!(
                meta.file_attributes() & 0x400 == 0,
                "无法写入重解析目录：{}",
                current.display()
            );
        }
    }
    Ok(())
}

fn publish(mut temp: TempPath, dest: &Path) -> Result<()> {
    let mut candidate = dest.to_path_buf();
    let mut suffix = 0u64;
    loop {
        match temp.persist_noclobber(&candidate) {
            Ok(()) => return Ok(()),
            Err(e) if e.error.kind() == ErrorKind::AlreadyExists => {
                temp = e.path;
                suffix += 1;
                candidate = numbered_path(dest, suffix, false);
            }
            Err(e) => return Err(e.into()),
        }
    }
}
