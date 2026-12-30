//! Single-use, controller-to-gate protocol for a sealed build or saved test.
//! Neither endpoint accepts a client, executable, argv or free-form environment.
//! The operator independently pins the compiler at each end. Captured bytes
//! are provisional until the exact generation retires and the product store
//! verifies and seals them.
use super::*;
use serde::{Deserialize, Serialize};
use std::net::Shutdown;
use std::sync::atomic::{AtomicBool, Ordering};

// Pin the private roots for the entire job. The compiler runs with an
// empty environment, TMPDIR under work and --no-cache. An independently
// writable cache outside those roots would require a separate reservation.
struct Root {
    path: PathBuf,
    pin: File,
    identity: Id,
}

/// Sample allocated blocks and a conservative volume reserve for one
/// trusted cooperative worker. This cannot enforce a quota between samples.
pub struct VolumeWatch {
    roots: Vec<Root>,
    mount: u64,
    allocation: u64,
    headroom: Option<u64>,
}

impl VolumeWatch {
    /// Cooperative mode retains the full host reservation above the
    /// operator floor, even if some of those bytes are already allocated.
    pub fn open(
        work: &Path,
        profiles: &Path,
        allocation_bytes: u64,
        free_floor: u64,
        aggregate_bytes: u64,
    ) -> Result<Self> {
        require(
            free_floor > 0 && aggregate_bytes >= allocation_bytes,
            "invalid cooperative disk reserve",
        )?;
        let headroom = free_floor
            .checked_add(aggregate_bytes)
            .ok_or_else(|| invalid("disk reserve overflow"))?;
        Self::new(work, profiles, allocation_bytes, Some(headroom))
    }

    /// The caller separately verifies the dedicated volume's enforced cap.
    pub fn quota(work: &Path, profiles: &Path, allocation_bytes: u64) -> Result<Self> {
        Self::new(work, profiles, allocation_bytes, Some(1))
    }

    fn new(work: &Path, profiles: &Path, allocation: u64, headroom: Option<u64>) -> Result<Self> {
        require(allocation > 0, "missing job disk allocation")?;
        let mut watch = Self {
            mount: fd_mount_id(&pin_path(work)?)?,
            roots: Vec::new(),
            allocation,
            headroom,
        };
        watch.add(work)?;
        watch.add(profiles)?;
        watch.observe()?;
        Ok(watch)
    }

    fn add(&mut self, path: &Path) -> Result<()> {
        let identity = checked_private_root(path)?;
        let pin = pin_path(path)?;
        require(
            id(&pin.metadata()?) == identity
                && fd_mount_id(&pin)? == self.mount
                && self.roots.iter().all(|other| {
                    other.identity != identity
                        && !other.path.starts_with(path)
                        && !path.starts_with(&other.path)
                }),
            "overlapping or changed volume roots",
        )?;
        self.roots.push(Root {
            path: path.to_owned(),
            pin,
            identity,
        });
        Ok(())
    }

    /// Include the per-job copies in the retained store before writing.
    pub fn with_products(mut self, path: &Path) -> Result<Self> {
        require(self.roots.len() == 2, "already watching retained products")?;
        self.add(path)?;
        self.observe()?;
        Ok(self)
    }

    /// A read-only reopen must still verify the private retained tree.
    /// No new space reservation is needed to read existing products.
    pub fn verify_products(path: &Path, allocation_bytes: u64) -> Result<()> {
        require(allocation_bytes > 0, "missing job disk allocation")?;
        let mut watch = Self {
            mount: fd_mount_id(&pin_path(path)?)?,
            roots: Vec::new(),
            allocation: allocation_bytes,
            headroom: None,
        };
        watch.add(path)?;
        watch.observe()
    }

    /// Keep the originals charged while writing up to three copies
    /// (stdout, stderr and module). Each may need its own last fragment.
    /// Filesystem metadata and compression make this an estimate. Recheck
    /// actual allocated blocks after syncing the copies, before publication.
    pub fn reserve_products(&self, logical_bytes: u64, retained: u64) -> Result<()> {
        require(self.roots.len() == 3, "missing retained product root")?;
        let volume = rustix::fs::fstatvfs(File::open(descriptor(&self.roots[2].pin))?)?;
        let fragment = volume.f_frsize;
        require(fragment > 0, "unknown product fragment size")?;
        let extra = if logical_bytes == 0 {
            0
        } else {
            logical_bytes
                .div_ceil(fragment)
                .checked_add(2)
                .and_then(|n| n.checked_mul(fragment))
                .ok_or_else(|| invalid("retained product estimate overflow"))?
        };
        // The active claim must fit both the staging peak and the later
        // ledger reservation before the first retained file is created.
        self.sample(extra.max(retained))
    }

    fn check_roots(&self, extra: u64) -> Result<()> {
        for root in &self.roots {
            let named = pin_path(&root.path)?;
            require(
                id(&named.metadata()?) == root.identity
                    && fd_mount_id(&named)? == self.mount
                    && checked_private_root(&root.path)? == root.identity,
                "monitored volume root changed",
            )?;
        }
        let Some(reserve) = self.headroom else {
            return Ok(());
        };
        let volume = rustix::fs::fstatvfs(File::open(descriptor(&self.roots[0].pin))?)?;
        Self::check_space(
            volume.f_bavail,
            volume.f_blocks,
            volume.f_frsize,
            extra,
            reserve,
        )
    }

    fn check_space(
        available: u64,
        blocks: u64,
        fragment: u64,
        extra: u64,
        reserve: u64,
    ) -> Result<()> {
        let free = available
            .checked_mul(fragment)
            .ok_or_else(|| invalid("volume availability overflow"))?;
        require(
            fragment > 0
                && available <= blocks
                && free.checked_sub(extra).is_some_and(|n| n >= reserve),
            "insufficient volume headroom",
        )
    }

    /// Include directory metadata and actual blocks for sparse files.
    /// O_PATH never invokes FIFO or device I/O. Any incomplete walk fails
    /// closed, including a disappearing entry or nested mount.
    pub fn observe(&self) -> Result<()> {
        self.sample(0)
    }

    // Resolve only the immediate child returned by read_dir. Disappearance
    // between enumeration and pinning invalidates the entire sample.
    fn pin_entry(dir: &File, entry: fs::DirEntry) -> Result<File> {
        use rustix::fs::{openat, Mode, OFlags};
        Ok(File::from(openat(
            dir,
            entry.file_name(),
            OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )?))
    }

    fn debit_blocks(remaining: u64, blocks: u64) -> Result<u64> {
        blocks
            .checked_mul(512)
            .and_then(|bytes| remaining.checked_sub(bytes))
            .ok_or_else(|| invalid("job allocated disk exceeds reservation"))
    }

    fn sample(&self, extra: u64) -> Result<()> {
        self.sample_with(extra, |_| {})
    }

    fn sample_with(&self, extra: u64, mut charged: impl FnMut(&fs::Metadata)) -> Result<()> {
        self.check_roots(extra)?;
        let owner = uid()?;
        let mut remaining = self
            .allocation
            .checked_sub(extra)
            .ok_or_else(|| invalid("retained copy exceeds job reservation"))?;
        let mut charge = |file: &File| -> Result<bool> {
            let meta = file.metadata()?;
            require(
                fd_mount_id(file)? == self.mount
                    && meta.uid() == owner
                    && (meta.is_dir() || (meta.is_file() && meta.nlink() == 1)),
                "unsupported monitored file, owner, link or mount",
            )?;
            remaining = Self::debit_blocks(remaining, meta.blocks())?;
            charged(&meta);
            Ok(meta.is_dir())
        };
        for root in &self.roots {
            charge(&root.pin)?;
            // Keep descriptors only for the current ancestry, never for
            // every sibling in a wide materialized source tree.
            let mut stack = vec![(root.pin.try_clone()?, fs::read_dir(descriptor(&root.pin))?)];
            while let Some((dir, entries)) = stack.last_mut() {
                let Some(entry) = entries.next() else {
                    stack.pop();
                    continue;
                };
                let child = Self::pin_entry(dir, entry?)?;
                if charge(&child)? {
                    let entries = fs::read_dir(descriptor(&child))?;
                    stack.push((child, entries));
                }
            }
        }
        self.check_roots(extra)
    }
}

/// Host-only capture of an already authorized immutable snapshot. Only the
/// controller holding the operator's sealed pair may supply the suite entry.
pub struct BuildCapture<'a> {
    pub worker: &'a Tool,
    pub entry: &'a Path,
    pub work: &'a Path,
    pub profiles: &'a Path,
    pub snapshot: &'a str,
    pub files: usize,
    pub input_limit: u64,
    pub output_limit: u64,
    pub deadline: Instant,
    pub host_limits: &'a BTreeMap<&'static str, u64>,
}

/// Produced only on a complete receipt from the identified gate. The host
/// must compare identity with Retired before publishing any payload.
pub struct Captured {
    identity: LeafIdentity,
    pub child_pid: u32,
    pub exit_code: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub module: Option<Vec<u8>>,
}
impl Captured {
    pub fn identity(&self) -> &LeafIdentity {
        &self.identity
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    leaf: LeafIdentity,
    plan: Plan,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    compiler: [u8; 32],
    snapshot: String,
    files: usize,
    input_limit: u64,
    entry: String,
    work: PathBuf,
    profiles: PathBuf,
    work_id: Id,
    profile_id: Id,
    output_limit: u64,
    host_limits: BTreeMap<String, u64>,
}

fn source_name(path: &Path) -> Result<&str> {
    path.to_str().ok_or_else(|| invalid("non-UTF8 build input"))
}

fn validate_entry(entry: &str) -> Result<()> {
    require(
        entry.split('/').all(|c| !matches!(c, "" | "." | ".."))
            && !entry.chars().any(char::is_control)
            && (entry.ends_with(".watt") || entry.ends_with(".wat")),
        "expected relative WATT build source",
    )
}

impl Plan {
    // The operator's snapshot binds both fixed names, lengths and digests.
    // The gate receives no client recipe, target path or test selector.
    fn saved_test(&self) -> bool {
        self.entry == "suite.wasm"
    }

    fn digest(&self) -> Result<[u8; 32]> {
        let domain: &[u8] = if self.saved_test() {
            b"watt-gated-saved-test-plan-v1\0"
        } else {
            b"watt-gated-build-plan-v1\0"
        };
        Ok(Sha256::new_with_prefix(domain)
            .chain_update(serde_json::to_vec(self)?)
            .finalize()
            .into())
    }
    fn check(&self) -> Result<()> {
        if !self.saved_test() {
            validate_entry(&self.entry)?;
        }
        require(
            self.host_limits.iter().all(|(key, value)| {
                *value > 0
                    && matches!(
                        key.as_str(),
                        "WATT_MEMORY_BYTES"
                            | "WATT_TABLE_ELEMENTS"
                            | "WATT_TEST_CASES"
                            | "WATT_TEST_FUEL"
                            | "WATT_RUN_FUEL"
                            | "WATT_COMMAND_FUEL"
                            | "WATT_COMMAND_TIMEOUT_MS"
                            | "WATT_COMPILER_FUEL"
                            | "WATT_COMPILER_TIMEOUT_MS"
                            | "WATT_DISK_FILES"
                            | "WATT_DISK_DIRECTORIES"
                            | "WATT_DISK_FILE_BYTES"
                            | "WATT_DISK_BYTES"
                    )
            }),
            "invalid build host allowance",
        )?;
        require(
            self.output_limit > 0
                && self.work_id != self.profile_id
                && !self.work.starts_with(&self.profiles)
                && !self.profiles.starts_with(&self.work)
                && checked_private_root(&self.work)? == self.work_id
                && checked_private_root(&self.profiles)? == self.profile_id,
            "build roots or grant differ",
        )?;
        let mount = fd_mount_id(&pin_path(&self.work)?)?;
        let entry = pin_path(&self.work.join("input").join(&self.entry))?;
        require(
            entry.metadata()?.is_file()
                && fd_mount_id(&entry)? == mount
                && fd_mount_id(&pin_path(&self.profiles)?)? == mount,
            "invalid build entry or profile mount",
        )?;
        require(
            fs::read_dir(&self.profiles)?.next().is_none(),
            "unexpected producer in uninstrumented build",
        )
    }
    fn check_start(&self) -> Result<()> {
        self.check()?;
        match fs::symlink_metadata(self.work.join("result.wasm")) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            _ => Err(invalid("unexpected previous build result")),
        }
    }
}

fn seal(request: &[u8]) -> [u8; 32] {
    Sha256::new_with_prefix(b"watt-gated-build-v1\0")
        .chain_update(request)
        .finalize()
        .into()
}

// A single canonical header followed by three exact byte strings. The
// request digest binds the durable ticket, invocation, worker pin and limits.
// No response field can authorize a different command or an admission release.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Header {
    request: [u8; 32],
    child_pid: u32,
    exit_code: i32,
    streams: [u64; 3],
    hashes: [[u8; 32]; 3],
}

fn send(channel: &mut UnixStream, request: &[u8], output: Captured) -> Result<()> {
    let streams = [
        output.stdout,
        output.stderr,
        output.module.unwrap_or_default(),
    ];
    let header = Header {
        request: seal(request),
        child_pid: output.child_pid,
        exit_code: output.exit_code,
        streams: streams.each_ref().map(|b| b.len() as u64),
        hashes: streams.each_ref().map(|b| Sha256::digest(b).into()),
    };
    send_header(channel, &serde_json::to_vec(&header)?)?;
    for bytes in streams {
        channel.write_all(&bytes)?;
    }
    channel.shutdown(Shutdown::Write)
}

// Enforce the wire limit before writing even the success tag.
fn send_header(channel: &mut UnixStream, bytes: &[u8]) -> Result<()> {
    require(
        bytes.len() as u64 <= CONTROL_OUTPUT,
        "build receipt too large",
    )?;
    channel.write_all(&[GATE_RESULT])?;
    channel.write_all(&(bytes.len() as u32).to_le_bytes())?;
    channel.write_all(bytes)
}

type Check<'a> = &'a dyn Fn() -> Result<()>;

const PAUSE: Duration = Duration::from_millis(5);
fn transfer(mut operation: impl FnMut() -> Result<usize>, check: Check<'_>) -> Result<usize> {
    loop {
        check()?;
        match operation() {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => std::thread::sleep(PAUSE),
            result => return result,
        }
    }
}

fn read_receipt(channel: &mut UnixStream, buffer: &mut [u8], check: Check<'_>) -> Result<usize> {
    let n = transfer(|| channel.read(buffer), check)?;
    require(n != 0, "truncated build receipt")?;
    Ok(n)
}

// Prefixes have a fixed wire width. Keep variable-size payloads separate
// so a peer-declared length never causes an up-front allocation.
fn prefix<const N: usize>(channel: &mut UnixStream, check: Check<'_>) -> Result<[u8; N]> {
    let mut bytes = [0; N];
    let mut offset = 0;
    while offset < N {
        offset += read_receipt(channel, &mut bytes[offset..], check)?;
    }
    Ok(bytes)
}

fn exact(channel: &mut UnixStream, mut length: u64, check: Check<'_>) -> Result<Vec<u8>> {
    let mut result = Vec::new();
    let mut chunk = [0; 8192];
    while length != 0 {
        let n = length.min(chunk.len() as u64) as usize;
        let size = read_receipt(channel, &mut chunk[..n], check)?;
        result.extend_from_slice(&chunk[..size]);
        length -= size as u64;
    }
    Ok(result)
}
// A failure is an independent bounded private diagnostic, never a partial
// successful receipt. No job output is included in this error channel.
const GATE_ERROR: u8 = 0;
const GATE_READY: u8 = 1;
const GATE_RESULT: u8 = 2;
const BUILD_STAGE: u8 = 3;
const ERROR_BYTES: usize = 512;
fn fail_gate(channel: &mut UnixStream, stage: &str, error: &io::Error) -> Result<()> {
    let description = format!("gated build {stage}: {error}");
    let bytes = description.as_bytes();
    let n = bytes.len().min(ERROR_BYTES);
    channel.write_all(&[GATE_ERROR])?;
    channel.write_all(&(n as u16).to_le_bytes())?;
    channel.write_all(&bytes[..n])
}
fn expect_frame(channel: &mut UnixStream, kind: u8, check: Check<'_>) -> Result<()> {
    let [tag] = prefix::<1>(channel, check)?;
    if tag == GATE_ERROR {
        let n = u16::from_le_bytes(prefix(channel, check)?);
        require(
            usize::from(n) <= ERROR_BYTES,
            "gate diagnostic exceeds limit",
        )?;
        let detail = exact(channel, u64::from(n), check)?;
        return Err(invalid(&String::from_utf8_lossy(&detail)));
    }
    require(tag == kind, "out of order build frame")
}

fn receive(
    channel: &mut UnixStream,
    request: &[u8],
    expected: &Request,
    check: Check<'_>,
) -> Result<Captured> {
    expect_frame(channel, GATE_RESULT, check)?;
    let length = u32::from_le_bytes(prefix(channel, check)?);
    require(
        u64::from(length) <= CONTROL_OUTPUT,
        "build receipt header exceeds allowance",
    )?;
    let raw = exact(channel, length.into(), check)?;
    let header: Header = serde_json::from_slice(&raw)?;
    require(
        serde_json::to_vec(&header)? == raw,
        "noncanonical build receipt",
    )?;
    require(
        header.request == seal(request)
            && header.child_pid > 0
            && header.child_pid != expected.leaf.main_pid
            && (0..=255).contains(&header.exit_code)
            && if expected.plan.saved_test() {
                header.streams[2] == 0 && (header.exit_code != 0 || header.streams[0] > 0)
            } else {
                (header.exit_code == 0) == (header.streams[2] > 0)
            },
        "wrong request, exit or result in build receipt",
    )?;
    let mut remaining = expected.plan.output_limit;
    let mut streams = [Vec::new(), Vec::new(), Vec::new()];
    for ((bytes, length), digest) in streams.iter_mut().zip(header.streams).zip(header.hashes) {
        remaining = remaining
            .checked_sub(length)
            .ok_or_else(|| invalid("build streams exceed output grant"))?;
        *bytes = exact(channel, length, check)?;
        require(
            <[u8; 32]>::from(Sha256::digest(bytes.as_slice())) == digest,
            "build stream digest differs",
        )?;
    }
    require(
        transfer(|| channel.read(&mut [0]), check)? == 0,
        "trailing build receipt data",
    )?;
    let [stdout, stderr, wasm] = streams;
    Ok(Captured {
        identity: expected.leaf.clone(),
        child_pid: header.child_pid,
        exit_code: header.exit_code,
        stdout,
        stderr,
        module: (!wasm.is_empty()).then_some(wasm),
    })
}

// An identical duplicate is still an ambiguous manifest. Check uniqueness
// independently of the order in which the directory supplies names.
fn record_source(
    files: &mut BTreeMap<String, (u64, sha2::digest::Output<Sha256>)>,
    name: &str,
    size: u64,
    digest: Sha256,
) -> Result<()> {
    require(
        files
            .insert(name.to_owned(), (size, digest.finalize()))
            .is_none(),
        "duplicate build input",
    )
}

// Recompute snapshot::seal's v1 digest over the *materialized* tree. The
// operator excludes other writers. Pin before I/O, reject aliases and hidden
// extra inputs, and never rely on length alone for the original bytes.
impl Plan {
    fn verify_sources(&self, check: Check<'_>) -> Result<()> {
        let root = self.work.join("input");
        let mount = fd_mount_id(&pin_path(&self.work)?)?;
        let mut pending = vec![PathBuf::new()];
        let mut files = BTreeMap::new();
        let mut remaining = self.input_limit;
        while let Some(dir) = pending.pop() {
            check()?;
            let parent = pin_path(&root.join(&dir))?;
            require(
                parent.metadata()?.is_dir() && fd_mount_id(&parent)? == mount,
                "invalid build source directory",
            )?;
            let mut empty = true;
            for row in fs::read_dir(descriptor(&parent))? {
                check()?;
                empty = false;
                let path = dir.join(row?.file_name());
                let pin = pin_path(&root.join(&path))?;
                let before = pin.metadata()?;
                require(fd_mount_id(&pin)? == mount, "cross-mount build input")?;
                if before.is_dir() {
                    pending.push(path);
                } else {
                    let name = source_name(&path)?;
                    if self.saved_test() {
                        require(
                            matches!(name, "suite.wasm" | "target.wasm")
                                && before.uid() == uid()?
                                && before.mode() & 0o7777 == 0o400,
                            "unexpected or unsealed saved test input",
                        )?;
                    } else {
                        validate_entry(name)?;
                    }
                    require(
                        before.is_file() && before.nlink() == 1,
                        "unexpected build source type",
                    )?;
                    remaining = remaining
                        .checked_sub(before.len())
                        .ok_or_else(|| invalid("build input exceeds grant"))?;
                    let mut file = File::open(descriptor(&pin))?;
                    let mut bytes = before.len();
                    let mut digest = Sha256::new();
                    let mut data = [0; 8192];
                    while bytes != 0 {
                        check()?;
                        let n = file.read(&mut data)?;
                        require(n > 0 && n as u64 <= bytes, "source size changed")?;
                        bytes -= n as u64;
                        digest.update(&data[..n]);
                    }
                    let after = pin_path(&root.join(&path))?.metadata()?;
                    require(
                        id(&before) == id(&after)
                            && before.len() == after.len()
                            && before.ctime() == after.ctime()
                            && before.ctime_nsec() == after.ctime_nsec()
                            && after.nlink() == 1,
                        "source changed while hashing",
                    )?;
                    record_source(&mut files, name, before.len(), digest)?;
                }
                require(
                    files.len() + pending.len() <= self.files,
                    "too many build inputs",
                )?;
            }
            require(!empty, "unexpected empty input directory")?;
        }
        require(
            !self.saved_test() || files.len() == 2,
            "incomplete saved test pair",
        )?;
        let mut hash = Sha256::new_with_prefix(b"watt-source-snapshot-v1\0");
        hash.update((self.entry.len() as u64).to_le_bytes());
        hash.update(&self.entry);
        hash.update((files.len() as u64).to_le_bytes());
        for (name, (size, digest)) in files {
            hash.update((name.len() as u64).to_le_bytes());
            hash.update(name);
            hash.update(size.to_le_bytes());
            hash.update(digest);
        }
        require(
            format!("{:x}", hash.finalize()) == self.snapshot,
            "materialized source snapshot differs",
        )
    }
}

// Build gates receive a length-delimited plan before permission to run.
// A lost connection after even the last JSON byte is never permission.
pub(super) struct Control {
    deadline: Instant,
    cancelled: Arc<AtomicBool>,
}

impl Control {
    fn verify(&self, deadline: Instant, cancelled: &Arc<AtomicBool>) -> Result<()> {
        require(
            deadline == self.deadline && Arc::ptr_eq(&self.cancelled, cancelled),
            "gated build deadline or cancellation token replaced",
        )
    }
}

pub(super) struct Pending<'a> {
    pub(super) spec: &'a BuildCapture<'a>,
    cancelled: &'a Arc<AtomicBool>,
    plan: Plan,
}
impl Pending<'_> {
    pub(super) fn release(&self, active: &mut Active) -> Result<()> {
        self.recheck()?;
        active.control = Some(Control {
            deadline: self.spec.deadline,
            cancelled: Arc::clone(self.cancelled),
        });
        // Transmit the original remaining duration before GO. A partial
        // frame cannot release the worker. Cancellation remains authoritative
        // up to that final single-byte handoff.
        let remaining = self.spec.deadline.saturating_duration_since(Instant::now());
        let nanos =
            u64::try_from(remaining.as_nanos()).map_err(|_| invalid("build deadline too large"))?;
        active.channel.write_all(&nanos.to_le_bytes())?;
        self.spec.check(self.cancelled)?;
        active.channel.write_all(&[1])
    }
    pub(super) fn stage(&self, active: &mut Active) -> Result<()> {
        let check = || self.spec.check(self.cancelled);
        self.recheck()?;
        let bytes = self.plan.request(active.identity())?;
        let channel = active.channel();
        channel.set_nonblocking(true)?;
        for part in [
            &[BUILD_STAGE][..],
            &(bytes.len() as u32).to_le_bytes()[..],
            &bytes[..],
        ] {
            let mut rest = part;
            while !rest.is_empty() {
                let size = transfer(|| channel.write(rest), &check)?;
                require(size != 0, "gate closed during build preflight")?;
                rest = &rest[size..];
            }
        }
        expect_frame(channel, GATE_READY, &check)?;
        let ready = exact(channel, 32, &check)?;
        require(ready == seal(&bytes), "wrong gate readiness digest")?;
        self.recheck()
    }
    pub(super) fn recheck(&self) -> Result<()> {
        let check = || self.spec.check(self.cancelled);
        check()?;
        self.plan.check_start()?;
        self.plan.verify_sources(&check)?;
        check()
    }
}

impl Plan {
    fn request(&self, leaf: &LeafIdentity) -> Result<Vec<u8>> {
        require(
            leaf.plan == Some(self.digest()?),
            "different build plan for generation",
        )?;
        let bytes = serde_json::to_vec(&Request {
            leaf: leaf.clone(),
            plan: self.clone(),
        })?;
        require(
            bytes.len() as u64 <= CONTROL_OUTPUT,
            "build dispatch exceeds allowance",
        )?;
        Ok(bytes)
    }
}

impl Supervisor {
    /// Bind the whole plan before recording Running. The gate must return
    /// the digest of its verified request before the final authorization.
    pub fn start_build(
        &self,
        mut prepared: Prepared,
        gate: &Tool,
        spec: &BuildCapture<'_>,
        approval: &mut impl Authorization,
        cancelled: &Arc<AtomicBool>,
    ) -> Result<Active> {
        let check = || spec.check(cancelled);
        check()?;
        let plan = spec.plan()?;
        let pending = Pending {
            spec,
            cancelled,
            plan,
        };
        pending.recheck()?;
        spec.worker.check_with(check)?;
        prepared.plan = Some(pending.plan.digest()?);
        self.launch(prepared, gate, spec.work, approval, Some(&pending))
    }
}

// Keep cancellation distinguishable from a truncated receipt, a monitor
// failure or a gate diagnostic with the same text.
#[derive(Debug)]
struct CaptureCancelled;
impl std::fmt::Display for CaptureCancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("gated build cancelled")
    }
}
impl std::error::Error for CaptureCancelled {}

impl BuildCapture<'_> {
    pub(crate) fn check_cancelled(cancelled: &AtomicBool) -> Result<()> {
        if cancelled.load(Ordering::Acquire) {
            return Err(io::Error::new(io::ErrorKind::InvalidData, CaptureCancelled));
        }
        Ok(())
    }

    pub(crate) fn cancelled_capture(error: &io::Error) -> bool {
        error.get_ref().is_some_and(|e| e.is::<CaptureCancelled>())
    }

    fn check(&self, cancelled: &AtomicBool) -> Result<()> {
        Self::check_cancelled(cancelled)?;
        require(
            Instant::now() < self.deadline,
            "gated build deadline exceeded",
        )
    }
    fn plan(&self) -> Result<Plan> {
        Ok(Plan {
            compiler: self.worker.digest(),
            entry: self
                .entry
                .to_str()
                .ok_or_else(|| invalid("invalid build entry"))?
                .to_owned(),
            work: self.work.into(),
            profiles: self.profiles.into(),
            work_id: checked_private_root(self.work)?,
            profile_id: checked_private_root(self.profiles)?,
            output_limit: self.output_limit,
            snapshot: self.snapshot.into(),
            files: self.files,
            input_limit: self.input_limit,
            host_limits: self
                .host_limits
                .iter()
                .map(|(&k, &v)| (k.to_owned(), v))
                .collect(),
        })
    }
    pub fn plan_digest(&self) -> Result<[u8; 32]> {
        self.plan()?.digest()
    }
    pub(super) fn verify_recovery(&self, expected: [u8; 32], check: Check<'_>) -> Result<()> {
        let plan = self.plan()?;
        require(plan.digest()? == expected, "recovered build plan differs")?;
        plan.check()?;
        plan.verify_sources(check)?;
        self.worker.check_with(check)
    }
    /// Receive only the result for the exact authorized plan. There is no
    /// dispatch path here. Keep the Active handle for retirement on error.
    pub fn capture(&self, active: &mut Active, cancelled: &Arc<AtomicBool>) -> Result<Captured> {
        self.capture_monitored(active, cancelled, || Ok(()))
    }

    /// Monitor the live gate while awaiting the receipt and verifying its
    /// contents. A failed sample returns no capture. The caller must retire
    /// the exact active generation even when this operation fails.
    pub fn capture_monitored(
        &self,
        active: &mut Active,
        cancelled: &Arc<AtomicBool>,
        observe: impl FnMut() -> Result<()>,
    ) -> Result<Captured> {
        use std::cell::{Cell, RefCell};
        active
            .control
            .as_ref()
            .ok_or_else(|| invalid("missing gated build control"))?
            .verify(self.deadline, cancelled)?;
        // Nonblocking receive polls every 5 ms. Throttle expensive tree
        // walks independently of the much more frequent control checks.
        let observe = RefCell::new(observe);
        let next = Cell::new(Instant::now());
        let check = || {
            self.check(cancelled)?;
            if Instant::now() >= next.get() {
                observe.borrow_mut()()?;
                next.set(Instant::now() + Duration::from_millis(50));
                self.check(cancelled)?;
            }
            Ok(())
        };
        check()?;
        let plan = self.plan()?;
        let bytes = plan.request(active.identity())?;
        let expected = Request {
            leaf: active.identity().clone(),
            plan,
        };
        let output = receive(active.channel(), &bytes, &expected, &check)?;
        self.worker.check_with(check)?;
        expected.plan.check()?;
        expected.plan.verify_sources(&check)?;
        self.check(cancelled)?;
        observe.into_inner()()?;
        self.check(cancelled)?;
        Ok(output)
    }
}
fn append(buffer: &mut Vec<u8>, bytes: &[u8], remaining: &mut u64) -> Result<()> {
    *remaining = remaining
        .checked_sub(bytes.len() as u64)
        .ok_or_else(|| invalid("build exceeded output grant"))?;
    buffer.extend_from_slice(bytes);
    Ok(())
}
fn drain(pipe: &mut dyn Read, bytes: &mut Vec<u8>, remaining: &mut u64) -> Result<bool> {
    let mut buffer = [0; 8192];
    match pipe_read(pipe.read(&mut buffer))? {
        Some(0) => Ok(true),
        Some(n) => {
            append(bytes, &buffer[..n], remaining)?;
            Ok(false)
        }
        None => Ok(false),
    }
}

/// A receipt requires the actual wait and independent EOF on each pipe.
/// A direct child exit alone does not close inherited descriptors.
fn collect(
    child: &mut Child,
    remaining: &mut u64,
    check: Check<'_>,
) -> Result<(i32, Vec<u8>, Vec<u8>)> {
    let mut out = take_pipe(&mut child.stdout, "missing gated stdout")?;
    let mut err = take_pipe(&mut child.stderr, "missing gated stderr")?;
    use rustix::fs::{fcntl_getfl, fcntl_setfl, OFlags};
    fcntl_setfl(&out, fcntl_getfl(&out)? | OFlags::NONBLOCK)?;
    fcntl_setfl(&err, fcntl_getfl(&err)? | OFlags::NONBLOCK)?;
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let (mut out_closed, mut err_closed) = (false, false);
    let mut status = None;
    loop {
        check()?;
        let before = *remaining;
        if !out_closed {
            out_closed = drain(&mut out, &mut stdout, remaining)?;
        }
        if !err_closed {
            err_closed = drain(&mut err, &mut stderr, remaining)?;
        }
        if status.is_none() {
            status = child.try_wait()?;
        }
        if let Some(exit) = status {
            if out_closed && err_closed {
                let code = exit
                    .code()
                    .ok_or_else(|| invalid("gated build exited by signal"))?;
                return Ok((code, stdout, stderr));
            }
        }
        if *remaining == before {
            std::thread::sleep(PAUSE);
        }
    }
}

fn check_worker_leaf(identity: &LeafIdentity) -> Result<File> {
    let leaf = pin_path(&identity.cgroup)?;
    require(
        id(&leaf.metadata()?) == (identity.device, identity.inode)
            && fd_mount_id(&leaf)? == identity.gate_mount,
        "worker cgroup changed before build",
    )?;
    Ok(leaf)
}

fn check_worker_path(worker: &Tool) -> Result<()> {
    require(
        id(&pin_path(&worker.path)?.metadata()?) == id(&worker.pin.metadata()?),
        "changed build executable",
    )
}

fn prepare_worker(request: &Request, worker: &Tool, check: Check<'_>) -> Result<Command> {
    let plan = &request.plan;
    require(
        worker.digest() == plan.compiler
            && request.leaf.main_pid == std::process::id()
            && std::env::var("INVOCATION_ID").ok().as_ref() == Some(&request.leaf.invocation)
            && std::env::var("WATT_GENERATION_UNIT").ok().as_ref() == Some(&request.leaf.unit)
            && std::env::current_dir()? == plan.work,
        "build gate identity differs",
    )?;
    let _leaf = check_worker_leaf(&request.leaf)?;
    verify_membership(&request.leaf)?;
    let command = worker_command(plan, worker);
    plan.check_start()?;
    check()?;
    worker.check_with(check)?;
    plan.verify_sources(check)?;
    check_worker_path(worker)?;
    check()?;
    Ok(command)
}

fn worker_command(plan: &Plan, worker: &Tool) -> Command {
    let mut command = Command::new(worker.path());
    command
        .current_dir(plan.work.join("input"))
        .env_clear()
        .env("RAYON_NUM_THREADS", "1")
        .env("TMPDIR", &plan.work)
        .env("LLVM_PROFILE_FILE", plan.profiles.join("worker-%p.profraw"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if plan.saved_test() {
        command.args([
            "test",
            "./suite.wasm",
            "--target",
            "./target.wasm",
            "--no-cache",
        ]);
    } else {
        command.arg("build").arg(format!("./{}", plan.entry)).args([
            "--root",
            ".",
            "--no-cache",
            "-o",
            "../result.wasm",
        ]);
    }
    for (name, value) in &plan.host_limits {
        command.env(name, value.to_string());
    }
    command
}

fn run(
    mut command: Command,
    request: &Request,
    worker: &Tool,
    check: Check<'_>,
) -> Result<Captured> {
    let plan = &request.plan;
    check()?;
    let mut child = command
        .spawn()
        .map_err(|e| io::Error::new(e.kind(), format!("worker spawn failed: {e}")))?;
    let child_pid = child.id();
    let mut remaining = plan.output_limit;
    let (exit_code, stdout, stderr) = collect(&mut child, &mut remaining, check)
        .inspect_err(|_| reap_helper(&mut child, Duration::from_secs(1)))?;
    plan.check()?;
    let module = if exit_code == 0 && !plan.saved_test() {
        let path = plan.work.join("result.wasm");
        let pin = pin_path(&path)?;
        let meta = pin.metadata()?;
        require(
            meta.is_file()
                && meta.nlink() == 1
                && meta.uid() == uid()?
                && meta.len() >= 8
                && meta.len() <= remaining
                && fd_mount_id(&pin)? == fd_mount_id(&pin_path(&plan.work)?)?,
            "invalid gated build result",
        )?;
        let mut file = File::open(descriptor(&pin))?;
        let mut bytes = Vec::new();
        let mut chunk = [0; 8192];
        loop {
            check()?;
            let n = file.read(&mut chunk)?;
            if n == 0 {
                break;
            }
            append(&mut bytes, &chunk[..n], &mut remaining)?;
        }
        require(
            bytes.len() as u64 == meta.len() && id(&pin_path(&path)?.metadata()?) == id(&meta),
            "gated module changed during capture",
        )?;
        Some(bytes)
    } else {
        plan.check_start()?;
        None
    };
    worker.check_with(check)?;
    plan.verify_sources(check)?;
    Ok(Captured {
        identity: request.leaf.clone(),
        child_pid,
        exit_code,
        stdout,
        stderr,
        module,
    })
}

fn bound_request(bytes: &[u8], digest: [u8; 32]) -> Result<Request> {
    let request: Request = serde_json::from_slice(bytes)?;
    require(
        serde_json::to_vec(&request)? == bytes
            && request.leaf.plan == Some(request.plan.digest()?)
            && request.plan.compiler == digest
            && request.plan.work == std::env::current_dir()?,
        "unbound build dispatch",
    )?;
    Ok(request)
}

fn read_plan(channel: &mut UnixStream) -> Result<Vec<u8>> {
    let mut tag = [0; 1];
    channel.read_exact(&mut tag)?;
    require(tag == [BUILD_STAGE], "missing build plan")?;
    let mut len = [0; 4];
    channel.read_exact(&mut len)?;
    let size = u32::from_le_bytes(len);
    require(
        u64::from(size) <= CONTROL_OUTPUT,
        "excessive build dispatch",
    )?;
    let mut bytes = vec![0; size as usize];
    channel.read_exact(&mut bytes)?;

    Ok(bytes)
}

// Instant has no cross-process representation. The gate starts its
// local clock *before* announcing readiness. The controller measures the
// remaining duration only *after* observing it. This can shorten the
// allowed interval by handshake latency but can never extend the grant.
fn wait_for_release(
    channel: &mut UnixStream,
    ready: Instant,
    outer: Instant,
    dispatched: &mut bool,
) -> Result<Instant> {
    let mut duration = [0; 8];
    channel.read_exact(&mut duration)?;
    wait_for_go(channel)?;
    // Even an expired affirmative frame needs an identifiable live gate
    // for retirement, though it must not start a child.
    *dispatched = true;
    let granted = Duration::from_nanos(u64::from_le_bytes(duration));
    let end = deadline_from(ready, granted, "gate deadline overflow")?.min(outer);
    require(Instant::now() < end, "build deadline expired before spawn")?;
    Ok(end)
}

// Only the self-gate can run a coverage image as its own compiler. The
// operator's profile path fixes the private case root independently of
// the request. The job profile directory must still stay empty.
#[cfg(any(test, watt_selfgate_proof))]
fn check_coverage_image(worker: &Tool) -> Result<()> {
    require(
        id(&worker.pin.metadata()?) == id(&fs::metadata("/proc/self/exe")?),
        "gate coverage worker differs from running image",
    )
}

#[cfg(any(test, watt_selfgate_proof))]
fn check_coverage_layout(
    plan: &Plan,
    base: &Path,
    has_parent: bool,
    actual: Option<&OsStr>,
    pattern: &str,
) -> Result<()> {
    require(
        has_parent
            && !base.as_os_str().as_encoded_bytes().contains(&b'%')
            && plan.work == base.join("gate-work")
            && plan.profiles == base.join("gate-profiles")
            && actual == Some(base.join("raw").join(pattern).as_os_str()),
        "unexpected gate coverage layout",
    )
}

#[cfg(any(test, watt_selfgate_proof))]
fn check_coverage_dirs(plan: &Plan, base: &Path, root: &Root, mount: u64) -> Result<()> {
    let mut identities = std::collections::BTreeSet::from([plan.work_id, plan.profile_id]);
    for dir in [base, base.join("raw").as_path(), root.path.as_path()] {
        require(
            identities.insert(checked_private_root(dir)?) && fd_mount_id(&pin_path(dir)?)? == mount,
            "gate coverage root overlaps or crosses mounts",
        )?;
    }
    Ok(())
}

#[cfg(watt_selfgate_proof)]
fn coverage_command(worker: &Tool, plan: &Plan, mut command: Command) -> Result<(Command, Root)> {
    check_coverage_image(worker)?;
    let mut base = plan.work.clone();
    let has_parent = base.pop();
    let path = base.join("worker-raw");
    let pattern = "%m-%p.profraw";
    let profile = std::env::var_os("LLVM_PROFILE_FILE");
    check_coverage_layout(plan, &base, has_parent, profile.as_deref(), pattern)?;
    let mount = fd_mount_id(&pin_path(&plan.work)?)?;
    let pin = pin_path(&path)?;
    let root = Root {
        identity: id(&pin.metadata()?),
        pin,
        path,
    };
    check_coverage_dirs(plan, &base, &root, mount)?;
    check_coverage_root(&root, true)?;
    command.env("LLVM_PROFILE_FILE", root.path.join(pattern));
    Ok((command, root))
}

#[cfg(any(test, watt_selfgate_proof))]
fn check_coverage_root(root: &Root, fresh: bool) -> Result<()> {
    require(
        checked_private_root(&root.path)? == root.identity
            && fd_mount_id(&pin_path(&root.path)?)? == fd_mount_id(&root.pin)?,
        "gate coverage directory changed",
    )?;
    require(
        !fresh || fs::read_dir(descriptor(&root.pin))?.next().is_none(),
        "unexpected gate coverage producer",
    )
}

/// Called only by the separately pinned cooperative gate binary. The
/// operator supplies the independently provisioned compiler and digest.
/// The protocol never contains an executable path. The manager's finite
/// service runtime is the outer bound, including controller loss.
pub fn serve_build(compiler: &Path, digest: [u8; 32], timeout: Duration) -> Result<()> {
    let end = deadline(timeout)?;
    let mut channel = connect_gate(timeout)?;
    let check = || require(Instant::now() < end, "build gate deadline exceeded");
    let mut stage = "read plan";
    let mut dispatched = false;
    let result = (|| -> Result<()> {
        let bytes = read_plan(&mut channel)?;
        stage = "validate plan";
        let request = bound_request(&bytes, digest)?;
        request.plan.check_start()?;
        check()?;
        stage = "verify pinned compiler";
        let worker = Tool::open(compiler, digest)?;
        stage = "verify worker and materialized sources";
        let command = prepare_worker(&request, &worker, &check)?;
        #[cfg(watt_selfgate_proof)]
        let (command, coverage) = coverage_command(&worker, &request.plan, command)?;
        stage = "wait for authorization";
        let ready = Instant::now();
        channel.write_all(&[GATE_READY])?;
        channel.write_all(&seal(&bytes))?;
        let cutoff = wait_for_release(&mut channel, ready, end, &mut dispatched)?;
        stage = "capture worker";
        let check = || {
            require(
                Instant::now() < cutoff,
                "build gate worker deadline exceeded",
            )
        };
        #[cfg(watt_selfgate_proof)]
        check_coverage_root(&coverage, true)?;
        let captured = run(command, &request, &worker, &check)?;
        #[cfg(watt_selfgate_proof)]
        check_coverage_root(&coverage, false)?;
        stage = "send receipt";
        check()?;
        send(&mut channel, &bytes, captured)
    })();
    if let Err(error) = &result {
        let _ = fail_gate(&mut channel, stage, error);
        let _ = channel.shutdown(Shutdown::Write);
    }
    // Preserve the original live MainPID even on capture failure. Only
    // the external manager can retire the entire generation.
    if dispatched {
        std::thread::sleep(end.saturating_duration_since(Instant::now()));
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    fn request() -> Request {
        Request {
            leaf: LeafIdentity {
                binding: JobBinding {
                    generation: 1,
                    ticket: [2; 32],
                    submission: [3; 32],
                },
                invocation: "1".repeat(32),
                unit: "fixture.service".into(),
                cgroup: "/fixture".into(),
                device: 1,
                inode: 2,
                mount: 3,
                gate_mount: 3,
                main_pid: 4,
                plan: None,
            },
            plan: Plan {
                files: 2,
                input_limit: 128,
                snapshot: String::new(),
                compiler: [5; 32],
                work: "/work".into(),
                profiles: "/profiles".into(),
                entry: "main.watt".into(),
                work_id: (1, 1),
                profile_id: (1, 2),
                output_limit: 16,
                host_limits: BTreeMap::new(),
            },
        }
    }

    fn envelope(plan: &Request, status: i32) -> Result<Vec<u8>> {
        let (mut client, mut worker) = UnixStream::pair()?;
        send(
            &mut worker,
            &serde_json::to_vec(plan)?,
            Captured {
                identity: plan.leaf.clone(),
                child_pid: 9,
                exit_code: status,
                stdout: b"out".to_vec(),
                stderr: b"err".to_vec(),
                module: (status == 0).then(|| b"\0asm\x01\0\0\0".to_vec()),
            },
        )
        .expect("send fixture receipt");
        let mut bytes = Vec::new();
        client.read_to_end(&mut bytes)?;
        Ok(bytes)
    }

    fn parse(plan: &Request, bytes: &[u8]) -> Result<Captured> {
        let (mut client, mut worker) = UnixStream::pair()?;
        worker.write_all(bytes)?;
        worker.shutdown(Shutdown::Write)?;
        receive(&mut client, &serde_json::to_vec(plan)?, plan, &|| Ok(()))
    }

    #[test]
    fn exact_result_refuses_cross_generation_truncation_corruption_and_trailing_data() -> Result<()>
    {
        let mut plan = request();
        let data = envelope(&plan, 0)?;
        let result = parse(&plan, &data)?;
        assert_eq!(result.identity(), &plan.leaf);
        assert_eq!(result.child_pid, 9);
        assert_eq!(result.stdout, b"out");
        assert_eq!(result.stderr, b"err");
        assert_eq!(result.module.unwrap(), b"\0asm\x01\0\0\0");
        // EOF after GO is never a Captured value eligible for publication,
        // even when only the last byte of a valid module is missing.
        for cut in [0, 1, 4, 5, data.len() - 1] {
            let error = parse(&plan, &data[..cut])
                .err()
                .expect("partial receipt accepted");
            assert_eq!(error.kind(), io::ErrorKind::InvalidData, "cut {cut}");
            assert_eq!(error.to_string(), "truncated build receipt", "cut {cut}");
        }
        assert!(parse(&plan, &[0xff; 4]).is_err());
        // Refuse the length prefix before trying to consume missing bytes.
        let mut oversized = vec![GATE_RESULT];
        oversized.extend_from_slice(&(CONTROL_OUTPUT as u32 + 1).to_le_bytes());
        assert_eq!(
            parse(&plan, &oversized).err().unwrap().to_string(),
            "build receipt header exceeds allowance"
        );
        for short in [&[GATE_ERROR][..], &[GATE_ERROR, 1][..]] {
            assert_eq!(
                parse(&plan, short).err().unwrap().to_string(),
                "truncated build receipt"
            );
        }
        let mut diagnostic = vec![GATE_ERROR];
        diagnostic.extend_from_slice(&(ERROR_BYTES as u16 + 1).to_le_bytes());
        assert_eq!(
            parse(&plan, &diagnostic).err().unwrap().to_string(),
            "gate diagnostic exceeds limit"
        );
        // Same fields and stream bytes, with legal JSON whitespace.
        let mut padded = data.clone();
        let length = u32::from_le_bytes(data[1..5].try_into().unwrap());
        padded[1..5].copy_from_slice(&(length + 1).to_le_bytes());
        padded.insert(5, b' ');
        assert_eq!(
            parse(&plan, &padded).err().unwrap().to_string(),
            "noncanonical build receipt"
        );
        let mut corrupt = data.clone();
        *corrupt.last_mut().unwrap() ^= 1;
        assert!(parse(&plan, &corrupt).is_err());
        let mut trailing = data.clone();
        trailing.push(0);
        assert!(parse(&plan, &trailing).is_err());
        plan.leaf.binding.ticket[0] ^= 1;
        assert!(parse(&plan, &data).is_err());
        Ok(())
    }

    #[test]
    fn gate_cannot_report_itself_as_the_build_child() -> Result<()> {
        let mut plan = request();
        for status in [0, 2] {
            plan.leaf.main_pid = 4;
            assert_eq!(parse(&plan, &envelope(&plan, status)?)?.child_pid, 9);
            plan.leaf.main_pid = 9;
            assert!(parse(&plan, &envelope(&plan, status)?).is_err());
        }
        Ok(())
    }

    #[test]
    fn failed_build_has_no_module_and_aggregate_output_includes_both_pipes() -> Result<()> {
        let mut plan = request();
        let failure = parse(&plan, &envelope(&plan, 2)?)?;
        assert_eq!(failure.exit_code, 2);
        assert!(failure.module.is_none());
        plan.plan.output_limit = 6;
        assert!(parse(&plan, &envelope(&plan, 2)?).is_ok());
        assert!(parse(&plan, &envelope(&plan, 0)?).is_err());
        plan.plan.output_limit = 5;
        assert!(parse(&plan, &envelope(&plan, 2)?).is_err());
        assert!(parse(&plan, &envelope(&plan, -1)?).is_err());
        Ok(())
    }

    #[test]
    fn saved_test_receipt_requires_a_report_on_success_and_never_a_module() {
        let mut job = request();
        job.plan.entry = "suite.wasm".into();
        job.plan.output_limit = 6;
        let receipt = |status, stdout: &[u8]| {
            let (mut client, mut worker) = UnixStream::pair().unwrap();
            send(
                &mut worker,
                &serde_json::to_vec(&job).unwrap(),
                Captured {
                    identity: job.leaf.clone(),
                    child_pid: 9,
                    exit_code: status,
                    stdout: stdout.to_vec(),
                    stderr: b"err".to_vec(),
                    module: None,
                },
            )
            .expect("send test receipt");
            let mut bytes = Vec::new();
            client.read_to_end(&mut bytes).unwrap();
            parse(&job, &bytes)
        };
        let passed = receipt(0, b"out").expect("both streams fit the exact grant");
        assert_eq!(passed.stdout, b"out");
        assert_eq!(passed.stderr, b"err");
        assert!(passed.module.is_none());
        assert_eq!(receipt(2, b"").unwrap().exit_code, 2);
        assert!(receipt(0, b"").is_err());
        assert!(receipt(0, b"more").is_err());
        job.plan.output_limit = 16;
        let module = envelope(&job, 0).unwrap();
        assert_eq!(
            parse(&job, &module).err().unwrap().to_string(),
            "wrong request, exit or result in build receipt"
        );
    }

    #[test]
    fn build_protocol_denies_binary_input_path_escape_or_non_numeric_environment() {
        for name in [
            "main.wasm",
            "../other.watt",
            "/root.wat",
            "sub/./file.watt",
            "a//b.wat",
            "x\0.watt",
        ] {
            assert!(validate_entry(name).is_err(), "{name}");
        }
        validate_entry("-leading space/main.watt").unwrap();
        for (key, n) in [
            ("WATT_MEMORY_BYTES", 0),
            ("LD_PRELOAD", 1),
            ("WATT_BUILD_SOCKET", 1),
        ] {
            let mut plan = request();
            plan.plan.host_limits.insert(key.into(), n);
            assert!(plan
                .plan
                .check()
                .unwrap_err()
                .to_string()
                .contains("host allowance"));
        }
    }
    #[test]
    fn gate_rejects_complete_plan_followed_by_disconnect_and_bounds_errors() -> Result<()> {
        for permission in [None, Some(0), Some(1)] {
            let (mut client, mut worker) = UnixStream::pair()?;
            let payload = serde_json::to_vec(&request())?;
            client.write_all(&[BUILD_STAGE])?;
            client.write_all(&(payload.len() as u32).to_le_bytes())?;
            client.write_all(&payload)?;
            if let Some(byte) = permission {
                client.write_all(&1_000_000_000u64.to_le_bytes())?;
                client.write_all(&[byte])?;
            }
            client.shutdown(Shutdown::Write)?;
            assert_eq!(read_plan(&mut worker)?, payload);
            let ready = Instant::now();
            assert_eq!(
                wait_for_release(
                    &mut worker,
                    ready,
                    ready + Duration::from_secs(3),
                    &mut false
                )
                .is_ok(),
                permission == Some(1)
            );
        }
        let (mut client, mut worker) = UnixStream::pair()?;
        fail_gate(&mut worker, "verify compiler", &invalid(&"x".repeat(8192)))?;
        let error = expect_frame(&mut client, GATE_READY, &|| Ok(()))
            .unwrap_err()
            .to_string();
        assert_eq!(error.len(), ERROR_BYTES);
        assert!(error.starts_with("gated build verify compiler:"));
        Ok(())
    }

    #[test]
    fn short_plan_frames_report_eof_without_readiness_or_products() -> Result<()> {
        let (mut client, mut gate) = UnixStream::pair()?;
        client.write_all(&[BUILD_STAGE])?;
        client.write_all(&(CONTROL_OUTPUT as u32 + 1).to_le_bytes())?;
        client.shutdown(Shutdown::Write)?;
        assert_eq!(
            read_plan(&mut gate).unwrap_err().to_string(),
            "excessive build dispatch"
        );
        let mut oversized = request();
        oversized.leaf.plan = Some(oversized.plan.digest()?);
        oversized.leaf.unit = "x".repeat(CONTROL_OUTPUT as usize);
        assert_eq!(
            oversized
                .plan
                .request(&oversized.leaf)
                .unwrap_err()
                .to_string(),
            "build dispatch exceeds allowance"
        );
        let payload = serde_json::to_vec(&request())?;
        let mut data = vec![BUILD_STAGE];
        data.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        data.extend_from_slice(&payload);
        // No tag, no length, partial length, no payload, final byte missing.
        for n in [0, 1, 4, 5, data.len() - 1] {
            let (mut client, mut gate) = UnixStream::pair()?;
            client.write_all(&data[..n])?;
            client.shutdown(Shutdown::Write)?;
            let refusal = read_plan(&mut gate).unwrap_err();
            assert_eq!(refusal.kind(), io::ErrorKind::UnexpectedEof, "prefix {n}");
            fail_gate(&mut gate, "read plan", &refusal)?;
            gate.shutdown(Shutdown::Write)?;
            let error = expect_frame(&mut client, GATE_READY, &|| Ok(())).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            assert_eq!(
                error.to_string(),
                format!("gated build read plan: {refusal}")
            );
            assert_eq!(
                client.read(&mut [0])?,
                0,
                "unexpected data after refusal at {n}"
            );
        }
        Ok(())
    }

    #[test]
    fn changing_source_by_one_byte_or_cancelling_after_readiness_withholds_go() -> Result<()> {
        use super::super::tests::Scratch;
        use std::os::unix::fs::DirBuilderExt;
        struct Change<'a> {
            path: &'a Path,
            action: &'static str,
            cancelled: &'a Arc<AtomicBool>,
            recorded: Option<[u8; 32]>,
        }
        impl Authorization for Change<'_> {
            fn record_running(&mut self, prepared: &Prepared) -> Result<()> {
                assert!(self.recorded.is_none(), "dispatch tried to prepare twice");
                self.recorded = Some(prepared.plan().expect("prepared build plan"));
                Ok(())
            }
            fn bind_leaf(&mut self, leaf: &LeafIdentity) -> Result<()> {
                assert_eq!(self.recorded, leaf.plan);
                Ok(())
            }
            fn authorize_dispatch(&mut self, _: &LeafIdentity) -> Result<()> {
                match self.action {
                    "change" => fs::write(self.path, b"(module (func (result i32) i32.const 43))")?,
                    "cancel" => self.cancelled.store(true, Ordering::Release),
                    _ => {}
                }
                Ok(())
            }
        }
        let scratch = Scratch::new()?;
        let worker = scratch.tool("compiler", "exit 1")?;
        let work = scratch.0.join("work");
        let profiles = scratch.0.join("profiles");
        let input = work.join("input");
        for path in [&work, &input, &profiles] {
            fs::DirBuilder::new().mode(0o700).create(path)?;
        }
        let path = input.join("main.watt");
        let spec = BuildCapture {
            worker: &worker,
            entry: Path::new("main.watt"),
            work: &work,
            profiles: &profiles,
            files: 1,
            input_limit: 128,
            output_limit: 65536,
            deadline: Instant::now() + Duration::from_secs(5),
            host_limits: &BTreeMap::new(),
            snapshot: "de23b286350d13e97f85783f197120c51e12901b1ddd6f2f927e126f69406794",
        };
        for action in ["change", "cancel", "overflow", "accept"] {
            // Linux Instant can represent dates beyond the u64-nanosecond
            // wire horizon. No duration or GO may leak on conversion failure.
            let spec = BuildCapture {
                deadline: if action == "overflow" {
                    deadline(Duration::from_secs(u64::MAX / 1_000_000_000 + 86_400))?
                } else {
                    spec.deadline
                },
                ..spec
            };
            fs::write(&path, b"(module (func (result i32) i32.const 42))")?;
            let cancelled = Arc::new(AtomicBool::new(false));
            let pending = Pending {
                spec: &spec,
                cancelled: &cancelled,
                plan: spec.plan()?,
            };
            let mut identity = request().leaf;
            identity.plan = Some(pending.plan.digest()?);
            let bytes = pending.plan.request(&identity)?;
            let (channel, mut gate) = UnixStream::pair()?;
            gate.write_all(&[GATE_READY])?;
            gate.write_all(&seal(&bytes))?;
            let mut prepared = super::super::tests::prepared();
            prepared.plan = identity.plan;
            let active = Active {
                prepared,
                identity,
                pin: pin_path(&work)?,
                channel,
                control: None,
            };
            let mut approval = Change {
                path: &path,
                action,
                cancelled: &cancelled,
                recorded: None,
            };
            approval.record_running(&active.prepared)?;
            let outcome = dispatch(active, &mut approval, &mut |_| Ok(()), Some(&pending));
            assert_eq!(outcome.is_ok(), action == "accept");
            if action == "overflow" {
                assert_eq!(
                    outcome.as_ref().err().unwrap().to_string(),
                    "build deadline too large"
                );
            }
            drop(outcome);
            assert_eq!(read_plan(&mut gate)?, bytes);
            if action == "overflow" {
                assert_eq!(gate.read(&mut [0])?, 0);
            }
            assert_eq!(
                wait_for_release(&mut gate, Instant::now(), spec.deadline, &mut false).is_ok(),
                action == "accept"
            );
        }
        Ok(())
    }

    #[test]
    fn durable_plan_changes_with_worker_source_root_entry_and_limits() -> Result<()> {
        let mut fixture = request();
        let initial = fixture.plan.digest()?;
        fixture.leaf.plan = Some(initial);
        fixture.plan.request(&fixture.leaf)?;
        for field in 0..7 {
            let mut changed = fixture.plan.clone();
            match field {
                0 => changed.compiler[0] ^= 1,
                1 => changed.entry = "extra.watt".into(),
                2 => changed.work_id.0 += 1,
                3 => changed.output_limit += 1,
                4 => changed.snapshot = "changed".into(),
                5 => {
                    changed
                        .host_limits
                        .insert("WATT_MEMORY_BYTES".into(), 65536);
                }
                _ => changed.input_limit += 1,
            }
            assert!(changed.request(&fixture.leaf).is_err());
        }
        Ok(())
    }

    #[test]
    fn original_cancellation_and_deadline_survive_the_gate_handoff() -> Result<()> {
        let token = Arc::new(AtomicBool::new(false));
        let end = Instant::now() + Duration::from_secs(30);
        let control = Control {
            deadline: end,
            cancelled: token.clone(),
        };
        control.verify(end, &token.clone())?;
        assert!(control
            .verify(end + Duration::from_secs(1), &token)
            .is_err());
        assert!(control
            .verify(end, &Arc::new(AtomicBool::new(false)))
            .is_err());
        for nanos in [None, Some(0u64), Some(1_000_000_000)] {
            let (mut client, mut worker) = UnixStream::pair()?;
            client.write_all(&nanos.unwrap_or_default().to_le_bytes())?;
            if nanos.is_some() {
                client.write_all(&[1])?;
            }
            client.shutdown(Shutdown::Write)?;
            let ready = Instant::now();
            let mut dispatched = false;
            let result = wait_for_release(&mut worker, ready, end, &mut dispatched);
            assert_eq!(dispatched, nanos.is_some());
            if nanos == Some(1_000_000_000) {
                assert_eq!(result?, ready + Duration::from_secs(1));
            } else {
                assert!(result.is_err());
            }
        }
        Ok(())
    }

    fn private(parent: &Path, name: &str) -> Result<PathBuf> {
        use std::os::unix::fs::DirBuilderExt;
        let path = parent.join(name);
        fs::DirBuilder::new().mode(0o700).create(&path)?;
        Ok(path)
    }

    #[test]
    fn saved_test_gate_binds_the_exact_sealed_pair_and_fixed_command() {
        use crate::build_jobs::snapshot::{SavedPair, SUITE, TARGET};
        use std::os::unix::fs::PermissionsExt;

        let scratch = super::super::tests::Scratch::new().unwrap();
        let mut job = request();
        let plan = &mut job.plan;
        plan.work = private(&scratch.0, "work").unwrap();
        plan.profiles = private(&scratch.0, "profiles").unwrap();
        plan.work_id = checked_private_root(&plan.work).unwrap();
        plan.profile_id = checked_private_root(&plan.profiles).unwrap();
        let originals = private(&scratch.0, "originals").unwrap();
        let input = private(&plan.work, "input").unwrap();
        let suite = wat::parse_str(
            r#"(module (import "target" "probe" (func (result i32)))
                (func (export "test_probe") (result i32) call 0))"#,
        )
        .unwrap();
        let target =
            wat::parse_str(r#"(module (func (export "probe") (result i32) i32.const 1))"#).unwrap();
        let pins = [(SUITE, &suite), (TARGET, &target)].map(|(name, bytes)| {
            for root in [&originals, &input] {
                let path = root.join(name);
                fs::write(&path, bytes).unwrap();
                fs::set_permissions(path, fs::Permissions::from_mode(0o400)).unwrap();
            }
            format!("{:x}", Sha256::digest(bytes))
        });
        plan.input_limit = (suite.len() + target.len()) as u64;
        let pair = SavedPair::open(&originals, pins, plan.input_limit).unwrap();
        plan.snapshot = pair.capture().unwrap().digest;
        for invalid in [
            TARGET,
            "./suite.wasm",
            "nested/suite.wasm",
            "arbitrary.wasm",
        ] {
            plan.entry = invalid.into();
            assert!(plan.check_start().is_err());
        }
        plan.entry = SUITE.into();
        let build_domain = Sha256::new_with_prefix(b"watt-gated-build-plan-v1\0")
            .chain_update(serde_json::to_vec(plan).unwrap())
            .finalize();
        assert_ne!(plan.digest().unwrap(), <[u8; 32]>::from(build_domain));
        plan.check_start().unwrap();
        plan.verify_sources(&|| Ok(())).unwrap();
        plan.files = 1;
        assert!(plan.verify_sources(&|| Ok(())).is_err());
        plan.files = 3;
        let unexpected = input.join("extra.watt");
        fs::write(&unexpected, b"(module)").unwrap();
        assert!(plan.verify_sources(&|| Ok(())).is_err());
        fs::remove_file(unexpected).unwrap();
        plan.entry = "main.watt".into();
        assert!(plan.verify_sources(&|| Ok(())).is_err());
        plan.entry = SUITE.into();
        let path = input.join(TARGET);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(plan.verify_sources(&|| Ok(())).is_err());
        let mut changed = target.clone();
        changed[0] ^= 1;
        fs::write(&path, changed).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
        assert_eq!(
            plan.verify_sources(&|| Ok(())).unwrap_err().to_string(),
            "materialized source snapshot differs"
        );
        fs::remove_file(&path).unwrap();
        assert_eq!(
            plan.verify_sources(&|| Ok(())).unwrap_err().to_string(),
            "incomplete saved test pair"
        );
        fs::write(&path, target).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
        plan.verify_sources(&|| Ok(())).unwrap();

        // Exercise the post-GO collector only. Actual suite execution and
        // report authentication belong to the controller integration test.
        let worker = scratch.tool("worker", "printf 'out'").unwrap();
        plan.compiler = worker.digest();
        let command = worker_command(plan, &worker);
        assert_eq!(command.get_current_dir(), Some(input.as_path()));
        assert!(command.get_args().eq([
            "test",
            "./suite.wasm",
            "--target",
            "./target.wasm",
            "--no-cache"
        ]
        .map(OsStr::new)));
        let end = deadline(Duration::from_secs(5)).unwrap();
        let check = || require(Instant::now() < end, "fixture deadline exceeded");
        let output = run(command, &job, &worker, &check).unwrap();
        assert_eq!(output.exit_code, 0);
        assert_eq!(output.stdout, b"out");
        assert!(output.module.is_none());
        let writer = scratch
            .tool("writer", "printf 'extra' > ../result.wasm")
            .unwrap();
        job.plan.compiler = writer.digest();
        let command = worker_command(&job.plan, &writer);
        assert_eq!(
            run(command, &job, &writer, &check)
                .err()
                .unwrap()
                .to_string(),
            "unexpected previous build result"
        );
    }

    #[test]
    fn materialized_build_requires_the_exact_nested_tree_and_pinned_roots() -> Result<()> {
        let scratch = super::super::tests::Scratch::new()?;
        let mut plan = request().plan;
        plan.work = private(&scratch.0, "work")?;
        plan.profiles = private(&scratch.0, "profiles")?;
        plan.work_id = checked_private_root(&plan.work)?;
        plan.profile_id = checked_private_root(&plan.profiles)?;
        plan.host_limits.insert("WATT_MEMORY_BYTES".into(), 65536);
        let input = private(&plan.work, "input")?;
        let nested = private(&input, "nested")?;
        let source = nested.join("main.watt");
        plan.entry = "nested/main.watt".into();
        fs::create_dir(&source)?;
        assert_eq!(
            plan.check().unwrap_err().to_string(),
            "invalid build entry or profile mount"
        );
        fs::remove_dir(&source)?;
        let bytes = b"(module)";
        fs::write(&source, bytes)?;
        let name = plan.entry.as_bytes();
        let mut hash = Sha256::new_with_prefix(b"watt-source-snapshot-v1\0");
        hash.update((name.len() as u64).to_le_bytes());
        hash.update(name);
        hash.update(1u64.to_le_bytes());
        hash.update((name.len() as u64).to_le_bytes());
        hash.update(name);
        hash.update((bytes.len() as u64).to_le_bytes());
        hash.update(Sha256::digest(bytes));
        plan.snapshot = format!("{:x}", hash.finalize());
        let original_limit = plan.input_limit;
        plan.input_limit = bytes.len() as u64 - 1;
        assert_eq!(
            plan.verify_sources(&|| Ok(())).unwrap_err().to_string(),
            "build input exceeds grant"
        );
        plan.input_limit += 1;
        plan.verify_sources(&|| Ok(()))?;
        plan.input_limit = original_limit;
        plan.check_start()?;
        plan.verify_sources(&|| Ok(()))?;
        let stale = plan.work.join("result.wasm");
        fs::write(&stale, b"prior")?;
        assert_eq!(
            plan.check_start().unwrap_err().to_string(),
            "unexpected previous build result"
        );
        assert_eq!(fs::read(&stale)?, b"prior");
        fs::remove_file(stale)?;
        let extra = nested.join("other.watt");
        fs::write(&extra, bytes)?;
        plan.files = 1;
        assert_eq!(
            plan.verify_sources(&|| Ok(())).unwrap_err().to_string(),
            "too many build inputs"
        );
        fs::remove_file(extra)?;
        let alias = scratch.0.join("alias");
        fs::hard_link(&source, &alias)?;
        assert_eq!(
            plan.verify_sources(&|| Ok(())).unwrap_err().to_string(),
            "unexpected build source type"
        );
        fs::remove_file(alias)?;
        // The check immediately before the first read is after the pin.
        // Swap in a different inode even though every byte is unchanged.
        let checks = std::cell::Cell::new(0);
        let replace = || {
            checks.set(checks.get() + 1);
            if checks.get() == 5 {
                let replacement = scratch.0.join("replacement");
                fs::write(&replacement, bytes)?;
                fs::rename(replacement, &source)?;
            }
            Ok(())
        };
        assert_eq!(
            plan.verify_sources(&replace).unwrap_err().to_string(),
            "source changed while hashing"
        );
        plan.verify_sources(&|| Ok(()))?;
        fs::rename(&input, scratch.0.join("previous"))?;
        fs::write(&input, bytes)?;
        assert_eq!(
            plan.verify_sources(&|| Ok(())).unwrap_err().to_string(),
            "invalid build source directory"
        );
        fs::rename(&plan.profiles, scratch.0.join("original-profiles"))?;
        private(&scratch.0, "profiles")?;
        assert_eq!(
            plan.check().unwrap_err().to_string(),
            "build roots or grant differ"
        );
        Ok(())
    }

    // Exercise the post-authorization collector in isolation. Only this
    // fixed local fixture is launched. No manager or grant is involved.
    #[test]
    fn direct_worker_reaps_and_checks_exit_pipes_and_result_as_one_grant() -> Result<()> {
        let scratch = super::super::tests::Scratch::new()?;
        let worker = scratch
            .tool(
                "compiler",
                r#"
case "$1" in
    signal) kill -KILL "$$" ;;
    fail) printf 'failed' >&2; exit 2 ;;
    short) printf 'short' > ../result.wasm ;;
    extra) printf '12345678901' ;;
    module) printf 'x'; printf 'y' >&2; printf '\000asm\001\000\000\000' > ../result.wasm ;;
    *) exit 3 ;;
esac"#,
            )
            .expect("pin the private worker script");
        let work = private(&scratch.0, "work")?;
        let profiles = private(&scratch.0, "profiles")?;
        let input = private(&work, "input")?;
        let entry = Path::new("main.watt");
        fs::write(
            input.join(entry),
            b"(module (func (result i32) i32.const 42))",
        )
        .expect("materialize the input for the post-release reader");
        let end = deadline(Duration::from_secs(5))?;
        let check = || require(Instant::now() < end, "fixture deadline exceeded");
        let spec = BuildCapture {
            worker: &worker,
            entry,
            work: &work,
            profiles: &profiles,
            files: 1,
            input_limit: 128,
            output_limit: 10,
            deadline: end,
            host_limits: &BTreeMap::from([("WATT_MEMORY_BYTES", 65536)]),
            snapshot: "de23b286350d13e97f85783f197120c51e12901b1ddd6f2f927e126f69406794",
        };
        let mut job = request();
        job.plan = spec.plan()?;
        job.leaf.plan = Some(job.plan.digest()?);
        assert_eq!(
            prepare_worker(&job, &worker, &check)
                .unwrap_err()
                .to_string(),
            "build gate identity differs"
        );
        let configured = worker_command(&job.plan, &worker);
        assert_eq!(configured.get_program(), worker.path().as_os_str());
        assert_eq!(configured.get_current_dir(), Some(input.as_path()));
        assert!(configured.get_args().eq([
            "build",
            "./main.watt",
            "--root",
            ".",
            "--no-cache",
            "-o",
            "../result.wasm"
        ]
        .map(OsStr::new)));
        let env: BTreeMap<_, _> = configured.get_envs().collect();
        assert_eq!(env.len(), 4);
        assert_eq!(
            env[OsStr::new("WATT_MEMORY_BYTES")],
            Some(OsStr::new("65536"))
        );
        let run_case = |case: &str| {
            job.plan.check_start()?;
            worker.check()?;
            let mut command = Command::new(worker.path());
            command
                .current_dir(&input)
                .env_clear()
                .arg(case)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            match case {
                "spawn" => {
                    command.current_dir(input.join("absent"));
                }
                "stdout" => {
                    command.stdout(Stdio::null());
                }
                "stderr" => {
                    command.stderr(Stdio::null());
                }
                _ => {}
            }
            run(command, &job, &worker, &check)
        };
        let spawn = run_case("spawn").err().unwrap();
        assert_eq!(spawn.kind(), io::ErrorKind::NotFound);
        assert!(spawn.to_string().starts_with("worker spawn failed:"));
        for (case, reason) in [
            ("stdout", "missing gated stdout"),
            ("stderr", "missing gated stderr"),
            ("signal", "gated build exited by signal"),
            ("extra", "build exceeded output grant"),
            ("short", "invalid gated build result"),
        ] {
            assert_eq!(run_case(case).err().unwrap().to_string(), reason, "{case}");
        }
        let result = work.join("result.wasm");
        assert_eq!(fs::read(&result)?, b"short");
        fs::remove_file(result)?;
        let failed = run_case("fail")?;
        assert_eq!(failed.exit_code, 2);
        assert_eq!(failed.stderr, b"failed");
        assert!(failed.module.is_none());
        let passed = run_case("module")?;
        assert_eq!(passed.exit_code, 0);
        assert_eq!(passed.stdout, b"x");
        assert_eq!(passed.stderr, b"y");
        assert_eq!(passed.module.unwrap(), b"\0asm\x01\0\0\0");
        Ok(())
    }

    #[test]
    fn result_inode_replacement_after_open_refuses_identical_module_bytes() -> Result<()> {
        let scratch = super::super::tests::Scratch::new()?;
        let worker = scratch
            .tool(
                "writer",
                r"printf '\000asm\001\000\000\000' > ../result.wasm",
            )
            .expect("pin the private result writer");
        let mut job = request();
        let plan = &mut job.plan;
        plan.compiler = worker.digest();
        plan.work = private(&scratch.0, "work")?;
        plan.profiles = private(&scratch.0, "profiles")?;
        plan.work_id = checked_private_root(&plan.work)?;
        plan.profile_id = checked_private_root(&plan.profiles)?;
        let input = private(&plan.work, "input")?;
        fs::write(
            input.join(&plan.entry),
            b"(module (func (result i32) i32.const 42))",
        )
        .expect("materialize the input for the post-release reader");
        plan.snapshot = "de23b286350d13e97f85783f197120c51e12901b1ddd6f2f927e126f69406794".into();
        plan.check_start()?;
        plan.verify_sources(&|| Ok(()))?;
        job.leaf.plan = Some(plan.digest()?);

        let module = b"\0asm\x01\0\0\0";
        let result = plan.work.join("result.wasm");
        let replacement = scratch.0.join("replacement");
        fs::write(&replacement, module)?;
        let replaced = std::cell::Cell::new(false);
        let end = deadline(Duration::from_secs(5))?;
        let check = || {
            require(Instant::now() < end, "fixture deadline exceeded")?;
            // Only the collector opens this file in our process. Ignore
            // unrelated descriptors that close during enumeration.
            if !replaced.get() {
                for row in fs::read_dir("/proc/self/fd")? {
                    let fd = row?.path();
                    if fs::read_link(&fd).is_ok_and(|target| target == result) {
                        let original = id(&fs::metadata(&fd)?);
                        fs::rename(&replacement, &result)?;
                        assert_ne!(original, id(&fs::metadata(&result)?));
                        assert_eq!(fs::read(&fd)?, module);
                        replaced.set(true);
                        break;
                    }
                }
            }
            Ok(())
        };
        let command = worker_command(plan, &worker);
        let error = run(command, &job, &worker, &check).err().unwrap();
        assert_eq!(error.to_string(), "gated module changed during capture");
        assert!(replaced.get());
        assert_eq!(fs::read(result)?, module);
        Ok(())
    }

    #[test]
    fn capture_distinguishes_blocked_closed_and_broken_descriptors() -> Result<()> {
        let (mut stream, mut peer) = UnixStream::pair()?;
        stream.set_nonblocking(true)?;
        let mut bytes = Vec::new();
        let mut remaining = 1;
        assert!(!drain(&mut stream, &mut bytes, &mut remaining)?);
        assert_eq!(remaining, 1);
        peer.write_all(b"x")?;
        peer.shutdown(Shutdown::Write)?;
        assert!(!drain(&mut stream, &mut bytes, &mut remaining)?);
        assert!(drain(&mut stream, &mut bytes, &mut remaining)?);
        let scratch = super::super::tests::Scratch::new()?;
        let mut write_only = File::create(scratch.0.join("output"))?;
        let err = drain(&mut write_only, &mut bytes, &mut remaining).unwrap_err();
        assert_eq!(
            err.raw_os_error(),
            Some(rustix::io::Errno::BADF.raw_os_error())
        );
        assert_eq!(remaining, 0);
        assert_eq!(bytes, b"x");
        Ok(())
    }

    #[test]
    fn volume_watch_charges_all_private_trees_and_shared_headroom() -> Result<()> {
        VolumeWatch::check_space(3, 5, 4096, 4096, 8192)?;
        assert!(VolumeWatch::check_space(3, 5, 4096, 4096, 8193).is_err());
        assert!(VolumeWatch::check_space(6, 5, 4096, 0, 1).is_err());
        assert_eq!(
            VolumeWatch::check_space(u64::MAX, u64::MAX, 4096, 0, 1)
                .unwrap_err()
                .to_string(),
            "volume availability overflow"
        );
        let scratch = super::super::tests::Scratch::new()?;
        let work = private(&scratch.0, "work")?;
        let nested = private(&work, "temporary")?;
        let profiles = private(&scratch.0, "profiles")?;
        let products = private(&scratch.0, "products")?;
        let cap = 8 << 20;
        assert!(VolumeWatch::open(&work, &profiles, cap, 0, cap).is_err());
        assert!(VolumeWatch::open(&work, &profiles, cap, 1, cap - 1).is_err());
        assert!(VolumeWatch::open(&work, &profiles, cap, u64::MAX, cap).is_err());
        let error = VolumeWatch::open(&work, &profiles, cap, u64::MAX - cap, cap)
            .err()
            .expect("impossible free space was accepted");
        assert_eq!(error.to_string(), "insufficient volume headroom");
        let monitor = VolumeWatch::open(&work, &profiles, cap, 1, cap)?;
        assert!(monitor.reserve_products(1, 0).is_err());
        let monitor = monitor.with_products(&products)?;
        monitor.reserve_products(0, 0)?;
        monitor.reserve_products(65536, 0)?;
        monitor.reserve_products(1, 12288)?;
        assert!(monitor.reserve_products(cap, 0).is_err());
        assert!(monitor.reserve_products(u64::MAX, 0).is_err());
        let output = work.join("result.wasm");
        let temp = nested.join("temporary");
        let profile = profiles.join("worker.profraw");
        let copy = products.join("module.wasm");
        // Use incompressible blocks so a compression-enabled filesystem
        // still needs real allocations. Never assume a fixed fragment size.
        let bytes: Vec<u8> = (0..2048u32)
            .flat_map(|i| Sha256::digest(i.to_le_bytes()))
            .collect();
        for path in [&output, &temp, &profile, &copy] {
            fs::write(path, &bytes)?;
            File::open(path)?.sync_all()?;
        }
        assert!(monitor.reserve_products(1, cap).is_err());
        // A filesystem can account for delayed allocation even after fsync.
        // Test the live walk at unambiguous limits, then exercise the exact
        // byte boundaries against one observation of each inode.
        monitor.observe()?;
        VolumeWatch::quota(&work, &profiles, cap)?
            .with_products(&products)?
            .observe()?;
        VolumeWatch::verify_products(&products, cap)?;
        let denied = "job allocated disk exceeds reservation";
        assert_eq!(
            monitor
                .reserve_products(1, cap - 1)
                .unwrap_err()
                .to_string(),
            denied
        );
        assert_eq!(
            VolumeWatch::quota(&work, &profiles, 1)
                .err()
                .expect("tiny quota accepted")
                .to_string(),
            denied
        );
        assert_eq!(
            VolumeWatch::verify_products(&products, 1)
                .unwrap_err()
                .to_string(),
            denied
        );

        let mut observed = std::collections::BTreeMap::new();
        let mut sample = |extra| {
            observed.clear(); // A rejected walk can have visited zero-block directories.
            monitor.sample_with(extra, |meta| {
                assert!(observed.insert(id(meta), meta.blocks()).is_none());
            })
        };
        assert_eq!(
            sample(cap + 1).unwrap_err().to_string(),
            "retained copy exceeds job reservation"
        );
        assert_eq!(sample(cap).unwrap_err().to_string(), denied);
        sample(0).expect("all eight private inodes must be chargeable");
        let snapshot = [
            &work, &nested, &profiles, &output, &temp, &profile, &products, &copy,
        ]
        .map(|path| {
            let key = id(&fs::metadata(path).expect("fixture metadata"));
            observed.remove(&key).expect("missing monitored inode")
        });
        assert!(observed.is_empty());
        let check = |entries: &[u64]| {
            let bytes = entries.iter().map(|entry| entry * 512).sum::<u64>();
            let charge = |limit| {
                entries
                    .iter()
                    .try_fold(limit, |left, entry| VolumeWatch::debit_blocks(left, *entry))
            };
            assert_eq!(charge(bytes).unwrap(), 0);
            assert_eq!(charge(bytes - 1).unwrap_err().to_string(), denied);
            bytes
        };
        let total = check(&snapshot);
        let retained = check(&snapshot[6..]);
        let before_products = snapshot[..6]
            .iter()
            .try_fold(total - 1, |left, &n| VolumeWatch::debit_blocks(left, n))
            .unwrap();
        assert_eq!(before_products, retained - 1);
        assert!(total > retained && retained > 1);
        assert!(VolumeWatch::debit_blocks(u64::MAX, u64::MAX).is_err());
        Ok(())
    }

    #[test]
    fn volume_watch_rejects_replaced_roots_and_links() -> Result<()> {
        let scratch = super::super::tests::Scratch::new()?;
        let work = private(&scratch.0, "work")?;
        let profiles = private(&scratch.0, "profiles")?;
        let products = private(&scratch.0, "products")?;
        let cap = 8 << 20;
        assert!(VolumeWatch::quota(&work, &work, cap).is_err());
        assert!(VolumeWatch::quota(&work, &profiles, cap)?
            .with_products(&private(&work, "nested")?)
            .is_err());
        let watch = VolumeWatch::quota(&work, &profiles, cap)?.with_products(&products)?;
        let link = work.join("link");
        std::os::unix::fs::symlink(&profiles, &link)?;
        assert!(watch.observe().is_err());
        fs::remove_file(&link)?;
        let original = products.join("module.wasm");
        fs::write(&original, b"payload")?;
        fs::hard_link(&original, &link)?;
        assert!(watch.observe().is_err());
        fs::remove_file(&link)?;
        watch.observe()?;
        for path in [&work, &profiles, &products] {
            let displaced = scratch.0.join("displaced");
            fs::rename(path, &displaced)?;
            private(&scratch.0, path.file_name().unwrap().to_str().unwrap())?;
            assert!(watch.observe().is_err());
            fs::remove_dir(path)?;
            fs::rename(&displaced, path)?;
            watch.observe()?;
        }
        Ok(())
    }

    #[test]
    fn capture_checks_volume_while_waiting_and_after_eof() -> Result<()> {
        use std::os::unix::ffi::OsStrExt;
        let scratch = super::super::tests::Scratch::new()?;
        let worker = scratch.tool("compiler", "exit 1")?;
        let work = private(&scratch.0, "work")?;
        let profiles = private(&scratch.0, "profiles")?;
        let input = private(&work, "input")?;
        fs::write(
            input.join("main.watt"),
            b"(module (func (result i32) i32.const 42))",
        )
        .expect("materialize capture fixture");
        let watch = VolumeWatch::open(&work, &profiles, 8 << 20, 1, 8 << 20)?;
        let spec = BuildCapture {
            worker: &worker,
            entry: Path::new("main.watt"),
            work: &work,
            profiles: &profiles,
            files: 1,
            input_limit: 128,
            output_limit: 65536,
            deadline: Instant::now() + Duration::from_secs(5),
            host_limits: &BTreeMap::new(),
            snapshot: "de23b286350d13e97f85783f197120c51e12901b1ddd6f2f927e126f69406794",
        };
        let mut plan = request();
        plan.plan = spec.plan()?;
        plan.leaf.plan = Some(plan.plan.digest()?);
        let invalid_entry = Path::new(OsStr::from_bytes(b"bad-\xff.watt"));
        assert_eq!(
            source_name(invalid_entry).unwrap_err().to_string(),
            "non-UTF8 build input"
        );
        assert_eq!(
            BuildCapture {
                entry: invalid_entry,
                ..spec
            }
            .plan_digest()
            .unwrap_err()
            .to_string(),
            "invalid build entry"
        );
        for action in ["wait", "deny", "pass", "capture"] {
            let (channel, mut gate) = UnixStream::pair()?;
            channel.set_nonblocking(true)?;
            if action != "wait" {
                gate.write_all(&envelope(&plan, 0)?)?;
                gate.shutdown(Shutdown::Write)?;
            }
            let cancelled = Arc::new(AtomicBool::new(false));
            let mut active = Active {
                prepared: super::super::tests::prepared(),
                identity: plan.leaf.clone(),
                pin: pin_path(&work)?,
                channel,
                control: Some(Control {
                    deadline: spec.deadline,
                    cancelled: cancelled.clone(),
                }),
            };
            if action == "capture" {
                let control = active.control.take();
                assert_eq!(
                    spec.capture(&mut active, &cancelled)
                        .err()
                        .unwrap()
                        .to_string(),
                    "missing gated build control"
                );
                active.control = control;
                let other = Arc::new(AtomicBool::new(false));
                assert!(spec.capture(&mut active, &other).is_err());
                let received = spec.capture(&mut active, &cancelled)?;
                assert_eq!(received.identity(), &plan.leaf);
                assert_eq!(received.module.unwrap(), b"\0asm\x01\0\0\0");
                continue;
            }
            let mut samples = 0;
            let result = spec.capture_monitored(&mut active, &cancelled, || {
                samples += 1;
                watch.observe()?;
                require(samples == 1 || action == "pass", "withdrawn disk allowance")
            });
            assert!(samples >= 2);
            if action == "pass" {
                assert_eq!(result?.module.unwrap(), b"\0asm\x01\0\0\0");
            } else {
                assert_eq!(
                    result.err().unwrap().to_string(),
                    "withdrawn disk allowance"
                );
            }
            // Even while no response arrives the controller retains the
            // original, still connected capability for exact retirement.
            assert_eq!(active.identity(), &plan.leaf);
            if action == "wait" {
                gate.write_all(&[GATE_ERROR])?;
            }
        }
        Ok(())
    }

    #[test]
    fn sampled_entry_disappearing_before_pin_is_an_error() -> Result<()> {
        let scratch = super::super::tests::Scratch::new()?;
        let root = pin_path(&scratch.0)?;
        let path = scratch.0.join("temporary");
        fs::write(&path, b"data")?;
        let entry = fs::read_dir(descriptor(&root))?.next().unwrap()?;
        fs::remove_file(path)?;
        assert_eq!(
            VolumeWatch::pin_entry(&root, entry).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        Ok(())
    }

    #[test]
    fn oversized_receipt_header_writes_no_success_tag() -> Result<()> {
        let (mut client, mut worker) = UnixStream::pair()?;
        worker.set_nonblocking(true)?;
        let oversized = vec![b'x'; CONTROL_OUTPUT as usize + 1];
        assert_eq!(
            send_header(&mut worker, &oversized)
                .unwrap_err()
                .to_string(),
            "build receipt too large"
        );
        worker.shutdown(Shutdown::Write)?;
        assert_eq!(client.read(&mut [0])?, 0);
        Ok(())
    }

    #[test]
    fn dispatch_requires_canonical_bytes_and_matching_plan_compiler_and_cwd() -> Result<()> {
        let mut req = request();
        let digest = req.plan.compiler;
        req.plan.work = std::env::current_dir()?;
        req.leaf.plan = Some(req.plan.digest()?);
        let canonical = serde_json::to_vec(&req)?;
        bound_request(&canonical, digest)?;
        let denied = |bytes: &[u8], image| {
            assert_eq!(
                bound_request(bytes, image).err().unwrap().to_string(),
                "unbound build dispatch"
            );
        };
        let mut padded = canonical.clone();
        padded.push(b' ');
        denied(&padded, digest);
        denied(&canonical, [7; 32]);
        req.plan.output_limit += 1;
        denied(&serde_json::to_vec(&req)?, digest);
        req.plan.work.push("different-root");
        req.leaf.plan = Some(req.plan.digest()?);
        denied(&serde_json::to_vec(&req)?, digest);
        Ok(())
    }

    #[test]
    fn prelaunch_rejects_duplicate_sources_and_replaced_leaf_or_compiler() -> Result<()> {
        let scratch = super::super::tests::Scratch::new()?;
        let mut files = BTreeMap::new();
        let data = b"(module)";
        let digest = Sha256::new_with_prefix(data);
        record_source(
            &mut files,
            "nested/main.watt",
            data.len() as u64,
            digest.clone(),
        )
        .expect("record the original manifest entry");
        let duplicate = record_source(&mut files, "nested/main.watt", data.len() as u64, digest);
        assert_eq!(duplicate.unwrap_err().to_string(), "duplicate build input");
        let mut identity = request().leaf;
        identity.cgroup = private(&scratch.0, "leaf")?;
        let pin = pin_path(&identity.cgroup)?;
        (identity.device, identity.inode) = id(&pin.metadata()?);
        identity.gate_mount = fd_mount_id(&pin)?;
        check_worker_leaf(&identity)?;
        identity.gate_mount ^= 1;
        assert_eq!(
            check_worker_leaf(&identity).unwrap_err().to_string(),
            "worker cgroup changed before build"
        );
        identity.gate_mount = fd_mount_id(&pin)?;
        fs::rename(&identity.cgroup, scratch.0.join("old-leaf"))?;
        private(&scratch.0, "leaf")?;
        assert_eq!(
            check_worker_leaf(&identity).unwrap_err().to_string(),
            "worker cgroup changed before build"
        );
        let worker = scratch.tool("compiler", "exit 1")?;
        check_worker_path(&worker)?;
        fs::rename(worker.path(), scratch.0.join("old-compiler"))?;
        let replacement = scratch.tool("compiler", "exit 1")?;
        assert_eq!(worker.digest(), replacement.digest());
        assert_eq!(
            check_worker_path(&worker).unwrap_err().to_string(),
            "changed build executable"
        );
        Ok(())
    }

    #[test]
    fn closed_stderr_does_not_finish_a_worker_still_writing_stdout() -> Result<()> {
        let scratch = super::super::tests::Scratch::new()?;
        let worker = scratch
            .tool(
                "writer",
                "exec 2>&-; printf r > ready; read -r line || exit 3; printf done",
            )
            .expect("pin the two-pipe writer");
        let mut child = Command::new(worker.path())
            .current_dir(&scratch.0)
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let release = std::cell::RefCell::new(child.stdin.take().unwrap());
        // The script closes stderr before announcing readiness. Keep its
        // stdin open for two full polls so stderr EOF cannot end collection.
        let marker = scratch.0.join("ready");
        let mut remaining = 4;
        let end = deadline(Duration::from_secs(5))?;
        let polls = std::cell::Cell::new(0);
        let result = collect(&mut child, &mut remaining, &|| {
            require(Instant::now() < end, "writer fixture deadline exceeded")?;
            if polls.get() < 3 && marker.try_exists()? {
                polls.set(polls.get() + 1);
                if polls.get() == 3 {
                    release.borrow_mut().write_all(b"go\n")?;
                }
            }
            Ok(())
        });
        // Close stdin even on error so the pipe reader can never outlive this test.
        drop(release);
        let status = child.wait()?;
        let (code, out, err) = result?;
        assert_eq!(polls.get(), 3);
        assert!(status.success());
        assert_eq!(code, 0);
        assert_eq!(out, b"done");
        assert!(err.is_empty());
        assert_eq!(remaining, 0);
        assert_eq!(child.try_wait()?, Some(status));
        Ok(())
    }

    #[test]
    fn coverage_checks_refuse_foreign_images_and_mixed_or_replaced_directories() -> Result<()> {
        let scratch = super::super::tests::Scratch::new()?;
        let other = scratch.tool("other", "exit 1")?;
        assert_eq!(
            check_coverage_image(&other).unwrap_err().to_string(),
            "gate coverage worker differs from running image"
        );
        let mut plan = request().plan;
        let base = &scratch.0;
        plan.work = private(base, "gate-work")?;
        plan.profiles = private(base, "gate-profiles")?;
        plan.work_id = checked_private_root(&plan.work)?;
        plan.profile_id = checked_private_root(&plan.profiles)?;
        let raw = private(base, "raw")?;
        let path = private(base, "worker-raw")?;
        let pattern = "%m-%p.profraw";
        let profile = raw.join(pattern);
        let layout = |name| check_coverage_layout(&plan, base, true, name, pattern);
        layout(Some(profile.as_os_str()))?;
        for other in [
            None,
            Some(plan.profiles.as_os_str()),
            Some(path.as_os_str()),
        ] {
            assert_eq!(
                layout(other).unwrap_err().to_string(),
                "unexpected gate coverage layout"
            );
        }
        let root = Root {
            identity: checked_private_root(&path)?,
            pin: pin_path(&path)?,
            path,
        };
        let mount = fd_mount_id(&pin_path(&plan.work)?)?;
        check_coverage_dirs(&plan, base, &root, mount)?;
        assert_eq!(
            check_coverage_dirs(&plan, base, &root, mount ^ 1)
                .unwrap_err()
                .to_string(),
            "gate coverage root overlaps or crosses mounts"
        );
        plan.profile_id = checked_private_root(&raw)?;
        assert_eq!(
            check_coverage_dirs(&plan, base, &root, mount)
                .unwrap_err()
                .to_string(),
            "gate coverage root overlaps or crosses mounts"
        );
        check_coverage_root(&root, true)?;
        fs::write(root.path.join("extra"), b"unexpected")?;
        assert_eq!(
            check_coverage_root(&root, true).unwrap_err().to_string(),
            "unexpected gate coverage producer"
        );
        check_coverage_root(&root, false)?;
        fs::rename(&root.path, base.join("displaced"))?;
        private(base, "worker-raw")?;
        for fresh in [true, false] {
            assert_eq!(
                check_coverage_root(&root, fresh).unwrap_err().to_string(),
                "gate coverage directory changed"
            );
        }
        Ok(())
    }
}
