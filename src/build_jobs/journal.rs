//! Durable, owner-private job metadata. No wire request opens this journal.
//! A terminal record is not a process-tree proof: the trusted caller must
//! establish retirement and seal all products before publishing it. Recovery
//! returns unsettled records unchanged; it never reclaims a ledger lease.
use super::admission::{checked_private_root, descriptor, pin_path, Claim, Pool, Retention};
use super::generation_supervisor::{BuildCapture, Captured, LeafIdentity, PreparedSeal, Retired};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const MAGIC: &[u8] = b"WATT build journal v2\n";
const STATE: &str = "journal";
const STAGED: &str = "journal.next";
type Result<T> = io::Result<T>;
type Identity = (u64, u64);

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
fn id(meta: &fs::Metadata) -> Identity {
    (meta.dev(), meta.ino())
}

fn verify_identity(file: &File, expected: Identity, message: &str) -> Result<()> {
    require(id(&file.metadata()?) == expected, message)
}

// Verify the reopened descriptor before taking the exclusive writer lock.
fn lock_directory(directory: &File, identity: Identity) -> Result<()> {
    verify_identity(
        directory,
        identity,
        "journal directory changed during opening",
    )?;
    directory.try_lock().map_err(io::Error::from)
}

fn verify_readback(
    actual: Identity,
    expected: Identity,
    bytes: &[u8],
    original: &[u8],
    message: &str,
) -> Result<()> {
    require(actual == expected && bytes == original, message)
}

fn add_metadata_bytes(total: usize, size: usize, message: &str) -> Result<usize> {
    total.checked_add(size).ok_or_else(|| invalid(message))
}

// Only a refusal after confirming the prior journal and before creating
// staging proves this attempted record cannot have been published.
#[derive(Debug)]
struct RefusedBeforeWrite(io::Error);
impl std::fmt::Display for RefusedBeforeWrite {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self.0, out)
    }
}
impl std::error::Error for RefusedBeforeWrite {}
fn refused_before_write(error: io::Error) -> io::Error {
    io::Error::new(error.kind(), RefusedBeforeWrite(error))
}
pub(super) fn rejected_before_write(error: &io::Error) -> bool {
    error
        .get_ref()
        .is_some_and(|e| e.is::<RefusedBeforeWrite>())
}

/// The host computes this from the exact project, immutable configuration,
/// journal version and admission-ledger epoch. Never accept it from a client.
pub type Binding = [u8; 32];

/// Caller-provided limits on persisted metadata, independent of language
/// limits. Retaining products themselves is a separate verified store.
#[derive(Clone, Copy)]
pub struct Budget {
    pub bytes: u64,
    pub jobs: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub enum TerminalStatus {
    Cancelled,
    Failed,
    Succeeded,
}

/// The canonical submitted identity is bound to the original prepared
/// generation. A hash, unit name or entry path alone cannot authorize stop.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerPlan {
    pub seal: PreparedSeal,
    pub identity: Vec<u8>,
}

fn validate_submission(binding: JobBinding, identity: &[u8]) -> Result<()> {
    let digest: Binding = Sha256::new_with_prefix(b"watt-build-submission-v1\0")
        .chain_update(identity)
        .finalize()
        .into();
    require(
        !identity.is_empty() && binding.submission == digest,
        "different submitted identity",
    )
}

impl WorkerPlan {
    fn validate(&self, binding: JobBinding, unit: &str, plan: Option<Binding>) -> Result<()> {
        validate_submission(binding, &self.identity)?;
        require(
            binding == self.seal.binding && self.seal.unit == unit && plan == Some(self.seal.plan),
            "different prepared worker or submission",
        )
    }
}

/// Positive retirement is distinct from a complete worker command. The
/// latter also requires a wait status and both closed output streams.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct StopEvidence {
    pub worker: WorkerPlan,
    pub elapsed: std::time::Duration,
    pub captured: Option<(u32, i32)>,
    #[serde(default)]
    pub cancelled: bool,
}

impl StopEvidence {
    fn validate(&self, binding: JobBinding, leaf: &LeafIdentity) -> Result<()> {
        self.worker.validate(binding, &leaf.unit, leaf.plan)?;
        if let Some((pid, code)) = self.captured {
            require(
                pid != 0 && pid != leaf.main_pid && (0..=255).contains(&code),
                "invalid retired child identity or exit status",
            )?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(tag = "state", deny_unknown_fields)]
pub enum State {
    Queued,
    /// The ledger may already be active. Ordinary queue cancellation and
    /// replay must not consume this handoff after an interrupted write.
    Admitting {
        identity: Vec<u8>,
    },
    Running,
    /// External launch was authorized only for this freshly allocated unit.
    Starting {
        unit: String,
        plan: Binding,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worker: Option<Box<WorkerPlan>>,
    },
    /// The exact active leaf was persisted before the one dispatch permit.
    Bound {
        leaf: Box<LeafIdentity>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worker: Option<Box<WorkerPlan>>,
    },
    /// The manager confirmed stop but the job cannot be published yet.
    Stopped {
        leaf: Box<LeafIdentity>,
        evidence: Box<StopEvidence>,
    },
    /// A positive stop and an authenticated post-dispatch cancellation.
    /// No command outcome or retained product is exposed for this job.
    WorkerCancelled {
        leaf: Box<LeafIdentity>,
        evidence: Box<StopEvidence>,
        envelope: Vec<u8>,
    },
    /// Replacement controller stopped the exact original gate. No command
    /// status or products survived verification. The external archive is
    /// attested separately and never appears as a successful build product.
    WorkerLost {
        leaf: Box<LeafIdentity>,
        evidence: Box<StopEvidence>,
        archive: Binding,
        envelope: Vec<u8>,
    },
    /// Only the generation supervisor can provide the retirement capability.
    WorkerTerminal {
        leaf: Box<LeafIdentity>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        evidence: Option<Box<StopEvidence>>,
        products: (u64, u64, u64),
        #[serde(default, skip_serializing_if = "Option::is_none")]
        files: Option<Vec<(u64, u64, u64)>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retained_bytes: Option<u64>,
        child_pid: u32,
        status: TerminalStatus,
        envelope: Vec<u8>,
    },
    Terminal {
        status: TerminalStatus,
        envelope: Vec<u8>,
    },
}

pub(super) struct ProductSeal {
    pub(super) directory: (u64, u64, u64),
    pub(super) files: Vec<(u64, u64, u64)>,
    pub(super) bytes: u64,
}

pub(super) const NO_CAPTURE: &str = "worker retired without a verified command receipt";
pub(super) const LOSS_VERSION: &str = "supervised-loss-v1";

fn insert_loss_identity(envelope: &mut Vec<u8>, identity: &[u8]) -> Result<()> {
    let marker = br#""identity":null"#;
    let position = envelope
        .windows(marker.len())
        .position(|s| s == marker)
        .ok_or_else(|| invalid("missing loss receipt placeholder"))?;
    let end = position + marker.len();
    envelope.splice(end - 4..end, identity.iter().copied());
    Ok(())
}

impl State {
    fn charge_stop(&self, charged: usize, include_loss: bool) -> Result<usize> {
        add_metadata_bytes(
            charged,
            self.stop_reserve(include_loss)?,
            "journal stop evidence size overflow",
        )
    }

    // All sizes include the journal's outer JSON encoding of byte vectors.
    // The operator probe uses an opaque, shorter envelope. Production embeds
    // the canonical submission verbatim. Account for it without parsing or
    // normalizing the project identity at this lower layer.
    fn stop_reserve(&self, include_loss: bool) -> Result<usize> {
        let Self::Bound {
            leaf,
            worker: Some(worker),
        } = self
        else {
            return Ok(0);
        };
        let mut evidence = Box::new(StopEvidence {
            worker: worker.as_ref().clone(),
            elapsed: std::time::Duration::MAX,
            captured: Some((u32::MAX, 255)),
            cancelled: false,
        });
        let size = |state: &Self| {
            serde_json::to_vec(state)
                .map(|v| v.len())
                .map_err(io::Error::other)
        };
        let mut maximum = size(&Self::Stopped {
            leaf: leaf.clone(),
            evidence: evidence.clone(),
        })?;
        if include_loss {
            evidence.captured = None;
            let archive = [u8::MAX; 32];
            // Ordering the keys differently cannot change the size of the
            // encoded byte array. Replace the null identity with the original
            // bytes. Duration and SHA digits use their maximum widths.
            let failed = serde_json::json!({
                "identity": null, "status": "Failed", "exit_code": null,
                "elapsed": evidence.elapsed, "error": NO_CAPTURE,
            });
            let mut envelope = serde_json::to_vec(&(failed, LOSS_VERSION, leaf, archive))?;
            insert_loss_identity(&mut envelope, &worker.identity)?;
            maximum = maximum.max(size(&Self::WorkerLost {
                leaf: leaf.clone(),
                evidence,
                archive,
                envelope,
            })?);
        }
        Ok(maximum.saturating_sub(size(self)?))
    }
}

/// A terminal envelope contains the caller's canonical receipt and product
/// manifest. The same bytes must be decoded and checked again by the broker
/// before granting a read; this component deliberately knows no wire ACL.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct JobBinding {
    pub generation: u64,
    pub submission: Binding,
    pub ticket: Binding,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    pub job: String,
    pub binding: JobBinding,
    pub state: State,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Contents {
    binding: Binding,
    generation: u64,
    records: Vec<Record>,
}

fn job_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

impl Contents {
    fn record_mut(&mut self, job: &str, missing: &str) -> Result<&mut Record> {
        self.records
            .iter_mut()
            .find(|r| r.job == job)
            .ok_or_else(|| invalid(missing))
    }

    fn validate(&self, binding: Binding, budget: Budget) -> Result<()> {
        require(
            self.binding == binding,
            "journal binding differs from the authorized project and epoch",
        )?;
        require(
            self.records.len() <= budget.jobs,
            "journal job budget exceeded",
        )?;
        let mut names = BTreeSet::new();
        let mut tickets = BTreeSet::new();
        let mut submissions = BTreeSet::new();
        for record in &self.records {
            require(
                job_name(&record.job) && names.insert(&record.job),
                "invalid or duplicate journal job",
            )?;
            require(
                record.binding.generation > 0 && record.binding.generation <= self.generation,
                "journal generation is outside its durable high-water mark",
            )?;
            require(
                tickets.insert(record.binding.ticket)
                    && submissions.insert(record.binding.submission),
                "duplicate journal reservation or submission identity",
            )?;
            match &record.state {
                State::Admitting { identity } => validate_submission(record.binding, identity)?,
                State::Starting { unit, plan, worker } => {
                    require(!unit.is_empty(), "missing worker unit")?;
                    if let Some(worker) = worker {
                        worker.validate(record.binding, unit, Some(*plan))?;
                    }
                }
                State::Bound { leaf, worker } => {
                    require(leaf.binding == record.binding, "worker generation differs")?;
                    if let Some(worker) = worker {
                        worker.validate(record.binding, &leaf.unit, leaf.plan)?;
                    }
                }
                State::WorkerCancelled {
                    leaf,
                    evidence,
                    envelope,
                } => {
                    require(
                        leaf.binding == record.binding
                            && evidence.cancelled
                            && !envelope.is_empty(),
                        "missing exact cancelled generation",
                    )?;
                    evidence.validate(record.binding, leaf)?;
                }
                State::WorkerLost {
                    leaf,
                    evidence,
                    archive,
                    envelope,
                } => {
                    require(
                        leaf.binding == record.binding
                            && !evidence.cancelled
                            && evidence.captured.is_none()
                            && *archive != [0; 32]
                            && !envelope.is_empty(),
                        "invalid recovered generation",
                    )?;
                    evidence.validate(record.binding, leaf)?;
                }
                State::Stopped { leaf, evidence } => {
                    require(leaf.binding == record.binding, "stopped worker differs")?;
                    evidence.validate(record.binding, leaf)?;
                }
                State::WorkerTerminal {
                    leaf,
                    evidence,
                    child_pid,
                    status,
                    ..
                } => {
                    require(leaf.binding == record.binding, "worker generation differs")?;
                    if let Some(evidence) = evidence {
                        evidence.validate(record.binding, leaf)?;
                        require(
                            !evidence.cancelled
                                && evidence.captured.is_some_and(|(pid, code)| {
                                    pid == *child_pid
                                        && matches!(
                                            (code, *status),
                                            (0, TerminalStatus::Succeeded)
                                                | (1..=255, TerminalStatus::Failed)
                                        )
                                }),
                            "terminal command differs from retired capture",
                        )?;
                    }
                }
                _ => {}
            }
            if let State::Terminal { envelope, .. } | State::WorkerTerminal { envelope, .. } =
                &record.state
            {
                require(!envelope.is_empty(), "empty terminal receipt envelope")?;
            }
        }
        Ok(())
    }
}

/// Exclusive writer lock and durable atomic snapshot. A failed publication
/// poisons this handle. Reopen is explicit, never a silent empty reset.
pub struct Journal {
    root: PathBuf,
    directory: File,
    identity: Identity,
    binding: Binding,
    budget: Budget,
    contents: Contents,
    state_seal: Option<(Identity, [u8; 32])>,
    // Deliberately not serialized. Dropping this exclusive owner or its
    // supervisor token leaves only evidence for manual reconciliation.
    recovery: Option<(Arc<PreparedSeal>, Identity, Binding)>,
    poisoned: bool,
}

/// Independent, operator-controlled archive of the original journal
/// snapshots, ledger, source and all unfinished work. Its digest is pinned
/// before settlement and freshly checked by the owner at publication.
pub(super) struct LossSettlement<'a> {
    pub pool: &'a Pool,
    pub claim: &'a Claim,
    pub products: &'a Path,
    pub archive: Binding,
}

// Only settle_recovered can mint this single-use proof, after durable
// publication. No ticket digest alone grants release in the admission API.
pub(super) struct LossProof(Binding);
impl LossProof {
    pub(super) fn ticket(self) -> Binding {
        self.0
    }
}

pub(super) struct Publication {
    next: Contents,
    previous: Option<(Identity, [u8; 32])>,
}

fn confirms_cancellation(
    retired: &LeafIdentity,
    capture: std::result::Result<&LeafIdentity, &io::Error>,
) -> bool {
    match capture {
        Ok(identity) => identity == retired,
        Err(error) => BuildCapture::cancelled_capture(error),
    }
}

impl Journal {
    /// Provision exactly once in an empty private directory, not on restart.
    pub fn initialize(root: &Path, binding: Binding, budget: Budget) -> Result<Self> {
        let mut journal = Self::lock(root, binding, budget)?;
        require(
            fs::read_dir(descriptor(&journal.directory))?
                .next()
                .is_none(),
            "journal root is not empty",
        )?;
        journal.commit(journal.contents.clone())?;
        Ok(journal)
    }

    /// Existing journals must have a valid exact state. An interrupted staged
    /// publication must be investigated by the operator, not overwritten.
    pub fn open(root: &Path, binding: Binding, budget: Budget) -> Result<Self> {
        let mut journal = Self::lock(root, binding, budget)?;
        let (file_identity, data) = journal.read_state()?;
        let encoded = data
            .strip_prefix(MAGIC)
            .ok_or_else(|| invalid("invalid journal version"))?;
        require(encoded.len() > 32, "truncated journal state")?;
        let (digest, json) = encoded.split_at(32);
        require(
            Sha256::digest(json).as_slice() == digest,
            "journal state digest mismatch",
        )?;
        let contents: Contents = serde_json::from_slice(json)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        contents.validate(binding, budget)?;
        journal.state_seal = Some((file_identity, Sha256::digest(&data).into()));
        // If a previous rename succeeded but the directory sync failed,
        // confirm the observed exact record before permitting publication.
        journal.directory.sync_all()?;
        journal.contents = contents;
        journal.usable()?;
        Ok(journal)
    }

    fn lock(root: &Path, binding: Binding, budget: Budget) -> Result<Self> {
        require(
            budget.bytes > MAGIC.len() as u64 + 32 && budget.jobs > 0,
            "missing journal metadata budget",
        )?;
        let identity = checked_private_root(root)?;
        let pinned = pin_path(root)?;
        verify_identity(&pinned, identity, "journal root changed during opening")?;
        let directory = File::open(descriptor(&pinned))?;
        lock_directory(&directory, identity)?;
        let journal = Self {
            root: root.into(),
            directory,
            identity,
            binding,
            budget,
            contents: Contents {
                binding,
                generation: 0,
                records: Vec::new(),
            },
            state_seal: None,
            recovery: None,
            poisoned: false,
        };
        journal.verify_root()?;
        Ok(journal)
    }

    fn verify_root(&self) -> Result<()> {
        require(
            checked_private_root(&self.root)? == self.identity
                && id(&self.directory.metadata()?) == self.identity,
            "journal root identity changed",
        )
    }

    fn pin_file(&self, name: &str) -> Result<File> {
        use rustix::fs::{openat, Mode, OFlags};
        Ok(File::from(openat(
            &self.directory,
            name,
            OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )?))
    }

    fn read_state(&self) -> Result<(Identity, Vec<u8>)> {
        self.verify_root()?;
        let mut entries = fs::read_dir(descriptor(&self.directory))?;
        require(
            entries
                .next()
                .transpose()?
                .is_some_and(|entry| entry.file_name() == STATE)
                && entries.next().is_none(),
            "journal files are missing or unsettled",
        )?;
        self.read_file(STATE)
    }

    fn read_file(&self, name: &str) -> Result<(Identity, Vec<u8>)> {
        self.read_pinned_file(name, self.pin_file(name)?)
    }

    fn read_pinned_file(&self, name: &str, pinned: File) -> Result<(Identity, Vec<u8>)> {
        let meta = pinned.metadata()?;
        let owner = self.directory.metadata()?.uid();
        require(
            meta.is_file()
                && meta.uid() == owner
                && meta.mode() & 0o7777 == 0o600
                && meta.nlink() == 1
                && meta.len() <= self.budget.bytes,
            "invalid journal state file",
        )?;
        let file = File::open(descriptor(&pinned))?;
        verify_identity(&file, id(&meta), "journal state changed while opening")?;
        let mut data = Vec::new();
        (&file)
            .take(self.budget.bytes.saturating_add(1))
            .read_to_end(&mut data)?;
        let current = self.pin_file(name)?.metadata()?;
        require(
            data.len() as u64 == meta.len()
                && current.len() == meta.len()
                && id(&current) == id(&meta)
                && current.mode() == meta.mode()
                && current.uid() == owner
                && current.nlink() == 1,
            "journal state changed while reading",
        )?;
        self.verify_root()?;
        Ok((id(&meta), data))
    }

    fn usable(&self) -> Result<()> {
        require(
            !self.poisoned,
            "journal publication uncertain; reopen and reconcile",
        )?;
        self.verify_root()?;
        if let Some((identity, digest)) = self.state_seal {
            let (current, bytes) = self.read_state()?;
            require(
                current == identity && <[u8; 32]>::from(Sha256::digest(&bytes)) == digest,
                "durable journal state changed while open",
            )?;
        }
        Ok(())
    }

    fn encode(&self, next: &Contents) -> Result<Vec<u8>> {
        // A reduced restart grant must not block an emergency stop just
        // because a later, separately approved loss settlement may not fit.
        let stopping = next
            .records
            .iter()
            .zip(&self.contents.records)
            .any(|(new, old)| {
                matches!(new.state, State::Stopped { .. })
                    && matches!(old.state, State::Bound { .. })
            });
        self.encode_with_reserve(next, !stopping)
    }

    fn encode_with_reserve(&self, next: &Contents, include_loss: bool) -> Result<Vec<u8>> {
        // A budget refusal is deterministic. Other inconsistencies (for
        // example a repeated ticket) must keep the original evidence.
        if next.records.len() > self.budget.jobs {
            return Err(refused_before_write(invalid("journal job budget exceeded")));
        }
        next.validate(self.binding, self.budget)?;
        let json = serde_json::to_vec(next).map_err(io::Error::other)?;
        let header = add_metadata_bytes(MAGIC.len(), 32, "journal size overflow")?;
        let mut charged = add_metadata_bytes(header, json.len(), "journal size overflow")?;
        for record in &next.records {
            charged = record.state.charge_stop(charged, include_loss)?;
        }
        if charged as u64 > self.budget.bytes {
            return Err(refused_before_write(invalid(
                "journal metadata byte budget exceeded",
            )));
        }
        Ok(json)
    }

    // A restart may use a smaller metadata grant. Observe an older
    // binding under that grant, but do not stop the gate without room
    // to persist its retirement.
    pub(super) fn check_stop_capacity(&self) -> Result<()> {
        self.usable()?;
        self.encode_with_reserve(&self.contents, false).map(|_| ())
    }

    fn commit(&mut self, next: Contents) -> Result<()> {
        self.commit_with_sync(next, File::sync_all)
    }

    fn commit_with_sync(
        &mut self,
        next: Contents,
        sync: impl Fn(&File) -> Result<()>,
    ) -> Result<()> {
        self.commit_checked(next, sync, || Ok(()))
    }

    fn staged_metadata(&self, file: &File) -> Result<fs::Metadata> {
        let before = file.metadata()?;
        require(
            before.is_file()
                && before.mode() & 0o7777 == 0o600
                && before.uid() == self.directory.metadata()?.uid()
                && before.nlink() == 1,
            "invalid staged journal file",
        )?;
        Ok(before)
    }

    fn commit_checked(
        &mut self,
        next: Contents,
        sync: impl Fn(&File) -> Result<()>,
        authorize: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        self.usable()?;
        let json = self.encode(&next)?;
        let directory = descriptor(&self.directory);
        // From here even a failed sync or rename may have visible effects.
        // Keep the staging file and fail closed instead of retrying blindly.
        self.poisoned = true;
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(directory.join(STAGED))?;
        // A restrictive umask can narrow the create mode. Correct it on the
        // owned descriptor before writing or replacing the durable state.
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
        let before = self.staged_metadata(&file)?;
        let expected = [MAGIC, &Sha256::digest(&json)[..], &json].concat();
        file.write_all(&expected)?;
        sync(&file)?;
        self.verify_root()?;
        // Read through the pinned directory entry to catch substitution,
        // truncation and same-size edits before replacing a usable state.
        let staged = self.staged_identity(&before, &expected)?;
        // Recheck the grant after all blocking staging and readback. A
        // refusal leaves the previous durable state and private evidence.
        authorize()?;
        self.verify_after_authorization(staged, &expected)?;
        fs::rename(directory.join(STAGED), directory.join(STATE))?;
        sync(&self.directory)?;
        self.verify_root()?;
        self.state_seal = Some(self.published_seal(staged, &expected)?);
        self.contents = next;
        self.poisoned = false;
        Ok(())
    }

    fn staged_identity(&self, before: &fs::Metadata, expected: &[u8]) -> Result<Identity> {
        let (staged, bytes) = self.read_file(STAGED)?;
        verify_readback(
            staged,
            id(before),
            &bytes,
            expected,
            "staged journal file changed",
        )?;
        Ok(staged)
    }

    fn verify_after_authorization(&self, staged: Identity, expected: &[u8]) -> Result<()> {
        if self.recovery.is_some() {
            // The archive check can block. A substituted journal or staged
            // candidate must never overwrite the sole stopped witness.
            self.verify_root()?;
            let (inode, prior) = self.read_file(STATE)?;
            let (replacement, bytes) = self.read_file(STAGED)?;
            require(
                self.state_seal == Some((inode, Sha256::digest(prior).into()))
                    && replacement == staged
                    && bytes == expected,
                "recovery journal changed during authorization",
            )?;
        }
        Ok(())
    }

    fn published_seal(&self, staged: Identity, expected: &[u8]) -> Result<(Identity, Binding)> {
        let (identity, bytes) = self.read_state()?;
        verify_readback(
            identity,
            staged,
            &bytes,
            expected,
            "published journal differs from committed state",
        )?;
        Ok((identity, Sha256::digest(&bytes).into()))
    }

    /// Allocate before returning an externally visible generation; no number
    /// is reused on a successful restart, including an unused reservation.
    pub fn allocate_generation(&mut self) -> Result<u64> {
        let mut next = self.contents.clone();
        next.generation = next
            .generation
            .checked_add(1)
            .ok_or_else(|| invalid("journal generation exhausted"))?;
        let generation = next.generation;
        self.commit(next)?;
        Ok(generation)
    }

    /// Record the exact job before acknowledging submission. A generation
    /// can own more than one job, just as in the in-memory project.
    pub fn queue(&mut self, job: &str, binding: JobBinding) -> Result<()> {
        let mut next = self.contents.clone();
        next.records.push(Record {
            job: job.into(),
            binding,
            state: State::Queued,
        });
        self.commit(next)
    }

    fn transition(
        &mut self,
        job: &str,
        binding: JobBinding,
        update: impl FnOnce(&State) -> Result<State>,
    ) -> Result<()> {
        self.usable()?;
        let mut next = self.contents.clone();
        let record = next.record_mut(job, "unknown journal job")?;
        require(
            record.binding == binding,
            "journal submission or reservation binding differs",
        )?;
        let state = update(&record.state)?;
        if state == record.state {
            return Ok(());
        }
        record.state = state;
        self.commit(next)
    }

    /// Durably distinguish queued work from work that may have started;
    /// call before spawning the worker. Restart never assumes either is safe.
    pub fn running(&mut self, job: &str, binding: JobBinding) -> Result<()> {
        self.transition(job, binding, |state| match state {
            State::Queued => Ok(State::Running),
            _ => Err(invalid("journal job is not queued")),
        })
    }

    pub(super) fn admitting(
        &mut self,
        job: &str,
        binding: JobBinding,
        identity: Vec<u8>,
    ) -> Result<()> {
        self.transition(job, binding, |state| {
            require(*state == State::Queued, "missing queued admission")?;
            Ok(State::Admitting { identity })
        })
    }

    pub(super) fn plan_worker(
        &mut self,
        job: &str,
        seal: &PreparedSeal,
        identity: Vec<u8>,
    ) -> Result<()> {
        self.transition(job, seal.binding, |state| {
            require(
                matches!(state, State::Admitting { identity: original } if *original == identity),
                "different admission or generation already planned",
            )?;
            Ok(State::Starting {
                unit: seal.unit.clone(),
                plan: seal.plan,
                worker: Some(Box::new(WorkerPlan {
                    seal: seal.clone(),
                    identity,
                })),
            })
        })
    }

    pub(super) fn bind_worker(&mut self, job: &str, leaf: &LeafIdentity) -> Result<()> {
        self.transition(job, leaf.binding, |state| {
            let State::Starting {
                worker: Some(worker),
                ..
            } = state
            else {
                return Err(invalid("missing sealed startup"));
            };
            worker.validate(leaf.binding, &leaf.unit, leaf.plan)?;
            Ok(State::Bound {
                leaf: Box::new(leaf.clone()),
                worker: Some(worker.clone()),
            })
        })
    }

    // Earlier v2 Starting or Bound records without an owner seal remain
    // readable as unresolved observations. Never recover them by inference.
    pub(super) fn bound_worker(
        &self,
        job: &str,
        binding: JobBinding,
    ) -> Result<(&WorkerPlan, &LeafIdentity)> {
        match &self.record(job, binding)?.state {
            State::Bound {
                leaf,
                worker: Some(worker),
            } => Ok((worker, leaf)),
            _ => Err(invalid("worker identity not durably bound")),
        }
    }

    pub(super) fn worker(&self, job: &str, binding: JobBinding) -> Result<&LeafIdentity> {
        Ok(self.bound_worker(job, binding)?.1)
    }

    /// Persist the exact stop even if capture failed or a grant expired.
    /// This records evidence only and never releases a reservation.
    pub(super) fn mark_retired(
        &mut self,
        job: &str,
        retired: &Retired,
        capture: Option<&Captured>,
    ) -> Result<()> {
        self.record_stop(job, retired, capture, false)?;
        if let (Some(proof), Some((inode, hash))) = (retired.recovery(), self.state_seal) {
            self.recovery = Some((proof.clone(), inode, hash));
        }
        Ok(())
    }

    pub(super) fn mark_after_capture(
        &mut self,
        job: &str,
        retired: &Retired,
        capture: &Result<Captured>,
        token: &std::sync::atomic::AtomicBool,
    ) -> Result<bool> {
        // Only a completed capture for this exact leaf or a typed stop
        // signal can be cancelled. A coincident I/O failure remains held.
        let cancelled = token.load(std::sync::atomic::Ordering::Acquire)
            && confirms_cancellation(retired.identity(), capture.as_ref().map(Captured::identity));
        self.record_stop(job, retired, capture.as_ref().ok(), cancelled)?;
        Ok(cancelled)
    }

    fn record_stop(
        &mut self,
        job: &str,
        retired: &Retired,
        capture: Option<&Captured>,
        cancelled: bool,
    ) -> Result<()> {
        let leaf = retired.identity();
        self.transition(job, leaf.binding, |state| {
            let State::Bound {
                leaf: observed,
                worker: Some(worker),
            } = state
            else {
                return Err(invalid("missing worker at retirement"));
            };
            require(observed.as_ref() == leaf, "retired worker differs")?;
            let captured = capture
                .filter(|c| c.identity() == leaf)
                .map(|c| (c.child_pid, c.exit_code));
            Ok(State::Stopped {
                leaf: observed.clone(),
                evidence: Box::new(StopEvidence {
                    worker: worker.as_ref().clone(),
                    elapsed: retired.elapsed(),
                    captured,
                    cancelled,
                }),
            })
        })
    }

    pub(super) fn stopped_worker(&self, job: &str, retired: &Retired) -> Result<&StopEvidence> {
        let observed = retired.identity();
        match &self.record(job, observed.binding)?.state {
            State::Stopped { leaf, evidence }
                if leaf.as_ref() == observed && retired.elapsed() == evidence.elapsed =>
            {
                Ok(evidence)
            }
            _ => Err(invalid("missing exact retirement evidence")),
        }
    }

    /// Check the entire terminal replacement, including capacity, before
    /// retiring a ledger entry. The caller still holds our single-writer
    /// guard through release and publication.
    pub(super) fn prepare_retired(
        &self,
        job: &str,
        retired: &Retired,
        products: ProductSeal,
        child_pid: u32,
        status: TerminalStatus,
        envelope: Vec<u8>,
    ) -> Result<Publication> {
        let leaf = retired.identity();
        let evidence = self.stopped_worker(job, retired)?;
        require(
            !evidence.cancelled && evidence.captured.is_some(),
            "missing completed command capture",
        )?;
        let mut next = self.contents.clone();
        let record = next.record_mut(job, "missing retired worker")?;
        record.state = State::WorkerTerminal {
            leaf: Box::new(leaf.clone()),
            evidence: Some(Box::new(evidence.clone())),
            products: products.directory,
            files: Some(products.files),
            retained_bytes: Some(products.bytes),
            child_pid,
            status,
            envelope,
        };
        self.encode(&next)?;
        Ok(Publication {
            next,
            previous: self.state_seal,
        })
    }

    pub(super) fn prepare_cancelled_stop(
        &self,
        job: &str,
        retired: &Retired,
        envelope: Vec<u8>,
    ) -> Result<Publication> {
        let evidence = self.stopped_worker(job, retired)?;
        require(evidence.cancelled, "no verified post-dispatch cancellation")?;
        let mut next = self.contents.clone();
        let record = next.record_mut(job, "missing cancelled worker")?;
        record.state = State::WorkerCancelled {
            leaf: Box::new(retired.identity().clone()),
            evidence: Box::new(evidence.clone()),
            envelope,
        };
        self.encode(&next)?;
        Ok(Publication {
            next,
            previous: self.state_seal,
        })
    }

    /// Only the same replacement controller may settle its verified stop.
    /// The archive callback must independently authorize disposition, verify
    /// all private evidence, and never reenter either gate. Work and profile
    /// contents must already have been archived by the operator. This code
    /// neither deletes them nor trusts a lost command's provisional output.
    pub(super) fn settle_recovered(
        &mut self,
        job: &str,
        retired: &Retired,
        settlement: LossSettlement<'_>,
        envelope: Vec<u8>,
        mut authorize: impl FnMut() -> Result<Binding>,
    ) -> Result<()> {
        let evidence = self.stopped_worker(job, retired)?;
        let proof = retired
            .recovery()
            .ok_or_else(|| invalid("no recovery stop proof"))?;
        require(
            self.recovery.as_ref().is_some_and(|(token, inode, hash)| {
                Arc::ptr_eq(token, proof) && self.state_seal == Some((*inode, *hash))
            }) && proof.as_ref() == &evidence.worker.seal
                && !evidence.cancelled
                && evidence.captured.is_none()
                && settlement.archive != [0; 32],
            "different or unresolved recovery stop",
        )?;
        let leaf = retired.identity();
        let mut next = self.contents.clone();
        let record = next.record_mut(job, "missing recovered worker")?;
        record.state = State::WorkerLost {
            leaf: Box::new(leaf.clone()),
            evidence: Box::new(evidence.clone()),
            archive: settlement.archive,
            envelope,
        };
        self.encode(&next)?;
        let publication = Publication {
            next,
            previous: self.state_seal,
        };
        let retention = Retention {
            root: settlement.products,
            owner: self.binding,
            previous: self.retained_bytes()?,
            additional: 0,
        };
        let mut check = || {
            require(
                authorize()? == settlement.archive,
                "recovery archive differs",
            )?;
            require(
                matches!(fs::symlink_metadata(settlement.products.join(format!("receipt-{job}"))), Err(e) if e.kind() == io::ErrorKind::NotFound),
                "unexpected recovered products",
            )
        };
        check()?;
        settlement
            .pool
            .settle_loss(leaf.binding.ticket, settlement.claim, retention, |verify| {
                self.publish_retired(publication, || {
                    check()?;
                    verify()
                })?;
                Ok(LossProof(leaf.binding.ticket))
            })
    }

    pub(super) fn publish_retired(
        &mut self,
        publication: Publication,
        authorize: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        require(
            self.state_seal == publication.previous,
            "journal changed before publication",
        )?;
        self.commit_checked(publication.next, File::sync_all, authorize)
    }

    /// Only the trusted supervisor/broker may call this, after exact lease
    /// retirement and durable product sealing. No API performs automatic
    /// reconciliation or releases an admission reservation.
    pub fn publish_terminal(
        &mut self,
        job: &str,
        binding: JobBinding,
        status: TerminalStatus,
        envelope: Vec<u8>,
    ) -> Result<()> {
        self.transition(job, binding, |state| {
            let terminal = State::Terminal { status, envelope };
            match state {
                State::Queued if status != TerminalStatus::Succeeded => Ok(terminal),
                State::Running => Ok(terminal),
                prior if *prior == terminal => Ok(terminal),
                _ => Err(invalid(
                    "invalid or conflicting terminal journal transition",
                )),
            }
        })
    }

    pub(super) fn retained_bytes(&self) -> Result<u64> {
        self.records()?.iter().try_fold(0u64, |total, record| {
            let State::WorkerTerminal { retained_bytes, .. } = &record.state else {
                return Ok(total);
            };
            let bytes = retained_bytes.ok_or_else(|| invalid("missing retained disk charge"))?;
            total
                .checked_add(bytes)
                .ok_or_else(|| invalid("retained disk charge overflow"))
        })
    }

    pub fn binding(&self) -> Binding {
        self.binding
    }
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Check exact durable identity before performing a host transition.
    pub fn record(&self, job: &str, binding: JobBinding) -> Result<&Record> {
        let record = self
            .records()?
            .iter()
            .find(|record| record.job == job)
            .ok_or_else(|| invalid("unknown journal job"))?;
        require(
            record.binding == binding,
            "journal submission or reservation binding differs",
        )?;
        Ok(record)
    }

    /// Host-only recovery observation. Do not expose records to a prior
    /// session capability; the broker must re-authorize requests and validate
    /// artifact bytes against the exact saved manifest.
    pub fn records(&self) -> Result<&[Record]> {
        self.usable()?;
        Ok(&self.contents.records)
    }
}

#[test]
fn cancellation_evidence_distinguishes_reused_units_and_unrelated_io_errors() {
    // Compare identity data only. This check grants no authority to retire a worker.
    let identity = LeafIdentity {
        binding: JobBinding {
            generation: 1,
            submission: [2; 32],
            ticket: [3; 32],
        },
        unit: "generation.service".into(),
        invocation: "a".repeat(32),
        cgroup: "/sys/fs/cgroup/generation.service".into(),
        device: 1,
        inode: 2,
        mount: 3,
        gate_mount: 4,
        main_pid: 5,
        plan: Some([6; 32]),
    };
    assert!(confirms_cancellation(&identity, Ok(&identity.clone())));
    let mut reused = identity.clone();
    reused.invocation = "b".repeat(32);
    assert!(!confirms_cancellation(&identity, Ok(&reused)));
    let mut next = identity.clone();
    next.binding.generation += 1;
    assert!(!confirms_cancellation(&identity, Ok(&next)));
    let token = std::sync::atomic::AtomicBool::new(true);
    let cancelled = BuildCapture::check_cancelled(&token).unwrap_err();
    assert!(confirms_cancellation(&identity, Err(&cancelled)));
    let unrelated = io::Error::new(cancelled.kind(), cancelled.to_string());
    assert!(!confirms_cancellation(&identity, Err(&unrelated)));
}

#[cfg(test)]
#[path = "journal/tests.rs"]
mod tests;
