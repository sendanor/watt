//! Host-local admission for cooperating trusted build-tool controllers.
//!
//! The ledger lock protects only short admission transactions, never the
//! subprocess lifetime. Active reservations are durable until the controller
//! confirms its process tree has stopped. A controller crash therefore fails
//! closed instead of silently admitting a conflicting writer over an orphan.
//! This is not a sandbox: operators must route all competing jobs on the host
//! through the same private ledger and verify artifact seals before submission.
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

const MAX_LEDGER: u64 = 4 << 20;
type Result<T> = io::Result<T>;
type Identity = (u64, u64);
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
fn trusted_ancestors(path: &Path) -> Result<()> {
    let uid = uid()?;
    let map = fs::read_to_string("/proc/self/uid_map")?;
    let ids = map
        .split_whitespace()
        .map(str::parse::<u32>)
        .collect::<std::result::Result<Vec<_>, _>>();
    let mapped = matches!(ids.as_deref(),Ok([inside,outside,1]) if *inside==uid && (*outside==0 || *outside==uid));
    let anchor = if mapped {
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
        Some((home, overflow))
    } else {
        None
    };
    for parent in path.ancestors().skip(1) {
        let m = fs::symlink_metadata(parent)?;
        let allowed = m.uid() == 0
            || m.uid() == uid
            || anchor.as_ref().is_some_and(|(home, overflow)| {
                home != parent && home.starts_with(parent) && m.uid() == *overflow
            });
        check(
            m.is_dir() && allowed && (m.mode() & 0o022 == 0 || m.mode() & 0o1000 != 0),
            "untrusted admission ancestor",
        )?;
    }
    Ok(())
}
fn control(meta: &fs::Metadata) -> Result<()> {
    check(
        meta.is_file() && meta.uid() == uid()? && meta.mode() & 0o777 == 0o600 && meta.nlink() == 1,
        "invalid admission control file",
    )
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
    pub jobs: usize,
}

/// A new host observation, made by the trusted coordinator, not a job request.
/// Memory/disk are remaining admission capacity after the operator's safety
/// floors and unrelated reservations; using observed free bytes is conservative.
#[derive(Clone, Debug)]
pub struct Available {
    pub cpus: BTreeSet<u32>,
    pub memory: u64,
    pub disk: u64,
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
    fn new(path: &Path, mode: Mode) -> Result<Self> {
        let meta = physical(path)?;
        let owner = uid()?;
        match &mode {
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
            Mode::PrivateWrite => {
                private_directory(path)?;
            }
        }
        Ok(Self {
            path: path.to_owned(),
            identity: id(&meta),
            mode,
        })
    }
    fn verify(&self) -> Result<()> {
        check(
            Self::new(&self.path, self.mode.clone())? == *self,
            "resource identity changed",
        )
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
            resources,
        };
        claim.validate()?;
        Ok(claim)
    }
    fn validate(&self) -> Result<()> {
        check(
            !self.cpus.is_empty() && self.memory > 0 && self.disk > 0 && self.resources.len() >= 3,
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
    fn verify(&self, root: &Path) -> Result<()> {
        self.validate()?;
        for r in &self.resources {
            r.verify()?;
            check(
                !root.starts_with(&r.path) && !r.path.starts_with(root),
                "job overlaps admission ledger",
            )?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Ticket {
    pool: Identity,
    number: u64,
}
#[derive(Clone, Debug)]
struct Entry {
    active: bool,
    claim: Claim,
}
#[derive(Debug)]
struct Ledger {
    gate: Identity,
    budget: Budget,
    next: u64,
    entries: BTreeMap<u64, Entry>,
}
impl Ledger {
    fn fits<'a>(&self, claims: impl Iterator<Item = &'a Claim>, available: &Available) -> bool {
        let mut cpus = BTreeSet::new();
        let mut memory = 0u64;
        let mut disk = 0u64;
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
        }
        memory <= self.budget.memory.min(available.memory)
            && disk <= self.budget.disk.min(available.disk)
    }
    fn ready(&self, number: u64, available: &Available) -> bool {
        let current = &self.entries[&number].claim;
        let active: Vec<_> = self
            .entries
            .values()
            .filter(|e| e.active)
            .map(|e| &e.claim)
            .collect();
        if active.iter().any(|e| !e.compatible(current))
            || !self.fits(active.iter().copied().chain([current]), available)
        {
            return false;
        }
        for (_, older) in self.entries.range(..number).filter(|(_, e)| !e.active) {
            // Never leapfrog a runnable earlier job. A blocked job may be
            // passed only by a job which can coexist with it after release;
            // later admissions cannot consume its CPU or mutable resources.
            if active.iter().all(|a| a.compatible(&older.claim))
                && self.fits(active.iter().copied().chain([&older.claim]), available)
            {
                return false;
            }
            let future = Available {
                cpus: self.budget.cpus.clone(),
                memory: self.budget.memory,
                disk: self.budget.disk,
            };
            if !current.compatible(&older.claim)
                || !self.fits([current, &older.claim].into_iter(), &future)
            {
                return false;
            }
            // Include already active jobs which are compatible with the older
            // request; these need not end for the older to become runnable.
            let remain = active
                .iter()
                .copied()
                .filter(|a| a.compatible(&older.claim));
            if !self.fits(remain.chain([current, &older.claim]), &future) {
                return false;
            }
        }
        true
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
    check(s.len() % 2 == 0 && s.is_ascii(), "invalid path encoding")?;
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).map_err(|_| invalid("invalid path encoding")))
        .collect()
}
impl Ledger {
    fn encode(&self) -> String {
        let b = &self.budget;
        let mut text = format!(
            "watt-admission-v1\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            self.gate.0,
            self.gate.1,
            cpu_text(&b.cpus),
            b.memory,
            b.disk,
            b.jobs,
            self.next
        );
        for (n, e) in &self.entries {
            let c = &e.claim;
            text.push_str(&format!(
                "{}\t{}\t{}\t{}\t{}",
                n,
                u8::from(e.active),
                cpu_text(&c.cpus),
                c.memory,
                c.disk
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
        let ["watt-admission-v1", dev, ino, c, m, d, j, n] = head[..] else {
            return Err(invalid("invalid ledger header"));
        };
        let mut ledger = Self {
            gate: (num(dev)?, num(ino)?),
            budget: Budget {
                cpus: cpus(c)?,
                memory: num(m)?,
                disk: num(d)?,
                jobs: num(j)?,
            },
            next: num(n)?,
            entries: BTreeMap::new(),
        };
        for line in lines {
            let fields: Vec<_> = line.split('\t').collect();
            let [n, active, c, m, d, ref tail @ ..] = fields[..] else {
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
        };
        check(
            ledger.entries.values().all(|e| {
                e.claim.cpus.is_subset(&limit.cpus)
                    && e.claim.memory <= limit.memory
                    && e.claim.disk <= limit.disk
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

/// All cooperating worktrees use one canonical host-private directory. The
/// operator must keep this directory and its ancestors protected; the caller's
/// environment or project path must not select a different ledger per job.
#[derive(Clone, Debug)]
pub struct Pool {
    root: PathBuf,
    identity: Identity,
    gate: Option<Identity>,
    budget: Budget,
}
impl Pool {
    pub fn open(root: &Path, budget: Budget) -> Result<Self> {
        check(
            !budget.cpus.is_empty() && budget.memory > 0 && budget.disk > 0 && budget.jobs > 0,
            "invalid admission budget",
        )?;
        trusted_ancestors(root)?;
        let mut pool = Self {
            root: root.to_owned(),
            identity: private_directory(root)?,
            gate: None,
            budget,
        };
        let initialize = match fs::symlink_metadata(root.join("ledger")) {
            Ok(m) => {
                control(&m)?;
                false
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => true,
            Err(e) => return Err(e),
        };
        let (gate, created) = pool.lock(initialize)?;
        pool.gate = Some(id(&gate.metadata()?));
        match fs::symlink_metadata(pool.root.join("ledger")) {
            Ok(m) => control(&m)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound && created => pool.store(&Ledger {
                gate: pool.gate.unwrap(),
                budget: pool.budget.clone(),
                next: 1,
                entries: BTreeMap::new(),
            })?,
            Err(e) => return Err(e),
        }
        pool.load()?;
        drop(gate);
        Ok(pool)
    }
    fn lock(&self, initialize: bool) -> Result<(File, bool)> {
        trusted_ancestors(&self.root)?;
        check(
            private_directory(&self.root)? == self.identity,
            "admission directory changed",
        )?;
        let p = self.root.join("gate");
        // Exclusive creation avoids following an existing link. Reopen only
        // after checking the inode and control-file mode; recheck after lock.
        let existing = || -> Result<File> {
            let m = fs::symlink_metadata(&p)?;
            control(&m)?;
            let f = OpenOptions::new().read(true).write(true).open(&p)?;
            check(id(&f.metadata()?) == id(&m), "admission gate changed")?;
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
        f.lock()?;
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
    fn load(&self) -> Result<Ledger> {
        let p = self.root.join("ledger");
        let m = fs::symlink_metadata(&p)?;
        control(&m)?;
        let f = File::open(&p)?;
        check(id(&f.metadata()?) == id(&m), "ledger changed")?;
        let mut text = String::new();
        f.take(MAX_LEDGER + 1).read_to_string(&mut text)?;
        check(
            text.len() as u64 <= MAX_LEDGER,
            "admission ledger too large",
        )?;
        let ledger = Ledger::decode(&text)?;
        check(
            ledger.budget == self.budget && self.gate == Some(ledger.gate),
            "host admission policy or gate identity differs",
        )?;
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
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
            fs::rename(&temp, self.root.join("ledger"))?;
            File::open(&self.root)?.sync_all()?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(temp);
        }
        result
    }
    fn transaction<T>(&self, action: impl FnOnce(&mut Ledger) -> Result<T>) -> Result<T> {
        let _gate = self.lock(false)?;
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
            ticket.pool == self.identity,
            "ticket belongs to another host ledger",
        )?;
        Ok(ticket.number)
    }
    pub fn submit(&self, claim: Claim) -> Result<Ticket> {
        claim.verify(&self.root)?;
        self.transaction(|l| {
            check(
                l.entries.len() < l.budget.jobs
                    && claim.cpus.is_subset(&l.budget.cpus)
                    && claim.memory <= l.budget.memory
                    && claim.disk <= l.budget.disk,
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
                number,
            })
        })
    }
    pub fn try_start(&self, ticket: Ticket, available: &Available) -> Result<Option<Lease>> {
        let n = self.ticket(ticket)?;
        let granted = self.transaction(|l| {
            let e = l.entries.get(&n).ok_or_else(|| invalid("unknown ticket"))?;
            check(!e.active, "ticket already active")?;
            e.claim.verify(&self.root)?;
            if !l.ready(n, available) {
                return Ok(false);
            }
            l.entries.get_mut(&n).unwrap().active = true;
            Ok(true)
        })?;
        Ok(granted.then(|| Lease {
            pool: self.clone(),
            ticket,
        }))
    }
    /// Cancel only a not-yet-started job. A running job must first be reaped.
    pub fn cancel(&self, ticket: Ticket) -> Result<()> {
        let n = self.ticket(ticket)?;
        self.transaction(|l| {
            check(
                l.entries.get(&n).is_some_and(|e| !e.active),
                "cannot cancel active/unknown reservation",
            )?;
            l.entries.remove(&n);
            Ok(())
        })
    }
}
/// Intentionally does not release on Drop: loss of a controller cannot prove
/// its child tree exited. A lost active record blocks resources until verified
/// operator recovery; a future service may attach a process-tree reaper.
pub struct Lease {
    pool: Pool,
    ticket: Ticket,
}
impl Lease {
    /// Call only after the actual owned process tree has been stopped/reaped
    /// and all writes and private profile flushes have ended.
    pub fn release(self) -> Result<()> {
        let n = self.pool.ticket(self.ticket)?;
        self.pool.transaction(|l| {
            check(
                l.entries.get(&n).is_some_and(|e| e.active),
                "unknown active reservation",
            )?;
            l.entries.remove(&n);
            Ok(())
        })
    }
}

#[cfg(test)]
#[path = "../../tests/unit/build_admission.rs"]
mod tests;
