//! One opt-in, disposable reservation. The coordinator retains the lease.
//! Only the launching controller owns the active socket. The replacement
//! must reconstruct every check without inheriting that controller's state.
use super::*;
use admission::observations::{HostView, Pressure};
use admission::{Budget, Claim, Pool};
use generation_supervisor::{BuildCapture, PreparedSeal};
use journal::Journal;
use std::collections::BTreeMap;
use std::os::unix::process::ExitStatusExt;
use std::process::Child;
use std::sync::{atomic::AtomicBool, Arc};

const SOURCE: &str = r#"(module (func (export "main") (result i32) i32.const 42))"#;
const JOB: &str = "loss";
const METADATA: journal::Budget = journal::Budget {
    bytes: 32768,
    jobs: 1,
};
const LIMITS: Limits = Limits {
    cpu_percent: 50,
    memory_bytes: 512 << 20,
    tasks: 12,
    runtime: Duration::from_secs(60),
    stop: Duration::from_millis(1500),
};
const DISK: u64 = 8 << 20;

fn budget() -> io::Result<Budget> {
    let mask = rustix::thread::sched_getaffinity(None)?;
    Ok(Budget {
        cpus: (0..rustix::thread::CpuSet::MAX_CPU)
            .filter(|&n| mask.is_set(n))
            .map(|n| n as u32)
            .collect(),
        memory: LIMITS.memory_bytes,
        disk: DISK,
        tasks: LIMITS.tasks,
        jobs: 1,
    })
}

fn available(root: &Path, budget: &Budget) -> io::Result<admission::Available> {
    let volume = rustix::fs::fstatvfs(File::open(root)?)?;
    let free = volume
        .f_bavail
        .checked_mul(volume.f_frsize)
        .ok_or_else(|| io::Error::other("scratch size overflow"))?;
    let sample = HostView {
        budget,
        cgroup_root: Path::new("/sys/fs/cgroup"),
        memory_floor: 128 << 20,
        pid_floor: 8,
        pid_headroom: LIMITS.tasks + 8,
        scratch_available_bytes: free.saturating_sub(DISK),
    }
    .observe()?;
    let pressure = Pressure {
        cpu: 9500,
        memory: 1000,
        io: 5000,
    };
    sample
        .for_start(LIMITS.tasks, pressure)?
        .cloned()
        .ok_or_else(|| io::Error::other("insufficient fixture headroom"))
}

struct Job<'a> {
    root: &'a Path,
    build: BuildCapture<'a>,
    claim: Claim,
    pool: Pool,
    identity: Vec<u8>,
    epoch: journal::Binding,
}

impl Job<'_> {
    fn open(&self) -> io::Result<Journal> {
        Journal::open(&self.root.join("journal"), self.epoch, METADATA)
    }

    fn submission(&self) -> journal::Binding {
        Sha256::new_with_prefix(b"watt-build-submission-v1\0")
            .chain_update(&self.identity)
            .finalize()
            .into()
    }

    fn check(&self, binding: JobBinding) -> io::Result<()> {
        assert_eq!(binding.generation, 1);
        assert_eq!(binding.submission, self.submission());
        assert_eq!(
            fs::read(self.build.work.join("input/main.watt"))?,
            SOURCE.as_bytes()
        );
        self.pool.confirm_active(binding.ticket, &self.claim)
    }

    fn bound(&self, journal: &Journal, seal: &PreparedSeal, leaf: &LeafIdentity) -> io::Result<()> {
        let (worker, observed) = journal.bound_worker(JOB, leaf.binding)?;
        if worker.identity != self.identity
            || worker.seal != *seal
            || observed != leaf
            || seal.limits != LIMITS
            || seal.plan != self.build.plan_digest()?
        {
            return Err(io::Error::other("different bound generation"));
        }
        self.check(leaf.binding)
    }
}

struct Launch<'a, 'b> {
    job: &'a Job<'b>,
    binding: JobBinding,
    journal: Journal,
}
impl Authorization for Launch<'_, '_> {
    fn record_running(&mut self, prepared: &Prepared) -> io::Result<()> {
        self.job.check(self.binding)?;
        assert_eq!(prepared.binding(), self.binding);
        assert_eq!(prepared.limits(), LIMITS);
        let seal = prepared.seal()?;
        assert_eq!(seal.plan, self.job.build.plan_digest()?);
        self.journal
            .plan_worker(JOB, seal, self.job.identity.clone())?;
        assert!(self.journal.bound_worker(JOB, self.binding).is_err());
        save(self.job.root, "starting.json", &serde_json::to_vec(seal)?)
    }

    fn bind_leaf(&mut self, leaf: &LeafIdentity) -> io::Result<()> {
        self.job.check(self.binding)?;
        self.journal.bind_worker(JOB, leaf)
    }

    fn authorize_dispatch(&mut self, leaf: &LeafIdentity) -> io::Result<()> {
        let seal = serde_json::from_slice(&fs::read(self.job.root.join("starting.json"))?)?;
        self.job.bound(&self.journal, &seal, leaf)
    }
}

fn launch(job: &Job<'_>, gate: &Tool, binding: JobBinding) -> io::Result<()> {
    let journal = job.open()?;
    let journal::State::Admitting { identity } = &journal.record(JOB, binding)?.state else {
        return Err(io::Error::other("expected an unstarted loss fixture"));
    };
    assert_eq!(identity, &job.identity);
    let mut launch = Launch {
        job,
        binding,
        journal,
    };
    let supervisor = manager()?;
    let active = supervisor.start_build(
        supervisor.prepare(binding, LIMITS)?,
        gate,
        &job.build,
        &mut launch,
        &Arc::new(AtomicBool::new(false)),
    )?;
    // Only the coordinator may terminate this controller, and only after
    // both this post-GO witness and the real build result exist. Never read
    // the receipt. The active socket and journal lock remain live until loss.
    save(
        job.root,
        "dispatched.json",
        &serde_json::to_vec(active.identity())?,
    )?;
    save(job.root, "ready", b"after GO")?;
    std::thread::sleep(Duration::from_secs(35));
    drop(active);
    Err(io::Error::other(
        "coordinator missed controller loss window",
    ))
}

fn recover(job: &Job<'_>, gate: &Tool, binding: JobBinding) -> io::Result<()> {
    let mut journal = job.open()?;
    let (worker, leaf) = journal.bound_worker(JOB, binding)?;
    let seal = worker.seal.clone();
    let leaf = leaf.clone();
    assert_eq!(
        serde_json::to_vec(&leaf)?,
        fs::read(job.root.join("dispatched.json"))?
    );
    assert_eq!(
        serde_json::to_vec(&seal)?,
        fs::read(job.root.join("starting.json"))?
    );
    job.bound(&journal, &seal, &leaf)?;
    let supervisor = manager()?;
    let mut stale = leaf.clone();
    stale.inode ^= 1;
    let refused = supervisor.retire_recovered(&seal, &stale, gate, &job.build, |s, l| {
        job.bound(&journal, s, l)
    });
    assert_eq!(
        refused.err().unwrap().to_string(),
        "different bound generation"
    );
    let wrong = job.claim.clone().with_tasks(LIMITS.tasks - 1)?;
    assert!(job.pool.confirm_active(binding.ticket, &wrong).is_err());

    // Exercise a live second-approval refusal. The following independent
    // inspection must still find this exact invocation, gate and leaf.
    let mut approvals = 0;
    let refused = supervisor.retire_recovered(&seal, &leaf, gate, &job.build, |s, l| {
        job.bound(&journal, s, l)?;
        approvals += 1;
        if approvals == 2 {
            return Err(io::Error::other("fixture authority withdrawn"));
        }
        Ok(())
    });
    let error = refused.err().unwrap();
    assert_eq!(error.to_string(), "fixture authority withdrawn");
    assert_eq!(approvals, 2);
    println!(
        "{}",
        json!({"event":"refused-stale-claim-and-final-withdrawal","pid":std::process::id(),"leaf":leaf})
    );
    let mut approvals = 0;
    let retired = supervisor.retire_recovered(&seal, &leaf, gate, &job.build, |s, l| {
        job.bound(&journal, s, l)?;
        approvals += 1;
        Ok(())
    })?;
    assert_eq!(approvals, 2);
    assert_eq!(retired.identity(), &leaf);
    journal.mark_retired(JOB, &retired, None)?;
    assert!(journal.bound_worker(JOB, binding).is_err());
    job.check(binding)?;
    println!(
        "{}",
        json!({"event":"recovered-exact-stop","pid":std::process::id(),
        "approvals":approvals,"elapsed_us":retired.elapsed().as_micros(),"captured":false})
    );
    Ok(())
}

// Even a failed proof must reap its own controller. Its gate remains
// under the independently bounded manager unit and is never killed by PID.
struct Controller(Child);
impl Drop for Controller {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn controller(
    job: &Job<'_>,
    gate: &Tool,
    binding: JobBinding,
    role: &str,
) -> io::Result<Controller> {
    let mut child = Controller(
        Command::new(gate.path())
            .current_dir(job.root)
            .arg(role)
            .stdin(Stdio::piped())
            .spawn()?,
    );
    child
        .0
        .stdin
        .take()
        .unwrap()
        .write_all(&serde_json::to_vec(&binding)?)?;
    Ok(child)
}

fn coordinate(job: &Job<'_>, gate: &Tool) -> io::Result<()> {
    let mut journal = Journal::initialize(&scratch(job.root, "journal")?, job.epoch, METADATA)?;
    let ticket = job.pool.submit(job.claim.clone())?;
    let binding = JobBinding {
        generation: journal.allocate_generation()?,
        ticket: ticket.journal_digest(),
        submission: job.submission(),
    };
    journal.queue(JOB, binding)?;
    let lease = job
        .pool
        .try_start_with(ticket, &available(job.root, &budget()?)?, CONTROL, || {
            journal.admitting(JOB, binding, job.identity.clone())
        })?
        .ok_or_else(|| io::Error::other("fixture reservation not admitted"))?;
    drop(journal);
    let ledger = job.root.join("pool/ledger");
    let charged = fs::read(&ledger)?;
    save(job.root, "charged.ledger", &charged)?;
    job.check(binding)?;
    let mut launching = controller(job, gate, binding, "--loss-launch")?;
    let first = &mut launching.0;
    let start = Instant::now();
    loop {
        if let Some(status) = first.try_wait()? {
            return Err(io::Error::other(format!(
                "controller exited before loss: {status}"
            )));
        }
        if job.root.join("ready").try_exists()?
            && job.build.work.join("result.wasm").try_exists()?
        {
            break;
        }
        if start.elapsed() >= Duration::from_secs(30) {
            return Err(io::Error::other("missing post-GO witness"));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(matches!(
        File::open(job.root.join("journal"))?.try_lock(),
        Err(std::fs::TryLockError::WouldBlock)
    ));
    job.check(binding)?;
    first.kill()?;
    let status = first.wait()?;
    assert_eq!(status.signal(), Some(9));
    let leaf: LeafIdentity = serde_json::from_slice(&fs::read(job.root.join("dispatched.json"))?)?;
    assert_eq!(leaf.binding, binding);
    assert!(fs::read_to_string(leaf.cgroup.join("cgroup.procs"))?
        .lines()
        .any(|pid| pid.parse::<u32>() == Ok(leaf.main_pid)));
    assert_eq!(fs::read(&ledger)?, charged);
    job.check(binding)?;
    save(
        job.root,
        "bound.journal",
        &fs::read(job.root.join("journal/journal"))?,
    )?;
    let mut recovering = controller(job, gate, binding, "--loss-recover")?;
    let second = &mut recovering.0;
    assert_ne!(first.id(), second.id());
    println!(
        "{}",
        json!({"event":"post-go-controller-loss","controller":first.id(),
        "recovery":second.id(),"signal":9,"gate":leaf.main_pid,"ticket":binding.ticket})
    );
    let start = Instant::now();
    loop {
        if let Some(status) = second.try_wait()? {
            assert!(status.success(), "recovery controller failed: {status}");
            break;
        }
        if start.elapsed() >= Duration::from_secs(30) {
            return Err(io::Error::other("recovery controller timed out"));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let journal = job.open()?;
    let journal::State::Stopped {
        leaf: observed,
        evidence,
    } = &journal.record(JOB, binding)?.state
    else {
        return Err(io::Error::other("missing durable stop"));
    };
    assert_eq!(observed.as_ref(), &leaf);
    assert_eq!(evidence.worker.identity, job.identity);
    assert_eq!(
        serde_json::to_vec(&evidence.worker.seal)?,
        fs::read(job.root.join("starting.json"))?
    );
    assert!(evidence.captured.is_none());
    assert!(journal.bound_worker(JOB, binding).is_err());
    assert!(fs::read_dir(job.build.profiles)?.next().is_none());
    let bytes = fs::read(job.build.work.join("result.wasm"))?;
    assert!(bytes.starts_with(b"\0asm\x01\0\0\0") && bytes.len() <= 65536);
    // Loss of the receipt forbids release. Even dropping the original
    // capability must leave the exact reservation charged after reopen.
    drop(lease);
    let pool = Pool::open(&job.root.join("pool"), budget()?)?;
    pool.confirm_active(binding.ticket, &job.claim)?;
    assert_eq!(fs::read(&ledger)?, charged);
    println!(
        "{}",
        json!({"event":"unpublished-reservation-retained","bytes":bytes.len(),
        "untrusted_scratch_sha256":format!("{:x}", Sha256::digest(&bytes)),
        "published":false,"same_ledger":true,"fixture_only":true})
    );
    Ok(())
}

pub(super) fn run(gate: &Tool, worker: &Tool) -> io::Result<()> {
    let role = std::env::args().nth(1);
    let budget = budget()?;
    let root = if role.is_none() {
        new_root()?
    } else {
        std::env::current_dir()?
    };
    admission::checked_private_root(&root)?;
    let work = root.join("work");
    let profiles = root.join("profiles");
    let pool = if role.is_none() {
        scratch(&root, "profiles")?;
        scratch(&root, "work")?;
        save(&scratch(&work, "input")?, "main.watt", SOURCE.as_bytes())?;
        Pool::initialize_new(&root.join("pool"), budget.clone())?
    } else {
        Pool::open(&root.join("pool"), budget.clone())?
    };
    let pin = option_env!("WATT_BUILD_CLI_SHA256")
        .ok_or_else(|| io::Error::other("missing CLI digest"))?;
    let _worker_pin = admission::sealed_input(worker.path(), pin, true)?;
    let claim = Claim::isolated(
        budget.cpus,
        LIMITS.memory_bytes,
        DISK,
        &[(worker.path(), pin)],
        &work,
        &profiles,
    )?
    .with_tasks(LIMITS.tasks)?;
    let snapshot = snapshot(SOURCE);
    let build = BuildCapture {
        worker,
        entry: Path::new("main.watt"),
        work: &work,
        profiles: &profiles,
        snapshot: &snapshot,
        files: 1,
        input_limit: 128,
        output_limit: 65536,
        deadline: Instant::now() + Duration::from_secs(50),
        host_limits: &BTreeMap::new(),
    };
    let identity = serde_json::to_vec(&(JOB, "fixture-build-v1", build.plan_digest()?, LIMITS))?;
    let epoch = Sha256::new_with_prefix(b"watt-controller-loss-v1\0")
        .chain_update(pool.journal_epoch_bytes()?)
        .chain_update(&identity)
        .finalize()
        .into();
    let job = Job {
        root: &root,
        build,
        claim,
        pool,
        identity,
        epoch,
    };
    let binding = || -> io::Result<JobBinding> {
        Ok(serde_json::from_reader(io::stdin().lock().take(1024))?)
    };
    match role.as_deref() {
        None => coordinate(&job, gate),
        Some("--loss-launch") => launch(&job, gate, binding()?),
        Some("--loss-recover") => recover(&job, gate, binding()?),
        _ => Err(io::Error::other("unknown loss proof role")),
    }
}
