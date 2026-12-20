use super::*;

#[test]
fn competing_save_preserves_the_new_revision_and_releases_the_lock() -> Result<()> {
    let path = std::env::temp_dir().join(format!("watt-revision-{}.wat", std::process::id()));
    fs::File::create_new(&path)?.write_all(b"new")?;
    let result = save(&path, "old", "stale");
    assert!(result.unwrap_err().to_string().contains("STALE_REVISION"));
    assert_eq!(fs::read(&path)?, b"new");
    save(&path, "new", "updated")?;
    assert_eq!(fs::read(&path)?, b"updated");
    fs::remove_file(path)?;
    Ok(())
}
