use std::fs;

use landrop_fs::{writer::FileWriter, ManifestBuilder};
use landrop_protocol::{FileEntry, Manifest};
use tempfile::tempdir;
use uuid::Uuid;

fn manifest_for(name: &str, size: u64) -> Manifest {
    Manifest {
        session_id: Uuid::new_v4(),
        transfer_name: name.to_string(),
        files: vec![FileEntry {
            file_id: Uuid::new_v4(),
            relative_path: name.to_string(),
            size,
            is_dir: false,
        }],
        total_bytes: size,
    }
}

#[test]
fn same_basename_retains_the_selected_sources() {
    let source = tempdir().unwrap();
    let a = source.path().join("a");
    let b = source.path().join("b");
    fs::create_dir(&a).unwrap();
    fs::create_dir(&b).unwrap();
    let paths = vec![a.join("report..txt"), b.join("report..txt")];
    fs::write(&paths[0], "Alice").unwrap();
    fs::write(&paths[1], "Bob").unwrap();

    let (manifest, sources) = ManifestBuilder::build_with_sources(&paths).unwrap();
    assert_eq!(sources, paths);
    assert_eq!(manifest.files[0].relative_path, "report..txt");
    assert_eq!(manifest.files[1].relative_path, "report. (1).txt");
    assert_eq!(manifest.total_bytes, 8);
}

#[tokio::test]
async fn empty_files_and_empty_directories_survive_in_distinct_roots() {
    let source = tempdir().unwrap();
    let dest = tempdir().unwrap();
    let first = source.path().join("a/docs");
    let second = source.path().join("b/docs");
    fs::create_dir_all(first.join("empty")).unwrap();
    fs::create_dir_all(&second).unwrap();
    fs::write(second.join("0.txt"), []).unwrap();

    let (manifest, sources) =
        ManifestBuilder::build_with_sources(&[first.clone(), second.clone()]).unwrap();
    assert_eq!(
        sources,
        [
            first.clone(),
            first.join("empty"),
            second.clone(),
            second.join("0.txt")
        ]
    );
    let mut writer = FileWriter::new(dest.path().into());
    writer.prepare_manifest(&manifest).await.unwrap();
    writer.finalize_all().await.unwrap();
    assert!(dest.path().join("docs/empty").is_dir());
    assert_eq!(
        fs::read(dest.path().join("docs (1)/0.txt")).unwrap().len(),
        0
    );
}

#[tokio::test]
async fn interruption_removes_temporary_data_and_retry_never_overwrites() {
    let dest = tempdir().unwrap();
    let manifest = manifest_for("notes..txt", 3);
    let id = manifest.files[0].file_id;
    {
        let mut writer = FileWriter::new(dest.path().into());
        writer.prepare_manifest(&manifest).await.unwrap();
        writer.write_chunk_at(id, 0, b"a").await.unwrap();
        assert!(writer.write_chunk_at(id, 2, b"b").await.is_err());
        assert!(writer.finalize_file(id).await.is_err());
        assert!(!dest.path().join("notes..txt").exists());
    }
    assert_eq!(fs::read_dir(dest.path()).unwrap().count(), 0);

    let mut writer = FileWriter::new(dest.path().into());
    writer.prepare_manifest(&manifest).await.unwrap();
    writer.write_chunk_at(id, 0, b"abc").await.unwrap();
    fs::write(dest.path().join("notes..txt"), b"old").unwrap();
    writer.finalize_file(id).await.unwrap();
    assert_eq!(fs::read(dest.path().join("notes..txt")).unwrap(), b"old");
    assert_eq!(
        fs::read(dest.path().join("notes. (1).txt")).unwrap(),
        b"abc"
    );
}

#[tokio::test]
async fn no_files_opened_while_awaiting_the_first_chunk() {
    let dest = tempdir().unwrap();
    let mut manifest = manifest_for("first.txt", 0);
    for idx in 0..2048 {
        manifest.files.push(FileEntry {
            file_id: Uuid::new_v4(),
            relative_path: format!("{idx}.txt"),
            size: 0,
            is_dir: false,
        });
    }
    let mut writer = FileWriter::new(dest.path().into());
    writer.prepare_manifest(&manifest).await.unwrap();
    assert_eq!(fs::read_dir(dest.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn invalid_paths_and_manifests_are_rejected_before_writing() {
    let dest = tempdir().unwrap();
    let mut writer = FileWriter::new(dest.path().into());
    let absolute = dest.path().join("file.txt");
    for name in [
        "",
        "../x",
        "folder/../x",
        "./x",
        "a//b",
        "a/",
        r"C:\file",
        r"..\x",
        "x:stream",
        "/x",
        absolute.to_str().unwrap(),
    ] {
        assert!(
            writer
                .prepare_manifest(&manifest_for(name, 0))
                .await
                .is_err(),
            "{name}"
        );
    }
    let mut invalid = manifest_for("data/a", 0);
    invalid.files.push(invalid.files[0].clone());
    assert!(writer.prepare_manifest(&invalid).await.is_err());
    invalid.files.pop();
    invalid.total_bytes = 1;
    assert!(writer.prepare_manifest(&invalid).await.is_err());
    assert_eq!(fs::read_dir(dest.path()).unwrap().count(), 0);
}

#[cfg(unix)]
#[tokio::test]
async fn links_are_not_followed_while_sending_or_receiving() {
    use std::os::unix::fs::symlink;
    let dest = tempdir().unwrap();
    let outside = tempdir().unwrap();
    let link = dest.path().join("link");
    symlink(outside.path(), &link).unwrap();
    assert!(ManifestBuilder::build(&[link]).is_err());
    assert!(ManifestBuilder::build(&[dest.path().into()]).is_err());
    let mut writer = FileWriter::new(dest.path().into());
    assert!(writer
        .prepare_manifest(&manifest_for("link/sub/file", 0))
        .await
        .is_err());
    assert!(!outside.path().join("sub").exists());
}
