//! Opt-in Linux operator probe. Compile separately with the locked Rust
//! artifacts listed in README.md. This probe cannot enable journaled work.
#[path = "../../../src/build_jobs/admission.rs"]
pub mod admission;
#[path = "../../../src/build_jobs/generation_supervisor.rs"]
pub mod generation_supervisor;
#[path = "../../../src/build_jobs/journal.rs"]
pub mod journal;
mod loss;

use generation_supervisor::{
    operator_gate, Authorization, LeafIdentity, Limits, Prepared, Supervisor, Tool, Trust,
};
use journal::JobBinding;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const CONTROL: Duration = Duration::from_secs(6);
const WORKER: &[u8] = include_bytes!("worker.py");

fn digest(name: &str) -> [u8; 32] {
    let hex = std::env::var(format!("WATT_{name}_SHA256")).unwrap();
    assert_eq!(hex.len(), 64);
    std::array::from_fn(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap())
}
fn path(name: &str) -> PathBuf {
    PathBuf::from(
        std::env::var_os(format!("WATT_{name}")).unwrap_or_else(|| panic!("missing WATT_{name}")),
    )
}
fn tool(name: &str) -> io::Result<Tool> {
    Tool::open(&path(name), digest(name))
}

fn save(root: &Path, name: &str, data: &[u8]) -> io::Result<()> {
    let path = root.join(name);
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&path)?;
    file.write_all(data)?;
    file.sync_all()?;
    File::open(root)?.sync_all()?;
    assert_eq!(fs::read(path)?, data);
    Ok(())
}
fn scratch(root: &Path, name: &str) -> io::Result<PathBuf> {
    let dir = root.join(name);
    fs::DirBuilder::new().mode(0o700).create(&dir)?;
    admission::checked_private_root(&dir)?;
    Ok(dir)
}

// Only this operator fixture accepts the two fixed test actions. No launcher
// or arguments come from build clients. The on-disk instructions are in a
// fresh controller-owned directory, outside any user project.
fn gate() -> io::Result<()> {
    let mut channel = operator_gate(Duration::from_secs(20))?;
    let cwd = std::env::current_dir()?;
    let python = PathBuf::from(fs::read_to_string("python")?);
    let pin: [u8; 32] = fs::read("python.sha256")?.try_into().unwrap();
    let _tool = Tool::open(&python, pin)?;
    assert_eq!(fs::read("worker.py")?, WORKER);
    let mut worker = Command::new(python);
    worker
        .env_clear()
        .args(["-IB", "worker.py"])
        .arg(&cwd)
        .stdin(Stdio::null());
    match fs::read_to_string("action")?.as_str() {
        "a" => {
            let child = worker
                .arg("direct")
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()?;
            let pid = child.id();
            let output = child.wait_with_output()?;
            assert_eq!(output.status.code(), Some(0));
            assert!(output.stderr.is_empty());
            let descendant = std::str::from_utf8(&output.stdout)
                .unwrap()
                .trim()
                .parse::<u32>()
                .unwrap();
            save(
                &cwd,
                "direct.json",
                &serde_json::to_vec(
                    &json!({"pid":pid,"status":0,"stdout_eof":true,"stderr_eof":true,"descendant":descendant}),
                )?,
            )?;
            channel.write_all(b"A")?;
            // Keep the gate observable after the successful direct exit.
            // systemd terminates this gate during exact retirement.
            let mut byte = [0];
            assert_eq!(channel.read(&mut byte)?, 0);
        }
        "b" => {
            let mut child = worker
                .arg("b")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()?;
            channel.write_all(b"B")?;
            let _ = child.wait()?;
        }
        _ => panic!("unknown fixture action"),
    }
    Ok(())
}

struct Approval {
    root: PathBuf,
    binding: JobBinding,
    journal: journal::Journal,
    unit: Option<String>,
}
impl Approval {
    // Fixture-specific authorization. This uses the existing physical-host
    // lease and bounded fixture inputs. It cannot certify a volume quota.
    fn check(&self) -> io::Result<()> {
        assert_eq!(std::env::var("WATT_SUPERVISOR_PROOF").unwrap(), "1");
        admission::checked_private_root(&self.root)?;
        for name in ["direct.json", "descendant.json", "sibling.json"] {
            assert!(!self.root.join(name).try_exists()?);
        }
        Ok(())
    }
}
impl Authorization for Approval {
    fn record_running(&mut self, prepared: &Prepared) -> io::Result<()> {
        self.check()?;
        assert_eq!(prepared.binding(), self.binding);
        assert!(self.unit.is_none());
        save(&self.root, "unit", prepared.unit().as_bytes())?;
        save(&self.root, "plan", &serde_json::to_vec(&prepared.plan())?)?;
        self.journal.running("probe", self.binding)?;
        self.unit = Some(prepared.unit().to_owned());
        Ok(())
    }
    fn bind_leaf(&mut self, identity: &LeafIdentity) -> io::Result<()> {
        self.check()?;
        assert_eq!(self.unit.as_deref(), Some(identity.unit.as_str()));
        assert_eq!(self.binding, identity.binding);
        assert_eq!(
            fs::read(self.root.join("plan"))?,
            serde_json::to_vec(&identity.plan)?
        );
        assert_eq!(
            self.journal.record("probe", self.binding)?.state,
            journal::State::Running
        );
        save(&self.root, "leaf.json", &serde_json::to_vec(identity)?)
    }
    fn authorize_dispatch(&mut self, identity: &LeafIdentity) -> io::Result<()> {
        self.check()?;
        assert_eq!(
            self.journal.record("probe", self.binding)?.state,
            journal::State::Running
        );
        assert_eq!(fs::read_to_string(self.root.join("unit"))?, identity.unit);
        assert_eq!(
            &serde_json::from_slice::<LeafIdentity>(&fs::read(self.root.join("leaf.json"))?)?,
            identity
        );
        println!(
            "{}",
            json!({"event":"bound-before-dispatch","leaf":identity})
        );
        Ok(())
    }
}

fn wait<T>(mut probe: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(value) = probe() {
            return value;
        }
        assert!(start.elapsed() < CONTROL, "fixture deadline exceeded");
        std::thread::sleep(Duration::from_millis(10));
    }
}
fn record(root: &Path, name: &str) -> Value {
    wait(|| serde_json::from_slice(&fs::read(root.join(name)).ok()?).ok())
}
fn same_process(info: &Value) -> bool {
    let path = format!("/proc/{}/stat", info["pid"]);
    match fs::read_to_string(path) {
        Ok(row) => {
            row.rsplit_once(')')
                .unwrap()
                .1
                .split_ascii_whitespace()
                .nth(19)
                .unwrap()
                == info["start"].as_str().unwrap()
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => false,
        Err(e) => panic!("{e}"),
    }
}
fn alive(info: &Value, leaf: &LeafIdentity) {
    assert!(same_process(info));
    assert_eq!(
        info["cgroup"],
        format!(
            "0::/{}",
            leaf.cgroup
                .strip_prefix("/sys/fs/cgroup")
                .unwrap()
                .display()
        )
    );
    let pid = info["pid"].to_string();
    assert!(fs::read_to_string(leaf.cgroup.join("cgroup.procs"))
        .unwrap()
        .lines()
        .any(|v| v == pid));
    assert!(fs::read_to_string(leaf.cgroup.join("cgroup.events"))
        .unwrap()
        .lines()
        .any(|v| v == "populated 1"));
}

fn build_pin() -> Option<(&'static Path, [u8; 32])> {
    match (
        option_env!("WATT_BUILD_CLI"),
        option_env!("WATT_BUILD_CLI_SHA256"),
    ) {
        (None, None) => None,
        (Some(path), Some(hex)) => {
            assert_eq!(hex.len(), 64);
            Some((
                Path::new(path),
                std::array::from_fn(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap()),
            ))
        }
        _ => panic!("both reviewed build pins are required"),
    }
}

fn snapshot(source: &str) -> String {
    format!(
        "{:x}",
        Sha256::new_with_prefix(b"watt-source-snapshot-v1\0")
            .chain_update(9u64.to_le_bytes())
            .chain_update("main.watt")
            .chain_update(1u64.to_le_bytes())
            .chain_update(9u64.to_le_bytes())
            .chain_update("main.watt")
            .chain_update((source.len() as u64).to_le_bytes())
            .chain_update(Sha256::digest(source))
            .finalize()
    )
}

fn builds(root: &Path, supervisor: &Supervisor, gate: &Tool, worker: &Tool) -> io::Result<()> {
    use std::collections::BTreeMap;
    use std::sync::atomic::AtomicBool;
    // The accepted scalar has exactly one exported function returning 42.
    let controls = [
        (
            "accept",
            r#"(module (func (export "main") (result i32) i32.const 42))"#,
            0,
        ),
        ("reject", "(module (func (result i32) f32.const 0))", 2),
    ];
    for (name, source, exit) in controls {
        let dir = scratch(root, name)?;
        let work = scratch(&dir, "work")?;
        let profiles = scratch(&dir, "profiles")?;
        let input = scratch(&work, "input")?;
        save(&input, "main.watt", source.as_bytes())?;
        let mut journal = journal::Journal::initialize(
            &scratch(&dir, "journal")?,
            Sha256::digest(name).into(),
            journal::Budget {
                bytes: 16384,
                jobs: 1,
            },
        )?;
        let binding = JobBinding {
            generation: journal.allocate_generation()?,
            submission: Sha256::new_with_prefix(b"source\0")
                .chain_update(worker.digest())
                .chain_update(source)
                .finalize()
                .into(),
            ticket: Sha256::new_with_prefix(b"build-ticket\0")
                .chain_update(name)
                .finalize()
                .into(),
        };
        journal.queue("probe", binding)?;
        let mut approval = Approval {
            binding,
            root: dir.clone(),
            journal,
            unit: None,
        };
        let limits = Limits {
            cpu_percent: 50,
            memory_bytes: 512 << 20,
            tasks: 12,
            runtime: Duration::from_secs(60),
            stop: Duration::from_millis(1500),
        };
        let prepared = supervisor.prepare(binding, limits)?;
        let now = Instant::now();
        let snapshot = snapshot(source);
        let build = generation_supervisor::BuildCapture {
            files: 1,
            input_limit: 128,
            snapshot: &snapshot,
            worker,
            entry: Path::new("main.watt"),
            work: &work,
            profiles: &profiles,
            output_limit: 65536,
            deadline: now + Duration::from_secs(50),
            host_limits: &BTreeMap::new(),
        };
        let cancelled = std::sync::Arc::new(AtomicBool::new(false));
        let mut active =
            supervisor.start_build(prepared, gate, &build, &mut approval, &cancelled)?;
        // This is the verified identity held across the durable binding,
        // never a fresh disk read that can fail before the stop request.
        let leaf = active.identity().clone();
        let captured = build.capture(&mut active, &cancelled);
        // Even a capture error is never a substitute for exact retirement.
        let retired = supervisor.retire(&active, &leaf)?;
        let captured = captured?;
        let persisted: LeafIdentity = serde_json::from_slice(&fs::read(dir.join("leaf.json"))?)?;
        assert_eq!(persisted, leaf);
        assert_eq!(captured.identity(), retired.identity());
        assert_eq!(captured.exit_code, exit);
        assert!(captured.stdout.is_empty());
        assert!(fs::read_dir(&profiles)?.next().is_none());
        assert_eq!(fs::read(input.join("main.watt"))?, source.as_bytes());
        assert!(!Path::new(&format!("/proc/{}", captured.child_pid)).try_exists()?);
        if exit == 0 {
            assert_eq!(captured.stderr, b"build cache: bypass (disabled)\n");
            let module = captured.module.as_ref().unwrap();
            assert_eq!(module, &fs::read(work.join("result.wasm"))?);
            assert!(module.starts_with(b"\0asm\x01\0\0\0"));
        } else {
            assert!(!captured.stderr.is_empty());
            assert!(captured.module.is_none());
            assert!(!work.join("result.wasm").try_exists()?);
        }
        save(&dir, "stdout", &captured.stdout)?;
        save(&dir, "stderr", &captured.stderr)?;
        println!(
            "{}",
            json!({"event":"gated-build-retired","case":name,"child_pid":captured.child_pid,
            "exit_code":captured.exit_code,"capture_and_retirement_us":now.elapsed().as_micros(),"retirement_us":retired.elapsed().as_micros(),
            "worker":option_env!("WATT_BUILD_CLI_SHA256"),
            "module":captured.module.map(|bytes|format!("{:x}",Sha256::digest(bytes)))})
        );
    }
    Ok(())
}

fn manager() -> io::Result<Supervisor> {
    Supervisor::connect(
        Trust::CooperativeUserManager,
        tool("SYSTEMCTL")?,
        tool("SYSTEMD_RUN")?,
        CONTROL,
    )
}

fn new_root() -> io::Result<PathBuf> {
    scratch(
        Path::new(&std::env::var_os("HOME").unwrap()),
        &format!(
            "proof-{}",
            fs::read_to_string("/proc/sys/kernel/random/uuid")?.trim()
        ),
    )
}

fn main() -> io::Result<()> {
    if std::env::args().nth(1).as_deref() == Some("--watt-generation-gate") {
        if let Some((worker, digest)) = build_pin() {
            return generation_supervisor::serve_build(worker, digest, Duration::from_secs(60));
        }
        return gate();
    }
    assert_eq!(std::env::var("WATT_SUPERVISOR_PROOF").unwrap(), "1");
    let gate = Tool::open(&std::env::current_exe()?, digest("UNIT"))?;
    if std::env::var_os("WATT_CONTROLLER_LOSS_PROOF").is_some() {
        assert_eq!(std::env::var("WATT_CONTROLLER_LOSS_PROOF").unwrap(), "1");
        let (worker, digest) =
            build_pin().expect("controller loss requires a compile-time CLI pin");
        return loss::run(&gate, &Tool::open(worker, digest)?);
    }
    assert!(std::env::args().nth(1).is_none());
    let manager = manager()?;
    let root = new_root()?;
    if let Some((worker, digest)) = build_pin() {
        return builds(&root, &manager, &gate, &Tool::open(worker, digest)?);
    }
    assert_eq!(<[u8; 32]>::from(Sha256::digest(WORKER)), digest("WORKER"));
    let _python = tool("PYTHON")?;
    let launch = |action: &str| -> io::Result<_> {
        let dir = scratch(&root, action)?;
        save(&dir, "worker.py", WORKER)?;
        save(
            &dir,
            "python",
            path("PYTHON").as_os_str().as_encoded_bytes(),
        )?;
        save(&dir, "python.sha256", &digest("PYTHON"))?;
        save(&dir, "action", action.as_bytes())?;
        let mut journal = journal::Journal::initialize(
            &scratch(&dir, "journal")?,
            Sha256::digest(action).into(),
            journal::Budget {
                bytes: 16384,
                jobs: 1,
            },
        )?;
        let binding = JobBinding {
            generation: journal.allocate_generation()?,
            submission: Sha256::digest(action).into(),
            ticket: Sha256::new_with_prefix(b"ticket")
                .chain_update(action)
                .finalize()
                .into(),
        };
        journal.queue("probe", binding)?;
        let prepared = manager.prepare(
            binding,
            Limits {
                cpu_percent: 50,
                memory_bytes: 64 << 20,
                tasks: 8,
                runtime: Duration::from_secs(25),
                stop: Duration::from_millis(1500),
            },
        )?;
        let mut approval = Approval {
            binding,
            root: dir.clone(),
            journal,
            unit: None,
        };
        let mut active = manager.start(prepared, &gate, &dir, &mut approval)?;
        let mut result = [0];
        active.channel().read_exact(&mut result)?;
        assert_eq!(result, action.to_ascii_uppercase().as_bytes());
        let recorded: LeafIdentity = serde_json::from_slice(&fs::read(dir.join("leaf.json"))?)?;
        assert_eq!(active.identity(), &recorded);
        Ok((active, recorded, dir, approval))
    };
    let (a, first, adir, _a_record) = launch("a")?;
    let (b, second, bdir, _b_record) = launch("b")?;
    let direct = record(&adir, "direct.json");
    let descendant = record(&adir, "descendant.json");
    let sibling = record(&bdir, "sibling.json");
    assert_eq!(direct["status"], 0);
    assert_eq!(direct["stdout_eof"], true);
    assert_eq!(direct["stderr_eof"], true);
    assert_eq!(direct["descendant"], descendant["pid"]);
    assert!(!Path::new(&format!("/proc/{}", direct["pid"])).try_exists()?);
    assert_eq!(descendant["pid"], descendant["pgid"]);
    assert_eq!(descendant["pid"], descendant["sid"]);
    alive(&descendant, &first);
    alive(&sibling, &second);
    println!(
        "{}",
        json!({"event":"direct-reaped","direct":direct,"descendant":descendant,"sibling":sibling})
    );
    let mut wrong = first.clone();
    wrong.invocation = second.invocation.clone();
    assert!(manager.retire(&a, &wrong).is_err());
    wrong = first.clone();
    wrong.inode = second.inode;
    assert!(manager.retire(&a, &wrong).is_err());
    assert!(manager.retire(&a, &second).is_err());
    alive(&descendant, &first);
    alive(&sibling, &second);
    println!(
        "{}",
        json!({"event":"stale-invocation-inode-and-sibling-refused"})
    );
    let retired = manager.retire(&a, &first)?;
    assert_eq!(retired.identity(), &first);
    wait(|| (!same_process(&descendant)).then_some(()));
    alive(&sibling, &second);
    println!(
        "{}",
        json!({"event":"retired-a","elapsed_us":retired.elapsed().as_micros(),"sibling_live":true})
    );
    let retired = manager.retire(&b, &second)?;
    assert_eq!(retired.identity(), &second);
    wait(|| (!same_process(&sibling)).then_some(()));
    println!(
        "{}",
        json!({"event":"retired-b","elapsed_us":retired.elapsed().as_micros(),"fixture_only":true})
    );
    Ok(())
}
