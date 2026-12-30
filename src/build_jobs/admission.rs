//! Host-local admission for cooperating trusted build-tool controllers.
//!
//! The ledger lock protects only short admission transactions, never the
//! subprocess lifetime. Active reservations are durable until the controller
//! confirms its process tree has stopped. A controller crash therefore fails
//! closed instead of silently admitting a conflicting writer over an orphan.
//! This is not a sandbox: operators must route all competing jobs on the host
//! through the same private ledger and verify artifact seals before submission.
#[path = "admission/observations.rs"]
pub mod observations;

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

// A failed final directory sync leaves a visible ledger mutation. A
// pre-publication rejection instead owns no ticket and can drop its scratch.
#[derive(Debug)]
struct Published(io::Error);
impl std::fmt::Display for Published {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(out, "cannot confirm published ledger: {}", self.0)
    }
}
impl std::error::Error for Published {}
pub(super) fn may_be_published(err: &io::Error) -> bool {
    err.get_ref().is_some_and(|e| e.is::<Published>())
}

const MAX_LEDGER: u64 = 4 << 20;
type Result<T> = io::Result<T>;
type Identity = (u64, u64);
type Epoch = [u8; 16];
const LOCK_WAIT: std::time::Duration = std::time::Duration::from_millis(250);
fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
fn check(condition: bool, message: &str) -> Result<()> {
    if condition {
        Ok(())
    } else {
        Err(invalid(message))
    }
}
fn uid() -> Result<u32> {
    Ok(fs::metadata("/proc/self")?.uid())
}
fn id(meta: &fs::Metadata) -> Identity {
    (meta.dev(), meta.ino())
}
fn physical(path: &Path) -> Result<fs::Metadata> {
    check(
        path.is_absolute() && path.canonicalize()? == path,
        "noncanonical resource path",
    )?;
    let meta = fs::symlink_metadata(path)?;
    check(meta.is_dir() || meta.is_file(), "unsupported resource kind")?;
    Ok(meta)
}
// The same Linux O_PATH/O_NOFOLLOW flags used by the sealed snapshot
// adapter. Never open a resource for I/O just to discover its mount identity.
const O_PATH: i32 = 0x20_0000;
const O_NONBLOCK: i32 = 0x800;
fn no_follow() -> Result<i32> {
    #[cfg(target_arch = "aarch64")]
    {
        Ok(0x8000)
    }
    #[cfg(any(target_arch = "x86_64", target_arch = "x86", target_arch = "riscv64"))]
    {
        Ok(0x2_0000)
    }
    #[cfg(not(any(
        target_arch = "aarch64",
        target_arch = "x86_64",
        target_arch = "x86",
        target_arch = "riscv64"
    )))]
    {
        Err(invalid("unsupported Linux admission file flags"))
    }
}
pub(super) fn descriptor(file: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
}
// Pin one basename at a time: an intermediate symlink cannot be followed
// after its predecessor was checked. O_PATH never invokes FIFO/device I/O.
pub(super) fn pin_path(path: &Path) -> Result<File> {
    use std::path::Component;
    check(path.is_absolute(), "relative resource path")?;
    let flags = O_PATH | no_follow()?;
    let mut current = OpenOptions::new()
        .read(true)
        .custom_flags(flags)
        .open("/")?;
    for component in path.components().skip(1) {
        let Component::Normal(name) = component else {
            return Err(invalid("invalid resource component"));
        };
        check(
            current.metadata()?.is_dir(),
            "expected pinned directory without symlinks",
        )?;
        current = OpenOptions::new()
            .read(true)
            .custom_flags(flags)
            .open(descriptor(&current).join(name))?;
    }
    Ok(current)
}
fn same_meta(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    id(a) == id(b) && a.file_type() == b.file_type() && a.uid() == b.uid() && a.mode() == b.mode()
}
fn checked_pin(path: &Path, expected: Option<Identity>) -> Result<(File, fs::Metadata)> {
    trusted_ancestors(path)?;
    let before = physical(path)?;
    let file = pin_path(path)?;
    let pinned = file.metadata()?;
    check(
        (pinned.is_dir() || pinned.is_file())
            && same_meta(&before, &pinned)
            && expected.is_none_or(|value| value == id(&pinned)),
        "resource changed opening pinned identity",
    )?;
    finish_pin(path, file, pinned)
}
fn finish_pin(path: &Path, file: File, pinned: fs::Metadata) -> Result<(File, fs::Metadata)> {
    trusted_ancestors(path)?;
    check(
        same_meta(&physical(path)?, &pinned),
        "resource path changed after pin",
    )?;
    Ok((file, pinned))
}
pub(super) fn fd_mount_id(file: &File) -> Result<u64> {
    let info = fs::read_to_string(format!("/proc/self/fdinfo/{}", file.as_raw_fd()))?;
    parse_mount_id(&info)
}
fn parse_mount_id(info: &str) -> Result<u64> {
    let mut ids = info
        .lines()
        .filter_map(|line| line.strip_prefix("mnt_id:\t"));
    let value = num(ids
        .next()
        .ok_or_else(|| invalid("missing resource mount ID"))?)?;
    check(ids.next().is_none(), "ambiguous resource mount ID")?;
    Ok(value)
}
fn mount_probe(path: &Path, expected: Identity) -> Result<(fs::Metadata, u64)> {
    let (file, pinned) = checked_pin(path, Some(expected))?;
    let mount = fd_mount_id(&file)?;
    finish_mount_probe(path, &file, pinned, mount)
}
fn finish_mount_probe(
    path: &Path,
    file: &File,
    pinned: fs::Metadata,
    mount: u64,
) -> Result<(fs::Metadata, u64)> {
    trusted_ancestors(path)?;
    check(
        same_meta(&physical(path)?, &pinned) && same_meta(&file.metadata()?, &pinned),
        "resource changed during mount probe",
    )?;
    Ok((pinned, mount))
}
fn namespace_id() -> Result<Identity> {
    Ok(id(&fs::metadata("/proc/self/ns/mnt")?))
}
// mountinfo escapes whitespace and backslash using exactly three octal digits.
fn mount_path(s: &str) -> Result<PathBuf> {
    let b = s.as_bytes();
    let mut result = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'\\' {
            result.push(b[i]);
            i += 1;
            continue;
        }
        check(i + 3 < b.len(), "invalid mount escape")?;
        let digits = &b[i + 1..i + 4];
        check(
            digits.iter().all(|x| (b'0'..=b'7').contains(x)),
            "invalid mount escape",
        )?;
        let n = u16::from(digits[0] - b'0') * 64
            + u16::from(digits[1] - b'0') * 8
            + u16::from(digits[2] - b'0');
        check(n <= 255 && n != 0, "invalid mount escape")?;
        result.push(n as u8);
        i += 4;
    }
    let path = PathBuf::from(OsString::from_vec(result));
    check(path.is_absolute(), "relative mountpoint")?;
    Ok(path)
}
fn mountpoints() -> Result<Vec<PathBuf>> {
    parse_mountpoints(&fs::read_to_string("/proc/self/mountinfo")?)
}
fn parse_mountpoints(info: &str) -> Result<Vec<PathBuf>> {
    info.lines()
        .map(|line| {
            let mut fields = line.split_whitespace();
            let point = fields.nth(4).ok_or_else(|| invalid("invalid mountinfo"))?;
            mount_path(point)
        })
        .collect()
}
fn no_nested_mount(path: &Path, points: &[PathBuf]) -> Result<()> {
    check(
        !points
            .iter()
            .any(|point| point != path && point.starts_with(path)),
        "resource contains nested mount alias",
    )
}
fn ancestors_ids(path: &Path) -> Result<Vec<Identity>> {
    path.ancestors()
        .skip(1)
        .map(|p| {
            let m = fs::symlink_metadata(p)?;
            check(m.is_dir(), "non-directory resource ancestor")?;
            Ok(id(&m))
        })
        .collect()
}
fn new_epoch() -> Result<Epoch> {
    let raw = fs::read_to_string("/proc/sys/kernel/random/uuid")?;
    parse_epoch(&raw)
}
fn parse_epoch(raw: &str) -> Result<Epoch> {
    let raw = raw.trim();
    check(
        raw.len() == 36 && [8, 13, 18, 23].iter().all(|&i| raw.as_bytes()[i] == b'-'),
        "invalid kernel epoch",
    )?;
    let epoch = unhex(&raw.replace('-', ""))?;
    epoch
        .try_into()
        .map_err(|_| invalid("invalid kernel epoch"))
}
fn private_directory(path: &Path) -> Result<Identity> {
    let meta = physical(path)?;
    check(
        meta.is_dir() && meta.uid() == uid()? && meta.mode() & 0o777 == 0o700,
        "expected owner-private directory",
    )?;
    Ok(id(&meta))
}
// Only root/current-UID ancestors may control the ledger. In the actual
// single-UID root/identity-mapped sandbox, allow kernel overflow owners only
// strictly above a verified private HOME anchor. Never trust overflow by value.
fn namespace_anchor(path: &Path, uid: u32, map: &str) -> Result<Option<(PathBuf, u32)>> {
    let ids = map
        .split_whitespace()
        .map(str::parse::<u32>)
        .collect::<std::result::Result<Vec<_>, _>>();
    let mapped = matches!(ids.as_deref(),Ok([inside,outside,1]) if *inside==uid && (*outside==0 || *outside==uid));
    if mapped {
        let home = PathBuf::from(
            std::env::var_os("HOME").ok_or_else(|| invalid("missing private host HOME"))?,
        );
        private_directory(&home)?;
        check(
            path != home && path.starts_with(&home),
            "ledger must be under private host HOME",
        )?;
        let overflow: u32 = num(fs::read_to_string("/proc/sys/kernel/overflowuid")?.trim())?;
        check(
            overflow != 0 && overflow != uid,
            "invalid namespace overflow UID",
        )?;
        Ok(Some((home, overflow)))
    } else {
        Ok(None)
    }
}
fn trusted_owner(parent: &Path, owner: u32, uid: u32, anchor: Option<&(PathBuf, u32)>) -> bool {
    owner == 0
        || owner == uid
        || anchor.is_some_and(|(home, overflow)| {
            home != parent && home.starts_with(parent) && owner == *overflow
        })
}
fn trusted_ancestors(path: &Path) -> Result<()> {
    let uid = uid()?;
    let map = fs::read_to_string("/proc/self/uid_map")?;
    let anchor = namespace_anchor(path, uid, &map)?;
    for parent in path.ancestors().skip(1) {
        let m = fs::symlink_metadata(parent)?;
        let allowed = trusted_owner(parent, m.uid(), uid, anchor.as_ref());
        check(
            m.is_dir() && allowed && (m.mode() & 0o022 == 0 || m.mode() & 0o1000 != 0),
            "untrusted admission ancestor",
        )?;
    }
    Ok(())
}
// The host-only worker lifecycle uses the same pinned ancestry checks before
// creating per-job directories under an operator-owned private parent.
pub fn checked_private_root(path: &Path) -> Result<Identity> {
    let (_file, meta) = checked_pin(path, None)?;
    check(
        meta.is_dir() && meta.uid() == uid()? && meta.mode() & 0o777 == 0o700,
        "expected owner-private root",
    )?;
    Ok(id(&meta))
}
fn control(meta: &fs::Metadata) -> Result<()> {
    check(
        meta.is_file()
            && meta.uid() == uid()?
            && meta.mode() & 0o7777 == 0o600
            && meta.nlink() == 1,
        "invalid admission control file",
    )
}
// Pins are checked through a non-I/O descriptor before a regular file can
// be opened. Keep that descriptor alive across queueing: dev/ino cannot be
// recycled while this host still owns the original inode.
pub(super) fn sealed_input(path: &Path, pin: &str, executable: bool) -> Result<File> {
    let (fd, meta) = checked_pin(path, None)?;
    check(
        meta.is_file()
            && meta.nlink() == 1
            && meta.mode() & 0o7777 == if executable { 0o500 } else { 0o400 },
        "expected private, single-link sealed input",
    )?;
    Resource::check_mode(&meta, &Mode::Read(pin.to_owned()))?;
    Ok(fd)
}

pub fn checked_sealed_artifact(path: &Path, pin: &str) -> Result<()> {
    let (_file, meta) = checked_pin(path, None)?;
    check(
        meta.is_file() && meta.mode() & 0o111 != 0,
        "expected executable sealed artifact",
    )?;
    Resource::check_mode(&meta, &Mode::Read(pin.into()))
}
fn sealed_digest(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The host operator sets a conservative aggregate budget and CPU affinity.
/// No job count or CPU limit is inherent in the admission algorithm.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Budget {
    pub cpus: BTreeSet<u32>,
    pub memory: u64,
    pub disk: u64,
    /// Host task slots count processes and their threads, independently of job count.
    pub tasks: u64,
    pub jobs: usize,
}

/// A new host observation, made by the trusted coordinator, not a job request.
/// Remaining capacity after operator floors and unrelated reservations.
/// Comparing all active claims to current headroom is conservative.
#[derive(Clone, Debug)]
pub struct Available {
    pub cpus: BTreeSet<u32>,
    pub memory: u64,
    pub disk: u64,
    pub tasks: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum Mode {
    Read(String),
    Write,
    PrivateWrite,
}
#[derive(Clone, Debug, Eq, PartialEq)]
struct Resource {
    path: PathBuf,
    identity: Identity,
    mode: Mode,
}
impl Resource {
    fn recovery_input(&self, pin: &str) -> Result<(File, fs::Metadata)> {
        let fd = sealed_input(&self.path, pin, true)?;
        let metadata = fd.metadata()?;
        check(id(&metadata) == self.identity, "recovery compiler changed")?;
        Ok((fd, metadata))
    }

    fn pin_recovery_read(&self, compiler: bool) -> Result<(File, fs::Metadata)> {
        use sha2::{Digest, Sha256};

        let Mode::Read(pin) = &self.mode else {
            return Err(invalid("missing sealed recovery compiler"));
        };
        let (fd, metadata) = if compiler {
            self.recovery_input(pin)?
        } else {
            let fd = sealed_input(&self.path, pin, false)?;
            let metadata = fd.metadata()?;
            check(id(&metadata) == self.identity, "recovery module changed")?;
            (fd, metadata)
        };
        let mut hash = Sha256::new();
        let mut input = File::open(descriptor(&fd))?;
        let mut buffer = [0; 65536];
        loop {
            let size = input.read(&mut buffer)?;
            if size == 0 {
                break;
            }
            hash.update(&buffer[..size]);
        }
        check(
            format!("{:x}", hash.finalize()) == *pin,
            if compiler {
                "different recovery compiler"
            } else {
                "different recovery module"
            },
        )?;
        Ok((fd, metadata))
    }

    fn check_mode(meta: &fs::Metadata, mode: &Mode) -> Result<()> {
        let owner = uid()?;
        match mode {
            Mode::Read(pin) => {
                // The caller has verified the full artifact manifest. This
                // additional local check prevents claiming a writable root as
                // a seal. Same-UID mutation outside the coordinator is excluded.
                check(
                    sealed_digest(pin)
                        && (meta.uid() == owner || meta.uid() == 0)
                        && meta.mode() & 0o222 == 0,
                    "expected read-only sealed artifact",
                )?;
            }
            Mode::Write => check(
                meta.is_dir() && meta.uid() == owner && meta.mode() & 0o022 == 0,
                "expected host-owned mutable directory",
            )?,
            Mode::PrivateWrite => check(
                meta.is_dir() && meta.uid() == owner && meta.mode() & 0o777 == 0o700,
                "expected owner-private resource",
            )?,
        }
        Ok(())
    }
    fn new(path: &Path, mode: Mode) -> Result<Self> {
        let (_file, meta) = checked_pin(path, None)?;
        Self::check_mode(&meta, &mode)?;
        Ok(Self {
            path: path.to_owned(),
            identity: id(&meta),
            mode,
        })
    }
    fn verify_mount(&self) -> Result<u64> {
        let (pinned, mount) = mount_probe(&self.path, self.identity)?;
        Self::check_mode(&pinned, &self.mode)?;
        Ok(mount)
    }
    fn overlaps(&self, other: &Self) -> bool {
        self.identity == other.identity
            || self.path.starts_with(&other.path)
            || other.path.starts_with(&self.path)
    }
    fn conflicts(&self, other: &Self) -> bool {
        self.overlaps(other)
            && match (&self.mode, &other.mode) {
                (Mode::Read(a), Mode::Read(b)) => a != b,
                _ => true,
            }
    }
}

/// A host-built request. There is deliberately no deserialization from wire
/// jobs or public command arguments. Sealed reads and private outputs are
/// explicit, while mutable compiler/cache paths are declared as writes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Claim {
    cpus: BTreeSet<u32>,
    memory: u64,
    disk: u64,
    tasks: u64,
    resources: Vec<Resource>,
}
impl Claim {
    pub fn isolated(
        cpus: BTreeSet<u32>,
        memory: u64,
        disk: u64,
        sealed: &[(&Path, &str)],
        scratch: &Path,
        profiles: &Path,
    ) -> Result<Self> {
        check(
            !sealed.is_empty(),
            "isolated job requires verified artifact",
        )?;
        Self::make(cpus, memory, disk, sealed, &[], scratch, profiles)
    }
    pub fn mutating(
        cpus: BTreeSet<u32>,
        memory: u64,
        disk: u64,
        sealed: &[(&Path, &str)],
        writes: &[&Path],
        scratch: &Path,
        profiles: &Path,
    ) -> Result<Self> {
        check(
            !writes.is_empty(),
            "mutating job requires declared mutable resource",
        )?;
        Self::make(cpus, memory, disk, sealed, writes, scratch, profiles)
    }
    /// Reserve the worker's entire process and thread demand before admission.
    pub fn with_tasks(mut self, tasks: u64) -> Result<Self> {
        check(tasks > 0, "empty task reservation")?;
        self.tasks = tasks;
        Ok(self)
    }
    fn make(
        cpus: BTreeSet<u32>,
        memory: u64,
        disk: u64,
        sealed: &[(&Path, &str)],
        writes: &[&Path],
        scratch: &Path,
        profiles: &Path,
    ) -> Result<Self> {
        private_directory(scratch)?;
        private_directory(profiles)?;
        let mut resources = Vec::new();
        for (path, pin) in sealed {
            resources.push(Resource::new(path, Mode::Read((*pin).into()))?);
        }
        for path in writes {
            resources.push(Resource::new(path, Mode::Write)?);
        }
        for path in [scratch, profiles] {
            resources.push(Resource::new(path, Mode::PrivateWrite)?);
        }
        let claim = Self {
            cpus,
            memory,
            disk,
            tasks: 1,
            resources,
        };
        claim.validate()?;
        Ok(claim)
    }
    fn recovery_resources(&self) -> Result<(&[Resource], &Resource, &Resource)> {
        // The standalone supervisor also uses this module without the
        // snapshot adapter. Only accept its two fixed sibling basenames,
        // in ledger order, never an arbitrary set of additional reads.
        match self.resources.as_slice() {
            [compiler, work, profiles] => Ok((std::slice::from_ref(compiler), work, profiles)),
            [_, suite, target, work, profiles]
                if suite.path.ends_with("suite.wasm")
                    && suite.path.with_file_name("target.wasm") == target.path =>
            {
                Ok((&self.resources[..3], work, profiles))
            }
            _ => Err(invalid("expected one recovered build compiler")),
        }
    }
    fn validate(&self) -> Result<()> {
        check(
            !self.cpus.is_empty()
                && self.memory > 0
                && self.disk > 0
                && self.tasks > 0
                && self.resources.len() >= 3,
            "empty resource claim",
        )?;
        check(
            self.resources
                .iter()
                .filter(|r| r.mode == Mode::PrivateWrite)
                .count()
                == 2,
            "missing private scratch/profile claim",
        )?;
        for (i, resource) in self.resources.iter().enumerate() {
            check(
                self.resources[..i].iter().all(|r| !r.overlaps(resource)),
                "overlapping job resources",
            )?;
        }
        Ok(())
    }
    fn compatible(&self, other: &Self) -> bool {
        self.cpus.is_disjoint(&other.cpus)
            && self
                .resources
                .iter()
                .all(|r| other.resources.iter().all(|s| !r.conflicts(s)))
    }
    fn verify(&self, pool: &Pool, points: &[PathBuf]) -> Result<()> {
        self.validate()?;
        let root = &pool.root;
        let root_ancestors = ancestors_ids(root)?;
        for r in &self.resources {
            trusted_ancestors(&r.path)?;
            // Deliberately support only a single backing mount and mount
            // namespace in this local primitive. A bind alias has a different
            // mount ID, even when device/inode match; submounts are refused.
            check(
                r.verify_mount()? == pool.mount,
                "resource crosses host admission mount",
            )?;
            no_nested_mount(&r.path, points)?;
            trusted_ancestors(&r.path)?;
            check(
                !root.starts_with(&r.path)
                    && !r.path.starts_with(root)
                    && r.identity != pool.identity
                    && !root_ancestors.contains(&r.identity)
                    && !ancestors_ids(&r.path)?.contains(&pool.identity),
                "job overlaps admission ledger",
            )?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Ticket {
    pool: Identity,
    gate: Identity,
    epoch: Epoch,
    number: u64,
}
fn check_settled_ticket(expected: [u8; 32], settled: [u8; 32]) -> Result<()> {
    check(settled == expected, "different settled reservation")
}

impl Ticket {
    pub(super) fn journal_digest(&self) -> [u8; 32] {
        use sha2::{Digest, Sha256};
        Sha256::new_with_prefix(b"watt-admission-ticket-v1\0")
            .chain_update(self.journal_bytes())
            .finalize()
            .into()
    }
    /// Exact opaque identity for a host recovery record, never a reconstructed
    /// authority token. The journal stores a domain-separated digest of it.
    pub(super) fn journal_bytes(&self) -> [u8; 56] {
        let mut bytes = [0; 56];
        for (i, n) in [self.pool.0, self.pool.1, self.gate.0, self.gate.1]
            .into_iter()
            .enumerate()
        {
            bytes[i * 8..i * 8 + 8].copy_from_slice(&n.to_le_bytes());
        }
        bytes[32..48].copy_from_slice(&self.epoch);
        bytes[48..].copy_from_slice(&self.number.to_le_bytes());
        bytes
    }
}
#[derive(Clone, Debug)]
struct Entry {
    active: bool,
    claim: Claim,
}
/// Retained products consume disk after CPU, memory, process and scratch
/// leases end. A registered store remains protected while its owner is
/// offline. No client operation can reclaim or transfer it.
#[derive(Debug)]
struct Store {
    identity: Identity,
    owner: Option<[u8; 32]>,
    bytes: u64,
}

impl Store {
    fn charge(&mut self, retention: &Retention<'_>, disk: u64) -> Result<()> {
        check(
            self.owner == Some(retention.owner)
                && self.bytes == retention.previous
                && retention.additional <= disk,
            "retained storage grant differs from active claim",
        )?;
        self.bytes = self
            .bytes
            .checked_add(retention.additional)
            .ok_or_else(|| invalid("retained storage overflow"))?;
        Ok(())
    }
}

pub(super) struct Retention<'a> {
    pub(super) root: &'a Path,
    pub(super) owner: [u8; 32],
    pub(super) previous: u64,
    pub(super) additional: u64,
}

#[derive(Debug)]
struct Ledger {
    gate: Identity,
    epoch: Epoch,
    namespace: Identity,
    mount: u64,
    budget: Budget,
    next: u64,
    entries: BTreeMap<u64, Entry>,
    stores: BTreeMap<PathBuf, Store>,
}
impl Ledger {
    fn check_recovery_store(&self, retention: &Retention<'_>) -> Result<()> {
        let store = self
            .stores
            .get(retention.root)
            .ok_or_else(|| invalid("missing retained store at recovery"))?;
        check(
            store.owner == Some(retention.owner)
                && store.bytes == retention.previous
                && retention.additional == 0,
            "different recovery product store",
        )
    }

    fn charge_retention(&mut self, retention: Option<&Retention<'_>>, disk: u64) -> Result<()> {
        if let Some(retention) = retention {
            let store = self
                .stores
                .get_mut(retention.root)
                .ok_or_else(|| invalid("missing retained store at retirement"))?;
            store.charge(retention, disk)?;
        }
        Ok(())
    }

    fn permits(&self, claim: &Claim) -> bool {
        self.stores.iter().all(|(path, store)| {
            claim.resources.iter().all(|resource| {
                resource.identity != store.identity
                    && !resource.path.starts_with(path)
                    && !path.starts_with(&resource.path)
            })
        })
    }

    fn fits<'a>(&self, claims: impl Iterator<Item = &'a Claim>, available: &Available) -> bool {
        let mut cpus = BTreeSet::new();
        let mut memory = 0u64;
        let Some(mut disk) = self
            .stores
            .values()
            .try_fold(0u64, |sum, s| sum.checked_add(s.bytes))
        else {
            return false;
        };
        let mut tasks = 0u64;
        for claim in claims {
            if !claim.cpus.is_subset(&self.budget.cpus)
                || !claim.cpus.is_subset(&available.cpus)
                || !cpus.is_disjoint(&claim.cpus)
            {
                return false;
            }
            cpus.extend(&claim.cpus);
            let Some(m) = memory.checked_add(claim.memory) else {
                return false;
            };
            memory = m;
            let Some(d) = disk.checked_add(claim.disk) else {
                return false;
            };
            disk = d;
            let Some(t) = tasks.checked_add(claim.tasks) else {
                return false;
            };
            tasks = t;
        }
        memory <= self.budget.memory.min(available.memory)
            && disk <= self.budget.disk.min(available.disk)
            && tasks <= self.budget.tasks.min(available.tasks)
    }
    fn ready(&self, number: u64, available: &Available) -> bool {
        let active: Vec<_> = self
            .entries
            .values()
            .filter(|e| e.active)
            .map(|e| &e.claim)
            .collect();
        let future = Available {
            cpus: self.budget.cpus.clone(),
            memory: self.budget.memory,
            disk: self.budget.disk,
            tasks: self.budget.tasks,
        };
        // Rank pending requests in ticket order, distinguishing an actually
        // eligible older request from an older request blocked by a still
        // older resource reservation. Looking only at the active set makes
        // a nominally runnable but blocked middle ticket a global barrier.
        let mut protected: Vec<&Claim> = Vec::new();
        let mut eligible: Vec<&Claim> = Vec::new();
        for (ticket, entry) in self.entries.range(..=number).filter(|(_, e)| !e.active) {
            let current = &entry.claim;
            let fits_now = active.iter().all(|a| a.compatible(current))
                && eligible.iter().all(|a| a.compatible(current))
                && self.fits(
                    active.iter().chain(&eligible).copied().chain([current]),
                    available,
                );
            let preserves_older = protected.iter().all(|older| {
                // Every older future reservation remains protected, even if
                // it is not runnable now. Compatible active AND already-ranked
                // eligible jobs may coexist with that older claim. Reserve
                // their aggregate capacity, not just independent pairs; an
                // eligible claim identical to older is counted only once.
                let remain = active
                    .iter()
                    .chain(&eligible)
                    .copied()
                    .filter(|a| !std::ptr::eq(*a, *older) && a.compatible(older));
                current.compatible(older) && self.fits(remain.chain([current, *older]), &future)
            });
            let ready = fits_now && preserves_older;
            if *ticket == number {
                return ready;
            }
            if ready {
                eligible.push(current);
            }
            // Retained bytes cannot be returned by any active lease.
            // A request larger than the entire remaining disk waits
            // without blocking jobs that could actually run.
            if self.fits([current].into_iter(), &future) {
                protected.push(current);
            }
        }
        false
    }
}

// A compact canonical local ledger. On any invalid/partial data, fail closed.
fn num<T: std::str::FromStr>(s: &str) -> Result<T> {
    s.parse().map_err(|_| invalid("invalid ledger number"))
}
fn cpu_text(cpus: &BTreeSet<u32>) -> String {
    cpus.iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",")
}
fn cpus(s: &str) -> Result<BTreeSet<u32>> {
    s.split(',').map(num).collect()
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
fn unhex(s: &str) -> Result<Vec<u8>> {
    check(
        s.len().is_multiple_of(2) && s.is_ascii(),
        "invalid path encoding",
    )?;
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).map_err(|_| invalid("invalid path encoding")))
        .collect()
}
impl Ledger {
    fn encode(&self) -> String {
        let b = &self.budget;
        let mut text = format!(
            "watt-admission-v{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            // v4 recorded a transient block count. Its uncharged stores
            // remain valid. A positive charge requires the v5 reservation
            // policy, even when another project opens the pool first.
            if self.stores.is_empty() {
                3
            } else if self.stores.values().all(|store| store.bytes == 0) {
                4
            } else {
                5
            },
            self.gate.0,
            self.gate.1,
            hex(&self.epoch),
            self.namespace.0,
            self.namespace.1,
            self.mount,
            cpu_text(&b.cpus),
            b.memory,
            b.disk,
            b.tasks,
            b.jobs,
            self.next
        );
        for (path, store) in &self.stores {
            text.push_str(&format!(
                "store\t{}\t{}\t{}\t{}\t{}\n",
                hex(path.as_os_str().as_bytes()),
                store.identity.0,
                store.identity.1,
                store
                    .owner
                    .map(|owner| hex(&owner))
                    .unwrap_or_else(|| "-".into()),
                store.bytes
            ));
        }
        for (n, e) in &self.entries {
            let c = &e.claim;
            text.push_str(&format!(
                "{}\t{}\t{}\t{}\t{}\t{}",
                n,
                u8::from(e.active),
                cpu_text(&c.cpus),
                c.memory,
                c.disk,
                c.tasks
            ));
            for r in &c.resources {
                let m = match &r.mode {
                    Mode::Write => "w",
                    Mode::PrivateWrite => "p",
                    Mode::Read(pin) => pin,
                };
                text.push_str(&format!(
                    "\t{}:{}:{}:{}",
                    m,
                    r.identity.0,
                    r.identity.1,
                    hex(r.path.as_os_str().as_bytes())
                ));
            }
            text.push('\n');
        }
        text
    }
    fn decode(text: &str) -> Result<Self> {
        let mut lines = text.lines();
        let head: Vec<_> = lines
            .next()
            .ok_or_else(|| invalid("missing ledger"))?
            .split('\t')
            .collect();
        let ["watt-admission-v3" | "watt-admission-v4" | "watt-admission-v5", dev, ino, epoch, nsdev, nsino, mount, c, m, d, t, j, n] =
            head[..]
        else {
            return Err(invalid("invalid ledger header"));
        };
        let mut ledger = Self {
            gate: (num(dev)?, num(ino)?),
            epoch: unhex(epoch)?
                .try_into()
                .map_err(|_| invalid("invalid ledger epoch"))?,
            namespace: (num(nsdev)?, num(nsino)?),
            mount: num(mount)?,
            budget: Budget {
                cpus: cpus(c)?,
                memory: num(m)?,
                disk: num(d)?,
                tasks: num(t)?,
                jobs: num(j)?,
            },
            next: num(n)?,
            entries: BTreeMap::new(),
            stores: BTreeMap::new(),
        };
        for line in lines {
            let fields: Vec<_> = line.split('\t').collect();
            if let ["store", path, dev, ino, owner, bytes] = fields[..] {
                let root = PathBuf::from(OsString::from_vec(unhex(path)?));
                let identity = (num(dev)?, num(ino)?);
                let bytes = num(bytes)?;
                let owner = if owner == "-" {
                    check(bytes == 0, "unowned retained disk charge")?;
                    None
                } else {
                    Some(
                        unhex(owner)?
                            .try_into()
                            .map_err(|_| invalid("invalid retained owner"))?,
                    )
                };
                check(
                    root.is_absolute()
                        && ledger.stores.iter().all(|(other, store)| {
                            !root.starts_with(other)
                                && !other.starts_with(&root)
                                && store.identity != identity
                        }),
                    "overlapping retained store",
                )?;
                ledger.stores.insert(
                    root,
                    Store {
                        identity,
                        owner,
                        bytes,
                    },
                );
                continue;
            }
            let [n, active, c, m, d, t, ref tail @ ..] = fields[..] else {
                return Err(invalid("invalid ledger entry"));
            };
            let number: u64 = num(n)?;
            let mut resources = Vec::new();
            for field in tail {
                let f: Vec<_> = field.split(':').collect();
                let [mode, dev, ino, path] = f[..] else {
                    return Err(invalid("invalid ledger resource"));
                };
                let mode = if mode == "w" {
                    Mode::Write
                } else if mode == "p" {
                    Mode::PrivateWrite
                } else {
                    check(sealed_digest(mode), "invalid seal")?;
                    Mode::Read(mode.into())
                };
                let path = PathBuf::from(OsString::from_vec(unhex(path)?));
                check(path.is_absolute(), "relative ledger resource")?;
                resources.push(Resource {
                    path,
                    identity: (num(dev)?, num(ino)?),
                    mode,
                });
            }
            let claim = Claim {
                cpus: cpus(c)?,
                memory: num(m)?,
                disk: num(d)?,
                tasks: num(t)?,
                resources,
            };
            claim.validate()?;
            let active = match active {
                "0" => false,
                "1" => true,
                _ => return Err(invalid("invalid active flag")),
            };
            check(
                number > 0
                    && number < ledger.next
                    && ledger
                        .entries
                        .insert(number, Entry { active, claim })
                        .is_none(),
                "duplicate/invalid ticket",
            )?;
        }
        check(
            ledger.next > 0
                && ledger.budget.tasks > 0
                && ledger.entries.len() <= ledger.budget.jobs
                && ledger.encode() == text,
            "invalid or noncanonical admission ledger",
        )?;
        let active: Vec<_> = ledger
            .entries
            .values()
            .filter(|e| e.active)
            .map(|e| &e.claim)
            .collect();
        let limit = Available {
            cpus: ledger.budget.cpus.clone(),
            memory: ledger.budget.memory,
            disk: ledger.budget.disk,
            tasks: ledger.budget.tasks,
        };
        check(
            ledger.entries.values().all(|e| {
                ledger.permits(&e.claim)
                    && e.claim.cpus.is_subset(&limit.cpus)
                    && e.claim.memory <= limit.memory
                    && e.claim.disk <= limit.disk
                    && e.claim.tasks <= limit.tasks
            }) && ledger.fits(active.iter().copied(), &limit)
                && active
                    .iter()
                    .enumerate()
                    .all(|(i, a)| active[..i].iter().all(|b| a.compatible(b))),
            "conflicting or over-budget durable ledger",
        )?;
        Ok(ledger)
    }
}

// Only tests carry a fault flag shared across clones. Both builds use
// the same pin and directory sync when the operation is allowed.
#[derive(Clone, Debug, Default)]
struct SyncState {
    #[cfg(test)]
    fail: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

fn pin_sync_root(pool: &Pool) -> Result<(File, fs::Metadata)> {
    checked_pin(&pool.root, Some(pool.identity))
}

#[cfg(not(test))]
use self::pin_sync_root as prepare_sync;

#[cfg(test)]
fn prepare_sync(pool: &Pool) -> Result<(File, fs::Metadata)> {
    if pool._sync.fail.load(std::sync::atomic::Ordering::Acquire) {
        return Err(io::Error::other("injected ledger directory sync failure"));
    }
    pin_sync_root(pool)
}

/// All cooperating worktrees use one canonical host-private directory. The
/// operator must keep this directory and its ancestors protected; the caller's
/// environment or project path must not select a different ledger per job.
#[derive(Clone, Debug)]
pub struct Pool {
    root: PathBuf,
    identity: Identity,
    gate: Option<Identity>,
    epoch: Option<Epoch>,
    namespace: Identity,
    mount: u64,
    budget: Budget,
    _sync: SyncState,
}
impl Pool {
    #[cfg(test)]
    pub(super) fn inject_sync_failure(&self, fail: bool) {
        self._sync
            .fail
            .store(fail, std::sync::atomic::Ordering::Release);
    }
    pub(super) fn journal_epoch_bytes(&self) -> Result<[u8; 56]> {
        Ok(Ticket {
            pool: self.identity,
            gate: self.gate.ok_or_else(|| invalid("missing admission gate"))?,
            epoch: self
                .epoch
                .ok_or_else(|| invalid("missing admission epoch"))?,
            number: 0,
        }
        .journal_bytes())
    }
    // A terminal record is inconsistent if the original epoch still
    // charges its ticket. Recheck the live gate and ledger without minting
    // authority from the journal or changing any reservation.
    pub(super) fn check_retired(&self, tickets: &BTreeSet<[u8; 32]>) -> Result<()> {
        self.transaction(|ledger| {
            for number in ledger.entries.keys() {
                let ticket = Ticket {
                    pool: self.identity,
                    gate: ledger.gate,
                    epoch: ledger.epoch,
                    number: *number,
                };
                check(
                    !tickets.contains(&ticket.journal_digest()),
                    "historical reservation remains in ledger",
                )?;
            }
            // An earlier retirement may have renamed the ledger and
            // failed its directory sync. Visible absence alone is not a
            // durable release. Confirm it under the same ledger gate.
            self.sync_root()
        })
    }

    /// Reconcile an external supervisor observation against this epoch.
    /// No matching digest creates a Lease or conveys release authority.
    pub(super) fn confirm_active(&self, digest: [u8; 32], claim: &Claim) -> Result<()> {
        self.transaction(|ledger| {
            self.recovery_ticket(ledger, digest, claim)?;
            self.sync_root()
        })
    }

    fn recovery_ticket(&self, ledger: &Ledger, digest: [u8; 32], claim: &Claim) -> Result<u64> {
        let mut matching = ledger.entries.iter().filter(|(number, _)| {
            Ticket {
                pool: self.identity,
                gate: ledger.gate,
                epoch: ledger.epoch,
                number: **number,
            }
            .journal_digest()
                == digest
        });
        let (number, entry) = matching
            .next()
            .ok_or_else(|| invalid("missing or different active recovery claim"))?;
        check(
            entry.active && entry.claim == *claim && matching.next().is_none(),
            "missing or different active recovery claim",
        )?;
        claim.verify(self, &self.mount_view()?)?;
        Ok(*number)
    }

    // The journal owns the recovery-only retirement proof and the final
    // archive authorization. Never reconstruct a reusable Lease from a hash.
    pub(super) fn settle_loss(
        &self,
        ticket: [u8; 32],
        claim: &Claim,
        retention: Retention<'_>,
        publish: impl FnOnce(&dyn Fn() -> Result<()>) -> Result<super::journal::LossProof>,
    ) -> Result<()> {
        self.confirm_active(ticket, claim)?;
        // Hash outside the ledger gate. Hold every input inode until
        // settlement, including both members of a sealed saved Test.
        let (reads, work, profiles) = claim.recovery_resources()?;
        let mut inputs = Vec::with_capacity(reads.len());
        for (index, resource) in reads.iter().enumerate() {
            inputs.push(resource.pin_recovery_read(index == 0)?);
        }
        self.transaction(|ledger| {
            let number = self.recovery_ticket(ledger, ticket, claim)?;
            ledger.check_recovery_store(&retention)?;
            let original = ledger.encode();
            let ledger_file = pin_path(&self.root.join("ledger"))?;
            let ledger_id = id(&ledger_file.metadata()?);
            let verify = || {
                let gate = fs::symlink_metadata(self.root.join("gate"))?;
                control(&gate)?;
                check(
                    private_directory(&self.root)? == self.identity
                        && Some(id(&gate)) == self.gate
                        && id(&fs::symlink_metadata(self.root.join("ledger"))?) == ledger_id
                        && self.load()?.encode() == original,
                    "ledger changed during recovery",
                )?;
                claim.verify(self, &self.mount_view()?)?;
                for (index, (fd, metadata)) in inputs.iter().enumerate() {
                    let current = fd.metadata()?;
                    check(
                        same_meta(&current, metadata)
                            && current.len() == metadata.len()
                            && current.nlink() == 1
                            && current.ctime() == metadata.ctime()
                            && current.ctime_nsec() == metadata.ctime_nsec()
                            && current.mtime() == metadata.mtime()
                            && current.mtime_nsec() == metadata.mtime_nsec(),
                        if index == 0 {
                            "recovery compiler changed during verification"
                        } else {
                            "recovery module changed during verification"
                        },
                    )?;
                }
                for resource in [work, profiles] {
                    let dir = File::open(descriptor(&pin_path(&resource.path)?))?;
                    check(
                        resource.mode == Mode::PrivateWrite
                            && id(&dir.metadata()?) == resource.identity
                            && fs::read_dir(descriptor(&dir))?.next().is_none(),
                        "unarchived recovery directory",
                    )?;
                    dir.sync_all()?;
                }
                Ok(())
            };
            verify()?;
            check_settled_ticket(ticket, publish(&verify)?.ticket())?;
            ledger.entries.remove(&number);
            Ok(())
        })
    }

    pub(super) fn journal_root(&self) -> &Path {
        &self.root
    }

    pub(super) fn mount_id(&self) -> u64 {
        self.mount
    }

    pub(super) fn disk_budget(&self) -> u64 {
        self.budget.disk
    }

    pub(super) fn check_epoch(&self, expected: &str) -> Result<()> {
        check(
            self.epoch
                .as_ref()
                .is_some_and(|epoch| hex(epoch) == expected),
            "host admission epoch differs",
        )
    }

    /// Explicit operator provisioning. Never use an existing directory, even
    /// if both durable control files are absent. An incomplete new directory
    /// is retained on error and cannot be reopened as a new epoch.
    pub fn initialize_new(root: &Path, budget: Budget) -> Result<Self> {
        check(
            !budget.cpus.is_empty()
                && budget.memory > 0
                && budget.disk > 0
                && budget.tasks > 0
                && budget.jobs > 0,
            "invalid admission budget",
        )?;
        trusted_ancestors(root)?;
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).create(root)?;
        let mut pool = Self::checked(root, budget)?;
        let (gate, created) = pool.lock(true, LOCK_WAIT)?;
        check(created, "new admission gate already exists")?;
        pool.gate = Some(id(&gate.metadata()?));
        pool.epoch = Some(new_epoch()?);
        pool.initialize_locked(gate)
    }
    fn initialize_locked(self, gate: File) -> Result<Self> {
        check(
            matches!(fs::symlink_metadata(self.root.join("ledger")),Err(e) if e.kind()==io::ErrorKind::NotFound),
            "new admission ledger already exists",
        )?;
        self.store(&Ledger {
            gate: self.gate.unwrap(),
            epoch: self.epoch.unwrap(),
            namespace: self.namespace,
            mount: self.mount,
            budget: self.budget.clone(),
            next: 1,
            entries: BTreeMap::new(),
            stores: BTreeMap::new(),
        })?;
        self.load()?;
        drop(gate);
        Ok(self)
    }
    /// Reopen only an already-provisioned epoch. Missing or damaged controls
    /// are never interpreted as an empty pool, even after a controller crash.
    pub fn open(root: &Path, budget: Budget) -> Result<Self> {
        let mut pool = Self::checked(root, budget)?;
        let (gate, _) = pool.lock(false, LOCK_WAIT)?;
        pool.gate = Some(id(&gate.metadata()?));
        pool.epoch = Some(pool.load()?.epoch);
        drop(gate);
        Ok(pool)
    }
    fn checked(root: &Path, budget: Budget) -> Result<Self> {
        check(
            !budget.cpus.is_empty()
                && budget.memory > 0
                && budget.disk > 0
                && budget.tasks > 0
                && budget.jobs > 0,
            "invalid admission budget",
        )?;
        trusted_ancestors(root)?;
        let identity = private_directory(root)?;
        let pool = Self {
            root: root.to_owned(),
            identity,
            gate: None,
            epoch: None,
            namespace: namespace_id()?,
            mount: mount_probe(root, identity)?.1,
            budget,
            _sync: SyncState::default(),
        };
        pool.mount_view()?;
        Ok(pool)
    }
    fn mount_view(&self) -> Result<Vec<PathBuf>> {
        let (pinned, mount) = mount_probe(&self.root, self.identity)?;
        check(
            namespace_id()? == self.namespace
                && mount == self.mount
                && pinned.is_dir()
                && pinned.uid() == uid()?
                && pinned.mode() & 0o777 == 0o700,
            "admission mount namespace or root changed",
        )?;
        let points = mountpoints()?;
        no_nested_mount(&self.root, &points)?;
        Ok(points)
    }
    pub(super) fn retention_identity(&self, path: &Path) -> Result<Identity> {
        trusted_ancestors(path)?;
        let identity = private_directory(path)?;
        check(
            mount_probe(path, identity)?.1 == self.mount,
            "retained store crosses admission mount",
        )?;
        no_nested_mount(path, &self.mount_view()?)?;
        Ok(identity)
    }

    fn confirm_store(&self, store: &Store, identity: Identity) -> Result<()> {
        check(
            store.identity == identity,
            "retained store identity differs",
        )?;
        self.sync_root()
    }
    pub(super) fn protect_store(&self, root: &Path) -> Result<()> {
        self.transaction(|ledger| {
            let identity = self.retention_identity(root)?;
            if let Some(store) = ledger.stores.get(root) {
                return self.confirm_store(store, identity);
            }
            check(
                !root.starts_with(&self.root)
                    && !self.root.starts_with(root)
                    && ledger.stores.iter().all(|(other, store)| {
                        !root.starts_with(other)
                            && !other.starts_with(root)
                            && store.identity != identity
                    })
                    && fs::read_dir(root)?.next().is_none(),
                "expected a disjoint empty retained store",
            )?;
            ledger.stores.insert(
                root.into(),
                Store {
                    identity,
                    owner: None,
                    bytes: 0,
                },
            );
            check(
                ledger
                    .entries
                    .values()
                    .all(|entry| ledger.permits(&entry.claim)),
                "retained store overlaps a pending or active job",
            )
        })
    }

    /// Reopen is a lookup only. In particular, a rejected path must never
    /// turn into a live ledger dependency for the other projects.
    pub(super) fn bound_store(&self, root: &Path) -> Result<([u8; 32], u64)> {
        self.transaction(|ledger| {
            let store = ledger
                .stores
                .get(root)
                .ok_or_else(|| invalid("unregistered retained store"))?;
            let owner = store
                .owner
                .ok_or_else(|| invalid("unbound retained store"))?;
            // load() has revalidated every recorded inode under this gate.
            self.sync_root()?;
            Ok((owner, store.bytes))
        })
    }

    pub(super) fn bind_store(&self, root: &Path, owner: [u8; 32], bytes: u64) -> Result<()> {
        self.transaction(|ledger| {
            let store = ledger
                .stores
                .get_mut(root)
                .ok_or_else(|| invalid("unregistered retained store"))?;
            check(
                store.bytes == bytes,
                "retained disk charge differs from journal",
            )?;
            match store.owner {
                Some(bound) => {
                    check(bound == owner, "retained store belongs to another project")?;
                    self.sync_root()
                }
                None => {
                    check(
                        bytes == 0 && fs::read_dir(root)?.next().is_none(),
                        "cannot adopt existing retained products",
                    )?;
                    store.owner = Some(owner);
                    Ok(())
                }
            }
        })
    }

    fn lock(&self, initialize: bool, wait: std::time::Duration) -> Result<(File, bool)> {
        trusted_ancestors(&self.root)?;
        self.mount_view()?;
        self.lock_after_mount(initialize, wait)
    }
    fn lock_after_mount(
        &self,
        initialize: bool,
        wait: std::time::Duration,
    ) -> Result<(File, bool)> {
        check(
            private_directory(&self.root)? == self.identity,
            "admission directory changed",
        )?;
        self.lock_gate(initialize, wait)
    }
    fn lock_gate(&self, initialize: bool, wait: std::time::Duration) -> Result<(File, bool)> {
        let p = self.root.join("gate");
        // Exclusive creation avoids following an existing link. Reopen only
        // after checking the inode and control-file mode; recheck after lock.
        let existing = || -> Result<File> {
            let m = fs::symlink_metadata(&p)?;
            control(&m)?;
            let f = OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(no_follow()? | O_NONBLOCK)
                .open(&p)?;
            let opened = f.metadata()?;
            control(&opened)?;
            check(same_meta(&opened, &m), "admission gate changed")?;
            Ok(f)
        };
        let (f, created) = if initialize {
            match OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&p)
            {
                Ok(f) => (f, true),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (existing()?, false),
                Err(e) => return Err(e),
            }
        } else {
            (existing()?, false)
        };
        control(&f.metadata()?)?;
        Self::wait_for_gate(&f, wait)?;
        let m = fs::symlink_metadata(&p)?;
        control(&m)?;
        check(
            id(&m) == id(&f.metadata()?)
                && private_directory(&self.root)? == self.identity
                && self.gate.is_none_or(|expected| expected == id(&m)),
            "admission gate changed",
        )?;
        Ok((f, created))
    }
    fn wait_for_gate(f: &File, wait: std::time::Duration) -> Result<()> {
        let start = std::time::Instant::now();
        loop {
            match f.try_lock() {
                Ok(()) => return Ok(()),
                Err(std::fs::TryLockError::WouldBlock) => {
                    if start.elapsed() >= wait {
                        return Err(io::Error::new(
                            io::ErrorKind::WouldBlock,
                            "admission transaction lock busy",
                        ));
                    }
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                Err(std::fs::TryLockError::Error(e)) => return Err(e),
            }
        }
    }
    fn load(&self) -> Result<Ledger> {
        let p = self.root.join("ledger");
        let m = fs::symlink_metadata(&p)?;
        control(&m)?;
        let f = OpenOptions::new()
            .read(true)
            .custom_flags(no_follow()? | O_NONBLOCK)
            .open(&p)?;
        let opened = f.metadata()?;
        control(&opened)?;
        check(same_meta(&opened, &m), "ledger changed")?;
        let mut text = String::new();
        f.take(MAX_LEDGER + 1).read_to_string(&mut text)?;
        check(
            text.len() as u64 <= MAX_LEDGER,
            "admission ledger too large",
        )?;
        let ledger = Ledger::decode(&text)?;
        check(
            ledger.budget == self.budget
                && self.gate == Some(ledger.gate)
                && self.epoch.is_none_or(|epoch| epoch == ledger.epoch)
                && self.namespace == ledger.namespace
                && self.mount == ledger.mount,
            "host admission policy, epoch, mount or gate identity differs",
        )?;
        for (path, store) in &ledger.stores {
            check(
                self.retention_identity(path)? == store.identity,
                "retained store changed",
            )?;
        }
        Ok(ledger)
    }
    fn store(&self, ledger: &Ledger) -> Result<()> {
        let text = ledger.encode();
        check(
            text.len() as u64 <= MAX_LEDGER,
            "admission ledger too large",
        )?;
        let (temp, mut file) = (0..1000)
            .find_map(|n| {
                let p = self.root.join(format!("stage-{}-{n}", std::process::id()));
                match OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(&p)
                {
                    Ok(f) => Some(Ok((p, f))),
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => None,
                    Err(e) => Some(Err(e)),
                }
            })
            .ok_or_else(|| invalid("cannot reserve admission ledger"))??;
        let result = (|| {
            use std::os::unix::fs::PermissionsExt;
            // Creation modes are masked, even when replacing a previously
            // usable ledger. Correct only the descriptor we just created.
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
            let meta = file.metadata()?;
            control(&meta)?;
            let mut observed = Vec::new();
            File::open(descriptor(&file))?
                .take(MAX_LEDGER + 1)
                .read_to_end(&mut observed)?;
            let named = fs::symlink_metadata(&temp)?;
            control(&named)?;
            check(
                same_meta(&meta, &named)
                    && named.len() == text.len() as u64
                    && observed == text.as_bytes()
                    && private_directory(&self.root)? == self.identity,
                "staged admission ledger changed",
            )?;
            fs::rename(&temp, self.root.join("ledger"))?;
            self.sync_root()
                .map_err(|e| io::Error::other(Published(e)))?;
            Ok(())
        })();
        if result.is_err() {
            if let (Ok(opened), Ok(named)) = (file.metadata(), fs::symlink_metadata(&temp)) {
                if id(&opened) == id(&named) {
                    let _ = fs::remove_file(temp);
                }
            }
        }
        result
    }
    fn sync_root(&self) -> Result<()> {
        let (pinned, meta) = prepare_sync(self)?;
        Self::sync_pinned_directory(&pinned, &meta)
    }
    fn sync_pinned_directory(pinned: &File, meta: &fs::Metadata) -> Result<()> {
        check(meta.is_dir(), "admission root not a directory")?;
        // Reopen only the already-pinned directory, never a pathname
        // which could have been replaced by a FIFO/device.
        let directory = File::open(descriptor(pinned))?;
        check(
            same_meta(&directory.metadata()?, meta),
            "admission directory changed opening for sync",
        )?;
        directory.sync_all()?;
        Ok(())
    }
    fn transaction<T>(&self, action: impl FnOnce(&mut Ledger) -> Result<T>) -> Result<T> {
        self.transaction_with(LOCK_WAIT, action)
    }
    fn transaction_with<T>(
        &self,
        wait: std::time::Duration,
        action: impl FnOnce(&mut Ledger) -> Result<T>,
    ) -> Result<T> {
        let _gate = self.lock(false, wait)?;
        let mut ledger = self.load()?;
        let before = ledger.encode();
        let answer = action(&mut ledger)?;
        if ledger.encode() != before {
            self.store(&ledger)?;
        }
        Ok(answer)
    }
    fn ticket(&self, ticket: Ticket) -> Result<u64> {
        check(
            ticket.pool == self.identity
                && Some(ticket.gate) == self.gate
                && Some(ticket.epoch) == self.epoch,
            "ticket belongs to another host ledger epoch",
        )?;
        Ok(ticket.number)
    }
    pub fn same_epoch(&self, other: &Self) -> bool {
        self.identity == other.identity
            && self.gate == other.gate
            && self.epoch == other.epoch
            && self.namespace == other.namespace
            && self.mount == other.mount
    }
    pub fn submit(&self, claim: Claim) -> Result<Ticket> {
        self.transaction(|l| {
            claim.verify(self, &self.mount_view()?)?;
            check(l.permits(&claim), "job overlaps retained storage")?;
            check(
                l.entries.len() < l.budget.jobs
                    && claim.cpus.is_subset(&l.budget.cpus)
                    && claim.memory <= l.budget.memory
                    && claim.disk <= l.budget.disk
                    && claim.tasks <= l.budget.tasks,
                "request exceeds host policy",
            )?;
            let number = l.next;
            l.next = l
                .next
                .checked_add(1)
                .ok_or_else(|| invalid("ticket exhausted"))?;
            l.entries.insert(
                number,
                Entry {
                    active: false,
                    claim,
                },
            );
            Ok(Ticket {
                pool: self.identity,
                gate: l.gate,
                epoch: l.epoch,
                number,
            })
        })
    }
    pub fn try_start(&self, ticket: Ticket, available: &Available) -> Result<Option<Lease>> {
        self.try_start_with(ticket, available, LOCK_WAIT, || Ok(()))
    }
    pub fn try_start_now(&self, ticket: Ticket, available: &Available) -> Result<Option<Lease>> {
        self.try_start_with(ticket, available, std::time::Duration::ZERO, || Ok(()))
    }
    pub(super) fn try_start_with(
        &self,
        ticket: Ticket,
        available: &Available,
        wait: std::time::Duration,
        before_activation: impl FnOnce() -> Result<()>,
    ) -> Result<Option<Lease>> {
        let n = self.ticket(ticket)?;
        let granted = self.transaction_with(wait, |l| {
            let e = l.entries.get(&n).ok_or_else(|| invalid("unknown ticket"))?;
            check(!e.active, "ticket already active")?;
            let points = self.mount_view()?;
            e.claim.verify(self, &points)?;
            // A moved/replaced active root cannot become an untracked writer
            // via a different spelling. Only explicit post-reap release may
            // clear a drifted active record; cancellation remains available.
            for active in l.entries.values().filter(|entry| entry.active) {
                active.claim.verify(self, &points)?;
            }
            if !l.ready(n, available) {
                return Ok(false);
            }
            // Only a ready job needs the durable handoff marker. Commit
            // it before an active row can become visible in the ledger.
            before_activation()?;
            l.entries.get_mut(&n).unwrap().active = true;
            Ok(true)
        })?;
        Ok(granted.then(|| Lease {
            pool: self.clone(),
            ticket,
            released: false,
        }))
    }
    /// Cancel only a not-yet-started job. A running job must first be reaped.
    pub fn cancel(&self, ticket: Ticket) -> Result<()> {
        self.cancel_with(ticket, LOCK_WAIT)
    }
    /// A maintenance tick never waits for a contended ledger gate.
    pub fn cancel_now(&self, ticket: Ticket) -> Result<()> {
        self.cancel_with(ticket, std::time::Duration::ZERO)
    }
    fn cancel_with(&self, ticket: Ticket, wait: std::time::Duration) -> Result<()> {
        let n = self.ticket(ticket)?;
        self.transaction_with(wait, |l| {
            match l.entries.get(&n) {
                Some(e) if !e.active => {
                    l.entries.remove(&n);
                    Ok(())
                }
                // Failed post-rename sync can commit cancellation without
                // returning success. Retry the same epoch ticket's durability.
                None if n > 0 && n < l.next => self.sync_root(),
                _ => Err(invalid("cannot cancel active/unknown reservation")),
            }
        })
    }
}
/// Intentionally does not release on Drop: loss of a controller cannot prove
/// its child tree exited. A lost active record blocks resources until verified
/// operator recovery; a future service may attach a process-tree reaper.
pub struct Lease {
    pool: Pool,
    ticket: Ticket,
    released: bool,
}
impl Lease {
    // A generation supervisor may proceed only with the same issued
    // ticket and exact live claim. Recheck under the ledger gate, including
    // during the final retirement mutation. An absent ticket is ambiguous
    // on this path and cannot authorize publication.
    pub(super) fn with_worker(
        &self,
        ticket: [u8; 32],
        claim: &Claim,
        operation: impl FnOnce() -> Result<bool>,
    ) -> Result<()> {
        self.with_retention(ticket, claim, None, operation)
    }

    pub(super) fn with_retention(
        &self,
        ticket: [u8; 32],
        claim: &Claim,
        retention: Option<Retention<'_>>,
        operation: impl FnOnce() -> Result<bool>,
    ) -> Result<()> {
        check(
            !self.released && self.ticket.journal_digest() == ticket,
            "different generation lease",
        )?;
        let n = self.pool.ticket(self.ticket)?;
        self.pool.transaction(|ledger| {
            check(
                ledger
                    .entries
                    .get(&n)
                    .is_some_and(|entry| entry.active && entry.claim == *claim),
                "active generation claim differs",
            )?;
            claim.verify(&self.pool, &self.pool.mount_view()?)?;
            ledger.charge_retention(retention.as_ref(), claim.disk)?;
            // The final authority check and journal commit run with this
            // exact claim locked. An error keeps the reservation intact.
            if operation()? {
                ledger.entries.remove(&n);
            } else {
                check(retention.is_none(), "retention requires retirement")?;
            }
            Ok(())
        })
    }

    /// Call only after the actual owned process tree has been stopped/reaped
    /// and all writes and private profile flushes have ended.
    pub fn release(&mut self) -> Result<()> {
        self.release_with(LOCK_WAIT)
    }
    /// Same exact lease and proof, but do not wait on a busy ledger gate.
    pub fn release_now(&mut self) -> Result<()> {
        self.release_with(std::time::Duration::ZERO)
    }
    fn release_with(&mut self, wait: std::time::Duration) -> Result<()> {
        if self.released {
            return Ok(());
        }
        let n = self.pool.ticket(self.ticket)?;
        self.pool.transaction_with(wait, |l| {
            match l.entries.get(&n) {
                Some(e) if e.active => {
                    l.entries.remove(&n);
                    Ok(())
                }
                // A failed post-rename sync may leave retirement committed.
                // An exact Lease was issued only for a started ticket in this
                // epoch, and ticket numbers are never reused in that epoch.
                None if n < l.next => self.pool.sync_root(),
                _ => Err(invalid("unknown active reservation")),
            }
        })?;
        // No error, including WouldBlock, consumes or marks the lease. The
        // owner can retry after contention with the same exact token.
        self.released = true;
        Ok(())
    }
}

#[cfg(test)]
#[path = "../../tests/unit/build_admission.rs"]
mod tests;
