//! Opt-in Linux operator probe. Compile separately with the locked Rust
//! artifacts listed in README.md. This probe cannot enable journaled work.
#[path = "../../../src/build_jobs/admission.rs"]
pub mod admission;
#[path = "../../../src/build_jobs/generation_supervisor.rs"]
pub mod generation_supervisor;
#[path = "../../../src/build_jobs/journal.rs"]
pub mod journal;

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
        self.journal.running("probe", self.binding)?;
        save(&self.root, "unit", prepared.unit().as_bytes())?;
        self.unit = Some(prepared.unit().to_owned());
        Ok(())
    }
    fn bind_leaf(&mut self, identity: &LeafIdentity) -> io::Result<()> {
        self.check()?;
        assert_eq!(self.unit.as_deref(), Some(identity.unit.as_str()));
        assert_eq!(self.binding, identity.binding);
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

fn main() -> io::Result<()> {
    if std::env::args().nth(1).as_deref() == Some("--watt-generation-gate") {
        return gate();
    }
    assert_eq!(std::env::var("WATT_SUPERVISOR_PROOF").unwrap(), "1");
    assert_eq!(<[u8; 32]>::from(Sha256::digest(WORKER)), digest("WORKER"));
    let gate = Tool::open(&std::env::current_exe()?, digest("UNIT"))?;
    let _python = tool("PYTHON")?;
    let manager = Supervisor::connect(
        Trust::CooperativeUserManager,
        tool("SYSTEMCTL")?,
        tool("SYSTEMD_RUN")?,
        CONTROL,
    )?;
    let root = scratch(
        Path::new(&std::env::var_os("HOME").unwrap()),
        &format!(
            "proof-{}",
            fs::read_to_string("/proc/sys/kernel/random/uuid")?.trim()
        ),
    )?;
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
