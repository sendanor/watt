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
