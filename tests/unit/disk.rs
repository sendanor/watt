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
