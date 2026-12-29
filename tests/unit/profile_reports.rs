use super::*;

#[test]
fn restores_the_first_file_if_the_second_install_fails() -> Result<()> {
    struct Scratch(PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    let root = std::env::var_os("WATT_TEST_SCRATCH")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let path = root.join(format!("watt-report-pair-{}", std::process::id()));
    fs::create_dir(&path)?;
    let scratch = Scratch(path);
    let dir = &scratch.0;
    let pb = dir.join("profile.pb");
    let json = dir.join("profile.json");
    fs::write(&json, b"earlier json")?;
    for prior in [false, true] {
        if prior {
            fs::write(&pb, b"earlier pprof")?;
        }
        for fail_first in [false, true] {
            let first = Pending::stage(&pb, b"new pprof")?;
            let second = Pending::stage(&json, b"new json")?;
            let failed = if fail_first { &first } else { &second };
            // Both writes and permission checks succeeded. Force one
            // rename to fail without changing either previous destination.
            fs::remove_file(&failed.file)?;
            let error = first.publish(&second).unwrap_err();
            assert!(error
                .to_string()
                .contains(&failed.path.display().to_string()));
            assert_eq!(fs::read(&json)?, b"earlier json");
            if prior {
                assert_eq!(fs::read(&pb)?, b"earlier pprof");
            } else {
                assert!(!pb.try_exists()?);
            }
        }
    }
    assert_eq!(fs::read_dir(dir)?.count(), 2);
    Ok(())
}
