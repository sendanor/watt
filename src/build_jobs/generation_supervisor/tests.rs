use super::*;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};

const LIMITS: Limits = Limits {
    cpu_percent: 50,
    memory_bytes: 64 << 20,
    tasks: 8,
    runtime: Duration::from_secs(25),
    stop: Duration::from_millis(1500),
};
const BINDING: JobBinding = JobBinding {
    generation: 3,
    submission: [4; 32],
    ticket: [5; 32],
};
pub(super) struct Scratch(pub(super) PathBuf);
impl Scratch {
    pub(super) fn new() -> Result<Self> {
        let name = fs::read_to_string("/proc/sys/kernel/random/uuid")?;
        let root = PathBuf::from(std::env::var_os("HOME").unwrap())
            .join(format!("watt-supervisor-{}", name.trim()));
        fs::DirBuilder::new().mode(0o700).create(&root)?;
        Ok(Self(root))
    }
    pub(super) fn tool(&self, name: &str, body: &str) -> Result<Tool> {
        let path = self.0.join(name);
        let script = format!("#!/bin/sh\n{body}\n");
        fs::write(&path, &script)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o500))?;
        Tool::open(&path, Sha256::digest(script).into())
    }
    fn manager(&self) -> Result<Supervisor> {
        let pin = pin_path(&self.0)?;
        Ok(Supervisor {
            manager: Arc::new(()),
            systemctl: self.tool("ctl", "exit 1")?,
            systemd_run: self.tool("run", "exit 1")?,
            runtime: self.0.clone(),
            runtime_pin: pin.try_clone()?,
            cgroup_root: self.0.clone(),
            manager_path: self.0.join("manager"),
            mount: fd_mount_id(&pin)?,
            manager_pin: pin,
            control_timeout: Duration::from_secs(1),
        })
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}
pub(super) fn prepared() -> Prepared {
    Prepared {
        unit: "watt-generation-3-example.service".into(),
        binding: BINDING,
        manager: Arc::new(()),
        limits: LIMITS,
        affinity: "1,3".into(),
        plan: None,
        seal: None,
    }
}

#[test]
fn manager_rejects_timeout_oversized_output_nonzero_and_tool_replacement() -> Result<()> {
    let scratch = Scratch::new()?;
    let run = |tool: &Tool, ms| success(tool, &scratch.0, &[], Duration::from_millis(ms));
    let initial = scratch.tool("ctl", "printf 'complete'")?;
    assert_eq!(
        Tool::open(Path::new("ctl"), initial.digest())
            .err()
            .unwrap()
            .to_string(),
        "noncanonical supervisor tool"
    );
    assert_eq!(
        run(&initial, 0).unwrap_err().to_string(),
        "supervisor tool verification exceeded deadline"
    );
    assert_eq!(run(&initial, 2000)?, "complete");
    assert_eq!(
        deadline(Duration::MAX).unwrap_err().to_string(),
        "supervisor deadline overflow"
    );
    let binary = scratch.tool("non-utf8", r"printf '\377'")?;
    assert_eq!(
        run(&binary, 2000).unwrap_err().to_string(),
        "non-UTF8 manager metadata"
    );
    assert!(run(&scratch.tool("failed", "printf 'complete'; exit 2")?, 2000).is_err());
    let mut long = "printf '".to_owned();
    long.push_str(&"X".repeat(CONTROL_OUTPUT as usize + 1));
    long.push('\'');
    assert!(run(&scratch.tool("large", &long)?, 2000)
        .unwrap_err()
        .to_string()
        .contains("allowance"));
    let busy = scratch.tool("busy", "while :; do :; done")?;
    assert!(run(&busy, 75).unwrap_err().to_string().contains("deadline"));
    fs::rename(&initial.path, scratch.0.join("old"))?;
    let _other = scratch.tool("ctl", "printf 'complete'")?;
    assert!(run(&initial, 2000).is_err());
    Ok(())
}

#[test]
fn manager_and_kernel_checks_reject_mixed_generation_or_excess_budget() -> Result<()> {
    let scratch = Scratch::new()?;
    let manager = scratch.manager()?;
    let plan = prepared();
    let mut map = fields(&format!(
        "Id={unit}
LoadState=loaded
Transient=yes
ActiveState=active
Type=exec
ExitType=cgroup
KillMode=control-group
Restart=no
Delegate=no
NoNewPrivileges=yes
SendSIGKILL=yes
MemoryMax=67108864
MemorySwapMax=0
TasksMax=8
CPUQuotaPerSecUSec=500ms
TimeoutStopUSec=1.5s
RuntimeMaxUSec=25s
InvocationID=0123456789abcdef0123456789abcdef
ControlGroup=/manager/{unit}",
        unit = plan.unit
    ))?;
    assert!(plan.args().contains(&"--property=CPUAffinity=1 3".into()));
    assert_eq!(
        manager.properties(&plan, &map)?.0,
        manager.manager_path.join(&plan.unit)
    );
    for (name, value) in [
        ("LoadState", "not-found"),
        ("Id", "other.service"),
        ("Transient", "no"),
        ("ActiveState", "inactive"),
        ("Delegate", "yes"),
        ("NoNewPrivileges", "no"),
        ("SendSIGKILL", "no"),
        ("ExitType", "main"),
        ("Type", "simple"),
        ("KillMode", "process"),
        ("Restart", "always"),
        ("MemoryMax", "67108865"),
        ("MemorySwapMax", "1"),
        ("TasksMax", "9"),
        ("CPUQuotaPerSecUSec", "501ms"),
        ("TimeoutStopUSec", "1s 501ms"),
        ("RuntimeMaxUSec", "infinity"),
        ("InvocationID", "00000000000000000000000000000000"),
        ("ControlGroup", "/manager/other.service"),
    ] {
        let old = map.insert(name.into(), value.into()).unwrap();
        assert!(manager.properties(&plan, &map).is_err(), "{name}");
        map.insert(name.into(), old);
    }
    assert!(fields("Id=one\nId=two").is_err());
    assert!(fields("bad").is_err());
    for name in [
        "/",
        "relative",
        "/manager/../other",
        "/manager//leaf",
        "/manager/./leaf",
    ] {
        assert!(path_component(name).is_err(), "{name}");
    }
    for (name, value) in [
        ("cpu.max", "50000 100000"),
        ("memory.max", "67108864"),
        ("memory.swap.max", "0"),
        ("pids.max", "8"),
        ("cgroup.events", "populated 1\nfrozen 0"),
    ] {
        fs::write(scratch.0.join(name), value)?;
    }
    let dir = &manager.manager_pin;
    assert!(populated(dir, manager.mount)?);
    manager.check_limits(&plan, dir)?;
    for (name, value) in [
        ("cpu.max", "50001 100000"),
        ("memory.max", "max"),
        ("memory.swap.max", "1"),
        ("pids.max", "9"),
    ] {
        let path = scratch.0.join(name);
        let old = fs::read(&path)?;
        fs::write(&path, value)?;
        assert!(manager.check_limits(&plan, dir).is_err());
        fs::write(&path, old)?;
    }
    fs::write(scratch.0.join("cgroup.events"), "populated 0\npopulated 1")?;
    assert!(populated(dir, manager.mount).is_err());
    fs::write(scratch.0.join("cgroup.events"), "populated 2")?;
    assert_eq!(
        populated(dir, manager.mount).unwrap_err().to_string(),
        "invalid cgroup populated state"
    );
    fs::write(
        scratch.0.join("cgroup.events"),
        vec![b'x'; CONTROL_OUTPUT as usize + 1],
    )
    .expect("create oversized cgroup control fixture");
    assert_eq!(
        populated(dir, manager.mount).unwrap_err().to_string(),
        "cgroup metadata exceeded allowance"
    );
    assert_eq!(
        populated(dir, manager.mount ^ 1).unwrap_err().to_string(),
        "invalid cgroup control path"
    );
    fs::remove_file(scratch.0.join("cgroup.events"))?;
    assert_eq!(
        populated(dir, manager.mount).unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
    Ok(())
}

#[derive(Default)]
struct Approval {
    recorded: Option<String>,
    saved: Option<LeafIdentity>,
    fail_at: &'static str,
    cancel: bool,
    launch_only: bool,
}
impl Authorization for Approval {
    fn record_running(&mut self, prepared: &Prepared) -> Result<()> {
        BuildCapture::check_cancelled(&std::sync::atomic::AtomicBool::new(self.cancel))?;
        assert!(self.recorded.replace(prepared.unit().to_owned()).is_none());
        Ok(())
    }
    fn bind_leaf(&mut self, leaf: &LeafIdentity) -> Result<()> {
        assert!(!self.launch_only, "unexpected binding after launch refusal");
        assert_eq!(self.recorded.as_deref(), Some(leaf.unit.as_str()));
        require(self.fail_at != "persist", "cannot persist")?;
        self.saved = Some(leaf.clone());
        Ok(())
    }
    fn authorize_dispatch(&mut self, leaf: &LeafIdentity) -> Result<()> {
        assert!(
            !self.launch_only,
            "unexpected dispatch after launch refusal"
        );
        assert_eq!(self.saved.as_ref(), Some(leaf));
        require(self.fail_at != "revoke", "grant revoked")
    }
}

#[test]
fn one_go_only_after_two_observations_and_exact_durable_binding() -> Result<()> {
    let scratch = Scratch::new()?;
    for fail_at in ["first", "persist", "second", "revoke", "success"] {
        let (channel, mut gate) = UnixStream::pair()?;
        check_peer(&channel, std::process::id())?;
        assert!(check_peer(&channel, 0).is_err());
        let plan = prepared();
        let identity = LeafIdentity {
            unit: plan.unit.clone(),
            binding: BINDING,
            invocation: "1".repeat(32),
            cgroup: scratch.0.clone(),
            mount: 1,
            gate_mount: 1,
            device: 2,
            inode: 3,
            main_pid: std::process::id(),
            plan: None,
        };
        let active = Active {
            prepared: plan,
            identity,
            pin: pin_path(&scratch.0)?,
            channel,
            control: None,
        };
        let mut approval = Approval {
            saved: None,
            fail_at,
            ..Approval::default()
        };
        approval.record_running(&active.prepared)?;
        let mut observations = 0;
        let result = dispatch(
            active,
            &mut approval,
            &mut |_| {
                observations += 1;
                require(
                    fail_at != if observations == 1 { "first" } else { "second" },
                    "observed drift",
                )
            },
            None,
        );
        let success = fail_at == "success";
        assert_eq!(result.is_ok(), success);
        assert_eq!(
            observations,
            if matches!(fail_at, "first" | "persist") {
                1
            } else {
                2
            }
        );
        drop(result);
        let mut received = Vec::new();
        gate.read_to_end(&mut received)?;
        assert_eq!(received, if success { vec![1] } else { vec![] });
    }
    Ok(())
}

#[test]
fn recovery_needs_exact_bound_phase_and_refuses_a_vanished_generation() -> Result<()> {
    let scratch = Scratch::new()?;
    let mut manager = scratch.manager()?;
    manager.manager_path = scratch.0.clone();
    manager.systemctl = scratch
        .tool(
            "ctl-check",
            r#"printf 'unexpected' > "$XDG_RUNTIME_DIR/contacted"; exit 1"#,
        )
        .expect("pin recovery control sentinel");
    manager.systemd_run = scratch
        .tool(
            "run-check",
            r#"printf 'unexpected' > "$XDG_RUNTIME_DIR/contacted"; exit 1"#,
        )
        .expect("pin recovery launch sentinel");
    let gate = scratch.tool("gate", "exit 1")?;
    let worker = scratch.tool("compiler", "exit 1")?;
    let work = scratch.0.join("work");
    let profiles = scratch.0.join("profiles");
    let input = work.join("input");
    for path in [&work, &input, &profiles] {
        fs::DirBuilder::new().mode(0o700).create(path)?;
    }
    fs::write(
        input.join("main.watt"),
        b"(module (func (result i32) i32.const 42))",
    )
    .expect("materialize recovery input");
    let build = BuildCapture {
        worker: &worker,
        entry: Path::new("main.watt"),
        work: &work,
        profiles: &profiles,
        files: 1,
        input_limit: 128,
        output_limit: 65536,
        deadline: Instant::now(),
        host_limits: &BTreeMap::new(),
        snapshot: "de23b286350d13e97f85783f197120c51e12901b1ddd6f2f927e126f69406794",
    };
    let mut planned = manager.prepare(BINDING, LIMITS)?;
    assert!(planned.seal().is_err());
    assert_eq!(
        manager
            .seal_build(&planned, &gate, &build)
            .unwrap_err()
            .to_string(),
        "missing prepared build plan"
    );
    planned.plan = Some(build.plan_digest()?);
    planned.seal = Some(Box::new(manager.seal_build(&planned, &gate, &build)?));
    let bytes = serde_json::to_vec(planned.seal()?)?;
    drop(planned);
    let recovered: PreparedSeal = serde_json::from_slice(&bytes)?;
    let leaf = LeafIdentity {
        binding: BINDING,
        unit: recovered.unit.clone(),
        invocation: "1".repeat(32),
        cgroup: scratch.0.join(&recovered.unit),
        device: 1,
        inode: 2,
        mount: manager.mount,
        gate_mount: manager.mount,
        main_pid: std::process::id(),
        plan: Some(recovered.plan),
    };
    recovered.check_binding(&leaf)?;
    let refused = manager.retire_recovered(&recovered, &leaf, &gate, &build, |_, _| {
        Err(invalid("not bound"))
    });
    assert_eq!(refused.err().unwrap().to_string(), "not bound");
    let fabricated = PreparedSeal::fixture(BINDING, recovered.unit.clone(), recovered.plan);
    assert_ne!(fabricated, recovered);
    for field in 0..5 {
        let mut changed = recovered.clone();
        match field {
            0 => changed.binding.ticket[0] ^= 1,
            1 => changed.plan[0] ^= 1,
            2 => changed.manager.1 ^= 1,
            3 => changed.gate.digest[0] ^= 1,
            _ => changed.boot.push('x'),
        }
        assert!(manager
            .retire_recovered(&changed, &leaf, &gate, &build, |_, _| Ok(()))
            .is_err());
    }
    let missing = manager.retire_recovered(&recovered, &leaf, &gate, &build, |_, _| Ok(()));
    assert_eq!(missing.err().unwrap().kind(), io::ErrorKind::NotFound);
    assert!(!scratch.0.join("contacted").try_exists()?);
    Ok(())
}

#[test]
fn recovery_keeps_the_bound_claim_when_the_source_grant_or_live_gate_is_missing(
) -> anyhow::Result<()> {
    use crate::build_jobs::{
        self, admission, journal, reserved, Identity, Project, Recipe, RecoveryStop,
    };
    use std::cell::Cell;
    use std::sync::atomic::AtomicBool;

    // Exercise the Project adapter with a real private journal and ledger.
    // The test manager has no such generation. No job should start or stop.
    let scratch = Scratch::new()?;
    let make = |name: &str| -> Result<PathBuf> {
        let path = scratch.0.join(name);
        fs::DirBuilder::new().mode(0o700).create(&path)?;
        Ok(path)
    };
    let mut manager = scratch.manager()?;
    manager.manager_path = scratch.0.clone();
    let sentinel = r#"printf 'unexpected' > "$XDG_RUNTIME_DIR/contacted"; exit 1"#;
    manager.systemctl = scratch.tool("control", sentinel)?;
    manager.systemd_run = scratch.tool("launch", sentinel)?;
    let worker = scratch.tool("compiler", sentinel)?;
    let pin = build_jobs::digest(worker.path())?;
    let entry = Path::new("main.watt");
    let source = make("source")?;
    let original = "(module (func (result i32) i32.const 42))";
    fs::write(source.join(entry), original)?;
    let limits = build_jobs::Limits {
        files: 1,
        input_bytes: 4096,
        output_bytes: 4096,
        jobs: 1,
        time: LIMITS.runtime,
    };
    let project = Project::open_reserved(
        "recovery".into(),
        source.clone(),
        make("work")?,
        make("output")?,
        limits,
        worker.path().to_owned(),
        &pin,
    )
    .expect("open recovery project");
    let allowed = rustix::thread::sched_getaffinity(None)?;
    let cpus: std::collections::BTreeSet<u32> = (0..rustix::thread::CpuSet::MAX_CPU)
        .filter(|&n| allowed.is_set(n))
        .map(|n| n as u32)
        .collect();
    let memory = LIMITS.memory_bytes;
    let tasks = LIMITS.tasks;
    let disk = 1 << 20;
    let ledger = scratch.0.join("ledger");
    let budget = admission::Budget {
        cpus: cpus.clone(),
        memory,
        tasks,
        disk: disk * 2,
        jobs: 1,
    };
    let pool = admission::Pool::initialize_new(&ledger, budget)?;
    let policy =
        reserved::Policy::new(pool.clone(), cpus.clone(), memory, disk, make("profiles")?)?
            .tasks(tasks)
            .enforce()?
            .retained_products(make("products")?)?;
    let root = make("journal")?;
    let epoch = policy.journal_binding(&project)?;
    let capacity = journal::Budget {
        bytes: 131072,
        jobs: 1,
    };
    let mut journal = journal::Journal::initialize(&root, epoch, capacity)?;
    policy.bind_store(&journal)?;
    let job = "bound";
    let work = make("work/bound")?;
    let profiles = make("profiles/bound")?;
    let input = project.capture(entry)?;
    let identity = Identity {
        version: 1,
        project: project.id.clone(),
        job: job.into(),
        recipe: Recipe::Build,
        generation: journal.allocate_generation()?,
        entry: input.entry.clone(),
        snapshot: input.digest.clone(),
        compiler_sha256: pin,
        os: std::env::consts::OS,
        arch: std::env::consts::ARCH,
        limits,
        host_limits: project.host_limits.clone(),
    };
    let submitted = serde_json::to_vec(&identity)?;
    let ticket = pool.submit(policy.recovery_claim(&project, job)?)?;
    let binding = JobBinding {
        generation: identity.generation,
        submission: Sha256::new_with_prefix(b"watt-build-submission-v1\0")
            .chain_update(&submitted)
            .finalize()
            .into(),
        ticket: ticket.journal_digest(),
    };
    journal.queue(job, binding)?;
    let available = admission::Available {
        cpus,
        memory,
        tasks,
        disk,
    };
    let lease = pool
        .try_start_with(ticket, &available, Duration::from_secs(1), || {
            journal.admitting(job, binding, submitted.clone())
        })
        .expect("durably admit the recovery fixture")
        .expect("reserve the private test ticket");
    let deadline = Instant::now() + limits.time;
    build_jobs::materialize(
        &work,
        &input,
        limits.input_bytes,
        deadline,
        &AtomicBool::new(false),
    )
    .expect("materialize the original snapshot");
    let capture = BuildCapture {
        worker: &worker,
        entry,
        work: &work,
        profiles: &profiles,
        snapshot: &input.digest,
        files: limits.files,
        input_limit: limits.input_bytes,
        output_limit: limits.output_bytes,
        deadline,
        host_limits: identity.host_limits.worker_settings(),
    };
    let mut plan = manager.prepare(binding, LIMITS)?;
    plan.plan = Some(capture.plan_digest()?);
    let seal = manager.seal_build(&plan, &worker, &capture)?;
    journal.plan_worker(job, &seal, submitted.clone())?;
    let calls = Cell::new(0);
    let denied = Cell::new(false);
    let mut authorize = |observed: &Identity| -> anyhow::Result<()> {
        assert_eq!(serde_json::to_vec(observed)?, submitted);
        calls.set(calls.get() + 1);
        anyhow::ensure!(!denied.get(), "recovery permission withdrawn");
        Ok(())
    };
    let mut owner = RecoveryStop {
        policy: &policy,
        supervisor: &manager,
        worker: &worker,
        gate: &worker,
        limits: LIMITS,
        authorize_retirement: &mut authorize,
    };
    let refuse = |journal: &mut journal::Journal, owner: &mut RecoveryStop<'_>| {
        project
            .retire_bound_build(journal, job, binding, owner)
            .err()
            .expect("unverified retirement")
            .to_string()
    };
    assert_eq!(
        refuse(&mut journal, &mut owner),
        "worker identity not durably bound"
    );
    let leaf = LeafIdentity {
        binding,
        unit: seal.unit.clone(),
        invocation: "1".repeat(32),
        cgroup: scratch.0.join(&seal.unit),
        device: 1,
        inode: 2,
        mount: manager.mount,
        gate_mount: manager.mount,
        main_pid: std::process::id(),
        plan: Some(seal.plan),
    };
    journal.bind_worker(job, &leaf)?;
    drop(journal);
    drop(lease);
    let mut journal = journal::Journal::open(&root, epoch, capacity)?;
    let before = fs::read(root.join("journal"))?;
    let charged = fs::read(ledger.join("ledger"))?;
    fs::write(source.join(entry), original.replace("42", "43"))?;
    assert_eq!(refuse(&mut journal, &mut owner), "changed recovery source");
    assert_eq!(calls.get(), 0);
    fs::write(source.join(entry), original)?;
    denied.set(true);
    assert_eq!(
        refuse(&mut journal, &mut owner),
        "recovery permission withdrawn"
    );
    assert_eq!(calls.get(), 1);
    denied.set(false);
    let missing = project
        .retire_bound_build(&mut journal, job, binding, &mut owner)
        .err()
        .expect("vanished gate accepted");
    assert_eq!(
        missing.downcast_ref::<io::Error>().unwrap().kind(),
        io::ErrorKind::NotFound
    );
    assert_eq!(calls.get(), 2);
    assert_eq!(journal.worker(job, binding)?, &leaf);
    policy.confirm_build_claim(&project, job, binding.ticket)?;
    assert_eq!(fs::read(root.join("journal"))?, before);
    assert_eq!(fs::read(ledger.join("ledger"))?, charged);
    assert!(!scratch.0.join("contacted").try_exists()?);
    assert!(fs::read_dir(policy.retained_root()?)?.next().is_none());
    Ok(())
}

#[test]
fn recovery_rechecks_authority_and_deadline_after_inspection() -> Result<()> {
    use std::cell::Cell;
    let scratch = Scratch::new()?;
    for outcome in ["revoked", "expired", "drift", "late", "approved"] {
        let inspected = Cell::new(false);
        let confirming = Cell::new(false);
        let generation = Cell::new(1);
        let expired = Cell::new(false);
        let mut approvals = 0;
        let result = recovery_pin(
            || {
                assert_eq!(inspected.get(), approvals == 1);
                approvals += 1;
                if approvals == 2 {
                    expired.set(outcome == "expired");
                    if outcome == "drift" {
                        generation.set(2);
                    }
                    require(outcome != "revoked", "recovery revoked")?;
                }
                Ok(())
            },
            || {
                inspected.set(true);
                pin_path(&scratch.0)
            },
            |held| {
                confirming.set(true);
                assert_eq!(id(&held.metadata()?), id(&fs::metadata(&scratch.0)?));
                expired.set(outcome == "late");
                require(generation.get() == 1, "invocation changed")
            },
            || require(!expired.get(), "deadline elapsed"),
        );
        assert_eq!(approvals, 2);
        assert_eq!(
            confirming.get(),
            matches!(outcome, "drift" | "late" | "approved")
        );
        match outcome {
            "revoked" => assert_eq!(result.unwrap_err().to_string(), "recovery revoked"),
            "drift" => assert_eq!(result.unwrap_err().to_string(), "invocation changed"),
            "expired" | "late" => assert_eq!(result.unwrap_err().to_string(), "deadline elapsed"),
            _ => assert_eq!(id(&result?.metadata()?), id(&fs::metadata(&scratch.0)?)),
        }
    }
    Ok(())
}

impl Scratch {
    // All manager commands in these tests are pinned local scripts. Their
    // arguments select only the manager metadata below, never a real unit.
    fn local_manager(&self) -> Result<Supervisor> {
        let mut manager = self.manager()?;
        fs::create_dir(&manager.manager_path)?;
        manager.manager_pin = pin_path(&manager.manager_path)?;
        manager.systemctl = self
            .tool(
                "manager-control",
                r#"
[ "$1" = --user ] || exit 3
case "$2" in
    list-units)
        if [ -f "$XDG_RUNTIME_DIR/listed" ]; then printf 'present'; fi
        if [ -f "$XDG_RUNTIME_DIR/reuse" ]; then printf 1 > "$XDG_RUNTIME_DIR/listed"; fi ;;
    show)
        while IFS= read -r line; do printf '%s\n' "$line"; done < "$XDG_RUNTIME_DIR/props" ;;
    stop)
        printf '%s' "$3" > "$XDG_RUNTIME_DIR/stopped" ;;
    *) exit 4 ;;
esac"#,
            )
            .expect("pin test manager");
        manager.systemd_run = self
            .tool(
                "manager-launch",
                r#"
printf '%s\n' "$@" > "$XDG_RUNTIME_DIR/launched"
exit 5"#,
            )
            .expect("pin launch refusal");
        Ok(manager)
    }

    fn local_leaf(&self, manager: &Supervisor, plan: &Prepared) -> Result<LeafIdentity> {
        let cgroup = manager.manager_path.join(&plan.unit);
        fs::create_dir(&cgroup)?;
        for (name, value) in [
            ("cpu.max", "50000 100000"),
            ("memory.max", "67108864"),
            ("memory.swap.max", "0"),
            ("pids.max", "8"),
            ("cgroup.events", "populated 1"),
            ("cgroup.procs", "1"),
        ] {
            fs::write(cgroup.join(name), value)?;
        }
        let (device, inode) = id(&fs::metadata(&cgroup)?);
        Ok(LeafIdentity {
            binding: plan.binding(),
            unit: plan.unit().to_owned(),
            invocation: "1".repeat(32),
            cgroup,
            device,
            inode,
            mount: manager.mount,
            gate_mount: manager.mount,
            main_pid: std::process::id(),
            plan: plan.plan(),
        })
    }
}

#[test]
fn start_checks_ownership_limits_and_typed_cancellation_before_launch() -> Result<()> {
    let scratch = Scratch::new()?;
    let manager = scratch.local_manager()?;
    let gate = scratch.tool("gate", "exit 1")?;
    for limits in [
        Limits {
            cpu_percent: 0,
            ..LIMITS
        },
        Limits {
            memory_bytes: 0,
            ..LIMITS
        },
        Limits { tasks: 0, ..LIMITS },
        Limits {
            stop: Duration::ZERO,
            ..LIMITS
        },
        Limits {
            runtime: Duration::from_secs(1),
            ..LIMITS
        },
    ] {
        assert!(manager.prepare(BINDING, limits).is_err());
    }
    assert!(manager
        .prepare(
            JobBinding {
                generation: 0,
                ..BINDING
            },
            LIMITS
        )
        .is_err());
    assert_eq!(timespan("1h 2min 3.004s 5ms 6us")?, 3_723_009_006);
    assert_eq!(timespan("18446744073709.551615s")?, u64::MAX);
    assert_eq!(
        timespan("18446744073709.551616s").unwrap_err().to_string(),
        "manager timespan overflow"
    );
    for invalid in [
        "0s",
        "1.1us",
        "2.1234567s",
        "18446744073709551615h",
        "18446744073709551615us 1us",
        "2.3.4s",
        "1",
    ] {
        assert!(timespan(invalid).is_err(), "{invalid}");
    }
    assert_eq!(parse_affinity("Cpus_allowed_list:\t0,2-3\n")?, "0,2-3");
    assert_eq!(
        parse_affinity("Name:\twatt\n").unwrap_err().to_string(),
        "missing CPU affinity"
    );
    assert_eq!(
        parse_affinity("Cpus_allowed_list: invalid")
            .unwrap_err()
            .to_string(),
        "unexpected CPU affinity"
    );
    let mut grant = Approval {
        launch_only: true,
        ..Approval::default()
    };
    let launch =
        |plan, grant: &mut Approval| manager.start(plan, &gate, &scratch.0, grant).err().unwrap();
    assert_eq!(
        launch(prepared(), &mut grant).to_string(),
        "different supervisor generation"
    );
    let listed = scratch.0.join("listed");
    fs::write(&listed, b"")?;
    assert_eq!(
        launch(manager.prepare(BINDING, LIMITS)?, &mut grant).to_string(),
        "generation unit already exists"
    );
    fs::remove_file(listed)?;
    grant.cancel = true;
    let cancelled = launch(manager.prepare(BINDING, LIMITS)?, &mut grant);
    assert!(BuildCapture::cancelled_capture(&cancelled));
    assert!(!BuildCapture::cancelled_capture(&invalid(
        &cancelled.to_string()
    )));
    assert!(!BuildCapture::cancelled_capture(&invalid(
        "truncated build receipt"
    )));
    assert!(grant.recorded.is_none());
    let log = scratch.0.join("launched");
    assert!(!log.try_exists()?);
    let mut changed = manager.prepare(BINDING, LIMITS)?;
    changed.affinity.push_str(",invalid");
    let mut withdrawn = Approval {
        launch_only: true,
        ..Approval::default()
    };
    assert_eq!(
        launch(changed, &mut withdrawn).to_string(),
        "worker root or CPU reservation changed before gate"
    );
    assert!(withdrawn.recorded.is_some() && withdrawn.saved.is_none());
    assert!(!log.try_exists()?);
    grant.cancel = false;
    let error = launch(manager.prepare(BINDING, LIMITS)?, &mut grant);
    assert_eq!(error.to_string(), "systemd manager command failed");
    let args = fs::read_to_string(log)?;
    for arg in [
        format!("--unit={}", grant.recorded.unwrap()),
        "--setenv=WATT_GENERATION_RUNTIME_MS=25000".into(),
        "--property=CPUQuota=50%".into(),
        "--property=MemoryMax=67108864".into(),
        "--property=TasksMax=8".into(),
        "--watt-generation-gate".into(),
    ] {
        assert_eq!(
            args.lines().filter(|line| *line == arg.as_str()).count(),
            1,
            "{arg}"
        );
    }
    assert!(!scratch.0.join("stopped").try_exists()?);
    Ok(())
}

#[test]
fn operator_commands_require_a_deadline_and_the_original_runtime_directory() -> Result<()> {
    let scratch = Scratch::new()?;
    let mut manager = scratch.manager()?;
    manager.manager_path = scratch.0.clone();
    manager.check_manager()?;
    let plan = prepared();
    assert_eq!(
        manager.show(plan.unit()).unwrap_err().to_string(),
        "systemd manager command failed"
    );
    assert_eq!(
        manager.absent(plan.unit()).unwrap_err().to_string(),
        "systemd manager command failed"
    );
    let leaf = scratch.local_leaf(&manager, &plan)?;
    let pin = pin_path(&leaf.cgroup)?;
    assert_eq!(
        manager
            .stop_verified(&leaf, &pin, plan.limits())
            .err()
            .unwrap()
            .to_string(),
        "systemd manager command failed"
    );
    assert!(populated(&pin, manager.mount)?);
    let replacement = scratch.0.join("replacement");
    fs::DirBuilder::new().mode(0o700).create(&replacement)?;
    manager.runtime = replacement;
    assert_eq!(
        manager.check_manager().unwrap_err().to_string(),
        "runtime directory replaced"
    );
    let denied = Supervisor::connect(
        Trust::CooperativeUserManager,
        manager.systemctl,
        manager.systemd_run,
        Duration::ZERO,
    );
    assert_eq!(
        denied.err().unwrap().to_string(),
        "missing supervisor command deadline"
    );
    Ok(())
}

#[test]
fn gate_image_requires_the_exact_generation_deadline_and_inode() -> Result<()> {
    let name = "watt-generation-unit.service";
    let member = format!("0::/private/{name}\n");
    check_generation(name, &member)?;
    assert!(check_generation("watt-generation-other.service", &member).is_err());
    assert!(check_generation(name, &format!("0::/private/{name}/nested\n")).is_err());
    for lifetime in [None, Some("bad".to_owned()), Some("0".to_owned())] {
        assert_eq!(
            gate_deadline(lifetime).unwrap_err().to_string(),
            "invalid operator gate lifetime"
        );
    }
    let scratch = Scratch::new()?;
    let executable = scratch.tool("gate", "exit 1")?;
    let end = gate_deadline(Some("5000".into()))?;
    let digest = hash_image(executable.path(), &mut File::open(executable.path())?, end)?;
    let remaining = gate_remaining(end)?;
    assert_eq!(digest, executable.digest());
    assert!(!remaining.is_zero() && remaining <= Duration::from_secs(5));
    let (path, mut image) = running_image()?;
    let expired = Instant::now() - Duration::from_secs(1);
    assert_eq!(
        hash_image(&path, &mut image, expired)
            .unwrap_err()
            .to_string(),
        "gate lifetime exceeded"
    );
    let mut old = File::open(executable.path())?;
    fs::rename(executable.path(), scratch.0.join("old"))?;
    let replacement = scratch.tool("gate", "exit 1")?;
    assert_eq!(replacement.digest(), digest);
    assert_eq!(
        hash_image(replacement.path(), &mut old, end)
            .unwrap_err()
            .to_string(),
        "running gate image changed"
    );
    Ok(())
}

#[test]
fn gate_poll_rejects_timeout_short_identity_and_nonaffirmative_release() -> Result<()> {
    use std::net::Shutdown;
    let address = SocketAddr::from_abstract_name(
        fs::read_to_string("/proc/sys/kernel/random/uuid")?
            .trim()
            .as_bytes(),
    )
    .expect("generated gate address");
    let listener = UnixListener::bind_addr(&address)?;
    assert_eq!(
        gate_variable("").unwrap_err().to_string(),
        "missing operator gate environment"
    );
    assert_eq!(
        gate_parent("1x").unwrap_err().to_string(),
        "invalid supervisor PID"
    );
    let pid = gate_parent(&std::process::id().to_string())?;
    let unit = std::str::from_utf8(address.as_abstract_name().unwrap()).unwrap();
    let timeout = Duration::from_secs(1);
    for invalid in ["x".repeat(32), "a".repeat(31), "0".repeat(32)] {
        assert_eq!(
            connect_named_gate(unit, pid, &invalid, timeout)
                .unwrap_err()
                .to_string(),
            "invalid operator invocation"
        );
    }
    let mut client = connect_named_gate(unit, pid, &"a".repeat(32), timeout)?;
    let (mut peer, invocation) = accept_gate(&listener, timeout)?;
    assert_eq!(invocation, [b'a'; 32]);
    peer.write_all(&[1])?;
    wait_for_go(&mut client)?;
    assert_eq!(
        accept_gate(&listener, Duration::from_millis(15))
            .unwrap_err()
            .to_string(),
        "worker gate connection timed out"
    );
    for length in [0, 1, 31, 32] {
        let mut client = UnixStream::connect_addr(&address)?;
        client.write_all(&[b'a'; 32][..length])?;
        client.shutdown(Shutdown::Write)?;
        let result = accept_gate(&listener, Duration::from_secs(1));
        if length == 32 {
            let (mut peer, identity) = result?;
            assert_eq!(identity, [b'a'; 32]);
            assert_eq!(
                wait_for_go(&mut peer).unwrap_err().kind(),
                io::ErrorKind::UnexpectedEof
            );
        } else {
            assert_eq!(
                result.unwrap_err().to_string(),
                "worker gate closed before authorization"
            );
        }
    }
    for permit in [0, 2, 255] {
        let (mut sender, mut receiver) = UnixStream::pair()?;
        sender.write_all(&[permit])?;
        assert_eq!(
            wait_for_go(&mut receiver).unwrap_err().to_string(),
            "no permission to dispatch worker"
        );
    }
    Ok(())
}

#[test]
fn main_pid_must_match_the_peer_on_start_and_again_before_retirement() -> Result<()> {
    let scratch = Scratch::new()?;
    let manager = scratch.local_manager()?;
    let mut plan = prepared();
    plan.manager = manager.manager.clone();
    let leaf = scratch.local_leaf(&manager, &plan)?;
    let dir = pin_path(&leaf.cgroup)?;
    for invalid in ["", "50000", "0 1", "2 0", "1 2 3"] {
        fs::write(leaf.cgroup.join("cpu.max"), invalid)?;
        assert!(manager.check_limits(&plan, &dir).is_err(), "{invalid}");
    }
    fs::write(leaf.cgroup.join("cpu.max"), "50000 100000")?;
    manager.check_limits(&plan, &dir)?;
    let template = format!(
        "Id={}
LoadState=loaded
Transient=yes
ActiveState=active
Type=exec
ExitType=cgroup
KillMode=control-group
Restart=no
Delegate=no
NoNewPrivileges=yes
SendSIGKILL=yes
MemoryMax=67108864
MemorySwapMax=0
TasksMax=8
CPUQuotaPerSecUSec=500ms
TimeoutStopUSec=1.5s
RuntimeMaxUSec=25s
InvocationID={}
ControlGroup=/manager/{}
",
        plan.unit, leaf.invocation, plan.unit
    );
    let properties = scratch.0.join("props");
    assert_eq!(
        manager
            .verify_leaf(&prepared(), &leaf, &dir)
            .unwrap_err()
            .to_string(),
        "wrong supervisor generation"
    );
    assert_eq!(
        gate_mount(leaf.main_pid, &leaf.cgroup, (leaf.device, leaf.inode ^ 1))
            .unwrap_err()
            .to_string(),
        "gate cgroup identity or mount differs"
    );
    for (state, reason) in [
        ("inactive", "worker not observed active"),
        ("active", "worker leaf not populated on manager mount"),
    ] {
        fs::write(
            &properties,
            template.replace("ActiveState=active", &format!("ActiveState={state}")),
        )
        .expect("record manager state");
        fs::write(leaf.cgroup.join("cgroup.events"), "populated 0")?;
        let (channel, _other) = UnixStream::pair()?;
        assert_eq!(
            manager
                .observe(prepared(), channel)
                .err()
                .unwrap()
                .to_string(),
            reason
        );
    }
    fs::write(leaf.cgroup.join("cgroup.events"), "populated 1")?;
    let wrong = format!("MainPID={}\n", std::process::id() + 1);
    for (pid, reason) in [
        ("", "missing manager property"),
        ("MainPID=invalid\n", "invalid gate PID"),
        ("MainPID=0\n", "different supervisor peer"),
        (wrong.as_str(), "different supervisor peer"),
    ] {
        fs::write(&properties, format!("{template}{pid}"))?;
        let (channel, _other) = UnixStream::pair()?;
        assert_eq!(
            manager
                .observe(prepared(), channel)
                .err()
                .unwrap()
                .to_string(),
            reason
        );
    }
    let (channel, _other) = UnixStream::pair()?;
    let active = Active {
        prepared: plan,
        identity: leaf.clone(),
        pin: pin_path(&leaf.cgroup)?,
        channel,
        control: None,
    };
    let mut different = leaf.clone();
    different.main_pid += 1;
    assert_eq!(
        manager
            .retire(&active, &different)
            .err()
            .unwrap()
            .to_string(),
        "retirement differs from recorded generation"
    );
    assert_eq!(
        manager.retire(&active, &leaf).err().unwrap().to_string(),
        "stale worker invocation or leaf"
    );
    assert!(!scratch.0.join("stopped").try_exists()?);
    Ok(())
}

#[test]
fn stop_requires_manager_collection_and_an_empty_or_deleted_original_leaf() -> Result<()> {
    let scratch = Scratch::new()?;
    let manager = scratch.local_manager()?;
    let plan = prepared();
    let leaf = scratch.local_leaf(&manager, &plan)?;
    let held = pin_path(&leaf.cgroup)?;
    let unbounded = Limits {
        stop: Duration::MAX,
        runtime: Duration::MAX,
        ..LIMITS
    };
    assert_eq!(
        manager
            .stop_verified(&leaf, &held, unbounded)
            .err()
            .unwrap()
            .to_string(),
        "stop deadline overflow"
    );
    assert!(!scratch.0.join("stopped").try_exists()?);
    let stop = || manager.stop_verified(&leaf, &held, LIMITS);
    let listed = scratch.0.join("listed");
    fs::write(&listed, b"")?;
    assert_eq!(
        stop().err().unwrap().to_string(),
        "unit still present after stop"
    );
    assert_eq!(fs::read_to_string(scratch.0.join("stopped"))?, leaf.unit);
    fs::remove_file(listed)?;
    // Even populated=0 cannot override a remaining process.
    fs::write(leaf.cgroup.join("cgroup.events"), "populated 0")?;
    assert_eq!(
        stop().err().unwrap().to_string(),
        "worker tree retirement remains uncertain"
    );
    fs::write(leaf.cgroup.join("cgroup.procs"), "")?;
    assert_eq!(stop()?.identity(), &leaf);
    // A unit name reappearing after the first empty observation also
    // invalidates the apparent completion.
    let reuse = scratch.0.join("reuse");
    fs::write(&reuse, b"")?;
    assert_eq!(
        stop().err().unwrap().to_string(),
        "worker generation name reused"
    );
    fs::remove_file(reuse)?;
    fs::remove_file(scratch.0.join("listed"))?;
    let moved = scratch.0.join("moved");
    fs::rename(&leaf.cgroup, &moved)?;
    assert_eq!(
        stop().err().unwrap().to_string(),
        "worker leaf moved without retirement"
    );
    fs::create_dir(&leaf.cgroup)?;
    assert_eq!(
        stop().err().unwrap().to_string(),
        "worker leaf replaced after stop"
    );
    fs::remove_dir(&leaf.cgroup)?;
    fs::rename(moved, &leaf.cgroup)?;
    fs::remove_dir_all(&leaf.cgroup)?;
    assert_eq!(stop()?.identity(), &leaf);
    Ok(())
}

#[test]
fn zero_grace_kills_only_the_owned_helper_and_allows_explicit_wait() -> Result<()> {
    use std::os::unix::process::ExitStatusExt;
    let scratch = Scratch::new()?;
    // The parent holds the only writer. The child cannot finish its read
    // before the helper receives the signal or the parent drops the pipe.
    let helper = scratch.tool("read-pipe", "read -r input")?;
    let mut child = Command::new(helper.path())
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    reap_helper(&mut child, Duration::ZERO);
    let status = child.wait()?;
    assert_eq!(status.signal(), Some(9));
    assert_eq!(child.try_wait()?, Some(status));
    Ok(())
}

#[test]
fn gate_accept_propagates_a_socket_that_is_not_listening() -> Result<()> {
    let socket = gate_socket(rustix::net::SocketFlags::CLOEXEC)?;
    let listener = UnixListener::from(socket);
    let error = accept_gate(&listener, Duration::from_secs(1)).unwrap_err();
    assert_eq!(
        error.raw_os_error(),
        Some(rustix::io::Errno::INVAL.raw_os_error())
    );
    Ok(())
}

#[test]
fn collected_name_does_not_retire_a_leaf_behind_a_replaced_slice() -> Result<()> {
    let scratch = Scratch::new()?;
    let manager = scratch.local_manager()?;
    let mut leaf = scratch.local_leaf(&manager, &prepared())?;
    let slice = manager.manager_path.join("app.slice");
    fs::create_dir(&slice)?;
    let nested = slice.join(&leaf.unit);
    fs::rename(&leaf.cgroup, &nested)?;
    leaf.cgroup = nested;
    let held = pin_path(&leaf.cgroup)?;
    assert_eq!(id(&held.metadata()?), (leaf.device, leaf.inode));
    // The local manager reports collection. A non-directory ancestor is
    // an observation error, never proof that the original leaf was deleted.
    fs::rename(&slice, scratch.0.join("saved.slice"))?;
    fs::write(&slice, b"unrelated")?;
    let error = manager.stop_verified(&leaf, &held, LIMITS).err().unwrap();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert_eq!(
        error.to_string(),
        "expected pinned directory without symlinks"
    );
    assert_eq!(fs::read_to_string(scratch.0.join("stopped"))?, leaf.unit);
    assert!(populated(&held, manager.mount)?);
    assert_eq!(fs::read(slice)?, b"unrelated");
    Ok(())
}

#[test]
fn reopened_reader_and_directory_reject_equal_contents_at_different_inodes() -> Result<()> {
    let scratch = Scratch::new()?;
    let path = scratch.0.join("control");
    fs::write(&path, "populated 1")?;
    let original = pin_path(&path)?;
    let meta = original.metadata()?;
    fs::rename(&path, scratch.0.join("old"))?;
    fs::write(&path, "populated 1")?;
    reader_for(&original, &meta, "reader changed")?;
    let replacement = pin_path(&path)?;
    assert_eq!(
        reader_for(&replacement, &meta, "reader changed")
            .unwrap_err()
            .to_string(),
        "reader changed"
    );
    let root = scratch.0.join("private");
    fs::DirBuilder::new().mode(0o700).create(&root)?;
    let held = pin_path(&root)?;
    pinned_directory(&root, &held, "directory changed")?;
    fs::rename(&root, scratch.0.join("old-private"))?;
    fs::DirBuilder::new().mode(0o700).create(&root)?;
    assert_eq!(
        pinned_directory(&root, &held, "directory changed")
            .unwrap_err()
            .to_string(),
        "directory changed"
    );
    Ok(())
}

#[test]
fn overflowing_reap_grace_never_skips_the_owned_child_kill() -> Result<()> {
    use std::os::unix::process::ExitStatusExt;
    let scratch = Scratch::new()?;
    let mut child = Command::new(scratch.tool("read", "read -r input")?.path())
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    reap_helper(&mut child, Duration::MAX);
    assert_eq!(child.wait()?.signal(), Some(9));
    Ok(())
}

#[test]
fn manager_discovery_rejects_mount_command_owner_and_file_in_sequence() -> Result<()> {
    let scratch = Scratch::new()?;
    let script = scratch
        .tool(
            "query",
            r#"
[ "$*" = "--user show --property=ControlGroup --value" ] || exit 4
printf x >> "$XDG_RUNTIME_DIR/contacted"
if [ ! -f "$XDG_RUNTIME_DIR/reply" ]; then exit 5; fi
read -r reply < "$XDG_RUNTIME_DIR/reply"
printf '%s\n' "$reply""#,
        )
        .expect("pin the private discovery script");
    // The test mount record selects a private local fixture only. It
    // must never return a usable manager, activate a unit or call systemd.
    let mount = fd_mount_id(&pin_path(&scratch.0)?)?;
    let discover = |mounts: &str| {
        manager_cgroup(
            &script,
            &scratch.0,
            &scratch.0,
            mounts,
            Duration::from_secs(2),
        )
        .unwrap_err()
        .to_string()
    };
    let mounts = format!("{mount} 0 0:0 / /sys/fs/cgroup rw - cgroup2 none rw\n");
    let contacted = scratch.0.join("contacted");
    for invalid in [
        mounts.replace("cgroup2", "cgroup"),
        mounts.replace("fs/cgroup", "fs/other"),
    ] {
        assert_eq!(discover(&invalid), "expected visible cgroup2 root");
    }
    assert!(!contacted.try_exists()?);
    assert_eq!(discover(&mounts), "systemd manager command failed");
    let reply = scratch.0.join("reply");
    fs::write(&reply, "/user@other.service\n")?;
    assert_eq!(discover(&mounts), "wrong systemd user manager");
    let name = format!("user@{}.service", uid()?);
    fs::write(reply, format!("/{name}\n"))?;
    fs::write(scratch.0.join(name), b"regular file")?;
    assert_eq!(discover(&mounts), "manager outside visible cgroup2 mount");
    assert_eq!(fs::read(contacted)?, b"xxx");
    Ok(())
}

#[test]
fn gate_identity_rejects_changed_invocation_affinity_and_process_binding() -> Result<()> {
    let scratch = Scratch::new()?;
    let manager = scratch.local_manager()?;
    let mut plan = manager.prepare(BINDING, LIMITS)?;
    let leaf = scratch.local_leaf(&manager, &plan)?;
    let nonce = fs::read_to_string("/proc/sys/kernel/random/uuid")?;
    assert_eq!(generation_nonce(&nonce)?, nonce.trim().replace('-', ""));
    for text in ["1".repeat(31), "1".repeat(33), "z".repeat(32)] {
        assert_eq!(
            generation_nonce(&text).unwrap_err().to_string(),
            "invalid generation nonce"
        );
    }
    leaf.check_invocation(&[b'1'; 32])?;
    assert_eq!(
        leaf.check_invocation(&[b'2'; 32]).unwrap_err().to_string(),
        "gate invocation differs"
    );
    // Read the same PID as the gate check. A test thread can have a
    // different CPU mask from the test runner's main thread.
    plan.affinity = affinity(&leaf.main_pid.to_string())?;
    leaf.check_affinity(&plan)?;
    plan.affinity.push_str(",999999");
    assert_eq!(
        leaf.check_affinity(&plan).unwrap_err().to_string(),
        "worker gate CPU affinity differs"
    );
    let image = id(&fs::metadata(std::env::current_exe()?)?);
    let cwd = id(&fs::metadata(std::env::current_dir()?)?);
    let other = id(&fs::metadata(&scratch.0)?);
    for (exe, dir) in [(other, cwd), (image, other)] {
        assert_eq!(
            leaf.check_process(exe, dir, "wrong process")
                .unwrap_err()
                .to_string(),
            "wrong process"
        );
    }
    leaf.check_process(image, cwd, "wrong process")?;
    assert!(!scratch.0.join("launched").try_exists()?);
    assert!(!scratch.0.join("stopped").try_exists()?);
    Ok(())
}

#[test]
fn manager_rechecks_the_tool_deadline_and_preserves_pipe_failures() -> Result<()> {
    let scratch = Scratch::new()?;
    let tool = scratch.tool("control", "exit 0")?;
    let end = Instant::now();
    assert_eq!(
        verify_manager_tool(&tool, end, "expired manager pin")
            .unwrap_err()
            .to_string(),
        "expired manager pin"
    );
    assert_eq!(pipe_read(Err(io::ErrorKind::Interrupted.into()))?, None);
    // EOF on the manager pipe is not a successful wait. This helper
    // closes stdout and blocks opening a private FIFO with no writer.
    use rustix::fs::{mkfifoat, Mode, CWD};
    mkfifoat(CWD, &scratch.0.join("hold"), Mode::RUSR | Mode::WUSR)?;
    let blocked = scratch
        .tool(
            "closed",
            r#"exec 1>&-; read -r line < "$XDG_RUNTIME_DIR/hold""#,
        )
        .expect("pin the manager with a closed pipe");
    let error = command(&blocked, &scratch.0, &[], Duration::from_millis(250)).unwrap_err();
    assert_eq!(error.to_string(), "manager command deadline exceeded");
    let (mut pipe, mut writer) = UnixStream::pair()?;
    pipe.set_nonblocking(true)?;
    let mut buffer = [0; 1];
    assert_eq!(pipe_read(pipe.read(&mut buffer))?, None);
    writer.write_all(b"m")?;
    assert_eq!(pipe_read(pipe.read(&mut buffer))?, Some(1));
    assert_eq!(buffer, *b"m");
    drop(writer);
    assert_eq!(pipe_read(pipe.read(&mut buffer))?, Some(0));
    let mut sink = File::create(scratch.0.join("sink"))?;
    assert_eq!(
        pipe_read(sink.read(&mut buffer))
            .unwrap_err()
            .raw_os_error(),
        Some(rustix::io::Errno::BADF.raw_os_error())
    );
    Ok(())
}
