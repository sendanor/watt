//! Synchronous operator adapter for a single authorized, non-instrumented
//! source build or saved test. No client chooses a unit, command, profile
//! or output path.
use super::{DurableQueue, SavedReceipt};
use crate::build_jobs::{
    admission, check_manifest, client, compiler_features::SavedFeature,
    generation_supervisor as manager, journal, materialize, reserved, retained_products, snapshot,
    Artifact, Identity, Job, Product, Project, Receipt, Recipe, Status,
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

// The gate dispatches on the canonical entry. Its two possible inputs
// must remain disjoint, including on replay of an old terminal envelope.
pub(super) fn valid_entry(recipe: Recipe, entry: &Path) -> bool {
    match recipe {
        Recipe::Build => entry.to_str().is_some_and(|name| {
            (name.ends_with(".watt") || name.ends_with(".wat"))
                && !name.chars().any(char::is_control)
        }),
        Recipe::Test => entry.as_os_str() == snapshot::SUITE,
    }
}

fn check_saved_copy(pair: &snapshot::SavedPair, input: &Path) -> Result<()> {
    // Both required names are opened below. Reject a third entry even if
    // it has no effect on the suite's imports or the reported test cases.
    let mut entries = fs::read_dir(input)?;
    for _ in 0..2 {
        entries.next().context("missing saved test input")??;
    }
    ensure!(
        entries.next().is_none(),
        "unexpected saved test input inventory"
    );
    for (name, pin) in [snapshot::SUITE, snapshot::TARGET]
        .into_iter()
        .zip(&pair.pins)
    {
        admission::sealed_input(&input.join(name), pin, false)?;
    }
    pair.check_copy(input)
}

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
            && valid_entry(receipt.identity.recipe, Path::new(&receipt.identity.entry))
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
            && valid_entry(receipt.identity.recipe, Path::new(&receipt.identity.entry))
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
            && valid_entry(input.recipe, Path::new(&input.entry))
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
    let adapter = match input.recipe {
        Recipe::Build => "supervised-build-v1",
        Recipe::Test => "supervised-saved-test-v1",
    };
    Ok((
        status,
        serde_json::to_vec(&(receipt, manifest, adapter, leaf, child_pid))?,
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
    if receipt.identity.recipe == Recipe::Test && receipt.status == Status::Succeeded {
        // A digest proves byte identity, not that every registered case
        // passed in export order. Rebind the report without running a job.
        let source = project.capture(Path::new(snapshot::SUITE))?;
        SavedFeature::prepare(&receipt.identity, &source)?
            .verify(&receipt.identity, verified.get("stdout")?)?;
    }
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
        let input = self.work.join("input");
        if let Some(pair) = &self.project.saved {
            ensure!(pair.capture()? == *self.source, "stale saved test");
            check_saved_copy(pair, &input)?;
        } else {
            ensure!(
                snapshot::capture(
                    &input,
                    Path::new(&self.identity.entry),
                    self.identity.limits.files,
                    self.identity.limits.input_bytes,
                )? == *self.source,
                "supervised build input changed"
            );
        }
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
        submission: (&Identity, Vec<u8>),
        binding: JobBinding,
        reservation: &mut reserved::Reservation,
        pending: &mut Option<crate::build_jobs::PendingAdmission>,
        available: &admission::Available,
        watch: &manager::VolumeWatch,
    ) -> Result<bool> {
        if pending
            .as_ref()
            .is_some_and(|job| job.since.elapsed() >= submission.0.limits.time)
        {
            return Ok(false);
        }
        self.commit_admission(submission, binding, reservation, pending, available, watch)
    }

    fn commit_admission(
        &self,
        submission: (&Identity, Vec<u8>),
        binding: JobBinding,
        reservation: &mut reserved::Reservation,
        pending: &mut Option<crate::build_jobs::PendingAdmission>,
        available: &admission::Available,
        watch: &manager::VolumeWatch,
    ) -> Result<bool> {
        let (identity, submitted) = submission;
        let since = pending.as_ref().context("missing queued submission")?.since;
        let mut recording = false;
        let mut expired = false;
        let result = reservation.start_recorded(available, || {
            // Refresh free space under the same ledger gate that verified
            // this job against the aggregate reservation and current peers.
            watch.observe()?;
            let mut journal = self.journal().map_err(io::Error::other)?;
            // Acquiring both gates and checking the volume can consume the
            // last part of the queue budget. Abort before either write.
            if since.elapsed() >= identity.limits.time {
                expired = true;
                return Err(io::ErrorKind::TimedOut.into());
            }
            record_admission(
                &mut recording,
                &mut journal,
                &identity.job,
                binding,
                submitted,
            )
        });
        if let Err(error) = &result {
            if admission_requires_hold(recording, error) {
                reservation.before_spawn();
                *pending = None;
            } else if expired {
                // Only our own pre-write timeout is a normal deferral.
                // Never reinterpret a filesystem timeout as a clean refusal.
                return Ok(false);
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
        self.run_durable_build_with(session, id, available, owner, &|_| {})
    }

    // Keep one admission and publication path for the direct supervisor
    // and broker. Only the broker records the elapsed time in a flight.
    pub(in crate::build_jobs) fn run_durable_build_with(
        &mut self,
        session: u64,
        id: &str,
        available: &admission::Available,
        owner: &mut SupervisedBuild<'_>,
        on_admitted: &dyn Fn(std::time::Duration),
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
        self.check_supervised_recipe(identity.recipe, Path::new(entry))?;
        ensure!(
            job.receipt.status == Status::Queued
                && identity.snapshot == pending.snapshot.digest
                && *entry == pending.snapshot.entry
                && owner.worker.path() == self.compiler
                && format!(
                    "{:x}",
                    sha2::digest::Output::<sha2::Sha256>::from(owner.worker.digest())
                ) == self.pin,
            "expected a sealed supervised job"
        );
        let feature = if let Some(pair) = &self.saved {
            ensure!(pair.capture()? == pending.snapshot, "stale saved test");
            Some(SavedFeature::prepare(&identity, &pending.snapshot)?)
        } else {
            None
        };
        let reservation = self.reservations.get(id).context("missing pending lease")?;
        queue.check_queued(&identity, reservation)?;
        let binding = DurableQueue::binding(&identity, reservation.journal_ticket()?)?;
        let prepared = owner.supervisor.prepare(binding, owner.limits)?;
        owner
            .policy
            .check_worker_limits(&prepared, self.limits.time)?;
        (owner.check_grant_and_quota)(&identity)?;
        ensure!(
            !owner.cancelled.load(Ordering::Acquire),
            "cancelled pending build"
        );
        let work = self.storage.join(id);
        let watch = owner.policy.storage_watch(&work, &reservation.profiles)?;
        let reservation = self
            .reservations
            .get_mut(id)
            .context("missing pending lease")?;
        // Return the intact pending ticket to finish_flight. Maintenance
        // records expiry after ownership returns to the broker.
        if !queue.start_recorded_build(
            (&identity, serde_json::to_vec(&identity)?),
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
        if let (Some(feature), 0) = (feature, captured.exit_code) {
            feature.verify(&identity, &captured.stdout)?;
        }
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
fn queue_expiry_before_admitting_preserves_the_original_ticket() -> Result<()> {
    use crate::build_jobs::{digest, AdmissionMode, Input, Limits, Scratch};
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;

    let home = PathBuf::from(std::env::var_os("HOME").context("private HOME")?);
    let uuid = fs::read_to_string("/proc/sys/kernel/random/uuid")?;
    let root = home.join(format!(".watt-expiry-{}", uuid.trim()));
    DirBuilder::new().mode(0o700).create(&root)?;
    let _scratch = Scratch(root.clone());
    let make = |name: &str| {
        let path = root.join(name);
        DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .expect("private fixture directory");
        path
    };
    let compiler = root.join("compiler");
    fs::write(&compiler, b"never launched")?;
    fs::set_permissions(&compiler, fs::Permissions::from_mode(0o500))?;
    let source = make("source");
    fs::write(source.join("entry.watt"), "(module)")?;
    let limits = Limits {
        files: 1,
        input_bytes: 4096,
        output_bytes: 4096,
        time: Duration::from_secs(1),
        jobs: 1,
    };
    let mut project = Project::open_reserved(
        "expiry".into(),
        source,
        make("work"),
        make("output"),
        limits,
        compiler.clone(),
        &digest(&compiler)?,
    )
    .expect("open the queued project");
    let ledger = root.join("ledger");
    let available = admission::Available {
        cpus: [0].into(),
        tasks: 4,
        disk: 2 << 20,
        memory: 100,
    };
    let pool = admission::Pool::initialize_new(
        &ledger,
        admission::Budget {
            cpus: available.cpus.clone(),
            tasks: 4,
            disk: available.disk,
            memory: 100,
            jobs: 1,
        },
    )
    .expect("create the admission ledger");
    let policy =
        reserved::Policy::new(pool, available.cpus.clone(), 50, 1 << 20, make("profiles"))?;
    let journal = make("journal");
    let store = journal::Journal::initialize(
        &journal,
        policy.journal_binding(&project)?,
        journal::Budget {
            bytes: 16384,
            jobs: 1,
        },
    )
    .expect("initialize the private journal");
    project.attach_durable_queue(&policy, store)?;
    let identity = project
        .submit_inner(
            Recipe::Build,
            Input::Source(Path::new("entry.watt")),
            None,
            Some((&policy, AdmissionMode::Queue(1))),
            |_| Ok(()),
        )
        .expect("queue a job without a worker");
    let queue = project.durable.as_ref().unwrap().worker_handle();
    let reservation = project.reservations.get_mut(&identity.job).unwrap();
    let binding = DurableQueue::binding(&identity, reservation.journal_ticket()?)?;
    let work = project.storage.join(&identity.job);
    let watch = manager::VolumeWatch::open(&work, &reservation.profiles, 1 << 20, 1, 1 << 20)?;
    let ledger = ledger.join("ledger");
    let journal = journal.join("journal");
    let ticket = fs::read(&ledger)?;
    let queued = fs::read(&journal)?;
    // Model expiry during the last volume/journal check, without sleeping.
    project.pending.as_mut().unwrap().since = Instant::now() - limits.time;
    assert!(!queue
        .start_recorded_build(
            (&identity, serde_json::to_vec(&identity)?),
            binding,
            reservation,
            &mut project.pending,
            &available,
            &watch,
        )
        .expect("defer to normal expiry before changing either store"));
    assert!(reservation.never_started());
    queue.check_queued(&identity, reservation)?;
    assert_eq!(fs::read(&ledger)?, ticket);
    assert_eq!(fs::read(&journal)?, queued);
    // Exercise the final deadline check under both locks independently.
    assert!(!queue
        .commit_admission(
            (&identity, serde_json::to_vec(&identity)?),
            binding,
            reservation,
            &mut project.pending,
            &available,
            &watch,
        )
        .expect("defer to normal expiry before changing either store"));
    assert!(reservation.never_started());
    queue.check_queued(&identity, reservation)?;
    assert_eq!(fs::read(&ledger)?, ticket);
    assert_eq!(fs::read(&journal)?, queued);
    assert!(!work.join("input").exists());
    assert!(project.expire_pending()?);
    assert!(project.pending.is_none() && project.reservations.is_empty());
    let receipt = project.result(&identity.job)?;
    assert_eq!(receipt.status, Status::Failed);
    assert_eq!(
        receipt.error.as_deref(),
        Some("host admission wait deadline exceeded")
    );
    assert_eq!(receipt.exit_code, None);
    assert_eq!(receipt.elapsed, Duration::ZERO);
    Ok(())
}

#[test]
fn supervised_saved_test_binds_the_exact_pair_and_report() -> Result<()> {
    use crate::build_jobs::{digest, Limits, Scratch};
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;

    let home = PathBuf::from(std::env::var_os("HOME").context("private HOME")?);
    let uuid = fs::read_to_string("/proc/sys/kernel/random/uuid")?;
    let root = home.join(format!(".watt-saved-worker-{}", uuid.trim()));
    DirBuilder::new().mode(0o700).create(&root)?;
    let _scratch = Scratch(root.clone());
    let source = root.join("source");
    let input = root.join("input");
    let storage = root.join("work");
    let output = root.join("out");
    for path in [&source, &input, &storage, &output] {
        DirBuilder::new().mode(0o700).create(path)?;
    }
    let suite = wat::parse_str(
        r#"(module
        (import "target" "probe" (func $probe (result i32)))
        (func (export "test_saved") (result i32) call $probe))"#,
    )
    .expect("parse the saved suite importing the target probe");
    let target = wat::parse_str(
        r#"(module
        (func (export "probe") (result i32) i32.const 1))"#,
    )
    .expect("parse the saved target exporting the probe");
    for (name, bytes) in [(snapshot::SUITE, suite), (snapshot::TARGET, target)] {
        for root in [&source, &input] {
            let path = root.join(name);
            fs::write(&path, &bytes)?;
            fs::set_permissions(path, fs::Permissions::from_mode(0o400))?;
        }
    }
    let limits = Limits {
        files: 2,
        input_bytes: 4096,
        output_bytes: 4096,
        time: Duration::from_secs(2),
        jobs: 1,
    };
    // This test checks binding only. No compiler is launched.
    let compiler = root.join("compiler");
    fs::write(&compiler, b"fixture")?;
    fs::set_permissions(&compiler, fs::Permissions::from_mode(0o500))?;
    let mut project = Project::open_reserved(
        "demo".into(),
        source.clone(),
        storage,
        output,
        limits,
        compiler.clone(),
        &digest(&compiler)?,
    )
    .expect("open the reserved project with the reviewed fixture");
    let valid = |project: &Project, recipe, entry: &str| {
        project
            .check_supervised_recipe(recipe, Path::new(entry))
            .is_ok()
    };
    assert!(valid(&project, Recipe::Build, "entry.watt"));
    assert!(!valid(&project, Recipe::Build, snapshot::SUITE));
    assert!(!valid(&project, Recipe::Test, snapshot::SUITE));
    let pins = [
        digest(&source.join(snapshot::SUITE))?,
        digest(&source.join(snapshot::TARGET))?,
    ];
    let pair = Arc::new(
        snapshot::SavedPair::open(&source, pins, limits.input_bytes)
            .expect("open both pinned modules within the saved input budget"),
    );
    project.saved = Some(pair.clone());
    assert!(valid(&project, Recipe::Test, snapshot::SUITE));
    assert!(!valid(&project, Recipe::Build, "entry.watt"));
    for name in ["entry.wat", "./suite.wasm", "suite.wasm/", snapshot::TARGET] {
        assert!(!valid(&project, Recipe::Test, name));
    }
    check_saved_copy(&pair, &input)?;
    let captured = pair.capture()?;
    let identity = Identity {
        version: 1,
        project: project.id.clone(),
        job: "first".into(),
        generation: 1,
        recipe: Recipe::Test,
        entry: snapshot::SUITE.into(),
        snapshot: captured.digest.clone(),
        compiler_sha256: project.pin.clone(),
        os: std::env::consts::OS,
        arch: std::env::consts::ARCH,
        limits,
        host_limits: project.host_limits.clone(),
    };
    let bound = SavedFeature::prepare(&identity, &captured)?;
    let report = b"PASS test_saved (1)\n";
    bound.verify(&identity, report)?;
    assert!(bound
        .verify(&identity, &report[..report.len() - 1])
        .is_err());
    fs::write(input.join("extra"), b"")?;
    assert!(check_saved_copy(&pair, &input).is_err());
    fs::remove_file(input.join("extra"))?;
    let copy = input.join(snapshot::TARGET);
    fs::set_permissions(&copy, fs::Permissions::from_mode(0o600))?;
    assert!(check_saved_copy(&pair, &input).is_err());
    fs::write(&copy, b"changed")?;
    fs::set_permissions(&copy, fs::Permissions::from_mode(0o400))?;
    assert!(check_saved_copy(&pair, &input).is_err());
    fs::remove_file(copy)?;
    assert!(check_saved_copy(&pair, &input).is_err());
    Ok(())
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
