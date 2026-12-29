//! Opt-in durable admission queue. The current service has no generation-
//! specific external launcher/reaper, so this adapter permits only queued
//! work and independently verifiable cancellation before spawn. The ordinary
//! unjournaled path is unchanged. No wire request enables this mode.
use super::{journal, reserved, Artifact, Identity, Project, Receipt, Status};
use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::sync::{Mutex, MutexGuard};

pub(super) struct DurableQueue(Mutex<journal::Journal>);
impl DurableQueue {
    fn journal(&self) -> Result<MutexGuard<'_, journal::Journal>> {
        self.0
            .try_lock()
            .map_err(|_| anyhow::anyhow!("durable build journal busy or interrupted"))
    }
    pub(super) fn ready(&self) -> Result<()> {
        ensure!(
            self.journal()?
                .records()?
                .iter()
                .all(|record| matches!(record.state, journal::State::Terminal { .. })),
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
        let status = match receipt.status {
            Status::Cancelled => journal::TerminalStatus::Cancelled,
            Status::Failed => journal::TerminalStatus::Failed,
            _ => anyhow::bail!("only never-started cancellation/failure can settle durable queue"),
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
    pub(super) fn verified_terminal(&self, receipt: &Receipt) -> Result<()> {
        let journal = self.journal()?;
        let prior = journal
            .records()?
            .iter()
            .find(|r| r.job == receipt.identity.job)
            .context("unknown durable job")?;
        let binding = Self::binding(&receipt.identity, prior.binding.ticket)?;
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
        let durable = DurableQueue(Mutex::new(journal));
        durable.check_policy(self, policy)?;
        durable.ready()?;
        self.durable = Some(durable);
        Ok(())
    }

    pub(super) fn settle_durable_queue(&mut self, id: &str, wait: bool) -> Result<()> {
        let durable = self.durable.as_ref().context("missing durable queue")?;
        let job = self
            .jobs
            .get(id)
            .context("missing durable job; retain reservation")?;
        ensure!(
            job.worker.is_none()
                && job.products.is_empty()
                && self.pending.as_ref().is_none_or(|pending| pending.id != id),
            "durable worker or pending input not retired"
        );
        if let Some(reservation) = self.reservations.get_mut(id) {
            // No active lease can retire here, even if a direct child was
            // reaped. Only the exact never-started pending ticket is legal.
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
        durable.verified_terminal(&job.receipt)
    }
}
