pub mod manifest;
pub mod writer;

pub use manifest::ManifestBuilder;

// The wire format always uses '/' on both platforms. Check the individual
// components before joining any untrusted name onto the receive directory.
fn validate_relative_path(path: &str) -> anyhow::Result<()> {
    for part in path.split('/') {
        anyhow::ensure!(
            !matches!(part, "" | "." | "..") && !part.contains(['\\', ':', '\0']),
            "无效的文件路径：{path}"
        );
        #[cfg(windows)]
        anyhow::ensure!(
            !part.ends_with([' ', '.']) && !part.contains(['<', '>', '"', '|', '?', '*']),
            "Windows 不支持此文件名：{part}"
        );
    }
    Ok(())
}

fn numbered_path(path: &std::path::Path, suffix: u64, is_dir: bool) -> std::path::PathBuf {
    let mut name = if is_dir {
        path.file_name()
    } else {
        path.file_stem()
    }
    .unwrap_or_default()
    .to_os_string();
    name.push(format!(" ({suffix})"));
    if !is_dir {
        if let Some(ext) = path.extension() {
            name.push(".");
            name.push(ext);
        }
    }
    path.with_file_name(name)
}
