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
