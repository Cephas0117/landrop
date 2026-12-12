use std::collections::HashSet;
use std::path::{Path, PathBuf};

use anyhow::{ensure, Context, Result};
use landrop_protocol::{FileEntry, Manifest};
use uuid::Uuid;
use walkdir::WalkDir;

use crate::{numbered_path, validate_relative_path};

pub struct ManifestBuilder;

impl ManifestBuilder {
    pub fn build(paths: &[PathBuf]) -> Result<Manifest> {
        Ok(Self::build_with_sources(paths)?.0)
    }

    /// Each local source corresponds to the entry at the same index, including
    /// directories. Only the manifest is sent to the peer.
    pub fn build_with_sources(paths: &[PathBuf]) -> Result<(Manifest, Vec<PathBuf>)> {
        ensure!(!paths.is_empty(), "请选择要发送的文件或文件夹");
        let mut files = Vec::new();
        let mut sources = Vec::new();
        let mut roots = HashSet::new();
        let mut total_bytes = 0u64;

        for path in paths {
            let name = path.file_name().context("请选择具体文件或文件夹")?;
            let mut root = PathBuf::from(name);
            let mut suffix = 0;
            while !roots.insert(root.clone()) {
                suffix += 1;
                root = numbered_path(Path::new(name), suffix, path.is_dir());
            }

            for entry in WalkDir::new(path)
                .follow_root_links(false)
                .follow_links(false)
                .sort_by_file_name()
            {
                let entry = entry?;
                let is_dir = entry.file_type().is_dir();
                ensure!(
                    is_dir || entry.file_type().is_file(),
                    "无法传输符号链接或特殊文件：{}",
                    entry.path().display()
                );
                let mut rel = root.clone();
                if entry.depth() != 0 {
                    rel.push(entry.path().strip_prefix(path)?);
                }
                let name = rel.to_str().context("文件名不是有效的 UTF-8")?;
                let relative_path = name.replace(std::path::MAIN_SEPARATOR, "/");
                validate_relative_path(&relative_path)?;

                let size = if is_dir { 0 } else { entry.metadata()?.len() };
                total_bytes = total_bytes.checked_add(size).context("文件总大小超限")?;
                files.push(FileEntry {
                    file_id: Uuid::new_v4(),
                    relative_path,
                    size,
                    is_dir,
                });
                sources.push(entry.into_path());
            }
        }

        let manifest = Manifest {
            session_id: Uuid::new_v4(),
            transfer_name: files
                .first()
                .context("没有可发送的文件")?
                .relative_path
                .clone(),
            files,
            total_bytes,
        };
        Ok((manifest, sources))
    }
}
