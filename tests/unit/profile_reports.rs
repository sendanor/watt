use super::*;

struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn scratch(name: &str) -> Result<Scratch> {
    let root = std::env::var_os("WATT_TEST_SCRATCH")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let path = root.join(format!("watt-report-{name}-{}", std::process::id()));
    fs::create_dir(&path)?;
    Ok(Scratch(path))
}

#[test]
fn restores_the_first_file_if_the_second_install_fails() -> Result<()> {
    let scratch = scratch("pair")?;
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

#[test]
fn benchmark_v2_aborted_stream_preserves_the_previous_report() -> Result<()> {
    let scratch = scratch("stream")?;
    let dir = &scratch.0;
    let path = dir.join("benchmark.json");
    let prior = br#"{"sentinel":-1}"#;
    for replace in [false, true] {
        if replace {
            fs::write(&path, prior)?;
        }
        let error = stream(&path, |out| {
            out.write_all(br#"{"runtime":["#)?;
            out.flush()?;
            anyhow::bail!("interrupted benchmark report")
        })
        .unwrap_err();
        assert_eq!(error.to_string(), "interrupted benchmark report");
        assert_eq!(fs::read_dir(dir)?.count(), usize::from(replace));
        if replace {
            assert_eq!(fs::read(&path)?, prior);
        }
    }
    Ok(())
}

#[test]
fn rejects_a_write_to_a_directory_with_the_requested_destination() -> Result<()> {
    let dir = scratch("destination")?;
    let report = dir.0.join("report.json");
    crate::write(&report, b"saved")?;
    let error = crate::write(&dir.0, b"replacement").unwrap_err();
    assert_eq!(error.to_string(), format!("write {}", dir.0.display()));
    assert_eq!(fs::read(report)?, b"saved");
    Ok(())
}

#[test]
fn refuses_to_replace_an_existing_recovery_copy() -> Result<()> {
    let dir = scratch("preserve")?;
    let pb = dir.0.join("profile.pb");
    let json = dir.0.join("profile.json");
    fs::write(&pb, b"old pprof")?;
    fs::write(&json, b"old json")?;
    let first = Pending::stage(&pb, b"new pprof")?;
    let second = Pending::stage(&json, b"new json")?;
    // A competing reservation cannot displace the first writer.
    let collision = Pending::stage(&pb, b"other").err().unwrap();
    assert_eq!(collision.to_string(), format!("reserve {}", pb.display()));
    let prior = first.directory.join("previous");
    fs::write(&prior, b"recovery")?;
    let error = first.publish(&second).unwrap_err();
    assert_eq!(error.to_string(), format!("preserve {}", pb.display()));
    drop((first, second));
    assert_eq!(fs::read(&prior)?, b"recovery");
    assert_eq!(fs::read(&pb)?, b"old pprof");
    assert_eq!(fs::read(&json)?, b"old json");

    // Once the owner has retrieved the recovery copy, retry the same pair.
    fs::remove_file(&prior)?;
    fs::remove_dir(prior.parent().unwrap())?;
    {
        let first = Pending::stage(&pb, b"new pprof")?;
        let second = Pending::stage(&json, b"new json")?;
        first.publish(&second)?;
    }
    assert_eq!(fs::read(&pb)?, b"new pprof");
    assert_eq!(fs::read(&json)?, b"new json");
    assert_eq!(fs::read_dir(&dir.0)?.count(), 2);
    Ok(())
}

#[test]
fn reports_both_failures_when_a_new_output_cannot_be_rolled_back() -> Result<()> {
    let dir = scratch("undo")?;
    let pb = dir.0.join("profile.pb");
    let json = dir.0.join("profile.json");
    fs::write(&json, b"old json")?;
    let first = Pending::stage(&pb, b"new pprof")?;
    let second = Pending::stage(&json, b"new json")?;
    // Inject two filesystem faults without racing another writer. The first
    // rename installs a directory, so unlink cannot undo it after the second
    // rename fails. Rollback must never traverse the unexpected directory.
    fs::remove_file(&first.file)?;
    fs::create_dir(&first.file)?;
    fs::write(first.file.join("keep"), b"unrelated")?;
    fs::remove_file(&second.file)?;
    let error = first.publish(&second).unwrap_err().to_string();
    assert!(
        error.starts_with(&format!("write {}", json.display())),
        "{error}"
    );
    assert!(
        error.ends_with(&format!(
            ", restore {} from {}",
            pb.display(),
            first.directory.display()
        )),
        "{error}"
    );
    drop((first, second));
    assert_eq!(fs::read(pb.join("keep"))?, b"unrelated");
    assert_eq!(fs::read(json)?, b"old json");
    Ok(())
}

include!("engine_profile.rs");

#[test]
fn profile_engines_enforce_the_raw_module_profile() -> Result<()> {
    check_engine_profile(&[
        ("profile", &super::super::profile_engine(false)?),
        ("sampling", &super::super::profile_engine(true)?),
    ])
}
