//! Opt-in host-only durable jobs. Regular maintenance never launches or
//! reclaims a journaled worker. Only the authenticated host can choose the
//! supervised build or saved-test adapter for a generation.
mod worker;
use super::{journal, reserved, Artifact, Identity, Job, Project, Receipt, Recipe, Status};
use anyhow::{ensure, Context, Result};
use serde::{de::IgnoredAny, Deserialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;
pub use worker::{RecoveryStop, SupervisedBuild};

// Read only fields that vary per job. Rebuild all policy and platform
// fields from the trusted owner, then compare the entire canonical envelope
// byte for byte. Ignored fields, duplicates and extra data cannot survive
// this comparison or change the project's limits.
#[derive(Deserialize)]
struct SavedInput {
    recipe: Recipe,
    entry: String,
    snapshot: String,
}

#[derive(Deserialize)]
struct SavedReceipt {
    identity: SavedInput,
    status: Status,
    exit_code: Option<i32>,
    elapsed: Duration,
    queued_for: Duration,
    error: Option<String>,
}

impl SavedInput {
    fn restore(self, project: &Project, record: &journal::Record) -> Result<Identity> {
        let input = self;
        ensure!(
            !input.entry.is_empty()
                && input.snapshot.len() == 64
                && input
                    .snapshot
                    .bytes()
                    .all(|c| c.is_ascii_digit() || matches!(c, b'a'..=b'f')),
            "invalid historical input identity"
        );
        let identity = Identity {
            version: 1,
            project: project.id.clone(),
            job: record.job.clone(),
            generation: record.binding.generation,
            recipe: input.recipe,
            entry: input.entry,
            snapshot: input.snapshot,
            compiler_sha256: project.pin.clone(),
            os: std::env::consts::OS,
            arch: std::env::consts::ARCH,
            limits: project.limits,
            host_limits: project.host_limits.clone(),
        };
        ensure!(
            DurableQueue::binding(&identity, record.binding.ticket)? == record.binding,
            "historical submission identity differs"
        );
        // A never-started record can also belong to a queue-only journal.
        // Its caller checks the project kind against the restored policy.
        if !matches!(record.state, journal::State::Terminal { .. }) {
            project.check_supervised_recipe(identity.recipe, Path::new(&identity.entry))?;
        }
        if let Some(pair) = &project.saved {
            ensure!(
                pair.capture()?.digest == identity.snapshot,
                "historical saved test differs from the authorized pair"
            );
        }
        Ok(identity)
    }
}

impl SavedReceipt {
    fn restore(self, project: &Project, record: &journal::Record) -> Result<Receipt> {
        Ok(Receipt {
            identity: self.identity.restore(project, record)?,
            status: self.status,
            exit_code: self.exit_code,
            elapsed: self.elapsed,
            queued_for: Some(self.queued_for),
            error: self.error,
        })
    }
}

#[derive(Clone)]
pub(super) struct DurableQueue {
    shared: Arc<Mutex<journal::Journal>>,
    worker: bool,
}
impl DurableQueue {
    // The single active worker must be able to record a verified stop even
    // if a history reader briefly holds the journal. Readers still decline
    // contention and never acquire the ledger while holding this guard.
    pub(super) fn worker_handle(&self) -> Self {
        Self {
            shared: self.shared.clone(),
            worker: true,
        }
    }
    fn journal(&self) -> Result<MutexGuard<'_, journal::Journal>> {
        let guard = if self.worker {
            self.shared.lock().ok()
        } else {
            self.shared.try_lock().ok()
        };
        guard.context("durable build journal busy or interrupted")
    }
    pub(super) fn ready(&self) -> Result<()> {
        ensure!(
            self.journal()?.records()?.iter().all(|record| matches!(
                record.state,
                journal::State::Terminal { .. }
                    | journal::State::WorkerCancelled { .. }
                    | journal::State::WorkerLost { .. }
                    | journal::State::WorkerTerminal {
                        evidence: Some(_),
                        files: Some(_),
                        retained_bytes: Some(_),
                        ..
                    }
            )),
            "durable journal has unresolved work"
        );
        Ok(())
    }
    pub(super) fn allocate(&self) -> Result<u64> {
        Ok(self.journal()?.allocate_generation()?)
    }
    pub(super) fn check_policy(&self, project: &Project, policy: &reserved::Policy) -> Result<()> {
        let journal = self.journal()?;
        ensure!(
            journal.binding() == policy.journal_binding(project)?,
            "durable journal project or admission epoch/policy differs"
        );
        policy.journal_separate(journal.root())?;
        Ok(())
    }
    fn binding(identity: &Identity, ticket: journal::Binding) -> Result<journal::JobBinding> {
        Ok(journal::JobBinding {
            generation: identity.generation,
            submission: Sha256::new_with_prefix(b"watt-build-submission-v1\0")
                .chain_update(serde_json::to_vec(identity)?)
                .finalize()
                .into(),
            ticket,
        })
    }
    pub(super) fn queue(
        &self,
        identity: &Identity,
        reservation: &reserved::Reservation,
    ) -> Result<()> {
        ensure!(
            reservation.never_started(),
            "durable admission is not pending"
        );
        Ok(self.journal()?.queue(
            &identity.job,
            Self::binding(identity, reservation.journal_ticket()?)?,
        )?)
    }
    pub(super) fn check_queued(
        &self,
        identity: &Identity,
        reservation: &reserved::Reservation,
    ) -> Result<()> {
        ensure!(
            reservation.never_started(),
            "durable admission is not pending"
        );
        let journal = self.journal()?;
        let record = journal.record(
            &identity.job,
            Self::binding(identity, reservation.journal_ticket()?)?,
        )?;
        ensure!(
            record.state == journal::State::Queued,
            "durable job is not queued"
        );
        Ok(())
    }
    fn envelope(
        receipt: &Receipt,
        binding: journal::JobBinding,
    ) -> Result<(journal::TerminalStatus, Vec<u8>)> {
        ensure!(
            receipt.exit_code.is_none(),
            "unexpected exit from never-started job"
        );
        let queued = receipt.queued_for.context("missing admission wait time")?;
        ensure!(
            receipt.elapsed.is_zero(),
            "never-started job has worker time"
        );
        let status = match receipt.status {
            Status::Cancelled if receipt.error.is_none() => journal::TerminalStatus::Cancelled,
            Status::Failed
                if queued >= receipt.identity.limits.time
                    && receipt.error.as_deref()
                        == Some("host admission wait deadline exceeded") =>
            {
                journal::TerminalStatus::Failed
            }
            _ => anyhow::bail!("invalid never-started outcome"),
        };
        let artifacts: Vec<Artifact> = Vec::new();
        super::check_manifest(receipt, &artifacts, receipt.identity.limits.output_bytes)?;
        // No child or product exists on this path. This envelope cannot be
        // produced by the future active-worker terminal adapter: that needs
        // exact external retirement and verified durable artifact/coverage
        // manifests, rather than a direct-child wait or PASS text.
        Ok((
            status,
            serde_json::to_vec(&(receipt, &artifacts, "never-started", binding))?,
        ))
    }
    fn publish_cancelled(&self, receipt: &Receipt, ticket: journal::Binding) -> Result<()> {
        let binding = Self::binding(&receipt.identity, ticket)?;
        let (status, envelope) = Self::envelope(receipt, binding)?;
        let mut journal = self.journal()?;
        ensure!(
            journal.record(&receipt.identity.job, binding)?.state == journal::State::Queued,
            "durable cancellation is not a queued record"
        );
        Ok(journal.publish_terminal(&receipt.identity.job, binding, status, envelope)?)
    }
    pub(super) fn verified_terminal(&self, job: &Job) -> Result<()> {
        let receipt = &job.receipt;
        let journal = self.journal()?;
        let prior = journal
            .records()?
            .iter()
            .find(|r| r.job == receipt.identity.job)
            .context("unknown durable job")?;
        let binding = Self::binding(&receipt.identity, prior.binding.ticket)?;
        if let journal::State::WorkerLost {
            leaf,
            evidence,
            archive,
            envelope,
        } = &prior.state
        {
            ensure!(
                job.products.is_empty()
                    && binding == prior.binding
                    && worker::lost_envelope(receipt, leaf, evidence, *archive)? == *envelope,
                "recovered worker publication unconfirmed"
            );
            return Ok(());
        }
        if let journal::State::WorkerCancelled {
            leaf,
            evidence,
            envelope,
        } = &prior.state
        {
            ensure!(
                job.products.is_empty()
                    && binding == prior.binding
                    && worker::cancelled_envelope(receipt, leaf, evidence)? == *envelope,
                "cancelled generation publication unconfirmed"
            );
            return Ok(());
        }
        if let journal::State::WorkerTerminal {
            leaf,
            child_pid,
            status,
            envelope,
            ..
        } = &prior.state
        {
            let manifest: Vec<_> = job.products.iter().map(|p| p.info().clone()).collect();
            let (expected, bytes) = worker::envelope(receipt, &manifest, leaf, *child_pid)?;
            ensure!(
                binding == prior.binding && *status == expected && bytes == *envelope,
                "worker terminal publication unconfirmed"
            );
            return Ok(());
        }
        ensure!(
            job.products.is_empty(),
            "unexpected products from never-started job"
        );
        let (status, envelope) = Self::envelope(receipt, binding)?;
        ensure!(
            journal.record(&receipt.identity.job, binding)?.state
                == journal::State::Terminal { status, envelope },
            "durable terminal publication unconfirmed"
        );
        Ok(())
    }
}

impl Project {
    // The operator binds one project kind to its journal. In particular,
    // granting the saved pair never enables arbitrary source or Rust tests.
    pub(in crate::build_jobs) fn check_supervised_recipe(
        &self,
        recipe: Recipe,
        entry: &Path,
    ) -> Result<()> {
        ensure!(
            self.saved.is_some() == (recipe == Recipe::Test) && worker::valid_entry(recipe, entry),
            "unexpected supervised recipe or entry"
        );
        Ok(())
    }

    /// Operator-only opt-in for the durable queue prerequisite. The journal
    /// must already have been explicitly provisioned/opened under this exact
    /// policy. A historical unresolved record prevents activation; it never
    /// causes an implicit recovery, lease release or replay. Old terminal
    /// receipts are deliberately not imported into the in-memory job table.
    pub fn attach_durable_queue(
        &mut self,
        policy: &reserved::Policy,
        journal: journal::Journal,
    ) -> Result<()> {
        ensure!(
            self.reserved_compiler
                && self.current.is_none()
                && self.jobs.is_empty()
                && self.reservations.is_empty()
                && self.pending.is_none()
                && self.durable.is_none(),
            "durable queue requires a fresh sealed project"
        );
        let root = journal.root();
        ensure!(
            [&self.root, &self.storage, &self.output, &self.compiler]
                .iter()
                .all(|other| !root.starts_with(other) && !other.starts_with(root)),
            "journal overlaps project resources"
        );
        policy.journal_separate(root)?;
        let durable = DurableQueue {
            shared: Arc::new(Mutex::new(journal)),
            worker: false,
        };
        durable.check_policy(self, policy)?;
        durable.ready()?;
        // A crash between terminal journal replacement and ledger retirement
        // must not activate a new queue even if the owner skips history import.
        {
            let journal = durable.journal()?;
            let records = journal.records()?;
            if records.iter().any(|r| {
                matches!(
                    r.state,
                    journal::State::WorkerTerminal { .. }
                        | journal::State::WorkerCancelled { .. }
                        | journal::State::WorkerLost { .. }
                )
            }) {
                policy.require_enforced()?;
                policy.retained_root()?;
                let tickets = records.iter().map(|r| r.binding.ticket).collect();
                policy.pool().check_retired(&tickets)?;
                journal.records()?;
            }
            // Charge and protect retained storage even when the owner
            // deliberately skips restoring the in-memory history.
            policy.bind_store(&journal)?;
        }
        self.durable = Some(durable);
        Ok(())
    }

    /// Optional host-only restart step after attaching the original journal
    /// and before registering the project. Make the entire validated history
    /// available or none of it. Never inherit a session, editor, installation
    /// generation, worker or reservation from an earlier broker.
    pub fn restore_durable_history(&mut self, policy: &reserved::Policy) -> Result<()> {
        ensure!(
            self.current.is_none()
                && self.editor.is_none()
                && self.jobs.is_empty()
                && self.reservations.is_empty()
                && self.pending.is_none(),
            "history requires a fresh project"
        );
        let durable = self.durable.as_ref().context("missing durable queue")?;
        durable.check_policy(self, policy)?;
        let journal = durable.journal()?;
        let records = journal.records()?;
        ensure!(
            records.len() <= self.limits.jobs,
            "historical job budget exceeded"
        );
        let mut jobs = BTreeMap::new();
        for record in records {
            jobs.insert(record.job.clone(), self.history_item(policy, record)?);
        }
        let tickets = records.iter().map(|record| record.binding.ticket).collect();
        policy.pool().check_retired(&tickets)?;
        journal.records()?;
        self.jobs = jobs;
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn check_wrong_history_recipe(&self, policy: &reserved::Policy, receipt: &Receipt) {
        // Keep the original ticket and pair digest. Rebind the entire
        // never-started record so only the project recipe is wrong.
        let queue = self.durable.as_ref().expect("attached saved project");
        let mut record = queue
            .journal()
            .expect("read the private journal")
            .records()
            .expect("read the cancelled ticket")[0]
            .clone();
        assert_eq!(record.job, receipt.identity.job);
        assert!(self.history_item(policy, &record).is_ok());
        let mut wrong = receipt.clone();
        wrong.identity.recipe = Recipe::Build;
        wrong.identity.entry = "short.watt".into();
        record.binding = DurableQueue::binding(&wrong.identity, record.binding.ticket)
            .expect("bind the replacement identity");
        let (status, envelope) = DurableQueue::envelope(&wrong, record.binding)
            .expect("serialize a valid never-started build");
        record.state = journal::State::Terminal { status, envelope };
        let error = self
            .history_item(policy, &record)
            .err()
            .expect("reject a substituted recipe");
        assert_eq!(error.to_string(), "unexpected supervised recipe or entry");
    }

    fn history_item(&self, policy: &reserved::Policy, record: &journal::Record) -> Result<Job> {
        if matches!(
            record.state,
            journal::State::WorkerTerminal { .. }
                | journal::State::WorkerCancelled { .. }
                | journal::State::WorkerLost { .. }
        ) {
            policy.require_enforced()?;
            return worker::restore(self, policy, record);
        }
        let journal::State::Terminal { status, envelope } = &record.state else {
            anyhow::bail!("durable journal has unresolved work")
        };
        let (saved, _, _, _): (SavedReceipt, IgnoredAny, IgnoredAny, IgnoredAny) =
            serde_json::from_slice(envelope).context("invalid historical receipt")?;
        let receipt = saved.restore(self, record)?;
        if self.saved.is_some() || policy.supervised() {
            self.check_supervised_recipe(
                receipt.identity.recipe,
                Path::new(&receipt.identity.entry),
            )?;
        }
        let (expected, bytes) = DurableQueue::envelope(&receipt, record.binding)?;
        ensure!(
            *status == expected && bytes == *envelope,
            "historical terminal envelope differs"
        );
        Ok(Job {
            receipt,
            cancel: Arc::new(AtomicBool::new(false)),
            worker: None,
            products: Vec::new(),
        })
    }

    pub(super) fn settle_durable_queue(&mut self, id: &str, wait: bool) -> Result<()> {
        let durable = self.durable.as_ref().context("missing durable queue")?;
        let job = self
            .jobs
            .get(id)
            .context("missing durable job; retain reservation")?;
        ensure!(
            job.worker.is_none() && self.pending.as_ref().is_none_or(|pending| pending.id != id),
            "durable worker or pending input not retired"
        );
        if let Some(reservation) = self.reservations.get_mut(id) {
            // No active lease can retire here, even if a direct child was
            // reaped. Only the exact never-started pending ticket is legal.
            ensure!(job.products.is_empty(), "unsettled job has products");
            durable.check_queued(&job.receipt.identity, reservation)?;
            let ticket = reservation.journal_ticket()?;
            // Validate terminal receipt shape before changing the ledger.
            DurableQueue::envelope(
                &job.receipt,
                DurableQueue::binding(&job.receipt.identity, ticket)?,
            )?;
            if wait {
                reservation.settle()?;
            } else {
                reservation.settle_now()?;
            }
            self.reservations.remove(id);
            // Failed publication after exact retirement leaves an unresolved
            // record and withholds all terminal reads. Never recreate the
            // reservation or fabricate a recovered receipt.
            durable.publish_cancelled(&job.receipt, ticket)?;
        }
        durable.verified_terminal(job)
    }
}
