//! Verify fresh coverage provenance from the trusted host collector, not from
//! a wire response, a process ID in a filename, or a cached verdict. The
//! collector independently authenticates the producer roster and opens each
//! exact private, retired output. This module checks the complete union and
//! its output bytes; it neither grants execution nor decodes coverage data.
use super::admission::{checked_private_root, descriptor, fd_mount_id, pin_path};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

pub type Pin = [u8; 32];
type Result<T> = io::Result<T>;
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
fn add_bytes(total: u64, size: u64, message: &str) -> Result<u64> {
    total.checked_add(size).ok_or_else(|| invalid(message))
}

fn text(value: &str) -> bool {
    !value.is_empty() && !value.chars().any(char::is_control)
}
fn token(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
}
fn target(value: &str) -> bool {
    !value.is_empty()
        && value.split('/').all(|part| {
            !part.is_empty()
                && !part.starts_with('.')
                && part
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.'))
        })
}

/// The host derives this from its already authorized job identity and exact
/// build/coverage pins. The worker identity includes the fresh admission
/// epoch/ticket and its identified containment, not just a reusable PID.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Job {
    pub project: String,
    pub job: String,
    pub generation: u64,
    /// Digest of the full accepted submission (recipe, entry and grants).
    pub submission: Pin,
    pub worker: Pin,
    pub snapshot: Pin,
    pub build: Pin,
    pub toolchain: Pin,
    pub adapter: Pin,
    pub instrumentation: Pin,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub enum Phase {
    Rust,
    Watt,
    Wattle,
    Studio,
}

/// The adapter maps its independently registered feature case to this exact
/// phase, target and name, preserving spelling and namespace.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub struct Case {
    pub phase: Phase,
    pub target: String,
    pub name: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub enum Role {
    /// A separate --list or inventory process, never test execution.
    Discovery,
    Execution,
    /// An independently identified instrumented child/tool that does not own
    /// case results itself. Do not invent support IDs from the output files.
    Support,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub enum Format {
    LlvmRaw,
    WattCoverage,
}

/// One logical fresh output slot for one identified instrumented producer.
/// If a process legitimately emits several outputs, the trusted adapter
/// registers each slot with a distinct ID and one case-result owner.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Producer {
    pub id: Pin,
    /// Independently observed logical process identity, distinct from a PID.
    pub process: Pin,
    pub object: Pin,
    pub role: Role,
    pub format: Format,
    /// A result/discovery owner must exit zero. An explicitly registered
    /// support child may expect a particular nonzero normal exit, but a
    /// signal, unknown or unreaped process never supplies fresh coverage.
    pub expected_exit: i32,
    pub cases: Vec<Case>,
}

/// A frozen expected union, from the independently authenticated case
/// inventory and launch roster, not from the observed profile directory.
pub struct Expected {
    job: Job,
    producers: BTreeMap<Pin, Producer>,
    max_profile_bytes: u64,
    expected_sha256: Pin,
}

fn unique_cases(cases: &[Case]) -> Result<BTreeSet<Case>> {
    let mut result = BTreeSet::new();
    for case in cases {
        require(
            target(&case.target) && text(&case.name) && result.insert(case.clone()),
            "invalid or duplicate case identity",
        )?;
    }
    Ok(result)
}

impl Expected {
    pub fn new(
        job: Job,
        cases: &[Case],
        producers: Vec<Producer>,
        max_profile_bytes: u64,
    ) -> Result<Self> {
        require(
            text(&job.project) && token(&job.job) && job.generation > 0 && max_profile_bytes > 0,
            "invalid coverage job identity or byte budget",
        )?;
        let expected = unique_cases(cases)?;
        require(
            !expected.is_empty() && !producers.is_empty(),
            "empty expected coverage inventory",
        )?;
        let mut assigned = BTreeSet::new();
        let mut by_id = BTreeMap::new();
        let mut processes = BTreeMap::<Pin, (Pin, i32, Option<Role>)>::new();
        for mut producer in producers {
            let process = processes.entry(producer.process).or_insert((
                producer.object,
                producer.expected_exit,
                None,
            ));
            require(
                process.0 == producer.object && process.1 == producer.expected_exit,
                "one logical process has conflicting object identities",
            )?;
            if producer.role != Role::Support {
                require(
                    process.2.is_none(),
                    "one logical process has multiple case or discovery owners",
                )?;
                process.2 = Some(producer.role);
                require(
                    producer.expected_exit == 0,
                    "result/discovery owner must exit zero",
                )?;
            }
            let group = unique_cases(&producer.cases)?;
            require(
                (producer.role == Role::Execution) == !group.is_empty(),
                "wrong case ownership for producer role",
            )?;
            if let Some(first) = group.iter().find(|case| case.phase == Phase::Rust) {
                require(
                    group
                        .iter()
                        .all(|case| case.phase == Phase::Rust && case.target == first.target),
                    "one Rust test producer must use one registered target",
                )?;
            }
            for case in group {
                require(
                    expected.contains(&case) && assigned.insert(case),
                    "unexpected or multiply assigned case",
                )?;
            }
            producer.cases.sort();
            require(
                by_id.insert(producer.id, producer).is_none(),
                "duplicate expected producer",
            )?;
        }
        require(assigned == expected, "producer plan omits expected case")?;
        let canonical =
            serde_json::to_vec(&(&job, by_id.values().collect::<Vec<_>>(), max_profile_bytes))
                .map_err(io::Error::other)?;
        let expected_sha256 = Sha256::new_with_prefix(b"watt-coverage-plan-v1\0")
            .chain_update(canonical)
            .finalize()
            .into();
        Ok(Self {
            job,
            producers: by_id,
            max_profile_bytes,
            expected_sha256,
        })
    }

    /// Digest of the independently frozen canonical plan, including every
    /// expected case/producer, complete submission pins and byte budget.
    pub fn sha256(&self) -> Pin {
        self.expected_sha256
    }

    /// Verify the actual complete trusted collection after worker retirement.
    /// The opener returns a pinned, independently captured regular output
    /// and its exact file identity. The caller must not let clients select
    /// paths or forge the collector records. No case or profile is reused.
    pub fn verify_successful<R: Read>(
        &self,
        observed: Vec<Observed>,
        mut open: impl FnMut(&Observed) -> Result<Opened<R>>,
    ) -> Result<Verified> {
        require(
            observed.len() == self.producers.len(),
            "producer inventory length differs",
        )?;
        let mut actual = BTreeMap::new();
        let mut files = BTreeSet::new();
        let mut total = 0u64;
        for mut record in observed {
            let producer = self
                .producers
                .get(&record.producer)
                .ok_or_else(|| invalid("unexpected coverage producer"))?;
            require(
                record.job == self.job
                    && record.process == producer.process
                    && record.object == producer.object
                    && record.role == producer.role
                    && record.format == producer.format,
                "coverage job, object, role or format mismatch",
            )?;
            require(
                !actual.contains_key(&record.producer) && files.insert(record.file),
                "duplicate producer or physical output",
            )?;
            require(
                record.completion
                    == Completion::Exited {
                        code: producer.expected_exit,
                        reaped: true,
                        output_closed: true,
                    },
                "coverage producer exit, reap or output closure unconfirmed",
            )?;
            require(record.length > 0, "empty coverage output")?;
            total = add_bytes(total, record.length, "coverage byte total overflow")?;
            require(
                total <= self.max_profile_bytes,
                "coverage byte budget exceeded",
            )?;
            let names: Vec<_> = record.results.iter().map(|r| r.case.clone()).collect();
            let names = unique_cases(&names)?;
            require(
                names == producer.cases.iter().cloned().collect(),
                "producer result inventory mismatch",
            )?;
            require(
                record.results.iter().all(|r| r.outcome == Outcome::Passed),
                "coverage case did not pass freshly",
            )?;
            record.results.sort_by(|a, b| a.case.cmp(&b.case));
            actual.insert(record.producer, record);
        }
        // Complete metadata verification precedes all potentially expensive
        // profile reads. Even identical raw content from two producers is
        // legal; only distinct physical outputs and IDs establish ownership.
        for record in actual.values() {
            let mut input = open(record)?;
            require(
                input.file == record.file,
                "opened coverage output identity mismatch",
            )?;
            verify_bytes(&mut input.reader, record.length, record.sha256)?;
        }
        let manifest = Manifest {
            version: 1,
            expected_sha256: self.expected_sha256,
            job: self.job.clone(),
            producers: actual.into_values().collect(),
            profile_bytes: total,
        };
        let bytes = serde_json::to_vec(&manifest).map_err(io::Error::other)?;
        let sha256 = Sha256::new_with_prefix(b"watt-coverage-manifest-v1\0")
            .chain_update(&bytes)
            .finalize()
            .into();
        Ok(Verified { bytes, sha256 })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub enum Outcome {
    Passed,
    Failed,
    Cancelled,
    Skipped,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CaseResult {
    pub case: Case,
    pub outcome: Outcome,
}

/// Defined by the authenticated collector on the admitted worker. A file
/// alias (including hardlinks) cannot masquerade as another producer.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub struct FileId {
    pub device: u64,
    pub inode: u64,
}

/// Independently observed process wait and output closure, not a result
/// line or raw-profile file. Only exact normal completed exits count.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub enum Completion {
    Exited {
        code: i32,
        reaped: bool,
        output_closed: bool,
    },
    Signalled,
    Unconfirmed,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Observed {
    pub job: Job,
    pub producer: Pin,
    pub process: Pin,
    pub object: Pin,
    pub role: Role,
    pub format: Format,
    pub completion: Completion,
    pub file: FileId,
    pub length: u64,
    pub sha256: Pin,
    pub results: Vec<CaseResult>,
}

pub struct Opened<R> {
    pub file: FileId,
    pub reader: R,
}

/// Canonical output name generated exclusively from a producer ID. The
/// adapter reserves the slot before launch; neither fixture nor client names
/// enter this path. Support multiple files by registering separate slots.
pub fn slot_name(id: Pin, format: Format) -> String {
    use std::fmt::Write as _;
    let mut name = String::from("raw-");
    for byte in id {
        write!(&mut name, "{byte:02x}").expect("writing a String cannot fail");
    }
    name.push_str(match format {
        Format::LlvmRaw => ".profraw",
        Format::WattCoverage => ".watt-coverage",
    });
    name
}

/// Pin one operator-private, generation-specific output directory. This is
/// an additional verified product reader, not a way to choose a client path.
/// The trusted supervisor must first confirm all producers have retired.
pub struct ProfileDirectory {
    root: PathBuf,
    identity: (u64, u64),
    directory: File,
    mount: u64,
}

fn file_id(meta: &fs::Metadata) -> FileId {
    FileId {
        device: meta.dev(),
        inode: meta.ino(),
    }
}
impl ProfileDirectory {
    pub fn open(root: &Path) -> Result<Self> {
        let identity = checked_private_root(root)?;
        let pin = pin_path(root)?;
        let directory = File::open(descriptor(&pin))?;
        let mount = fd_mount_id(&directory)?;
        let store = Self {
            root: root.into(),
            identity,
            directory,
            mount,
        };
        store.verify_root()?;
        Ok(store)
    }
    fn verify_root(&self) -> Result<()> {
        let meta = self.directory.metadata()?;
        require(
            checked_private_root(&self.root)? == self.identity
                && (meta.dev(), meta.ino()) == self.identity
                && fd_mount_id(&self.directory)? == self.mount,
            "coverage output root changed",
        )
    }
    pub(super) fn for_worker(root: &Path, admitted: &File) -> Result<Self> {
        // LLVM expands percent escapes anywhere in LLVM_PROFILE_FILE.
        require(
            !root.as_os_str().as_encoded_bytes().contains(&b'%'),
            "invalid LLVM profile root",
        )?;
        let directory = Self::open(root)?;
        require(
            file_id(&admitted.metadata()?) == file_id(&directory.directory.metadata()?)
                && fd_mount_id(admitted)? == directory.mount,
            "profile directory differs from reservation",
        )?;
        directory.slots(std::iter::empty())?;
        Ok(directory)
    }

    fn slots(&self, slots: impl Iterator<Item = (Pin, Format)>) -> Result<()> {
        self.verify_root()?;
        let mut wanted: BTreeSet<_> = slots
            .map(|(id, format)| std::ffi::OsString::from(slot_name(id, format)))
            .collect();
        for entry in fs::read_dir(descriptor(&self.directory))? {
            require(
                wanted.remove(&entry?.file_name()),
                "unexpected coverage output slot",
            )?;
        }
        require(wanted.is_empty(), "missing coverage output slot")
    }

    fn files(&self, expected: &Expected) -> Result<()> {
        self.slots(expected.producers.values().map(|p| (p.id, p.format)))
    }

    fn open_slot(&self, producer: Pin, format: Format) -> Result<Opened<File>> {
        self.verify_root()?;
        let name = slot_name(producer, format);
        self.open_pinned_slot(&name, self.pin_slot(&name)?)
    }

    fn pin_slot(&self, name: &str) -> Result<File> {
        use rustix::fs::{openat, Mode, OFlags};
        Ok(File::from(openat(
            &self.directory,
            name,
            OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )?))
    }

    fn open_pinned_slot(&self, name: &str, pinned: File) -> Result<Opened<File>> {
        let meta = pinned.metadata()?;
        require(
            meta.is_file()
                && meta.uid() == self.directory.metadata()?.uid()
                && meta.mode() & 0o022 == 0
                && meta.nlink() == 1
                && fd_mount_id(&pinned)? == self.mount,
            "invalid, linked or changed coverage output",
        )?;
        let file = File::open(descriptor(&pinned))?;
        require(
            file_id(&file.metadata()?) == file_id(&meta)
                && file_id(&self.pin_slot(name)?.metadata()?) == file_id(&meta),
            "coverage output changed while opening",
        )?;
        self.verify_root()?;
        Ok(Opened {
            file: file_id(&meta),
            reader: file,
        })
    }

    fn open_record(&self, record: &Observed) -> Result<Opened<File>> {
        let opened = self.open_slot(record.producer, record.format)?;
        require(
            opened.file == record.file && opened.reader.metadata()?.len() == record.length,
            "coverage output identity or size changed",
        )?;
        Ok(opened)
    }

    // Only called after a monitored leaf has exited normally and both
    // readers confirmed EOF. Capture discovery before launching execution,
    // so the second child cannot supply a missing discovery profile.
    pub(super) fn capture(
        &self,
        expected: &Expected,
        producer: &Producer,
        prior: &[Observed],
        completion: Completion,
        results: Vec<CaseResult>,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<Observed> {
        self.slots(
            prior
                .iter()
                .map(|r| (r.producer, r.format))
                .chain(std::iter::once((producer.id, producer.format))),
        )?;
        let file = self.open_slot(producer.id, producer.format)?;
        let length = file.reader.metadata()?.len();
        let remaining =
            prior
                .iter()
                .try_fold(expected.max_profile_bytes, |remaining, record| {
                    remaining
                        .checked_sub(record.length)
                        .ok_or_else(|| invalid("coverage byte budget exceeded"))
                })?;
        require(
            length > 0 && length <= remaining,
            "invalid coverage output size",
        )?;
        let sha256 = hash_bytes(&mut CheckedFile(file.reader, check), length)?;
        Ok(Observed {
            job: expected.job.clone(),
            producer: producer.id,
            process: producer.process,
            object: producer.object,
            role: producer.role,
            format: producer.format,
            completion,
            file: file.file,
            length,
            sha256,
            results,
        })
    }

    /// Read all expected actual raw files and refuse any additional file.
    /// Repeat identity checks after hashing; immutable output sealing and
    /// retirement still belong to the independently trusted supervisor.
    pub fn verify_successful(
        &self,
        expected: &Expected,
        observed: Vec<Observed>,
    ) -> Result<Verified> {
        self.verify_monitored(expected, observed, &|| Ok(()))
    }

    pub(super) fn verify_monitored(
        &self,
        expected: &Expected,
        observed: Vec<Observed>,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<Verified> {
        self.files(expected)?;
        let verified = expected.verify_successful(observed.clone(), |record| {
            let opened = self.open_record(record)?;
            Ok(Opened {
                file: opened.file,
                reader: CheckedFile(opened.reader, check),
            })
        })?;
        self.files(expected)?;
        for record in &observed {
            self.open_record(record)?;
        }
        Ok(verified)
    }
}

// Both the initial capture and the independent final read remain subject
// to the same worker deadline and cancellation checks as the executable.
struct CheckedFile<'a>(File, &'a dyn Fn() -> Result<()>);
impl Read for CheckedFile<'_> {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        (self.1)()?;
        self.0.read(buf)
    }
}

fn verify_bytes(reader: &mut impl Read, expected: u64, sha256: Pin) -> Result<()> {
    require(
        hash_bytes(reader, expected)? == sha256,
        "coverage output bytes differ from collection receipt",
    )
}

fn hash_bytes(reader: &mut impl Read, expected: u64) -> Result<Pin> {
    let cap = expected
        .checked_add(1)
        .ok_or_else(|| invalid("coverage output size overflow"))?;
    let mut reader = reader.take(cap);
    let mut hash = Sha256::new();
    let mut total = 0u64;
    let mut buffer = [0u8; 8192];
    loop {
        let n = reader.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        total = add_bytes(total, n as u64, "coverage output length overflow")?;
        hash.update(&buffer[..n]);
    }
    require(
        total == expected,
        "coverage output length differs from collection receipt",
    )?;
    Ok(hash.finalize().into())
}

#[derive(Serialize)]
struct Manifest {
    version: u8,
    expected_sha256: Pin,
    job: Job,
    producers: Vec<Observed>,
    profile_bytes: u64,
}

/// Only successful verification constructs this opaque canonical result. Its
/// digest is domain-separated; it is not an authentication signature. The
/// broker may durably publish it only after containment and product sealing,
/// and must reverify the actual evidence on restart, never trust its digest
/// alone. No deserialize path imports a Verified result.
pub struct Verified {
    bytes: Vec<u8>,
    sha256: Pin,
}
impl Verified {
    pub fn manifest(&self) -> &[u8] {
        &self.bytes
    }
    pub fn sha256(&self) -> Pin {
        self.sha256
    }
}

#[cfg(test)]
#[path = "profile_manifest/tests.rs"]
mod tests;
