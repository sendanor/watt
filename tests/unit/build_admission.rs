use super::*;
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicUsize, Ordering};

const PIN: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
fn cpu(ids: &[u32]) -> BTreeSet<u32> {
    ids.iter().copied().collect()
}
fn budget() -> Budget {
    Budget {
        cpus: cpu(&[0, 1, 2, 3]),
        memory: 100,
        disk: 100,
        tasks: 8,
        jobs: 32,
    }
}
fn free() -> Available {
    Available {
        cpus: cpu(&[0, 1, 2, 3]),
        memory: 100,
        disk: 100,
        tasks: 8,
    }
}
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        loop {
            let p = PathBuf::from(std::env::var_os("HOME").unwrap())
                .canonicalize()
                .unwrap()
                .join(format!(
                    "watt-admission-{}-{}",
                    std::process::id(),
                    NEXT.fetch_add(1, Ordering::Relaxed)
                ));
            let mut mkdir = fs::DirBuilder::new();
            use std::os::unix::fs::DirBuilderExt;
            mkdir.mode(0o700);
            match mkdir.create(&p) {
                Ok(()) => return Self(p),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => panic!("{e}"),
            }
        }
    }
    fn dir(&self, name: &str) -> PathBuf {
        let p = self.0.join(name);
        fs::create_dir(&p).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o700)).unwrap();
        p
    }
    fn artifact(&self, name: &str) -> PathBuf {
        let p = self.dir(name);
        fs::set_permissions(&p, fs::Permissions::from_mode(0o500)).unwrap();
        p
    }
    fn pool(&self) -> Pool {
        Pool::initialize_new(&self.0.join("ledger"), budget()).unwrap()
    }
    fn light(&self, name: &str, artifact: &Path, cpus: &[u32], memory: u64, disk: u64) -> Claim {
        Claim::isolated(
            cpu(cpus),
            memory,
            disk,
            &[(artifact, PIN)],
            &self.dir(&format!("{name}-scratch")),
            &self.dir(&format!("{name}-profiles")),
        )
        .unwrap()
    }
    fn heavy(&self, name: &str, write: &Path, cpus: &[u32], memory: u64, disk: u64) -> Claim {
        Claim::mutating(
            cpu(cpus),
            memory,
            disk,
            &[],
            &[write],
            &self.dir(&format!("{name}-scratch")),
            &self.dir(&format!("{name}-profiles")),
        )
        .unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn independent_short_test_starts_while_heavy_lease_is_still_active() {
    let f = Fixture::new();
    let a = f.pool();
    let b = Pool::open(&f.0.join("ledger"), budget()).unwrap();
    let cache = f.dir("build-cache");
    let artifact = f.artifact("sealed");
    let heavy = a.submit(f.heavy("heavy", &cache, &[0, 1], 60, 50)).unwrap();
    let mut lease = a.try_start(heavy, &free()).unwrap().unwrap();
    let short = b.submit(f.light("short", &artifact, &[2], 5, 5)).unwrap();
    let mut short_lease = b
        .try_start(short, &free())
        .unwrap()
        .expect("compatible short job must not wait for heavy");
    assert!(a.try_start(heavy, &free()).is_err()); // no duplicate execution
    short_lease.release().unwrap();
    lease.release().unwrap();
}

#[test]
fn mutable_cpu_memory_and_disk_conflicts_are_independent() {
    let f = Fixture::new();
    let p = f.pool();
    let cache = f.dir("cache");
    let artifact = f.artifact("sealed");
    let h = p.submit(f.heavy("heavy", &cache, &[0], 60, 60)).unwrap();
    let mut active = p.try_start(h, &free()).unwrap().unwrap();
    for (name, claim) in [
        ("same-cache", f.heavy("writer", &cache, &[1], 5, 5)),
        ("same-cpu", f.light("cpu", &artifact, &[0], 5, 5)),
        ("ram", f.light("mem", &artifact, &[1], 41, 5)),
        ("disk", f.light("disk", &artifact, &[1], 5, 41)),
    ] {
        let t = p.submit(claim).unwrap();
        assert!(p.try_start(t, &free()).unwrap().is_none(), "{name}");
        p.cancel(t).unwrap();
    }
    let t = p
        .submit(f.light("observed", &artifact, &[2], 5, 5))
        .unwrap();
    for available in [
        Available {
            memory: 64,
            ..free()
        },
        Available { disk: 64, ..free() },
        Available {
            cpus: cpu(&[0, 1, 3]),
            ..free()
        },
    ] {
        assert!(p.try_start(t, &available).unwrap().is_none());
    }
    p.try_start(t, &free()).unwrap().unwrap().release().unwrap();
    active.release().unwrap();
}

#[test]
fn blocked_older_request_keeps_its_resources_without_blocking_a_disjoint_light_job() {
    let f = Fixture::new();
    let p = f.pool();
    let cache = f.dir("cache");
    let artifact = f.artifact("sealed");
    let h = p.submit(f.heavy("active", &cache, &[0], 40, 40)).unwrap();
    let mut active = p.try_start(h, &free()).unwrap().unwrap();
    let older = p.submit(f.heavy("older", &cache, &[1], 60, 60)).unwrap();
    assert!(p.try_start(older, &free()).unwrap().is_none());
    let light = p.submit(f.light("short", &artifact, &[2], 5, 5)).unwrap();
    let mut short = p.try_start(light, &free()).unwrap().unwrap();
    let competing = p.submit(f.light("unfair", &artifact, &[1], 5, 5)).unwrap();
    assert!(p.try_start(competing, &free()).unwrap().is_none());
    active.release().unwrap();
    assert!(p.try_start(competing, &free()).unwrap().is_none()); // older now runnable
    let mut old = p.try_start(older, &free()).unwrap().unwrap();
    assert!(p.cancel(older).is_err());
    old.release().unwrap();
    p.try_start(competing, &free())
        .unwrap()
        .unwrap()
        .release()
        .unwrap();
    short.release().unwrap();
}

#[test]
fn durable_active_record_is_not_erased_by_a_lost_controller_and_corruption_fails_closed() {
    let f = Fixture::new();
    let p = f.pool();
    let cache = f.dir("cache");
    let h = p.submit(f.heavy("lost", &cache, &[0], 20, 20)).unwrap();
    drop(p.try_start(h, &free()).unwrap().unwrap());
    let q = Pool::open(&f.0.join("ledger"), budget()).unwrap();
    let t = q.submit(f.heavy("next", &cache, &[1], 20, 20)).unwrap();
    assert!(q.try_start(t, &free()).unwrap().is_none());
    q.cancel(t).unwrap();
    assert!(q.cancel(h).is_err());
    assert!(Pool::open(
        &f.0.join("ledger"),
        Budget {
            memory: 101,
            ..budget()
        }
    )
    .is_err());
    fs::write(f.0.join("ledger/ledger"), "invalid").unwrap();
    assert!(q.submit(f.heavy("invalid", &cache, &[2], 20, 20)).is_err());
}

#[test]
fn sealed_root_and_resource_identity_are_enforced() {
    let f = Fixture::new();
    let p = f.pool();
    let artifact = f.artifact("sealed");
    let claim = f.light("candidate", &artifact, &[1], 5, 5);
    let t = p.submit(claim).unwrap();
    fs::rename(&artifact, f.0.join("previous")).unwrap();
    let replacement = f.artifact("sealed");
    assert!(p.try_start(t, &free()).is_err());
    p.cancel(t).unwrap();
    fs::set_permissions(&replacement, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(Claim::isolated(
        cpu(&[1]),
        5,
        5,
        &[(&replacement, PIN)],
        &f.dir("scratch"),
        &f.dir("profiles")
    )
    .is_err());
}

#[test]
fn cross_process_worker() {
    let Some(root) = std::env::var_os("WATT_ADMISSION_TEST_CHILD") else {
        return;
    };
    let root = PathBuf::from(root);
    let p = Pool::open(&root.join("ledger"), budget()).unwrap();
    let short = Claim::isolated(
        cpu(&[2]),
        5,
        5,
        &[(&root.join("sealed"), PIN)],
        &root.join("child-scratch"),
        &root.join("child-profiles"),
    )
    .unwrap();
    p.try_start(p.submit(short).unwrap(), &free())
        .unwrap()
        .unwrap()
        .release()
        .unwrap();
    let conflict = Claim::mutating(
        cpu(&[3]),
        5,
        5,
        &[],
        &[&root.join("cache")],
        &root.join("child-scratch"),
        &root.join("child-profiles"),
    )
    .unwrap();
    let ticket = p.submit(conflict).unwrap();
    assert!(p.try_start(ticket, &free()).unwrap().is_none());
    p.cancel(ticket).unwrap();
}

#[test]
fn separate_worker_process_shares_the_host_ledger() {
    let f = Fixture::new();
    let p = f.pool();
    let cache = f.dir("cache");
    f.artifact("sealed");
    f.dir("child-scratch");
    f.dir("child-profiles");
    let ticket = p
        .submit(f.heavy("parent", &cache, &[0, 1], 60, 60))
        .unwrap();
    let mut active = p.try_start(ticket, &free()).unwrap().unwrap();
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    let name = format!(
        "{}::cross_process_worker",
        module_path!().split_once("::").unwrap().1
    );
    command
        .env_clear()
        .env("HOME", std::env::var_os("HOME").unwrap())
        .env("WATT_ADMISSION_TEST_CHILD", &f.0)
        .args([name.as_str(), "--exact"]);
    if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
        command.env("LLVM_PROFILE_FILE", profile);
    }
    // Bound a regression that accidentally retains the ledger lock across
    // the heavy lease. Kill/reap only our direct, test-owned child on timeout.
    command
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = command.spawn().unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(2))
            }
            result => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("admission worker did not finish: {result:?}");
            }
        }
    }
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{} {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("1 passed"));
    assert!(p.try_start(ticket, &free()).is_err());
    active.release().unwrap();
}

#[test]
fn external_cpu_pressure_does_not_make_an_older_disjoint_request_global() {
    let f = Fixture::new();
    let p = f.pool();
    let cache = f.dir("cache");
    let artifact = f.artifact("sealed");
    let old = p.submit(f.heavy("old", &cache, &[0, 1], 70, 70)).unwrap();
    let light = p.submit(f.light("short", &artifact, &[2], 5, 5)).unwrap();
    let pressure = Available {
        cpus: cpu(&[2, 3]),
        memory: 20,
        disk: 20,
        tasks: 8,
    };
    assert!(p.try_start(old, &pressure).unwrap().is_none());
    p.try_start(light, &pressure)
        .unwrap()
        .unwrap()
        .release()
        .unwrap();
    p.try_start(old, &free())
        .unwrap()
        .unwrap()
        .release()
        .unwrap();
}

#[test]
fn simultaneous_worktrees_cannot_admit_the_same_mutable_cache_or_cpu() {
    let f = Fixture::new();
    let a = f.pool();
    let b = Pool::open(&f.0.join("ledger"), budget()).unwrap();
    let cache = f.dir("cache");
    let ta = a.submit(f.heavy("a", &cache, &[0], 5, 5)).unwrap();
    let tb = b.submit(f.heavy("b", &cache, &[1], 5, 5)).unwrap();
    let barrier = std::sync::Barrier::new(2);
    std::thread::scope(|s| {
        let one = s.spawn(|| {
            barrier.wait();
            a.try_start(ta, &free()).unwrap()
        });
        let two = s.spawn(|| {
            barrier.wait();
            b.try_start(tb, &free()).unwrap()
        });
        let one = one.join().unwrap();
        let two = two.join().unwrap();
        assert!(
            one.is_some() && two.is_none(),
            "only older mutable claimant may start"
        );
        one.unwrap().release().unwrap();
    });
    b.try_start(tb, &free())
        .unwrap()
        .unwrap()
        .release()
        .unwrap();
}

#[test]
fn dangling_ledger_symlink_is_not_a_new_pool() {
    let f = Fixture::new();
    let root = f.dir("ledger");
    std::os::unix::fs::symlink("missing", root.join("ledger")).unwrap();
    assert!(Pool::open(&root, budget()).is_err());
    assert_eq!(
        fs::read_link(root.join("ledger")).unwrap(),
        Path::new("missing")
    );
}

#[test]
fn private_profile_directory_must_stay_private_until_admission() {
    let f = Fixture::new();
    let p = f.pool();
    let artifact = f.artifact("sealed");
    let t = p.submit(f.light("short", &artifact, &[2], 5, 5)).unwrap();
    fs::set_permissions(
        f.0.join("short-profiles"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    assert!(p.try_start(t, &free()).is_err());
    p.cancel(t).unwrap();
}

#[test]
fn missing_ledger_or_replaced_gate_cannot_reset_durable_reservations() {
    let f = Fixture::new();
    let p = f.pool();
    let cache = f.dir("cache");
    let t = p.submit(f.heavy("active", &cache, &[0], 5, 5)).unwrap();
    drop(p.try_start(t, &free()).unwrap().unwrap());
    let root = f.0.join("ledger");
    fs::rename(root.join("gate"), root.join("old-gate")).unwrap();
    assert!(Pool::open(&root, budget()).is_err());
    assert!(!root.join("gate").exists());
    let gate = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(root.join("gate"))
        .unwrap();
    drop(gate);
    assert!(Pool::open(&root, budget()).is_err());
    assert!(p.cancel(t).is_err());
    fs::remove_file(root.join("gate")).unwrap();
    fs::rename(root.join("old-gate"), root.join("gate")).unwrap();
    fs::rename(root.join("ledger"), root.join("old-ledger")).unwrap();
    assert!(Pool::open(&root, budget()).is_err());
    assert!(!root.join("ledger").exists());
}

#[test]
fn removing_both_controls_does_not_reset_epoch_or_reauthorize_old_ticket() {
    let f = Fixture::new();
    let p = f.pool();
    let cache = f.dir("cache");
    let old = p.submit(f.heavy("old", &cache, &[0], 5, 5)).unwrap();
    let mut stale_lease = p.try_start(old, &free()).unwrap().unwrap();
    let root = f.0.join("ledger");
    fs::remove_file(root.join("ledger")).unwrap();
    fs::remove_file(root.join("gate")).unwrap();
    assert!(Pool::open(&root, budget()).is_err());
    assert!(Pool::initialize_new(&root, budget()).is_err());
    assert!(!root.join("ledger").exists() && !root.join("gate").exists());
    // Explicit replacement simulates an operator who independently reconciled
    // the old process tree. The old ticket cannot address a new ticket 1.
    fs::rename(&root, f.0.join("retired-ledger")).unwrap();
    let q = Pool::initialize_new(&root, budget()).unwrap();
    let new = q.submit(f.heavy("new", &cache, &[0], 5, 5)).unwrap();
    assert_eq!(old.number, new.number);
    assert_ne!(old.epoch, new.epoch);
    assert!(q.try_start(old, &free()).is_err());
    assert!(q.cancel(old).is_err());
    let mut new_lease = q.try_start(new, &free()).unwrap().unwrap();
    assert!(stale_lease.release().is_err());
    assert!(!stale_lease.released);
    assert!(q.try_start(new, &free()).is_err());
    new_lease.release().unwrap();
}

#[test]
fn moved_active_root_blocks_new_admission_until_explicit_reap_release() {
    let f = Fixture::new();
    let p = f.pool();
    let cache = f.dir("cache");
    let old = p.submit(f.heavy("old", &cache, &[0], 5, 5)).unwrap();
    let mut active = p.try_start(old, &free()).unwrap().unwrap();
    let moved = f.0.join("moved");
    fs::rename(&cache, &moved).unwrap();
    let nested = moved.join("nested");
    fs::create_dir(&nested).unwrap();
    let candidate = p.submit(f.heavy("nested", &nested, &[1], 5, 5)).unwrap();
    assert!(p.try_start(candidate, &free()).is_err());
    // Explicit post-reap release is still allowed even when the active path drifted.
    active.release().unwrap();
    p.try_start(candidate, &free())
        .unwrap()
        .unwrap()
        .release()
        .unwrap();
}

#[test]
fn ledger_ancestor_and_mount_alias_checks_fail_closed() {
    let f = Fixture::new();
    let p = f.pool();
    let root = f.0.join("ledger");
    assert!(p.submit(f.heavy("root", &root, &[0], 5, 5)).is_err());
    let outside = f.dir("sibling");
    let mountpoints = vec![outside.join("nested-bind")];
    assert!(no_nested_mount(&outside, &mountpoints).is_err());
    assert!(no_nested_mount(&root, &mountpoints).is_ok());
    assert_eq!(mount_path("/a\\040b\\134c").unwrap(), Path::new("/a b\\c"));
    assert!(mount_path("/bad\\999").is_err());
    // A real different mount, when present, cannot be declared as an
    // independent resource even if its owner/permissions are otherwise safe.
    let temp = std::env::temp_dir().canonicalize().unwrap();
    if fd_mount_id(&pin_path(&temp).unwrap()).unwrap() != p.mount {
        let external = temp.join(format!("watt-admission-external-{}", std::process::id()));
        let mut dir = fs::DirBuilder::new();
        use std::os::unix::fs::DirBuilderExt;
        dir.mode(0o700);
        dir.create(&external).unwrap();
        let result = Claim::mutating(
            cpu(&[1]),
            5,
            5,
            &[],
            &[&external],
            &f.dir("other-scratch"),
            &f.dir("other-profiles"),
        )
        .and_then(|claim| p.submit(claim));
        fs::remove_dir(&external).unwrap();
        assert!(result.is_err());
    }
}

#[test]
fn busy_short_ledger_lock_has_bounded_wait_and_no_mutation() {
    let f = Fixture::new();
    let p = f.pool();
    let cache = f.dir("cache");
    let gate = File::open(f.0.join("ledger/gate")).unwrap();
    gate.lock().unwrap();
    let claim = f.heavy("queued", &cache, &[0], 5, 5);
    let start = std::time::Instant::now();
    let err = p.submit(claim.clone()).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
    assert!(start.elapsed() < std::time::Duration::from_secs(2));
    drop(gate);
    let t = p.submit(claim).unwrap();
    assert_eq!(t.number, 1);
    p.cancel(t).unwrap();
}

#[test]
fn untrusted_ancestor_and_replaced_resource_fail_before_mount_admission() {
    let f = Fixture::new();
    let p = f.pool();
    let parent = f.dir("resource-parent");
    let artifact = parent.join("artifact");
    fs::write(&artifact, b"sealed").unwrap();
    fs::set_permissions(&artifact, fs::Permissions::from_mode(0o400)).unwrap();
    let t = p.submit(f.light("short", &artifact, &[2], 5, 5)).unwrap();
    fs::set_permissions(&parent, fs::Permissions::from_mode(0o777)).unwrap();
    let err = p
        .try_start(t, &free())
        .err()
        .expect("untrusted ancestor must fail");
    assert!(err.to_string().contains("untrusted admission ancestor"));
    fs::set_permissions(&parent, fs::Permissions::from_mode(0o700)).unwrap();
    let old = parent.join("prior");
    let prior_id = id(&fs::metadata(&artifact).unwrap());
    fs::rename(&artifact, &old).unwrap();
    assert!(std::process::Command::new("mkfifo")
        .arg(&artifact)
        .status()
        .unwrap()
        .success());
    assert!(p.try_start(t, &free()).is_err());
    assert!(mount_probe(&artifact, prior_id).is_err());
    p.cancel(t).unwrap();
    fs::remove_file(&artifact).unwrap();
    fs::write(&artifact, b"new").unwrap();
    fs::set_permissions(&artifact, fs::Permissions::from_mode(0o400)).unwrap();
    assert!(mount_probe(&artifact, prior_id).is_err());
}

#[test]
fn fifo_pin_worker() {
    let Some(path) = std::env::var_os("WATT_ADMISSION_FIFO_CHILD") else {
        return;
    };
    let path = PathBuf::from(path);
    use std::os::unix::fs::FileTypeExt;
    // O_PATH must pin even a FIFO for metadata only without a writer. Actual
    // admission rejects its kind, and no-follow pins a symlink as a link.
    let pinned = pin_path(&path).unwrap();
    assert!(pinned.metadata().unwrap().file_type().is_fifo());
    assert!(checked_pin(&path, None).is_err());
    let link = path.with_file_name("fifo-link");
    let pinned = pin_path(&link).unwrap();
    assert!(pinned.metadata().unwrap().file_type().is_symlink());
    assert!(checked_pin(&link, None).is_err());
}

#[test]
fn pinned_fifo_and_symlink_probe_is_bounded_without_io() {
    let f = Fixture::new();
    let fifo = f.0.join("fifo");
    assert!(std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap()
        .success());
    std::os::unix::fs::symlink(&fifo, f.0.join("fifo-link")).unwrap();
    let name = format!(
        "{}::fifo_pin_worker",
        module_path!().split_once("::").unwrap().1
    );
    let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
    cmd.env_clear()
        .env("HOME", std::env::var_os("HOME").unwrap())
        .env("WATT_ADMISSION_FIFO_CHILD", &fifo)
        .args([name.as_str(), "--exact"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
        cmd.env("LLVM_PROFILE_FILE", profile);
    }
    let mut child = cmd.spawn().unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(2))
            }
            result => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("FIFO mount probe blocked: {result:?}");
            }
        }
    }
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{} {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("1 passed"));
}

#[test]
fn release_busy_keeps_the_same_token_and_is_idempotent_after_commit() {
    let f = Fixture::new();
    let p = f.pool();
    let cache = f.dir("cache");
    let ticket = p.submit(f.heavy("active", &cache, &[0], 5, 5)).unwrap();
    let mut lease = p.try_start(ticket, &free()).unwrap().unwrap();
    let gate = File::open(f.0.join("ledger/gate")).unwrap();
    gate.lock().unwrap();
    let error = lease.release().unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
    assert!(!lease.released);
    drop(gate);
    assert!(p.try_start(ticket, &free()).is_err());
    lease.release().unwrap();
    assert!(lease.released);
    lease.release().unwrap();
    assert!(p.try_start(ticket, &free()).is_err());
    let next = p.submit(f.heavy("next", &cache, &[0], 5, 5)).unwrap();
    p.try_start(next, &free())
        .unwrap()
        .unwrap()
        .release()
        .unwrap();
}

#[test]
fn blocked_middle_ticket_cannot_globally_block_disjoint_light_job() {
    let f = Fixture::new();
    let p = f.pool();
    let cache = f.dir("cache");
    let artifact = f.artifact("sealed");
    let running = p.submit(f.heavy("running", &cache, &[0], 30, 30)).unwrap();
    let mut active = p.try_start(running, &free()).unwrap().unwrap();
    let a = p.submit(f.heavy("older-a", &cache, &[1], 40, 40)).unwrap();
    let b = p
        .submit(f.light("middle-b", &artifact, &[1], 10, 10))
        .unwrap();
    let c = p.submit(f.light("light-c", &artifact, &[2], 5, 5)).unwrap();
    assert!(p.try_start(a, &free()).unwrap().is_none());
    assert!(p.try_start(b, &free()).unwrap().is_none());
    let mut light = p
        .try_start(c, &free())
        .unwrap()
        .expect("disjoint light job must not wait behind nominally ready but blocked B");
    assert!(p.try_start(running, &free()).is_err());
    active.release().unwrap();
    assert!(p.try_start(b, &free()).unwrap().is_none());
    let mut older = p.try_start(a, &free()).unwrap().unwrap();
    assert!(p.try_start(b, &free()).unwrap().is_none());
    older.release().unwrap();
    p.try_start(b, &free()).unwrap().unwrap().release().unwrap();
    light.release().unwrap();
}

#[test]
fn eligible_older_jobs_reserve_aggregate_observed_capacity_not_just_pairs() {
    let f = Fixture::new();
    let p = f.pool();
    let artifact = f.artifact("sealed");
    let a = p.submit(f.light("a", &artifact, &[0], 40, 40)).unwrap();
    let b = p.submit(f.light("b", &artifact, &[1], 40, 40)).unwrap();
    let c = p.submit(f.light("c", &artifact, &[2], 40, 40)).unwrap();
    assert!(p.try_start(c, &free()).unwrap().is_none());
    // B may start first since A still fits alongside it. Both older tickets
    // have capacity protected, so C cannot consume their aggregate reservation.
    let mut second = p.try_start(b, &free()).unwrap().unwrap();
    let mut first = p.try_start(a, &free()).unwrap().unwrap();
    assert!(p.try_start(c, &free()).unwrap().is_none());
    first.release().unwrap();
    p.try_start(c, &free()).unwrap().unwrap().release().unwrap();
    second.release().unwrap();
}

#[test]
fn exact_release_retry_after_committed_retirement_does_not_remove_later_ticket() {
    let f = Fixture::new();
    let p = f.pool();
    let cache = f.dir("cache");
    let ticket = p.submit(f.heavy("retired", &cache, &[0], 5, 5)).unwrap();
    let mut lease = p.try_start(ticket, &free()).unwrap().unwrap();
    // Simulate the durable ledger result of an interrupted release after
    // rename but before the controller receives a successful result.
    p.transaction(|ledger| {
        assert!(ledger.entries.remove(&ticket.number).unwrap().active);
        Ok(())
    })
    .unwrap();
    assert!(!lease.released);
    let later = p.submit(f.heavy("later", &cache, &[0], 5, 5)).unwrap();
    let mut active = p.try_start(later, &free()).unwrap().unwrap();
    lease.release().unwrap();
    assert!(lease.released);
    assert!(p.try_start(later, &free()).is_err());
    active.release().unwrap();
}

#[test]
fn blocked_older_and_ranked_eligible_jobs_reserve_joint_future_capacity() {
    let f = Fixture::new();
    let p = f.pool();
    let cache = f.dir("cache");
    let artifact = f.artifact("sealed");
    let h = p
        .submit(f.heavy("running-h", &cache, &[0], 10, 10))
        .unwrap();
    let mut running = p.try_start(h, &free()).unwrap().unwrap();
    let a = p.submit(f.heavy("older-a", &cache, &[1], 70, 10)).unwrap();
    let b = p
        .submit(f.light("eligible-b", &artifact, &[2], 20, 10))
        .unwrap();
    let c = p
        .submit(f.light("later-c", &artifact, &[3], 20, 10))
        .unwrap();
    assert!(p.try_start(a, &free()).unwrap().is_none());
    // H+A conflicts, A+B fits after H exits (90), and pairwise A+C fits
    // (90). C must still wait because A+B+C would exceed 100 and starve B.
    assert!(p.try_start(c, &free()).unwrap().is_none());
    let mut second = p
        .try_start(b, &free())
        .unwrap()
        .expect("B is eligible while H blocks A");
    running.release().unwrap();
    let mut older = p
        .try_start(a, &free())
        .unwrap()
        .expect("A's 70 reserved with active B's 20");
    assert!(p.try_start(c, &free()).unwrap().is_none());
    second.release().unwrap();
    p.try_start(c, &free()).unwrap().unwrap().release().unwrap();
    older.release().unwrap();
}

#[cfg(test)]
#[path = "admission_processes.rs"]
mod processes;

#[test]
fn nonblocking_maintenance_retains_active_and_pending_tokens_on_busy_gate() {
    let f = Fixture::new();
    let p = f.pool();
    let cache = f.dir("cache");
    let artifact = f.artifact("sealed");
    let active = p.submit(f.heavy("active", &cache, &[0], 5, 5)).unwrap();
    let mut lease = p.try_start(active, &free()).unwrap().unwrap();
    let pending = p.submit(f.light("pending", &artifact, &[1], 5, 5)).unwrap();
    let gate = File::open(f.0.join("ledger/gate")).unwrap();
    gate.lock().unwrap();
    assert_eq!(
        lease.release_now().unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    assert!(!lease.released);
    assert_eq!(
        p.cancel_now(pending).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    drop(gate);
    assert!(p.try_start(active, &free()).is_err());
    lease.release_now().unwrap();
    assert!(lease.released);
    p.cancel_now(pending).unwrap();
    assert!(p.try_start(pending, &free()).is_err());
}

#[test]
fn task_slots_are_shared_across_controllers_and_released_after_reaping() {
    let f = Fixture::new();
    let a = f.pool();
    let cache = f.dir("cache");
    let artifact = f.artifact("sealed");
    let heavy = f.heavy("worker", &cache, &[0], 5, 5);
    assert_eq!(heavy.tasks, 1);
    let first = a.submit(heavy.with_tasks(5).unwrap()).unwrap();
    let mut running = a.try_start(first, &free()).unwrap().unwrap();

    // A second controller must account for the first one's durable reservation.
    let b = Pool::open(&f.0.join("ledger"), budget()).unwrap();
    let light = f.light("exact", &artifact, &[1], 5, 5);
    assert_eq!(light.tasks, 1);
    let exact = b.submit(light.with_tasks(3).unwrap()).unwrap();
    let tight = Available { tasks: 7, ..free() };
    assert!(b.try_start(exact, &tight).unwrap().is_none());
    let mut parallel = b.try_start(exact, &free()).unwrap().unwrap();
    parallel.release().unwrap();

    let extra = b
        .submit(
            f.light("extra", &artifact, &[2], 5, 5)
                .with_tasks(4)
                .unwrap(),
        )
        .unwrap();
    let roomy = Available { tasks: 9, ..free() };
    assert!(b.try_start(extra, &roomy).unwrap().is_none());
    running.release().unwrap();
    b.try_start(extra, &roomy)
        .unwrap()
        .unwrap()
        .release()
        .unwrap();
}

#[test]
fn task_slots_reject_zero_oversized_and_overflowing_claims() {
    let f = Fixture::new();
    let root = f.0.join("ledger");
    assert!(Pool::initialize_new(
        &root,
        Budget {
            tasks: 0,
            ..budget()
        }
    )
    .is_err());
    assert!(!root.exists());
    let p = f.pool();
    let artifact = f.artifact("sealed");
    let claim = f.light("small", &artifact, &[0], 1, 1);
    assert!(claim.clone().with_tasks(0).is_err());
    assert!(p.submit(claim.clone().with_tasks(9).unwrap()).is_err());

    let large = Pool::initialize_new(
        &f.0.join("large"),
        Budget {
            tasks: u64::MAX,
            ..budget()
        },
    )
    .unwrap();
    let all = Available {
        tasks: u64::MAX,
        ..free()
    };
    let first = large.submit(claim.with_tasks(u64::MAX).unwrap()).unwrap();
    let mut active = large.try_start(first, &all).unwrap().unwrap();
    let next = large
        .submit(f.light("later", &artifact, &[1], 1, 1))
        .unwrap();
    assert!(large.try_start(next, &all).unwrap().is_none());
    active.release().unwrap();
    large
        .try_start(next, &all)
        .unwrap()
        .unwrap()
        .release()
        .unwrap();
}

#[test]
fn ledger_v3_requires_canonical_task_counts_in_header_and_claims() {
    let f = Fixture::new();
    let p = f.pool();
    let t = p
        .submit(
            f.light("a", &f.artifact("sealed"), &[0], 1, 1)
                .with_tasks(3)
                .unwrap(),
        )
        .unwrap();
    let raw = fs::read_to_string(f.0.join("ledger/ledger")).unwrap();
    let (header, row) = raw.split_once('\n').unwrap();
    assert!(header.starts_with("watt-admission-v3\t"));
    assert!(header.ends_with("\t100\t100\t8\t32\t2"));
    assert!(row.starts_with("1\t0\t0\t1\t1\t3\t"));
    assert_eq!(Ledger::decode(&raw).unwrap().encode(), raw);
    let previous = raw.replacen("\t8\t32\t2\n", "\t32\t2\n", 1).replacen(
        "\n1\t0\t0\t1\t1\t3\t",
        "\n1\t0\t0\t1\t1\t",
        1,
    );
    assert!(Ledger::decode(&previous.replacen("v3", "v2", 1)).is_err());
    for (line, index) in [(0, 10), (1, 5)] {
        for value in [None, Some("0"), Some("03"), Some("18446744073709551616")] {
            let mut rows = [header.to_owned(), row.to_owned()];
            let mut fields = rows[line].split('\t').collect::<Vec<_>>();
            if let Some(value) = value {
                fields[index] = value;
            } else {
                fields.remove(index);
            }
            rows[line] = fields.join("\t");
            assert!(Ledger::decode(&rows.join("\n")).is_err());
        }
    }
    assert!(
        Ledger::decode(&raw.replacen("\n1\t0\t0\t1\t1\t3\t", "\n1\t0\t0\t1\t1\t9\t", 1)).is_err()
    );
    p.cancel(t).unwrap();
}

#[test]
fn pending_cancel_retries_same_ticket_without_reusing_or_changing_active_tickets() {
    let f = Fixture::new();
    let pool = f.pool();
    let cache = f.dir("cancel-cache");
    let ticket = pool.submit(f.heavy("waiting", &cache, &[0], 5, 5)).unwrap();
    let gate = File::open(f.0.join("ledger/gate")).unwrap();
    gate.try_lock().unwrap();
    assert_eq!(
        pool.cancel_now(ticket).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    drop(gate);
    pool.cancel_now(ticket).unwrap();
    // Model a lost success after ledger rename: an exact retry only confirms
    // durability, and never modifies a newer reservation.
    let newer = pool.submit(f.heavy("newer", &cache, &[0], 5, 5)).unwrap();
    let bytes = fs::read(f.0.join("ledger/ledger")).unwrap();
    pool.cancel_now(ticket).unwrap();
    assert_eq!(fs::read(f.0.join("ledger/ledger")).unwrap(), bytes);
    let mut lease = pool.try_start(newer, &free()).unwrap().unwrap();
    assert!(pool.cancel_now(newer).is_err());
    let future = Ticket {
        number: newer.number + 1,
        ..newer
    };
    assert!(pool.cancel_now(future).is_err());
    lease.release().unwrap();
}

#[test]
fn restrictive_umask_preserves_cancelled_ledger_and_next_ticket() -> Result<()> {
    const CHILD: &str = "WATT_UMASK_LEDGER_FIXTURE";
    let mut limit = budget();
    limit.jobs = 1;
    if let Some(path) = std::env::var_os(CHILD) {
        let root = PathBuf::from(path);
        let ledger = root.join("ledger");
        for number in 1..=2 {
            let pool = Pool::open(&ledger, limit.clone())?;
            let claim = Claim::isolated(
                cpu(&[0]),
                10,
                10,
                &[(&root.join("sealed"), PIN)],
                &root.join("scratch"),
                &root.join("profiles"),
            )?;
            let ticket = pool.submit(claim)?;
            assert_eq!(ticket.number, number);
            let fresh = Pool::open(&ledger, limit.clone())?;
            assert!(fresh.same_epoch(&pool));
            fresh.cancel(ticket)?;
            let reopened = Pool::open(&ledger, limit.clone())?;
            let state = reopened.load()?;
            assert!(state.entries.is_empty());
            assert_eq!(state.next, number + 1);
            assert_eq!(fs::metadata(ledger.join("ledger"))?.mode() & 0o7777, 0o600);
        }
        return Ok(());
    }

    // Provision the host first. Only the independently launched controller
    // has a restrictive umask, never another thread in this test process.
    let f = Fixture::new();
    f.artifact("sealed");
    f.dir("scratch");
    f.dir("profiles");
    let pool = Pool::initialize_new(&f.0.join("ledger"), limit)?;
    let output = std::process::Command::new("/bin/sh")
        .args(["-c", "umask 777; exec \"$@\"", "watt-ledger-umask"])
        .arg(std::env::current_exe()?)
        .args(["--exact", "build_jobs::admission::tests::restrictive_umask_preserves_cancelled_ledger_and_next_ticket"])
        .env(CHILD, &f.0)
        .output()?;
    assert!(output.status.success(), "{output:?}");
    let state = pool.load()?;
    assert!(state.entries.is_empty());
    assert_eq!(state.next, 3, "the child must exercise both tickets");
    Ok(())
}

#[test]
fn generation_retirement_checks_exact_active_claim_before_removal() -> Result<()> {
    let f = Fixture::new();
    let pool = f.pool();
    let artifact = f.artifact("sealed");
    let claim = f.light("one", &artifact, &[0], 10, 10);
    let sibling = f.light("other", &artifact, &[1], 10, 10);
    let ticket = pool.submit(claim.clone())?;
    let other = pool.submit(sibling.clone())?;
    let lease = pool.try_start(ticket, &free())?.unwrap();
    let mut second = pool.try_start(other, &free())?.unwrap();
    let original = pool.load()?.encode();
    assert!(lease
        .with_worker(other.journal_digest(), &claim, || Ok(true))
        .is_err());
    assert!(lease
        .with_worker(ticket.journal_digest(), &sibling, || Ok(true))
        .is_err());
    lease.with_worker(ticket.journal_digest(), &claim, || Ok(false))?;
    let denied = lease.with_worker(ticket.journal_digest(), &claim, || {
        assert_eq!(
            pool.lock(false, std::time::Duration::ZERO)
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::WouldBlock
        );
        Err(invalid("grant revoked during publication"))
    });
    assert_eq!(
        denied.unwrap_err().to_string(),
        "grant revoked during publication"
    );
    assert_eq!(pool.load()?.encode(), original);
    lease.with_worker(ticket.journal_digest(), &claim, || Ok(true))?;
    assert!(lease
        .with_worker(ticket.journal_digest(), &claim, || Ok(true))
        .is_err());
    second.with_worker(other.journal_digest(), &sibling, || Ok(false))?;
    second.release()?;
    assert!(pool.load()?.entries.is_empty());
    Ok(())
}

#[test]
fn recovery_observation_requires_the_original_active_claim_and_never_releases() -> Result<()> {
    let f = Fixture::new();
    let pool = f.pool();
    let artifact = f.artifact("compiler");
    let own = f.light("main", &artifact, &[0], 10, 10);
    let sibling = f.light("sibling", &artifact, &[1], 10, 10);
    let ticket = pool.submit(own.clone())?;
    let digest = ticket.journal_digest();
    assert!(pool.confirm_active(digest, &own).is_err());
    let mut lease = pool.try_start(ticket, &free())?.unwrap();
    let other_ticket = pool.submit(sibling.clone())?;
    let mut other = pool.try_start(other_ticket, &free())?.unwrap();
    let before = pool.load()?.encode();
    let reopened = Pool::open(&f.0.join("ledger"), budget())?;
    assert!(reopened.confirm_active(digest, &sibling).is_err());
    assert!(reopened
        .confirm_active(other_ticket.journal_digest(), &own)
        .is_err());
    let mut changed = own.clone();
    changed.tasks += 1;
    assert!(reopened.confirm_active(digest, &changed).is_err());
    reopened.inject_sync_failure(true);
    assert!(reopened.confirm_active(digest, &own).is_err());
    reopened.inject_sync_failure(false);
    reopened.confirm_active(digest, &own)?;
    let sibling_digest = other_ticket.journal_digest();
    reopened.confirm_active(sibling_digest, &sibling)?;
    check_settled_ticket(digest, ticket.journal_digest())?;
    let error = check_settled_ticket(digest, sibling_digest).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    assert_eq!(error.to_string(), "different settled reservation");
    assert_eq!(pool.load()?.encode(), before);
    lease.release()?;
    assert!(reopened.confirm_active(digest, &own).is_err());
    reopened.confirm_active(other_ticket.journal_digest(), &sibling)?;
    other.release()?;
    assert!(pool.load()?.entries.is_empty());
    Ok(())
}

#[test]
fn ready_handoff_records_before_activation_and_never_while_waiting() -> Result<()> {
    let f = Fixture::new();
    let pool = f.pool();
    let artifact = f.artifact("compiler");
    let ticket = pool.submit(f.light("main", &artifact, &[0], 10, 10))?;
    let mut full = free();
    full.tasks = 0;
    let wait = std::time::Duration::ZERO;
    assert!(pool
        .try_start_with(ticket, &full, wait, || panic!("busy handoff"))?
        .is_none());
    let before = pool.load()?.encode();
    assert!(pool
        .try_start_with(ticket, &free(), wait, || Err(invalid(
            "journal unavailable"
        )))
        .is_err());
    assert_eq!(pool.load()?.encode(), before);
    let mut recorded = false;
    let mut lease = pool
        .try_start_with(ticket, &free(), wait, || {
            assert_eq!(pool.load()?.encode(), before);
            recorded = true;
            Ok(())
        })?
        .unwrap();
    assert!(recorded);
    assert_ne!(pool.load()?.encode(), before);
    lease.release()?;
    Ok(())
}

#[test]
fn retained_charges_survive_reopen_and_block_overlapping_cache_writes() -> Result<()> {
    let f = Fixture::new();
    let pool = f.pool();
    let original = pool.load()?.encode();
    assert!(original.starts_with("watt-admission-v3\t"));
    let parent = f.dir("parent");
    let store = f.dir("parent/store");
    let occupied = pool.submit(f.heavy("earlier", &parent, &[0], 10, 10))?;
    assert!(pool.protect_store(&store).is_err());
    let mut lease = pool.try_start(occupied, &free())?.unwrap();
    assert!(pool.protect_store(&store).is_err());
    lease.release()?;
    pool.protect_store(&store)?;
    let owner = [4; 32];
    pool.bind_store(&store, owner, 0)?;
    assert!(pool.bind_store(&store, [5; 32], 0).is_err());
    assert!(pool.protect_store(&parent).is_err());
    let artifact = f.artifact("compiler");
    let work = f.light("first", &artifact, &[0], 10, 60);
    let issued = pool.submit(work.clone())?;
    let lease = pool.try_start(issued, &free())?.unwrap();
    let update = |additional| {
        Some(Retention {
            root: &store,
            owner,
            previous: 0,
            additional,
        })
    };
    let prior = pool.load()?.encode();
    assert!(prior.starts_with("watt-admission-v4\t"));
    let approvals = std::cell::Cell::new(0);
    let retire = |id, claim: &Claim, reservation: Option<Retention<'_>>, outcome| {
        lease.with_retention(id, claim, reservation, || {
            approvals.set(approvals.get() + 1);
            outcome
        })
    };
    let id = issued.journal_digest();
    assert!(retire([0; 32], &work, update(40), Ok(true)).is_err());
    let mut wrong = work.clone();
    wrong.disk -= 1;
    assert!(retire(id, &wrong, update(40), Ok(true)).is_err());
    let missing = Retention {
        root: &parent,
        owner,
        previous: 0,
        additional: 40,
    };
    assert_eq!(
        retire(id, &work, Some(missing), Ok(true))
            .unwrap_err()
            .to_string(),
        "missing retained store at retirement"
    );
    assert!(retire(id, &work, update(61), Ok(true)).is_err());
    assert_eq!(
        approvals.get(),
        0,
        "invalid grant must not reach publication"
    );
    assert!(retire(id, &work, update(40), Err(invalid("publication refused"))).is_err());
    assert_eq!(
        retire(id, &work, update(40), Ok(false))
            .unwrap_err()
            .to_string(),
        "retention requires retirement"
    );
    assert_eq!(pool.load()?.encode(), prior);
    retire(id, &work, update(40), Ok(true))?;
    assert_eq!(approvals.get(), 3);
    let retained = pool.load()?.encode();
    assert!(retained.starts_with("watt-admission-v5\t"));
    assert!(retained.ends_with("\t40\n"));
    assert!(Ledger::decode(&retained.replace("\t40\n", "\t101\n")).is_err());
    for version in ["admission-v4", "admission-v3"] {
        assert!(Ledger::decode(&retained.replacen("admission-v5", version, 1)).is_err());
    }
    assert!(pool.bind_store(&store, owner, 0).is_err());
    let blocked = pool.submit(f.light("too-large", &artifact, &[1], 10, 61))?;
    for (name, view) in [
        ("live", pool.clone()),
        ("restart", Pool::open(&f.0.join("ledger"), budget())?),
    ] {
        assert!(view.try_start(blocked, &free())?.is_none());
        let exact = view.submit(f.light(name, &artifact, &[1], 10, 60))?;
        let mut active = view.try_start(exact, &free())?.expect("40 + 60 must fit");
        active.release()?;
        assert!(view
            .submit(f.heavy(&format!("{name}-direct"), &store, &[2], 1, 1))
            .is_err());
        assert!(view
            .submit(f.heavy(&format!("{name}-ancestor"), &parent, &[2], 1, 1))
            .is_err());
        assert!(view.try_start(blocked, &free())?.is_none());
    }
    pool.cancel(blocked)?;
    let child = f.dir("parent/store/child");
    assert!(pool
        .submit(f.heavy("descendant", &child, &[2], 1, 1))
        .is_err());
    fs::rename(&store, parent.join("old"))?;
    f.dir("parent/store");
    assert!(Pool::open(&f.0.join("ledger"), budget()).is_err());
    Ok(())
}

#[test]
fn two_projects_keep_charges_across_uncertain_release_and_reopen() -> anyhow::Result<()> {
    use crate::build_jobs::{
        digest, reserved::Policy, retained_products, Identity as JobIdentity, Limits, Product,
        Project, Receipt, Recipe, Status,
    };
    use std::time::Duration;

    let f = Fixture::new();
    let compiler = f.0.join("compiler");
    fs::write(&compiler, b"sealed fixture")?;
    fs::set_permissions(&compiler, fs::Permissions::from_mode(0o500))?;
    let pin = digest(&compiler)?;
    let ledger = f.0.join("ledger");
    let budget = Budget {
        disk: 1 << 20,
        ..budget()
    };
    let mut pool = Pool::initialize_new(&ledger, budget.clone())?;
    let available = Available {
        disk: budget.disk,
        ..free()
    };
    let short = Available {
        disk: budget.disk - 1,
        ..available.clone()
    };
    let mut remaining = budget.disk;
    for (name, length) in [("first", 31), ("second", 4097)] {
        f.dir(name);
        let dir = |path: &str| f.dir(&format!("{name}/{path}"));
        let source = dir("source");
        fs::write(source.join("main.watt"), "(module)")?;
        let project = Project::open_reserved(
            name.into(),
            source,
            dir("scratch"),
            dir("out"),
            Limits {
                files: 1,
                input_bytes: 4096,
                output_bytes: 8192,
                jobs: 1,
                time: Duration::from_secs(8),
            },
            compiler.clone(),
            &pin,
        )?;
        let store = dir("products");
        let policy = Policy::new(pool.clone(), cpu(&[0]), 10, remaining, dir("profiles"))?
            .retained_products(store.clone())?;
        let owner = policy.journal_binding(&project)?;
        pool.bind_store(&store, owner, 0)?;
        let claim = Claim::isolated(
            cpu(&[0]),
            10,
            remaining,
            &[(&compiler, &pin)],
            &dir("scratch/saved"),
            &dir("profiles/saved"),
        )?;
        let ticket = pool.submit(claim.clone())?;
        assert!(pool.try_start(ticket, &short)?.is_none());
        let mut lease = pool
            .try_start(ticket, &available)?
            .expect("exact host budget");
        let receipt = Receipt {
            identity: JobIdentity {
                version: 1,
                project: project.id.clone(),
                job: "saved".into(),
                generation: 1,
                recipe: Recipe::Build,
                entry: "main.watt".into(),
                snapshot: project.capture(Path::new("main.watt"))?.digest,
                compiler_sha256: pin.clone(),
                os: std::env::consts::OS,
                arch: std::env::consts::ARCH,
                limits: project.limits,
                host_limits: project.host_limits.clone(),
            },
            status: Status::Failed,
            exit_code: Some(2),
            elapsed: Duration::from_millis(1),
            queued_for: Some(Duration::ZERO),
            error: None,
        };
        let stderr = Product::new("stderr", "application/octet-stream", vec![b'x'; length]);
        let root = dir("products/receipt-saved");
        let sealed = retained_products::seal(
            &root,
            &receipt,
            &[(stderr.info().clone(), stderr.verified()?)],
            project.limits.output_bytes,
        )?;
        let charge = sealed.retained_bytes(&root)?;
        assert_eq!(charge, 4096 * (2 + stderr.info().length.div_ceil(4096)));
        let reservation = Retention {
            root: &store,
            owner,
            previous: 0,
            additional: charge,
        };
        let uncertain = name == "second";
        pool.inject_sync_failure(uncertain);
        let outcome =
            lease.with_retention(ticket.journal_digest(), &claim, Some(reservation), || {
                Ok(true)
            });
        if uncertain {
            assert!(may_be_published(&outcome.unwrap_err()));
            assert!(pool.bound_store(&store).is_err());
            assert!(lease.release().is_err());
            pool.inject_sync_failure(false);
        } else {
            outcome?;
        }

        // A stale release can finish the interrupted sync, but it cannot
        // refund the retained bytes or shrink them to a new observation.
        let published = fs::read(ledger.join("ledger"))?;
        pool = Pool::open(&ledger, budget.clone())?;
        sealed.verify_after_grant(&root, &receipt, charge, || Ok(()))?;
        assert_eq!(pool.bound_store(&store)?, (owner, charge));
        assert!(pool.bind_store(&store, owner, charge - 1).is_err());
        lease.release()?;
        assert_eq!(fs::read(ledger.join("ledger"))?, published);
        remaining -= charge;
    }
    let scratch = f.dir("probe-scratch");
    let profiles = f.dir("probe-profiles");
    for request in [remaining - 1, remaining, remaining + 1] {
        let ticket = pool.submit(Claim::isolated(
            cpu(&[1]),
            10,
            request,
            &[(&compiler, &pin)],
            &scratch,
            &profiles,
        )?)?;
        match pool.try_start(ticket, &available)? {
            Some(mut lease) if request <= remaining => lease.release()?,
            None if request > remaining => pool.cancel(ticket)?,
            _ => panic!("incorrect aggregate retained charge for {request}"),
        }
    }
    Ok(())
}

#[test]
fn malformed_ticket_fields_and_store_aliases_are_rejected() -> Result<()> {
    let f = Fixture::new();
    let pool = f.pool();
    let store = f.dir("store");
    pool.protect_store(&store)?;
    pool.protect_store(&store)?;
    fs::write(store.join("unregistered"), b"bytes")?;
    assert_eq!(
        pool.bind_store(&store, [1; 32], 0).unwrap_err().to_string(),
        "cannot adopt existing retained products"
    );
    fs::remove_file(store.join("unregistered"))?;
    pool.bind_store(&store, [1; 32], 0)?;
    let ticket = pool.submit(f.light("job", &f.artifact("sealed"), &[0], 1, 1))?;
    let raw = fs::read_to_string(pool.root.join("ledger"))?;
    let entry = raw.lines().find(|line| line.starts_with("1\t")).unwrap();
    let retained = raw
        .lines()
        .find(|line| line.starts_with("store\t"))
        .unwrap();
    let epoch = raw.split('\t').nth(3).unwrap();
    let owner = retained.split('\t').nth(4).unwrap();
    for (text, reason) in [
        (String::new(), "missing ledger"),
        (raw.replacen(epoch, "00", 1), "invalid ledger epoch"),
        (raw.replacen(owner, "00", 1), "invalid retained owner"),
        (format!("{raw}{retained}\n"), "overlapping retained store"),
        (format!("{raw}{entry}\n"), "duplicate/invalid ticket"),
        (format!("{raw}1\t0\n"), "invalid ledger entry"),
        (
            format!("{raw}2\t0\t1\t1\t1\t1\tp:2\n"),
            "invalid ledger resource",
        ),
        (
            raw.replace(
                &format!("\n{entry}"),
                &format!("\n1\t2\t{}", entry.strip_prefix("1\t0\t").unwrap()),
            ),
            "invalid active flag",
        ),
    ] {
        assert_eq!(Ledger::decode(&text).err().unwrap().to_string(), reason);
    }
    assert!(unhex("a").is_err());
    assert!(unhex("zz").is_err());
    assert!(!pool.load()?.ready(ticket.number + 1, &free()));
    pool.cancel(ticket)
}

#[test]
fn aggregate_overflow_and_invalid_resource_roles_fail_closed() -> Result<()> {
    let f = Fixture::new();
    let pool = f.pool();
    let sealed = f.artifact("sealed");
    let scratch = f.dir("scratch");
    let profiles = f.dir("profiles");
    assert!(checked_sealed_artifact(&sealed, PIN).is_err());
    assert!(Claim::isolated(cpu(&[0]), 1, 1, &[], &scratch, &profiles).is_err());
    assert!(Claim::mutating(cpu(&[0]), 1, 1, &[], &[], &scratch, &profiles).is_err());
    assert!(Claim::isolated(cpu(&[0]), 1, 1, &[(&sealed, PIN)], &scratch, &scratch).is_err());
    let file = f.0.join("file");
    fs::write(&file, b"plain file")?;
    assert!(Claim::mutating(cpu(&[0]), 1, 1, &[], &[&file], &scratch, &profiles).is_err());
    assert!(pin_path(&file.join("child")).is_err());
    assert!(pin_path(&scratch.join("..")).is_err());
    assert!(private_directory(&sealed).is_err());
    let a = f.light("a", &sealed, &[0], 1, 1);
    let mut b = f.light("b", &sealed, &[1], 1, 1);
    let mut ledger = pool.load()?;
    assert!(ledger.fits([&a, &b].into_iter(), &free()));
    assert!(!ledger.fits([&a, &a].into_iter(), &free()));
    b.tasks = u64::MAX;
    assert!(!ledger.fits([&a, &b].into_iter(), &free()));
    b.tasks = 1;
    b.memory = u64::MAX;
    assert!(!ledger.fits([&a, &b].into_iter(), &free()));
    b.memory = 1;
    b.disk = u64::MAX;
    assert!(!ledger.fits([&a, &b].into_iter(), &free()));
    b.resources[1].mode = Mode::Write;
    assert_eq!(
        b.validate().unwrap_err().to_string(),
        "missing private scratch/profile claim"
    );
    for (name, bytes) in [("store1", u64::MAX), ("store2", 1)] {
        let path = f.dir(name);
        let identity = private_directory(&path)?;
        ledger.stores.insert(
            path,
            Store {
                identity,
                owner: Some([1; 32]),
                bytes,
            },
        );
    }
    assert!(!ledger.fits(std::iter::empty(), &free()));
    let candidate = f.light("candidate", &sealed, &[1], 1, 1);
    assert!(!ledger.fits([&a, &candidate].into_iter(), &free()));
    Ok(())
}

#[test]
fn ledger_collision_and_failed_sync_preserve_unrelated_files() -> Result<()> {
    let f = Fixture::new();
    let pool = f.pool();
    let stage = pool.root.join(format!("stage-{}-0", std::process::id()));
    fs::write(&stage, b"prior")?;
    let claim = f.light("job", &f.artifact("sealed"), &[0], 1, 1);
    let ticket = pool.submit(claim)?;
    assert_eq!(fs::read(&stage)?, b"prior");
    pool.inject_sync_failure(true);
    let err = pool.cancel(ticket).unwrap_err();
    assert!(may_be_published(&err));
    assert!(err.to_string().contains("cannot confirm published ledger"));
    pool.inject_sync_failure(false);
    pool.cancel(ticket)?;
    assert_eq!(fs::read(&stage)?, b"prior");
    assert!(!pool.lock(true, LOCK_WAIT)?.1);
    assert!(Pool::open(
        &pool.root,
        Budget {
            memory: 0,
            ..budget()
        }
    )
    .is_err());
    let mut wrong = pool.clone();
    wrong.mount ^= 1;
    assert!(wrong.mount_view().is_err());
    let other = f.light("other", &f.artifact("other-compiler"), &[1], 1, 1);
    assert_eq!(
        other.verify(&wrong, &[]).unwrap_err().to_string(),
        "resource crosses host admission mount"
    );
    assert!(wrong.retention_identity(&f.dir("wrong-mount")).is_err());
    let mut ledger = pool.load()?;
    let oversized = PathBuf::from("/").join("a".repeat(MAX_LEDGER as usize / 2));
    ledger.stores.insert(
        oversized,
        Store {
            identity: (1, 1),
            owner: None,
            bytes: 0,
        },
    );
    assert_eq!(
        pool.store(&ledger).unwrap_err().to_string(),
        "admission ledger too large"
    );
    let file = fs::OpenOptions::new()
        .write(true)
        .open(pool.root.join("ledger"))?;
    file.set_len(MAX_LEDGER + 1)?;
    assert_eq!(
        pool.load().err().unwrap().to_string(),
        "admission ledger too large"
    );
    Ok(())
}

#[test]
fn loss_settlement_rejects_non_build_claims_and_wrong_retention() -> Result<()> {
    let f = Fixture::new();
    let pool = f.pool();
    let store = f.dir("retained");
    pool.protect_store(&store)?;
    pool.bind_store(&store, [1; 32], 0)?;
    let absent = f.dir("unregistered");
    let compiler = f.0.join("compiler");
    fs::write(&compiler, b"sealed fixture")?;
    fs::set_permissions(&compiler, fs::Permissions::from_mode(0o500))?;
    let pin = hex(&<sha2::Sha256 as sha2::Digest>::digest(b"sealed fixture"));
    let two = Claim::isolated(
        cpu(&[0]),
        1,
        1,
        &[(&compiler, &pin), (&f.artifact("extra"), PIN)],
        &f.dir("two-work"),
        &f.dir("two-profiles"),
    )?;
    let sealed = Claim::isolated(
        cpu(&[0]),
        1,
        1,
        &[(&compiler, &pin)],
        &f.dir("work"),
        &f.dir("profiles"),
    )?;
    for (claim, root, reason) in [
        (two, &store, "expected one recovered build compiler"),
        (
            f.heavy("mutating", &f.dir("cache"), &[0], 1, 1),
            &store,
            "missing sealed recovery compiler",
        ),
        (
            f.light("mismatch", &compiler, &[0], 1, 1),
            &store,
            "different recovery compiler",
        ),
        (
            sealed.clone(),
            &absent,
            "missing retained store at recovery",
        ),
        (sealed, &store, "different recovery product store"),
    ] {
        let ticket = pool.submit(claim.clone())?;
        let mut lease = pool.try_start(ticket, &free())?.unwrap();
        let before = pool.load()?.encode();
        let update = Retention {
            root,
            owner: [2; 32],
            previous: 0,
            additional: 0,
        };
        let error = pool
            .settle_loss(ticket.journal_digest(), &claim, update, |_| {
                panic!("rejected claim cannot publish")
            })
            .unwrap_err();
        assert_eq!(error.to_string(), reason);
        assert_eq!(pool.load()?.encode(), before);
        lease.release()?;
    }
    Ok(())
}

#[test]
fn exhausted_epoch_keeps_the_last_pending_ticket_cancellable() -> Result<()> {
    let f = Fixture::new();
    let pool = f.pool();
    let sealed = f.artifact("sealed");
    pool.transaction(|ledger| {
        ledger.next = u64::MAX - 1;
        Ok(())
    })?;
    let last = pool.submit(f.light("last", &sealed, &[0], 1, 1))?;
    assert_eq!(last.number, u64::MAX - 1);
    let reopened = Pool::open(&pool.root, budget())?;
    let before = fs::read(pool.root.join("ledger"))?;
    let err = reopened
        .submit(f.light("overflow", &sealed, &[1], 1, 1))
        .unwrap_err();
    assert_eq!(err.to_string(), "ticket exhausted");
    assert_eq!(fs::read(pool.root.join("ledger"))?, before);
    reopened.cancel(last)?;
    let ledger = pool.load()?;
    assert!(ledger.entries.is_empty());
    assert_eq!(ledger.next, u64::MAX);
    Ok(())
}

#[test]
fn replaced_ledger_root_aborts_activation_and_discards_only_its_stage() -> Result<()> {
    let f = Fixture::new();
    let pool = f.pool();
    let ticket = pool.submit(f.light("work", &f.artifact("sealed"), &[0], 1, 1))?;
    let before = fs::read(pool.root.join("ledger"))?;
    let saved = f.0.join("original");
    // The handoff runs under the gate after readiness, before publishing
    // activation. Keep the original root alive so its inode cannot be reused.
    let result = pool.try_start_with(ticket, &free(), LOCK_WAIT, || {
        fs::rename(&pool.root, &saved)?;
        f.dir("ledger");
        fs::write(pool.root.join("ledger"), b"unrelated")
    });
    let err = result.err().expect("replacement must stop activation");
    assert_eq!(err.to_string(), "staged admission ledger changed");
    assert!(!may_be_published(&err));
    assert_eq!(fs::read(pool.root.join("ledger"))?, b"unrelated");
    assert_eq!(fs::read_dir(&pool.root)?.count(), 1);
    assert_eq!(fs::read(saved.join("ledger"))?, before);
    fs::rename(&pool.root, f.0.join("replacement"))?;
    fs::rename(saved, &pool.root)?;
    Pool::open(&pool.root, budget())?.cancel(ticket)
}

#[test]
fn incomplete_epoch_and_unregistered_store_cannot_authorize_retention() -> Result<()> {
    let f = Fixture::new();
    let pool = f.pool();
    let mut pending = Pool::checked(&pool.root, budget())?;
    assert_eq!(
        pending.journal_epoch_bytes().unwrap_err().to_string(),
        "missing admission gate"
    );
    pending.gate = pool.gate;
    assert_eq!(
        pending.journal_epoch_bytes().unwrap_err().to_string(),
        "missing admission epoch"
    );
    let store = f.dir("store");
    let before = fs::read(pool.root.join("ledger"))?;
    assert_eq!(
        pool.bind_store(&store, [1; 32], 0).unwrap_err().to_string(),
        "unregistered retained store"
    );
    assert_eq!(fs::read(pool.root.join("ledger"))?, before);
    pool.protect_store(&store)?;
    assert_eq!(
        pool.bound_store(&store).unwrap_err().to_string(),
        "unbound retained store"
    );
    pool.bind_store(&store, [1; 32], 0)?;
    assert_eq!(pool.bound_store(&store)?, ([1; 32], 0));
    Ok(())
}

#[test]
fn release_refuses_a_rolled_back_pending_ticket_and_can_retry() -> Result<()> {
    let f = Fixture::new();
    let pool = f.pool();
    let ticket = pool.submit(f.light("work", &f.artifact("sealed"), &[0], 1, 1))?;
    let path = pool.root.join("ledger");
    let pending = fs::read(&path)?;
    let mut lease = pool.try_start(ticket, &free())?.unwrap();
    let active = fs::read(&path)?;

    // Both versions are valid snapshots from this epoch. Only the active
    // version may be retired by the issued lease.
    fs::write(&path, &pending)?;
    assert_eq!(
        lease.release().unwrap_err().to_string(),
        "unknown active reservation"
    );
    assert_eq!(fs::read(&path)?, pending);
    fs::write(&path, active)?;
    lease.release()?;
    assert!(Pool::open(&pool.root, budget())?.load()?.entries.is_empty());
    Ok(())
}

#[test]
fn incomplete_kernel_records_do_not_supply_resource_identities() -> Result<()> {
    assert_eq!(parse_mount_id("pos:\t0\nmnt_id:\t42\n")?, 42);
    assert_eq!(
        parse_mount_id("pos:\t42").unwrap_err().to_string(),
        "missing resource mount ID"
    );
    assert_eq!(
        parse_mount_id("mnt_id:\t42\nmnt_id:\t42")
            .unwrap_err()
            .to_string(),
        "ambiguous resource mount ID"
    );
    let mount = "42 3 0:1 / /tmp/a\\040b rw - tmpfs tmpfs rw";
    assert_eq!(parse_mountpoints(mount)?, [PathBuf::from("/tmp/a b")]);
    assert_eq!(
        parse_mountpoints(&format!("{mount}\n43 3 0:2 /"))
            .unwrap_err()
            .to_string(),
        "invalid mountinfo"
    );
    let epoch = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa";
    assert_eq!(parse_epoch(&format!("{epoch}\n"))?, [0xaa; 16]);
    for invalid in [epoch.replace('-', "a"), epoch.replacen("aa", "--", 1)] {
        assert_eq!(
            parse_epoch(&invalid).unwrap_err().to_string(),
            "invalid kernel epoch"
        );
    }
    Ok(())
}

#[test]
fn overflow_owner_is_trusted_only_above_the_private_single_uid_anchor() -> Result<()> {
    const CHILD: &str = "WATT_TEST_ADMISSION_HOME";
    if let Some(directory) = std::env::var_os(CHILD) {
        let home = PathBuf::from(directory);
        let path = home.join("ledger");
        let uid = uid()?;
        let map = format!("{uid} {uid} 1");
        for other in [
            format!("{uid} {uid} 2"),
            format!("{map}\n1 1 1"),
            "invalid".into(),
        ] {
            assert!(namespace_anchor(&path, uid, &other)?.is_none());
        }
        if std::env::var_os("HOME").is_none() {
            assert_eq!(
                namespace_anchor(&path, uid, &map).unwrap_err().to_string(),
                "missing private host HOME"
            );
            return Ok(());
        }
        for outside in [&home, &home.with_extension("sibling")] {
            assert_eq!(
                namespace_anchor(outside, uid, &map)
                    .unwrap_err()
                    .to_string(),
                "ledger must be under private host HOME"
            );
        }
        let overflow: u32 = num(fs::read_to_string("/proc/sys/kernel/overflowuid")?.trim())?;
        // The modeled namespace must not map the kernel's overflow owner
        // to the trusted user, even under a verified private HOME.
        let collision = format!("{overflow} 0 1");
        assert_eq!(
            namespace_anchor(&path, overflow, &collision)
                .unwrap_err()
                .to_string(),
            "invalid namespace overflow UID"
        );
        if overflow == 0 || overflow == uid {
            assert_eq!(
                namespace_anchor(&path, uid, &map).unwrap_err().to_string(),
                "invalid namespace overflow UID"
            );
            return Ok(());
        }
        let anchor = namespace_anchor(&path, uid, &map)?;
        assert_eq!(anchor, Some((home.clone(), overflow)));
        assert_eq!(namespace_anchor(&path, uid, &format!("{uid} 0 1"))?, anchor);
        let parent = home.parent().unwrap();
        assert!(trusted_owner(parent, overflow, uid, anchor.as_ref()));
        assert!(!trusted_owner(parent, overflow, uid, None));
        for other in [&home, &path, &home.with_extension("sibling")] {
            assert!(!trusted_owner(other, overflow, uid, anchor.as_ref()));
        }
        return Ok(());
    }

    // Only the child sees the fixture HOME. Keep the real process namespace intact.
    let f = Fixture::new();
    for present in [true, false] {
        let mut command = std::process::Command::new(std::env::current_exe()?);
        command.args(["--exact", "build_jobs::admission::tests::overflow_owner_is_trusted_only_above_the_private_single_uid_anchor"])
            .env(CHILD, &f.0).env_remove("HOME");
        if present {
            command.env("HOME", &f.0);
        }
        let output = command.output()?;
        assert!(output.status.success(), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("test result: ok. 1 passed"),
            "{output:?}"
        );
    }
    Ok(())
}

#[test]
fn activation_staging_failure_never_commits_or_overwrites_a_collision() -> Result<()> {
    let f = Fixture::new();
    let pool = f.pool();
    let ticket = pool.submit(f.light("work", &f.artifact("sealed"), &[0], 1, 1))?;
    let before = fs::read(pool.root.join("ledger"))?;
    let saved = f.0.join("original");
    let error = pool
        .try_start_with(ticket, &free(), LOCK_WAIT, || {
            fs::rename(&pool.root, &saved)
        })
        .err()
        .expect("missing ledger parent must block activation");
    assert_eq!(error.kind(), io::ErrorKind::NotFound);
    assert!(!may_be_published(&error));
    fs::rename(saved, &pool.root)?;

    // All candidate names are occupied. Even the final slot belongs to another operation.
    let slot = |n| pool.root.join(format!("stage-{}-{n}", std::process::id()));
    for n in 0..1000 {
        std::os::unix::fs::symlink("other-operation", slot(n))?;
    }
    let error = pool
        .try_start(ticket, &free())
        .err()
        .expect("stage slots exhausted");
    assert_eq!(error.to_string(), "cannot reserve admission ledger");
    assert!(!may_be_published(&error));
    assert_eq!(fs::read(pool.root.join("ledger"))?, before);
    fs::remove_file(slot(999))?;
    let pool = Pool::open(&pool.root, budget())?;
    let mut lease = pool.try_start(ticket, &free())?.unwrap();
    lease.release()?;
    assert_eq!(fs::read_link(slot(998))?, Path::new("other-operation"));
    assert!(!pool.root.join("other-operation").exists());
    Ok(())
}

#[test]
fn compiler_replacement_invalidates_pin_mount_and_recovery() -> Result<()> {
    use sha2::{Digest, Sha256};
    let f = Fixture::new();
    let path = f.0.join("compiler");
    let bytes = b"sealed executable";
    let pin = format!("{:x}", Sha256::digest(bytes));
    let install = || -> Result<()> {
        fs::write(&path, bytes)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o500))
    };
    install()?;
    let compiler = Resource::new(&path, Mode::Read(pin.clone()))?;
    let (fd, meta) = checked_pin(&path, Some(compiler.identity))?;
    let mount = fd_mount_id(&fd)?;
    fs::rename(&path, f.0.join("original"))?;
    install()?;
    assert_ne!(id(&fs::metadata(&path)?), compiler.identity);
    assert_eq!(
        finish_mount_probe(&path, &fd, meta.clone(), mount)
            .unwrap_err()
            .to_string(),
        "resource changed during mount probe"
    );
    assert_eq!(
        finish_pin(&path, fd, meta).unwrap_err().to_string(),
        "resource path changed after pin"
    );
    assert_eq!(
        compiler.recovery_input(&pin).unwrap_err().to_string(),
        "recovery compiler changed"
    );
    Ok(())
}

#[test]
fn new_ledger_collision_after_gate_creation_preserves_file() -> Result<()> {
    let f = Fixture::new();
    let root = f.dir("ledger");
    let mut pool = Pool::checked(&root, budget())?;
    let (gate, created) = pool.lock(true, LOCK_WAIT)?;
    assert!(created);
    pool.gate = Some(id(&gate.metadata()?));
    pool.epoch = Some(new_epoch()?);
    let path = root.join("ledger");
    fs::write(&path, b"prior contents")?;
    let identity = id(&fs::metadata(&path)?);
    assert_eq!(
        pool.initialize_locked(gate).unwrap_err().to_string(),
        "new admission ledger already exists"
    );
    assert_eq!(id(&fs::metadata(&path)?), identity);
    assert_eq!(fs::read(path)?, b"prior contents");
    Ok(())
}

#[test]
fn gate_lock_reports_inaccessible_descriptor_and_missing_parent() -> Result<()> {
    let f = Fixture::new();
    let pool = f.pool();
    let path = pool.root.join("gate");
    // O_PATH is valid for identity checks but not for flock (EBADF).
    let pin = pin_path(&path)?;
    assert_eq!(
        Pool::wait_for_gate(&pin, LOCK_WAIT)
            .unwrap_err()
            .raw_os_error(),
        Some(9)
    );
    pool.mount_view()?;
    fs::rename(&pool.root, f.0.join("saved"))?;
    assert_eq!(
        pool.lock_gate(true, LOCK_WAIT).unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
    f.dir("ledger");
    assert_eq!(
        pool.lock_after_mount(true, LOCK_WAIT)
            .unwrap_err()
            .to_string(),
        "admission directory changed"
    );
    assert!(!path.try_exists()?);
    Ok(())
}

#[test]
fn changed_mode_after_pinning_rejects_directory_sync() -> Result<()> {
    let f = Fixture::new();
    let pool = f.pool();
    let (fd, meta) = checked_pin(&pool.root, Some(pool.identity))?;
    fs::set_permissions(&pool.root, fs::Permissions::from_mode(0o500))?;
    let result = Pool::sync_pinned_directory(&fd, &meta);
    fs::set_permissions(&pool.root, meta.permissions())?;
    assert_eq!(
        result.unwrap_err().to_string(),
        "admission directory changed opening for sync"
    );
    Ok(())
}

#[test]
fn retained_directory_replacement_after_load_rejects_registration() -> Result<()> {
    let f = Fixture::new();
    let pool = f.pool();
    let path = f.dir("products");
    pool.protect_store(&path)?;
    let (gate, _) = pool.lock(false, LOCK_WAIT)?;
    let ledger = pool.load()?;
    fs::rename(&path, f.0.join("original"))?;
    f.dir("products");
    let identity = pool.retention_identity(&path)?;
    assert_eq!(
        pool.confirm_store(&ledger.stores[&path], identity)
            .unwrap_err()
            .to_string(),
        "retained store identity differs"
    );
    drop(gate);
    Ok(())
}

#[test]
fn retained_charge_overflow_keeps_the_last_representable_total() -> Result<()> {
    let f = Fixture::new();
    let path = f.dir("products");
    // Valid aggregate grants bound this sum before retirement. Exercise
    // the store's independent arithmetic guard without forging a lease.
    let mut store = Store {
        identity: private_directory(&path)?,
        owner: Some([7; 32]),
        bytes: u64::MAX - 1,
    };
    let mut retention = Retention {
        root: &path,
        owner: [7; 32],
        previous: store.bytes,
        additional: 1,
    };
    store.charge(&retention, 1)?;
    assert_eq!(store.bytes, u64::MAX);
    retention.previous = store.bytes;
    assert_eq!(
        store.charge(&retention, 1).unwrap_err().to_string(),
        "retained storage overflow"
    );
    assert_eq!(store.bytes, u64::MAX);
    Ok(())
}
