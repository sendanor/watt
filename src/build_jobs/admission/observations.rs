//! Read-only Linux inputs for the cooperating host controller. Sample on the
//! launch thread immediately before try_start. This neither sets affinity nor
//! enforces process-tree limits. A changing host is not an atomic snapshot.
use super::{check, descriptor, fd_mount_id, id, invalid, mount_path, pin_path, Available, Budget};
use std::collections::BTreeSet;
use std::fs;
use std::io::Result;
use std::path::{Path, PathBuf};

/// Operator inputs, never supplied by a job. The operator must attest that
/// procfs and this full cgroup2 hierarchy belong to the launch host. A mount
/// root of "/" alone cannot rule out ancestors hidden by a cgroup namespace.
pub struct HostView<'a> {
    pub budget: &'a Budget,
    pub cgroup_root: &'a Path,
    pub memory_floor: u64,
    pub pid_floor: u64,
    /// Independently checked upper bounds accounting for other reservations,
    /// the host task limit and usable bytes on the actual scratch filesystem.
    pub pid_headroom: u64,
    pub scratch_available_bytes: u64,
}

/// Worst PSI "some" avg10 across the host and job ancestors, in hundredths
/// of a percent. Keep thresholds explicit, including a deliberate zero.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Pressure {
    pub cpu: u16,
    pub memory: u16,
    pub io: u16,
}

#[derive(Debug)]
pub struct Observation {
    available: Available,
    pub pids: u64,
    pub pressure: Pressure,
}

impl Observation {
    /// A valid but temporarily insufficient observation means wait. Include
    /// any reserved but not yet started threads in the controller's demand.
    pub fn for_start(&self, tasks: u64, ceiling: Pressure) -> Result<Option<&Available>> {
        check(
            tasks > 0 && ceiling.cpu <= 10000 && ceiling.memory <= 10000 && ceiling.io <= 10000,
            "invalid host observation policy",
        )?;
        Ok((!self.available.cpus.is_empty()
            && self.available.memory > 0
            && self.available.disk > 0
            && self.pids.min(self.available.tasks) >= tasks
            && self.pressure.cpu <= ceiling.cpu
            && self.pressure.memory <= ceiling.memory
            && self.pressure.io <= ceiling.io)
            .then_some(&self.available))
    }
}

fn number(s: &str) -> Result<u64> {
    check(
        s.bytes().all(|c| c.is_ascii_digit()),
        "invalid host counter",
    )?;
    s.parse().map_err(|_| invalid("invalid host counter"))
}

fn field<'a>(s: &'a str, name: &str) -> Result<&'a str> {
    let mut matches = s.lines().filter_map(|line| line.strip_prefix(name));
    let value = matches
        .next()
        .ok_or_else(|| invalid("missing host field"))?;
    check(matches.next().is_none(), "ambiguous host field")?;
    Ok(value.trim())
}

fn affinity(status: &str, allowed: &BTreeSet<u32>) -> Result<BTreeSet<u32>> {
    let mut cpus = BTreeSet::new();
    let mut previous = None;
    for part in field(status, "Cpus_allowed_list:")?.split(',') {
        let (lo, hi) = part.split_once('-').unwrap_or((part, part));
        let (lo, hi) = (number(lo)?, number(hi)?);
        check(
            lo <= hi && hi <= u64::from(u32::MAX) && previous.is_none_or(|last| last < lo),
            "invalid CPU affinity",
        )?;
        // Never expand an observed range beyond the operator's own CPU set.
        cpus.extend(allowed.range(lo as u32..=hi as u32));
        previous = Some(hi);
    }
    Ok(cpus)
}

fn psi(text: &str) -> Result<u16> {
    let mut fields = field(text, "some ")?.split_ascii_whitespace();
    let mut next = |key: &str| {
        fields
            .next()
            .and_then(|v| v.strip_prefix(key))
            .ok_or_else(|| invalid("invalid PSI row"))
    };
    let percent = |s: &str| -> Result<u16> {
        let (whole, fraction) = s
            .split_once('.')
            .ok_or_else(|| invalid("invalid PSI percent"))?;
        let digits = fraction.len();
        let (whole, fraction) = (number(whole)?, number(fraction)?);
        check(
            digits == 2 && (whole < 100 || whole == 100 && fraction == 0),
            "invalid PSI percent",
        )?;
        Ok((whole * 100 + fraction) as u16)
    };
    let avg = percent(next("avg10=")?)?;
    percent(next("avg60=")?)?;
    percent(next("avg300=")?)?;
    number(next("total=")?)?;
    check(fields.next().is_none(), "unexpected PSI field")?;
    Ok(avg)
}

fn membership(text: &str, mounts: &str, root: &Path) -> Result<(u64, PathBuf)> {
    let path = text
        .strip_suffix('\n')
        .unwrap_or(text)
        .strip_prefix("0::/")
        .ok_or_else(|| invalid("expected unified cgroup membership"))?;
    check(
        !path.ends_with(" (deleted)")
            && !path.chars().any(char::is_control)
            && (path.is_empty() || path.split('/').all(|c| !matches!(c, "" | "." | ".."))),
        "invalid cgroup membership",
    )?;
    let mut mount = None;
    for line in mounts.lines() {
        let (left, right) = line
            .split_once(" - ")
            .ok_or_else(|| invalid("invalid mountinfo"))?;
        let mut fields = left.split_ascii_whitespace();
        let id = number(fields.next().unwrap_or_default())?;
        let base = fields.nth(2);
        let point = mount_path(fields.next().unwrap_or_default())?;
        if point == root {
            check(
                mount.is_none()
                    && id > 0
                    && base == Some("/")
                    && right.starts_with("cgroup2 ")
                    && right.split_ascii_whitespace().count() >= 3,
                "expected one full cgroup2 mount",
            )?;
            mount = Some(id);
        }
    }
    Ok((
        mount.ok_or_else(|| invalid("missing cgroup2 mount"))?,
        root.join(path),
    ))
}

fn remaining(max: &str, current: &str) -> Result<u64> {
    let used = number(current.trim())?;
    match max.trim() {
        "max" => Ok(u64::MAX),
        cap => Ok(number(cap)?.saturating_sub(used)),
    }
}

fn read_sample(path: &Path, mount: Option<u64>) -> Result<String> {
    if let Some(expected) = mount {
        // Refuse bind-mounted controls, symlinks and special files before
        // reopening the exact pinned kernel file for reading.
        let file = pin_path(path)?;
        check(
            file.metadata()?.is_file() && fd_mount_id(&file)? == expected,
            "invalid cgroup control",
        )?;
        fs::read_to_string(descriptor(&file))
    } else {
        fs::read_to_string(path)
    }
}

/// Operator-pinned ceilings on the worker unit as a whole. CPU bandwidth is
/// the ratio of quota to period rather than a count of individual children.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UnitLimits {
    pub cpu_quota_us: u64,
    pub cpu_period_us: u64,
    pub memory_bytes: u64,
    pub swap_bytes: u64,
    pub tasks: u64,
}

const UNIT_LIMITS: [&str; 4] = ["cpu.max", "memory.max", "memory.swap.max", "pids.max"];

/// Recheck the process and dispatch thread in the exact operator-approved
/// domain on the full host cgroup2 mount. Call from inside the worker unit
/// immediately before dispatch. The operator owns the mount namespace,
/// disables delegation and keeps workers under the ordinary CPU scheduler.
/// This checks a live ceiling, not ownership of later scheduling or migration,
/// disk quotas, atomic control updates, or process-tree cleanup.
pub fn verify_unit(cgroup_root: &Path, unit: &Path, limits: UnitLimits) -> Result<()> {
    unit_seal(cgroup_root, unit, limits).map(|_| ())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct UnitSeal {
    mount: u64,
    directory: (u64, u64),
    controls: UnitLimits,
    memory_capacity: u64,
    task_capacity: u64,
}

impl UnitSeal {
    // Negative fixtures only. A zero mount and inode cannot identify any
    // observed cgroup. Never return this seal from the live observation path.
    #[cfg(test)]
    pub(in crate::build_jobs) fn invalidated_unit_seal(controls: UnitLimits) -> Self {
        Self {
            mount: 0,
            directory: (0, 0),
            controls,
            memory_capacity: 0,
            task_capacity: 0,
        }
    }

    pub(crate) fn capacities(&self) -> (u64, u64) {
        (self.memory_capacity, self.task_capacity)
    }
}

pub(crate) fn unit_seal(cgroup_root: &Path, unit: &Path, limits: UnitLimits) -> Result<UnitSeal> {
    check_unit_path(cgroup_root, unit)?;
    let pinned = pin_path(unit)?;
    let identity = pinned.metadata()?;
    check(identity.is_dir(), "expected worker cgroup directory")?;
    let sample = verify_unit_sample(cgroup_root, unit, limits, read_sample)?;
    seal_unit_sample(unit, &pinned, &identity, sample)
}

fn seal_unit_sample(
    unit: &Path,
    pinned: &fs::File,
    identity: &fs::Metadata,
    sample: (u64, UnitLimits, (u64, u64)),
) -> Result<UnitSeal> {
    let (mount, controls, (memory_capacity, task_capacity)) = sample;
    let current = pin_path(unit)?;
    check(
        fd_mount_id(pinned)? == mount
            && fd_mount_id(&current)? == mount
            && id(identity) == id(&current.metadata()?),
        "worker cgroup changed during verification",
    )?;
    Ok(UnitSeal {
        mount,
        directory: id(identity),
        controls,
        memory_capacity,
        task_capacity,
    })
}

fn check_unit_path(cgroup_root: &Path, unit: &Path) -> Result<()> {
    check(
        cgroup_root.is_absolute() && unit.starts_with(cgroup_root) && unit != cgroup_root,
        "expected an exact worker unit below the host cgroup root",
    )
}

fn unit_limits(read: impl Fn(&str) -> Result<String>) -> Result<UnitLimits> {
    check(
        read("cgroup.type")?.trim() == "domain",
        "expected a domain cgroup",
    )?;
    let cpu = read("cpu.max")?;
    let mut fields = cpu.split_ascii_whitespace();
    let cpu_quota_us = number(fields.next().unwrap_or_default())?;
    let cpu_period_us = number(fields.next().unwrap_or_default())?;
    check(
        fields.next().is_none() && cpu_quota_us > 0 && cpu_period_us > 0,
        "invalid cgroup CPU ceiling",
    )?;
    check(
        number(read("cpu.max.burst")?.trim())? == 0,
        "unexpected cgroup CPU burst",
    )?;
    Ok(UnitLimits {
        cpu_quota_us,
        cpu_period_us,
        memory_bytes: number(read("memory.max")?.trim())?,
        swap_bytes: number(read("memory.swap.max")?.trim())?,
        tasks: number(read("pids.max")?.trim())?,
    })
}

fn verify_unit_sample(
    root: &Path,
    unit: &Path,
    limits: UnitLimits,
    read: impl Fn(&Path, Option<u64>) -> Result<String>,
) -> Result<(u64, UnitLimits, (u64, u64))> {
    verify_controls(root, unit, limits, &read)
}

type ReadControl<'a> = dyn Fn(&Path, Option<u64>) -> Result<String> + 'a;

fn verify_controls(
    root: &Path,
    unit: &Path,
    limits: UnitLimits,
    read: &ReadControl<'_>,
) -> Result<(u64, UnitLimits, (u64, u64))> {
    check_unit_path(root, unit)?;
    check(
        limits.cpu_quota_us > 0
            && limits.cpu_period_us > 0
            && limits.memory_bytes > 0
            && limits.tasks > 0,
        "invalid operator worker ceilings",
    )?;
    let proc = |name| read(Path::new(name), None);
    let scope = || -> Result<u64> {
        let mounts = proc("/proc/thread-self/mountinfo")?;
        let (mount, process) = membership(&proc("/proc/self/cgroup")?, &mounts, root)?;
        let thread = membership(&proc("/proc/thread-self/cgroup")?, &mounts, root)?;
        check(
            process == unit && thread == (mount, process),
            "worker outside the approved cgroup",
        )?;
        Ok(mount)
    };
    let mount = scope()?;
    let controllers = read(&root.join("cgroup.controllers"), Some(mount))?;
    for name in ["cpu", "memory", "pids"] {
        check(
            controllers
                .split_ascii_whitespace()
                .any(|entry| entry == name),
            "missing worker cgroup controller",
        )?;
    }
    // A non-root subtree under a private namespace may report mount root "/".
    // Refuse root controls that exist only on non-root kernel cgroups.
    for name in UNIT_LIMITS {
        match read(&root.join(name), Some(mount)) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(error) => return Err(error),
            Ok(_) => return Err(invalid("cgroup ancestors hidden at mount root")),
        }
    }
    let sample = || unit_limits(|name| read(&unit.join(name), Some(mount)));
    let observed = sample()?;
    // u128 can represent the exact product of any two u64 values.
    check(
        u128::from(observed.cpu_quota_us) * u128::from(limits.cpu_period_us)
            <= u128::from(limits.cpu_quota_us) * u128::from(observed.cpu_period_us),
        "worker cgroup CPU ceiling exceeds the grant",
    )?;
    check(
        observed.memory_bytes <= limits.memory_bytes
            && observed.swap_bytes <= limits.swap_bytes
            && observed.tasks <= limits.tasks,
        "worker cgroup memory, swap or task ceiling exceeds the grant",
    )?;
    let ancestor_limits = || -> Result<(u64, u64)> {
        let mut capacity = (observed.memory_bytes, observed.tasks);
        for parent in unit.ancestors().skip(1).take_while(|dir| *dir != root) {
            let ceiling = |name| -> Result<u64> {
                match read(&parent.join(name), Some(mount))?.trim() {
                    "max" => Ok(u64::MAX),
                    value => number(value),
                }
            };
            capacity.0 = capacity.0.min(ceiling("memory.max")?);
            capacity.1 = capacity.1.min(ceiling("pids.max")?);
        }
        Ok(capacity)
    };
    let capacity = ancestor_limits()?;
    check(
        sample()? == observed && ancestor_limits()? == capacity && scope()? == mount,
        "worker cgroup changed during verification",
    )?;
    Ok((mount, observed, capacity))
}

impl HostView<'_> {
    pub fn observe(&self) -> Result<Observation> {
        self.sample(read_sample)
    }

    fn sample(&self, read: impl Fn(&Path, Option<u64>) -> Result<String>) -> Result<Observation> {
        self.sample_controls(&read)
    }

    fn sample_controls(&self, read: &ReadControl<'_>) -> Result<Observation> {
        let proc = |name| read(Path::new(name), None);
        let scope = || -> Result<_> {
            let (id, path) = membership(
                &proc("/proc/thread-self/cgroup")?,
                &proc("/proc/thread-self/mountinfo")?,
                self.cgroup_root,
            )?;
            Ok((
                id,
                path,
                affinity(&proc("/proc/thread-self/status")?, &self.budget.cpus)?,
            ))
        };
        let before = scope()?;
        let control = |dir: &Path, file: &str| read(&dir.join(file), Some(before.0));
        let controllers = control(self.cgroup_root, "cgroup.controllers")?;
        for required in ["memory", "pids"] {
            check(
                controllers
                    .split_ascii_whitespace()
                    .any(|name| name == required),
                "missing cgroup controller",
            )?;
        }
        // A private cgroup namespace can report "/" for a non-root
        // directory. The kernel exposes these limits only below the root.
        for file in ["memory.max", "pids.max"] {
            match control(self.cgroup_root, file) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                Err(e) => return Err(e),
                Ok(_) => return Err(invalid("cgroup ancestors hidden at mount root")),
            }
        }
        let info = proc("/proc/meminfo")?;
        let kb = field(&info, "MemAvailable:")?
            .strip_suffix(" kB")
            .ok_or_else(|| invalid("invalid MemAvailable units"))?;
        let mut memory = number(kb)?
            .checked_mul(1024)
            .ok_or_else(|| invalid("MemAvailable overflow"))?;
        let mut pids = self.pid_headroom;
        let mut pressure = Pressure {
            cpu: psi(&proc("/proc/pressure/cpu")?)?,
            memory: psi(&proc("/proc/pressure/memory")?)?,
            io: psi(&proc("/proc/pressure/io")?)?,
        };
        for dir in before.1.ancestors().take_while(|d| *d != self.cgroup_root) {
            memory = memory.min(remaining(
                &control(dir, "memory.max")?,
                &control(dir, "memory.current")?,
            )?);
            pids = pids.min(remaining(
                &control(dir, "pids.max")?,
                &control(dir, "pids.current")?,
            )?);
            pressure.cpu = pressure.cpu.max(psi(&control(dir, "cpu.pressure")?)?);
            pressure.memory = pressure.memory.max(psi(&control(dir, "memory.pressure")?)?);
            pressure.io = pressure.io.max(psi(&control(dir, "io.pressure")?)?);
        }
        check(scope()? == before, "host observation scope changed")?;
        let pids = pids.saturating_sub(self.pid_floor);
        Ok(Observation {
            available: Available {
                cpus: before.2,
                memory: self
                    .budget
                    .memory
                    .min(memory.saturating_sub(self.memory_floor)),
                disk: self.budget.disk.min(self.scratch_available_bytes),
                tasks: self.budget.tasks.min(pids),
            },
            pids,
            pressure,
        })
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/admission_observations.rs"]
mod tests;
