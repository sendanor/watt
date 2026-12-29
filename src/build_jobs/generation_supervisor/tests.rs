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
    assert_eq!(run(&initial, 2000)?, "complete");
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
    Ok(())
}

struct Approval {
    saved: Option<LeafIdentity>,
    fail_at: &'static str,
}
impl Authorization for Approval {
    fn record_running(&mut self, _: &Prepared) -> Result<()> {
        unreachable!()
    }
    fn bind_leaf(&mut self, leaf: &LeafIdentity) -> Result<()> {
        require(self.fail_at != "persist", "cannot persist")?;
        self.saved = Some(leaf.clone());
        Ok(())
    }
    fn authorize_dispatch(&mut self, leaf: &LeafIdentity) -> Result<()> {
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
        };
        let mut observations = 0;
        let result = dispatch(
            active,
            &mut approval,
            |_| {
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
    manager.systemctl = scratch.tool(
        "ctl-check",
        r#"printf 'unexpected' > "$XDG_RUNTIME_DIR/contacted"; exit 1"#,
    )?;
    manager.systemd_run = scratch.tool(
        "run-check",
        r#"printf 'unexpected' > "$XDG_RUNTIME_DIR/contacted"; exit 1"#,
    )?;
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
    )?;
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
        manager.systemctl = self.tool(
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
        )?;
        manager.systemd_run = self.tool(
            "manager-launch",
            r#"
printf '%s\n' "$@" > "$XDG_RUNTIME_DIR/launched"
exit 5"#,
        )?;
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
    use std::sync::atomic::AtomicBool;
    #[derive(Default)]
    struct Grant {
        recorded: Option<String>,
        cancel: bool,
    }
    impl Authorization for Grant {
        fn record_running(&mut self, prepared: &Prepared) -> Result<()> {
            BuildCapture::check_cancelled(&AtomicBool::new(self.cancel))?;
            self.recorded = Some(prepared.unit().to_owned());
            Ok(())
        }
        fn bind_leaf(&mut self, _: &LeafIdentity) -> Result<()> {
            unreachable!()
        }
        fn authorize_dispatch(&mut self, _: &LeafIdentity) -> Result<()> {
            unreachable!()
        }
    }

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
    let mut grant = Grant::default();
    let launch =
        |plan, grant: &mut Grant| manager.start(plan, &gate, &scratch.0, grant).err().unwrap();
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
fn gate_poll_rejects_timeout_short_identity_and_nonaffirmative_release() -> Result<()> {
    use std::net::Shutdown;
    let address = SocketAddr::from_abstract_name(
        fs::read_to_string("/proc/sys/kernel/random/uuid")?
            .trim()
            .as_bytes(),
    )?;
    let listener = UnixListener::bind_addr(&address)?;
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
