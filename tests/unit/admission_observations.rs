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
