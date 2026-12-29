use super::*;
use std::cell::Cell;

const ROOT: &str = "/sys/fs/cgroup";
const MOUNT: &str = "4 2 0:10 / /sys/fs/cgroup ro - cgroup2 cgroup rw\n";
const CPU: &str = "/proc/thread-self/status";
const MEMBER: &str = "/proc/thread-self/cgroup";

fn view() -> HostView<'static> {
    static BUDGET: std::sync::LazyLock<Budget> = std::sync::LazyLock::new(|| Budget {
        cpus: BTreeSet::from([1, 2, 4, 8]),
        memory: 16_384,
        disk: 1024,
        tasks: 8,
        jobs: 8,
    });
    HostView {
        budget: &BUDGET,
        cgroup_root: Path::new(ROOT),
        memory_floor: 1024,
        pid_floor: 2,
        pid_headroom: 100,
        scratch_available_bytes: 987,
    }
}

fn read(path: &Path, mount: Option<u64>) -> Result<String> {
    assert_eq!(mount, path.starts_with(ROOT).then_some(4));
    let value = match path.to_str().unwrap() {
        MEMBER => "0::/a/b",
        "/proc/thread-self/mountinfo" => MOUNT,
        CPU => "Cpus_allowed_list:\t0-2,5,8-9",
        "/proc/meminfo" => "MemAvailable:  12 kB",
        "/sys/fs/cgroup/cgroup.controllers" => "cpu memory io pids",
        "/sys/fs/cgroup/memory.max" | "/sys/fs/cgroup/pids.max" => {
            return Err(std::io::ErrorKind::NotFound.into())
        }
        "/sys/fs/cgroup/a/memory.max" => "10240",
        "/sys/fs/cgroup/a/memory.current" => "4096",
        "/sys/fs/cgroup/a/b/memory.max" => "max",
        "/sys/fs/cgroup/a/b/memory.current" => "1",
        "/sys/fs/cgroup/a/pids.max" => "80",
        "/sys/fs/cgroup/a/pids.current" => "60",
        "/sys/fs/cgroup/a/b/pids.max" => "10",
        "/sys/fs/cgroup/a/b/pids.current" => "2",
        "/proc/pressure/cpu" => "some avg10=1.01 avg60=2.00 avg300=0.00 total=77",
        "/sys/fs/cgroup/a/memory.pressure" => "some avg10=1.23 avg60=0.00 avg300=0.00 total=99",
        "/sys/fs/cgroup/a/b/io.pressure" => "some avg10=0.09 avg60=0.00 avg300=0.00 total=42",
        key if key.ends_with(".pressure") || key.starts_with("/proc/pressure/") => {
            "some avg10=0.00 avg60=0.00 avg300=0.00 total=0"
        }
        _ => panic!("unexpected host input: {path:?}"),
    };
    Ok(value.into())
}

#[test]
fn intersect_scope_and_bound_launch_pressure() -> Result<()> {
    let o = view().sample(read)?;
    let limits = Pressure {
        cpu: 101,
        memory: 123,
        io: 9,
    };
    assert_eq!(o.pressure, limits);
    assert_eq!(o.pids, 6);
    let a = o.for_start(6, limits)?.unwrap();
    assert_eq!(a.cpus, BTreeSet::from([1, 2, 8]));
    assert_eq!((a.memory, a.disk, a.tasks), (5120, 987, 6));
    let unlimited = view().sample(|p, m| {
        if p.ends_with("pids.max") && p.parent() != Some(Path::new(ROOT)) {
            Ok("max".into())
        } else {
            read(p, m)
        }
    })?;
    assert_eq!(unlimited.pids, 98);
    assert_eq!(unlimited.for_start(8, limits)?.unwrap().tasks, 8);
    assert!(unlimited.for_start(9, limits)?.is_none());
    assert!(o.for_start(7, limits)?.is_none());
    for stricter in [
        Pressure { cpu: 100, ..limits },
        Pressure {
            memory: 122,
            ..limits
        },
        Pressure { io: 8, ..limits },
    ] {
        assert!(o.for_start(1, stricter)?.is_none());
    }
    assert!(o.for_start(0, limits).is_err());
    assert!(o
        .for_start(
            1,
            Pressure {
                cpu: 10_001,
                ..limits
            }
        )
        .is_err());
    Ok(())
}

#[test]
fn system_and_operator_caps_survive_an_unlimited_or_overdrawn_group() -> Result<()> {
    let mut v = view();
    v.scratch_available_bytes = 9999;
    v.pid_headroom = 5;
    let o = v.sample(|p, m| {
        if p.starts_with("/sys/fs/cgroup/a") && p.ends_with("memory.max") {
            Ok("max".into())
        } else {
            read(p, m)
        }
    })?;
    assert_eq!(
        (
            o.available.memory,
            o.available.disk,
            o.pids,
            o.available.tasks
        ),
        (11_264, 1024, 3, 3)
    );
    let o = v.sample(|p, m| {
        if p == Path::new(MEMBER) {
            Ok("0::/".into())
        } else if p == Path::new("/proc/meminfo") {
            Ok("MemAvailable: 128 kB".into())
        } else {
            read(p, m)
        }
    })?;
    assert_eq!(o.available.memory, v.budget.memory);
    let o = v.sample(|p, m| {
        if p.starts_with("/sys/fs/cgroup/a")
            && (p.ends_with("memory.max") || p.ends_with("pids.max"))
        {
            Ok("1".into())
        } else {
            read(p, m)
        }
    })?;
    assert_eq!((o.available.memory, o.pids, o.available.tasks), (0, 0, 0));
    Ok(())
}

#[test]
fn never_fall_back_to_host_totals_on_incomplete_evidence() {
    for (name, value) in [
        (MEMBER, "0::/../a"),
        (MEMBER, "0::/a\n\n"),
        ("/sys/fs/cgroup/memory.max", "max"),
        ("/sys/fs/cgroup/pids.max", "10"),
        (MEMBER, "0::/a (deleted)"),
        (MEMBER, "1:cpu:/a\n0::/a"),
        (CPU, "Cpus_allowed: ffff"),
        (
            "/proc/thread-self/mountinfo",
            "4 2 0:10 / /sys/fs/cgroup ro",
        ),
        ("/sys/fs/cgroup/a/pids.current", "18446744073709551616"),
        (CPU, "Cpus_allowed_list: 1-3,3"),
        (CPU, "Cpus_allowed_list: 2-1"),
        (CPU, "Cpus_allowed_list: 4294967296"),
        (CPU, "Cpus_allowed_list: 1\nCpus_allowed_list: 2"),
        ("/proc/meminfo", "MemAvailable: 18446744073709551615 kB"),
        ("/proc/meminfo", "MemAvailable: 50 MB"),
        ("/proc/pressure/cpu", "some avg10=nan"),
        ("/proc/pressure/cpu", "some avg10=0.01"),
        (
            "/proc/pressure/io",
            "some avg10=0.01 avg10=0.10 avg60=2.00 avg300=0.00 total=77",
        ),
        ("/proc/pressure/memory", "some avg10=100.01"),
        ("/sys/fs/cgroup/cgroup.controllers", "cpu pids"),
        ("/sys/fs/cgroup/a/pids.max", "-1"),
        ("/sys/fs/cgroup/a/b/memory.current", "invalid"),
    ] {
        assert!(
            view()
                .sample(|p, m| if p == Path::new(name) {
                    Ok(value.into())
                } else {
                    read(p, m)
                })
                .is_err(),
            "{name}: {value}"
        );
    }
    assert!(view()
        .sample(|p, m| if p.ends_with("a/memory.current") {
            Err(invalid("unreadable"))
        } else {
            read(p, m)
        })
        .is_err());
}

#[test]
fn reject_partial_mounts_and_changed_membership() {
    for mounts in [
        MOUNT.repeat(2),
        MOUNT.replace(" / ", " /subtree "),
        MOUNT.replace("cgroup2", "tmpfs"),
        MOUNT.replace(ROOT, "/wrong"),
    ] {
        assert!(membership("0::/a/b", &mounts, Path::new(ROOT)).is_err());
    }
    let seen = Cell::new(false);
    assert!(view()
        .sample(|p, m| if p == Path::new(MEMBER) && seen.replace(true) {
            Ok("0::/a/c".into())
        } else {
            read(p, m)
        })
        .is_err());
    let mut v = view();
    v.cgroup_root = Path::new("/proc");
    assert!(v.observe().is_err());
}

#[test]
fn no_launch_if_any_available_dimension_is_empty() -> Result<()> {
    for mode in ["memory", "cpu", "disk"] {
        let mut v = view();
        if mode == "memory" {
            v.memory_floor = 6144;
        } else if mode == "disk" {
            v.scratch_available_bytes = 0;
        }
        let o = v.sample(|p, m| {
            if mode == "cpu" && p == Path::new(CPU) {
                Ok("Cpus_allowed_list: 6-7".into())
            } else {
                read(p, m)
            }
        })?;
        assert!(o.for_start(1, o.pressure)?.is_none(), "{mode}");
    }
    Ok(())
}

const UNIT: &str = "/sys/fs/cgroup/user.slice/watt.service";
const UNIT_CEILINGS: UnitLimits = UnitLimits {
    cpu_quota_us: 150_000,
    cpu_period_us: 100_000,
    memory_bytes: 4096,
    swap_bytes: 0,
    tasks: 8,
};

fn read_unit(path: &Path, mount: Option<u64>) -> Result<String> {
    assert_eq!(mount, path.starts_with(ROOT).then_some(4));
    let value = match path.to_str().unwrap() {
        MEMBER | "/proc/self/cgroup" => "0::/user.slice/watt.service\n",
        "/proc/thread-self/mountinfo" => MOUNT,
        "/sys/fs/cgroup/cgroup.controllers" => "cpu memory io pids",
        "/sys/fs/cgroup/user.slice/memory.max" | "/sys/fs/cgroup/user.slice/pids.max" => "max",
        file if path.parent() == Some(Path::new(UNIT)) => {
            match path.file_name().unwrap().to_str().unwrap() {
                "cgroup.type" => "domain",
                "cpu.max" => "75000 50000\n",
                "cpu.max.burst" | "memory.swap.max" => "0",
                "memory.max" => "4096",
                "pids.max" => "8",
                _ => panic!("unexpected unit control: {file}"),
            }
        }
        _ if path.parent() == Some(Path::new(ROOT)) => {
            return Err(std::io::ErrorKind::NotFound.into())
        }
        _ => panic!("unexpected unit probe: {path:?}"),
    };
    Ok(value.into())
}

#[test]
fn verifies_exact_worker_cgroup_and_aggregate_cpu_ratio() -> Result<()> {
    let (root, unit) = (Path::new(ROOT), Path::new(UNIT));
    assert_eq!(
        verify_unit_sample(root, unit, UNIT_CEILINGS, read_unit)?.0,
        4
    );
    let limits = UnitLimits {
        cpu_quota_us: u64::MAX,
        cpu_period_us: u64::MAX,
        ..UNIT_CEILINGS
    };
    assert_eq!(
        verify_unit_sample(root, unit, limits, |p, m| {
            if p.ends_with("cpu.max") && p.parent() == Some(unit) {
                Ok(format!("{} {}", u64::MAX - 1, u64::MAX))
            } else {
                read_unit(p, m)
            }
        })?
        .0,
        4
    );
    for wrong in [
        root,
        Path::new("/sys/fs/cgroup.other/a"),
        Path::new("user.slice/watt.service"),
    ] {
        assert!(
            verify_unit_sample(root, wrong, UNIT_CEILINGS, |_, _| panic!(
                "invalid path was read"
            ))
            .is_err()
        );
    }
    Ok(())
}

#[test]
fn rejects_missing_unlimited_excess_or_unstable_unit_controls() {
    // A one-unit excess on either side of the ratio must survive integer
    // rounding. Keep all other controls and both membership samples valid.
    let root = Path::new(ROOT);
    let unit = Path::new(UNIT);
    for (quota, period, allowed) in [
        (u64::MAX - 1, u64::MAX - 1, true),
        (u64::MAX, u64::MAX - 1, false),
        (u64::MAX - 1, u64::MAX - 2, false),
    ] {
        let limits = UnitLimits {
            cpu_quota_us: u64::MAX,
            cpu_period_us: u64::MAX,
            ..UNIT_CEILINGS
        };
        let observed = verify_unit_sample(root, unit, limits, |p, m| {
            if p == unit.join("cpu.max") {
                Ok(format!("{quota} {period}"))
            } else {
                read_unit(p, m)
            }
        });
        if allowed {
            assert_eq!(observed.unwrap().0, 4);
        } else {
            assert_eq!(
                observed.unwrap_err().to_string(),
                "worker cgroup CPU ceiling exceeds the grant"
            );
        }
    }
    for (name, value) in [
        ("/proc/self/cgroup", "0::/user.slice/other.service"),
        (MEMBER, "0::/user.slice/watt.service/nested"),
        ("/sys/fs/cgroup/cgroup.controllers", "cpu pids"),
        ("/sys/fs/cgroup/cpu.max", "max 100000"),
        (
            "/sys/fs/cgroup/user.slice/watt.service/cgroup.type",
            "domain threaded",
        ),
        (
            "/sys/fs/cgroup/user.slice/watt.service/cpu.max",
            "max 50000",
        ),
        ("/sys/fs/cgroup/user.slice/watt.service/cpu.max", "75000 0"),
        (
            "/sys/fs/cgroup/user.slice/watt.service/cpu.max",
            "75001 50000",
        ),
        (
            "/sys/fs/cgroup/user.slice/watt.service/cpu.max",
            "75000 50000 0",
        ),
        ("/sys/fs/cgroup/user.slice/watt.service/cpu.max.burst", "1"),
        ("/sys/fs/cgroup/user.slice/watt.service/memory.max", "max"),
        ("/sys/fs/cgroup/user.slice/watt.service/memory.max", "4097"),
        (
            "/sys/fs/cgroup/user.slice/watt.service/memory.swap.max",
            "max",
        ),
        (
            "/sys/fs/cgroup/user.slice/watt.service/memory.swap.max",
            "1",
        ),
        ("/sys/fs/cgroup/user.slice/watt.service/pids.max", "max"),
        ("/sys/fs/cgroup/user.slice/watt.service/pids.max", "9"),
    ] {
        assert!(
            verify_unit_sample(root, unit, UNIT_CEILINGS, |p, m| {
                if p == Path::new(name) {
                    Ok(value.into())
                } else {
                    read_unit(p, m)
                }
            })
            .is_err(),
            "{name}: {value}"
        );
    }
    assert!(verify_unit_sample(root, unit, UNIT_CEILINGS, |p, m| {
        if p == unit.join("memory.swap.max") {
            Err(std::io::ErrorKind::NotFound.into())
        } else {
            read_unit(p, m)
        }
    })
    .is_err());
    let first = Cell::new(true);
    assert!(verify_unit_sample(root, unit, UNIT_CEILINGS, |p, m| {
        if p == unit.join("pids.max") && !first.replace(false) {
            Ok("7".into())
        } else {
            read_unit(p, m)
        }
    })
    .is_err());

    let first = Cell::new(true);
    assert!(verify_unit_sample(root, unit, UNIT_CEILINGS, |p, m| {
        if p == Path::new(MEMBER) && !first.replace(false) {
            Ok("0::/user.slice/other.service".into())
        } else {
            read_unit(p, m)
        }
    })
    .is_err());
}

#[test]
fn tighter_ancestors_reduce_the_static_unit_capacity() -> Result<()> {
    let (root, unit) = (Path::new(ROOT), Path::new(UNIT));
    let (_, leaf, capacity) = verify_unit_sample(root, unit, UNIT_CEILINGS, |path, mount| {
        if path == root.join("user.slice/memory.max") {
            Ok("2048".into())
        } else if path == root.join("user.slice/pids.max") {
            Ok("6".into())
        } else {
            read_unit(path, mount)
        }
    })?;
    assert_eq!((leaf.memory_bytes, leaf.tasks), (4096, 8));
    assert_eq!(capacity, (2048, 6));
    let first = Cell::new(true);
    assert!(
        verify_unit_sample(root, unit, UNIT_CEILINGS, |path, mount| {
            if path == root.join("user.slice/pids.max") && !first.replace(false) {
                Ok("6".into())
            } else {
                read_unit(path, mount)
            }
        })
        .is_err()
    );
    Ok(())
}

#[test]
fn permission_errors_are_not_absent_root_controls() {
    use std::io::ErrorKind;
    let (root, unit) = (Path::new(ROOT), Path::new(UNIT));
    let denied = |p: &Path| p == root.join("memory.max");
    let worker = verify_unit_sample(root, unit, UNIT_CEILINGS, |p, m| {
        if denied(p) {
            return Err(ErrorKind::PermissionDenied.into());
        }
        read_unit(p, m)
    });
    let host = view().sample(|p, m| {
        if denied(p) {
            return Err(ErrorKind::PermissionDenied.into());
        }
        read(p, m)
    });
    assert_eq!(worker.err().unwrap().kind(), ErrorKind::PermissionDenied);
    assert_eq!(host.err().unwrap().kind(), ErrorKind::PermissionDenied);
    assert_eq!(
        read_sample(Path::new("/"), Some(0))
            .unwrap_err()
            .to_string(),
        "invalid cgroup control"
    );
    assert!(verify_unit(root, root, UNIT_CEILINGS).is_err());
    let zero = UnitLimits {
        tasks: 0,
        ..UNIT_CEILINGS
    };
    assert_eq!(
        verify_unit_sample(root, unit, zero, |_, _| panic!(
            "invalid limits must fail before reading controls"
        ))
        .err()
        .unwrap()
        .to_string(),
        "invalid operator worker ceilings"
    );
}

#[test]
fn pinned_control_read_requires_the_exact_mount_and_a_regular_file() -> Result<()> {
    // Use a real procfs file, independent of cgroup delegation and quotas.
    let file = Path::new("/proc/version");
    let mount = fd_mount_id(&pin_path(file)?)?;
    assert_eq!(read_sample(file, Some(mount))?, fs::read_to_string(file)?);
    assert_eq!(
        read_sample(file, Some(0)).unwrap_err().to_string(),
        "invalid cgroup control"
    );
    assert_eq!(
        verify_unit(Path::new("/proc"), file, UNIT_CEILINGS)
            .unwrap_err()
            .to_string(),
        "expected worker cgroup directory"
    );
    Ok(())
}

#[test]
fn unit_seal_rejects_a_different_directory_on_the_same_mount() -> Result<()> {
    let path = Path::new("/proc").join(std::process::id().to_string());
    let pinned = pin_path(&path)?;
    let replacement = path.join("task");
    let mount = fd_mount_id(&pinned)?;
    assert_eq!(fd_mount_id(&pin_path(&replacement)?)?, mount);
    let (_, controls, capacities) =
        verify_unit_sample(Path::new(ROOT), Path::new(UNIT), UNIT_CEILINGS, read_unit)?;
    // Only the final directory comparison is under test. No cgroup
    // controls are changed and no successful seal is accepted here.
    let result = seal_unit_sample(
        &replacement,
        &pinned,
        &pinned.metadata()?,
        (mount, controls, capacities),
    );
    assert_eq!(
        result.unwrap_err().to_string(),
        "worker cgroup changed during verification"
    );
    Ok(())
}
