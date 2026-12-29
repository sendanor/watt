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
    journal.queue("complete", generation)?;
    journal.running("complete")?;
    let envelope = b"sealed canonical receipt and product digest".to_vec();
    journal.publish_terminal("complete", TerminalStatus::Succeeded, envelope.clone())?;
    journal.publish_terminal("complete", TerminalStatus::Succeeded, envelope.clone())?;
    assert!(journal
        .publish_terminal("complete", TerminalStatus::Failed, envelope.clone())
        .is_err());
    journal.queue("waiting", generation)?;
    journal.queue("possibly-running", generation)?;
    journal.running("possibly-running")?;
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
    assert!(journal.queue("complete", 3).is_err());
    assert!(journal.queue("bad", 4).is_err());
    assert!(journal.queue("../unsafe", 3).is_err());
    assert!(journal
        .publish_terminal("waiting", TerminalStatus::Succeeded, vec![1])
        .is_err());
    assert!(journal.running("complete").is_err());
    assert!(journal
        .publish_terminal("possibly-running", TerminalStatus::Failed, vec![])
        .is_err());
    assert!(journal
        .publish_terminal("unknown", TerminalStatus::Failed, vec![1])
        .is_err());
    journal.publish_terminal("waiting", TerminalStatus::Cancelled, vec![1])?;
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
    journal.queue("one", g)?;
    journal.running("one")?;
    let before = fs::read(scratch.0.join(STATE))?;
    assert!(journal.queue("two", g).is_err());
    assert!(journal
        .publish_terminal("one", TerminalStatus::Succeeded, vec![0; 1024])
        .is_err());
    assert_eq!(fs::read(scratch.0.join(STATE))?, before);
    assert_eq!(journal.records()?[0].state, State::Running);
    journal.publish_terminal("one", TerminalStatus::Failed, vec![42])?;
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
