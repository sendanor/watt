use super::*;

#[test]
fn interrupted_reader_fails_closed_until_the_image_is_reopened() -> Result<()> {
    let path = std::env::temp_dir().join(format!("watt-reader-{}", std::process::id()));
    let mut image = Disk::new(&path)?;
    image.indexed = Some(0);
    image.insert("price", b"42".to_vec())?;
    image.publish()?;

    let disk = Disk::open(&path)?;
    let Payload::Indexed(entry) = &disk.files["price"] else {
        panic!("expected an indexed file");
    };
    let mut bytes = [0; 2];
    assert_eq!(disk.read_at("price", 0, &mut bytes)?, 2);
    assert_eq!(&bytes, b"42");

    // Interrupt a reader while it owns the shared block cache. A second
    // descriptor must fail even when the requested block is already cached.
    let second = disk.clone();
    let interrupted = std::panic::catch_unwind(|| {
        let _reader = entry.file.lock().unwrap();
        panic!("reader interrupted");
    });
    assert!(interrupted.is_err());
    bytes.fill(0);
    let error = second.read_at("price", 0, &mut bytes).unwrap_err();
    assert_eq!(error.root_cause().to_string(), "image unavailable");
    assert_eq!(bytes, [0; 2]);
    drop((disk, second));
    assert_eq!(Disk::open(&path)?.get("price")?, b"42");
    fs::remove_file(path)?;
    Ok(())
}
