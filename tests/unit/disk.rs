use super::*;

#[test]
fn quota_failures_preserve_bytes_and_release_space_after_truncation() -> Result<()> {
    let mut disk = Disk::new(Path::new("unused"))?;
    for name in ["a", "b", "c", "d"] {
        disk.insert(name, vec![1; MAX_FILE])?;
    }
    disk.insert("e", Vec::new())?;
    assert!(disk.write("e", 0, &[2]).is_err());
    assert!(disk.insert("e", vec![2]).is_err());
    assert_eq!(disk.used, MAX_DATA);
    assert!(disk.get("e")?.is_empty());
    disk.insert("a", Vec::new())?;
    assert!(disk.write("b", MAX_FILE, &[2]).is_err());
    assert!(disk.write("e", usize::MAX, &[2]).is_err());
    disk.write("e", 2, &[2])?;
    assert_eq!(disk.get("e")?, &[0, 0, 2]);
    assert_eq!(disk.used, MAX_DATA - MAX_FILE + 3);
    Ok(())
}

#[test]
fn full_directory_allows_replacement_only() -> Result<()> {
    let mut disk = Disk::new(Path::new("unused"))?;
    for i in 0..MAX_FILES {
        disk.insert(&i.to_string(), Vec::new())?;
    }
    assert!(disk.insert("new", vec![1]).is_err());
    disk.insert("0", vec![42])?;
    assert_eq!(disk.files.len(), MAX_FILES);
    assert_eq!(disk.get("0")?, &[42]);
    Ok(())
}

#[test]
fn selective_reads_and_publication_have_bounded_payload_io() -> Result<()> {
    for indexed in [true, false] {
        if !indexed && !cfg!(unix) {
            continue;
        }
        let path =
            std::env::temp_dir().join(format!("watt-range-{}-{indexed}", std::process::id()));
        let mut disk = Disk::new(&path)?;
        disk.directory = !indexed;
        disk.indexed = indexed.then_some(0);
        disk.insert("main.watt", b"(module)\n".to_vec())?;
        disk.insert("cold.watt", vec![32; 1 << 20])?;
        disk.insert("cold.bin", vec![42; 1 << 20])?;
        disk.publish()?;
        PAYLOAD_BYTES.set(0);
        let mut left = Disk::open(&path)?;
        let mut right = Disk::open(&path)?;
        assert_eq!(left.revision()?, right.revision()?);
        assert_eq!(left.entries("").len(), 3);
        assert_eq!(left.sources("").len(), 2);
        assert_eq!(PAYLOAD_BYTES.get(), 0);
        assert_eq!(left.get("main.watt")?, b"(module)\n");
        assert_eq!(left.clone().get("main.watt")?, b"(module)\n");
        assert_eq!(PAYLOAD_BYTES.get(), 9);
        left.insert("output", vec![1])?;
        left.publish()?;
        assert!(PAYLOAD_BYTES.get() <= 10);
        right.insert("stale", vec![2])?;
        assert!(right.publish().is_err());
        let disk = Disk::open(&path)?;
        assert!(!disk.exists("stale"));
        PAYLOAD_BYTES.set(0);
        let mut bytes = [0; 11];
        assert_eq!(disk.read_at("cold.bin", 900_000, &mut bytes)?, 11);
        assert_eq!(bytes, [42; 11]);
        assert_eq!(disk.read_at("cold.bin", 1 << 20, &mut bytes)?, 0);
        assert_eq!(PAYLOAD_BYTES.get(), if indexed { 65536 } else { 11 });
        assert_eq!(disk.read_at("cold.bin", 900_011, &mut bytes)?, 11);
        assert_eq!(PAYLOAD_BYTES.get(), if indexed { 65536 } else { 22 });
        assert_eq!(disk.read_at("cold.bin", 65530, &mut bytes)?, 11);
        assert_eq!(bytes, [42; 11]);
        assert_eq!(PAYLOAD_BYTES.get(), if indexed { 3 * 65536 } else { 33 });
        drop(disk);
        let mut parent = Disk::open(&path)?;
        parent.insert("mount/data", vec![7; 32])?;
        parent.publish()?;
        let mut parent = Disk::open(&path)?;
        let mut child = parent.subtree("mount")?;
        let digest = Sha256::digest([7; 32]);
        child.insert("data", digest.to_vec())?;
        parent.commit_subtree("mount", child)?;
        parent.publish()?;
        assert_eq!(Disk::open(&path)?.get("mount/data")?, digest.as_slice());
        if indexed {
            let mut active = Disk::open(&path)?;
            let mut stale = active.clone();
            let size = fs::metadata(&path)?.len();
            active.checkpoint("main.watt", b"(module)\n")?;
            assert_eq!(fs::metadata(&path)?.len(), size);
            active.insert("cold.bin", vec![42; 1 << 20])?;
            active.insert("new", vec![1])?;
            active.publish()?;
            assert!(fs::metadata(&path)?.len() < size + 65536);
            stale.insert("main.watt", b"(module)\n".to_vec())?;
            assert!(stale.publish().is_err());
            fs::remove_file(path)?;
        } else {
            fs::remove_dir_all(path)?;
        }
    }
    Ok(())
}

#[test]
fn indexed_range_edits_detach_the_staged_copy_and_predict_the_published_revision() -> Result<()> {
    let path = std::env::temp_dir().join(format!("watt-detach-{}", std::process::id()));
    let mut image = Disk::new(&path)?;
    image.indexed = Some(0);
    image.insert("file", b"price=5\n".to_vec())?;
    image.publish()?;

    let original = Disk::open(&path)?;
    let mut staged = original.clone();
    staged.write("file", 6, b"7")?;
    assert_eq!(staged.get("file")?, b"price=7\n");
    assert_eq!(original.get("file")?, b"price=5\n");
    let preview = staged.revision()?;
    assert_ne!(preview, original.revision()?);
    assert_eq!(Disk::open(&path)?.revision()?, original.revision()?);
    staged.publish()?;
    let reopened = Disk::open(&path)?;
    assert_eq!(reopened.revision()?, preview);
    assert_eq!(reopened.get("file")?, b"price=7\n");
    assert_eq!(original.get("file")?, b"price=5\n");
    drop((original, reopened));
    fs::remove_file(path)?;
    Ok(())
}

#[test]
fn checkpoints_publish_only_clean_current_disks_in_all_formats() -> Result<()> {
    for format in ["portable", "indexed", "directory"] {
        let path =
            std::env::temp_dir().join(format!("watt-checkpoint-{}-{format}", std::process::id()));
        let mut disk = Disk::new(&path)?;
        disk.directory = format == "directory";
        disk.indexed = (format == "indexed").then_some(0);
        disk.insert("source.watt", b"(module)".to_vec())?;
        disk.directory_change("empty", true)?;
        let error = disk.checkpoint("session", b"uncommitted").unwrap_err();
        assert_eq!(
            error.to_string(),
            "save pending disk edits before starting a session"
        );
        assert!(!disk.exists("session"));
        disk.publish()?;

        let mut active = Disk::open(&path)?;
        let mut stale = active.clone();
        let initial_revision = active.revision()?;
        let mut without_directory = active.clone();
        without_directory.directory_change("empty", false)?;
        assert_ne!(without_directory.revision()?, initial_revision);
        assert!(active.checkpoint("../session", b"invalid").is_err());
        assert_eq!(active.revision()?, initial_revision);

        active.checkpoint("session", b"committed")?;
        assert_ne!(active.revision()?, initial_revision);
        let error = stale.checkpoint("session", b"stale").unwrap_err();
        assert_eq!(error.to_string(), "disk changed during execution");
        let reopened = Disk::open(&path)?;
        assert_eq!(reopened.revision()?, active.revision()?);
        assert_eq!(reopened.get("session")?, b"committed");
        assert_eq!(reopened.get("source.watt")?, b"(module)");
        assert!(reopened.is_dir("empty"));
        drop((active, stale, reopened, without_directory));
        if format == "directory" {
            fs::remove_dir_all(path)?;
        } else {
            fs::remove_file(path)?;
        }
    }
    Ok(())
}

#[test]
#[should_panic(expected = "local files must be imported before publication")]
fn indexed_revision_rejects_unimported_directory_entries() {
    // A directory version is not a digest of indexed storage blocks.
    let mut disk = Disk::new(Path::new("unused")).unwrap();
    disk.files.insert(
        "file".to_owned(),
        Payload::local(Path::new("unused"), "file", 0, [0; 32]),
    );
    indexed::revision(&disk);
}
