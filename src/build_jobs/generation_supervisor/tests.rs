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
