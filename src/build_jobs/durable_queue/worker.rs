//! Synchronous operator adapter for a single authorized, non-instrumented
//! source build. No client chooses a unit, command, profile or output path.
use super::{DurableQueue, SavedReceipt};
use crate::build_jobs::{
    admission, check_manifest, client, generation_supervisor as manager, journal, materialize,
    reserved, retained_products, snapshot, Artifact, Identity, Job, Product, Project, Receipt,
    Recipe, Status,
};
use anyhow::{ensure, Context, Result};
use journal::{JobBinding, TerminalStatus, NO_CAPTURE};
use manager::{LeafIdentity, Prepared};
use serde::de::IgnoredAny;
use std::fs::{self, DirBuilder};
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

type Directory = (u64, u64, u64);

fn product_root(policy: &reserved::Policy, job: &str) -> Result<PathBuf> {
    // Only journal-validated or locally generated identifiers reach here.
    Ok(policy.retained_root()?.join(format!("receipt-{job}")))
}

fn missing_products(policy: &reserved::Policy, job: &str) -> Result<bool> {
    Ok(matches!(fs::symlink_metadata(product_root(policy, job)?),
        Err(error) if error.kind() == io::ErrorKind::NotFound))
}

fn root_identity(path: &Path) -> Result<Directory> {
    let (device, inode) = admission::checked_private_root(path)?;
    Ok((
        device,
        inode,
        admission::fd_mount_id(&admission::pin_path(path)?)?,
    ))
}

fn valid_leaf(leaf: &LeafIdentity) -> bool {
    leaf.plan.is_some()
        && leaf.main_pid > 0
        && leaf.invocation.len() == 32
        && leaf.invocation.bytes().all(|c| c.is_ascii_hexdigit())
        && leaf.invocation.bytes().any(|c| c != b'0')
        && leaf.cgroup.starts_with("/sys/fs/cgroup")
        && leaf.cgroup.file_name() == Some(std::ffi::OsStr::new(&leaf.unit))
}

pub(super) fn cancelled_envelope(
    receipt: &Receipt,
    leaf: &LeafIdentity,
    stopped: &journal::StopEvidence,
) -> Result<Vec<u8>> {
    ensure!(
        valid_leaf(leaf)
            && stopped.cancelled
            && receipt.status == Status::Cancelled
            && receipt.exit_code.is_none()
            && receipt.error.is_none()
            && receipt.identity.recipe == Recipe::Build
            && receipt
                .queued_for
                .is_some_and(|wait| wait < receipt.identity.limits.time)
            && receipt.elapsed >= stopped.elapsed
            && serde_json::to_vec(&receipt.identity)? == stopped.worker.identity
            && DurableQueue::binding(&receipt.identity, leaf.binding.ticket)? == leaf.binding,
        "invalid cancelled generation"
    );
    Ok(serde_json::to_vec(&(
        receipt,
        "supervised-cancel-v1",
        leaf,
    ))?)
}

fn lost_receipt(
    project: &Project,
    record: &journal::Record,
    stopped: &journal::StopEvidence,
) -> Result<Receipt> {
    let saved: super::SavedInput = serde_json::from_slice(&stopped.worker.identity)?;
    Ok(Receipt {
        identity: saved.restore(project, record)?,
        status: Status::Failed,
        exit_code: None,
        // The surviving observation is the replacement controller's stop
        // interval. Never invent queue, dispatch or command timing after loss.
        elapsed: stopped.elapsed,
        queued_for: None,
        error: Some(NO_CAPTURE.into()),
    })
}

pub(super) fn lost_envelope(
    receipt: &Receipt,
    leaf: &LeafIdentity,
    stopped: &journal::StopEvidence,
    archive: journal::Binding,
) -> Result<Vec<u8>> {
    ensure!(
        valid_leaf(leaf)
            && !stopped.cancelled
            && stopped.captured.is_none()
            && receipt.status == Status::Failed
            && receipt.exit_code.is_none()
            && receipt.error.as_deref() == Some(NO_CAPTURE)
            && receipt.queued_for.is_none()
            && receipt.elapsed == stopped.elapsed
            && archive != [0; 32]
            && receipt.identity.recipe == Recipe::Build
            && serde_json::to_vec(&receipt.identity)? == stopped.worker.identity
            && DurableQueue::binding(&receipt.identity, leaf.binding.ticket)? == leaf.binding,
        "invalid recovered worker loss"
    );
    Ok(serde_json::to_vec(&(
        receipt,
        journal::LOSS_VERSION,
        leaf,
        archive,
    ))?)
}

pub(super) fn envelope(
    receipt: &Receipt,
    manifest: &[Artifact],
    leaf: &LeafIdentity,
    child_pid: u32,
) -> Result<(TerminalStatus, Vec<u8>)> {
    let input = &receipt.identity;
    ensure!(
        valid_leaf(leaf)
            && child_pid > 0
            && child_pid != leaf.main_pid
            && input.recipe == Recipe::Build
            && receipt
                .exit_code
                .is_some_and(|code| (0..=255).contains(&code))
            && receipt.error.is_none()
            && receipt
                .queued_for
                .is_some_and(|time| time < input.limits.time)
            && receipt.elapsed <= input.limits.time
            && DurableQueue::binding(input, leaf.binding.ticket)? == leaf.binding,
        "invalid supervised build receipt"
    );
    check_manifest(receipt, manifest, input.limits.output_bytes)?;
    let status = completed_status(receipt.status)?;
    Ok((
        status,
        serde_json::to_vec(&(receipt, manifest, "supervised-build-v1", leaf, child_pid))?,
    ))
}

fn completed_status(status: Status) -> Result<TerminalStatus> {
    match status {
        Status::Succeeded => Ok(TerminalStatus::Succeeded),
        Status::Failed => Ok(TerminalStatus::Failed),
        _ => anyhow::bail!("missing completed build command"),
    }
}

pub(super) fn restore(
    project: &Project,
    policy: &reserved::Policy,
    record: &journal::Record,
) -> Result<Job> {
    if let journal::State::WorkerLost {
        leaf,
        evidence,
        archive,
        envelope,
    } = &record.state
    {
        let receipt = lost_receipt(project, record, evidence)?;
        ensure!(
            leaf.binding == record.binding
                && lost_envelope(&receipt, leaf, evidence, *archive)? == *envelope
                && missing_products(policy, &record.job)?,
            "recovered worker or product inventory changed"
        );
        return Ok(Job {
            receipt,
            cancel: Arc::new(AtomicBool::new(false)),
            worker: None,
            products: Vec::new(),
        });
    }
    if let journal::State::WorkerCancelled {
        leaf,
        evidence,
        envelope,
    } = &record.state
    {
        let (saved, _, _): (SavedReceipt, IgnoredAny, IgnoredAny) =
            serde_json::from_slice(envelope).context("invalid cancelled worker receipt")?;
        let receipt = saved.restore(project, record)?;
        ensure!(
            leaf.binding == record.binding
                && cancelled_envelope(&receipt, leaf, evidence)? == *envelope
                && missing_products(policy, &record.job)?,
            "cancelled generation or product inventory changed"
        );
        return Ok(Job {
            receipt,
            cancel: Arc::new(AtomicBool::new(false)),
            worker: None,
            products: Vec::new(),
        });
    }
    let journal::State::WorkerTerminal {
        leaf,
        evidence: Some(evidence),
        products: directory,
        files: Some(files),
        retained_bytes: Some(charge),
        child_pid,
        status,
        envelope: bytes,
    } = &record.state
    else {
        anyhow::bail!("missing supervised build history")
    };
    let (saved, items, _, _, _): (
        SavedReceipt,
        Vec<client::Item>,
        IgnoredAny,
        IgnoredAny,
        IgnoredAny,
    ) = serde_json::from_slice(bytes).context("invalid supervised build receipt")?;
    let receipt = saved.restore(project, record)?;
    let manifest = items
        .into_iter()
        .map(client::Item::checked)
        .collect::<Result<Vec<_>>>()?;
    let (expected, encoded) = envelope(&receipt, &manifest, leaf, *child_pid)?;
    ensure!(
        leaf.binding == record.binding
            && expected == *status
            && encoded == *bytes
            && serde_json::to_vec(&receipt.identity)? == evidence.worker.identity
            && evidence.captured == receipt.exit_code.map(|code| (*child_pid, code)),
        "supervised terminal envelope differs"
    );
    let root = product_root(policy, &record.job)?;
    ensure!(
        root_identity(&root)? == *directory,
        "retained product directory replaced"
    );
    manager::VolumeWatch::verify_products(&root, policy.disk_bytes())?;
    let verified =
        retained_products::verify(&root, &receipt, &manifest, project.limits.output_bytes)?;
    ensure!(
        verified.files() == files.as_slice(),
        "retained product file replaced"
    );
    ensure!(
        root_identity(&root)? == *directory
            && verified.retained_bytes(&root)? == *charge
            && *charge <= policy.disk_bytes(),
        "retained product directory or charge changed"
    );
    Ok(Job {
        receipt,
        cancel: Arc::new(AtomicBool::new(false)),
        worker: None,
        products: verified.into_products(),
    })
}

/// Only the trusted host constructs this capability. Hold the physical
/// reservation through the call. The host must check live authority and
/// the operator's configured storage policy through dispatch and publication.
/// An expired execution grant cannot prevent stop. A client cannot supply
/// this check.
pub struct SupervisedBuild<'a> {
    pub policy: &'a reserved::Policy,
    pub supervisor: &'a manager::Supervisor,
    pub worker: &'a manager::Tool,
    pub gate: &'a manager::Tool,
    pub limits: manager::Limits,
    pub cancelled: &'a Arc<AtomicBool>,
    pub check_grant_and_quota: &'a mut dyn FnMut(&Identity) -> Result<()>,
}

/// A stop-only operator capability. No execution grant, disk headroom or
/// cancellation token is required to stop this exact authenticated leaf.
pub struct RecoveryStop<'a> {
    pub policy: &'a reserved::Policy,
    pub supervisor: &'a manager::Supervisor,
    pub worker: &'a manager::Tool,
    pub gate: &'a manager::Tool,
    pub limits: manager::Limits,
    pub authorize_retirement: &'a mut dyn FnMut(&Identity) -> Result<()>,
}

struct Approval<'a, 'host> {
    owner: &'a mut SupervisedBuild<'host>,
    project: &'a Project,
    identity: &'a Identity,
    queue: &'a DurableQueue,
    binding: JobBinding,
    deadline: Instant,
    work: &'a Path,
    source: &'a snapshot::Snapshot,
    watch: manager::VolumeWatch,
}

impl Approval<'_, '_> {
    fn check(&mut self) -> Result<()> {
        self.queue.check_policy(self.project, self.owner.policy)?;
        let reserved = self
            .project
            .reservations
            .get(&self.identity.job)
            .context("missing supervised reservation")?;
        reserved.check_worker(self.binding.ticket)?;
        self.check_authority()
    }

    // Also called with the journal and exact ledger claim already locked.
    // Neither this method nor the operator callback may reacquire them.
    fn check_authority(&mut self) -> Result<()> {
        self.owner.policy.check(self.project)?;
        let reserved = self
            .project
            .reservations
            .get(&self.identity.job)
            .context("missing supervised reservation")?;
        ensure!(
            fs::read_dir(&reserved.profiles)?.next().is_none(),
            "unexpected coverage producer"
        );
        ensure!(
            snapshot::capture(
                &self.work.join("input"),
                Path::new(&self.identity.entry),
                self.identity.limits.files,
                self.identity.limits.input_bytes,
            )? == *self.source,
            "supervised build input changed"
        );
        (self.owner.check_grant_and_quota)(self.identity)?;
        self.owner.policy.dispatch_compiler(self.project)?;
        self.watch.observe()?;
        self.check_control()
    }

    fn check_control(&self) -> Result<()> {
        ensure!(
            !self.owner.cancelled.load(Ordering::Acquire) && Instant::now() < self.deadline,
            "supervised build cancelled or expired"
        );
        Ok(())
    }

    // Withdrawal authorizes no new work or products. An execution grant
    // may already have expired or its supervisor pipe may be closed.
    fn publish_cancelled(
        &self,
        retired: &manager::Retired,
        waited: std::time::Duration,
        elapsed: std::time::Duration,
    ) -> Result<Receipt> {
        let id = &self.identity.job;
        let policy = self.owner.policy;
        self.queue.check_policy(self.project, policy)?;
        let reservation = self
            .project
            .reservations
            .get(id)
            .context("missing cancelled worker claim")?;
        let check = || -> Result<()> {
            ensure!(
                self.owner.cancelled.load(Ordering::Acquire)
                    && retired.identity().binding == self.binding
                    && missing_products(policy, id)?
                    && fs::read_dir(&reservation.profiles)?.next().is_none(),
                "cancelled worker authority or product inventory changed"
            );
            policy.check(self.project)?;
            manager::VolumeWatch::verify_products(self.work, policy.disk_bytes())?;
            Ok(())
        };
        check()?;
        let receipt = Receipt {
            identity: self.identity.clone(),
            status: Status::Cancelled,
            exit_code: None,
            error: None,
            queued_for: Some(waited),
            elapsed,
        };
        self.queue
            .journal()?
            .commit_cancelled_worker(receipt, retired, policy, reservation, &check)
    }

    fn verify_leaf(&mut self, leaf: &LeafIdentity) -> Result<()> {
        ensure!(
            self.queue
                .journal()?
                .worker(&self.identity.job, self.binding)?
                == leaf,
            "supervisor leaf differs from durable identity"
        );
        self.check()
    }
}

impl journal::Journal {
    pub(in crate::build_jobs) fn plan_source_build(
        &mut self,
        identity: &Identity,
        seal: &manager::PreparedSeal,
    ) -> Result<()> {
        self.plan_worker(&identity.job, seal, serde_json::to_vec(identity)?)?;
        Ok(())
    }

    // The journal guard covers the stopped evidence and the ledger transaction.
    // Recheck authority under both locks after staging, before publication.
    pub(in crate::build_jobs) fn commit_cancelled_worker(
        &mut self,
        receipt: Receipt,
        retired: &manager::Retired,
        policy: &reserved::Policy,
        reservation: &reserved::Reservation,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<Receipt> {
        let id = &receipt.identity.job;
        let bytes = cancelled_envelope(
            &receipt,
            retired.identity(),
            self.stopped_worker(id, retired)?,
        )?;
        let publication = self.prepare_cancelled_stop(id, retired, bytes)?;
        let retention = admission::Retention {
            root: policy.retained_root()?,
            owner: self.binding(),
            previous: self.retained_bytes()?,
            additional: 0,
        };
        reservation.publish_worker(retired, retention, receipt, |_| {
            self.publish_retired(publication, || check().map_err(io::Error::other))
        })
    }
}

impl manager::Authorization for Approval<'_, '_> {
    fn record_running(&mut self, prepared: &Prepared) -> io::Result<()> {
        let mut start = || -> Result<()> {
            ensure!(prepared.binding() == self.binding, "supervisor job differs");
            self.owner
                .policy
                .check_worker_limits(prepared, self.identity.limits.time)?;
            self.check()?;
            let seal = prepared.seal()?;
            ensure!(
                seal.binding == self.binding
                    && seal.unit == prepared.unit()
                    && Some(seal.plan) == prepared.plan()
                    && seal.affinity == prepared.affinity()
                    && seal.limits == prepared.limits(),
                "prepared worker seal differs"
            );
            self.queue
                .journal()?
                .plan_source_build(self.identity, seal)?;
            self.check()
        };
        start().map_err(io::Error::other)
    }

    fn bind_leaf(&mut self, leaf: &LeafIdentity) -> io::Result<()> {
        let mut bind = || -> Result<()> {
            ensure!(leaf.binding == self.binding, "different generation");
            self.check()?;
            self.queue
                .journal()?
                .bind_worker(&self.identity.job, leaf)?;
            self.verify_leaf(leaf)
        };
        bind().map_err(io::Error::other)
    }

    fn authorize_dispatch(&mut self, leaf: &LeafIdentity) -> io::Result<()> {
        self.verify_leaf(leaf).map_err(io::Error::other)
    }
}

// A prewrite refusal proves the old queue is still intact. Any other
// journal write failure may have made the admission durable.
fn record_admission(
    recording: &mut bool,
    journal: &mut journal::Journal,
    id: &str,
    binding: JobBinding,
    submitted: Vec<u8>,
) -> io::Result<()> {
    *recording = true;
    let result = journal.admitting(id, binding, submitted);
    if result.as_ref().is_err_and(journal::rejected_before_write) {
        *recording = false;
    }
    result
}

fn admission_requires_hold(recording: bool, error: &io::Error) -> bool {
    recording || admission::may_be_published(error)
}

impl DurableQueue {
    // The pending slot and the release proof must change together if
    // either durable handoff may have become visible before an error.
    pub(in crate::build_jobs) fn start_recorded_build(
        &self,
        submission: (&str, Vec<u8>),
        binding: JobBinding,
        reservation: &mut reserved::Reservation,
        pending: &mut Option<crate::build_jobs::PendingAdmission>,
        available: &admission::Available,
        watch: &manager::VolumeWatch,
    ) -> Result<bool> {
        let (id, submitted) = submission;
        let mut recording = false;
        let result = reservation.start_recorded(available, || {
            // Refresh free space under the same ledger gate that verified
            // this job against the aggregate reservation and current peers.
            watch.observe()?;
            let mut journal = self.journal().map_err(io::Error::other)?;
            record_admission(&mut recording, &mut journal, id, binding, submitted)
        });
        if let Err(error) = &result {
            if admission_requires_hold(recording, error) {
                reservation.before_spawn();
                *pending = None;
            }
        }
        Ok(result?)
    }
}

impl crate::build_jobs::PendingAdmission {
    // Bind the later grant recheck to the snapshot actually staged. A failed
    // write or cancellation cannot authorize dispatch or settle the lease.
    pub(in crate::build_jobs) fn stage_source(
        &self,
        watch: &manager::VolumeWatch,
        work: &Path,
        budget: u64,
        deadline: Instant,
        cancelled: &AtomicBool,
    ) -> Result<&snapshot::Snapshot> {
        watch.observe()?;
        materialize(work, &self.snapshot, budget, deadline, cancelled)?;
        Ok(&self.snapshot)
    }
}

impl Project {
    /// Operator-only stop of a still-live original gate under exclusive
    /// ownership of the same journal and retained store. The host grants
    /// recovery separately, excluding other controllers and source writers.
    /// No worker can be launched here. Even proven retirement leaves the
    /// journal unresolved and the ticket charged pending reconciliation.
    pub fn retire_bound_build(
        &self,
        journal: &mut journal::Journal,
        job: &str,
        expected: JobBinding,
        owner: &mut RecoveryStop<'_>,
    ) -> Result<manager::Retired> {
        let policy = owner.policy;
        self.check_recovery_owner(journal, policy)?;
        let (worker, leaf) = journal.bound_worker(job, expected)?;
        journal.check_stop_capacity()?;
        let saved: super::SavedInput = serde_json::from_slice(&worker.identity)?;
        let identity = saved.restore(self, journal.record(job, expected)?)?;
        let seal = &worker.seal;
        ensure!(
            serde_json::to_vec(&identity)? == worker.identity
                && identity.recipe == Recipe::Build
                && owner.worker.path() == self.compiler
                && owner.limits == seal.limits,
            "original build identity, compiler or limits differ"
        );
        policy.check_placement(seal.limits, &seal.affinity, self.limits.time)?;
        let work = self.storage.join(job);
        let profiles = policy.recovery_profiles(job);
        let entry = Path::new(&identity.entry);
        let capture = manager::BuildCapture {
            worker: owner.worker,
            entry,
            work: &work,
            profiles: &profiles,
            snapshot: &identity.snapshot,
            files: identity.limits.files,
            input_limit: identity.limits.input_bytes,
            output_limit: identity.limits.output_bytes,
            // The previous execution grant cannot be renewed by reopening.
            deadline: Instant::now(),
            host_limits: identity.host_limits.worker_settings(),
        };
        let approve = &mut owner.authorize_retirement;
        let retirement = owner.supervisor.retire_recovered(
            seal,
            leaf,
            owner.gate,
            &capture,
            |candidate, observed| {
                let recheck = || -> Result<()> {
                    ensure!(
                        candidate == seal
                            && observed == leaf
                            && capture.plan_digest()? == seal.plan,
                        "different recovery generation"
                    );
                    ensure!(
                        self.capture(entry)?.digest == identity.snapshot,
                        "changed recovery source"
                    );
                    policy.confirm_build_claim(self, job, expected.ticket)?;
                    ensure!(
                        policy.journal_binding(self)? == journal.binding()
                            && journal.bound_worker(job, expected)? == (worker, leaf),
                        "recovery authority changed"
                    );
                    Ok(())
                };
                recheck().map_err(io::Error::other)?;
                approve(&identity).map_err(io::Error::other)?;
                recheck().map_err(io::Error::other)
            },
        )?;
        ensure!(retirement.identity() == leaf, "different retired worker");
        journal.mark_retired(job, &retirement, None)?;
        Ok(retirement)
    }

    fn check_recovery_owner(
        &self,
        journal: &journal::Journal,
        policy: &reserved::Policy,
    ) -> Result<()> {
        ensure!(
            self.current.is_none()
                && self.editor.is_none()
                && self.durable.is_none()
                && self.jobs.is_empty()
                && self.reservations.is_empty()
                && self.pending.is_none(),
            "worker recovery requires a fresh sealed project"
        );
        policy.require_enforced()?;
        policy.journal_separate(journal.root())?;
        ensure!(
            [&self.root, &self.storage, &self.output, &self.compiler]
                .iter()
                .all(|path| !path.starts_with(journal.root()) && !journal.root().starts_with(path)),
            "journal overlaps project resources"
        );
        ensure!(
            policy.journal_binding(self)? == journal.binding(),
            "recovery policy differs"
        );
        Ok(())
    }

    /// Separate operator authorization after retire_bound_build. Keep the
    /// same exclusive journal, product lock and original reservation. Before
    /// calling, archive the exact Bound and Stopped journals, charged ledger,
    /// source, work identities, unfinished bytes and proof hashes outside the
    /// service under an independent storage reservation. Leave the original
    /// private work and profile directories empty and in place. Never call
    /// this with a client request, an ordinary stop or a new journal handle.
    ///
    /// The callback independently verifies the archive and returns its
    /// approved digest. It must not acquire either gate. Only after success
    /// can the operator remove the empty directories and reopen the project.
    pub fn settle_retired_build(
        &self,
        journal: &mut journal::Journal,
        job: &str,
        retired: &manager::Retired,
        policy: &reserved::Policy,
        archive: journal::Binding,
        mut authorize: impl FnMut(&Identity) -> Result<journal::Binding>,
    ) -> Result<Receipt> {
        self.check_recovery_owner(journal, policy)?;
        let leaf = retired.identity();
        let stopped = journal.stopped_worker(job, retired)?;
        let seal = &stopped.worker.seal;
        policy.check_placement(seal.limits, &seal.affinity, self.limits.time)?;
        let receipt = lost_receipt(self, journal.record(job, leaf.binding)?, stopped)?;
        let envelope = lost_envelope(&receipt, leaf, stopped, archive)?;
        let claim = policy.recovery_claim(self, job)?;
        let products = policy.retained_root()?;
        let binding = journal.binding();
        let others: Vec<_> = journal
            .records()?
            .iter()
            .filter(|r| r.job != job)
            .cloned()
            .collect();
        policy
            .pool()
            .check_retired(&others.iter().map(|r| r.binding.ticket).collect())?;
        let mut check = || -> Result<journal::Binding> {
            let approved = authorize(&receipt.identity)?;
            ensure!(
                binding == policy.journal_binding(self)?
                    && self.capture(Path::new(&receipt.identity.entry))?.digest
                        == receipt.identity.snapshot,
                "recovery policy or source changed"
            );
            let mut expected = std::collections::BTreeSet::new();
            for record in &others {
                self.history_item(policy, record)?;
                if matches!(record.state, journal::State::WorkerTerminal { .. }) {
                    expected.insert(std::ffi::OsString::from(format!("receipt-{}", record.job)));
                }
            }
            let actual = fs::read_dir(products)?
                .map(|item| item.map(|entry| entry.file_name()))
                .collect::<io::Result<std::collections::BTreeSet<_>>>()?;
            ensure!(actual == expected, "recovery product inventory changed");
            Ok(approved)
        };
        journal.settle_recovered(
            job,
            retired,
            journal::LossSettlement {
                pool: policy.pool(),
                claim: &claim,
                products,
                archive,
            },
            envelope,
            || check().map_err(io::Error::other),
        )?;
        Ok(receipt)
    }

    pub(in crate::build_jobs) fn run_durable_build(
        &mut self,
        session: u64,
        id: &str,
        available: &admission::Available,
        owner: &mut SupervisedBuild<'_>,
    ) -> Result<bool> {
        self.run_durable_build_with(session, id, available, owner, |_| {})
    }

    pub(in crate::build_jobs) fn run_durable_build_with(
        &mut self,
        session: u64,
        id: &str,
        available: &admission::Available,
        owner: &mut SupervisedBuild<'_>,
        on_admitted: impl FnOnce(std::time::Duration),
    ) -> Result<bool> {
        let queue = &self
            .durable
            .as_ref()
            .context("missing durable queue")?
            .worker_handle();
        queue.check_policy(self, owner.policy)?;
        owner.policy.require_enforced()?;
        owner.policy.retained_root()?;
        owner.policy.dispatch_compiler(self)?;
        let pending = self
            .pending
            .as_ref()
            .context("missing durable submission")?;
        ensure!(
            pending.id == id && pending.session == session && pending.rust.is_none(),
            "durable submission or authority differs"
        );
        let job = self.jobs.get(id).context("unknown durable job")?;
        let identity = job.receipt.identity.clone();
        let entry = &identity.entry;
        ensure!(
            identity.recipe == Recipe::Build
                && job.receipt.status == Status::Queued
                && identity.snapshot == pending.snapshot.digest
                && *entry == pending.snapshot.entry
                && (entry.ends_with(".watt") || entry.ends_with(".wat"))
                && !entry.chars().any(char::is_control)
                && owner.worker.path() == self.compiler
                && format!(
                    "{:x}",
                    sha2::digest::Output::<sha2::Sha256>::from(owner.worker.digest())
                ) == self.pin,
            "expected a sealed source build"
        );
        let reservation = self.reservations.get(id).context("missing pending lease")?;
        queue.check_queued(&identity, reservation)?;
        let binding = DurableQueue::binding(&identity, reservation.journal_ticket()?)?;
        let prepared = owner.supervisor.prepare(binding, owner.limits)?;
        owner
            .policy
            .check_worker_limits(&prepared, self.limits.time)?;
        (owner.check_grant_and_quota)(&identity)?;
        ensure!(
            !owner.cancelled.load(Ordering::Acquire) && pending.since.elapsed() < self.limits.time,
            "expired or cancelled pending build"
        );
        let work = self.storage.join(id);
        let watch = owner.policy.storage_watch(&work, &reservation.profiles)?;
        let reservation = self
            .reservations
            .get_mut(id)
            .context("missing pending lease")?;
        if !queue.start_recorded_build(
            (id, serde_json::to_vec(&identity)?),
            binding,
            reservation,
            &mut self.pending,
            available,
            &watch,
        )? {
            return Ok(false);
        }
        // Never allow the ordinary cancellation path to release a lease
        // after this point. Loss at any step leaves the exact inputs, ledger
        // claim and latest confirmed state for explicit reconciliation.
        reservation.before_spawn();
        let profiles = reservation.profiles.clone();
        let pending = self.pending.take().context("missing captured build")?;
        let job = self.jobs.get_mut(id).context("missing admitted job")?;
        job.receipt.status = Status::Running;
        let waited = pending.since.elapsed();
        job.receipt.queued_for = Some(waited);
        ensure!(waited < self.limits.time, "expired during admission");
        let start = Instant::now();
        on_admitted(waited);
        let deadline = start
            .checked_add(self.limits.time)
            .context("invalid build deadline")?;
        let budget = self.limits.input_bytes.min(owner.policy.disk_bytes());
        let cancelled = owner.cancelled;
        let source = pending.stage_source(&watch, &work, budget, deadline, cancelled)?;
        let supervisor = owner.supervisor;
        let gate = owner.gate;
        let capture = manager::BuildCapture {
            worker: owner.worker,
            entry: Path::new(entry),
            work: &work,
            profiles: &profiles,
            snapshot: &identity.snapshot,
            files: identity.limits.files,
            input_limit: identity.limits.input_bytes,
            output_limit: identity.limits.output_bytes,
            deadline,
            host_limits: identity.host_limits.worker_settings(),
        };
        let mut approval = Approval {
            project: self,
            owner,
            queue,
            identity: &identity,
            binding,
            work: &work,
            deadline,
            source,
            watch,
        };
        let mut active =
            supervisor.start_build(prepared, gate, &capture, &mut approval, cancelled)?;
        // This exact identity passed the final durable authorization.
        // A later read failure cannot prevent retirement of our own unit.
        // Publication still needs a fresh matching record after retirement.
        let recorded = active.identity().clone();
        let captured =
            capture.capture_monitored(&mut active, cancelled, || approval.watch.observe());
        // Even a failed command exchange needs retirement of the exact
        // previously identified leaf. A missing capture is never success.
        let retired = supervisor.retire(&active, &recorded)?;
        // Record a positive stop even if the capture failed or a late
        // cancellation prevents publication. Never turn it into a release.
        let withdrawn = queue
            .journal()?
            .mark_after_capture(id, &retired, &captured, cancelled)?;
        if withdrawn {
            let receipt = approval.publish_cancelled(&retired, waited, start.elapsed())?;
            return self.finish_supervised(id, receipt, Vec::new());
        }
        let captured = captured?;
        ensure!(
            retired.identity() == captured.identity(),
            "wrong build producer"
        );
        queue.journal()?.stopped_worker(id, &retired)?;
        approval.check()?;
        let receipt = Receipt {
            identity: identity.clone(),
            status: if captured.exit_code == 0 {
                Status::Succeeded
            } else {
                Status::Failed
            },
            exit_code: Some(captured.exit_code),
            queued_for: Some(waited),
            elapsed: start.elapsed(),
            error: None,
        };
        let mut products = Vec::new();
        for (name, bytes) in [("stdout", captured.stdout), ("stderr", captured.stderr)] {
            if !bytes.is_empty() {
                products.push(Product::new(name, "application/octet-stream", bytes));
            }
        }
        if let Some(module) = captured.module {
            products.push(Product::new("module.wasm", "application/wasm", module));
        }
        let manifest: Vec<_> = products
            .iter()
            .map(|product| product.info().clone())
            .collect();
        let (status, encoded) =
            envelope(&receipt, &manifest, retired.identity(), captured.child_pid)?;
        let data = products
            .iter()
            .map(|product| Ok((product.info().clone(), product.verified()?)))
            .collect::<Result<Vec<_>>>()?;
        let root = product_root(approval.owner.policy, id)?;
        DirBuilder::new().mode(0o700).create(&root)?;
        let directory = root_identity(&root)?;
        approval.watch = approval.watch.with_products(&root)?;
        let mut sizes = data.iter().map(|(_, bytes)| bytes.len() as u64);
        let additional = sizes.try_fold(0, retained_products::add_payload_bytes)?;
        let reserved = retained_products::reservation(&manifest)?;
        approval.watch.reserve_products(additional, reserved)?;
        let sealed = retained_products::seal(&root, &receipt, &data, self.limits.output_bytes)?;
        approval.watch.observe()?;
        ensure!(
            root_identity(&root)? == directory,
            "retained product root changed"
        );
        queue.journal()?.stopped_worker(id, &retired)?;
        approval.check()?;
        let mut journal = queue.journal()?;
        let charge = sealed.retained_bytes(&root)?;
        ensure!(
            charge == reserved,
            "retained reservation changed while sealing"
        );
        let store = approval.owner.policy.retained_root()?.to_owned();
        let retention = admission::Retention {
            root: &store,
            owner: journal.binding(),
            previous: journal.retained_bytes()?,
            additional: charge,
        };
        let publication = journal.prepare_retired(
            id,
            &retired,
            journal::ProductSeal {
                directory,
                files: sealed.files().to_vec(),
                bytes: charge,
            },
            captured.child_pid,
            status,
            encoded,
        )?;
        // The journal may be durable while the ledger still charges this
        // ticket after a crash. Neither live nor restored readers can see
        // the result until the original ledger confirms retirement.
        let lease = self
            .reservations
            .get(id)
            .context("missing generation lease")?;
        let publish = |candidate: &Receipt| {
            approval.check_authority().map_err(io::Error::other)?;
            journal.publish_retired(publication, || {
                sealed
                    .verify_after_grant(&root, candidate, charge, || approval.check_authority())
                    .map_err(io::Error::other)?;
                approval.check_control().map_err(io::Error::other)
            })
        };
        let receipt = lease.publish_worker(&retired, retention, receipt, publish)?;
        self.finish_supervised(id, receipt, sealed.into_products())
    }

    fn finish_supervised(
        &mut self,
        id: &str,
        receipt: Receipt,
        products: Vec<Product>,
    ) -> Result<bool> {
        self.reservations
            .get_mut(id)
            .context("missing generation lease")?
            .worker_published()?;
        self.reservations.remove(id);
        let job = self.jobs.get_mut(id).context("missing completed build")?;
        job.receipt = receipt;
        job.products = products;
        Ok(true)
    }
}

#[test]
fn only_completed_commands_have_a_build_terminal_status() -> Result<()> {
    assert_eq!(
        completed_status(Status::Succeeded)?,
        TerminalStatus::Succeeded
    );
    assert_eq!(completed_status(Status::Failed)?, TerminalStatus::Failed);
    for status in [Status::Queued, Status::Running, Status::Cancelled] {
        assert_eq!(
            completed_status(status).unwrap_err().to_string(),
            "missing completed build command"
        );
    }
    Ok(())
}

#[test]
fn admission_distinguishes_prewrite_refusal_from_unsettled_journal() -> Result<()> {
    use crate::build_jobs::Scratch;
    use journal::{Budget, Journal, State};
    use sha2::{Digest, Sha256};

    let home = PathBuf::from(std::env::var_os("HOME").context("private HOME")?);
    let uuid = fs::read_to_string("/proc/sys/kernel/random/uuid")?;
    let root = home.join(format!(".watt-admission-test-{}", uuid.trim()));
    DirBuilder::new().mode(0o700).create(&root)?;
    let _scratch = Scratch(root.clone());
    let owner = [7; 32];
    let budget = Budget {
        bytes: 16384,
        jobs: 1,
    };
    let mut journal = Journal::initialize(&root, owner, budget)?;
    let submission = br#"{"job":"attempt"}"#;
    let binding = JobBinding {
        generation: journal.allocate_generation()?,
        ticket: [8; 32],
        submission: Sha256::new_with_prefix(b"watt-build-submission-v1\0")
            .chain_update(submission)
            .finalize()
            .into(),
    };
    journal.queue("attempt", binding)?;
    drop(journal);
    let prior = fs::read(root.join("journal"))?;
    let staged = root.join("journal.next");
    for uncertain in [false, true] {
        let bytes = if uncertain {
            budget.bytes
        } else {
            prior.len() as u64
        };
        let mut journal = Journal::open(&root, owner, Budget { bytes, ..budget })?;
        if uncertain {
            fs::write(&staged, b"unfinished")?;
        }
        let mut recording = false;
        let result = record_admission(
            &mut recording,
            &mut journal,
            "attempt",
            binding,
            submission.to_vec(),
        );
        let error = result.unwrap_err();
        assert_eq!(admission_requires_hold(recording, &error), uncertain);
        assert_eq!(recording, uncertain);
        assert_eq!(fs::read(root.join("journal"))?, prior);
        if uncertain {
            assert_eq!(error.to_string(), "journal files are missing or unsettled");
            assert_eq!(fs::read(&staged)?, b"unfinished");
        } else {
            assert_eq!(error.to_string(), "journal metadata byte budget exceeded");
            assert_eq!(journal.record("attempt", binding)?.state, State::Queued);
            assert!(!staged.try_exists()?);
        }
    }
    Ok(())
}
