//! Durable, owner-private job metadata. No wire request opens this journal.
//! A terminal record is not a process-tree proof: the trusted caller must
//! establish retirement and seal all products before publishing it. Recovery
//! returns unsettled records unchanged; it never reclaims a ledger lease.
use super::admission::{checked_private_root, descriptor, pin_path};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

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

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(tag = "state", deny_unknown_fields)]
pub enum State {
    Queued,
    Running,
    Terminal {
        status: TerminalStatus,
        envelope: Vec<u8>,
    },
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
            if let State::Terminal { envelope, .. } = &record.state {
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
    poisoned: bool,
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
        require(
            id(&pinned.metadata()?) == identity,
            "journal root changed during opening",
        )?;
        let directory = File::open(descriptor(&pinned))?;
        require(
            id(&directory.metadata()?) == identity,
            "journal directory changed during opening",
        )?;
        directory.try_lock().map_err(io::Error::from)?;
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

    fn pin_state(&self) -> Result<File> {
        use rustix::fs::{openat, Mode, OFlags};
        Ok(File::from(openat(
            &self.directory,
            STATE,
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
        let pinned = self.pin_state()?;
        let meta = pinned.metadata()?;
        let owner = self.directory.metadata()?.uid();
        require(
            meta.is_file()
                && meta.uid() == owner
                && meta.mode() & 0o777 == 0o600
                && meta.nlink() == 1
                && meta.len() <= self.budget.bytes,
            "invalid journal state file",
        )?;
        let file = File::open(descriptor(&pinned))?;
        require(
            id(&file.metadata()?) == id(&meta),
            "journal state changed while opening",
        )?;
        let mut data = Vec::new();
        (&file)
            .take(self.budget.bytes.saturating_add(1))
            .read_to_end(&mut data)?;
        require(
            data.len() as u64 == meta.len() && id(&self.pin_state()?.metadata()?) == id(&meta),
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

    fn commit(&mut self, next: Contents) -> Result<()> {
        self.usable()?;
        next.validate(self.binding, self.budget)?;
        let json = serde_json::to_vec(&next).map_err(io::Error::other)?;
        let length = MAGIC
            .len()
            .checked_add(32)
            .and_then(|n| n.checked_add(json.len()))
            .ok_or_else(|| invalid("journal size overflow"))?;
        require(
            length as u64 <= self.budget.bytes,
            "journal metadata byte budget exceeded",
        )?;
        let directory = descriptor(&self.directory);
        // From here even a failed sync or rename may have visible effects.
        // Keep the staging file and fail closed instead of retrying blindly.
        self.poisoned = true;
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(directory.join(STAGED))?;
        file.write_all(MAGIC)?;
        file.write_all(&Sha256::digest(&json))?;
        file.write_all(&json)?;
        file.sync_all()?;
        self.verify_root()?;
        fs::rename(directory.join(STAGED), directory.join(STATE))?;
        self.directory.sync_all()?;
        self.verify_root()?;
        let (identity, bytes) = self.read_state()?;
        let expected = [MAGIC, &Sha256::digest(&json)[..], &json].concat();
        require(
            bytes == expected,
            "published journal differs from committed state",
        )?;
        self.state_seal = Some((identity, Sha256::digest(&bytes).into()));
        self.contents = next;
        self.poisoned = false;
        Ok(())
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
        let record = next
            .records
            .iter_mut()
            .find(|record| record.job == job)
            .ok_or_else(|| invalid("unknown journal job"))?;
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

#[cfg(test)]
#[path = "journal/tests.rs"]
mod tests;
