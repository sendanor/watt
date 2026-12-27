use std::{
    fs, io,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};

pub struct Project(pub PathBuf);

impl Project {
    pub fn new(name: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);

        // Coverage owns a locked run directory. Its EXIT trap also collects
        // projects whose test process never reached Drop.
        let base = std::env::var_os("WATT_TEST_SCRATCH")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_TARGET_TMPDIR")));
        assert!(base.is_absolute());
        assert!(!name.contains(std::path::is_separator));
        fs::create_dir_all(&base).unwrap();
        let pid = std::process::id();
        loop {
            let serial = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = base.join(format!("{pid}-{name}-{serial}"));
            // Reserve in one step. Never adopt a stale PID's directory,
            // a symlink or a project still owned by another test.
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => panic!("create test project {}: {error}", path.display()),
            }
        }
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}
