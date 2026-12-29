use super::*;

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Result<Self> {
        let id = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("watt-test-cache-{}-{id}", std::process::id()));
        std::fs::create_dir(&path)?;
        Ok(Self(path))
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn discard_preserves_a_directory_at_the_entry_path() -> Result<()> {
    let store = Workspace::new()?;
    let cache = Cache::open(&store.0, &store.0.join("project"), 4096, DIRECTORY)?;
    let entry = store
        .0
        .join(DIRECTORY)
        .join(format!("{}.entry", "00".repeat(32)));
    std::fs::create_dir(&entry)?;
    let marker = entry.join("keep");
    std::fs::write(&marker, b"preserve me")?;

    let error = cache.discard(&[0; 32]).unwrap_err();
    assert_eq!(
        error.downcast_ref::<std::io::Error>().unwrap().kind(),
        std::io::ErrorKind::IsADirectory
    );
    assert_eq!(std::fs::read(marker)?, b"preserve me");
    Ok(())
}

#[test]
fn only_deterministic_passes_can_be_reused_and_verified() -> Result<()> {
    use std::fs;

    let store = Workspace::new()?;
    let project = store.0.join("project");
    fs::create_dir(&project)?;
    let mut options = Options {
        base: Some(store.0.clone()),
        budget: 4096,
        verify: false,
        bypass: false,
    };
    let suite = wat::parse_str(
        r#"(module
        (import "target" "ready" (func $ready (result i32)))
        (func (export "test_ready") (result i32) call $ready))"#,
    )?;
    let target = |body: &str| {
        wat::parse_str(format!(
            r#"(module (func (export "ready") (result i32) {body}))"#
        ))
    };
    let float = target("f32.const 1 f32.const 1 f32.eq")?;
    let yes = target("i32.const 1")?;
    let no = target("i32.const 0")?;
    let namespace = store.0.join(DIRECTORY);
    let vector = target("v128.const i32x4 1 2 3 4 i32x4.extract_lane 0")?;
    assert_eq!(options.run(&store.0, &project, &suite, &vector)?, 0);
    assert!(!namespace.exists());
    assert_eq!(options.run(&store.0, &project, &suite, &float)?, 0);
    assert!(!namespace.exists());

    let pass = key(&suite, &yes);
    assert_eq!(options.run(&store.0, &project, &suite, &yes)?, 0);
    let cache = Cache::open(&store.0, &project, options.budget, DIRECTORY)?;
    assert_eq!(cache.load(&pass)?.as_deref(), Some(PASSED));
    assert_eq!(options.run(&store.0, &project, &suite, &no)?, 1);
    assert_eq!(cache.load(&key(&suite, &no))?, None);

    // Reusing the pass must reclaim an interrupted access probe.
    let probe = namespace.join("access");
    fs::write(&probe, b"")?;
    assert_eq!(options.run(&store.0, &project, &suite, &yes)?, 0);
    assert!(!probe.exists());
    options.verify = true;
    assert_eq!(options.run(&store.0, &project, &suite, &yes)?, 0);
    assert_eq!(cache.load(&pass)?.as_deref(), Some(PASSED));
    Ok(())
}

#[test]
fn cache_open_and_publish_errors_preserve_fresh_verdicts() -> Result<()> {
    use std::fs;

    let store = Workspace::new()?;
    let project = store.0.join("project");
    fs::create_dir(&project)?;
    let file = store.0.join("file");
    fs::write(&file, b"keep")?;
    let mut options = Options {
        base: Some(file.clone()),
        budget: 4096,
        verify: false,
        bypass: false,
    };
    let target = wat::parse_str("(module)")?;
    let fail = wat::parse_str(r#"(module (func (export "test_wrong") (result i32) i32.const 0))"#)?;
    assert_eq!(options.run(&file, &project, &fail, &target)?, 1);
    assert_eq!(fs::read(&file)?, b"keep");

    // A directory in the unpublished slot blocks writes even when privileged.
    options.base = Some(store.0.clone());
    let cache = Cache::open(&store.0, &project, options.budget, DIRECTORY)?;
    let pending = store.0.join(DIRECTORY).join("pending");
    fs::create_dir(&pending)?;
    let suite = wat::parse_str(r#"(module (func (export "test_ok") (result i32) i32.const 1))"#)?;
    let pass = key(&suite, &target);
    assert_eq!(options.run(&store.0, &project, &suite, &target)?, 0);
    assert_eq!(cache.load(&pass)?, None);

    fs::remove_dir(&pending)?;
    assert_eq!(options.run(&store.0, &project, &suite, &target)?, 0);
    assert_eq!(cache.load(&pass)?.as_deref(), Some(PASSED));
    Ok(())
}

#[test]
fn verification_discards_a_passing_record_if_the_fresh_test_fails() -> Result<()> {
    let store = Workspace::new()?;
    let project = store.0.join("project");
    std::fs::create_dir(&project)?;
    let suite = wat::parse_str("(module (func (export \"test_wrong\") (result i32) i32.const 0))")?;
    let target = wat::parse_str("(module)")?;
    let key = key(&suite, &target);
    let options = Options {
        base: Some(store.0.clone()),
        budget: 4096,
        verify: true,
        bypass: false,
    };
    let cache = Cache::open(&store.0, &project, options.budget, DIRECTORY)?;
    cache.store(&key, PASSED)?;
    assert_eq!(options.run(&store.0, &project, &suite, &target)?, 1);
    assert_eq!(cache.load(&key)?, None);
    Ok(())
}

#[test]
fn build_recovery_never_reuses_a_failed_or_replaced_record() -> Result<()> {
    use crate::build_cache::Options as Build;
    use std::fs;

    let store = Workspace::new()?;
    let project = store.0.join("project");
    fs::create_dir(&project)?;
    let base = store.0.join("cache");
    let namespace = base.join("watt-build-v1");
    let record = namespace.join(format!("{}.entry", "00".repeat(32)));
    let enabled = |verify| Build::Enabled {
        base: base.clone(),
        budget: 4096,
        verify,
    };
    let build = |mode: Build, bytes: &[u8], replace: bool| {
        mode.record(
            &project,
            [0; 32],
            |bytes| !bytes.is_empty(),
            || {
                if replace {
                    // The lock is released during compilation. Simulate a
                    // concurrent writer replacing the record with a directory.
                    fs::remove_file(&record)?;
                    fs::create_dir(&record)?;
                    fs::write(record.join("keep"), b"other")?;
                }
                Ok(bytes.to_vec())
            },
        )
    };
    let fresh = |mode| build(mode, b"fresh", false);
    assert_eq!(fresh(enabled(false))?, b"fresh"); // absent base
    fs::create_dir(&base)?;
    assert!(build(enabled(false), b"", false)?.is_empty());
    assert!(!record.exists());
    assert_eq!(build(enabled(false), b"first", false)?, b"first");
    assert_eq!(fresh(Build::Disabled { explicit: true })?, b"fresh");
    assert_eq!(fresh(enabled(false))?, b"first");
    assert_eq!(build(enabled(true), b"first", false)?, b"first");

    for path in [namespace.join("access"), namespace.join("lock")] {
        if path.exists() {
            fs::remove_file(&path)?;
        }
        fs::create_dir(&path)?;
        assert_eq!(fresh(enabled(false))?, b"fresh");
        fs::remove_dir(&path)?;
    }
    let mismatch = "verification mismatch";
    assert!(fresh(enabled(true))
        .unwrap_err()
        .to_string()
        .contains(mismatch));
    assert_eq!(build(enabled(false), b"unused", false)?, b"fresh");
    let error = build(enabled(true), b"changed", true).unwrap_err();
    assert!(error.to_string().contains(mismatch));
    assert_eq!(fresh(enabled(false))?, b"fresh");
    assert!(!namespace.join("pending").exists());
    assert_eq!(fs::read(record.join("keep"))?, b"other");
    Ok(())
}

#[test]
fn storage_rejects_an_unusable_directory_and_respects_its_budget() -> Result<()> {
    let store = Workspace::new()?;
    let project = store.0.join("project");
    std::fs::create_dir(&project)?;
    let disabled = crate::build_cache::Options::Disabled { explicit: true };
    assert_eq!(
        disabled.record(&project, [0; 32], |_| true, || Ok(vec![1]))?,
        [1]
    );
    let base_file = store.0.join("file");
    std::fs::write(&base_file, b"unrelated file")?;
    assert!(Cache::open(&base_file, &project, 4096, DIRECTORY).is_err());

    let key = [0; 32];
    let cache = Cache::open(&store.0, &project, 1, DIRECTORY)?;
    cache.store(&key, PASSED)?;
    assert_eq!(cache.load(&key)?, None);

    let namespace = store.0.join(DIRECTORY);
    std::fs::remove_file(namespace.join("lock"))?;
    std::fs::remove_dir(&namespace)?;
    assert!(cache.load(&key).is_err());
    Ok(())
}

#[cfg(unix)]
#[test]
fn readonly_namespace_bypasses_hits_and_invalidates_writable_records() -> Result<()> {
    use std::{fs, os::unix::fs::PermissionsExt};
    let store = Workspace::new()?;
    let project = store.0.join("project");
    fs::create_dir(&project)?;
    let key = [1; 32];
    let cache = Cache::open(&store.0, &project, 4096, DIRECTORY)?;
    cache.store(&key, PASSED)?;
    let record = store.0.join(DIRECTORY).join(format!(
        "{:x}.entry",
        sha2::digest::Output::<Sha256>::from(key)
    ));
    fs::set_permissions(&record, fs::Permissions::from_mode(0o400))?;
    assert!(cache.check_writable(&key).is_err());
    fs::set_permissions(&record, fs::Permissions::from_mode(0o600))?;
    let namespace = store.0.join(DIRECTORY);
    let permissions = fs::metadata(&namespace)?.permissions();
    fs::set_permissions(&namespace, fs::Permissions::from_mode(0o500))?;
    let result = (|| -> Result<()> {
        // Privileged runs can still write through a read-only mode.
        if cache.check_writable(&key).is_err() {
            ensure!(cache.load(&key)?.as_deref() == Some(PASSED));
            cache.discard(&key)?;
            ensure!(cache.load(&key)?.is_none());
        } else {
            cache.discard(&key)?;
        }
        Ok(())
    })();
    fs::set_permissions(&namespace, permissions)?;
    result?;
    assert_eq!(cache.load(&key)?, None);
    Ok(())
}

#[cfg(unix)]
#[test]
fn restoring_only_directory_access_cannot_revive_a_read_only_pass() -> Result<()> {
    use std::{fs, os::unix::fs::PermissionsExt};

    let store = Workspace::new()?;
    let project = store.0.join("project");
    fs::create_dir(&project)?;
    let suite = wat::parse_str("(module (func (export \"test_wrong\") (result i32) i32.const 0))")?;
    let target = wat::parse_str("(module)")?;
    let key = key(&suite, &target);
    let mut options = Options {
        base: Some(store.0.clone()),
        budget: 4096,
        verify: true,
        bypass: false,
    };
    let cache = Cache::open(&store.0, &project, options.budget, DIRECTORY)?;
    cache.store(&key, PASSED)?;
    let namespace = store.0.join(DIRECTORY);
    let record = fs::read_dir(&namespace)?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .find(|path| path.extension().is_some_and(|ext| ext == "entry"))
        .context("missing cached pass")?;
    fs::set_permissions(&record, fs::Permissions::from_mode(0o400))?;
    let permissions = fs::metadata(&namespace)?.permissions();
    fs::set_permissions(&namespace, fs::Permissions::from_mode(0o500))?;
    let verified = options.run(&store.0, &project, &suite, &target);
    fs::set_permissions(&namespace, permissions)?;
    assert_eq!(verified?, 1);
    options.verify = false;
    assert_eq!(options.run(&store.0, &project, &suite, &target)?, 1);
    Ok(())
}

#[test]
fn relaxed_simd_never_reuses_a_pass_even_if_a_receipt_exists() -> Result<()> {
    let store = Workspace::new()?;
    let project = store.0.join("project");
    std::fs::create_dir(&project)?;
    let options = Options {
        base: Some(store.0.clone()),
        budget: 4096,
        verify: false,
        bypass: false,
    };
    let suite = wat::parse_str("(module (func (export \"test_ok\") (result i32) i32.const 1))")?;
    let relaxed = wat::parse_str(include_str!("../relaxed-simd/swizzle.wat.txt"))?;
    assert!(deterministic_suite(&suite, &relaxed).is_none());
    assert!(deterministic_suite(&relaxed, &suite).is_none());
    let cache = Cache::open(&store.0, &project, options.budget, DIRECTORY)?;
    let receipt = key(&suite, &relaxed);
    cache.store(&receipt, PASSED)?;
    assert_eq!(cache.load(&receipt)?.as_deref(), Some(PASSED));
    // A planted pass cannot bypass the default disabled execution profile.
    assert!(options.run(&store.0, &project, &suite, &relaxed).is_err());
    Ok(())
}
