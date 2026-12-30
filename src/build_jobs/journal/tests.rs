use super::*;
use std::os::unix::fs::{symlink, DirBuilderExt};

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Result<Self> {
        let root = PathBuf::from(std::env::var_os("HOME").unwrap());
        let uuid = fs::read_to_string("/proc/sys/kernel/random/uuid")?;
        let path = root.join(format!(".watt-journal-test-{}", uuid.trim()));
        fs::DirBuilder::new().mode(0o700).create(&path)?;
        Ok(Self(path))
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}
const B: Binding = [7; 32];
fn binding(job: &str, generation: u64) -> JobBinding {
    JobBinding {
        generation,
        submission: Sha256::digest(job.as_bytes()).into(),
        ticket: Sha256::new_with_prefix(b"ticket")
            .chain_update(job.as_bytes())
            .finalize()
            .into(),
    }
}
const LIMIT: Budget = Budget {
    bytes: 16384,
    jobs: 8,
};

#[test]
fn exact_terminal_and_unsettled_states_survive_restart() -> Result<()> {
    let scratch = Scratch::new()?;
    let mut journal = Journal::initialize(&scratch.0, B, LIMIT)?;
    let generation = journal.allocate_generation()?;
    assert_eq!(generation, 1);
    assert_eq!(
        journal
            .running("unknown", binding("unknown", generation))
            .unwrap_err()
            .to_string(),
        "unknown journal job"
    );
    journal.queue("complete", binding("complete", generation))?;
    journal.running("complete", binding("complete", 1))?;
    let envelope = b"sealed canonical receipt and product digest".to_vec();
    journal
        .publish_terminal(
            "complete",
            binding("complete", 1),
            TerminalStatus::Succeeded,
            envelope.clone(),
        )
        .expect("publish the first terminal record");
    journal
        .publish_terminal(
            "complete",
            binding("complete", 1),
            TerminalStatus::Succeeded,
            envelope.clone(),
        )
        .expect("accept an identical publication retry");
    assert!(journal
        .publish_terminal(
            "complete",
            binding("complete", 1),
            TerminalStatus::Failed,
            envelope.clone()
        )
        .is_err());
    journal.queue("waiting", binding("waiting", generation))?;
    journal.queue("possibly-running", binding("possibly-running", generation))?;
    journal.running("possibly-running", binding("possibly-running", 1))?;
    assert_eq!(journal.allocate_generation()?, 2); // reserved but unused
    let observed = journal.records()?.to_vec();
    assert!(Journal::open(&scratch.0, B, LIMIT).is_err()); // exclusive writer
    drop(journal);
    assert!(Journal::initialize(&scratch.0, B, LIMIT).is_err());
    assert!(Journal::open(&scratch.0, [8; 32], LIMIT).is_err());
    let mut journal = Journal::open(&scratch.0, B, LIMIT)?;
    assert_eq!(journal.records()?, observed);
    assert_eq!(
        journal.records()?[0].state,
        State::Terminal {
            status: TerminalStatus::Succeeded,
            envelope
        }
    );
    assert_eq!(journal.records()?[1].state, State::Queued);
    assert_eq!(journal.records()?[2].state, State::Running);
    assert_eq!(journal.allocate_generation()?, 3);
    let mut wrong = binding("waiting", 1);
    wrong.ticket = [99; 32];
    assert!(journal.running("waiting", wrong).is_err());
    assert!(journal
        .publish_terminal("waiting", wrong, TerminalStatus::Cancelled, vec![1])
        .is_err());
    let mut wrong = binding("waiting", 1);
    wrong.submission = [99; 32];
    assert!(journal.record("waiting", wrong).is_err());
    assert!(journal.queue("complete", binding("complete", 3)).is_err());
    assert!(journal.queue("bad", binding("bad", 4)).is_err());
    assert!(journal.queue("../unsafe", binding("../unsafe", 3)).is_err());
    assert!(journal
        .publish_terminal(
            "waiting",
            binding("waiting", 1),
            TerminalStatus::Succeeded,
            vec![1]
        )
        .is_err());
    assert!(journal.running("complete", binding("complete", 1)).is_err());
    assert!(journal
        .publish_terminal(
            "possibly-running",
            binding("possibly-running", 1),
            TerminalStatus::Failed,
            vec![]
        )
        .is_err());
    assert!(journal
        .publish_terminal(
            "unknown",
            binding("unknown", 1),
            TerminalStatus::Failed,
            vec![1]
        )
        .is_err());
    journal
        .publish_terminal(
            "waiting",
            binding("waiting", 1),
            TerminalStatus::Cancelled,
            vec![1],
        )
        .expect("publish cancellation of the waiting job");
    assert_eq!(
        journal.records()?[1].state,
        State::Terminal {
            status: TerminalStatus::Cancelled,
            envelope: vec![1]
        }
    );
    Ok(())
}

#[test]
fn corrupted_or_unsettled_state_never_restarts_empty() -> Result<()> {
    let scratch = Scratch::new()?;
    assert!(Journal::open(&scratch.0, B, LIMIT).is_err());
    let journal = Journal::initialize(&scratch.0, B, LIMIT)?;
    drop(journal);
    let state = scratch.0.join(STATE);
    let original = fs::read(&state)?;
    fs::write(&state, b"wrong version")?;
    assert_eq!(
        Journal::open(&scratch.0, B, LIMIT)
            .err()
            .unwrap()
            .to_string(),
        "invalid journal version"
    );
    let malformed = b"{";
    fs::write(
        &state,
        [MAGIC, &Sha256::digest(malformed)[..], malformed].concat(),
    )
    .expect("install malformed checksummed state");
    assert_eq!(
        Journal::open(&scratch.0, B, LIMIT).err().unwrap().kind(),
        io::ErrorKind::InvalidData
    );
    let mut changed = original.clone();
    *changed.last_mut().unwrap() ^= 1;
    fs::write(&state, changed)?;
    assert!(Journal::open(&scratch.0, B, LIMIT).is_err());
    fs::write(&state, &original)?;
    fs::write(scratch.0.join(STAGED), b"interrupted")?;
    assert!(Journal::open(&scratch.0, B, LIMIT).is_err());
    fs::remove_file(scratch.0.join(STAGED))?;
    fs::rename(&state, scratch.0.join("other"))?;
    symlink("other", &state)?;
    assert!(Journal::open(&scratch.0, B, LIMIT).is_err());
    fs::remove_file(&state)?;
    fs::rename(scratch.0.join("other"), &state)?;
    let mut journal = Journal::open(&scratch.0, B, LIMIT)?;
    fs::write(scratch.0.join(STAGED), b"unexpected staging file")?;
    assert!(journal.allocate_generation().is_err());
    assert!(journal.records().is_err());
    assert_eq!(fs::read(&state)?, original);
    assert_eq!(
        fs::read(scratch.0.join(STAGED))?,
        b"unexpected staging file"
    );
    Ok(())
}

#[test]
fn explicit_metadata_budgets_leave_last_durable_state_intact() -> Result<()> {
    let scratch = Scratch::new()?;
    let limit = Budget {
        bytes: 1024,
        jobs: 1,
    };
    let mut journal = Journal::initialize(&scratch.0, B, limit)?;
    let g = journal.allocate_generation()?;
    journal.queue("one", binding("one", g))?;
    journal.running("one", binding("one", g))?;
    let before = fs::read(scratch.0.join(STATE))?;
    assert!(journal.queue("two", binding("two", g)).is_err());
    assert!(journal
        .publish_terminal(
            "one",
            binding("one", g),
            TerminalStatus::Succeeded,
            vec![0; 1024]
        )
        .is_err());
    assert_eq!(fs::read(scratch.0.join(STATE))?, before);
    assert_eq!(journal.records()?[0].state, State::Running);
    journal.publish_terminal("one", binding("one", g), TerminalStatus::Failed, vec![42])?;
    drop(journal);
    assert!(Journal::open(&scratch.0, B, Budget { bytes: 64, jobs: 1 }).is_err());
    assert_eq!(
        Journal::open(&scratch.0, B, limit)?.records()?[0].state,
        State::Terminal {
            status: TerminalStatus::Failed,
            envelope: vec![42]
        }
    );
    Ok(())
}

#[test]
fn changed_live_state_cannot_be_overwritten_or_read() -> Result<()> {
    let scratch = Scratch::new()?;
    let mut journal = Journal::initialize(&scratch.0, B, LIMIT)?;
    let state = scratch.0.join(STATE);
    let original = fs::read(&state)?;
    let mut corrupt = original.clone();
    *corrupt.last_mut().unwrap() ^= 1;
    fs::write(&state, &corrupt)?;
    assert!(journal.allocate_generation().is_err());
    assert!(journal.records().is_err());
    assert_eq!(fs::read(&state)?, corrupt);
    fs::write(&state, &original)?;
    fs::rename(&state, scratch.0.join("replacement"))?;
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&state)?
        .write_all(&original)?;
    fs::remove_file(scratch.0.join("replacement"))?;
    assert!(journal.allocate_generation().is_err());
    assert!(journal.records().is_err());
    assert_eq!(fs::read(&state)?, original);
    Ok(())
}

#[test]
fn single_symlink_and_replaced_root_are_denied() -> Result<()> {
    let scratch = Scratch::new()?;
    let other = Scratch::new()?;
    drop(Journal::initialize(&other.0, B, LIMIT)?);
    symlink(other.0.join(STATE), scratch.0.join(STATE))?;
    assert!(Journal::open(&scratch.0, B, LIMIT).is_err());
    fs::remove_file(scratch.0.join(STATE))?;
    let mut journal = Journal::initialize(&scratch.0, B, LIMIT)?;
    let moved = other.0.join("moved-root");
    fs::rename(&scratch.0, &moved)?;
    fs::DirBuilder::new().mode(0o700).create(&scratch.0)?;
    assert!(journal.allocate_generation().is_err());
    assert!(journal.records().is_err());
    assert!(fs::read_dir(&scratch.0)?.next().is_none());
    assert!(moved.join(STATE).is_file());
    Ok(())
}

#[test]
fn restrictive_umask_does_not_publish_an_unusable_journal() -> Result<()> {
    const CHILD: &str = "WATT_JOURNAL_UMASK_TEST_DIR";
    if let Some(path) = std::env::var_os(CHILD) {
        let path = PathBuf::from(path);
        let mut journal = Journal::initialize(&path, B, LIMIT)?;
        let generation = journal.allocate_generation()?;
        journal.queue("one", binding("one", generation))?;
        drop(journal);
        assert_eq!(fs::metadata(path.join(STATE))?.mode() & 0o7777, 0o600);
        assert_eq!(Journal::open(&path, B, LIMIT)?.records()?.len(), 1);
        return Ok(());
    }

    let scratch = Scratch::new()?;
    // The test runner's umask must not change under other tests.
    let output = std::process::Command::new("/bin/sh")
        .args(["-c", "umask 777; exec \"$@\"", "watt-journal-umask"])
        .arg(std::env::current_exe()?)
        .args([
            "--exact",
            "build_jobs::journal::tests::restrictive_umask_does_not_publish_an_unusable_journal",
        ])
        .env(CHILD, &scratch.0)
        .output()?;
    assert!(output.status.success(), "{output:?}");
    assert!(
        scratch.0.join(STATE).is_file(),
        "child did not exercise the journal"
    );
    Ok(())
}

#[test]
fn failed_directory_sync_after_rename_is_not_a_prewrite_refusal() -> Result<()> {
    let scratch = Scratch::new()?;
    let mut journal = Journal::initialize(&scratch.0, B, LIMIT)?;
    let generation = journal.allocate_generation()?;
    let before = fs::read(scratch.0.join(STATE))?;
    let mut next = journal.contents.clone();
    next.records.push(Record {
        job: "one".into(),
        binding: binding("one", generation),
        state: State::Queued,
    });

    let error = journal
        .commit_with_sync(next, |file| {
            if file.metadata()?.is_dir() {
                return Err(io::Error::other("injected directory sync failure"));
            }
            file.sync_all()
        })
        .unwrap_err();
    assert_eq!(error.to_string(), "injected directory sync failure");
    assert!(!rejected_before_write(&error));
    assert_ne!(before, fs::read(scratch.0.join(STATE))?);
    assert!(!scratch.0.join(STAGED).try_exists()?);
    assert!(
        journal.records().is_err(),
        "uncertain handle must remain poisoned"
    );
    drop(journal);
    assert_eq!(
        Journal::open(&scratch.0, B, LIMIT)?.records()?[0].state,
        State::Queued
    );
    Ok(())
}

#[test]
fn staged_drift_leaves_prior_journal_and_evidence_intact() -> Result<()> {
    enum Drift {
        Bytes,
        Length,
        Mode,
        Inode,
    }
    for fault in [Drift::Bytes, Drift::Length, Drift::Mode, Drift::Inode] {
        let scratch = Scratch::new()?;
        let mut journal = Journal::initialize(&scratch.0, B, LIMIT)?;
        let prior = fs::read(scratch.0.join(STATE))?;
        let staged = scratch.0.join(STAGED);
        let mut next = journal.contents.clone();
        next.generation += 1;
        let error = journal
            .commit_with_sync(next, |file| {
                file.sync_all()?;
                assert!(file.metadata()?.is_file());
                match fault {
                    Drift::Bytes => {
                        let mut data = fs::read(&staged)?;
                        data[0] ^= 1;
                        fs::write(&staged, data)?;
                    }
                    Drift::Length => file.set_len(1)?,
                    Drift::Mode => file.set_permissions(fs::Permissions::from_mode(0o400))?,
                    Drift::Inode => {
                        let substitute = scratch.0.join("substitute");
                        fs::copy(&staged, &substitute)?;
                        fs::rename(substitute, &staged)?;
                    }
                }
                Ok(())
            })
            .unwrap_err();
        assert!(!rejected_before_write(&error));
        assert!(journal.records().is_err());
        assert_eq!(fs::read(scratch.0.join(STATE))?, prior);
        assert!(staged.is_file());
        drop(journal);
        assert!(Journal::open(&scratch.0, B, LIMIT).is_err());
    }
    Ok(())
}

#[test]
fn bound_worker_reserves_retirement_bytes_before_dispatch_and_recovery() -> Result<()> {
    let scratch = Scratch::new()?;
    let mut journal = Journal::initialize(&scratch.0, B, LIMIT)?;
    let input = b"control".to_vec();
    let mut ticket = binding("generation", journal.allocate_generation()?);
    ticket.submission = Sha256::new_with_prefix(b"watt-build-submission-v1\0")
        .chain_update(&input)
        .finalize()
        .into();
    let leaf = LeafIdentity {
        binding: ticket,
        plan: Some([5; 32]),
        unit: "expected.service".into(),
        invocation: "a".repeat(32),
        cgroup: "/fixture/expected.service".into(),
        device: 1,
        inode: 2,
        mount: 3,
        gate_mount: 4,
        main_pid: 4,
    };
    let seal = PreparedSeal::fixture(ticket, leaf.unit.clone(), [5; 32]);
    journal.queue("generation", ticket)?;
    journal.admitting("generation", ticket, input.clone())?;
    journal.plan_worker("generation", &seal, input)?;
    let planned = journal.contents.clone();
    // Metadata without a sealed worker can be read but cannot authorize a bind.
    let mut unsealed = planned.clone();
    if let State::Starting { worker, .. } = &mut unsealed.records[0].state {
        *worker = None;
    }
    journal.commit(unsealed)?;
    assert_eq!(
        journal
            .bind_worker("generation", &leaf)
            .unwrap_err()
            .to_string(),
        "missing sealed startup"
    );
    journal.commit(planned.clone())?;
    let mut mismatched = planned.clone();
    if let State::Starting { plan, .. } = &mut mismatched.records[0].state {
        *plan = [8; 32];
    }
    assert_eq!(
        mismatched.validate(B, LIMIT).unwrap_err().to_string(),
        "different prepared worker or submission"
    );
    journal.bind_worker("generation", &leaf)?;
    let bound = fs::metadata(scratch.0.join(STATE))?.len();
    let extra = journal
        .record("generation", ticket)?
        .state
        .stop_reserve(true)? as u64;
    let stop = journal
        .record("generation", ticket)?
        .state
        .stop_reserve(false)? as u64;
    assert!(extra > stop && stop > 0);
    let state = &journal.record("generation", ticket)?.state;
    for (include_loss, reserve) in [(true, extra), (false, stop)] {
        let room = usize::MAX - usize::try_from(reserve).unwrap();
        assert_eq!(state.charge_stop(room, include_loss)?, usize::MAX);
        assert_eq!(
            state
                .charge_stop(room + 1, include_loss)
                .unwrap_err()
                .to_string(),
            "journal stop evidence size overflow"
        );
    }
    journal.commit(planned)?;
    let prior = fs::read(scratch.0.join(STATE))?;
    journal.budget.bytes = bound + extra - 1;
    let err = journal.bind_worker("generation", &leaf).unwrap_err();
    assert!(rejected_before_write(&err));
    assert_eq!(fs::read(scratch.0.join(STATE))?, prior);
    journal.budget.bytes += 1;
    journal.bind_worker("generation", &leaf)?;
    let exact = journal.budget;
    // Generation ten adds exactly one byte to the journal. That byte
    // fits in the current snapshot but belongs to the stop reserve.
    for expected in 2..=9 {
        assert_eq!(journal.allocate_generation()?, expected);
    }
    assert!(rejected_before_write(
        &journal.allocate_generation().unwrap_err()
    ));
    drop(journal);

    let reduced = Journal::open(
        &scratch.0,
        B,
        Budget {
            bytes: bound,
            ..LIMIT
        },
    )
    .expect("open the bound record with no stop reserve");
    reduced.bound_worker("generation", ticket)?;
    assert!(rejected_before_write(
        &reduced.check_stop_capacity().unwrap_err()
    ));
    drop(reduced);
    // Only the original stop reserve remains. Authorization to settle
    // cannot be inferred, but the live gate must still be stoppable.
    let mut journal = Journal::open(
        &scratch.0,
        B,
        Budget {
            bytes: bound + stop,
            ..exact
        },
    )
    .expect("open with the exact stop reserve");
    journal.check_stop_capacity()?;
    let retired = Retired::fixture(leaf, std::time::Duration::MAX);
    journal.mark_retired("generation", &retired, None)?;
    journal.stopped_worker("generation", &retired)?;
    Ok(())
}

#[test]
fn generation_plan_and_leaf_identity_survive_separate_restarts() -> Result<()> {
    let scratch = Scratch::new()?;
    let mut journal = Journal::initialize(&scratch.0, B, LIMIT)?;
    let input = br#"{"entry":"main.watt"}"#.to_vec();
    let mut ticket = binding("generation", journal.allocate_generation()?);
    ticket.submission = Sha256::new_with_prefix(b"watt-build-submission-v1\0")
        .chain_update(&input)
        .finalize()
        .into();
    journal.queue("generation", ticket)?;
    let mut leaf = LeafIdentity {
        binding: ticket,
        plan: Some([5; 32]),
        unit: "expected.service".into(),
        invocation: "a".repeat(32),
        cgroup: "/fixture/expected.service".into(),
        device: 1,
        inode: 2,
        mount: 3,
        gate_mount: 4,
        main_pid: 4,
    };
    assert!(journal.bind_worker("generation", &leaf).is_err());
    assert!(journal.admitting("generation", ticket, vec![1]).is_err());
    journal.admitting("generation", ticket, input.clone())?;
    drop(journal);
    let mut journal = Journal::open(&scratch.0, B, LIMIT)?;
    assert!(
        matches!(&journal.record("generation",ticket)?.state,State::Admitting {identity} if identity == &input)
    );
    assert!(journal
        .publish_terminal("generation", ticket, TerminalStatus::Cancelled, vec![1])
        .is_err());
    assert!(journal.bound_worker("generation", ticket).is_err());
    let plan = PreparedSeal::fixture(ticket, leaf.unit.clone(), [5; 32]);
    assert!(journal.plan_worker("generation", &plan, vec![1]).is_err());
    journal.plan_worker("generation", &plan, input.clone())?;
    drop(journal);
    let mut journal = Journal::open(&scratch.0, B, LIMIT)?;
    assert!(journal
        .plan_worker("generation", &plan, input.clone())
        .is_err());
    assert!(journal.bound_worker("generation", ticket).is_err());
    assert!(
        matches!(&journal.record("generation", ticket)?.state, State::Starting {worker:Some(worker),..} if worker.seal == plan && worker.identity == input)
    );
    leaf.unit = "different.service".into();
    assert!(journal.bind_worker("generation", &leaf).is_err());
    leaf.unit = "expected.service".into();
    leaf.binding.ticket = [9; 32];
    assert!(journal.bind_worker("generation", &leaf).is_err());
    leaf.binding = ticket;
    leaf.plan = Some([6; 32]);
    assert!(journal.bind_worker("generation", &leaf).is_err());
    leaf.plan = Some([5; 32]);
    journal.bind_worker("generation", &leaf)?;
    drop(journal);
    let mut journal = Journal::open(&scratch.0, B, LIMIT)?;
    assert_eq!(journal.worker("generation", ticket)?, &leaf);
    let (observed, _) = journal.bound_worker("generation", ticket)?;
    assert_eq!(observed.seal, plan);
    assert_eq!(observed.identity, input);
    let mut changed = journal.contents.clone();
    if let State::Bound {
        worker: Some(worker),
        ..
    } = &mut changed.records[0].state
    {
        worker.seal.plan[0] ^= 1;
    }
    assert!(journal.commit(changed).is_err());
    let original = journal.contents.clone();
    let mut legacy = original.clone();
    if let State::Bound { worker, .. } = &mut legacy.records[0].state {
        *worker = None;
    }
    journal.commit(legacy)?;
    assert!(journal.bound_worker("generation", ticket).is_err());
    assert!(journal.bind_worker("generation", &leaf).is_err());
    assert!(journal
        .publish_terminal("generation", ticket, TerminalStatus::Succeeded, vec![1])
        .is_err());
    journal.commit(original)?;
    let elapsed = std::time::Duration::from_millis(30);
    let mut sibling = leaf.clone();
    sibling.invocation = "b".repeat(32);
    let wrong = Retired::fixture(sibling, elapsed);
    assert!(journal.mark_retired("generation", &wrong, None).is_err());
    let retired = Retired::fixture(leaf.clone(), elapsed);
    journal.mark_retired("generation", &retired, None)?;
    drop(journal);
    let mut journal = Journal::open(&scratch.0, B, LIMIT)?;
    assert!(journal.bound_worker("generation", ticket).is_err());
    assert!(journal.mark_retired("generation", &retired, None).is_err());
    let stopped = journal.stopped_worker("generation", &retired)?;
    assert_eq!(stopped.worker.seal, plan);
    assert_eq!(stopped.worker.identity, input);
    assert_eq!(stopped.elapsed, elapsed);
    assert_eq!(stopped.captured, None);
    assert!(journal
        .prepare_retired(
            "generation",
            &retired,
            ProductSeal {
                directory: (1, 2, 3),
                files: Vec::new(),
                bytes: 0,
            },
            5,
            TerminalStatus::Succeeded,
            vec![1]
        )
        .is_err());
    assert!(journal
        .publish_terminal("generation", ticket, TerminalStatus::Cancelled, vec![1])
        .is_err());
    Ok(())
}

// Construct a synthetic on-disk fixture through the private codec, never
// a retirement capability. This exercises the real startup and read paths
// independently of the external systemd proof.
#[test]
fn restored_build_requires_sealed_bytes_and_new_reader_grant() -> anyhow::Result<()> {
    restore_worker_case(WorkerCase::Complete)
}

#[test]
fn saved_test_reopens_only_exact_retained_reports() {
    for case in [
        WorkerCase::SavedComplete,
        WorkerCase::SavedIncomplete,
        WorkerCase::SavedWrongAbi,
        WorkerCase::SavedWrongAdapter,
    ] {
        restore_worker_case(case).expect("check a sealed saved-test report on restart");
    }
}

#[test]
fn archived_saved_test_loss_releases_the_five_resource_claim_once() -> anyhow::Result<()> {
    restore_worker_case(WorkerCase::SavedLost)
}

#[test]
fn active_cancellation_reopens_without_products_only_after_verified_retirement(
) -> anyhow::Result<()> {
    restore_worker_case(WorkerCase::Cancelled)
}

#[test]
fn cancelled_worker_publication_rechecks_authority_before_ledger_release() -> anyhow::Result<()> {
    restore_worker_case(WorkerCase::PublishCancellation)?;
    restore_worker_case(WorkerCase::LateProfile)
}

#[test]
fn archived_worker_loss_releases_once_without_replay_or_products() -> anyhow::Result<()> {
    restore_worker_case(WorkerCase::Lost)
}

#[test]
fn lost_worker_keeps_charge_when_archive_or_authority_changes_at_commit() -> anyhow::Result<()> {
    restore_worker_case(WorkerCase::Withdrawn)?;
    restore_worker_case(WorkerCase::Drift)?;
    restore_worker_case(WorkerCase::JournalDrift)?;
    restore_worker_case(WorkerCase::LedgerDrift)?;
    restore_worker_case(WorkerCase::CompilerDrift)
}

#[test]
fn durable_pending_cancel_retires_only_after_withdrawal() -> anyhow::Result<()> {
    restore_worker_case(WorkerCase::PendingCancel)
}

#[test]
fn loss_settlement_requires_consistent_sibling_history() -> anyhow::Result<()> {
    for case in [
        WorkerCase::QueuedSibling,
        WorkerCase::IncompleteSibling,
        WorkerCase::UnchargedSibling,
    ] {
        restore_worker_case(case)?;
    }
    Ok(())
}

#[test]
fn supervised_dispatch_requires_the_recoverable_private_compiler() -> anyhow::Result<()> {
    restore_worker_case(WorkerCase::CompilerMode)
}

#[derive(Clone, Copy, PartialEq)]
enum WorkerCase {
    SavedComplete,
    SavedIncomplete,
    SavedWrongAbi,
    SavedWrongAdapter,
    SavedLost,
    PendingCancel,
    PublishCancellation,
    LateProfile,
    CompilerMode,
    Complete,
    Cancelled,
    Lost,
    Withdrawn,
    Drift,
    JournalDrift,
    LedgerDrift,
    CompilerDrift,
    QueuedSibling,
    IncompleteSibling,
    UnchargedSibling,
}

// Never apply a corruption probe to the wrong class of durable record.
fn cancellation_mut(state: &mut State) -> Option<&mut StopEvidence> {
    match state {
        State::WorkerCancelled { evidence, .. } => Some(evidence),
        _ => None,
    }
}

fn terminal_bytes_mut(state: &mut State) -> Option<&mut [u8]> {
    match state {
        State::WorkerTerminal { envelope, .. } => Some(envelope),
        _ => None,
    }
}

fn restore_worker_case(case: WorkerCase) -> anyhow::Result<()> {
    let saved_test = matches!(
        case,
        WorkerCase::SavedComplete
            | WorkerCase::SavedIncomplete
            | WorkerCase::SavedWrongAbi
            | WorkerCase::SavedWrongAdapter
            | WorkerCase::SavedLost
    );
    let loss = matches!(
        case,
        WorkerCase::Lost
            | WorkerCase::SavedLost
            | WorkerCase::Withdrawn
            | WorkerCase::Drift
            | WorkerCase::JournalDrift
            | WorkerCase::LedgerDrift
            | WorkerCase::CompilerDrift
            | WorkerCase::QueuedSibling
            | WorkerCase::IncompleteSibling
            | WorkerCase::UnchargedSibling
    );
    use crate::build_jobs::{
        admission,
        broker::{Broker, Grants, Request, Response},
        reserved, retained_products, snapshot, Identity as JobIdentity, Limits, Product, Project,
        Receipt, Recipe, Status,
    };
    use std::time::Duration;
    let scratch = Scratch::new()?;
    let make = |name: &str| -> Result<PathBuf> {
        let path = scratch.0.join(name);
        fs::DirBuilder::new().mode(0o700).create(&path)?;
        Ok(path)
    };
    let compiler = scratch.0.join("compiler");
    fs::write(&compiler, b"sealed fixture")?;
    fs::set_permissions(&compiler, fs::Permissions::from_mode(0o500))?;
    let pin = crate::build_jobs::digest(&compiler)?;
    let source = make("source")?;
    let storage = make("storage")?;
    let output = make("output")?;
    let journal_root = make("journal")?;
    let suite = source.join(snapshot::SUITE);
    let target = source.join(snapshot::TARGET);
    let pins = saved_test.then(|| {
        let suite_wat = if case == WorkerCase::SavedWrongAbi {
            r#"(module (func (export "test_z") (result i64) i64.const 1))"#
        } else {
            r#"(module
                (import "target" "probe" (func $probe (result i32)))
                (func (export "test_z") (result i32) call $probe)
                (func (export "test_a") (result i32) call $probe))"#
        };
        let target_wat = r#"(module (func (export "probe") (result i32) i32.const 1))"#;
        [(&suite, suite_wat), (&target, target_wat)].map(|(path, wat)| {
            let bytes = wat::parse_str(wat).expect("valid Wasm fixture");
            fs::write(path, &bytes).expect("write the original saved input");
            fs::set_permissions(path, fs::Permissions::from_mode(0o400)).expect("seal saved input");
            format!("{:x}", Sha256::digest(bytes))
        })
    });
    let new_project = || -> Project {
        let mut project = Project::open_reserved(
            "restore".into(),
            source.clone(),
            storage.clone(),
            output.clone(),
            Limits {
                files: if saved_test { 2 } else { 1 },
                input_bytes: 4096,
                output_bytes: 4096,
                jobs: if loss { 2 } else { 1 },
                time: Duration::from_secs(8),
            },
            compiler.clone(),
            &pin,
        )
        .expect("open the sealed project fixture");
        if let Some(pins) = &pins {
            // Reopen both sealed files independently of the original project.
            let pair = snapshot::SavedPair::open(&source, pins.clone(), project.limits.input_bytes)
                .expect("reopen the two reviewed modules");
            project.saved = Some(Arc::new(pair));
        }
        project
    };
    let allowed = rustix::thread::sched_getaffinity(None)?;
    let cpu = (0..rustix::thread::CpuSet::MAX_CPU)
        .find(|&n| allowed.is_set(n))
        .unwrap() as u32;
    let pool = admission::Pool::initialize_new(
        &scratch.0.join("ledger"),
        admission::Budget {
            cpus: [cpu].into_iter().collect(),
            tasks: 4,
            jobs: 1,
            disk: 2 << 20,
            memory: 100,
        },
    )
    .expect("initialize the single-slot admission ledger");
    let profiles = make("profiles")?;
    let make_policy = || {
        reserved::Policy::new(
            pool.clone(),
            [cpu].into_iter().collect(),
            50,
            1 << 20,
            profiles.clone(),
        )
        .map(|p| p.tasks(4))
    };
    let products = make("products")?;
    let policy = make_policy()?
        .enforce()?
        .retained_products(products.clone())?;
    assert!(make_policy()?.retained_products(products.clone()).is_err());
    assert!(make_policy()?.retained_products(profiles.clone()).is_err());
    assert!(policy.journal_separate(&products).is_err());
    let project = new_project();
    if case == WorkerCase::CompilerMode {
        let ledger = scratch.0.join("ledger/ledger");
        let before = fs::read(&ledger)?;
        fs::set_permissions(&compiler, fs::Permissions::from_mode(0o555))?;
        let shared = new_project();
        let error = policy
            .prepare(
                &shared,
                "refused",
                crate::build_jobs::Scratch(make("refused")?),
                false,
                None,
            )
            .err()
            .expect("shared CLI cannot be recovered");
        assert!(error.to_string().contains("sealed input"));
        assert_eq!(fs::read(&ledger)?, before);
        fs::set_permissions(&compiler, fs::Permissions::from_mode(0o500))?;
        policy.dispatch_compiler(&shared)?;
        return Ok(());
    }
    // Receipt verification is possible offline. A fresh worker launch
    // still requires a positively configured controller and disk policy.
    assert!(policy.storage_watch(&storage, &profiles).is_err());
    let epoch = policy.journal_binding(&project)?;
    let configured = make_policy()?.bind_activation([1; 32])?;
    assert_ne!(
        configured.journal_binding(&project)?,
        make_policy()?.journal_binding(&project)?
    );
    assert_ne!(
        configured.journal_binding(&project)?,
        make_policy()?
            .bind_activation([2; 32])?
            .journal_binding(&project)?
    );
    assert!(configured.bind_activation([1; 32]).is_err());
    let mut journal = Journal::initialize(&journal_root, epoch, LIMIT)?;
    policy.bind_store(&journal)?;
    if case == WorkerCase::PendingCancel {
        use crate::build_jobs::{AdmissionMode, Input};
        fs::write(source.join("pending.watt"), "(module)")?;
        let mut pending = project;
        pending.attach_durable_queue(&policy, journal)?;
        let identity = pending
            .submit_inner(
                Recipe::Build,
                Input::Source(Path::new("pending.watt")),
                None,
                Some((&policy, AdmissionMode::Queue(1))),
                |_| Ok(()),
            )
            .expect("queue the pending build");
        let id = &identity.job;
        let ledger = scratch.0.join("ledger/ledger");
        let before = fs::read(&ledger)?;
        assert_eq!(
            pending
                .settle_durable_queue(id, false)
                .unwrap_err()
                .to_string(),
            "durable worker or pending input not retired"
        );
        assert_eq!(fs::read(&ledger)?, before);
        assert!(pending.reservations[id].never_started());
        assert_eq!(pending.cancel_inner(id, false)?, Status::Cancelled);
        assert!(pending.reservations.is_empty());
        assert_ne!(fs::read(&ledger)?, before);
        drop(pending);
        let mut reader = new_project();
        reader.attach_durable_queue(&policy, Journal::open(&journal_root, epoch, LIMIT)?)?;
        reader.restore_durable_history(&policy)?;
        assert_eq!(reader.result(id)?.status, Status::Cancelled);
        assert!(reader.list(id)?.is_empty());
        return Ok(());
    }
    let identity = JobIdentity {
        version: 1,
        project: project.id.clone(),
        job: "saved".into(),
        recipe: if saved_test {
            Recipe::Test
        } else {
            Recipe::Build
        },
        generation: journal.allocate_generation()?,
        entry: if saved_test {
            snapshot::SUITE
        } else {
            "example.watt"
        }
        .into(),
        snapshot: if saved_test {
            project
                .capture(Path::new(snapshot::SUITE))
                .expect("capture the sealed pair")
                .digest
        } else if loss {
            fs::write(source.join("example.watt"), "(module)")?;
            project.capture(Path::new("example.watt"))?.digest
        } else {
            "b".repeat(64)
        },
        compiler_sha256: pin.clone(),
        os: std::env::consts::OS,
        arch: std::env::consts::ARCH,
        limits: project.limits,
        host_limits: project.host_limits.clone(),
    };
    if matches!(
        case,
        WorkerCase::PublishCancellation | WorkerCase::LateProfile
    ) {
        use std::sync::atomic::AtomicBool;

        let mut reservation = policy
            .prepare(
                &project,
                "saved",
                crate::build_jobs::Scratch(make("storage/saved")?),
                false,
                None,
            )
            .expect("prepare the saved worker reservation");
        let input = serde_json::to_vec(&identity)?;
        let binding = JobBinding {
            generation: identity.generation,
            submission: Sha256::new_with_prefix(b"watt-build-submission-v1\0")
                .chain_update(&input)
                .finalize()
                .into(),
            ticket: reservation.journal_ticket()?,
        };
        journal.queue("saved", binding)?;
        assert!(reservation
            .start_recorded(
                &admission::Available {
                    cpus: [cpu].into_iter().collect(),
                    tasks: 4,
                    disk: 2 << 20,
                    memory: 100,
                },
                || journal.admitting("saved", binding, input)
            )
            .expect("commit admission before spawning"));
        reservation.before_spawn();
        let leaf = LeafIdentity {
            binding,
            plan: Some([5; 32]),
            unit: "fixture.service".into(),
            invocation: "a".repeat(32),
            cgroup: "/sys/fs/cgroup/fixture.service".into(),
            device: 1,
            inode: 2,
            mount: 3,
            gate_mount: 4,
            main_pid: 4,
        };
        let plan = PreparedSeal::fixture(binding, leaf.unit.clone(), [5; 32]);
        journal.plan_source_build(&identity, &plan)?;
        let planned = fs::read(journal_root.join(STATE))?;
        assert_eq!(
            journal
                .plan_source_build(&identity, &plan)
                .unwrap_err()
                .to_string(),
            "different admission or generation already planned"
        );
        assert_eq!(fs::read(journal_root.join(STATE))?, planned);
        journal.bind_worker("saved", &leaf)?;
        let elapsed = Duration::from_millis(20);
        let retired = Retired::fixture(leaf, elapsed);
        let token = AtomicBool::new(true);
        let interrupted = Err(BuildCapture::check_cancelled(&token).unwrap_err());
        assert!(journal.mark_after_capture("saved", &retired, &interrupted, &token)?);
        let ledger = scratch.0.join("ledger/ledger");
        let before = fs::read(&ledger)?;
        let stopped = fs::read(journal_root.join(STATE))?;
        let mut cancelled = Receipt {
            identity,
            status: Status::Cancelled,
            exit_code: None,
            error: None,
            queued_for: Some(Duration::ZERO),
            elapsed: elapsed - Duration::from_nanos(1),
        };
        let check = || -> anyhow::Result<()> {
            anyhow::ensure!(
                fs::read_dir(&reservation.profiles)?.next().is_none(),
                "unexpected profile at cancellation"
            );
            Ok(())
        };
        // A receipt cannot finish before its own verified retirement.
        assert_eq!(
            journal
                .commit_cancelled_worker(cancelled.clone(), &retired, &policy, &reservation, &check)
                .unwrap_err()
                .to_string(),
            "invalid cancelled generation"
        );
        assert_eq!(fs::read(&ledger)?, before);
        assert_eq!(fs::read(journal_root.join(STATE))?, stopped);
        assert!(!journal_root.join(STAGED).try_exists()?);
        reservation.check_worker(binding.ticket)?;
        cancelled.elapsed = elapsed;
        check()?;
        let extra = reservation.profiles.join("late.profraw");
        if case == WorkerCase::LateProfile {
            fs::write(&extra, b"unexpected")?;
        }
        let result = journal.commit_cancelled_worker(
            cancelled.clone(),
            &retired,
            &policy,
            &reservation,
            &check,
        );
        if case == WorkerCase::LateProfile {
            assert_eq!(
                result.unwrap_err().to_string(),
                "unexpected profile at cancellation"
            );
            assert_eq!(fs::read(&ledger)?, before);
            assert_eq!(fs::read(journal_root.join(STATE))?, stopped);
            assert!(journal_root.join(STAGED).is_file());
            assert!(journal.records().is_err());
            assert_eq!(fs::read(extra)?, b"unexpected");
            reservation.check_worker(binding.ticket)?;
            return Ok(());
        }
        assert_eq!(
            serde_json::to_vec(&result?)?,
            serde_json::to_vec(&cancelled)?
        );
        reservation.worker_published()?;
        assert_ne!(fs::read(&ledger)?, before);
        assert!(!reservation.profiles.try_exists()?);
        drop(reservation);
        drop(journal);
        let mut reader = new_project();
        reader.attach_durable_queue(&policy, Journal::open(&journal_root, epoch, LIMIT)?)?;
        reader.restore_durable_history(&policy)?;
        assert_eq!(
            serde_json::to_vec(reader.result("saved")?)?,
            serde_json::to_vec(&cancelled)?
        );
        assert!(reader.list("saved")?.is_empty());
        return Ok(());
    }
    let mut reads = vec![(compiler.as_path(), pin.as_str())];
    if let Some([suite_pin, target_pin]) = &pins {
        reads.extend([
            (suite.as_path(), suite_pin.as_str()),
            (target.as_path(), target_pin.as_str()),
        ]);
    }
    let claim = admission::Claim::isolated(
        [cpu].into_iter().collect(),
        50,
        1 << 20,
        &reads,
        &make(if loss { "storage/saved" } else { "work" })?,
        &make(if loss { "profiles/saved" } else { "raw" })?,
    )
    .expect("claim the sealed compiler and private worker directories")
    .with_tasks(4)?;
    let charged = pool.submit(claim.clone())?;
    let lease = pool
        .try_start(
            charged,
            &admission::Available {
                cpus: [cpu].into_iter().collect(),
                tasks: 4,
                disk: 2 << 20,
                memory: 100,
            },
        )
        .expect("start the recovery lease")
        .unwrap();
    let ticket = JobBinding {
        generation: identity.generation,
        submission: Sha256::new_with_prefix(b"watt-build-submission-v1\0")
            .chain_update(serde_json::to_vec(&identity)?)
            .finalize()
            .into(),
        ticket: charged.journal_digest(),
    };
    let receipt = Receipt {
        identity,
        status: Status::Succeeded,
        exit_code: Some(0),
        elapsed: Duration::from_secs(1),
        queued_for: Some(Duration::ZERO),
        error: None,
    };
    let leaf = LeafIdentity {
        binding: ticket,
        plan: Some([5; 32]),
        unit: "fixture.service".into(),
        invocation: "a".repeat(32),
        cgroup: "/sys/fs/cgroup/fixture.service".into(),
        device: 1,
        inode: 2,
        mount: 3,
        gate_mount: 4,
        main_pid: 4,
    };
    if loss {
        let input = serde_json::to_vec(&receipt.identity)?;
        let mut seal = PreparedSeal::fixture(ticket, leaf.unit.clone(), [5; 32]);
        seal.affinity = cpu.to_string();
        seal.limits.memory_bytes = 50;
        seal.limits.tasks = 4;
        seal.limits.runtime = project.limits.time;
        journal.queue("saved", ticket)?;
        journal.admitting("saved", ticket, input.clone())?;
        journal.plan_worker("saved", &seal, input)?;
        let planned = journal.contents.clone();
        journal.bind_worker("saved", &leaf)?;
        // Independently size the actual typed receipt at both maximum
        // variable widths. A one-byte-short grant cannot authorize GO.
        let mut worst = journal.contents.clone();
        let (plan, bound_leaf) = journal.bound_worker("saved", ticket)?;
        assert_eq!(bound_leaf, &leaf);
        assert_eq!(worst.records[0].job, "saved");
        let mut failure = receipt.clone();
        failure.status = Status::Failed;
        failure.exit_code = None;
        failure.elapsed = Duration::MAX;
        failure.queued_for = None;
        failure.error = Some(NO_CAPTURE.into());
        let archive = [u8::MAX; 32];
        worst.records[0].state = State::WorkerLost {
            leaf: Box::new(leaf.clone()),
            evidence: Box::new(StopEvidence {
                worker: plan.clone(),
                elapsed: Duration::MAX,
                captured: None,
                cancelled: false,
            }),
            archive,
            envelope: serde_json::to_vec(&(&failure, LOSS_VERSION, &leaf, archive))?,
        };
        let mut unsigned = worst.clone();
        if let State::WorkerLost { archive, .. } = &mut unsigned.records[0].state {
            *archive = [0; 32];
        }
        assert_eq!(
            unsigned.validate(epoch, LIMIT).unwrap_err().to_string(),
            "invalid recovered generation"
        );
        let minimum = (MAGIC.len() + 32 + serde_json::to_vec(&worst)?.len()) as u64;
        journal.commit(planned.clone())?;
        journal.budget.bytes = minimum - 1;
        assert!(rejected_before_write(
            &journal.bind_worker("saved", &leaf).unwrap_err()
        ));
        for budget in [minimum + 1, minimum] {
            journal.budget.bytes = budget;
            journal.commit(planned.clone())?;
            journal.bind_worker("saved", &leaf)?;
            journal.encode(&worst)?;
        }
        drop(lease);
        let work = storage.join("saved");
        let raw = profiles.join("saved");
        let ledger = scratch.0.join("ledger/ledger");
        let original = fs::read(&ledger)?;
        // A stopped job cannot be settled in isolation. Simulate an interrupted
        // earlier publication with a pending record, missing seal or unpaid charge.
        let sibling_error = match case {
            WorkerCase::QueuedSibling => Some("durable journal has unresolved work"),
            WorkerCase::IncompleteSibling => Some("missing supervised build history"),
            WorkerCase::UnchargedSibling => Some("different recovery product store"),
            _ => None,
        };
        if sibling_error.is_some() {
            // Budget the additional historical record separately from the one-job boundary above.
            journal.budget.bytes = 2 * LIMIT.bytes;
            let mut older = receipt.clone();
            older.identity.job = "previous".into();
            older.status = Status::Failed;
            older.exit_code = Some(2);
            let submitted = serde_json::to_vec(&older.identity)?;
            let previous = JobBinding {
                generation: ticket.generation,
                ticket: [8; 32],
                submission: Sha256::new_with_prefix(b"watt-build-submission-v1\0")
                    .chain_update(&submitted)
                    .finalize()
                    .into(),
            };
            journal.queue("previous", previous)?;
            if case != WorkerCase::QueuedSibling {
                let mut history = journal.contents.clone();
                let mut observed = leaf.clone();
                observed.binding = previous;
                observed.invocation = "b".repeat(32);
                observed.inode += 1;
                let root = make("products/receipt-previous")?;
                let data = retained_products::seal(&root, &older, &[], 4096)?;
                let (dev, ino) = admission::checked_private_root(&root)?;
                let mount = admission::fd_mount_id(&admission::pin_path(&root)?)?;
                let envelope = serde_json::to_vec(&(
                    &older,
                    Vec::<crate::build_jobs::Artifact>::new(),
                    "supervised-build-v1",
                    &observed,
                    5u32,
                ))?;
                history.records.last_mut().unwrap().state = State::WorkerTerminal {
                    evidence: Some(Box::new(StopEvidence {
                        worker: WorkerPlan {
                            seal: PreparedSeal::fixture(previous, observed.unit.clone(), [5; 32]),
                            identity: submitted,
                        },
                        elapsed: older.elapsed,
                        captured: Some((5, 2)),
                        cancelled: false,
                    })),
                    leaf: Box::new(observed),
                    products: (dev, ino, mount),
                    files: (case == WorkerCase::UnchargedSibling).then_some(data.files().to_vec()),
                    retained_bytes: Some(data.retained_bytes(&root)?),
                    child_pid: 5,
                    status: TerminalStatus::Failed,
                    envelope,
                };
                journal.commit(history)?;
            }
        }
        let elapsed = Duration::from_millis(20);
        let retired = Retired::recovered_fixture(leaf.clone(), seal.clone(), elapsed);
        journal.mark_retired("saved", &retired, None)?;
        let stopped = fs::read(journal_root.join(STATE))?;
        let archive: Binding = Sha256::digest(&stopped).into();
        let settle_with = |j: &mut Journal, proof: &Retired, approved| {
            project.settle_retired_build(j, "saved", proof, &policy, archive, |_| Ok(approved))
        };
        let settle = |j: &mut Journal, proof: &Retired| settle_with(j, proof, archive);
        if let Some(reason) = sibling_error {
            let error = settle(&mut journal, &retired).unwrap_err();
            assert_eq!(error.to_string(), reason);
            assert_eq!(fs::read(&ledger)?, original);
            assert_eq!(fs::read(journal_root.join(STATE))?, stopped);
            assert!(!journal_root.join(STAGED).try_exists()?);
            pool.confirm_active(ticket.ticket, &claim)?;
            return Ok(());
        }
        // A normal retirement or even identical deserialized evidence does
        // not convey this exact live recovery controller's approval.
        let ordinary = Retired::fixture(leaf.clone(), elapsed);
        assert!(settle(&mut journal, &ordinary).is_err());
        let other = Retired::recovered_fixture(leaf.clone(), seal, elapsed);
        assert!(settle(&mut journal, &other).is_err());
        let wrong = settle_with(&mut journal, &retired, [9; 32]).unwrap_err();
        assert_eq!(wrong.to_string(), "recovery archive differs");
        assert_eq!(fs::read(&ledger)?, original);
        assert_eq!(fs::read(journal_root.join(STATE))?, stopped);
        let artifact = make("products/receipt-saved")?;
        assert!(settle(&mut journal, &retired).is_err());
        fs::remove_dir(artifact)?;
        if saved_test {
            assert_eq!(reads.len(), 3);
            assert_eq!(
                policy
                    .recovery_claim(&project, "saved")
                    .expect("recover the exact pair claim"),
                claim
            );
            let compiler_only = admission::Claim::isolated(
                [cpu].into_iter().collect(),
                50,
                1 << 20,
                &reads[..1],
                &work,
                &raw,
            )
            .expect("construct a claim missing both saved inputs")
            .with_tasks(4)
            .expect("same task budget");
            assert!(pool.confirm_active(ticket.ticket, &compiler_only).is_err());
            pool.confirm_active(ticket.ticket, &claim)
                .expect("the original ticket is still held");
        } else {
            fs::write(source.join("example.watt"), "(module (func))")?;
            assert!(settle(&mut journal, &retired).is_err());
            fs::write(source.join("example.watt"), "(module)")?;
        }
        for (index, dir) in [&work, &raw].into_iter().enumerate() {
            let replaced = scratch.0.join("replaced");
            fs::rename(dir, &replaced)?;
            fs::DirBuilder::new().mode(0o700).create(dir)?;
            assert!(settle(&mut journal, &retired).is_err());
            fs::remove_dir(dir)?;
            fs::rename(&replaced, dir)?;
            fs::write(dir.join("provisional"), b"unpublished")?;
            assert!(settle(&mut journal, &retired).is_err());
            fs::rename(
                dir.join("provisional"),
                scratch.0.join(format!("evidence-{index}")),
            )
            .expect("preserve provisional evidence before retry");
        }
        assert_eq!(fs::read(&ledger)?, original);
        assert_eq!(fs::read(journal_root.join(STATE))?, stopped);
        let mut approvals = 0;
        let result = project.settle_retired_build(
            &mut journal,
            "saved",
            &retired,
            &policy,
            archive,
            |identity| {
                assert_eq!(identity.job, "saved");
                approvals += 1;
                if approvals == 2 {
                    if case == WorkerCase::Withdrawn {
                        anyhow::bail!("settlement authority withdrawn");
                    }
                    if case == WorkerCase::LedgerDrift {
                        let other = scratch.0.join("replacement-ledger");
                        fs::copy(&ledger, &other)?;
                        fs::rename(other, &ledger)?;
                    }
                    if case == WorkerCase::JournalDrift {
                        let staged = journal_root.join(STAGED);
                        let mut bytes = fs::read(&staged)?;
                        bytes[0] ^= 1;
                        fs::write(staged, bytes)?;
                    }
                    if case == WorkerCase::CompilerDrift {
                        // A readable sealed input passes the outer mode check
                        // but the pinned compiler must keep its execute bit.
                        fs::set_permissions(&compiler, fs::Permissions::from_mode(0o400))?;
                    }
                    if case == WorkerCase::Drift {
                        fs::write(raw.join("late"), b"unexpected producer")?;
                    }
                }
                Ok(archive)
            },
        );
        assert_eq!(approvals, 2);
        if !matches!(case, WorkerCase::Lost | WorkerCase::SavedLost) {
            assert!(result.is_err());
            let diagnostic = format!("{:#}", result.unwrap_err());
            if case == WorkerCase::LedgerDrift {
                assert!(
                    diagnostic.contains("ledger changed during recovery"),
                    "{diagnostic}"
                );
            }
            if case == WorkerCase::JournalDrift {
                assert!(
                    diagnostic.contains("recovery journal changed during authorization"),
                    "{diagnostic}"
                );
            }
            if case == WorkerCase::CompilerDrift {
                assert!(
                    diagnostic.contains("recovery compiler changed during verification"),
                    "{diagnostic}"
                );
                fs::set_permissions(&compiler, fs::Permissions::from_mode(0o500))?;
            }
            pool.confirm_active(ticket.ticket, &claim)?;
            assert_eq!(fs::read(&ledger)?, original);
            assert_eq!(fs::read(journal_root.join(STATE))?, stopped);
            assert!(journal_root.join(STAGED).is_file());
            return Ok(());
        }
        let failed = result?;
        if saved_test {
            assert_eq!(failed.identity.recipe, Recipe::Test);
            assert_eq!(failed.identity.entry, snapshot::SUITE);
            assert!(
                matches!(&journal.records().expect("read recovered journal")[0].state,
                State::WorkerLost { archive: recorded, evidence, .. }
                    if recorded == &archive && evidence.captured.is_none())
            );
        }
        assert_eq!(failed.status, Status::Failed);
        assert_eq!(failed.exit_code, None);
        assert_eq!(failed.queued_for, None);
        assert_eq!(
            failed.error.as_deref(),
            Some("worker retired without a verified command receipt")
        );
        assert!(settle(&mut journal, &retired).is_err());
        pool.check_retired(&[ticket.ticket].into_iter().collect())?;
        let released = fs::read(&ledger)?;
        drop(journal);
        drop(policy);
        fs::remove_dir(work)?;
        fs::remove_dir(raw)?;
        let policy = make_policy()?
            .enforce()?
            .open_retained_products(products.clone())?;
        let mut restored = new_project();
        restored.attach_durable_queue(&policy, Journal::open(&journal_root, epoch, LIMIT)?)?;
        restored.restore_durable_history(&policy)?;
        assert_eq!(
            serde_json::to_vec(restored.result("saved")?)?,
            serde_json::to_vec(&failed)?
        );
        assert!(restored.list("saved")?.is_empty());
        assert!(restored.get("saved", "module.wasm").is_err());
        assert!(restored.pull("saved", "module.wasm", "wrong.wasm").is_err());
        assert!(restored.current.is_none() && restored.pending.is_none());
        assert_eq!(fs::read(&ledger)?, released);
        let mut broker = Broker::new(1, 1)?;
        broker.register(restored)?;
        if saved_test {
            let session = broker
                .authorize(
                    "restore",
                    Grants {
                        build: false,
                        test: false,
                        read: true,
                        cancel: false,
                    },
                )
                .expect("read the recovered loss without an execution grant");
            assert!(
                matches!(broker.dispatch(&session, Request::List { job: "saved".into() })
                .expect("list the loss"), Response::List { artifacts, .. } if artifacts.is_empty())
            );
            assert!(broker
                .dispatch(
                    &session,
                    Request::Get {
                        job: "saved".into(),
                        artifact: "stdout".into(),
                        offset: 0,
                        length: 1,
                    }
                )
                .is_err());
            assert_eq!(
                fs::read(&ledger).expect("read the released ledger"),
                released
            );
            return Ok(());
        }
        let session = broker
            .authorize(
                "restore",
                Grants {
                    build: true,
                    read: true,
                    cancel: true,
                    test: false,
                },
            )
            .expect("authorize the replacement session");
        fs::write(source.join("other.watt"), "(module)")?;
        let fresh = broker
            .submit_checked(
                &session,
                Recipe::Build,
                Path::new("other.watt"),
                &policy,
                None,
                |_| Ok(()),
            )
            .expect("submit the next generation");
        assert!(fresh.generation > ticket.generation);
        assert!(matches!(
            broker.dispatch(&session, Request::Cancel { job: fresh.job })?,
            Response::Cancel {
                status: Status::Cancelled,
                ..
            }
        ));
        return Ok(());
    }
    if case == WorkerCase::Cancelled {
        use std::sync::atomic::AtomicBool;
        let submitted = serde_json::to_vec(&receipt.identity)?;
        let plan = PreparedSeal::fixture(ticket, leaf.unit.clone(), [5; 32]);
        journal.queue("saved", ticket)?;
        journal.admitting("saved", ticket, submitted.clone())?;
        journal.plan_worker("saved", &plan, submitted)?;
        journal.bind_worker("saved", &leaf)?;
        let held = journal.contents.clone();
        let retired = Retired::fixture(leaf.clone(), Duration::from_millis(20));
        let requested = AtomicBool::new(true);
        assert!(journal
            .prepare_cancelled_stop("saved", &retired, vec![1])
            .is_err());
        // A simultaneous token cannot turn a broken protocol, untyped
        // diagnostic or recovery stop into a confirmed cancellation.
        for err in [
            io::Error::from(io::ErrorKind::UnexpectedEof),
            invalid("gated build cancelled"),
        ] {
            assert!(!journal.mark_after_capture("saved", &retired, &Err(err), &requested)?);
            assert!(journal
                .prepare_cancelled_stop("saved", &retired, vec![1])
                .is_err());
            pool.confirm_active(ticket.ticket, &claim)?;
            journal.commit(held.clone())?;
        }
        let interrupted = Err(BuildCapture::check_cancelled(&requested).unwrap_err());
        assert!(!journal
            .mark_after_capture("saved", &retired, &interrupted, &AtomicBool::new(false))
            .expect("record interruption without a cancellation request"));
        assert!(journal
            .prepare_cancelled_stop("saved", &retired, vec![1])
            .is_err());
        journal.commit(held)?;
        assert!(journal.mark_after_capture("saved", &retired, &interrupted, &requested)?);
        let mut cancelled = receipt;
        cancelled.exit_code = None;
        cancelled.status = Status::Cancelled;
        let envelope = serde_json::to_vec(&(&cancelled, "supervised-cancel-v1", &leaf))?;
        let publication = journal.prepare_cancelled_stop("saved", &retired, envelope)?;
        journal.publish_retired(publication, || Ok(()))?;
        let mut project = new_project();
        assert!(project
            .attach_durable_queue(&policy, journal)
            .unwrap_err()
            .to_string()
            .contains("remains in ledger"));
        let update = admission::Retention {
            root: &products,
            owner: epoch,
            previous: 0,
            additional: 0,
        };
        lease.with_retention(ticket.ticket, &claim, Some(update), || Ok(true))?;
        let reopen = || Journal::open(&journal_root, epoch, LIMIT);
        let alleged = make("products/receipt-saved")?;
        project.attach_durable_queue(&policy, reopen()?)?;
        assert!(project.restore_durable_history(&policy).is_err());
        assert!(project.jobs.is_empty());
        fs::remove_dir(alleged)?;
        project.restore_durable_history(&policy)?;
        assert_eq!(
            serde_json::to_vec(project.result("saved")?)?,
            serde_json::to_vec(&cancelled)?
        );
        assert_eq!(project.cancel("saved")?, Status::Cancelled);
        assert!(project.list("saved")?.is_empty());
        for name in ["stdout", "stderr", "module.wasm"] {
            assert!(project.get("saved", name).is_err());
        }
        assert!(project.pull("saved", "module.wasm", "wrong.wasm").is_err());
        assert!(!output.join("wrong.wasm").exists());
        assert!(fs::read_dir(&products)?.next().is_none());
        drop(project);
        let original = reopen()?.contents.clone();
        // A cancellation can race a complete command. Reopening its
        // evidence must apply the same PID and exit checks as the wire.
        for (pid, code, valid) in [
            (0, 0, false),
            (leaf.main_pid, 0, false),
            (5, -1, false),
            (5, 256, false),
            (5, 0, true),
            (5, 255, true),
        ] {
            let mut changed = original.clone();
            let evidence =
                cancellation_mut(&mut changed.records[0].state).expect("cancelled worker");
            evidence.captured = Some((pid, code));
            let json = serde_json::to_vec(&changed)?;
            fs::write(
                journal_root.join(STATE),
                [MAGIC, &Sha256::digest(&json)[..], &json].concat(),
            )
            .expect("install the checksummed cancellation record");
            assert_eq!(reopen().is_ok(), valid, "pid {pid}, exit {code}");
        }
        let mut journal = reopen()?;
        let mut changed = journal.contents.clone();
        let evidence = cancellation_mut(&mut changed.records[0].state).expect("cancelled worker");
        evidence.cancelled = false;
        assert!(terminal_bytes_mut(&mut changed.records[0].state).is_none());
        assert!(journal.commit(changed).is_err());
        return Ok(());
    }
    // The rejection fixtures are themselves sealed and fully checksummed.
    // A plausible PASS line cannot replace the complete ordered inventory.
    let (name, media, bytes, adapter): (_, _, &[u8], _) = if saved_test {
        let report: &[u8] = if case == WorkerCase::SavedIncomplete {
            b"PASS test_z (1)\n"
        } else {
            b"PASS test_z (1)\nPASS test_a (1)\n"
        };
        let adapter = if case == WorkerCase::SavedWrongAdapter {
            "supervised-build-v1"
        } else {
            "supervised-saved-test-v1"
        };
        ("stdout", "application/octet-stream", report, adapter)
    } else {
        (
            "module.wasm",
            "application/wasm",
            b"\0asm\x01\0\0\0",
            "supervised-build-v1",
        )
    };
    let product = Product::new(name, media, bytes.to_vec());
    let root = make("products/receipt-saved")?;
    let manifest = [product.info().clone()];
    let data = [(manifest[0].clone(), bytes)];
    let sealed = retained_products::seal(&root, &receipt, &data, bytes.len() as u64)?;
    let (dev, ino) = admission::checked_private_root(&root)?;
    let mount = admission::fd_mount_id(&admission::pin_path(&root)?)?;
    let envelope = serde_json::to_vec(&(&receipt, &manifest, adapter, &leaf, 5u32))?;
    let mut next = journal.contents.clone();
    next.records.push(Record {
        job: "saved".into(),
        binding: ticket,
        state: State::WorkerTerminal {
            evidence: Some(Box::new(StopEvidence {
                worker: WorkerPlan {
                    seal: PreparedSeal::fixture(ticket, leaf.unit.clone(), [5; 32]),
                    identity: serde_json::to_vec(&receipt.identity)?,
                },
                elapsed: Duration::from_millis(10),
                captured: Some((5, 0)),
                cancelled: false,
            })),
            leaf: Box::new(leaf),
            products: (dev, ino, mount),
            files: Some(sealed.files().to_vec()),
            retained_bytes: Some(sealed.retained_bytes(&root)?),
            child_pid: 5,
            status: TerminalStatus::Succeeded,
            envelope,
        },
    });
    if saved_test {
        journal
            .commit(next)
            .expect("store the synthetic terminal evidence");
        let charge = sealed
            .retained_bytes(&root)
            .expect("measure the saved report");
        assert_eq!(
            journal.retained_bytes().expect("read journal charge"),
            charge
        );
        assert!(charge > bytes.len() as u64);
        let update = admission::Retention {
            root: &products,
            owner: epoch,
            previous: 0,
            additional: charge,
        };
        lease
            .with_retention(ticket.ticket, &claim, Some(update), || Ok(true))
            .expect("transfer the active lease to the retained report");
        drop(journal);
        drop(policy);
        let ledger = scratch.0.join("ledger/ledger");
        let released = fs::read(&ledger).expect("capture settled ledger");
        let policy = make_policy()
            .expect("create reader policy")
            .enforce()
            .expect("enforce reader policy")
            .open_retained_products(products.clone())
            .expect("open the retained store");
        let mut reader = new_project();
        reader
            .attach_durable_queue(
                &policy,
                Journal::open(&journal_root, epoch, LIMIT).expect("reopen journal"),
            )
            .expect("attach the retired saved-test ticket");
        let restored = reader.restore_durable_history(&policy);
        let refusal = match case {
            WorkerCase::SavedIncomplete => Some("saved suite result mismatch"),
            WorkerCase::SavedWrongAbi => Some("invalid saved suite test export"),
            WorkerCase::SavedWrongAdapter => Some("supervised terminal envelope differs"),
            _ => None,
        };
        if let Some(reason) = refusal {
            assert_eq!(restored.unwrap_err().to_string(), reason);
            assert!(reader.jobs.is_empty());
        } else {
            restored.expect("restore the ordered report");
            assert!(reader.current.is_none() && reader.pending.is_none());
            let mut broker = Broker::new(1, 1).expect("create reader broker");
            broker
                .register(reader)
                .expect("register the restored reader");
            let read = broker
                .authorize(
                    "restore",
                    Grants {
                        build: false,
                        test: false,
                        read: true,
                        cancel: false,
                    },
                )
                .expect("issue read-only grant");
            let result = broker
                .dispatch(
                    &read,
                    Request::Result {
                        job: "saved".into(),
                    },
                )
                .expect("read test receipt");
            let expected = serde_json::to_vec(&receipt).expect("encode original receipt");
            assert!(matches!(result, Response::Result { receipt: restored }
                if restored.status == Status::Succeeded && restored.identity.recipe == Recipe::Test
                && restored.identity.entry == snapshot::SUITE && restored.exit_code == Some(0)
                && serde_json::to_vec(&restored).expect("encode restored receipt") == expected));
            assert!(
                matches!(broker.dispatch(&read, Request::List { job: "saved".into() })
                .expect("list the sealed report"), Response::List { artifacts, .. } if artifacts == manifest)
            );
            let get = |artifact: &str| Request::Get {
                job: "saved".into(),
                artifact: artifact.into(),
                offset: 0,
                length: bytes.len() as u32,
            };
            assert!(
                matches!(broker.dispatch(&read, get("stdout")).expect("read the sealed report"),
                Response::Get { bytes: actual, .. } if actual == bytes)
            );
            assert!(broker.dispatch(&read, get("module.wasm")).is_err());
            assert!(broker
                .dispatch(
                    &read,
                    Request::Submit {
                        recipe: Recipe::Test,
                        entry: snapshot::SUITE.into(),
                    }
                )
                .is_err());
            broker.revoke(&read).expect("revoke read access");
            assert!(broker.dispatch(&read, get("stdout")).is_err());
        }
        assert_eq!(
            fs::read(&ledger).expect("read ledger after restore"),
            released
        );
        return Ok(());
    }
    for captured in [(6, 0), (5, 1)] {
        let mut changed = next.clone();
        if let State::WorkerTerminal {
            evidence: Some(evidence),
            ..
        } = &mut changed.records[0].state
        {
            evidence.captured = Some(captured);
        }
        assert_eq!(
            changed.validate(epoch, LIMIT).unwrap_err().to_string(),
            "terminal command differs from retired capture"
        );
    }
    // An older record may lack a charge. Reopening its exact checksummed
    // journal must not silently count that directory as free disk.
    let mut legacy = next.clone();
    if let State::WorkerTerminal { retained_bytes, .. } = &mut legacy.records[0].state {
        *retained_bytes = None;
    }
    let audit_root = make("charge-history")?;
    let mut audit = Journal::initialize(&audit_root, epoch, LIMIT)?;
    audit.commit(legacy)?;
    drop(audit);
    let mut audit = Journal::open(&audit_root, epoch, LIMIT)?;
    assert_eq!(
        audit.retained_bytes().unwrap_err().to_string(),
        "missing retained disk charge"
    );
    let mut overflow = next.clone();
    let mut second = overflow.records[0].clone();
    second.job = "previous".into();
    second.binding = binding("previous", ticket.generation);
    if let State::WorkerTerminal {
        leaf,
        evidence,
        retained_bytes,
        ..
    } = &mut second.state
    {
        leaf.binding = second.binding;
        *evidence = None;
        *retained_bytes = Some(u64::MAX);
    }
    overflow.records.push(second);
    audit.commit(overflow)?;
    assert_eq!(
        audit.retained_bytes().unwrap_err().to_string(),
        "retained disk charge overflow"
    );
    audit.commit(next.clone())?;
    assert_eq!(audit.retained_bytes()?, sealed.retained_bytes(&root)?);
    drop(audit);
    // A valid envelope cannot transfer an active worker receipt to a
    // policy which never enforced its placements.
    let weak = make_policy()?;
    let mut unprotected = new_project();
    let weak_binding = weak.journal_binding(&unprotected)?;
    let mut weak_journal = Journal::initialize(&make("weak")?, weak_binding, LIMIT)?;
    let mut saved = next.clone();
    saved.binding = weak_binding;
    weak_journal.commit(saved)?;
    assert!(unprotected
        .attach_durable_queue(&weak, weak_journal)
        .unwrap_err()
        .to_string()
        .contains("enforced host reservation"));
    assert!(unprotected.jobs.is_empty());

    // Both stages of a failed settlement prevent activation. Even after
    // a successful rename, an unsynced absence is not retirement proof.
    journal.commit(next.clone())?;
    let mut blocked = new_project();
    assert!(blocked
        .attach_durable_queue(&policy, journal)
        .unwrap_err()
        .to_string()
        .contains("remains in ledger"));
    pool.inject_sync_failure(true);
    let update = admission::Retention {
        root: &products,
        owner: epoch,
        previous: 0,
        additional: sealed.retained_bytes(&root)?,
    };
    assert!(admission::may_be_published(
        &lease
            .with_retention(ticket.ticket, &claim, Some(update), || Ok(true))
            .unwrap_err()
    ));
    let reopen = || Journal::open(&journal_root, epoch, LIMIT);
    assert!(blocked
        .attach_durable_queue(&policy, reopen()?)
        .unwrap_err()
        .to_string()
        .contains("directory sync failure"));
    pool.inject_sync_failure(false);
    blocked.attach_durable_queue(&policy, reopen()?)?;
    assert_eq!(
        blocked
            .settle_durable_queue("absent", false)
            .unwrap_err()
            .to_string(),
        "missing durable job; retain reservation"
    );
    pool.inject_sync_failure(true);
    assert!(blocked
        .restore_durable_history(&policy)
        .unwrap_err()
        .to_string()
        .contains("directory sync failure"));
    assert!(blocked.jobs.is_empty());
    pool.inject_sync_failure(false);
    blocked.restore_durable_history(&policy)?;
    assert_eq!(blocked.jobs.len(), 1);
    drop(blocked);
    let mut journal = reopen()?;

    // A canonical, correctly checksummed envelope carrying a different
    // snapshot still fails the original submission digest.
    let mut altered = next.clone();
    assert!(cancellation_mut(&mut altered.records[0].state).is_none());
    let envelope = terminal_bytes_mut(&mut altered.records[0].state).expect("terminal worker");
    let slot = envelope.windows(64).position(|w| w == [b'b'; 64]).unwrap();
    envelope[slot] = b'c';
    journal.commit(altered)?;
    let mut wrong = new_project();
    wrong.attach_durable_queue(&policy, journal)?;
    assert!(wrong.restore_durable_history(&policy).is_err());
    assert!(wrong.jobs.is_empty());
    drop(wrong);
    let mut journal = Journal::open(&journal_root, epoch, LIMIT)?;
    journal.commit(next)?;
    drop(journal);

    // Replacing an authorized workspace or storage root at the same path
    // must not transfer its history even to an otherwise correct policy.
    assert!(fs::read_dir(&storage)?.next().is_none());
    for dir in [&source, &storage, &products] {
        let original = scratch.0.join("original");
        fs::rename(dir, &original)?;
        fs::DirBuilder::new().mode(0o700).create(dir)?;
        let mut changed = new_project();
        assert!(changed
            .attach_durable_queue(&policy, Journal::open(&journal_root, epoch, LIMIT)?)
            .is_err());
        fs::remove_dir(dir)?;
        fs::rename(original, dir)?;
    }
    // Equal validated bytes under a replacement inode do not describe
    // the product directory sealed for this exact generation.
    let saved_root = products.join("original");
    fs::rename(&root, &saved_root)?;
    let replacement = make("products/receipt-saved")?;
    retained_products::seal(&replacement, &receipt, &[(manifest[0].clone(), bytes)], 8)?;
    let mut swapped = new_project();
    swapped.attach_durable_queue(&policy, reopen()?)?;
    assert!(swapped
        .restore_durable_history(&policy)
        .unwrap_err()
        .to_string()
        .contains("retained product directory replaced"));
    assert!(swapped.jobs.is_empty());
    drop(swapped);
    fs::rename(&replacement, products.join("replacement"))?;
    fs::rename(saved_root, &root)?;

    // Keep the entire receipt, directory inode, mode and bytes unchanged.
    // The replacement file by itself must prevent importing any history.
    let original = products.join("original-file");
    let path = root.join("module.wasm");
    fs::rename(&path, &original)?;
    fs::copy(&original, &path)?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o400))?;
    assert_eq!(fs::read(&path)?, bytes);
    assert_ne!(fs::metadata(&path)?.ino(), fs::metadata(&original)?.ino());
    assert!(sealed.recheck_files(&root).is_err());
    let mut swapped = new_project();
    swapped.attach_durable_queue(&policy, reopen()?)?;
    assert!(swapped
        .restore_durable_history(&policy)
        .unwrap_err()
        .to_string()
        .contains("retained product file replaced"));
    assert!(swapped.jobs.is_empty());
    drop(swapped);
    fs::remove_file(&path)?;
    fs::rename(original, &path)?;
    sealed.recheck_files(&root)?;

    let mut recovered = new_project();
    recovered.attach_durable_queue(&policy, Journal::open(&journal_root, epoch, LIMIT)?)?;
    recovered.restore_durable_history(&policy)?;
    assert!(recovered
        .pull("saved", "module.wasm", "stale.wasm")
        .is_err());
    let mut broker = Broker::new(1, 2)?;
    broker.register(recovered)?;
    let read = Grants {
        build: false,
        test: false,
        read: true,
        cancel: false,
    };
    let denied = broker
        .authorize(
            "restore",
            Grants {
                read: false,
                ..read
            },
        )
        .expect("issue a session without read access");
    let fresh = broker.authorize("restore", read)?;
    let get = || Request::Get {
        job: "saved".into(),
        artifact: "module.wasm".into(),
        offset: 0,
        length: 8,
    };
    assert!(broker.dispatch(&denied, get()).is_err());
    assert!(
        matches!(broker.dispatch(&fresh, Request::Result { job:"saved".into() })?, Response::Result{receipt} if receipt.status==Status::Succeeded)
    );
    assert!(
        matches!(broker.dispatch(&fresh, Request::List { job:"saved".into() })?, Response::List{artifacts,..} if artifacts==manifest)
    );
    let path = root.join("module.wasm");
    fs::remove_file(&path)?;
    fs::write(&path, b"tampered")?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o400))?;
    assert!(
        matches!(broker.dispatch(&fresh, get())?, Response::Get{bytes: actual,..} if actual==bytes)
    );
    broker.revoke(&fresh)?;
    assert!(broker.dispatch(&fresh, get()).is_err());
    drop(broker);
    let mut corrupt = new_project();
    corrupt.attach_durable_queue(&policy, Journal::open(&journal_root, epoch, LIMIT)?)?;
    assert!(corrupt.restore_durable_history(&policy).is_err());
    assert!(corrupt.jobs.is_empty());
    assert!(!output.join("stale.wasm").exists());
    Ok(())
}

#[test]
fn revoked_after_staging_preserves_prior_journal_and_evidence() -> Result<()> {
    let scratch = Scratch::new()?;
    let mut journal = Journal::initialize(&scratch.0, B, LIMIT)?;
    let generation = journal.allocate_generation()?;
    journal.queue("worker", binding("worker", generation))?;
    let original = fs::read(scratch.0.join(STATE))?;
    let mut next = journal.contents.clone();
    next.records[0].state = State::Running;
    let refused = journal.commit_checked(next, File::sync_all, || {
        assert_ne!(fs::read(scratch.0.join(STAGED))?, original);
        Err(invalid("grant revoked at commit"))
    });
    assert_eq!(refused.unwrap_err().to_string(), "grant revoked at commit");
    assert_eq!(fs::read(scratch.0.join(STATE))?, original);
    assert!(scratch.0.join(STAGED).is_file());
    assert!(journal.records().is_err());
    drop(journal);
    assert!(Journal::open(&scratch.0, B, LIMIT).is_err());
    Ok(())
}

#[test]
fn restart_rejects_repeated_identities_and_stale_publication() -> Result<()> {
    let scratch = Scratch::new()?;
    let root = &scratch.0;
    for invalid in [
        Budget { jobs: 0, ..LIMIT },
        Budget {
            bytes: MAGIC.len() as u64 + 32,
            ..LIMIT
        },
    ] {
        assert_eq!(
            Journal::initialize(root, B, invalid)
                .err()
                .unwrap()
                .to_string(),
            "missing journal metadata budget"
        );
    }
    let mut journal = Journal::initialize(root, B, LIMIT)?;
    assert_eq!(
        journal.pin_file(STAGED).unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
    let stale = Publication {
        next: journal.contents.clone(),
        previous: journal.state_seal,
    };
    let approvals = std::cell::Cell::new(0);
    let approve = || {
        approvals.set(approvals.get() + 1);
        Ok(())
    };
    let initial = Publication {
        next: journal.contents.clone(),
        previous: journal.state_seal,
    };
    journal.publish_retired(initial, approve)?;
    assert_eq!(approvals.get(), 1);
    let generation = journal.allocate_generation()?;
    for name in ["first", "second"] {
        journal.queue(name, binding(name, generation))?;
    }
    let mut exhausted = journal.contents.clone();
    exhausted.generation = u64::MAX;
    journal.commit(exhausted)?;
    let prior = fs::read(root.join(STATE))?;
    assert_eq!(
        journal.allocate_generation().unwrap_err().to_string(),
        "journal generation exhausted"
    );
    assert_eq!(
        journal
            .record("absent", binding("absent", generation))
            .unwrap_err()
            .to_string(),
        "unknown journal job"
    );
    assert_eq!(
        journal
            .publish_retired(stale, approve)
            .unwrap_err()
            .to_string(),
        "journal changed before publication"
    );
    assert_eq!(approvals.get(), 1);
    for duplicate_ticket in [true, false] {
        let mut changed = journal.contents.clone();
        let first = changed.records[0].binding;
        if duplicate_ticket {
            changed.records[1].binding.ticket = first.ticket;
        } else {
            changed.records[1].binding.submission = first.submission;
        }
        assert_eq!(
            journal.commit(changed).unwrap_err().to_string(),
            "duplicate journal reservation or submission identity"
        );
    }
    assert_eq!(fs::read(root.join(STATE))?, prior);
    drop(journal);
    assert_eq!(
        Journal::open(root, B, Budget { jobs: 1, ..LIMIT })
            .err()
            .unwrap()
            .to_string(),
        "journal job budget exceeded"
    );
    assert_eq!(Journal::open(root, B, LIMIT)?.records()?.len(), 2);
    Ok(())
}

#[test]
fn published_replacement_is_detected_before_success() -> Result<()> {
    let scratch = Scratch::new()?;
    let mut journal = Journal::initialize(&scratch.0, B, LIMIT)?;
    let mut next = journal.contents.clone();
    next.generation += 1;
    let state = scratch.0.join(STATE);
    let error = journal
        .commit_with_sync(next, |file| {
            if file.metadata()?.is_dir() {
                let other = scratch.0.join("other");
                fs::copy(&state, &other)?;
                fs::rename(other, &state)?;
            }
            file.sync_all()
        })
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "published journal differs from committed state"
    );
    assert!(journal.records().is_err());
    Ok(())
}

#[test]
fn journal_readback_rejects_replaced_and_linked_files() -> Result<()> {
    let scratch = Scratch::new()?;
    let journal = Journal::initialize(&scratch.0, B, LIMIT)?;
    let state = scratch.0.join(STATE);
    let old = scratch.0.join("original");
    let other = Scratch::new()?;
    let directory = File::open(&other.0)?;
    assert_eq!(
        lock_directory(&directory, journal.identity)
            .unwrap_err()
            .to_string(),
        "journal directory changed during opening"
    );
    // A rejected descriptor must not hold the lock on the other directory.
    let second = Journal::initialize(&other.0, B, LIMIT)?;
    assert!(second.records()?.is_empty());
    let pinned = journal.pin_file(STATE)?;
    let identity = id(&pinned.metadata()?);
    fs::rename(&state, &old)?;
    fs::copy(&old, &state)?;
    let replacement = File::open(&state)?;
    assert_eq!(
        verify_identity(
            &replacement,
            identity,
            "journal state changed while opening"
        )
        .unwrap_err()
        .to_string(),
        "journal state changed while opening"
    );
    assert_eq!(
        journal
            .read_pinned_file(STATE, pinned)
            .unwrap_err()
            .to_string(),
        "journal state changed while reading"
    );
    fs::rename(old, &state)?;
    let staged = scratch.0.join(STAGED);
    fs::copy(&state, &staged)?;
    let file = File::open(&staged)?;
    let alias = scratch.0.join("alias");
    fs::hard_link(&staged, &alias)?;
    assert_eq!(
        journal.staged_metadata(&file).unwrap_err().to_string(),
        "invalid staged journal file"
    );
    fs::remove_file(alias)?;
    assert_eq!(journal.staged_metadata(&file)?.nlink(), 1);
    fs::remove_file(staged)?;
    assert!(journal.records()?.is_empty());
    Ok(())
}

#[test]
fn loss_reservation_requires_an_identity_slot_and_checked_sizes() -> Result<()> {
    let identity = br#"{"job":"build"}"#;
    let mut envelope = br#"{"identity":null}"#.to_vec();
    insert_loss_identity(&mut envelope, identity)?;
    assert_eq!(envelope, br#"{"identity":{"job":"build"}}"#);
    let prior = envelope.clone();
    assert_eq!(
        insert_loss_identity(&mut envelope, identity)
            .unwrap_err()
            .to_string(),
        "missing loss receipt placeholder"
    );
    assert_eq!(envelope, prior);
    let free = usize::MAX - envelope.len();
    let message = "journal stop evidence size overflow";
    assert_eq!(
        add_metadata_bytes(free, envelope.len(), message)?,
        usize::MAX
    );
    assert_eq!(
        add_metadata_bytes(free, envelope.len() + 1, message)
            .unwrap_err()
            .to_string(),
        message
    );
    Ok(())
}
