//! One local recipe on a sealed input tree. The caller owns the private
//! directory until both the WATT process and its output readers have stopped.
use super::admission::{descriptor, fd_mount_id, pin_path};
use super::{Identity, Recipe};
use anyhow::{ensure, Context, Result};
use std::collections::BTreeMap;
use std::fs::{self, File, Metadata};
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug)]
pub(super) struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str("WATT job cancelled")
    }
}

impl std::error::Error for Cancelled {}

#[derive(Debug)]
pub(super) struct Execution {
    pub(super) status: i32,
    pub(super) stdout: Vec<u8>,
    pub(super) stderr: Vec<u8>,
    pub(super) wasm: Option<Vec<u8>>,
    pub(super) profile_manifest: Option<Vec<u8>>,
}

/// Numeric operator settings for the sealed build and test recipes. Omitted
/// keys keep the pinned CLI's defaults and compiler-to-command fallbacks.
/// Only this reader can construct the map. A request cannot supply keys.
#[derive(Clone, Debug, serde::Serialize)]
pub struct HostLimits(BTreeMap<&'static str, u64>);

impl HostLimits {
    pub(super) fn worker_settings(&self) -> &BTreeMap<&'static str, u64> {
        &self.0
    }

    pub(super) fn case_limit(&self) -> u64 {
        self.0
            .get("WATT_TEST_CASES")
            .copied()
            .unwrap_or(crate::suite::DEFAULT_CASE_LIMIT)
    }

    pub(super) fn read() -> Result<Self> {
        let mut settings = BTreeMap::new();
        for key in [
            "WATT_MEMORY_BYTES",
            "WATT_TABLE_ELEMENTS",
            "WATT_TEST_CASES",
            "WATT_TEST_FUEL",
            "WATT_RUN_FUEL",
            "WATT_COMMAND_FUEL",
            "WATT_COMMAND_TIMEOUT_MS",
            "WATT_COMPILER_FUEL",
            "WATT_COMPILER_TIMEOUT_MS",
            "WATT_DISK_FILES",
            "WATT_DISK_DIRECTORIES",
            "WATT_DISK_FILE_BYTES",
            "WATT_DISK_BYTES",
        ] {
            // The CLI rejects explicit zero. A zero default therefore
            // distinguishes absence without a second environment read.
            let value = crate::host::allowance(key, 0)?;
            if value != 0 {
                settings.insert(key, value);
            }
        }
        Ok(Self(settings))
    }
}

/// Operator reservations sampled for a single trusted, non-spawning
/// process. Polling can miss transient peaks. It is not a cgroup limit.
pub(super) struct Resources {
    pub(super) memory: u64,
    pub(super) disk: u64,
    pub(super) tasks: u64,
    pub(super) service_unit: Option<Arc<super::reserved::ServiceUnit>>,
}

struct WatchedTree<'a> {
    root: &'a Path,
    pin: File,
    mount: u64,
}

impl<'a> WatchedTree<'a> {
    fn new(root: &'a Path) -> Result<Self> {
        let pin = pin_path(root)?;
        ensure!(
            pin.metadata()?.is_dir(),
            "expected a private WATT job directory"
        );
        let mount = fd_mount_id(&pin)?;
        Ok(Self { root, pin, mount })
    }
}

struct ResourceMonitor<'a> {
    work: WatchedTree<'a>,
    profiles: WatchedTree<'a>,
    budget: &'a Resources,
}

const SAMPLE_INTERVAL: Duration = Duration::from_millis(10);

// Linux may drop the address space before the exit becomes waitable.
// Permit one ordinary sampling interval for completion, never a second
// live sample in place of a missing one. Only the owned child's actual
// wait status can excuse the incomplete observation.
fn reaped_after_sample(
    deadline: Instant,
    mut reaped: impl FnMut() -> io::Result<bool>,
) -> io::Result<bool> {
    if reaped()? {
        return Ok(true);
    }
    thread::sleep(SAMPLE_INTERVAL.min(deadline.saturating_duration_since(Instant::now())));
    reaped()
}

fn verified_process_sample(
    usage: Result<Option<(u64, u64)>>,
    deadline: Instant,
    reaped: impl FnMut() -> io::Result<bool>,
) -> Result<Option<(u64, u64)>> {
    let reason = match usage {
        Ok(Some(usage)) => return Ok(Some(usage)),
        Ok(None) => anyhow::anyhow!("terminal process state without a confirmed reap"),
        Err(error) => error,
    };
    match reaped_after_sample(deadline, reaped) {
        Ok(true) => Ok(None),
        Ok(false) => Err(anyhow::anyhow!("sample WATT child resources: {reason}")),
        Err(wait) => Err(anyhow::anyhow!(
            "sample WATT child resources: {reason}; could not confirm reap: {wait}"
        )),
    }
}

fn process_usage(status: &str) -> Result<Option<(u64, u64)>> {
    let field = |key| status.lines().find_map(|line| line.strip_prefix(key));
    let state = field("State:")
        .and_then(|value| value.split_ascii_whitespace().next())
        .context("missing WATT process state")?;
    // The kernel can omit VmRSS for a zombie. The next try_wait/wait,
    // rather than this sample, owns the child's completion proof.
    if matches!(state, "Z" | "X" | "x") {
        return Ok(None);
    }
    let mut rss = field("VmRSS:")
        .context("missing WATT process resident memory")?
        .split_ascii_whitespace();
    let kib = rss
        .next()
        .context("missing WATT process RSS value")?
        .parse::<u64>()?;
    ensure!(
        rss.next() == Some("kB") && rss.next().is_none(),
        "invalid WATT process RSS unit"
    );
    let memory = kib.checked_mul(1024).context("WATT process RSS overflow")?;
    let tasks = field("Threads:")
        .context("missing WATT process thread count")?
        .trim()
        .parse::<u64>()?;
    ensure!(tasks > 0, "invalid WATT process thread count");
    Ok(Some((memory, tasks)))
}

fn add_blocks(bytes: &mut u64, meta: &Metadata, maximum: u64) -> Result<()> {
    // Linux st_blocks counts allocated 512-byte blocks, including
    // allocations made by sparse files and directory metadata.
    let used = meta
        .blocks()
        .checked_mul(512)
        .context("WATT job disk accounting overflow")?;
    *bytes = bytes
        .checked_add(used)
        .context("WATT job disk accounting overflow")?;
    ensure!(
        *bytes <= maximum,
        "WATT job allocated disk exceeds {maximum} bytes"
    );
    Ok(())
}

// A file may disappear between enumeration and stat. Only a missing
// entry is harmless. Propagate every other sampling error to the owner.
fn sampled_entry(metadata: io::Result<Metadata>) -> io::Result<Option<Metadata>> {
    match metadata {
        Ok(meta) => Ok(Some(meta)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

// DirEntry::metadata does not follow symlinks. The descriptor also
// keeps this enumeration bound to the checked directory. Only a file
// that vanished after enumeration is harmless.
fn charge_entry(
    entry: &fs::DirEntry,
    path: &Path,
    device: u64,
    directories: &mut Vec<(std::path::PathBuf, u64)>,
    used: &mut u64,
    maximum: u64,
) -> Result<()> {
    let Some(entry_meta) = sampled_entry(entry.metadata())? else {
        return Ok(());
    };
    ensure!(
        entry_meta.dev() == device,
        "WATT job storage crossed devices"
    );
    if entry_meta.is_dir() {
        directories.push((path.join(entry.file_name()), entry_meta.ino()));
    } else {
        ensure!(
            entry_meta.is_file() && entry_meta.nlink() == 1,
            "unexpected WATT job file type or link"
        );
        add_blocks(used, &entry_meta, maximum)?;
    }
    Ok(())
}

fn tree_blocks(
    tree: &WatchedTree<'_>,
    used: &mut u64,
    maximum: u64,
    limits: &Limits<'_>,
) -> Result<()> {
    let top = tree.pin.metadata()?;
    let mut directories = vec![(tree.root.to_owned(), top.ino())];
    while let Some((path, inode)) = directories.pop() {
        limits.check()?;
        let dir = pin_path(&path)?;
        let meta = dir.metadata()?;
        ensure!(
            meta.is_dir()
                && meta.dev() == top.dev()
                && meta.ino() == inode
                && fd_mount_id(&dir)? == tree.mount,
            "WATT job directory changed during sampling"
        );
        add_blocks(used, &meta, maximum)?;
        for entry in fs::read_dir(descriptor(&dir))? {
            limits.check()?;
            charge_entry(&entry?, &path, top.dev(), &mut directories, used, maximum)?;
        }
    }
    Ok(())
}

impl ResourceMonitor<'_> {
    fn verify_service_unit(&self) -> Result<()> {
        if let Some(unit) = &self.budget.service_unit {
            unit.verify(&self.work.pin, &self.profiles.pin)?;
        }
        Ok(())
    }

    fn disk(&self, limits: &Limits<'_>) -> Result<()> {
        let mut used = 0;
        tree_blocks(&self.work, &mut used, self.budget.disk, limits)?;
        tree_blocks(&self.profiles, &mut used, self.budget.disk, limits)
    }

    // True means try_wait already obtained this child's exit status.
    fn process_ended(&self, child: &mut Child, deadline: Instant) -> Result<bool> {
        let status = fs::read(format!("/proc/{}/status", child.id()));
        let usage = status
            .map_err(anyhow::Error::from)
            .and_then(|status| process_usage(&String::from_utf8_lossy(&status)));
        let Some((memory, tasks)) =
            verified_process_sample(usage, deadline, || Ok(child.try_wait()?.is_some()))?
        else {
            return Ok(true);
        };
        ensure!(
            memory <= self.budget.memory,
            "WATT job resident memory exceeds {} bytes",
            self.budget.memory
        );
        ensure!(
            tasks <= self.budget.tasks,
            "WATT job thread count exceeds {}",
            self.budget.tasks
        );
        Ok(false)
    }
}

// Charge both pipes as they drain, then the artifact against the same
// allowance. A limit violation never returns a truncated success.
const PIPE_GRACE: Duration = Duration::from_millis(250);

struct Limits<'a> {
    used: AtomicU64,
    limit: u64,
    deadline: Instant,
    cancelled: &'a AtomicBool,
}

impl Limits<'_> {
    fn check_deadline(&self, now: Instant) -> Result<()> {
        ensure!(now < self.deadline, "WATT job timed out");
        Ok(())
    }

    fn check(&self) -> Result<()> {
        ensure!(!self.cancelled.load(Ordering::Acquire), Cancelled);
        self.check_deadline(Instant::now())?;
        ensure!(
            self.used.load(Ordering::Relaxed) <= self.limit,
            "WATT job output exceeds {} bytes",
            self.limit
        );
        Ok(())
    }

    fn monitor(&self, child: &mut Child, resources: Option<&ResourceMonitor<'_>>) -> Result<()> {
        self.monitor_with_poll(child, resources, &mut |child| {
            Ok(child.try_wait()?.is_some())
        })
    }

    fn monitor_with_poll(
        &self,
        child: &mut Child,
        resources: Option<&ResourceMonitor<'_>>,
        poll: &mut dyn FnMut(&mut Child) -> io::Result<bool>,
    ) -> Result<()> {
        let mut next_disk = Instant::now();
        loop {
            self.check()?;
            if poll(child)? {
                return Ok(());
            }
            if let Some(resources) = resources {
                if resources.process_ended(child, self.deadline)? {
                    return Ok(());
                }
                if Instant::now() >= next_disk {
                    resources.disk(self)?;
                    next_disk = Instant::now() + Duration::from_millis(50);
                }
            }
            let remaining = self.deadline.saturating_duration_since(Instant::now());
            thread::sleep(SAMPLE_INTERVAL.min(remaining));
        }
    }

    // Output pipes may remain open in a descendant after the direct child
    // exits. Bound drain time; do not mistake a closed reader for observed
    // EOF. A cancelled/over-budget job still drains into a discard buffer so
    // ordinary cancellation can prove EOF without retaining extra output.
    fn collect_pipe(
        &self,
        mut source: File,
        child_done: &AtomicBool,
        eof: &AtomicBool,
    ) -> Result<Vec<u8>> {
        let hard = self
            .deadline
            .checked_add(PIPE_GRACE)
            .unwrap_or(self.deadline);
        let mut after_exit = None;
        let mut failure = None;
        let mut bytes = Vec::new();
        let mut chunk = [0; 8192];
        loop {
            let now = Instant::now();
            if child_done.load(Ordering::Acquire) && after_exit.is_none() {
                after_exit = now.checked_add(PIPE_GRACE);
            }
            ensure!(
                now < hard && after_exit.is_none_or(|end| now < end),
                "WATT output pipe did not close; process-tree completion unconfirmed"
            );
            match source.read(&mut chunk) {
                Ok(0) => {
                    eof.store(true, Ordering::Release);
                    return failure.map_or(Ok(bytes), Err);
                }
                Ok(n) => {
                    if failure.is_none() {
                        self.used.fetch_add(n as u64, Ordering::Relaxed);
                        match self
                            .check()
                            .and_then(|_| bytes.try_reserve(n).map_err(anyhow::Error::from))
                        {
                            Ok(()) => bytes.extend_from_slice(&chunk[..n]),
                            Err(error) => failure = Some(error),
                        }
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error.into()),
            }
        }
    }

    fn collect(&self, mut source: impl Read) -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        let mut chunk = [0; 8192];
        loop {
            let n = source.read(&mut chunk)?;
            if n == 0 {
                return Ok(bytes);
            }
            self.used.fetch_add(n as u64, Ordering::Relaxed);
            self.check()?;
            bytes.try_reserve(n)?;
            bytes.extend_from_slice(&chunk[..n]);
        }
    }
}

// Reopen only our own read end with O_NONBLOCK. The writer has a distinct
// open description and retains blocking semantics. Never read a substituted
// descriptor or a pathname supplied by a project.
fn nonblocking_pipe(source: io::PipeReader) -> Result<File> {
    let path = format!("/proc/self/fd/{}", source.as_raw_fd());
    let before = std::fs::metadata(&path)?;
    const O_NONBLOCK: i32 = 0x800;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(O_NONBLOCK)
        .open(&path)?;
    let after = file.metadata()?;
    ensure!(
        before.file_type().is_fifo()
            && after.file_type().is_fifo()
            && (before.dev(), before.ino()) == (after.dev(), after.ino()),
        "WATT output pipe identity changed"
    );
    Ok(file)
}

// Keep monotonic boundaries in memory. Reporting to a pipe or another
// file here could block the lease or consume the remaining disk grant.
struct AuditTiming<'a> {
    start: Instant,
    previous: Instant,
    stopped: Option<Instant>,
    phase: &'static str,
    crossed_at: &'static str,
    elapsed_ns: Vec<(&'static str, u128)>,
    clock: Option<&'a dyn Fn(&'static str, Instant) -> Instant>,
}

impl AuditTiming<'_> {
    fn new() -> Self {
        let start = Instant::now();
        Self {
            start,
            previous: start,
            stopped: None,
            phase: "prepare",
            crossed_at: "none",
            elapsed_ns: Vec::with_capacity(7),
            clock: None,
        }
    }

    fn now(&self) -> Instant {
        let now = self.stopped.unwrap_or_else(Instant::now);
        self.clock
            .map_or(now, |clock| clock(self.phase, now))
            .max(self.previous)
    }

    fn enter(&mut self, phase: &'static str) {
        let now = self.now();
        if self.crossed_at == "none" && now.duration_since(self.start) >= PIPE_GRACE {
            self.crossed_at = self.phase;
        }
        self.elapsed_ns
            .push((self.phase, now.duration_since(self.previous).as_nanos()));
        self.previous = now;
        self.phase = phase;
    }

    fn failure(&mut self, error: anyhow::Error) -> anyhow::Error {
        let failed = self.phase;
        self.enter("failed");
        let context = format!(
            "worker audit failed at {failed} (budget_ms={}, deadline_crossed={}, elapsed_ns={:?})",
            PIPE_GRACE.as_millis(),
            self.crossed_at,
            self.elapsed_ns
        );
        error.context(context)
    }
}

// A closed or backlogged diagnostic pipe must never keep a lease alive.
// Retain a host-only record in the original job directory when its disk
// grant allows it. This file is neither a result nor an LLVM profile.
pub(super) fn audit(
    placement: &super::reserved::Placement,
    work: &Path,
    profiles: &Path,
    record: &[u8],
) -> Result<()> {
    audit_using(placement, work, profiles, record, None)
}

// Tests can advance the monotonic clock at a real operation boundary.
// Keep the clock adjustment entirely outside the production code.
#[cfg(test)]
pub(super) fn audit_with_clock(
    placement: &super::reserved::Placement,
    work: &Path,
    profiles: &Path,
    record: &[u8],
    delay_phase: Option<&'static str>,
) -> Result<()> {
    let offset = std::cell::Cell::new(Duration::ZERO);
    let advance = |phase: &'static str, now: Instant| {
        if delay_phase == Some(phase) {
            offset.set(PIPE_GRACE);
        }
        now + offset.get()
    };
    audit_using(placement, work, profiles, record, Some(&advance))
}

fn audit_using(
    placement: &super::reserved::Placement,
    work: &Path,
    profiles: &Path,
    record: &[u8],
    clock: Option<&dyn Fn(&'static str, Instant) -> Instant>,
) -> Result<()> {
    let pin = &placement.audit_dir;
    let meta = pin.metadata()?;
    let current = pin_path(profiles)?.metadata()?;
    ensure!(
        meta.is_dir()
            && meta.mode() & 0o777 == 0o700
            && (meta.dev(), meta.ino()) == (current.dev(), current.ino()),
        "job audit directory changed"
    );
    let mut timing = AuditTiming::new();
    timing.clock = clock;
    audit_pinned(pin, &placement.limit, work, profiles, record, &mut timing)
        .map_err(|error| timing.failure(error))
}

fn audit_pinned(
    pin: &File,
    budget: &Resources,
    work: &Path,
    profiles: &Path,
    record: &[u8],
    timing: &mut AuditTiming<'_>,
) -> Result<()> {
    let limits = Limits {
        used: AtomicU64::new(0),
        limit: budget.disk,
        deadline: timing.start + PIPE_GRACE,
        cancelled: &AtomicBool::new(false),
    };
    let mut used = record.len() as u64;
    let output = WatchedTree {
        root: profiles,
        pin: pin.try_clone()?,
        mount: fd_mount_id(pin)?,
    };
    let input = WatchedTree::new(work)?;
    timing.enter("work_walk");
    tree_blocks(&input, &mut used, budget.disk, &limits)?;
    timing.enter("profiles_walk");
    tree_blocks(&output, &mut used, budget.disk, &limits)?;
    write_audit(
        pin,
        record,
        ResourceMonitor {
            work: input,
            profiles: output,
            budget,
        },
        &limits,
        timing,
    )
}

// Retain the record only after rechecking both pinned trees with the
// actual allocation. Removal stays relative to the original directory.
fn write_audit(
    pin: &File,
    record: &[u8],
    monitor: ResourceMonitor<'_>,
    limits: &Limits<'_>,
    timing: &mut AuditTiming<'_>,
) -> Result<()> {
    use std::io::Write;
    timing.enter("open");
    let path = descriptor(pin).join("worker-error.json");
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;
    let mut write = || -> Result<()> {
        timing.enter("write");
        file.write_all(record)?;
        timing.enter("sync");
        file.sync_data()?;
        timing.enter("final_allocation");
        limits.check_deadline(timing.previous)?;
        monitor.disk(limits)?;
        // The last metadata read itself can run past the deadline.
        limits.check_deadline(timing.now())
    };
    if let Err(error) = write() {
        // A slow unlink must not be charged to the failed operation.
        timing.stopped = Some(Instant::now());
        let _ = fs::remove_file(path);
        return Err(error);
    }
    Ok(())
}

pub(super) fn run(
    watt: &Path,
    private_dir: &Path,
    identity: &Identity,
    deadline: Instant,
    cancelled: &AtomicBool,
    profiles: Option<(&Path, Option<&Resources>)>,
    child_safe: &mut bool,
) -> Result<Execution> {
    let recipe = identity.recipe;
    let limits = Limits {
        used: AtomicU64::new(0),
        limit: identity.limits.output_bytes,
        deadline,
        cancelled,
    };
    limits.check()?;
    ensure!(
        watt.is_absolute(),
        "expected an absolute WATT executable path"
    );
    let work = private_dir
        .canonicalize()
        .context("resolve private WATT job directory")?;
    let resources = if let Some((profiles, Some(budget))) = profiles {
        ensure!(
            work == private_dir,
            "noncanonical monitored WATT job directory"
        );
        let monitor = ResourceMonitor {
            work: WatchedTree::new(&work)?,
            profiles: WatchedTree::new(profiles)?,
            budget,
        };
        monitor.disk(&limits)?;
        Some(monitor)
    } else {
        None
    };

    let mut command = Command::new(watt);
    command
        .current_dir(work.join("input"))
        .env_clear()
        .env("RAYON_NUM_THREADS", "1")
        .env("TMPDIR", &work)
        // Even an instrumented CLI must keep its private profile outside
        // the sealed sources and separate from any parent acceptance run.
        .env(
            "LLVM_PROFILE_FILE",
            profiles
                .map(|(root, _)| root.join("worker-%p.profraw"))
                .unwrap_or_else(|| "../worker-%p.profraw".into()),
        )
        .stdin(Stdio::null())
        .arg(match recipe {
            Recipe::Build => "build",
            Recipe::Test => "test",
        })
        // The snapshot already checked this relative path. Prefixing it
        // keeps a leading dash in a file name out of the CLI option parser.
        .arg(format!("./{}", identity.entry));
    if identity.entry == super::snapshot::SUITE {
        ensure!(
            recipe == Recipe::Test && profiles.is_some(),
            "unreserved saved test"
        );
        command.args(["--target", "./target.wasm", "--no-cache"]);
    } else {
        command.args(["--root", ".", "--no-cache"]);
    }
    // Use the receipt's snapshot, even if the host environment has changed.
    for (&key, value) in &identity.host_limits.0 {
        command.env(key, value.to_string());
    }
    if matches!(recipe, Recipe::Build) {
        command.args(["-o", "../result.wasm"]);
    }

    let (status, stdout, stderr) = run_monitored(
        command,
        &limits,
        resources.as_ref(),
        profiles.is_some(),
        child_safe,
    )?;
    let wasm = if status == 0 && matches!(recipe, Recipe::Build) {
        let path = work.join("result.wasm");
        let file = if let Some(resources) = &resources {
            let pin = pin_path(&path)?;
            let info = pin.metadata()?;
            ensure!(
                info.is_file() && info.nlink() == 1 && fd_mount_id(&pin)? == resources.work.mount,
                "unexpected WATT output file type, link or mount"
            );
            File::open(descriptor(&pin))
        } else {
            File::open(path)
        }
        .context("open WATT build output")?;
        Some(limits.collect(file)?)
    } else {
        None
    };
    limits.check()?;
    Ok(Execution {
        status,
        stdout,
        stderr,
        wasm,
        profile_manifest: None,
    })
}

/// Run the exact operator-pinned libtest object twice under a single
/// reservation, deadline and aggregate output budget.
pub(super) fn run_rust(
    program: &super::compiler_features::BoundRust,
    private_dir: &Path,
    identity: &Identity,
    deadline: Instant,
    cancelled: &AtomicBool,
    profiles: (&Path, &super::reserved::Placement),
    child_safe: &mut bool,
) -> Result<Execution> {
    let limits = Limits {
        used: AtomicU64::new(0),
        limit: identity.limits.output_bytes,
        deadline,
        cancelled,
    };
    limits.check()?;
    ensure!(
        program.path().is_absolute(),
        "expected an absolute Rust test executable path"
    );
    let work = private_dir
        .canonicalize()
        .context("resolve private Rust test directory")?;
    ensure!(
        work == private_dir,
        "noncanonical monitored Rust test directory"
    );
    let resources = ResourceMonitor {
        work: WatchedTree::new(&work)?,
        profiles: WatchedTree::new(profiles.0)?,
        budget: &profiles.1.limit,
    };
    let mut coverage = program.profiles(identity, profiles.0, profiles.1)?;
    let [list_slot, run_slot] = coverage
        .as_ref()
        .map(|plan| plan.slots())
        .unwrap_or_else(|| ["rust-list-%p.profraw".into(), "rust-test-%p.profraw".into()]);
    let mut execute = |args: &[String], profile: &str| {
        resources.disk(&limits)?;
        program.verify_file(|| limits.check())?;
        let mut command = Command::new(program.path());
        command
            .current_dir(&work)
            .env_clear()
            .env("TMPDIR", &work)
            .env("LLVM_PROFILE_FILE", profiles.0.join(profile))
            .stdin(Stdio::null())
            .args(args);
        let result = run_monitored(command, &limits, Some(&resources), true, child_safe)?;
        program.verify_file(|| limits.check())?;
        limits.check()?;
        // run_monitored returns a code only after a normal wait, both
        // readers reached EOF and the service unit passed its final check.
        let completion = super::profile_manifest::Completion::Exited {
            code: result.0,
            reaped: *child_safe,
            output_closed: true,
        };
        Ok::<_, anyhow::Error>((result, completion))
    };
    let invocation = program.invocation();
    let inventory = program.inventory();
    let listing = ["--list", "--format", "pretty"].map(str::to_owned);
    let ((status, listed, stderr), completion) = execute(&listing, &list_slot)?;
    ensure!(
        status == 0 && stderr.is_empty(),
        "Rust test inventory process failed"
    );
    invocation.verify_inventory(&listed, inventory)?;
    drop(listed);
    let check = || limits.check().map_err(io::Error::other);
    if let Some(plan) = &mut coverage {
        let captured = plan.listed(completion, &check);
        limits.check()?;
        captured?;
    }
    let ((status, stdout, stderr), completion) = execute(&invocation.arguments(), &run_slot)?;
    let mut profile_manifest = None;
    if status == 0 {
        ensure!(stderr.is_empty(), "unexpected Rust test stderr");
        let results = invocation.verify_passed(&stdout, inventory.len())?;
        if let Some(plan) = coverage {
            let verified = plan.finish(completion, &results, &check);
            limits.check()?;
            profile_manifest = Some(limits.collect(verified?.manifest())?);
        }
        program.verify_result(&results, &stdout, profile_manifest.as_deref())?;
    }
    limits.check()?;
    Ok(Execution {
        status,
        stdout,
        stderr,
        wasm: None,
        profile_manifest,
    })
}

fn run_monitored(
    command: Command,
    limits: &Limits<'_>,
    resources: Option<&ResourceMonitor<'_>>,
    reserved: bool,
    child_safe: &mut bool,
) -> Result<(i32, Vec<u8>, Vec<u8>)> {
    run_with_readers(
        command,
        limits,
        resources,
        reserved,
        child_safe,
        &mut || Ok(thread::Builder::new()),
    )
}

// Both readers must start before dispatch. A refusal at either slot must
// close the writers and join any started reader without launching a worker.
fn run_with_readers(
    mut command: Command,
    limits: &Limits<'_>,
    resources: Option<&ResourceMonitor<'_>>,
    reserved: bool,
    child_safe: &mut bool,
    reader: &mut dyn FnMut() -> io::Result<thread::Builder>,
) -> Result<(i32, Vec<u8>, Vec<u8>)> {
    let mut reaped = false;
    let done = AtomicBool::new(false);
    let stdout_eof = AtomicBool::new(false);
    let stderr_eof = AtomicBool::new(false);
    let completed = thread::scope(|scope| -> Result<_> {
        // Set up both readers before spawning the child. Failure to create
        // either thread then closes the pipes without leaving a live job.
        let (out, to_out) = io::pipe()?;
        let (err, to_err) = io::pipe()?;
        let stdout = reader().and_then(|builder| {
            builder.spawn_scoped(scope, || {
                if reserved {
                    limits.collect_pipe(nonblocking_pipe(out)?, &done, &stdout_eof)
                } else {
                    limits.collect(out)
                }
            })
        })?;
        let stderr = reader().and_then(|builder| {
            builder.spawn_scoped(scope, || {
                if reserved {
                    limits.collect_pipe(nonblocking_pipe(err)?, &done, &stderr_eof)
                } else {
                    limits.collect(err)
                }
            })
        })?;
        if let Some(resources) = resources {
            if let Err(error) = resources.verify_service_unit() {
                *child_safe = false;
                return Err(error);
            }
        }
        limits.check()?;
        *child_safe = false;
        let mut child = match command.stdout(to_out).stderr(to_err).spawn() {
            Ok(child) => child,
            Err(error) => {
                *child_safe = true;
                return Err(error).context("start WATT job");
            }
        };
        drop(command); // Release the parent's write ends before waiting for EOF.

        // A trusted leaf runs entirely inside the owned child.
        // On every error, including polling failures, reap it before joining.
        let watched = limits.monitor(&mut child, resources);
        if watched.is_err() {
            // The child may have exited since the last poll. Always wait,
            // even if the request to terminate it lost that race.
            let _ = child.kill();
        }
        let status = child.wait().context("reap WATT job");
        reaped = status.is_ok();
        done.store(true, Ordering::Release);
        let stdout = stdout.join().ok().context("WATT stdout reader panicked")?;
        let stderr = stderr.join().ok().context("WATT stderr reader panicked")?;
        let status = status?;
        ensure!(
            !reserved || (stdout_eof.load(Ordering::Acquire) && stderr_eof.load(Ordering::Acquire)),
            "WATT output pipe did not close; process-tree completion unconfirmed"
        );
        watched?;
        let stdout = stdout?;
        let stderr = stderr?;
        let code = status
            .code()
            .context("WATT job terminated without an exit code")?;
        Ok((code, stdout, stderr))
    });
    // thread::scope has stopped all output readers, including on an error.
    // A panic or failed wait leaves proof false; no reservation can retire.
    let verified = resources.map_or(Ok(()), ResourceMonitor::verify_service_unit);
    let stopped = reaped
        && (!reserved
            || (stdout_eof.load(Ordering::Acquire) && stderr_eof.load(Ordering::Acquire)));
    let (status, stdout, stderr) = complete_monitored(completed, verified, stopped, child_safe)?;
    // Report a failed wait before checking for late cancellation or timeout.
    limits.check()?;
    if let Some(resources) = resources {
        resources.disk(limits)?;
    }
    Ok((status, stdout, stderr))
}

fn complete_monitored(
    completed: Result<(i32, Vec<u8>, Vec<u8>)>,
    verified: Result<()>,
    stopped: bool,
    child_safe: &mut bool,
) -> Result<(i32, Vec<u8>, Vec<u8>)> {
    if verified.is_err() {
        // Reaping the known child cannot settle a lease after containment
        // drift. Leave resolution to the trusted supervisor.
        *child_safe = false;
    } else if stopped {
        *child_safe = true;
    }
    let result = completed?;
    verified?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::DirBuilderExt;

    #[test]
    fn containment_drift_withholds_release_even_after_the_child_was_reaped() -> Result<()> {
        let status = Command::new("/bin/sh").args(["-c", "exit 0"]).status()?;
        assert!(status.success());
        let success = || (status.code().unwrap(), Vec::new(), Vec::new());
        let drift = || {
            Err(anyhow::anyhow!(
                "service cgroup controls or identity changed"
            ))
        };

        let mut safe = false;
        assert_eq!(
            complete_monitored(Ok(success()), Ok(()), true, &mut safe)?,
            success()
        );
        assert!(safe);
        let error = complete_monitored(Ok(success()), drift(), true, &mut safe).unwrap_err();
        assert_eq!(
            error.to_string(),
            "service cgroup controls or identity changed"
        );
        assert!(!safe);

        for failed in [
            anyhow::Error::from(Cancelled),
            anyhow::anyhow!("WATT job timed out"),
            anyhow::anyhow!("WATT job terminated without an exit code"),
        ] {
            let expected = failed.to_string();
            safe = true;
            let error = complete_monitored(Err(failed), drift(), true, &mut safe).unwrap_err();
            assert_eq!(error.to_string(), expected);
            if expected == Cancelled.to_string() {
                assert!(error.is::<Cancelled>());
            }
            assert!(!safe);
        }
        Ok(())
    }

    #[test]
    fn incomplete_process_sample_needs_direct_reap_proof() -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(1);
        for (answers, expected) in [
            (vec![true], true),
            (vec![false, true], true),
            (vec![false, false], false),
        ] {
            let mut replies = answers.into_iter();
            let finished = reaped_after_sample(deadline, || {
                Ok(replies.next().expect("unbounded wait for a missing sample"))
            })
            .expect("read the scripted child wait sequence");
            assert_eq!(finished, expected);
            assert_eq!(replies.next(), None);
        }
        // An initial wait error is final. Retrying could mistake someone
        // else's observation for the exit status of the owned child.
        let mut calls = 0;
        let first = reaped_after_sample(deadline, || {
            calls += 1;
            Err(io::Error::from(io::ErrorKind::PermissionDenied))
        });
        assert_eq!(first.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(calls, 1);
        let mut calls = 0;
        let failure = reaped_after_sample(Instant::now(), || {
            calls += 1;
            if calls == 1 {
                Ok(false)
            } else {
                Err(io::Error::other("no exit proof"))
            }
        });
        assert!(failure.is_err());
        assert_eq!(calls, 2);
        Ok(())
    }

    #[test]
    fn terminal_sample_needs_a_reap_and_live_sample_errors_keep_their_reason() -> Result<()> {
        // A complete live sample never asks for exit evidence. Missing
        // samples and terminal states share the same wait-status contract.
        let sample = |status: &str, reap: &mut dyn FnMut() -> io::Result<bool>| {
            verified_process_sample(process_usage(status), Instant::now(), reap)
        };
        let calls = std::cell::Cell::new(0);
        let mut reap = || {
            calls.set(calls.get() + 1);
            Ok(true)
        };
        let live = sample("State: R\nVmRSS: 21 kB\nThreads: 1\n", &mut reap)?;
        assert_eq!(live, Some((21 * 1024, 1)));
        assert_eq!(calls.get(), 0, "live sample requested a reap");
        let exited = sample("State: Z\nThreads: 1\n", &mut reap)?;
        assert_eq!(exited, None);
        assert_eq!(calls.get(), 1, "terminal sample needs one confirmed reap");
        for state in ["Z", "X", "x"] {
            let status = format!("State: {state}\nThreads: 1\n");
            let mut replies = [false, true].into_iter();
            assert_eq!(
                sample(&status, &mut || {
                    Ok(replies
                        .next()
                        .expect("unbounded wait for a terminal sample"))
                })
                .expect("observe the second wait after a terminal sample"),
                None
            );
            assert_eq!(replies.next(), None);
            let error = sample(&status, &mut || Ok(false)).unwrap_err();
            assert!(error
                .to_string()
                .contains("terminal process state without a confirmed reap"));
        }

        let malformed = "State: R\nThreads: 1\n";
        let error = sample(malformed, &mut || Ok(false)).unwrap_err();
        assert!(error
            .to_string()
            .contains("missing WATT process resident memory"));
        let error =
            sample(malformed, &mut || Err(io::Error::other("exit unavailable"))).unwrap_err();
        assert!(error
            .to_string()
            .contains("missing WATT process resident memory"));
        assert!(error.to_string().contains("exit unavailable"));
        Ok(())
    }

    #[test]
    fn samples_rss_and_threads_without_treating_zombies_as_running() -> Result<()> {
        assert_eq!(
            process_usage("State:\tS (sleeping)\nVmRSS:\t21 kB\nThreads:\t3\n")?,
            Some((21 * 1024, 3))
        );
        assert_eq!(process_usage("State:\tZ (zombie)\nThreads:\t1\n")?, None);
        for invalid in [
            "Threads:\t1\n",
            "State: R\nThreads: 1\n",
            "State: R\nVmRSS: 21 MB\nThreads: 1\n",
            "State: R\nVmRSS: 18446744073709551615 kB\nThreads: 1\n",
            "State: R\nVmRSS: 21 kB\nThreads: 0\n",
        ] {
            assert!(process_usage(invalid).is_err(), "{invalid:?}");
        }
        Ok(())
    }

    #[test]
    fn charges_allocated_blocks_in_both_private_trees_without_following_links() -> Result<()> {
        let temp = std::env::temp_dir().canonicalize()?;
        let path = temp.join(format!(
            "watt-worker-budget-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos()
        ));
        fs::DirBuilder::new().mode(0o700).create(&path)?;
        let root = super::super::Scratch(path);
        let work = root.0.join("work");
        let profiles = root.0.join("profiles");
        fs::create_dir_all(work.join("input"))?;
        fs::create_dir(&profiles)?;
        fs::write(work.join("input/source.watt"), "(module)\n")?;
        let removed = work.join("transient");
        fs::write(&removed, b"temporary")?;
        let entry = fs::read_dir(&work)?
            .find_map(|e| e.ok().filter(|e| e.path() == removed))
            .unwrap();
        fs::remove_file(&removed)?;
        assert!(sampled_entry(entry.metadata())?.is_none());
        let mut pending = Vec::new();
        let mut charged = 11;
        charge_entry(
            &entry,
            &work,
            fs::metadata(&work)?.dev(),
            &mut pending,
            &mut charged,
            11,
        )
        .expect("skip only the removed directory entry");
        assert_eq!(charged, 11);
        assert!(pending.is_empty());
        let under_file = work.join("input/source.watt/child");
        assert_eq!(
            sampled_entry(fs::symlink_metadata(under_file))
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotADirectory
        );
        fs::write(work.join("result.wasm"), b"\0asm")?;
        fs::write(profiles.join("worker.profraw"), [7; 8192])?;
        let expected = [
            "work",
            "work/input",
            "work/input/source.watt",
            "work/result.wasm",
            "profiles",
            "profiles/worker.profraw",
        ]
        .into_iter()
        .try_fold(0, |sum, path| {
            Ok::<_, io::Error>(sum + fs::metadata(root.0.join(path))?.blocks() * 512)
        })
        .expect("measure every private fixture entry");
        assert!(expected > 0);
        let cancelled = AtomicBool::new(false);
        let limits = Limits {
            used: AtomicU64::new(0),
            limit: 32,
            deadline: Instant::now() + Duration::from_secs(5),
            cancelled: &cancelled,
        };
        let mut budget = Resources {
            memory: 1,
            disk: expected,
            tasks: 1,
            service_unit: None,
        };
        let sample = |budget: &Resources| {
            ResourceMonitor {
                work: WatchedTree::new(&work).expect("fixture work"),
                profiles: WatchedTree::new(&profiles).expect("fixture profiles"),
                budget,
            }
            .disk(&limits)
        };
        // A reaped, owned child no longer has a readable proc entry.
        // Only its wait status can discharge the missing sample.
        let mut exited = Command::new("/bin/sh").args(["-c", "exit 0"]).spawn()?;
        assert!(exited.wait()?.success());
        let observer = ResourceMonitor {
            work: WatchedTree::new(&work)?,
            profiles: WatchedTree::new(&profiles)?,
            budget: &budget,
        };
        assert!(observer.process_ended(&mut exited, limits.deadline)?);
        // Failing to exec must preserve the startup error and must not
        // require evidence from a process that never existed.
        let mut child_safe = false;
        let error = run_monitored(
            Command::new(root.0.join("missing-worker")),
            &limits,
            None,
            true,
            &mut child_safe,
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "start WATT job");
        assert_eq!(
            error.downcast_ref::<io::Error>().unwrap().kind(),
            io::ErrorKind::NotFound
        );
        assert!(child_safe);
        // Unreserved workers still have to drain both streams and preserve
        // a nonzero exit code separately from an exec failure.
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "printf out; printf err >&2; exit 7"]);
        child_safe = false;
        let (code, out, err) = run_monitored(command, &limits, None, false, &mut child_safe)?;
        assert_eq!(code, 7);
        assert_eq!(out, b"out");
        assert_eq!(err, b"err");
        assert!(child_safe);
        sample(&budget)?;
        budget.disk -= 1;
        assert!(sample(&budget)
            .unwrap_err()
            .to_string()
            .contains("allocated disk"));
        budget.disk = u64::MAX;
        std::os::unix::fs::symlink(&profiles, work.join("link"))?;
        assert!(sample(&budget)
            .unwrap_err()
            .to_string()
            .contains("file type or link"));
        Ok(())
    }

    #[test]
    fn inherited_writer_cannot_turn_a_drain_deadline_into_reap_evidence() -> Result<()> {
        let cancelled = AtomicBool::new(false);
        let done = AtomicBool::new(true);
        let eof = AtomicBool::new(false);
        let limits = Limits {
            used: AtomicU64::new(0),
            limit: 32,
            deadline: Instant::now() + Duration::from_secs(2),
            cancelled: &cancelled,
        };
        let (reader, writer) = io::pipe()?;
        // Simulate an inherited descriptor which survives the direct child.
        // The owned writer is held until the bounded drain returns.
        let started = Instant::now();
        let result = limits.collect_pipe(nonblocking_pipe(reader)?, &done, &eof);
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("completion unconfirmed"));
        assert!(!eof.load(Ordering::Acquire));
        assert!(started.elapsed() < Duration::from_secs(2));
        drop(writer);
        // A read error cannot stand in for EOF. An oversized completed
        // write, however, must drain to EOF without returning partial bytes.
        let read_error = limits
            .collect_pipe(File::open(".")?, &done, &eof)
            .unwrap_err();
        assert_eq!(
            read_error.downcast_ref::<io::Error>().unwrap().kind(),
            io::ErrorKind::IsADirectory
        );
        assert!(!eof.load(Ordering::Acquire));
        let (reader, mut writer) = io::pipe()?;
        std::io::Write::write_all(&mut writer, &[0; 33])?;
        drop(writer);
        let error = limits
            .collect_pipe(nonblocking_pipe(reader)?, &done, &eof)
            .unwrap_err();
        assert!(error.to_string().contains("output exceeds 32 bytes"));
        assert!(eof.load(Ordering::Acquire));
        eof.store(false, Ordering::Release);
        // A second read after the limit is exceeded must still drain
        // through EOF, including when a write exceeds the pipe capacity.
        let (reader, mut writer) = io::pipe()?;
        let reader = nonblocking_pipe(reader)?;
        let child_done = AtomicBool::new(false);
        limits.used.store(0, Ordering::Relaxed);
        let error = thread::scope(|scope| {
            let write = scope.spawn(move || std::io::Write::write_all(&mut writer, &[0; 16384]));
            let error = limits.collect_pipe(reader, &child_done, &eof).unwrap_err();
            write.join().unwrap().unwrap();
            error
        });
        assert!(error.to_string().contains("output exceeds 32 bytes"));
        assert!(eof.load(Ordering::Acquire));
        eof.store(false, Ordering::Release);
        // A genuine EOF is distinct even during a cancelled operation.
        cancelled.store(true, Ordering::Release);
        let (reader, writer) = io::pipe()?;
        drop(writer);
        assert!(limits
            .collect_pipe(nonblocking_pipe(reader)?, &done, &eof)?
            .is_empty());
        assert!(eof.load(Ordering::Acquire));
        Ok(())
    }

    #[test]
    fn audit_removes_record_when_work_changes_after_preflight() -> Result<()> {
        let temp = std::env::temp_dir().canonicalize()?;
        let path = temp.join(format!(
            "watt-audit-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos()
        ));
        fs::DirBuilder::new().mode(0o700).create(&path)?;
        let root = super::super::Scratch(path);
        let work = root.0.join("work");
        let profiles = root.0.join("profiles");
        for dir in [&work, &profiles] {
            fs::DirBuilder::new().mode(0o700).create(dir)?;
        }
        let pin = pin_path(&profiles)?;
        let record = br#"{"error":"test worker stopped"}"#;
        let file = profiles.join("worker-error.json");
        let budget = Resources {
            memory: 1,
            disk: 1 << 20,
            tasks: 1,
            service_unit: None,
        };
        let limits = Limits {
            used: AtomicU64::new(0),
            limit: budget.disk,
            deadline: Instant::now() + Duration::from_secs(5),
            cancelled: &AtomicBool::new(false),
        };
        let watch = || -> Result<ResourceMonitor<'_>> {
            Ok(ResourceMonitor {
                work: WatchedTree::new(&work)?,
                profiles: WatchedTree::new(&profiles)?,
                budget: &budget,
            })
        };
        let monitor = watch()?;
        monitor.disk(&limits)?;
        let original = root.0.join("original");
        fs::rename(&work, &original)?;
        fs::DirBuilder::new().mode(0o700).create(&work)?;
        let error =
            write_audit(&pin, record, monitor, &limits, &mut AuditTiming::new()).unwrap_err();
        assert_eq!(
            error.to_string(),
            "WATT job directory changed during sampling"
        );
        assert!(!file.try_exists()?);
        fs::remove_dir(&work)?;
        fs::rename(&original, &work)?;
        write_audit(&pin, record, watch()?, &limits, &mut AuditTiming::new())?;
        assert_eq!(fs::read(&file)?, record.as_slice());
        let conflict = write_audit(
            &pin,
            b"replacement",
            watch()?,
            &limits,
            &mut AuditTiming::new(),
        )
        .unwrap_err();
        assert_eq!(
            conflict.downcast_ref::<io::Error>().unwrap().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(file)?, record.as_slice());
        Ok(())
    }

    fn wait_owned(child: &mut Child, end: Instant) -> Result<std::process::ExitStatus> {
        loop {
            if let Some(status) = child.try_wait()? {
                return Ok(status);
            }
            if Instant::now() >= end {
                let _ = child.kill();
                child.wait()?;
                anyhow::bail!("owned fixture did not stop after stdin EOF");
            }
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn stalled_fixture_is_reaped_on_cleanup_deadline() -> Result<()> {
        use std::os::unix::process::ExitStatusExt;
        // Hold the only writer open so the shell cannot observe EOF before
        // the deadline. The helper owns and waits for this child only.
        let (reader, writer) = io::pipe()?;
        let mut child = Command::new("/bin/sh")
            .args(["-c", "IFS= read -r line || :"])
            .stdin(reader)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let result = wait_owned(&mut child, Instant::now());
        drop(writer);
        assert_eq!(
            result.unwrap_err().to_string(),
            "owned fixture did not stop after stdin EOF"
        );
        assert_eq!(child.try_wait()?.unwrap().signal(), Some(9));
        Ok(())
    }

    #[test]
    fn owned_child_keeps_pipe_open_until_explicitly_reaped() -> Result<()> {
        let cancelled = AtomicBool::new(false);
        let done = AtomicBool::new(true);
        let eof = AtomicBool::new(false);
        let limits = Limits {
            used: AtomicU64::new(0),
            limit: 32,
            deadline: Instant::now() + Duration::from_secs(2),
            cancelled: &cancelled,
        };
        let (reader, writer) = io::pipe()?;
        // A real, test-owned pipe writer waits for the owner's stdin EOF.
        // No arbitrary PID signal, detached process, or timing-only barrier.
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", "IFS= read -r line || :"])
            .stdin(Stdio::piped())
            .stdout(writer)
            .stderr(Stdio::null());
        let mut child = command.spawn()?;
        drop(command);
        let outcome = (|| -> Result<()> {
            let error = limits
                .collect_pipe(nonblocking_pipe(reader)?, &done, &eof)
                .unwrap_err();
            assert!(error.to_string().contains("completion unconfirmed"));
            assert!(!eof.load(Ordering::Acquire));
            assert!(child.try_wait()?.is_none());
            Ok(())
        })();
        // Always release the owned rendezvous and reap only this Child.
        drop(child.stdin.take());
        let end = Instant::now() + Duration::from_secs(2);
        let status = wait_owned(&mut child, end)?;
        assert!(status.success());
        outcome
    }

    #[test]
    fn exit_between_live_poll_and_proc_sample_finishes_without_disk_probe() -> Result<()> {
        let path = std::env::temp_dir().canonicalize()?.join(format!(
            "watt-poll-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos()
        ));
        fs::DirBuilder::new().mode(0o700).create(&path)?;
        let root = super::super::Scratch(path);
        let work = root.0.join("work");
        let profiles = root.0.join("profiles");
        fs::create_dir(&work)?;
        fs::create_dir(&profiles)?;
        fs::write(work.join("allocation"), [9; 4096])?;
        let budget = Resources {
            memory: 1,
            disk: 0,
            tasks: 1,
            service_unit: None,
        };
        let observer = ResourceMonitor {
            work: WatchedTree::new(&work)?,
            profiles: WatchedTree::new(&profiles)?,
            budget: &budget,
        };
        let limits = Limits {
            used: AtomicU64::new(0),
            limit: 32,
            deadline: Instant::now() + Duration::from_secs(5),
            cancelled: &AtomicBool::new(false),
        };
        let mut child = Command::new("/bin/sh")
            .args(["-c", "IFS= read -r line || exit 0"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let mut polls = 0;
        let result = limits.monitor_with_poll(&mut child, Some(&observer), &mut |child| {
            polls += 1;
            let polled = child.try_wait()?;
            // Release the writer only after the actual initial live poll.
            drop(child.stdin.take());
            wait_owned(child, limits.deadline).map_err(io::Error::other)?;
            Ok(polled.is_some())
        });
        drop(child.stdin.take());
        let status = wait_owned(&mut child, limits.deadline)?;
        result?;
        assert!(status.success());
        assert_eq!(polls, 1);
        Ok(())
    }

    #[test]
    fn refusal_of_either_pipe_reader_keeps_the_worker_unlaunched() -> Result<()> {
        for failed in [1, 2] {
            let limits = Limits {
                used: AtomicU64::new(0),
                limit: 32,
                deadline: Instant::now() + Duration::from_secs(5),
                cancelled: &AtomicBool::new(false),
            };
            let mut attempts = 0;
            let mut safe = true;
            // Do not change process-wide thread limits to force EAGAIN.
            let mut command = Command::new("/bin/sh");
            command.args(["-c", "exit 7"]);
            let error = run_with_readers(command, &limits, None, true, &mut safe, &mut || {
                attempts += 1;
                if attempts == failed {
                    return Err(io::ErrorKind::WouldBlock.into());
                }
                Ok(thread::Builder::new())
            })
            .unwrap_err();
            assert_eq!(attempts, failed);
            assert_eq!(
                error.downcast_ref::<io::Error>().unwrap().kind(),
                io::ErrorKind::WouldBlock
            );
            assert!(safe);
            assert_eq!(limits.used.load(Ordering::Relaxed), 0);
        }
        Ok(())
    }

    #[test]
    fn invalid_service_before_spawn_withholds_release_and_never_runs_the_command() -> Result<()> {
        let path = std::env::temp_dir().canonicalize()?.join(format!(
            "watt-denied-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos()
        ));
        fs::DirBuilder::new().mode(0o700).create(&path)?;
        let root = super::super::Scratch(path);
        let work = root.0.join("work");
        let profiles = root.0.join("profiles");
        fs::create_dir(&work)?;
        fs::create_dir(&profiles)?;
        let unit = super::super::reserved::ServiceUnit::invalidated_for_test(&root.0, 1 << 20)?;
        let budget = Resources {
            memory: 64 << 20,
            disk: 1 << 20,
            tasks: 1,
            service_unit: Some(Arc::new(unit)),
        };
        let observer = ResourceMonitor {
            work: WatchedTree::new(&work)?,
            profiles: WatchedTree::new(&profiles)?,
            budget: &budget,
        };
        let limits = Limits {
            used: AtomicU64::new(0),
            limit: 32,
            deadline: Instant::now() + Duration::from_secs(5),
            cancelled: &AtomicBool::new(false),
        };
        let mut command = Command::new("/bin/sh");
        command
            .current_dir(&work)
            .args(["-c", ": > unexpectedly-started"]);
        let mut safe = true;
        let error = run_monitored(command, &limits, Some(&observer), true, &mut safe).unwrap_err();
        assert_eq!(
            error.to_string(),
            "expected an exact worker unit below the host cgroup root"
        );
        assert!(!safe);
        assert!(!work.join("unexpectedly-started").try_exists()?);
        Ok(())
    }
}
