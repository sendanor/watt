use super::*;
use crate::build_jobs::{
    broker::{Broker, Grants, Request, Response},
    Limits, Recipe, Status,
};
use std::collections::BTreeSet;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn cpus(values: &[u32]) -> BTreeSet<u32> {
    values.iter().copied().collect()
}
fn available() -> admission::Available {
    admission::Available {
        tasks: 16,
        cpus: cpus(&[0, 1]),
        memory: 100,
        disk: 100,
    }
}
struct Fixture {
    root: Scratch,
    compiler: PathBuf,
    profiles: PathBuf,
    pool: admission::Pool,
}
impl Fixture {
    fn new() -> Result<Self> {
        let root = PathBuf::from(std::env::var_os("HOME").context("private HOME")?)
            .canonicalize()?
            .join(format!(
                "watt-reserved-worker-{}-{}",
                std::process::id(),
                SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
            ));
        DirBuilder::new().mode(0o700).create(&root)?;
        let cleanup = Scratch(root.clone());
        let profiles = root.join("profiles");
        DirBuilder::new().mode(0o700).create(&profiles)?;
        let pool = admission::Pool::initialize_new(
            &root.join("ledger"),
            admission::Budget {
                tasks: 16,
                cpus: cpus(&[0, 1]),
                memory: 100,
                disk: 100,
                jobs: 32,
            },
        )?;
        // Test-only compiler stand-in. This is a fixed, sealed local fixture,
        // not an arbitrary production recipe. A FIFO barrier holds one actual
        // worker process until the test releases it; no sleep-based ordering.
        let compiler = root.join("compiler");
        // Find the installed test helper before the worker clears PATH.
        let mkfifo = std::env::split_paths(&std::env::var_os("PATH").context("test PATH")?)
            .map(|root| root.join("mkfifo"))
            .find(|path| path.is_file())
            .context("test mkfifo")?;
        // Preserve the executable name for multicall coreutils installations.
        let mkfifo = std::path::absolute(mkfifo)?;
        let helper = mkfifo
            .to_str()
            .context("test helper path")?
            .replace('\'', "'\\''");
        fs::write(&compiler,format!("#!/bin/sh\nset -eu\ncase \"$2\" in ./long.watt) '{helper}' ../ready; IFS= read -r line < ../ready;; esac\nprintf 'synthetic profile only' > \"$LLVM_PROFILE_FILE\"\nprintf 'PASS fixture\\n'\n"))?;
        fs::set_permissions(&compiler, fs::Permissions::from_mode(0o500))?;
        Ok(Self {
            root: cleanup,
            compiler,
            profiles,
            pool,
        })
    }
    fn project(&self, id: &str) -> Result<Project> {
        let dir = self.root.0.join(id);
        DirBuilder::new().mode(0o700).create(&dir)?;
        let root = dir.join("source");
        let storage = dir.join("jobs");
        let output = dir.join("output");
        for path in [&root, &storage, &output] {
            DirBuilder::new().mode(0o700).create(path)?;
        }
        fs::write(root.join("short.watt"), "(module)")?;
        fs::write(root.join("long.watt"), "(module)")?;
        Project::open_reserved(
            id.into(),
            root,
            storage,
            output,
            Limits {
                files: 2,
                input_bytes: 4096,
                output_bytes: 4096,
                time: Duration::from_secs(8),
                jobs: 8,
            },
            self.compiler.clone(),
            &digest(&self.compiler)?,
        )
    }
    fn policy(&self, cpu: u32) -> Result<Policy> {
        Policy::new(
            self.pool.clone(),
            cpus(&[cpu]),
            40,
            40,
            self.profiles.clone(),
        )
    }
}
const PILOT: Grants = Grants {
    build: false,
    test: true,
    read: true,
    cancel: true,
};
fn wait_until(mut condition: impl FnMut() -> Result<bool>) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        if condition()? {
            return Ok(());
        }
        ensure!(
            Instant::now() < deadline,
            "reserved fixture deadline exceeded"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}
fn broker_status(
    b: &mut Broker,
    s: &crate::build_jobs::broker::Session,
    job: &str,
) -> Result<Status> {
    match b.dispatch(s, Request::Status { job: job.into() })? {
        Response::Status { status, .. } => Ok(status),
        _ => anyhow::bail!("unexpected status response"),
    }
}

#[test]
fn actual_short_reserved_worker_finishes_while_independent_long_worker_is_live() -> Result<()> {
    let f = Fixture::new()?;
    let long = f.project("long")?;
    let storage = long.storage.clone();
    let short = f.project("short")?;
    let mut b = Broker::new(2, 2)?;
    b.register(long)?;
    b.register(short)?;
    let a = b.authorize("long", PILOT)?;
    let c = b.authorize("short", PILOT)?;
    let policy0 = f.policy(0)?;
    let policy1 = f.policy(1)?;
    let h = b.submit_reserved(
        &a,
        Recipe::Test,
        Path::new("long.watt"),
        &policy0,
        &available(),
    )?;
    let barrier = storage.join(&h.job).join("ready");
    wait_until(|| Ok(barrier.exists()))?;
    let conflict = b
        .submit_reserved(
            &c,
            Recipe::Test,
            Path::new("short.watt"),
            &policy0,
            &available(),
        )
        .unwrap_err();
    ensure!(
        conflict.to_string().contains("host admission busy"),
        "unexpected conflict: {conflict:#}"
    );
    // Legacy dispatch cannot jump the shared admission barrier.
    assert!(b
        .dispatch(
            &c,
            Request::Submit {
                recipe: Recipe::Test,
                entry: "short.watt".into()
            }
        )
        .is_err());
    let s = b.submit_reserved(
        &c,
        Recipe::Test,
        Path::new("short.watt"),
        &policy1,
        &available(),
    )?;
    wait_until(|| Ok(broker_status(&mut b, &c, &s.job)? == Status::Succeeded))?;
    assert_eq!(broker_status(&mut b, &a, &h.job)?, Status::Running);
    assert!(f.profiles.join(&s.job).join("worker-%p.profraw").is_file());
    // Only the test's own nonblocking FIFO writer; no signal to another job.
    wait_until(|| {
        match OpenOptions::new()
            .write(true)
            .custom_flags(0x800)
            .open(&barrier)
        {
            Ok(mut file) => {
                file.write_all(b"release\n")?;
                Ok(true)
            }
            Err(e) if e.raw_os_error() == Some(6) => Ok(false), // ENXIO: reader not open yet
            Err(e) => Err(e.into()),
        }
    })?;
    wait_until(|| Ok(broker_status(&mut b, &a, &h.job)? == Status::Succeeded))?;
    assert!(f.profiles.join(&h.job).join("worker-%p.profraw").is_file());
    assert!(!storage.join(&h.job).exists());
    Ok(())
}

#[test]
fn completed_reserved_receipt_waits_for_durable_release_and_retries_same_lease() -> Result<()> {
    let f = Fixture::new()?;
    let mut p = f.project("short")?;
    let policy = f.policy(0)?;
    let job = p.submit_reserved(Recipe::Test, Path::new("short.watt"), &policy, &available())?;
    wait_until(|| {
        Ok(p.jobs[&job.job]
            .worker
            .as_ref()
            .is_some_and(|worker| worker.is_finished()))
    })?;
    let root = f.root.0.join("ledger");
    let gate = File::open(root.join("gate"))?;
    gate.lock()?;
    assert!(p.result(&job.job).is_err());
    assert!(p.reservations.contains_key(&job.job));
    assert!(p.list(&job.job).is_err());
    assert!(p.storage.join(&job.job).is_dir());
    drop(gate);
    assert_eq!(p.result(&job.job)?.status, Status::Succeeded);
    assert!(!p.reservations.contains_key(&job.job));
    assert!(!p.storage.join(&job.job).exists());
    assert_eq!(p.get(&job.job, "stdout")?, b"PASS fixture\n");
    assert!(f
        .profiles
        .join(&job.job)
        .join("worker-%p.profraw")
        .is_file());
    Ok(())
}

#[test]
fn reservation_without_reap_evidence_preserves_token_and_private_roots() -> Result<()> {
    let f = Fixture::new()?;
    let p = f.project("short")?;
    // Recovery may authenticate an active ticket only for this exact
    // enforced reservation, never a pending ticket or a retired one.
    let allowed = rustix::thread::sched_getaffinity(None)?;
    let cpu = (0..rustix::thread::CpuSet::MAX_CPU)
        .find(|&n| allowed.is_set(n))
        .context("test CPU")? as u32;
    let mut capacity = available();
    capacity.cpus = cpus(&[cpu]);
    let pool = admission::Pool::initialize_new(
        &f.root.0.join("recovery-pool"),
        admission::Budget {
            cpus: capacity.cpus.clone(),
            memory: capacity.memory,
            disk: capacity.disk,
            tasks: capacity.tasks,
            jobs: 1,
        },
    )?;
    let products = f.root.0.join("products");
    DirBuilder::new().mode(0o700).create(&products)?;
    let recovery = Policy::new(pool, capacity.cpus.clone(), 40, 40, f.profiles.clone())?
        .tasks(4)
        .enforce()?
        .retained_products(products)?;
    let work = p.storage.join("recovery");
    DirBuilder::new().mode(0o700).create(&work)?;
    // A work directory alone cannot identify a recoverable claim.
    assert!(!recovery.recovery_profiles("recovery").exists());
    assert!(recovery.recovery_claim(&p, "recovery").is_err());
    let mut active = recovery.prepare(&p, "recovery", Scratch(work), false, None)?;
    let digest = active.journal_ticket()?;
    assert!(recovery
        .confirm_build_claim(&p, "recovery", digest)
        .is_err());
    assert!(active.start(&capacity)?);
    recovery.confirm_build_claim(&p, "recovery", digest)?;
    let mut changed = digest;
    changed[0] ^= 1;
    assert!(recovery
        .confirm_build_claim(&p, "recovery", changed)
        .is_err());
    active.settle()?;
    assert!(recovery
        .confirm_build_claim(&p, "recovery", digest)
        .is_err());
    drop(active);
    drop(recovery);
    let policy = f.policy(0)?;
    let dir = p.storage.join("reserved-proof");
    DirBuilder::new().mode(0o700).create(&dir)?;
    let mut reservation =
        policy.prepare(&p, "reserved-proof", Scratch(dir.clone()), false, None)?;
    let ticket = reservation.journal_ticket()?;
    assert!(reservation.check_worker(ticket).is_err());
    let mut busy = available();
    busy.memory = 0;
    assert!(!reservation.start_recorded(&busy, || panic!("busy job cannot activate"))?);
    assert_eq!(reservation.journal_ticket()?, ticket);
    assert!(reservation.start(&available())?);
    // An active admission alone is not a handoff to a supervised worker.
    assert_eq!(
        reservation.check_worker(ticket).unwrap_err().to_string(),
        "unprotected generation lease"
    );
    assert!(reservation.journal_ticket().is_err());
    assert!(reservation.start(&available()).is_err());
    assert!(reservation.start_now(&available()).is_err());
    assert!(reservation
        .start_recorded(&available(), || panic!("cannot activate twice"))
        .is_err());
    reservation.before_spawn();
    assert!(reservation.settle().is_err());
    assert!(dir.is_dir());
    assert!(reservation.profiles.is_dir());
    // Simulate a verified spawn failure, not a process which may still exist.
    reservation.spawn_failed();
    reservation.settle()?;
    reservation.settle_now()?;
    drop(reservation);
    assert!(!dir.exists());
    Ok(())
}

#[test]
fn host_only_broker_pilot_binds_one_pool_and_requires_reviewed_compiler() -> Result<()> {
    let f = Fixture::new()?;
    let a = f.project("a")?;
    let b = f.project("b")?;
    // A direct project may use its own storage but cannot accept a
    // reserved submission without an operator-reviewed compiler binding.
    let local = Project::with_compiler(
        "direct".into(),
        b.root.clone(),
        b.storage.clone(),
        b.output.clone(),
        b.limits,
        f.compiler.clone(),
    )?;
    local.check_submission_storage(None)?;
    assert_eq!(
        local
            .check_submission_storage(Some(&f.policy(0)?))
            .unwrap_err()
            .to_string(),
        "project has no reviewed sealed compiler"
    );
    drop(local);
    let invalid = Project::open_reserved(
        "bad".into(),
        b.root.clone(),
        b.storage.clone(),
        b.output.clone(),
        b.limits,
        f.compiler.clone(),
        &"0".repeat(64),
    );
    assert!(invalid.is_err());
    // A queued job must time out before dispatch when its wait has
    // already expired, even if a fresh sample would now admit it.
    let mut queued = f.project("expired")?;
    let admission = f.policy(0)?;
    let id = queued.submit_inner(
        Recipe::Test,
        crate::build_jobs::Input::Source(Path::new("short.watt")),
        None,
        Some((&admission, crate::build_jobs::AdmissionMode::Queue(1))),
        |_| Ok(()),
    )?;
    queued.pending.as_mut().unwrap().since = Instant::now()
        .checked_sub(queued.limits.time)
        .context("fixture monotonic time")?;
    queued.advance_pending(&available())?;
    let expired = queued.result(&id.job)?;
    assert_eq!(expired.status, Status::Failed);
    assert_eq!(
        expired.error.as_deref(),
        Some("host admission wait deadline exceeded")
    );
    assert!(expired.exit_code.is_none());
    assert!(queued.reservations.is_empty());
    assert!(!queued.storage.join(&id.job).exists());
    let mut broker = Broker::new(2, 2)?;
    broker.register(a)?;
    broker.register(b)?;
    let first = broker.authorize("a", PILOT)?;
    let second = broker.authorize("b", PILOT)?;
    let policy = f.policy(0)?;
    let one = broker.submit_reserved(
        &first,
        Recipe::Test,
        Path::new("short.watt"),
        &policy,
        &available(),
    )?;
    wait_until(|| Ok(broker_status(&mut broker, &first, &one.job)? == Status::Succeeded))?;
    let another = admission::Pool::initialize_new(
        &f.root.0.join("foreign-ledger"),
        admission::Budget {
            tasks: 16,
            cpus: cpus(&[0, 1]),
            memory: 100,
            disk: 100,
            jobs: 32,
        },
    )?;
    let foreign = Policy::new(another, cpus(&[1]), 40, 40, f.profiles.clone())?;
    assert!(broker
        .submit_reserved(
            &second,
            Recipe::Test,
            Path::new("short.watt"),
            &foreign,
            &available()
        )
        .is_err());
    Ok(())
}

#[test]
fn independent_reserved_finish_without_result_read_does_not_strand_project() -> Result<()> {
    let f = Fixture::new()?;
    let mut p = f.project("quiet")?;
    let policy = f.policy(0)?;
    let submit = |p: &mut Project| {
        p.submit_reserved(Recipe::Test, Path::new("short.watt"), &policy, &available())
    };
    let first = submit(&mut p)?;
    wait_until(|| {
        Ok(p.jobs[&first.job]
            .worker
            .as_ref()
            .is_none_or(|worker| worker.is_finished()))
    })?;
    // Nobody has requested Status or Result. A finished worker must not
    // retain a host reservation just because its client is no longer polling.
    let second = submit(&mut p)?;
    assert_ne!(first.job, second.job);
    assert_eq!(p.result(&first.job)?.status, Status::Succeeded);
    assert_eq!(p.result(&second.job)?.status, Status::Succeeded);
    assert_eq!(p.get(&first.job, "stdout")?, b"PASS fixture\n");
    Ok(())
}

#[test]
fn independent_reserved_revocation_cannot_hold_another_project() -> Result<()> {
    let f = Fixture::new()?;
    let mut b = Broker::new(2, 2)?;
    b.register(f.project("first")?)?;
    b.register(f.project("next")?)?;
    let sender = b.authorize(
        "first",
        Grants {
            read: false,
            cancel: false,
            ..PILOT
        },
    )?;
    let reader = b.authorize("next", PILOT)?;
    let policy = f.policy(0)?;
    let job = b.submit_reserved(
        &sender,
        Recipe::Test,
        Path::new("short.watt"),
        &policy,
        &available(),
    )?;
    b.revoke(&sender)?;
    // The marker follows all fixture work. Allow for the final exit, pipe
    // drain and reap. No other session has access to the first project.
    wait_until(|| Ok(f.profiles.join(&job.job).join("worker-%p.profraw").exists()))?;
    let mut next = None;
    wait_until(|| {
        match b.submit_reserved(
            &reader,
            Recipe::Test,
            Path::new("short.watt"),
            &policy,
            &available(),
        ) {
            Ok(id) => {
                next = Some(id);
                Ok(true)
            }
            Err(err)
                if err
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|e| e.kind() == std::io::ErrorKind::WouldBlock) =>
            {
                Ok(false)
            }
            Err(err) => Err(err),
        }
    })?;
    let next = next.context("second project did not start")?;
    wait_until(|| Ok(broker_status(&mut b, &reader, &next.job)? == Status::Succeeded))?;
    assert!(broker_status(&mut b, &sender, &job.job).is_err());
    let owner = b.authorize("first", PILOT)?;
    assert_eq!(broker_status(&mut b, &owner, &job.job)?, Status::Succeeded);
    Ok(())
}

#[test]
fn independent_reserved_cancel_retries_publication_after_reap() -> Result<()> {
    let f = Fixture::new()?;
    let mut p = f.project("held")?;
    let policy = f.policy(0)?;
    let job = p.submit_reserved(Recipe::Test, Path::new("long.watt"), &policy, &available())?;
    let dir = p.storage.join(&job.job);
    wait_until(|| Ok(dir.join("ready").exists()))?;
    let gate = File::open(f.root.0.join("ledger/gate"))?;
    gate.lock()?;
    let error = p.cancel(&job.job).unwrap_err();
    assert!(error.is::<crate::build_jobs::Unconfirmed>());
    assert_eq!(
        error.downcast_ref::<std::io::Error>().map(|e| e.kind()),
        Some(std::io::ErrorKind::WouldBlock)
    );
    assert!(p.jobs[&job.job].worker.is_none());
    assert!(p.reservations.contains_key(&job.job));
    assert!(dir.is_dir());
    assert!(p.list(&job.job).is_err());
    assert!(p.get(&job.job, "stdout").is_err());
    drop(gate);
    assert_eq!(p.cancel(&job.job)?, Status::Cancelled);
    assert_eq!(p.result(&job.job)?.status, Status::Cancelled);
    assert!(p.list(&job.job)?.is_empty());
    assert!(p.get(&job.job, "stdout").is_err());
    assert!(!p.reservations.contains_key(&job.job));
    assert!(!dir.exists());
    Ok(())
}

#[test]
fn submit_only_client_does_not_block_legacy_admission_after_exit() -> Result<()> {
    let f = Fixture::new()?;
    let mut b = Broker::new(2, 2)?;
    b.register(f.project("quiet")?)?;
    b.register(f.project("next")?)?;
    let sender = b.authorize(
        "quiet",
        Grants {
            read: false,
            cancel: false,
            ..PILOT
        },
    )?;
    let next = b.authorize("next", PILOT)?;
    let policy = f.policy(0)?;
    let job = b.submit_reserved(
        &sender,
        Recipe::Test,
        Path::new("short.watt"),
        &policy,
        &available(),
    )?;
    let mut accepted = None;
    wait_until(|| {
        match b.dispatch(
            &next,
            Request::Submit {
                recipe: Recipe::Test,
                entry: "short.watt".into(),
            },
        ) {
            Ok(Response::Submit { identity }) => {
                accepted = Some(identity);
                Ok(true)
            }
            Err(error) if error.to_string() == "local broker worker busy" => Ok(false),
            Err(error) => Err(error),
            _ => anyhow::bail!("unexpected admission response"),
        }
    })?;
    let id = accepted.context("legacy submission did not start")?;
    wait_until(|| Ok(broker_status(&mut b, &next, &id.job)? == Status::Succeeded))?;
    assert!(broker_status(&mut b, &sender, &job.job).is_err());
    assert!(b
        .dispatch(&sender, Request::Cancel { job: job.job })
        .is_err());
    b.reap_finished()?;
    Ok(())
}

// A real reserved worker finishes while its lease cannot be released.
// Installing an artifact must also honor a completed A -> B -> A edit.
fn exercise_reserved_pull(restore: bool) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    let f = Fixture::new()?;
    let p = f.project("guarded")?;
    let storage = p.storage.clone();
    let out = p.output.clone();
    let mut b = Broker::new(1, 1)?;
    let editor = b.register_coordinated(p)?;
    let s = b.authorize_pull(&editor, PILOT)?;
    let job = b
        .submit_reserved(
            &s,
            Recipe::Test,
            Path::new("long.watt"),
            &f.policy(0)?,
            &available(),
        )?
        .job;
    let barrier = storage.join(&job).join("ready");
    wait_until(|| Ok(barrier.exists()))?;
    assert_eq!(broker_status(&mut b, &s, &job)?, Status::Running);
    if restore {
        for contents in ["(module $b)", "(module)"] {
            editor.edit(|root| {
                fs::write(root.join("long.watt"), contents)?;
                Ok(())
            })?;
        }
    }
    let pull = || Request::Pull {
        job: job.clone(),
        artifact: "stdout".into(),
        destination: "output.txt".into(),
    };
    let gate = File::open(f.root.0.join("ledger/gate"))?;
    gate.lock()?;
    wait_until(|| {
        match OpenOptions::new()
            .write(true)
            .custom_flags(0x800)
            .open(&barrier)
        {
            Ok(mut file) => {
                file.write_all(b"release\n")?;
                Ok(true)
            }
            Err(e) if e.raw_os_error() == Some(6) => Ok(false),
            Err(e) => Err(e.into()),
        }
    })?;
    wait_until(|| {
        let Err(error) = b.dispatch(&s, pull()) else {
            anyhow::bail!("early pull")
        };
        if error.to_string() == "job still running" {
            return Ok(false);
        }
        ensure!(
            error.downcast_ref::<std::io::Error>().map(|e| e.kind())
                == Some(std::io::ErrorKind::WouldBlock),
            "unexpected pull error: {error:#}"
        );
        Ok(true)
    })?;
    assert!(storage.join(&job).is_dir());
    assert!(fs::read_dir(&out)?.next().is_none());
    drop(gate);
    if restore {
        let Err(error) = b.dispatch(&s, pull()) else {
            anyhow::bail!("stale install")
        };
        assert_eq!(error.to_string(), "project edited since submission");
        assert!(fs::read_dir(&out)?.next().is_none());
    } else {
        assert!(
            matches!(b.dispatch(&s,pull())?, Response::Pull {job:id, artifact, destination}
            if id == job && artifact.length == 13 && destination == "output.txt")
        );
        let path = out.join("output.txt");
        let before = fs::symlink_metadata(&path)?;
        assert_eq!(before.nlink(), 1);
        assert!(b.dispatch(&s, pull()).is_err());
        assert_eq!(before.ino(), fs::symlink_metadata(&path)?.ino());
        assert_eq!(fs::read(path)?, b"PASS fixture\n");
        assert_eq!(fs::read_dir(&out)?.count(), 1);
    }
    assert!(
        matches!(b.dispatch(&s,Request::Get {job:job.clone(),artifact:"stdout".into(),offset:0,length:4})?,Response::Get{bytes,..} if bytes==b"PASS")
    );
    assert!(!storage.join(&job).exists());
    Ok(())
}

#[test]
fn independent_reserved_pull_retries_after_durable_release() -> Result<()> {
    exercise_reserved_pull(false)
}

#[test]
fn independent_reserved_pull_refuses_reverted_edit_but_get_still_reads() -> Result<()> {
    exercise_reserved_pull(true)
}

// A CLI submits a typed request. A separate MCP session can read it, but
// only an explicit installation grant permits writing into the output root.
#[test]
fn build_frontends_share_a_reserved_job_and_keep_installation_authority_separate() -> Result<()> {
    use crate::build_jobs::{broker::Session, frontend};
    use serde_json::{json, Value};
    use std::io::Cursor;
    fn words(parts: &[&str]) -> Result<Request> {
        frontend::command(&parts.iter().map(|s| s.to_string()).collect::<Vec<_>>())?
            .context("missing typed command")
    }
    fn exchange(
        broker: &mut Broker,
        session: &Session,
        job: &str,
        destination: &str,
    ) -> Result<Vec<Value>> {
        let mut lines = String::new();
        for msg in [
            json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}),
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"build_artifact_list","arguments":{"job":job}}}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"build_artifact_get","arguments":{"job":job,"artifact":"stdout","offset":5,"length":8}}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"build_artifact_pull","arguments":{"job":job,"artifact":"stdout","destination":destination},"_meta":{"install":true}}}),
        ] {
            lines.push_str(&msg.to_string());
            lines.push('\n');
        }
        let mut output = Vec::new();
        frontend::stdio(Cursor::new(lines), &mut output, 4096, |request| {
            Ok(serde_json::to_value(broker.dispatch(session, request)?)?)
        })?;
        let replies: Vec<Value> = serde_json::Deserializer::from_slice(&output)
            .into_iter()
            .collect::<serde_json::Result<_>>()?;
        assert_eq!(replies.len(), 4);
        for (i, reply) in replies.iter().enumerate() {
            assert_eq!(reply["id"], i);
            assert!(reply.get("error").is_none());
        }
        Ok(replies)
    }
    let f = Fixture::new()?;
    let p = f.project("shared")?;
    let out = p.output.clone();
    let mut b = Broker::new(1, 3)?;
    let editor = b.register_coordinated(p)?;
    let submitter = b.authorize("shared", PILOT)?;
    let read = Grants {
        test: false,
        cancel: false,
        ..PILOT
    };
    let reader = b.authorize("shared", read)?;
    let installer = b.authorize_pull(&editor, read)?;
    let source = "my app/main.watt";
    editor.edit(|root| {
        fs::create_dir(root.join("my app"))?;
        fs::write(root.join(source), "(module)")?;
        Ok(())
    })?;
    let Request::Submit { recipe, entry } =
        words(&["submit", "--source", source, "--recipe", "test"])?
    else {
        anyhow::bail!("expected a submission")
    };
    assert_eq!(entry, source);
    let id = b.submit_reserved(
        &submitter,
        recipe,
        Path::new(&entry),
        &f.policy(0)?,
        &available(),
    )?;
    let job = &id.job;
    wait_until(|| Ok(broker_status(&mut b, &submitter, job)? == Status::Succeeded))?;
    let list =
        serde_json::to_value(b.dispatch(&submitter, words(&["artifact", "list", "--job", job])?)?)?;
    let get = serde_json::to_value(b.dispatch(
        &submitter,
        words(&[
            "artifact",
            "get",
            "--job",
            job,
            "--artifact",
            "stdout",
            "--offset",
            "5",
            "--length",
            "8",
        ])?,
    )?)?;
    assert_eq!(get["bytes"], json!(b"fixture\n"));
    let name = "saved result.txt";
    assert!(fs::read_dir(&out)?.next().is_none());
    let refused = exchange(&mut b, &reader, job, name)?;
    assert_eq!(refused[1]["result"]["structuredContent"], list);
    assert_eq!(refused[2]["result"]["structuredContent"], get);
    assert_eq!(refused[3]["result"]["isError"], true);
    assert!(fs::read_dir(&out)?.next().is_none());
    b.revoke(&submitter)?;
    let saved = exchange(&mut b, &installer, job, name)?;
    assert_eq!(saved[1]["result"]["structuredContent"], list);
    assert_eq!(saved[2]["result"]["structuredContent"], get);
    let receipt = &saved[3]["result"]["structuredContent"];
    assert_eq!(receipt["job"], id.job);
    assert_eq!(receipt["destination"], name);
    assert_eq!(receipt["artifact"], get["artifact"]);
    assert_eq!(fs::read(out.join(name))?, b"PASS fixture\n");
    let retry = words(&[
        "artifact",
        "pull",
        "--job",
        job,
        "--artifact",
        "stdout",
        "--destination",
        name,
    ])?;
    assert!(b.dispatch(&installer, retry).is_err());
    assert_eq!(fs::read_dir(&out)?.count(), 1);
    assert_eq!(fs::read(out.join(name))?, b"PASS fixture\n");
    Ok(())
}

#[test]
fn socket_cancel_preserves_uncertainty_until_an_owner_tick_retires_the_lease() -> Result<()> {
    use crate::build_jobs::{
        local::{Connection, Endpoint, Settings},
        Unconfirmed,
    };
    use std::io::{Error, ErrorKind};
    let f = Fixture::new()?;
    let policy = f.policy(0)?;
    let mut broker = Broker::new(1, 2)?;
    let project = f.project("held")?;
    let storage = project.storage.clone();
    broker.register(project)?;
    let session = broker.authorize("held", PILOT)?;
    let reader = broker.authorize(
        "held",
        Grants {
            cancel: false,
            ..PILOT
        },
    )?;
    let settings = Settings {
        message_bytes: 4096,
        clients: 1,
        timeout: Duration::from_secs(3),
    };
    let socket = f.root.0.join("owner.sock");
    let mut host = Endpoint::bind(&socket, settings)?;
    let mut foreign = Endpoint::bind(&f.root.0.join("foreign.sock"), settings)?;
    let mut other = Broker::new(1, 1)?;
    other.register(f.project("other")?)?;
    let first = other.authorize("other", PILOT)?;
    let no_submit = || -> Result<admission::Available> { panic!("unexpected submission") };
    foreign.tick(&mut other, &first, &policy, no_submit)?;
    host.tick(&mut broker, &session, &policy, no_submit)?;
    let id = broker
        .submit_reserved(
            &session,
            Recipe::Test,
            Path::new("long.watt"),
            &policy,
            &available(),
        )?
        .job;
    let scratch = storage.join(&id);
    wait_until(|| Ok(scratch.join("ready").exists()))?;
    assert_eq!(broker_status(&mut broker, &session, &id)?, Status::Running);

    // Cancel a real FIFO-blocked child while the ledger cannot commit.
    let gate = File::open(f.root.0.join("ledger/gate"))?;
    gate.lock()?;
    let conn = Connection::open(&socket, settings)?;
    let job = id.clone();
    let client = std::thread::spawn(move || {
        let missing = conn
            .send(Request::Cancel {
                job: "missing".into(),
            })
            .unwrap_err();
        assert_eq!(missing.to_string(), "build operation declined");
        conn.send(Request::Cancel { job }).unwrap_err()
    });
    let busy = |e: &anyhow::Error| {
        assert_eq!(
            e.downcast_ref::<Error>().map(Error::kind),
            Some(ErrorKind::WouldBlock)
        );
    };
    wait_until(|| {
        if let Err(error) = host.tick(&mut broker, &session, &policy, no_submit) {
            busy(&error);
        }
        Ok(client.is_finished())
    })?;
    let error = client.join().expect("cancel client panicked");
    assert!(error.is::<Unconfirmed>());
    assert_eq!(error.to_string(), Unconfirmed::Cancel.to_string());
    assert!(error.downcast_ref::<Error>().is_none());

    // The early cancellation reply no longer joins the live worker.
    // Wait for the actual reap evidence (a busy *release* transaction)
    // before checking the revoked session's maintenance retry.
    wait_until(
        || match host.tick(&mut broker, &session, &policy, no_submit) {
            Ok(()) => Ok(false),
            Err(error) => {
                busy(&error);
                Ok(true)
            }
        },
    )?;
    broker.revoke(&session)?;
    busy(
        &host
            .tick(&mut broker, &session, &policy, no_submit)
            .unwrap_err(),
    );
    assert!(scratch.is_dir());
    drop(gate);

    // The other listener has the same numeric session ID but a different
    // broker. Neither it nor a substitute session may settle this lease.
    assert!(foreign
        .tick(&mut broker, &session, &policy, no_submit)
        .is_err());
    assert!(host.tick(&mut broker, &reader, &policy, no_submit).is_err());
    assert!(scratch.is_dir());
    let denied = host
        .tick(&mut broker, &session, &policy, no_submit)
        .unwrap_err();
    assert_eq!(denied.to_string(), "session denied");
    assert!(!scratch.exists());
    assert_eq!(broker_status(&mut broker, &reader, &id)?, Status::Cancelled);
    Ok(())
}

#[test]
fn reserved_cancel_acknowledges_uncertainty_without_joining_a_live_worker() -> Result<()> {
    use crate::build_jobs::Unconfirmed;
    let f = Fixture::new()?;
    let mut b = Broker::new(2, 2)?;
    let blocked = f.project("blocked")?;
    let storage = blocked.storage.clone();
    b.register(blocked)?;
    b.register(f.project("light")?)?;
    let held = b.authorize("blocked", PILOT)?;
    let light = b.authorize("light", PILOT)?;
    let policy = f.policy(0)?;
    // Real fixture held at its FIFO; no process can be reaped before the
    // worker receives the cancellation. Cancel is never a terminal verdict
    // until the owner's maintenance confirms the actual release.
    let id = b
        .submit_reserved(
            &held,
            Recipe::Test,
            Path::new("long.watt"),
            &policy,
            &available(),
        )?
        .job;
    wait_until(|| Ok(storage.join(&id).join("ready").exists()))?;
    assert_eq!(broker_status(&mut b, &held, &id)?, Status::Running);
    let Err(error) = b.dispatch(&held, Request::Cancel { job: id.clone() }) else {
        panic!("live cancellation returned a terminal receipt");
    };
    assert!(error.is::<Unconfirmed>());
    let next = b
        .submit_reserved(
            &light,
            Recipe::Test,
            Path::new("short.watt"),
            &f.policy(1)?,
            &available(),
        )?
        .job;
    wait_until(|| Ok(broker_status(&mut b, &light, &next)? == Status::Succeeded))?;
    wait_until(|| Ok(broker_status(&mut b, &held, &id)? == Status::Cancelled))?;
    Ok(())
}

#[test]
fn worker_diagnostic_only_uses_the_pinned_profile_directory_and_disk_grant() -> Result<()> {
    let fixture = Fixture::new()?;
    let profiles = &fixture.profiles;
    let work = fixture.root.0.join("audit-input");
    DirBuilder::new().mode(0o700).create(&work)?;
    let mut placement = Placement {
        cpus: cpus(&[0]),
        audit_dir: admission::pin_path(profiles)?,
        limit: crate::build_jobs::execute::Resources {
            memory: 1 << 20,
            tasks: 4,
            disk: 1,
            service_unit: None,
        },
    };
    let record = br#"{"event":"worker_failure"}"#;
    let audit = |p: &Placement| crate::build_jobs::execute::audit(p, &work, profiles, record);
    let path = profiles.join("worker-error.json");
    let denied = audit(&placement).unwrap_err();
    assert!(denied.to_string().contains("failed at work_walk"));
    assert!(denied
        .root_cause()
        .to_string()
        .contains("allocated disk exceeds"));
    assert!(!path.try_exists()?);
    placement.limit.disk = 1 << 20;
    // Both delays are detected during the final check. Only the
    // monotonic boundaries distinguish sync from the last disk walk.
    for slow in ["sync", "final_allocation"] {
        let delayed = crate::build_jobs::execute::audit_with_clock(
            &placement,
            &work,
            profiles,
            record,
            Some(slow),
        )
        .unwrap_err();
        assert_eq!(delayed.root_cause().to_string(), "WATT job timed out");
        let report = delayed.to_string();
        assert!(report.contains(&format!(
            "failed at final_allocation (budget_ms=250, deadline_crossed={slow},"
        )));
        let mut fields = report.as_str();
        for phase in [
            "prepare",
            "work_walk",
            "profiles_walk",
            "open",
            "write",
            "sync",
            "final_allocation",
        ] {
            let marker = format!("(\"{phase}\", ");
            let (_, value) = fields.split_once(&marker).expect("missing audit phase");
            let (ns, rest) = value.split_once(')').expect("missing phase duration");
            let elapsed = ns.parse::<u128>().expect("nanoseconds");
            if phase == slow {
                assert!(elapsed >= 250_000_000);
            }
            fields = rest;
        }
        assert!(!path.try_exists()?);
    }
    audit(&placement)?;
    assert_eq!(fs::read(&path)?, record);
    assert_eq!(fs::metadata(&path)?.mode() & 0o777, 0o600);
    let conflict = audit(&placement).unwrap_err();
    assert!(conflict.to_string().contains("failed at open"));
    assert_eq!(
        conflict.downcast_ref::<std::io::Error>().unwrap().kind(),
        std::io::ErrorKind::AlreadyExists
    );
    fs::rename(profiles, fixture.root.0.join("saved-audit"))?;
    DirBuilder::new().mode(0o700).create(profiles)?;
    assert_eq!(
        audit(&placement).unwrap_err().to_string(),
        "job audit directory changed"
    );
    assert!(!path.try_exists()?);
    Ok(())
}

#[test]
fn capped_service_volume_uses_total_nonzero_blocks_without_overflow() -> Result<()> {
    assert_eq!(volume_total(25, 4096, 25 * 4096)?, 25 * 4096);
    assert!(volume_total(25, 4096, 25 * 4096 - 1).is_err());
    assert!(volume_total(0, 4096, u64::MAX).is_err());
    assert!(volume_total(4096, 0, u64::MAX).is_err());
    assert!(volume_total(u64::MAX, 4096, u64::MAX).is_err());
    Ok(())
}

#[test]
fn actual_service_capacity_must_fit_the_worker_even_with_larger_declared_ceilings() -> Result<()> {
    let minimum = ServiceMinimum {
        memory: 41,
        tasks: 10,
        disk: 40,
    };
    minimum.check(41, 10, 40)?;
    assert!(minimum.check(40, 10, 40).is_err());
    assert!(minimum.check(41, 8, 40).is_err());
    assert!(minimum.check(41, 9, 40).is_err());
    assert!(minimum.check(41, 10, 39).is_err());
    Ok(())
}

#[test]
fn supervised_cleanup_removes_only_the_original_empty_profile_root() -> Result<()> {
    let fixture = Fixture::new()?;
    let profiles = &fixture.profiles;
    let pinned = admission::pin_path(profiles)?;
    let saved = fixture.root.0.join("original-profiles");
    fs::rename(profiles, &saved)?;
    DirBuilder::new().mode(0o700).create(profiles)?;
    assert!(remove_empty_profiles(profiles, &pinned).is_err());
    fs::remove_dir(profiles)?;
    fs::rename(&saved, profiles)?;
    let unexpected = profiles.join("unexpected.profraw");
    fs::write(&unexpected, b"preserve")?;
    assert!(remove_empty_profiles(profiles, &pinned).is_err());
    assert_eq!(fs::read(&unexpected)?, b"preserve");
    fs::remove_file(unexpected)?;
    remove_empty_profiles(profiles, &pinned)?;
    assert!(!profiles.try_exists()?);
    Ok(())
}

#[test]
fn cooperative_volume_charges_all_reservations_and_floor_on_real_mount() -> Result<()> {
    let grant = StorageGrant::TrustedCooperative {
        free_floor: 8,
        aggregate: 32,
    };
    assert_eq!(grant.observe(20, 10, 4)?, 32);
    for (blocks, free, fragment) in [
        (20, 9, 4),
        (20, 21, 4),
        (20, 10, 0),
        (u64::MAX, u64::MAX, 2),
    ] {
        assert!(grant.observe(blocks, free, fragment).is_err());
    }
    // A grant cannot turn a large shared filesystem into a capped one.
    assert!(StorageGrant::Quota(32).observe(20, 10, 4).is_err());
    let fixture = Fixture::new()?;
    let work = pin_path(&fixture.root.0)?;
    let profiles = pin_path(&fixture.profiles)?;
    let (mount, capacity) = ServiceUnit::volume(&work, &profiles, grant)?;
    assert_eq!(mount, fd_mount_id(&work)?);
    assert_eq!(capacity, 32);
    assert!(ServiceUnit::volume(&work, &profiles, StorageGrant::Quota(1)).is_err());
    assert!(ServiceUnit::volume_identity(&work, &profiles, StorageGrant::Quota(1)).is_err());

    // Recovery can still authenticate the original mount even when the
    // requested free space is unavailable for another dispatch.
    let full = StorageGrant::TrustedCooperative {
        free_floor: u64::MAX - 32,
        aggregate: 32,
    };
    assert!(ServiceUnit::volume(&work, &profiles, full).is_err());
    assert_eq!(
        ServiceUnit::volume_identity(&work, &profiles, full)?,
        (mount, 32)
    );
    Ok(())
}

#[test]
fn uncertain_reservation_writes_preserve_the_exact_ticket_and_private_roots() -> Result<()> {
    use crate::build_jobs::{AdmissionMode, Input};

    for activate in [false, true] {
        let f = Fixture::new()?;
        let mut p = f.project("uncertain")?;
        let policy = f.policy(0)?;
        let mut name = String::new();
        // Fail directory sync after the ledger rename, either on submission
        // or on activation. No child is ever launched in either case.
        f.pool.inject_sync_failure(!activate);
        let queued = p.submit_inner(
            Recipe::Test,
            Input::Source(Path::new("short.watt")),
            None,
            Some((&policy, AdmissionMode::Queue(1))),
            |identity| {
                name.clone_from(&identity.job);
                Ok(())
            },
        );
        let error = if activate {
            assert_eq!(queued?.job, name);
            f.pool.inject_sync_failure(true);
            let error = p.advance_pending(&available()).unwrap_err();
            let job = &p.jobs[&name];
            assert_eq!(job.receipt.status, Status::Failed);
            assert_eq!(
                job.receipt.error.as_deref(),
                Some("host admission outcome uncertain")
            );
            assert!(job.worker.is_none());
            assert!(p.result(&name).is_err());
            error
        } else {
            assert!(p.jobs.is_empty());
            queued.unwrap_err()
        };
        assert!(admission::may_be_published(
            error.downcast_ref::<std::io::Error>().unwrap()
        ));
        assert!(p.pending.is_none());
        f.pool.inject_sync_failure(false);
        let path = f.root.0.join("ledger/ledger");
        let before = fs::read_to_string(&path)?;
        assert_eq!(before.lines().count(), 2);
        let row = before.lines().nth(1).unwrap();
        assert!(row.starts_with(if activate { "1\t1\t" } else { "1\t0\t" }));
        let scratch = p.storage.join(&name);
        drop(p);
        assert!(scratch.is_dir() && f.profiles.join(&name).is_dir());
        assert!(!scratch.join("input").exists());
        assert_eq!(fs::read_to_string(path)?, before);
    }
    Ok(())
}

#[test]
fn invalid_launch_deadline_retires_an_admitted_job_without_starting_it() -> Result<()> {
    use crate::build_jobs::{AdmissionMode, Input};
    let f = Fixture::new()?;
    let mut p = f.project("deadline")?;
    let policy = f.policy(0)?;
    p.limits.time = Duration::MAX;
    let id = p.submit_inner(
        Recipe::Test,
        Input::Source(Path::new("short.watt")),
        None,
        Some((&policy, AdmissionMode::Queue(1))),
        |_| Ok(()),
    )?;
    let error = p.advance_pending(&available()).unwrap_err();
    assert_eq!(error.to_string(), "invalid job deadline");
    assert!(p.pending.is_none() && p.jobs[&id.job].worker.is_none());
    let receipt = p.result(&id.job)?;
    assert_eq!(receipt.status, Status::Failed);
    assert_eq!(
        receipt.error.as_deref(),
        Some("could not launch admitted job")
    );
    assert!(receipt.exit_code.is_none());
    assert!(p.list(&id.job)?.is_empty());
    assert!(p.reservations.is_empty());
    assert!(!p.storage.join(&id.job).exists());
    assert!(!f.profiles.join(&id.job).exists());
    assert_eq!(
        fs::read_to_string(f.root.0.join("ledger/ledger"))?
            .lines()
            .count(),
        1
    );
    Ok(())
}

#[test]
fn journal_binding_tracks_both_sealed_saved_modules() -> Result<()> {
    use crate::build_jobs::snapshot::{SavedPair, SUITE, TARGET};

    let f = Fixture::new()?;
    let policy = f.policy(0)?;
    let mut p = f.project("saved")?;
    let base = policy.journal_binding(&p)?;
    let seal = |path: &Path, name: &str, value: u8| -> Result<()> {
        let bytes = wat::parse_str(format!(
            r#"(module (func (export "{name}") (result i32) i32.const {value}))"#
        ))?;
        let temp = path.with_extension("tmp");
        fs::write(&temp, bytes)?;
        fs::set_permissions(&temp, fs::Permissions::from_mode(0o400))?;
        fs::rename(temp, path)?;
        Ok(())
    };
    let suite = p.root.join(SUITE);
    let target = p.root.join(TARGET);
    let open = |project: &mut Project| -> Result<_> {
        let pins = [digest(&suite)?, digest(&target)?];
        project.saved = Some(Arc::new(SavedPair::open(
            &project.root,
            pins,
            project.limits.input_bytes,
        )?));
        policy.journal_binding(project)
    };
    seal(&suite, "test_one", 1)?;
    seal(&target, "value", 42)?;
    let original = open(&mut p)?;
    assert_ne!(base, original);
    assert_eq!(open(&mut p)?, original);
    seal(&target, "value", 43)?;
    assert_ne!(open(&mut p)?, original);
    seal(&target, "value", 42)?;
    assert_eq!(open(&mut p)?, original);
    seal(&suite, "test_two", 1)?;
    assert_ne!(open(&mut p)?, original);

    // Making a sealed target writable must prevent a
    // reservation before any publication, even if its digest is unchanged.
    let ledger = f.root.0.join("ledger/ledger");
    let work = p.storage.join("saved-job");
    let prepare = || -> Result<_> {
        DirBuilder::new().mode(0o700).create(&work)?;
        policy.prepare(&p, "saved-job", Scratch(work.clone()), true, None)
    };
    prepare()?.settle()?;
    let before = fs::read(&ledger)?;
    fs::set_permissions(&target, fs::Permissions::from_mode(0o600))?;
    assert_eq!(
        prepare().err().unwrap().to_string(),
        "expected read-only sealed artifact"
    );
    assert_eq!(fs::read(ledger)?, before);
    assert!(!work.try_exists()?);
    assert!(!f.profiles.join("saved-job").try_exists()?);
    Ok(())
}

#[test]
fn saved_recovery_requires_the_original_ordered_pair_through_settlement() -> Result<()> {
    use crate::build_jobs::snapshot::{SavedPair, SUITE, TARGET};

    let f = Fixture::new()?;
    let mut p = f.project("saved")?;
    let suite = p.root.join(SUITE);
    let target = p.root.join(TARGET);
    for (path, code) in [(&suite, "(module)"), (&target, "(module (func))")] {
        fs::write(path, wat::parse_str(code)?)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o400))?;
    }
    let pins = [digest(&suite)?, digest(&target)?];
    p.saved = Some(Arc::new(SavedPair::open(
        &p.root,
        pins.clone(),
        p.limits.input_bytes,
    )?));
    let allowed = rustix::thread::sched_getaffinity(None)?;
    let cpu = (0..rustix::thread::CpuSet::MAX_CPU)
        .find(|&n| allowed.is_set(n))
        .context("test CPU")? as u32;
    let mut capacity = available();
    capacity.cpus = cpus(&[cpu]);
    let ledger = f.root.0.join("saved-pool");
    let pool = admission::Pool::initialize_new(
        &ledger,
        admission::Budget {
            cpus: capacity.cpus.clone(),
            memory: capacity.memory,
            disk: capacity.disk,
            tasks: capacity.tasks,
            jobs: 1,
        },
    )?;
    let store = f.root.0.join("products");
    DirBuilder::new().mode(0o700).create(&store)?;
    let policy = Policy::new(
        pool.clone(),
        capacity.cpus.clone(),
        40,
        40,
        f.profiles.clone(),
    )?
    .tasks(4)
    .enforce()?
    .retained_products(store.clone())?;
    let owner = policy.journal_binding(&p)?;
    pool.bind_store(&store, owner, 0)?;
    let retention = || admission::Retention {
        root: &store,
        owner,
        previous: 0,
        additional: 0,
    };
    let work = p.storage.join("saved-job");
    let profiles = policy.recovery_profiles("saved-job");
    let prepare = |project: &Project| -> Result<_> {
        DirBuilder::new().mode(0o700).create(&work)?;
        policy.prepare(project, "saved-job", Scratch(work.clone()), true, None)
    };
    // Read-only alone is not enough for a supervised pair.
    let before = fs::read(ledger.join("ledger"))?;
    for module in [&suite, &target] {
        fs::set_permissions(module, fs::Permissions::from_mode(0o500))?;
        assert_eq!(
            prepare(&p).err().unwrap().to_string(),
            "expected private, single-link sealed input"
        );
        assert_eq!(fs::read(ledger.join("ledger"))?, before);
        assert!(!work.try_exists()? && !profiles.try_exists()?);
        fs::set_permissions(module, fs::Permissions::from_mode(0o400))?;
    }
    // Reopen after chmod instead of depending on filesystem time granularity.
    p.saved = Some(Arc::new(SavedPair::open(
        &p.root,
        pins.clone(),
        p.limits.input_bytes,
    )?));
    let mut reservation = prepare(&p)?;
    let ticket = reservation.journal_ticket()?;
    assert!(reservation.start(&capacity)?);
    let claim = policy.recovery_claim(&p, "saved-job")?;
    let make = |inputs: &[(&Path, &str)]| {
        admission::Claim::isolated(capacity.cpus.clone(), 40, 40, inputs, &work, &profiles)?
            .with_tasks(4)
    };
    let compiler = (p.compiler.as_path(), p.pin.as_str());
    let first = (suite.as_path(), pins[0].as_str());
    let second = (target.as_path(), pins[1].as_str());
    assert_eq!(claim, make(&[compiler, first, second])?);
    pool.confirm_active(ticket, &claim)?;
    assert!(pool.confirm_active(ticket, &make(&[compiler])?).is_err());
    let before = fs::read(ledger.join("ledger"))?;
    for module in [&suite, &target] {
        let original = module.with_extension("original");
        fs::rename(module, &original)?;
        fs::copy(&original, module)?;
        assert!(policy.confirm_build_claim(&p, "saved-job", ticket).is_err());
        fs::rename(original, module)?;

        // Change only a permission bit after the hashes are verified.
        // The active lease and both private directories must survive.
        let error = pool
            .settle_loss(ticket, &claim, retention(), |verify| {
                verify()?;
                fs::set_permissions(module, fs::Permissions::from_mode(0o500))?;
                verify()?;
                Err(std::io::Error::other("accepted changed module"))
            })
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "recovery module changed during verification"
        );
        fs::set_permissions(module, fs::Permissions::from_mode(0o400))?;
        assert_eq!(fs::read(ledger.join("ledger"))?, before);
        pool.confirm_active(ticket, &claim)?;
    }
    reservation.settle()?;
    // Even a matching active ledger entry cannot authorize a different
    // read set. The other target has the same basename and identical bytes.
    DirBuilder::new().mode(0o700).create(&profiles)?;
    let outside = f.root.0.join(TARGET);
    fs::copy(&target, &outside)?;
    let other_target = (outside.as_path(), pins[1].as_str());
    for (inputs, reason) in [
        (
            vec![compiler, second, first],
            "expected one recovered build compiler",
        ),
        (
            vec![compiler, first, other_target],
            "expected one recovered build compiler",
        ),
        (
            vec![compiler, first, second, other_target],
            "expected one recovered build compiler",
        ),
        (
            vec![compiler, first, (target.as_path(), pins[0].as_str())],
            "different recovery module",
        ),
    ] {
        let other = make(&inputs)?;
        let token = pool.submit(other.clone())?;
        let mut lease = pool
            .try_start(token, &capacity)?
            .context("missing active job")?;
        let before = fs::read(ledger.join("ledger"))?;
        let error = pool
            .settle_loss(token.journal_digest(), &other, retention(), |_| {
                Err(std::io::Error::other("accepted mismatched claim"))
            })
            .unwrap_err();
        assert_eq!(error.to_string(), reason);
        assert_eq!(fs::read(ledger.join("ledger"))?, before);
        pool.confirm_active(token.journal_digest(), &other)?;
        lease.release()?;
    }
    Ok(())
}

#[test]
fn queued_rust_job_cannot_claim_profiles_before_the_worker_runs() -> Result<()> {
    use crate::build_jobs::{
        compiler_features as feature, profile_manifest::Completion, AdmissionMode, Input,
    };

    let f = Fixture::new()?;
    let mut p = f.project("rust-project")?;
    let source = b"unit: one, two";
    let manifest = p.root.join("compiler.snapshot");
    let executable = f.root.0.join("unit");
    // This fixture only exercises registration and queue ownership. It is
    // never dispatched, so neither expected profile should exist.
    fs::copy(&f.compiler, &executable)?;
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o500))?;
    let build: [u8; 32] = Sha256::digest(fs::read(&executable)?).into();
    let candidate = feature::Identity {
        snapshot: Sha256::digest(source).into(),
        build,
        toolchain: Sha256::digest(fs::read(&p.compiler)?).into(),
        adapter: feature::rust_llvm_adapter_id(),
    };
    let id = feature::ProfileId {
        name: "unit".into(),
        version: 1,
    };
    let cases = ["one", "two"].map(|name| feature::Case {
        phase: feature::Phase::Rust,
        target: "unit".into(),
        name: name.into(),
    });
    let profile = feature::Profile {
        id: id.clone(),
        cases: cases.to_vec(),
        artifacts: ["profile-manifest", "stdout"]
            .map(|name| feature::ArtifactId {
                phase: feature::Phase::Rust,
                kind: feature::ArtifactKind::Report,
                name: name.into(),
            })
            .into(),
    };
    let registry =
        Arc::new(feature::Registry::new(p.id.clone(), candidate, vec![profile]).unwrap());
    let artifact = feature::RustArtifact {
        target: "unit".into(),
        sha256: build,
        inventory: cases.iter().map(|case| case.name.clone()).collect(),
    };
    let register = || {
        feature::RustTarget::register(&p, registry.clone(), artifact.clone(), executable.clone())
    };
    fs::write(&manifest, b"unit: one")?;
    fs::set_permissions(&manifest, fs::Permissions::from_mode(0o400))?;
    assert_eq!(
        register().err().unwrap().to_string(),
        "compiler input digest mismatch"
    );
    fs::remove_file(&manifest)?;
    fs::write(&manifest, source)?;
    fs::set_permissions(&manifest, fs::Permissions::from_mode(0o400))?;
    let target = Arc::new(register()?);
    let allowed = rustix::thread::sched_getaffinity(None)?;
    let cpu = (0..rustix::thread::CpuSet::MAX_CPU)
        .find(|&n| allowed.is_set(n))
        .context("test CPU")? as u32;
    let budget = admission::Budget {
        cpus: cpus(&[cpu]),
        memory: 1 << 20,
        disk: 1 << 20,
        tasks: 5,
        jobs: 1,
    };
    // A registered compiler target is valid in a queued local reservation,
    // but the supervised gate accepts only its sealed service recipes.
    {
        use crate::build_jobs::journal;
        let mut blocked = Project::open_reserved(
            p.id.clone(),
            p.root.clone(),
            p.storage.clone(),
            p.output.clone(),
            p.limits,
            f.compiler.clone(),
            &digest(&f.compiler)?,
        )?;
        let ledger = f.root.0.join("denied-pool");
        let products = f.root.0.join("denied-products");
        let history = f.root.0.join("denied-journal");
        for dir in [&products, &history] {
            DirBuilder::new().mode(0o700).create(dir)?;
        }
        let denied = Policy::new(
            admission::Pool::initialize_new(&ledger, budget.clone())?,
            cpus(&[cpu]),
            1 << 20,
            1 << 20,
            f.profiles.clone(),
        )?
        .tasks(5)
        .enforce()?
        .retained_products(products)?;
        let store = journal::Journal::initialize(
            &history,
            denied.journal_binding(&blocked)?,
            journal::Budget {
                bytes: 16384,
                jobs: 8,
            },
        )?;
        blocked.attach_durable_queue(&denied, store)?;
        let before = fs::read(ledger.join("ledger"))?;
        let records = fs::read(history.join("journal"))?;
        let error = blocked
            .submit_inner(
                Recipe::Test,
                Input::Rust(target.clone(), &id),
                None,
                Some((&denied, AdmissionMode::Queue(1))),
                crate::build_jobs::tests::check_submission_reply,
            )
            .err()
            .context("unexpected supervised compiler admission")?;
        assert_eq!(error.to_string(), "compiler tests require queued admission");
        assert!(blocked.jobs.is_empty() && blocked.reservations.is_empty());
        assert_eq!(fs::read(ledger.join("ledger"))?, before);
        assert_eq!(fs::read(history.join("journal"))?, records);
    }
    let pool = admission::Pool::initialize_new(&f.root.0.join("rust-pool"), budget)?;
    let policy = Policy::new(pool, cpus(&[cpu]), 1 << 20, 1 << 20, f.profiles.clone())?
        .tasks(5)
        .enforce()?;
    let identity = p.submit_inner(
        Recipe::Test,
        Input::Rust(target, &id),
        None,
        Some((&policy, AdmissionMode::Queue(1))),
        crate::build_jobs::tests::check_submission_reply,
    )?;
    let reservation = &p.reservations[&identity.job];
    let bound = p.pending.as_ref().unwrap().rust.as_ref().unwrap();
    let placement = reservation.resources.as_ref().unwrap();
    let mut plan = bound
        .profiles(&identity, &reservation.profiles, placement)?
        .unwrap();
    let error = plan
        .listed(Completion::Unconfirmed, &|| Ok(()))
        .unwrap_err();
    assert_eq!(error.to_string(), "missing coverage output slot");
    let error = plan
        .finish(Completion::Unconfirmed, &[], &|| Ok(()))
        .err()
        .unwrap();
    assert_eq!(error.to_string(), "missing coverage output slot");
    assert_eq!(fs::read_dir(&reservation.profiles)?.count(), 0);
    assert_eq!(p.cancel(&identity.job)?, Status::Cancelled);
    assert!(p.reservations.is_empty());
    assert!(!f.profiles.join(identity.job).try_exists()?);
    Ok(())
}

#[test]
fn refused_thread_start_retires_the_unlaunched_lease() -> Result<()> {
    use std::io::ErrorKind;
    let f = Fixture::new()?;
    let mut p = f.project("spawn")?;
    // An unreserved failure must propagate the original error without
    // synthesizing a lease or touching any other worker.
    let unreserved = p
        .record_spawn("unreserved", Err(ErrorKind::PermissionDenied.into()))
        .err()
        .context("unexpected worker")?;
    assert_eq!(
        unreserved.downcast_ref::<std::io::Error>().unwrap().kind(),
        ErrorKind::PermissionDenied
    );
    assert!(p.reservations.is_empty());
    // If the ledger sync fails after a refused spawn, keep the exact
    // reservation until its owner can confirm retirement.
    let uncertain = "failed-retirement";
    let path = p.storage.join(uncertain);
    DirBuilder::new().mode(0o700).create(&path)?;
    let policy = f.policy(0)?;
    let mut held = policy.prepare(&p, uncertain, Scratch(path.clone()), false, None)?;
    assert!(held.start(&available())?);
    held.before_spawn();
    p.reservations.insert(uncertain.into(), held);
    f.pool.inject_sync_failure(true);
    let error = p
        .record_spawn(uncertain, Err(ErrorKind::WouldBlock.into()))
        .err()
        .context("unexpected worker")?;
    f.pool.inject_sync_failure(false);
    assert_eq!(
        error.to_string(),
        "retain unsettled host admission after spawn failure"
    );
    assert!(p.reservations.contains_key(uncertain) && path.is_dir());
    p.settle_reservation(uncertain)?;
    assert!(p.reservations.is_empty() && !path.try_exists()?);

    let name = "never-started";
    let work = p.storage.join(name);
    DirBuilder::new().mode(0o700).create(&work)?;
    let mut reservation = f
        .policy(0)?
        .prepare(&p, name, Scratch(work.clone()), false, None)?;
    assert!(reservation.start(&available())?);
    reservation.before_spawn();
    p.reservations.insert(name.into(), reservation);
    assert!(p.settle_reservation(name).is_err());
    assert!(work.is_dir() && f.profiles.join(name).is_dir());
    // Supply a thread creation error at the spawn boundary without changing
    // process limits for unrelated tests.
    let error = p
        .record_spawn(name, Err(ErrorKind::WouldBlock.into()))
        .err()
        .context("unexpected worker")?;
    assert_eq!(
        error.downcast_ref::<std::io::Error>().unwrap().kind(),
        ErrorKind::WouldBlock
    );
    assert!(p.reservations.is_empty());
    assert!(!work.try_exists()? && !f.profiles.join(name).try_exists()?);
    assert_eq!(
        fs::read_to_string(f.root.0.join("ledger/ledger"))?
            .lines()
            .count(),
        1
    );
    Ok(())
}

#[test]
fn deadline_crossed_during_admission_retires_the_active_lease() -> Result<()> {
    use crate::build_jobs::{AdmissionMode, Input};
    let f = Fixture::new()?;
    let mut p = f.project("late")?;
    let policy = f.policy(0)?;
    let id = p.submit_inner(
        Recipe::Test,
        Input::Source(Path::new("short.watt")),
        None,
        Some((&policy, AdmissionMode::Queue(1))),
        |_| Ok(()),
    )?;
    assert!(p
        .reservations
        .get_mut(&id.job)
        .unwrap()
        .start_now(&available())?);
    let mut pending = p.pending.take().unwrap();
    let limit = p.limits.time;
    pending.since = Instant::now()
        .checked_sub(limit)
        .context("test monotonic clock")?;
    p.launch_admitted(id.job.clone(), pending)?;
    // Reading the result can itself settle a reservation. Check first.
    assert!(p.reservations.is_empty());
    assert!(!p.storage.join(&id.job).try_exists()? && !f.profiles.join(&id.job).try_exists()?);
    let receipt = p.result(&id.job)?;
    assert_eq!(receipt.status, Status::Failed);
    assert_eq!(
        receipt.error.as_deref(),
        Some("host admission wait deadline exceeded")
    );
    assert!(receipt.queued_for.is_some_and(|elapsed| elapsed >= limit));
    assert_eq!(receipt.elapsed, Duration::ZERO);
    assert!(receipt.exit_code.is_none());
    assert!(p.jobs[&id.job].worker.is_none() && p.list(&id.job)?.is_empty());
    assert!(p.reservations.is_empty());
    assert!(!p.storage.join(&id.job).try_exists()? && !f.profiles.join(&id.job).try_exists()?);
    assert_eq!(
        fs::read_to_string(f.root.0.join("ledger/ledger"))?
            .lines()
            .count(),
        1
    );
    Ok(())
}

#[test]
fn saved_worker_distinguishes_empty_inventory_from_child_failure() -> Result<()> {
    use crate::build_jobs::snapshot::{SavedPair, SUITE, TARGET};
    for (source, code) in [
        ("(module)", None),
        (
            r#"(module (func (export "test_one") (result i32) i32.const 1))"#,
            Some(7),
        ),
    ] {
        let f = Fixture::new()?;
        fs::remove_file(&f.compiler)?;
        fs::write(
            &f.compiler,
            br#"#!/bin/sh
set -eu
[ "$*" = "test ./suite.wasm --target ./target.wasm --no-cache" ] || exit 8
exit 7
"#,
        )?;
        fs::set_permissions(&f.compiler, fs::Permissions::from_mode(0o500))?;
        let mut p = f.project("saved")?;
        let suite = p.root.join(SUITE);
        let target = p.root.join(TARGET);
        for (path, module) in [(&suite, source), (&target, "(module)")] {
            fs::write(path, wat::parse_str(module)?)?;
            fs::set_permissions(path, fs::Permissions::from_mode(0o400))?;
        }
        p.saved = Some(Arc::new(SavedPair::open(
            &p.root,
            [digest(&suite)?, digest(&target)?],
            p.limits.input_bytes,
        )?));
        let id = p.submit_reserved(Recipe::Test, Path::new(SUITE), &f.policy(0)?, &available())?;
        let receipt = p.result(&id.job)?;
        assert_eq!(receipt.status, Status::Failed);
        assert_eq!(receipt.exit_code, code);
        assert_eq!(
            receipt.error.as_deref(),
            code.is_none().then_some("empty saved suite inventory")
        );
        assert!(p.list(&id.job)?.is_empty() && p.reservations.is_empty());
    }
    Ok(())
}

#[test]
fn retained_binding_rejects_non_unicode_store_without_ledger_change() -> Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let f = Fixture::new()?;
    let p = f.project("encoding")?;
    let store = f.root.0.join(std::ffi::OsStr::from_bytes(b"products-\xff"));
    DirBuilder::new().mode(0o700).create(&store)?;
    let policy = f.policy(0)?.retained_products(store)?;
    let ledger = f.root.0.join("ledger/ledger");
    let before = fs::read(&ledger)?;
    let error = policy
        .journal_binding(&p)
        .err()
        .context("unexpected binding")?;
    assert!(error.is::<serde_json::Error>());
    assert_eq!(fs::read(ledger)?, before);
    Ok(())
}

#[test]
fn quota_sampler_rejects_overlapping_job_roots() -> Result<()> {
    let f = Fixture::new()?;
    // The sample must reject the duplicate inode even if the caller passed
    // a quota selector. No cgroup or enforced volume is being claimed.
    let error = StorageGrant::Quota(1 << 20)
        .watch(&f.profiles, &f.profiles, 1 << 20)
        .err()
        .context("duplicate profile path accepted")?;
    assert_eq!(error.to_string(), "overlapping or changed volume roots");
    Ok(())
}

#[test]
fn reserved_rust_target_reports_a_nonzero_exit_after_valid_discovery() -> Result<()> {
    use crate::build_jobs::{compiler_features as feature, AdmissionMode, Input};
    let f = Fixture::new()?;
    let mut p = f.project("rust-failure")?;
    let source = b"smoke";
    let manifest = p.root.join("compiler.snapshot");
    fs::write(&manifest, source)?;
    fs::set_permissions(&manifest, fs::Permissions::from_mode(0o400))?;
    let executable = f.root.0.join("unit");
    // Match the exact adapter argv, report an inventory, then return a
    // nonzero exit. Never present these bytes as a passing Rust test.
    fs::write(
        &executable,
        br#"#!/bin/sh
set -eu
case "$*" in
    "--list --format pretty") printf 'smoke: test\n\n1 test, 0 benchmarks\n' ;;
    "--show-output --format pretty --exact smoke --test-threads=1 --color never")
        printf 'failed leaf\n' >&2
        exit 7 ;;
    *) exit 8 ;;
esac
"#,
    )?;
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o500))?;
    let build: [u8; 32] = Sha256::digest(fs::read(&executable)?).into();
    let candidate = feature::Identity {
        snapshot: Sha256::digest(source).into(),
        build,
        toolchain: Sha256::digest(fs::read(&p.compiler)?).into(),
        adapter: feature::rust_adapter_id(),
    };
    let id = feature::ProfileId {
        name: "unit".into(),
        version: 1,
    };
    let profile = feature::Profile {
        id: id.clone(),
        cases: vec![feature::Case {
            phase: feature::Phase::Rust,
            target: "unit".into(),
            name: "smoke".into(),
        }],
        artifacts: vec![feature::ArtifactId {
            phase: feature::Phase::Rust,
            kind: feature::ArtifactKind::Report,
            name: "stdout".into(),
        }],
    };
    let registry =
        Arc::new(feature::Registry::new(p.id.clone(), candidate, vec![profile]).unwrap());
    let artifact = feature::RustArtifact {
        target: "unit".into(),
        sha256: build,
        inventory: vec!["smoke".into()],
    };
    let target = Arc::new(feature::RustTarget::register(
        &p, registry, artifact, executable,
    )?);
    let allowed = rustix::thread::sched_getaffinity(None)?;
    let cpu = (0..rustix::thread::CpuSet::MAX_CPU)
        .find(|&n| allowed.is_set(n))
        .context("test CPU")? as u32;
    let available = admission::Available {
        cpus: cpus(&[cpu]),
        memory: 64 << 20,
        disk: 1 << 20,
        tasks: 5,
    };
    let pool = admission::Pool::initialize_new(
        &f.root.0.join("rust-pool"),
        admission::Budget {
            cpus: available.cpus.clone(),
            memory: available.memory,
            disk: available.disk,
            tasks: 5,
            jobs: 1,
        },
    )?;
    let policy = Policy::new(
        pool,
        available.cpus.clone(),
        available.memory,
        available.disk,
        f.profiles.clone(),
    )?
    .tasks(5)
    .enforce()?;
    let identity = p.submit_inner(
        Recipe::Test,
        Input::Rust(target, &id),
        None,
        Some((&policy, AdmissionMode::Queue(1))),
        crate::build_jobs::tests::check_submission_reply,
    )?;
    p.advance_pending(&available)?;
    let receipt = p.result(&identity.job)?;
    assert_eq!(receipt.status, Status::Failed);
    assert_eq!(receipt.exit_code, Some(7));
    assert!(receipt.error.is_none());
    let listed = p.list(&identity.job)?;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].name, "stderr");
    listed[0].verify_bytes(b"failed leaf\n")?;
    assert!(p.reservations.is_empty());
    Ok(())
}

#[test]
fn invalid_service_rejects_mismatched_budget_and_binding_before_affinity_change() -> Result<()> {
    let f = Fixture::new()?;
    let unit = ServiceUnit::invalidated_for_test(&f.root.0, f.pool.disk_budget() + 1)?;
    let error = f
        .policy(0)?
        .service_unit(unit)
        .err()
        .context("accepted wrong aggregate")?;
    assert_eq!(
        error.to_string(),
        "cooperative disk grant differs from ledger"
    );
    // Assignment only checks the aggregate for cooperative storage.
    // The deliberately invalidated unit still cannot bind either grant.
    let budget = f.pool.disk_budget();
    for grant in [
        StorageGrant::TrustedCooperative {
            free_floor: 1,
            aggregate: budget,
        },
        StorageGrant::Quota(budget + 1),
    ] {
        let mut unit = ServiceUnit::invalidated_for_test(&f.root.0, budget)?;
        unit.storage = grant;
        let policy = f.policy(0)?.service_unit(unit)?;
        assert_eq!(policy.service_unit.as_ref().unwrap().storage, grant);
    }
    let unit = ServiceUnit::invalidated_for_test(&f.root.0, f.pool.disk_budget())?;
    let placement = Placement {
        audit_dir: pin_path(&f.profiles)?,
        cpus: BTreeSet::new(),
        limit: super::super::execute::Resources {
            memory: 1,
            disk: 1,
            tasks: 1,
            service_unit: Some(Arc::new(unit)),
        },
    };
    let before = rustix::thread::sched_getaffinity(None)?;
    let error = placement.bind(&f.root.0, &f.profiles).unwrap_err();
    assert_eq!(
        error.to_string(),
        "expected an exact worker unit below the host cgroup root"
    );
    assert!(rustix::thread::sched_getaffinity(None)? == before);
    Ok(())
}
