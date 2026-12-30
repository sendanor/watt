//! Explicit cooperative Linux user-systemd launcher/reaper. This is a
//! host-only adapter, not an isolation boundary against native code sharing
//! the manager's UID. It cannot grant a wire request a command selector or
//! retire an admission lease by itself. Unknown starts/retirement fail closed.
#[path = "generation_supervisor/build.rs"]
mod build;
pub use build::{serve_build, BuildCapture, Captured, VolumeWatch};

use super::admission::{checked_private_root, descriptor, fd_mount_id, pin_path};
use super::journal::JobBinding;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::linux::net::SocketAddrExt;
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::{SocketAddr, UnixListener, UnixStream};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

type Result<T> = io::Result<T>;
type Id = (u64, u64);
fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
fn require(condition: bool, message: &str) -> Result<()> {
    if condition {
        Ok(())
    } else {
        Err(invalid(message))
    }
}
fn id(meta: &fs::Metadata) -> Id {
    (meta.dev(), meta.ino())
}
// Both the tool and cgroup reader reopen an O_PATH pin for I/O.
// Validate the actual reader before hashing or parsing any bytes.
fn reader_for(pin: &File, expected: &fs::Metadata, reason: &str) -> Result<File> {
    let reader = File::open(descriptor(pin))?;
    require(id(&reader.metadata()?) == id(expected), reason)?;
    Ok(reader)
}

fn pinned_directory(path: &Path, pin: &File, reason: &str) -> Result<Id> {
    let expected = id(&pin.metadata()?);
    require(checked_private_root(path)? == expected, reason)?;
    Ok(expected)
}

fn uid() -> Result<u32> {
    Ok(fs::metadata("/proc/self")?.uid())
}
fn deadline(time: Duration) -> Result<Instant> {
    deadline_from(Instant::now(), time, "supervisor deadline overflow")
}
fn deadline_from(start: Instant, time: Duration, error: &str) -> Result<Instant> {
    start.checked_add(time).ok_or_else(|| invalid(error))
}
const CONTROL_OUTPUT: u64 = 64 << 10; // protocol metadata, not program-output allowance

/// Pinned executable from the operator's reviewed local toolchain. The
/// authenticated host supplies the exact canonical path and digest, not a
/// command name from a build request.
pub struct Tool {
    path: PathBuf,
    pin: File,
    digest: [u8; 32],
}
impl Tool {
    pub fn open(path: &Path, digest: [u8; 32]) -> Result<Self> {
        require(
            path.is_absolute() && path.canonicalize()? == path,
            "noncanonical supervisor tool",
        )?;
        let pin = pin_path(path)?;
        let t = Self {
            path: path.into(),
            pin,
            digest,
        };
        t.check()?;
        Ok(t)
    }
    pub fn path(&self) -> &Path {
        &self.path
    }
    pub fn digest(&self) -> [u8; 32] {
        self.digest
    }
    fn check(&self) -> Result<()> {
        self.check_with(|| Ok(()))
    }
    fn check_with(&self, mut check: impl FnMut() -> Result<()>) -> Result<()> {
        let meta = self.pin.metadata()?;
        require(
            meta.is_file()
                && (meta.uid() == 0 || meta.uid() == uid()?)
                && meta.mode() & 0o111 != 0
                && meta.mode() & 0o6022 == 0
                && id(&pin_path(&self.path)?.metadata()?) == id(&meta),
            "supervisor tool identity or permissions changed",
        )?;
        let mut bytes = reader_for(&self.pin, &meta, "supervisor tool changed while opening")?;
        let mut hash = Sha256::new();
        let mut buffer = [0; 16 * 1024];
        loop {
            check()?;
            let count = bytes.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            hash.update(&buffer[..count]);
        }
        require(
            <[u8; 32]>::from(hash.finalize()) == self.digest
                && id(&pin_path(&self.path)?.metadata()?) == id(&meta),
            "supervisor tool digest changed",
        )
    }
}

/// The operator explicitly accepts the cooperative same-UID threat model.
/// There is deliberately no variant that claims a hostile-native sandbox.
#[derive(Clone, Copy)]
pub enum Trust {
    CooperativeUserManager,
}

/// Each value is the caller's explicit reservation; no universal language
/// limits or worker-count caps are selected here.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    pub cpu_percent: u32,
    pub memory_bytes: u64,
    pub tasks: u64,
    pub runtime: Duration,
    pub stop: Duration,
}
impl Limits {
    fn check(self) -> Result<()> {
        require(
            self.cpu_percent > 0
                && self.memory_bytes > 0
                && self.tasks > 0
                && self.runtime.as_millis() > 0
                && self.stop.as_millis() > 0
                && self.runtime >= self.stop,
            "invalid explicit supervisor reservation",
        )
    }
}

/// Private journal evidence. No deserialized seal by itself grants a stop,
/// starts a unit, releases a ticket or establishes that work was dispatched.
/// Recovery requires the original durable Bound transition as well.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreparedSeal {
    pub binding: JobBinding,
    pub unit: String,
    pub plan: [u8; 32],
    pub limits: Limits,
    pub affinity: String,
    boot: String,
    owner: u32,
    manager: Id,
    manager_path: PathBuf,
    mount: u64,
    runtime: Id,
    systemctl: ToolSeal,
    systemd_run: ToolSeal,
    gate: ToolSeal,
    compiler: ToolSeal,
    cwd: PathBuf,
    directory: Id,
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ToolSeal {
    path: PathBuf,
    digest: [u8; 32],
    inode: Id,
    mount: u64,
}

impl ToolSeal {
    fn capture(tool: &Tool) -> Result<Self> {
        Ok(Self {
            path: tool.path.clone(),
            digest: tool.digest,
            inode: id(&tool.pin.metadata()?),
            mount: fd_mount_id(&tool.pin)?,
        })
    }
}

impl PreparedSeal {
    fn check_binding(&self, leaf: &LeafIdentity) -> Result<()> {
        self.limits.check()?;
        let prefix = format!("watt-generation-{}-", self.binding.generation);
        let valid = self
            .unit
            .strip_prefix(&prefix)
            .and_then(|s| s.strip_suffix(".service"))
            .is_some_and(|nonce| nonce.len() == 32 && nonce.bytes().all(|b| b.is_ascii_hexdigit()));
        require(
            valid
                && self.binding.generation > 0
                && self.binding == leaf.binding
                && self.unit == leaf.unit
                && leaf.plan == Some(self.plan)
                && self.mount == leaf.mount
                && leaf.main_pid > 0
                && leaf.cgroup.starts_with(&self.manager_path)
                && leaf.cgroup.file_name() == Some(OsStr::new(&self.unit))
                && leaf
                    .cgroup
                    .components()
                    .skip(1)
                    .all(|c| matches!(c, Component::Normal(_))),
            "recovered worker does not match the authorized plan",
        )
    }

    #[cfg(test)]
    pub(crate) fn fixture(binding: JobBinding, unit: String, plan: [u8; 32]) -> Self {
        // Intentionally cannot match a live manager or executable.
        let tool = ToolSeal {
            path: PathBuf::new(),
            digest: [0; 32],
            inode: (0, 0),
            mount: 0,
        };
        Self {
            binding,
            unit,
            plan,
            limits: Limits {
                cpu_percent: 50,
                memory_bytes: 64 << 20,
                tasks: 8,
                runtime: Duration::from_secs(25),
                stop: Duration::from_secs(1),
            },
            affinity: "0".into(),
            boot: String::new(),
            owner: 0,
            manager: (0, 0),
            manager_path: PathBuf::new(),
            mount: 0,
            runtime: (0, 0),
            systemctl: tool.clone(),
            systemd_run: tool.clone(),
            gate: tool.clone(),
            compiler: tool,
            cwd: PathBuf::new(),
            directory: (0, 0),
        }
    }
}

/// A unique planned name belongs to one exact durable submission and ledger
/// ticket. The internal manager marker stops another controller from using
/// the prepared capability. No name is accepted from a remote client.
pub struct Prepared {
    manager: Arc<()>,
    binding: JobBinding,
    unit: String,
    limits: Limits,
    affinity: String,
    plan: Option<[u8; 32]>,
    seal: Option<Box<PreparedSeal>>,
}
impl Prepared {
    /// Available to the journal's pre-launch hook for a sealed build only.
    pub fn seal(&self) -> Result<&PreparedSeal> {
        self.seal
            .as_deref()
            .ok_or_else(|| invalid("missing prepared worker seal"))
    }
    pub fn plan(&self) -> Option<[u8; 32]> {
        self.plan
    }
    pub fn unit(&self) -> &str {
        &self.unit
    }
    pub fn binding(&self) -> JobBinding {
        self.binding
    }
    pub fn limits(&self) -> Limits {
        self.limits
    }
    pub fn affinity(&self) -> &str {
        &self.affinity
    }
    fn args(&self) -> Vec<OsString> {
        let l = self.limits;
        [
            "--user".into(),
            "--quiet".into(),
            "--collect".into(),
            "--expand-environment=no".into(),
            "--no-ask-password".into(),
            "--property=Restart=no".into(),
            "--property=UMask=0077".into(),
            format!("--setenv=WATT_GENERATION_UNIT={}", self.unit).into(),
            format!("--setenv=WATT_GENERATION_PARENT={}", std::process::id()).into(),
            format!(
                "--setenv=WATT_GENERATION_RUNTIME_MS={}",
                l.runtime.as_millis()
            )
            .into(),
            format!("--unit={}", self.unit).into(),
            "--service-type=exec".into(),
            "--property=ExitType=cgroup".into(),
            "--property=KillMode=control-group".into(),
            "--property=Delegate=no".into(),
            "--property=NoNewPrivileges=yes".into(),
            "--property=SendSIGKILL=yes".into(),
            format!("--property=TimeoutStopSec={}ms", l.stop.as_millis()).into(),
            format!("--property=RuntimeMaxSec={}ms", l.runtime.as_millis()).into(),
            format!("--property=CPUQuota={}%", l.cpu_percent).into(),
            format!("--property=CPUAffinity={}", self.affinity.replace(',', " ")).into(),
            format!("--property=MemoryMax={}", l.memory_bytes).into(),
            "--property=MemorySwapMax=0".into(),
            format!("--property=TasksMax={}", l.tasks).into(),
            "--property=StandardOutput=null".into(),
            "--property=StandardError=null".into(),
        ]
        .into()
    }
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LeafIdentity {
    pub binding: JobBinding,
    pub unit: String,
    pub invocation: String,
    pub cgroup: PathBuf,
    pub device: u64,
    pub inode: u64,
    pub mount: u64,
    pub gate_mount: u64,
    pub main_pid: u32,
    pub plan: Option<[u8; 32]>,
}
impl LeafIdentity {
    fn check_invocation(&self, bytes: &[u8; 32]) -> Result<()> {
        require(
            self.invocation.as_bytes() == bytes,
            "gate invocation differs",
        )
    }

    fn check_affinity(&self, prepared: &Prepared) -> Result<()> {
        require(
            affinity(&self.main_pid.to_string())? == prepared.affinity,
            "worker gate CPU affinity differs",
        )
    }

    // Both initial dispatch and recovery compare the live process with
    // pinned identities before checking the phase-specific owner binding.
    fn check_process(&self, image: Id, directory: Id, reason: &str) -> Result<()> {
        let process = PathBuf::from(format!("/proc/{}", self.main_pid));
        require(
            id(&fs::metadata(process.join("exe"))?) == image
                && id(&fs::metadata(process.join("cwd"))?) == directory,
            reason,
        )
    }
}

/// Keep the old exact inode pinned through stop. Only an observed live leaf
/// yields this capability; a newly appearing path is never substituted.
pub struct Active {
    prepared: Prepared,
    identity: LeafIdentity,
    pin: File,
    channel: UnixStream,
    control: Option<build::Control>,
}
impl Active {
    /// An authenticated channel to the exact gate. The host still needs to
    /// bound, decode and validate any result received via this descriptor.
    pub fn channel(&mut self) -> &mut UnixStream {
        &mut self.channel
    }
    pub fn identity(&self) -> &LeafIdentity {
        &self.identity
    }
}
/// The manager positively confirmed exact bounded retirement. This token is
/// not a product receipt: the broker must independently validate output,
/// owned child waits, artifact/profile durability and the exact ledger lease.
pub struct Retired {
    identity: LeafIdentity,
    elapsed: Duration,
    // Only the authenticated replacement controller can hold this live
    // capability. A deserialized seal or a normal stop cannot recreate it.
    recovery: Option<Arc<PreparedSeal>>,
}
impl Retired {
    /// Synthetic token for journal codec tests only.
    #[cfg(test)]
    pub(crate) fn fixture(identity: LeafIdentity, elapsed: Duration) -> Self {
        Self {
            identity,
            elapsed,
            recovery: None,
        }
    }
    #[cfg(test)]
    pub(crate) fn recovered_fixture(
        identity: LeafIdentity,
        seal: PreparedSeal,
        elapsed: Duration,
    ) -> Self {
        Self {
            identity,
            elapsed,
            recovery: Some(Arc::new(seal)),
        }
    }
    pub(super) fn recovery(&self) -> Option<&Arc<PreparedSeal>> {
        self.recovery.as_ref()
    }
    pub fn identity(&self) -> &LeafIdentity {
        &self.identity
    }
    pub fn elapsed(&self) -> Duration {
        self.elapsed
    }
}

/// A bounded manager subprocess. On timeout only the exact owned helper is
/// signalled; no bare worker PID or process group is ever killed here.
fn reap_helper(child: &mut Child, grace: Duration) {
    let _ = child.kill();
    if let Ok(end) = deadline(grace) {
        // Retry only while the child is known to be running.
        while Instant::now() < end && matches!(child.try_wait(), Ok(None)) {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}
fn take_pipe<T>(pipe: &mut Option<T>, error: &str) -> Result<T> {
    pipe.take().ok_or_else(|| invalid(error))
}

// Both pipes use the owning loop's deadline and poll cadence. Distinguish
// a transient read from EOF without retrying inside the deadline check.
fn pipe_read(result: io::Result<usize>) -> Result<Option<usize>> {
    match result {
        Ok(n) => Ok(Some(n)),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
            ) =>
        {
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

fn verify_manager_tool(tool: &Tool, end: Instant, reason: &str) -> Result<()> {
    tool.check()?;
    require(Instant::now() < end, reason)
}

fn command(
    tool: &Tool,
    runtime: &Path,
    args: &[OsString],
    timeout: Duration,
) -> Result<(ExitStatus, String)> {
    let end = deadline(timeout)?;
    verify_manager_tool(tool, end, "supervisor tool verification exceeded deadline")?;
    let mut child = Command::new(&tool.path)
        .env_clear()
        .env("XDG_RUNTIME_DIR", runtime)
        .env("LANG", "C")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let result = (|| -> Result<_> {
        let mut stdout = take_pipe(&mut child.stdout, "missing manager output pipe")?;
        let flags = rustix::fs::fcntl_getfl(&stdout)?;
        rustix::fs::fcntl_setfl(&stdout, flags | rustix::fs::OFlags::NONBLOCK)?;
        let mut data = Vec::new();
        let mut eof = false;
        let mut status = None;
        let mut buffer = [0; 4096];
        loop {
            require(Instant::now() < end, "manager command deadline exceeded")?;
            if !eof {
                match pipe_read(stdout.read(&mut buffer))? {
                    Some(0) => eof = true,
                    Some(n) => {
                        require(
                            data.len() as u64 + n as u64 <= CONTROL_OUTPUT,
                            "manager metadata exceeded allowance",
                        )?;
                        data.extend_from_slice(&buffer[..n]);
                    }
                    None => {}
                }
            }
            if status.is_none() {
                status = child.try_wait()?;
            }
            if let Some(status) = status {
                if eof {
                    verify_manager_tool(tool, end, "manager verification exceeded deadline")?;
                    return Ok((
                        status,
                        String::from_utf8(data)
                            .map_err(|_| invalid("non-UTF8 manager metadata"))?,
                    ));
                }
            }
            require(Instant::now() < end, "manager command deadline exceeded")?;
            std::thread::sleep(
                Duration::from_millis(5).min(end.saturating_duration_since(Instant::now())),
            );
        }
    })();
    if result.is_err() {
        reap_helper(&mut child, timeout.min(Duration::from_secs(1)));
    }
    result
}
fn success(tool: &Tool, runtime: &Path, args: &[OsString], timeout: Duration) -> Result<String> {
    let (status, out) = command(tool, runtime, args, timeout)?;
    require(status.success(), "systemd manager command failed")?;
    Ok(out)
}
fn path_component(value: &str) -> Result<PathBuf> {
    let p = PathBuf::from(value);
    require(
        value
            .split('/')
            .skip(1)
            .all(|c| !matches!(c, "" | "." | ".."))
            && p.is_absolute()
            && p.components()
                .skip(1)
                .all(|c| matches!(c, Component::Normal(_)))
            && !value.chars().any(char::is_control),
        "invalid cgroup path",
    )?;
    Ok(p)
}
fn fields(text: &str) -> Result<BTreeMap<String, String>> {
    let mut map = BTreeMap::new();
    for line in text.lines() {
        let (k, v) = line
            .split_once('=')
            .ok_or_else(|| invalid("malformed manager property"))?;
        require(
            !k.is_empty() && map.insert(k.into(), v.into()).is_none(),
            "duplicate manager property",
        )?;
    }
    Ok(map)
}
fn field<'a>(map: &'a BTreeMap<String, String>, key: &str) -> Result<&'a str> {
    map.get(key)
        .map(String::as_str)
        .ok_or_else(|| invalid("missing manager property"))
}
fn number(s: &str) -> Result<u64> {
    s.parse()
        .map_err(|_| invalid("invalid cgroup numeric value"))
}
fn scaled_time(digits: &str, scale: u64, error: &str) -> Result<u64> {
    number(digits)?
        .checked_mul(scale)
        .ok_or_else(|| invalid(error))
}

fn timespan(value: &str) -> Result<u64> {
    let mut total = 0u64;
    for part in value.split_ascii_whitespace() {
        let i = part
            .find(|c: char| !c.is_ascii_digit() && c != '.')
            .ok_or_else(|| invalid("invalid manager timespan"))?;
        let n = &part[..i];
        let unit = &part[i..];
        let scale = match unit {
            "us" => 1,
            "ms" => 1000,
            "s" => 1_000_000,
            "min" => 60_000_000,
            "h" => 3_600_000_000,
            _ => return Err(invalid("unsupported manager timespan")),
        };
        let (whole, frac) = n.split_once('.').unwrap_or((n, ""));
        let mut count = scaled_time(whole, scale, "manager timespan overflow")?;
        if !frac.is_empty() {
            require(
                frac.len() <= 6 && frac.bytes().all(|b| b.is_ascii_digit()),
                "invalid manager fraction",
            )?;
            let divisor = 10u64.pow(frac.len() as u32);
            let value = scaled_time(frac, scale, "manager fraction overflow")?;
            require(value % divisor == 0, "inexact manager timespan")?;
            count = count
                .checked_add(value / divisor)
                .ok_or_else(|| invalid("manager timespan overflow"))?;
        }
        total = total
            .checked_add(count)
            .ok_or_else(|| invalid("manager timespan overflow"))?;
    }
    require(total > 0, "empty manager timespan")?;
    Ok(total)
}
fn read_control(dir: &File, name: &str, mount: u64) -> Result<String> {
    use rustix::fs::{openat, Mode, OFlags};
    let pin = File::from(openat(
        dir,
        name,
        OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?);
    let meta = pin.metadata()?;
    require(
        meta.is_file() && fd_mount_id(&pin)? == mount,
        "invalid cgroup control path",
    )?;
    let file = reader_for(&pin, &meta, "cgroup control identity changed")?;
    let mut data = String::new();
    file.take(CONTROL_OUTPUT + 1).read_to_string(&mut data)?;
    require(
        data.len() as u64 <= CONTROL_OUTPUT,
        "cgroup metadata exceeded allowance",
    )?;
    Ok(data)
}
fn populated(dir: &File, mount: u64) -> Result<bool> {
    let events = read_control(dir, "cgroup.events", mount)?;
    let mut lines = events
        .lines()
        .filter_map(|line| line.strip_prefix("populated "));
    let value = match lines.next() {
        Some("0") => false,
        Some("1") => true,
        _ => return Err(invalid("invalid cgroup populated state")),
    };
    require(lines.next().is_none(), "duplicate populated state")?;
    Ok(value)
}

/// Operator-owned transaction. The first hook must check the aggregate
/// storage quota, job reservation, cancellation and authorization and
/// durably mark the exact ticket Running. The second hook must repeat the
/// preflight and durably bind the observed leaf before any work is allowed.
/// The final hook rechecks that persisted identity and the live grant,
/// limits and cancellation state. Hold the operator's authorization guard
/// until start returns. These hooks cannot release an admission token.
pub trait Authorization {
    fn record_running(&mut self, prepared: &Prepared) -> Result<()>;
    fn bind_leaf(&mut self, identity: &LeafIdentity) -> Result<()>;
    fn authorize_dispatch(&mut self, identity: &LeafIdentity) -> Result<()>;
}

// Consume the start capability. An error drops the channel before the
// worker is authorized. There is no operation to dispatch a second time.
fn dispatch(
    mut active: Active,
    approval: &mut dyn Authorization,
    verify: &mut dyn FnMut(&Active) -> Result<()>,
    build: Option<&build::Pending<'_>>,
) -> Result<Active> {
    verify(&active)?;
    if let Some(build) = build {
        build.stage(&mut active)?;
    }
    approval.bind_leaf(active.identity())?;
    verify(&active)?;
    approval.authorize_dispatch(active.identity())?;
    if let Some(build) = build {
        build.release(&mut active)?;
    } else {
        active.channel.write_all(&[1])?;
    }
    Ok(active)
}

// Inspect the same pinned leaf on both sides of the final authorization.
// Neither a slow external grant nor a manager query can extend the deadline.
fn recovery_pin(
    mut approve: impl FnMut() -> Result<()>,
    inspect: impl FnOnce() -> Result<File>,
    confirm: impl FnOnce(&File) -> Result<()>,
    check: impl Fn() -> Result<()>,
) -> Result<File> {
    check()?;
    approve()?;
    check()?;
    let pin = inspect()?;
    check()?;
    approve()?;
    check()?;
    confirm(&pin)?;
    check()?;
    Ok(pin)
}

fn check_peer(stream: &UnixStream, expected: u32) -> Result<()> {
    let peer = rustix::net::sockopt::socket_peercred(stream)?;
    require(
        expected != 0 && peer.uid.as_raw() == uid()? && peer.pid.as_raw_pid() as u32 == expected,
        "different supervisor peer",
    )
}

// A transient service inherits the user manager's CPU set by default.
// Copy the launch thread's reservation explicitly, then check the gate.
fn affinity(process: &str) -> Result<String> {
    parse_affinity(&fs::read_to_string(format!("/proc/{process}/status"))?)
}

fn parse_affinity(status: &str) -> Result<String> {
    let cpus = status
        .lines()
        .find_map(|line| line.strip_prefix("Cpus_allowed_list:"))
        .ok_or_else(|| invalid("missing CPU affinity"))?
        .trim();
    require(
        !cpus.is_empty()
            && cpus
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b',' | b'-')),
        "unexpected CPU affinity",
    )?;
    Ok(cpus.into())
}

// A user manager may see a different mount namespace than the SSH
// session holding the controller. Confirm the *same* cgroup inode via the
// authenticated gate's root and seal that mount ID as well. Never substitute
// an unverified peer-supplied path or compare only the pathname.
fn gate_mount(pid: u32, path: &Path, expected: Id) -> Result<u64> {
    let relative = path.strip_prefix("/").map_err(io::Error::other)?;
    let root = PathBuf::from(format!("/proc/{pid}/root"));
    let leaf = File::open(root.join(relative))?;
    let mount = fd_mount_id(&leaf)?;
    require(
        id(&leaf.metadata()?) == expected
            && mount == fd_mount_id(&File::open(root.join("sys/fs/cgroup"))?)?,
        "gate cgroup identity or mount differs",
    )?;
    Ok(mount)
}

fn verify_membership(identity: &LeafIdentity) -> Result<()> {
    let path = identity
        .cgroup
        .strip_prefix("/sys/fs/cgroup")
        .map_err(io::Error::other)?;
    let actual = fs::read_to_string(format!("/proc/{}/cgroup", identity.main_pid))?;
    require(
        actual == format!("0::/{}\n", path.display()),
        "gate outside worker generation",
    )
}

// Only an operator-provided native gate runs before dispatch. The trusted
// gate must call this before spawning children or opening any job input. It
// clears inherited environment for the actual worker. The live connection
// and the gate stay open through result collection until systemd retirement,
// even after a very short job. EOF or timeout never authorizes dispatch.
pub fn operator_gate(timeout: Duration) -> Result<UnixStream> {
    let mut channel = connect_gate(timeout)?;
    wait_for_go(&mut channel)?;
    Ok(channel)
}

fn wait_for_go(channel: &mut UnixStream) -> Result<()> {
    let mut permit = [0; 1];
    channel.read_exact(&mut permit)?;
    require(permit == [1], "no permission to dispatch worker")
}

/// Internal entry point for the service's own CLI. A socket request cannot
/// select the executable. Bind the running image to the launcher's sealed
/// compiler digest before accepting a plan. The manager enforces the outer
/// lifetime even when no controller survives to close the socket.
pub fn serve_self() -> Result<()> {
    let name = gate_variable("WATT_GENERATION_UNIT")?;
    let member = fs::read_to_string("/proc/self/cgroup")?;
    check_generation(&name, &member)?;
    let limit = gate_deadline(std::env::var("WATT_GENERATION_RUNTIME_MS").ok())?;
    let (path, mut image) = running_image()?;
    let digest = hash_image(&path, &mut image, limit)?;
    serve_build(&path, digest, gate_remaining(limit)?)
}

fn generation_nonce(raw: &str) -> Result<String> {
    let nonce = raw.trim().replace('-', "");
    require(
        nonce.len() == 32 && nonce.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid generation nonce",
    )?;
    Ok(nonce)
}

fn check_generation(name: &str, member: &str) -> Result<()> {
    let suffix = format!("/{name}\n");
    require(
        name.starts_with("watt-generation-")
            && name.ends_with(".service")
            && !name.contains(['/', '\n'])
            && member.starts_with("0::/")
            && member.ends_with(&suffix),
        "gate outside worker generation",
    )
}

fn gate_deadline(value: Option<String>) -> Result<Instant> {
    let millis = value
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|&value| value > 0)
        .ok_or_else(|| invalid("invalid operator gate lifetime"))?;
    deadline(Duration::from_millis(millis))
}

fn running_image() -> Result<(PathBuf, File)> {
    Ok((std::env::current_exe()?, File::open("/proc/self/exe")?))
}

fn hash_image(path: &Path, image: &mut File, limit: Instant) -> Result<[u8; 32]> {
    require(
        id(&image.metadata()?) == id(&pin_path(path)?.metadata()?),
        "running gate image changed",
    )?;
    let mut hash = Sha256::new();
    let mut buffer = [0; 16 * 1024];
    loop {
        require(!gate_remaining(limit)?.is_zero(), "gate lifetime exceeded")?;
        let count = image.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
    }
    Ok(hash.finalize().into())
}

fn gate_remaining(limit: Instant) -> Result<Duration> {
    limit
        .checked_duration_since(Instant::now())
        .ok_or_else(|| invalid("gate lifetime exceeded"))
}

fn gate_variable(name: &str) -> Result<String> {
    std::env::var(name).map_err(|_| invalid("missing operator gate environment"))
}

fn gate_parent(value: &str) -> Result<u32> {
    value.parse().map_err(|_| invalid("invalid supervisor PID"))
}

fn connect_gate(timeout: Duration) -> Result<UnixStream> {
    let unit = gate_variable("WATT_GENERATION_UNIT")?;
    let parent = gate_parent(&gate_variable("WATT_GENERATION_PARENT")?)?;
    let invocation = gate_variable("INVOCATION_ID")?;
    connect_named_gate(&unit, parent, &invocation, timeout)
}

fn gate_socket(flags: rustix::net::SocketFlags) -> Result<std::os::fd::OwnedFd> {
    use rustix::net::{socket_with, AddressFamily, SocketType};
    socket_with(AddressFamily::UNIX, SocketType::STREAM, flags, None).map_err(io::Error::from)
}

fn connect_named_gate(
    unit: &str,
    parent: u32,
    invocation: &str,
    timeout: Duration,
) -> Result<UnixStream> {
    use rustix::net::{connect, SocketAddrUnix, SocketFlags};
    require(
        invocation.len() == 32
            && invocation.bytes().all(|b| b.is_ascii_hexdigit())
            && invocation.bytes().any(|b| b != b'0'),
        "invalid operator invocation",
    )?;
    let fd = gate_socket(SocketFlags::NONBLOCK | SocketFlags::CLOEXEC)?;
    connect(&fd, &SocketAddrUnix::new_abstract_name(unit.as_bytes())?)?;
    let mut channel = UnixStream::from(fd);
    check_peer(&channel, parent)?;
    channel.set_nonblocking(false)?;
    channel.set_read_timeout(Some(timeout))?;
    channel.set_write_timeout(Some(timeout))?;
    channel.write_all(invocation.as_bytes())?;
    Ok(channel)
}

fn accept_gate(listener: &UnixListener, timeout: Duration) -> Result<(UnixStream, [u8; 32])> {
    let end = deadline(timeout)?;
    listener.set_nonblocking(true)?;
    let mut stream = loop {
        require(Instant::now() < end, "worker gate connection timed out")?;
        match listener.accept() {
            Ok((socket, _)) => break socket,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(5))
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    };
    stream.set_nonblocking(false)?;
    let mut bytes = [0; 32];
    let mut rest = &mut bytes[..];
    while !rest.is_empty() {
        require(Instant::now() < end, "worker gate handshake timed out")?;
        stream.set_read_timeout(Some(end.saturating_duration_since(Instant::now())))?;
        let n = stream.read(rest)?;
        require(n > 0, "worker gate closed before authorization")?;
        rest = &mut rest[n..];
    }
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    Ok((stream, bytes))
}

pub struct Supervisor {
    manager: Arc<()>,
    systemctl: Tool,
    systemd_run: Tool,
    runtime: PathBuf,
    runtime_pin: File,
    cgroup_root: PathBuf,
    manager_path: PathBuf,
    manager_pin: File,
    mount: u64,
    control_timeout: Duration,
}
// Verify the visible mount before consulting the user manager. Keep
// its exact path, open directory and mount together for later checks.
fn manager_cgroup(
    systemctl: &Tool,
    runtime: &Path,
    cgroup_root: &Path,
    mounts: &str,
    control_timeout: Duration,
) -> Result<(PathBuf, File, u64)> {
    let root_mount = fd_mount_id(&pin_path(cgroup_root)?)?.to_string();
    require(
        mounts.lines().any(|line| {
            line.split_ascii_whitespace().next() == Some(root_mount.as_str())
                && line.split_ascii_whitespace().nth(4) == Some("/sys/fs/cgroup")
                && line.contains(" - cgroup2 ")
        }),
        "expected visible cgroup2 root",
    )?;
    let output = success(
        systemctl,
        runtime,
        &[
            "--user".into(),
            "show".into(),
            "--property=ControlGroup".into(),
            "--value".into(),
        ],
        control_timeout,
    )?;
    let relative = path_component(output.trim())?;
    require(
        relative.file_name() == Some(OsStr::new(&format!("user@{}.service", uid()?))),
        "wrong systemd user manager",
    )?;
    let manager_path = cgroup_root.join(relative.strip_prefix("/").map_err(io::Error::other)?);
    let manager_pin = pin_path(&manager_path)?;
    let mount = fd_mount_id(&manager_pin)?;
    require(
        manager_pin.metadata()?.is_dir()
            && manager_pin.metadata()?.uid() == uid()?
            && mount.to_string() == root_mount,
        "manager outside visible cgroup2 mount",
    )?;
    Ok((manager_path, manager_pin, mount))
}

impl Supervisor {
    pub fn connect(
        _: Trust,
        systemctl: Tool,
        systemd_run: Tool,
        control_timeout: Duration,
    ) -> Result<Self> {
        require(
            !control_timeout.is_zero(),
            "missing supervisor command deadline",
        )?;
        let runtime = PathBuf::from(format!("/run/user/{}", uid()?));
        let runtime_pin = pin_path(&runtime)?;
        pinned_directory(&runtime, &runtime_pin, "runtime directory changed")?;
        let cgroup_root = PathBuf::from("/sys/fs/cgroup");
        let mounts = fs::read_to_string("/proc/self/mountinfo")?;
        let (manager_path, manager_pin, mount) =
            manager_cgroup(&systemctl, &runtime, &cgroup_root, &mounts, control_timeout)?;
        Ok(Self {
            manager: Arc::new(()),
            systemctl,
            systemd_run,
            runtime_pin,
            runtime,
            cgroup_root,
            manager_path,
            manager_pin,
            mount,
            control_timeout,
        })
    }
    fn check_manager(&self) -> Result<()> {
        require(
            checked_private_root(&self.runtime)? == id(&self.runtime_pin.metadata()?),
            "runtime directory replaced",
        )?;
        require(
            id(&self.manager_pin.metadata()?) == id(&pin_path(&self.manager_path)?.metadata()?)
                && fd_mount_id(&pin_path(&self.manager_path)?)? == self.mount
                && fd_mount_id(&self.manager_pin)? == self.mount,
            "user manager cgroup identity changed",
        )
    }
    pub fn prepare(&self, binding: JobBinding, limits: Limits) -> Result<Prepared> {
        self.check_manager()?;
        limits.check()?;
        require(binding.generation > 0, "missing durable generation")?;
        let nonce = generation_nonce(&fs::read_to_string("/proc/sys/kernel/random/uuid")?)?;
        Ok(Prepared {
            manager: self.manager.clone(),
            binding,
            unit: format!("watt-generation-{}-{nonce}.service", binding.generation),
            limits,
            affinity: affinity("thread-self")?,
            plan: None,
            seal: None,
        })
    }
    fn show(&self, unit: &str) -> Result<BTreeMap<String, String>> {
        self.check_manager()?;
        let mut args = vec!["--user".into(), "show".into(), "--no-pager".into()];
        for key in [
            "Id",
            "Type",
            "Transient",
            "Restart",
            "MainPID",
            "MemoryMax",
            "MemorySwapMax",
            "TasksMax",
            "CPUQuotaPerSecUSec",
            "LoadState",
            "ActiveState",
            "InvocationID",
            "ControlGroup",
            "Delegate",
            "ExitType",
            "KillMode",
            "NoNewPrivileges",
            "SendSIGKILL",
            "TimeoutStopUSec",
            "RuntimeMaxUSec",
        ] {
            args.extend(["-p".into(), key.into()]);
        }
        args.push(unit.into());
        fields(&success(
            &self.systemctl,
            &self.runtime,
            &args,
            self.control_timeout,
        )?)
    }
    // Listing the exact generated name also works after --collect, when
    // show on an unloaded unit can omit properties or return a failure.
    fn absent(&self, unit: &str) -> Result<bool> {
        self.check_manager()?;
        let output = success(
            &self.systemctl,
            &self.runtime,
            &[
                "--user".into(),
                "list-units".into(),
                "--all".into(),
                "--plain".into(),
                "--no-pager".into(),
                "--no-legend".into(),
                "--full".into(),
                unit.into(),
            ],
            self.control_timeout,
        )?;
        Ok(output.is_empty())
    }

    /// Launch the reviewed operator gate with fixed arguments. The helper
    /// itself decides which sealed job to run. No executable, environment
    /// or argv is forwarded from a wire request.
    pub fn start(
        &self,
        prepared: Prepared,
        gate: &Tool,
        cwd: &Path,
        approval: &mut impl Authorization,
    ) -> Result<Active> {
        self.launch(prepared, gate, cwd, approval, None)
    }

    fn launch(
        &self,
        mut prepared: Prepared,
        gate: &Tool,
        cwd: &Path,
        approval: &mut dyn Authorization,
        build: Option<&build::Pending<'_>>,
    ) -> Result<Active> {
        require(
            Arc::ptr_eq(&self.manager, &prepared.manager),
            "different supervisor generation",
        )?;
        let directory = pin_path(cwd)?;
        let expected = pinned_directory(cwd, &directory, "worker root changed")?;
        gate.check()?;
        let address = SocketAddr::from_abstract_name(prepared.unit.as_bytes())?;
        let listener = UnixListener::bind_addr(&address)?;
        let mut launch = prepared.args();
        let mut working = OsString::from("--working-directory=");
        working.push(cwd);
        launch.push(working);
        launch.extend([
            "--".into(),
            gate.path.as_os_str().into(),
            "--watt-generation-gate".into(),
        ]);
        require(
            self.absent(&prepared.unit)?,
            "generation unit already exists",
        )?;
        if let Some(build) = build {
            prepared.seal = Some(Box::new(self.seal_build(&prepared, gate, build.spec)?));
        }
        approval.record_running(&prepared)?;
        // Any subsequent error retains the unresolved Running record. A
        // newly observed unit name alone is never permission to stop it.
        gate.check()?;
        require(
            checked_private_root(cwd)? == expected && affinity("thread-self")? == prepared.affinity,
            "worker root or CPU reservation changed before gate",
        )?;
        success(
            &self.systemd_run,
            &self.runtime,
            &launch,
            self.control_timeout,
        )?;
        let (channel, invocation) = accept_gate(&listener, self.control_timeout)?;
        let active = self.observe(prepared, channel)?;
        active.identity.check_invocation(&invocation)?;
        dispatch(
            active,
            approval,
            &mut |active| {
                gate.check()?;
                let reason = "worker gate executable or root changed";
                active
                    .identity
                    .check_process(id(&gate.pin.metadata()?), expected, reason)?;
                require(checked_private_root(cwd)? == expected, reason)?;
                self.verify_active(active)
            },
            build,
        )
    }
    fn properties(
        &self,
        prepared: &Prepared,
        map: &BTreeMap<String, String>,
    ) -> Result<(PathBuf, String)> {
        require(
            field(map, "Id")? == prepared.unit
                && field(map, "ActiveState")? == "active"
                && field(map, "Type")? == "exec"
                && field(map, "Transient")? == "yes"
                && field(map, "Restart")? == "no"
                && field(map, "LoadState")? == "loaded"
                && field(map, "ExitType")? == "cgroup"
                && field(map, "KillMode")? == "control-group"
                && field(map, "Delegate")? == "no"
                && field(map, "NoNewPrivileges")? == "yes"
                && field(map, "SendSIGKILL")? == "yes",
            "worker manager settings differ",
        )?;
        require(
            number(field(map, "MemoryMax")?)? == prepared.limits.memory_bytes
                && number(field(map, "MemorySwapMax")?)? == 0
                && number(field(map, "TasksMax")?)? == prepared.limits.tasks
                && timespan(field(map, "CPUQuotaPerSecUSec")?)?
                    == u64::from(prepared.limits.cpu_percent) * 10_000,
            "worker manager budget differs",
        )?;
        let invocation = field(map, "InvocationID")?;
        require(
            invocation.len() == 32
                && invocation.bytes().all(|b| b.is_ascii_hexdigit())
                && invocation.bytes().any(|b| b != b'0'),
            "missing exact invocation identity",
        )?;
        require(
            u128::from(timespan(field(map, "TimeoutStopUSec")?)?)
                <= prepared.limits.stop.as_micros()
                && u128::from(timespan(field(map, "RuntimeMaxUSec")?)?)
                    <= prepared.limits.runtime.as_micros(),
            "worker manager deadline exceeds grant",
        )?;
        let path = path_component(field(map, "ControlGroup")?)?;
        let path = self
            .cgroup_root
            .join(path.strip_prefix("/").map_err(io::Error::other)?);
        require(
            path.starts_with(&self.manager_path)
                && path.file_name() == Some(OsStr::new(&prepared.unit)),
            "worker cgroup outside exact manager unit",
        )?;
        Ok((path, invocation.into()))
    }
    fn check_limits(&self, prepared: &Prepared, pin: &File) -> Result<()> {
        let read = |name| read_control(pin, name, self.mount);
        let cpu = read("cpu.max")?;
        let mut rows = cpu.split_ascii_whitespace();
        let quota = number(rows.next().ok_or_else(|| invalid("missing CPU quota"))?)?;
        let period = number(rows.next().ok_or_else(|| invalid("missing CPU period"))?)?;
        require(
            period > 0
                && quota > 0
                && rows.next().is_none()
                && u128::from(quota) * 100
                    <= u128::from(period) * u128::from(prepared.limits.cpu_percent),
            "worker CPU quota exceeds grant",
        )?;
        require(
            number(read("memory.max")?.trim())? <= prepared.limits.memory_bytes
                && number(read("memory.swap.max")?.trim())? == 0
                && number(read("pids.max")?.trim())? <= prepared.limits.tasks,
            "worker memory/swap/task limits exceed grant",
        )
    }
    fn observe(&self, prepared: Prepared, channel: UnixStream) -> Result<Active> {
        let state = self.show(&prepared.unit)?;
        require(
            field(&state, "ActiveState")? == "active",
            "worker not observed active",
        )?;
        let (path, invocation) = self.properties(&prepared, &state)?;
        let pin = pin_path(&path)?;
        let meta = pin.metadata()?;
        require(
            meta.is_dir()
                && meta.uid() == uid()?
                && fd_mount_id(&pin)? == self.mount
                && populated(&pin, self.mount)?,
            "worker leaf not populated on manager mount",
        )?;
        self.check_limits(&prepared, &pin)?;
        let main_pid = field(&state, "MainPID")?
            .parse::<u32>()
            .map_err(|_| invalid("invalid gate PID"))?;
        check_peer(&channel, main_pid)?;
        let identity = LeafIdentity {
            main_pid,
            binding: prepared.binding,
            plan: prepared.plan,
            unit: prepared.unit.clone(),
            invocation,
            gate_mount: gate_mount(main_pid, &path, id(&meta))?,
            cgroup: path,
            device: meta.dev(),
            inode: meta.ino(),
            mount: self.mount,
        };
        Ok(Active {
            prepared,
            identity,
            pin,
            channel,
            control: None,
        })
    }
    fn verify_active(&self, active: &Active) -> Result<()> {
        check_peer(&active.channel, active.identity.main_pid)?;
        self.verify_leaf(&active.prepared, &active.identity, &active.pin)
    }
    fn verify_leaf(&self, prepared: &Prepared, identity: &LeafIdentity, held: &File) -> Result<()> {
        require(
            Arc::ptr_eq(&self.manager, &prepared.manager)
                && identity.binding == prepared.binding
                && identity.plan == prepared.plan
                && identity.unit == prepared.unit,
            "wrong supervisor generation",
        )?;
        let state = self.show(&identity.unit)?;
        let (path, invocation) = self.properties(prepared, &state)?;
        let pin = pin_path(&path)?;
        require(
            path == identity.cgroup
                && invocation == identity.invocation
                && id(&pin.metadata()?) == (identity.device, identity.inode)
                && pin.metadata()?.uid() == uid()?
                && id(&held.metadata()?) == (identity.device, identity.inode)
                && fd_mount_id(&pin)? == identity.mount
                && identity.mount == self.mount
                && number(field(&state, "MainPID")?)? == u64::from(identity.main_pid)
                && gate_mount(identity.main_pid, &path, id(&pin.metadata()?))?
                    == identity.gate_mount
                && populated(&pin, self.mount)?,
            "stale worker invocation or leaf",
        )?;
        verify_membership(identity)?;
        identity.check_affinity(prepared)?;
        self.check_limits(prepared, &pin)
    }
    fn seal_build(
        &self,
        prepared: &Prepared,
        gate: &Tool,
        build: &BuildCapture<'_>,
    ) -> Result<PreparedSeal> {
        self.check_manager()?;
        Ok(PreparedSeal {
            binding: prepared.binding,
            unit: prepared.unit.clone(),
            plan: prepared
                .plan
                .ok_or_else(|| invalid("missing prepared build plan"))?,
            limits: prepared.limits,
            affinity: prepared.affinity.clone(),
            boot: fs::read_to_string("/proc/sys/kernel/random/boot_id")?,
            owner: uid()?,
            manager: id(&self.manager_pin.metadata()?),
            manager_path: self.manager_path.clone(),
            mount: self.mount,
            runtime: id(&self.runtime_pin.metadata()?),
            systemctl: ToolSeal::capture(&self.systemctl)?,
            systemd_run: ToolSeal::capture(&self.systemd_run)?,
            gate: ToolSeal::capture(gate)?,
            compiler: ToolSeal::capture(build.worker)?,
            cwd: build.work.into(),
            directory: checked_private_root(build.work)?,
        })
    }

    /// Retire an observed, still-live cooperative generation after a
    /// controller crash. The trusted caller holds the exclusive journal
    /// and original reservation throughout. It must re-read the authenticated
    /// Bound phase and authorize this exact seal and leaf under that lock
    /// both before inspection and immediately before requesting the stop.
    /// Starting, missing, already stopped, or unverifiable work remains
    /// unresolved. There is deliberately no resume or launch operation.
    pub fn retire_recovered(
        &self,
        seal: &PreparedSeal,
        bound: &LeafIdentity,
        gate: &Tool,
        build: &BuildCapture<'_>,
        mut approve: impl FnMut(&PreparedSeal, &LeafIdentity) -> Result<()>,
    ) -> Result<Retired> {
        self.recover_bound(seal, bound, gate, build, &mut approve)
    }

    // One recovery sequence for all approval providers. Never cache the
    // grant across the live inspection.
    fn recover_bound(
        &self,
        seal: &PreparedSeal,
        bound: &LeafIdentity,
        gate: &Tool,
        build: &BuildCapture<'_>,
        approve: &mut dyn FnMut(&PreparedSeal, &LeafIdentity) -> Result<()>,
    ) -> Result<Retired> {
        seal.check_binding(bound)?;
        let until = deadline(self.control_timeout)?;
        let check = || require(Instant::now() < until, "recovery preflight timed out");
        // Local verification context only. Do not generate a nonce, create
        // a service, mint an Active channel, or issue another dispatch.
        let prepared = Prepared {
            manager: self.manager.clone(),
            binding: seal.binding,
            unit: seal.unit.clone(),
            limits: seal.limits,
            affinity: seal.affinity.clone(),
            plan: Some(seal.plan),
            seal: None,
        };
        let confirm = |pin: &File| {
            seal.check_binding(bound)?;
            let reason = "recovered gate or root differs";
            bound.check_process(seal.gate.inode, seal.directory, reason)?;
            require(self.seal_build(&prepared, gate, build)? == *seal, reason)?;
            self.verify_leaf(&prepared, bound, pin)
        };
        let pin = recovery_pin(
            || approve(seal, bound),
            || {
                require(
                    self.seal_build(&prepared, gate, build)? == *seal,
                    "recovery manager or toolchain changed",
                )?;
                build.verify_recovery(seal.plan, &check)?;
                gate.check_with(check)?;
                let pin = pin_path(&bound.cgroup)?;
                self.verify_leaf(&prepared, bound, &pin)?;
                confirm(&pin)?;
                Ok(pin)
            },
            // The grant may block. Repeat the exact live observation
            // against the same pinned cgroup after the callback returns.
            confirm,
            check,
        )?;
        let mut retired = self.stop_verified(bound, &pin, seal.limits)?;
        retired.recovery = Some(Arc::new(seal.clone()));
        Ok(retired)
    }

    /// Exact bounded manager stop and positive retirement observation. A
    /// changed/missing leaf before stop, unknown manager result, or surviving
    /// process tree returns no proof. Never kill a guessed PID or new unit.
    pub fn retire(&self, active: &Active, recorded: &LeafIdentity) -> Result<Retired> {
        require(
            active.identity() == recorded,
            "retirement differs from recorded generation",
        )?;
        self.verify_active(active)?;
        self.stop_verified(&active.identity, &active.pin, active.prepared.limits)
    }
    fn stop_verified(
        &self,
        identity: &LeafIdentity,
        held: &File,
        limits: Limits,
    ) -> Result<Retired> {
        let start = Instant::now();
        let timeout = limits
            .stop
            .checked_add(self.control_timeout)
            .ok_or_else(|| invalid("stop deadline overflow"))?;
        success(
            &self.systemctl,
            &self.runtime,
            &[
                "--user".into(),
                "stop".into(),
                identity.unit.as_str().into(),
            ],
            timeout,
        )?;
        // Never reinterpret another inactive invocation as retirement.
        // The synchronized stop and --collect must remove this exact unit.
        require(
            self.absent(&identity.unit)?,
            "unit still present after stop",
        )?;
        let end = deadline(self.control_timeout)?;
        loop {
            let empty = match pin_path(&identity.cgroup) {
                Ok(pin) => {
                    require(
                        id(&pin.metadata()?) == (identity.device, identity.inode)
                            && fd_mount_id(&pin)? == identity.mount,
                        "worker leaf replaced after stop",
                    )?;
                    !populated(&pin, identity.mount)?
                        && read_control(&pin, "cgroup.procs", identity.mount)?
                            .trim()
                            .is_empty()
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    // A renamed leaf can still be populated. Linux reports
                    // the original deleted name on the pinned descriptor.
                    let mut deleted = identity.cgroup.as_os_str().to_owned();
                    deleted.push(" (deleted)");
                    require(
                        fs::read_link(descriptor(held))?.as_os_str() == deleted,
                        "worker leaf moved without retirement",
                    )?;
                    true
                }
                Err(e) => return Err(e),
            };
            if empty {
                require(
                    self.absent(&identity.unit)?,
                    "worker generation name reused",
                )?;
                return Ok(Retired {
                    identity: identity.clone(),
                    elapsed: start.elapsed(),
                    recovery: None,
                });
            }
            require(
                Instant::now() < end,
                "worker tree retirement remains uncertain",
            )?;
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

#[cfg(test)]
#[path = "generation_supervisor/tests.rs"]
mod tests;
