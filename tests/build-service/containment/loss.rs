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
    if settlement_reference().is_some() {
        journal.check_stop_capacity()?;
        assert_eq!(
            fs::read(job.root.join("bound.journal"))?,
            fs::read(job.root.join("journal/journal"))?
        );
    }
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
    if settlement_reference().is_some() {
        settle(job, &mut journal, &retired)?;
    }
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
    if settlement_reference().is_some() {
        let store = job.root.join("retained");
        job.pool.protect_store(&store)?;
        job.pool.bind_store(&store, job.epoch, 0)?;
    }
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
    if settlement_reference().is_some() {
        // Dropping the coordinator's stale lease must not apply a second release.
        drop(lease);
        return verify_terminal(job, &journal, &leaf, &charged);
    }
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
    let epoch: journal::Binding = Sha256::new_with_prefix(b"watt-controller-loss-v1\0")
        .chain_update(pool.journal_epoch_bytes()?)
        .chain_update(&identity)
        .finalize()
        .into();
    let epoch = if let Some(reference) = settlement_reference() {
        let store = if role.is_none() {
            scratch(&root, "retained")?
        } else {
            root.join("retained")
        };
        let (device, inode) = pool.retention_identity(&store)?;
        Sha256::new_with_prefix(b"watt-controller-loss-settlement-v1\0")
            .chain_update(epoch)
            .chain_update(reference)
            .chain_update(device.to_le_bytes())
            .chain_update(inode.to_le_bytes())
            .finalize()
            .into()
    } else {
        epoch
    };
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

// A second explicit opt-in authorizes only this fresh disposable proof.
// The store identity and the independent reference digest are part of
// the epoch. A historical loss-only journal cannot be adopted this way.
fn settlement_reference() -> Option<[u8; 32]> {
    std::env::var_os("WATT_LOSS_SETTLEMENT_PROOF").map(|enabled| {
        assert_eq!(enabled, "1");
        digest("LOSS_MODULE")
    })
}

const COPIES: [&str; 5] = [
    "bound.journal",
    "charged.ledger",
    "dispatched.json",
    "starting.json",
    "stopped.journal",
];

fn inventory(dir: &Path, expected: &[&str]) -> io::Result<()> {
    use std::collections::BTreeSet;
    use std::ffi::OsString;
    let pin = admission::pin_path(dir)?;
    let names = fs::read_dir(admission::descriptor(&pin))?
        .map(|entry| entry.map(|e| e.file_name()))
        .collect::<io::Result<BTreeSet<_>>>()?;
    let wanted = expected
        .iter()
        .copied()
        .map(OsString::from)
        .collect::<BTreeSet<_>>();
    if names != wanted {
        return Err(io::Error::other("unexpected loss proof inventory"));
    }
    Ok(())
}

fn proof_file(path: &Path, mount: u64) -> io::Result<(Vec<u8>, Value)> {
    use std::os::unix::fs::MetadataExt;
    let pin = admission::pin_path(path)?;
    let meta = pin.metadata()?;
    assert_eq!(admission::fd_mount_id(&pin)?, mount);
    assert!(meta.is_file() && meta.nlink() == 1 && meta.len() <= 1 << 20);
    assert_eq!(meta.uid(), fs::metadata("/proc/self")?.uid());
    assert!(matches!(meta.mode() & 0o7777, 0o400 | 0o600));
    let mut file = File::open(admission::descriptor(&pin))?;
    let mut data = Vec::new();
    (&mut file).take(meta.len() + 1).read_to_end(&mut data)?;
    assert_eq!(data.len() as u64, meta.len());
    let after = admission::pin_path(path)?.metadata()?;
    assert_eq!(
        (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()),
        (after.dev(), after.ino(), after.ctime(), after.ctime_nsec())
    );
    let seal = json!({"device":meta.dev(),"inode":meta.ino(),"length":meta.len(),
        "uid":meta.uid(),"mode":meta.mode(),"sha256":format!("{:x}", Sha256::digest(&data))});
    Ok((data, seal))
}

// Inputs and evidence are deliberately tiny. Only the provisional result
// from this exact fixed scalar and the original source may leave work.
fn payload(root: &Path, mount: u64) -> io::Result<Value> {
    let input = root.join("input");
    let input_id = admission::checked_private_root(&input)?;
    assert_eq!(
        admission::fd_mount_id(&admission::pin_path(&input)?)?,
        mount
    );
    inventory(&input, &["main.watt"])?;
    let (source, source_id) = proof_file(&input.join("main.watt"), mount)?;
    assert_eq!(source, SOURCE.as_bytes());
    let (result, result_id) = proof_file(&root.join("result.wasm"), mount)?;
    assert!(result.starts_with(b"\0asm\x01\0\0\0") && result.len() <= 65536);
    assert_eq!(
        Some(<[u8; 32]>::from(Sha256::digest(result))),
        settlement_reference()
    );
    Ok(json!({"input":input_id,"main.watt":source_id,"result.wasm":result_id}))
}

fn manifest(job: &Job<'_>, binding: JobBinding, sealed: bool) -> io::Result<Vec<u8>> {
    let archive = job.root.join("archive");
    let mount = job.pool.mount_id();
    let mut expected = COPIES.to_vec();
    expected.extend(["input", "result.wasm"]);
    if sealed {
        expected.push("manifest.json");
    }
    inventory(&archive, &expected)?;
    let directory = admission::checked_private_root(&archive)?;
    assert_eq!(
        admission::fd_mount_id(&admission::pin_path(&archive)?)?,
        mount
    );
    let mut evidence = BTreeMap::new();
    for name in COPIES {
        let (bytes, seal) = proof_file(&archive.join(name), mount)?;
        assert_eq!(bytes, proof_file(&job.root.join(name), mount)?.0);
        evidence.insert(name, seal);
    }
    let payload = payload(&archive, mount)?;
    Ok(serde_json::to_vec(
        &json!({"version":1,"job":JOB,"binding":binding,
        "epoch":job.epoch,"directory":directory,"mount":mount,"payload":payload,
        "evidence":evidence}),
    )?)
}

fn verify_archive(job: &Job<'_>, binding: JobBinding) -> io::Result<[u8; 32]> {
    assert!(settlement_reference().is_some());
    inventory(job.build.work, &[])?;
    inventory(job.build.profiles, &[])?;
    inventory(&job.root.join("retained"), &[])?;
    let (bytes, _) = proof_file(&job.root.join("archive/manifest.json"), job.pool.mount_id())?;
    assert_eq!(manifest(job, binding, true)?, bytes);
    Ok(Sha256::digest(bytes).into())
}

fn archive(job: &Job<'_>, binding: JobBinding) -> io::Result<[u8; 32]> {
    let work = job.build.work;
    let mount = job.pool.mount_id();
    let retained = job.root.join("retained");
    assert!(settlement_reference().is_some());
    assert_eq!(job.pool.bound_store(&retained)?, (job.epoch, 0));
    job.check(binding)?;
    assert_eq!(
        fs::read(job.root.join("pool/ledger"))?,
        fs::read(job.root.join("charged.ledger"))?
    );
    inventory(work, &["input", "result.wasm"])?;
    inventory(job.build.profiles, &[])?;
    inventory(&retained, &[])?;
    let original = payload(work, mount)?;
    save(
        job.root,
        "stopped.journal",
        &fs::read(job.root.join("journal/journal"))?,
    )?;
    let archive = scratch(job.root, "archive")?;
    for name in COPIES {
        let (bytes, _) = proof_file(&job.root.join(name), mount)?;
        save(&archive, name, &bytes)?;
    }
    // Same filesystem, fresh destination, exclusive operator access.
    // Keep the entire source directory and output intact. Never clean
    // unknown files or remove the reservation's original root inodes.
    for name in ["input", "result.wasm"] {
        fs::rename(work.join(name), archive.join(name))?;
    }
    // The CLI's provisional output was closed but not necessarily synced.
    // Persist the original file itself before its new directory entry.
    File::open(archive.join("result.wasm"))?.sync_all()?;
    for path in [work, &archive, job.root] {
        File::open(path)?.sync_all()?;
    }
    assert_eq!(payload(&archive, mount)?, original);
    save(&archive, "manifest.json", &manifest(job, binding, false)?)?;
    verify_archive(job, binding)
}

fn failed_envelope(binding: JobBinding) -> io::Result<Vec<u8>> {
    Ok(serde_json::to_vec(
        &json!({"fixture":"loss-v1","job":JOB,"binding":binding,
        "status":"Failed","error":"controller lost","exit_code":null,"products":[]}),
    )?)
}

fn settle(
    job: &Job<'_>,
    journal: &mut Journal,
    retired: &generation_supervisor::Retired,
) -> io::Result<()> {
    let binding = retired.identity().binding;
    let evidence = journal.stopped_worker(JOB, retired)?;
    assert!(!evidence.cancelled && evidence.captured.is_none());
    let store = job.root.join("retained");
    let digest = archive(job, binding)?;
    // Reject even an empty extra entry. Preserve this negative-control
    // file separately outside the archive before further verification.
    let extra = job.root.join("archive/unexpected");
    save(&job.root.join("archive"), "unexpected", b"")?;
    let error = verify_archive(job, binding).unwrap_err();
    assert_eq!(error.to_string(), "unexpected loss proof inventory");
    fs::rename(extra, job.root.join("refused-extra"))?;
    File::open(job.root.join("archive"))?.sync_all()?;
    File::open(job.root)?.sync_all()?;
    assert_eq!(verify_archive(job, binding)?, digest);
    let authorize = || journal::LossSettlement {
        pool: &job.pool,
        claim: &job.claim,
        products: &store,
        archive: digest,
    };
    let envelope = failed_envelope(binding)?;
    let rejection = journal
        .settle_recovered(JOB, retired, authorize(), envelope.clone(), || {
            let mut wrong = verify_archive(job, binding)?;
            wrong[0] ^= 1;
            Ok(wrong)
        })
        .unwrap_err();
    assert_eq!(rejection.kind(), io::ErrorKind::InvalidData);
    assert_eq!(rejection.to_string(), "recovery archive differs");
    journal.stopped_worker(JOB, retired)?;
    job.pool.confirm_active(binding.ticket, &job.claim)?;
    assert_eq!(
        fs::read(job.root.join("pool/ledger"))?,
        fs::read(job.root.join("charged.ledger"))?
    );
    assert_eq!(
        fs::read(job.root.join("journal/journal"))?,
        fs::read(job.root.join("stopped.journal"))?
    );
    let mut approvals = 0;
    journal.settle_recovered(JOB, retired, authorize(), envelope.clone(), || {
        approvals += 1;
        verify_archive(job, binding)
    })?;
    assert_eq!(approvals, 2);
    assert!(journal
        .settle_recovered(JOB, retired, authorize(), envelope, || verify_archive(
            job, binding
        ))
        .is_err());
    println!(
        "{}",
        json!({"event":"verified-loss-settlement","approvals":approvals,
        "archive":digest,"extra_file_refused":true,"wrong_archive_refused":true,"replay_refused":true})
    );
    Ok(())
}

fn verify_terminal(
    job: &Job<'_>,
    journal: &Journal,
    leaf: &LeafIdentity,
    charged: &[u8],
) -> io::Result<()> {
    let binding = leaf.binding;
    let journal::State::WorkerLost {
        leaf: observed,
        evidence,
        archive,
        envelope,
    } = &journal.record(JOB, binding)?.state
    else {
        return Err(io::Error::other("expected exactly one recovered loss"));
    };
    assert_eq!(journal.records()?.len(), 1);
    assert_eq!(observed.as_ref(), leaf);
    assert_eq!(evidence.worker.identity, job.identity);
    assert_eq!(
        serde_json::to_vec(&evidence.worker.seal)?,
        fs::read(job.root.join("starting.json"))?
    );
    assert!(!evidence.cancelled && evidence.captured.is_none());
    assert_eq!(*archive, verify_archive(job, binding)?);
    assert_eq!(*envelope, failed_envelope(binding)?);
    let pool = Pool::open(&job.root.join("pool"), budget()?)?;
    pool.check_retired(&[binding.ticket].into_iter().collect())?;
    assert_eq!(
        pool.bound_store(&job.root.join("retained"))?,
        (job.epoch, 0)
    );
    // The new single-job ledger keeps its header, counter and store.
    // Its only change must be removal of the exact active reservation.
    let rows: Vec<_> = charged.split_inclusive(|&byte| byte == b'\n').collect();
    assert_eq!(rows.len(), 3);
    assert!(rows[2].starts_with(b"1\t1\t"));
    assert_eq!(fs::read(job.root.join("pool/ledger"))?, rows[..2].concat());
    println!(
        "{}",
        json!({"event":"verified-loss-reopen","status":"Failed",
        "exit_code":null,"products":[],"released_once":true})
    );
    Ok(())
}
