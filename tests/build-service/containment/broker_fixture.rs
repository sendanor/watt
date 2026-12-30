//! A separate operator test for a verified storage grant. Refuse missing
//! configuration or evidence before asking the manager to create a worker.
//! The operator alone chooses the original shared ledger and explicit caps.
use super::*;
use crate::build_jobs::{
    broker::{Request, Response},
    generation_supervisor::{self as manager, Supervisor, Tool},
    journal::{self, Journal, State, TerminalStatus},
    Recipe, Status, SupervisedBuild,
};
use sha2::{Digest, Sha256};
use std::env;
use std::sync::atomic::AtomicBool;

#[path = "wire_fixture.rs"]
pub mod wire_fixture;

#[path = "service_cases.rs"]
mod service_cases;

fn tool(name: &str) -> Result<Tool> {
    let path = PathBuf::from(env::var(name)?);
    let digest = env::var(format!("{name}_SHA256"))?;
    ensure!(
        digest.len() == 64 && digest.is_ascii(),
        "expected reviewed tool hash"
    );
    let mut pin = [0; 32];
    for (i, byte) in pin.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&digest[i * 2..i * 2 + 2], 16)?;
    }
    Ok(Tool::open(&path, pin)?)
}

#[derive(Debug, Eq, PartialEq, serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Live {
    job: String,
    receipt: Vec<u8>,
    manifest: Vec<u8>,
    products: std::collections::BTreeMap<String, Vec<u8>>,
}

#[derive(serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Evidence {
    producer: u32,
    config: [u8; 32],
    jobs: Vec<Live>,
}

fn read_all(
    broker: &mut Broker,
    session: &Session,
    job: &str,
) -> Result<(crate::build_jobs::Receipt, Live)> {
    let Response::Result { receipt } = broker.dispatch(
        session,
        Request::Result {
            job: job.to_owned(),
        },
    )?
    else {
        anyhow::bail!("missing job receipt")
    };
    ensure!(receipt.identity.job == job, "wrong receipt job");
    let Response::List {
        job: listed,
        artifacts,
    } = broker.dispatch(
        session,
        Request::List {
            job: job.to_owned(),
        },
    )?
    else {
        anyhow::bail!("missing artifact list")
    };
    ensure!(listed == job, "wrong list job");
    let mut products = std::collections::BTreeMap::new();
    let get = |name: &str, offset| Request::Get {
        job: job.to_owned(),
        artifact: name.to_owned(),
        offset,
        length: 17,
    };
    for item in &artifacts {
        let mut bytes = Vec::new();
        let mut offset = 0;
        while offset < item.length {
            let Response::Get {
                job: actual,
                artifact,
                offset: start,
                bytes: chunk,
            } = broker.dispatch(session, get(item.name, offset))?
            else {
                anyhow::bail!("missing artifact chunk")
            };
            ensure!(
                actual == job
                    && start == offset
                    && artifact == *item
                    && chunk.len() as u64 == 17_u64.min(item.length - offset),
                "chunk binding or length differs"
            );
            bytes.extend_from_slice(&chunk);
            offset += chunk.len() as u64;
        }
        assert!(broker.dispatch(session, get(item.name, offset)).is_err());
        assert_eq!(format!("{:x}", Sha256::digest(&bytes)), item.sha256);
        ensure!(
            products.insert(item.name.into(), bytes).is_none(),
            "duplicate artifact"
        );
    }
    for name in ["stdout", "stderr", "module.wasm"] {
        if !products.contains_key(name) {
            assert!(broker.dispatch(session, get(name, 0)).is_err());
        }
    }
    let live = Live {
        job: job.to_owned(),
        receipt: serde_json::to_vec(&receipt)?,
        manifest: serde_json::to_vec(&artifacts)?,
        products,
    };
    Ok((receipt, live))
}

const WITNESS: &str = "WATT_BROKER_WITNESS ";

fn opt_in() -> Result<()> {
    ensure!(
        env::var("WATT_BROKER_PROOF")? == "1",
        "missing explicit operator approval"
    );
    Ok(())
}

// Provision once in the controller's mount namespace. Neither the live
// broker nor the restart reader may replace a missing or damaged epoch.
pub fn provision() -> Result<()> {
    opt_in()?;
    let plan = config(Path::new(&env::var("WATT_BROKER_PLAN")?))?;
    let admission = &plan.admission;
    ensure!(
        admission.epoch == "0".repeat(32),
        "expected an unprovisioned plan"
    );
    let spec = &admission.budget;
    let budget = Budget {
        cpus: cpus(&spec.cpus)?,
        tasks: spec.tasks,
        memory: spec.memory_bytes,
        disk: spec.disk_bytes,
        jobs: spec.jobs,
    };
    let host = &admission.host;
    let unit = host
        .service_unit
        .as_ref()
        .context("missing capped controller")?;
    unit.check(host, &admission.worker, &budget)?;
    unit.capture(
        host,
        &admission.worker,
        &plan.scratch,
        &plan.profiles,
        &budget,
    )?;
    Pool::initialize_new(&admission.ledger, budget)?;
    Ok(())
}

pub fn produce() -> Result<()> {
    produce_approved(false)
}

fn produce_approved(coverage: bool) -> Result<()> {
    opt_in()?;
    let parent = env::var("WATT_BROKER_PARENT")?.parse::<u32>()?.to_string();
    let status = fs::read_to_string("/proc/self/status")?;
    ensure!(
        status.lines().any(|row| row
            .strip_prefix("PPid:")
            .is_some_and(|p| p.trim() == parent)),
        "producer requires the exact parent proof process"
    );
    if coverage {
        readonly_activation()?;
    }
    exercise(None)
}

const COVERAGE_CASE: &str =
    "build_jobs::server::broker_fixture::broker_coverage_needs_separate_operator_approval";
const ROLE: &str = "WATT_BROKER_COVERAGE_ROLE";

// Ordinary discovery and offline testing never imply authority to create
// a service. The joint runner invokes exactly this case again inside the
// approved capped controller. The standalone proof stays independent.
#[test]
fn broker_coverage_needs_separate_operator_approval() -> Result<()> {
    match env::var(ROLE) {
        Err(env::VarError::NotPresent) => {
            ensure!(
                opt_in().is_err(),
                "unexpected operator approval in ordinary suite"
            );
            assert!(provision().is_err());
            assert!(produce().is_err());
            assert!(run().is_err());
            for saved in [false, true] {
                assert_eq!(dispatch_granted("operator-sealed-cli", saved), !saved);
                assert_eq!(dispatch_granted("operator-sealed-cli-saved", saved), saved);
                assert!(!dispatch_granted("", saved));
            }
            Ok(())
        }
        Ok(role) => {
            opt_in()?;
            ensure!(
                env::var("WATT_GATE")? == env::var("WATT_BUILD_CLI")?,
                "joint proof requires the sealed normal CLI as gate"
            );
            match role.as_str() {
                "provision" => provision(),
                "restart" => restart(true),
                "producer" => produce_approved(true),
                "gate" => exercise_gate(),
                "dispatch" => dispatch_controller(),
                "withdraw" | "abandon" | "recover" => {
                    service_cases::authorize()?;
                    exercise_role(None, Some(&role))
                }
                _ => anyhow::bail!("unknown broker coverage role"),
            }
        }
        Err(error) => Err(error.into()),
    }
}

fn dispatch_granted(grant: &str, saved: bool) -> bool {
    matches!(
        (grant, saved),
        ("operator-sealed-cli", false) | ("operator-sealed-cli-saved", true)
    )
}

fn dispatch_controller() -> Result<()> {
    let parent = env::var("WATT_BROKER_PARENT")?;
    let grant = env::var("WATT_BROKER_DISPATCH")?;
    ensure!(
        parent.parse::<u32>()? > 1
            && fs::read_to_string("/proc/self/status")?
                .lines()
                .any(|row| row
                    .strip_prefix("PPid:")
                    .is_some_and(|p| p.trim() == parent)),
        "dispatch requires approval from the exact parent proof process"
    );
    let path = PathBuf::from(env::var("WATT_BROKER_CONFIG")?);
    ensure!(path.is_absolute(), "expected absolute dispatch config");
    let policy = config(&path)?;
    ensure!(
        dispatch_granted(&grant, policy.saved_test.is_some()),
        "dispatch grant does not match the project recipe"
    );
    let worker = tool("WATT_BUILD_CLI")?;
    let gate = tool("WATT_GATE")?;
    ensure!(
        worker.path() == gate.path()
            && worker.digest() == gate.digest()
            && env::var("WATT_BUILD_CLI_SHA256")? == env::var("WATT_GATE_SHA256")?
            && policy.compiler_sha256 == env::var("WATT_BUILD_CLI_SHA256")?,
        "dispatch requires the same reviewed gate and compiler"
    );
    std::println!("\nWATT_DISPATCH_START {}", std::process::id());
    activation::serve_dispatch(&path, &worker)?;
    std::println!("\nWATT_DISPATCH_STOP {}", std::process::id());
    Ok(())
}

// A stopped transient gate cannot flush counters at normal exit. Exercise
// this side of the protocol independently inside the approved controller.
// No service job is published or retired by this isolated wire check.
fn exercise_gate() -> Result<()> {
    let compiler = tool("WATT_BUILD_CLI")?;
    let timeout = Duration::from_secs(10);
    drop(manager::operator_gate(timeout)?);
    let rejected = manager::operator_gate(timeout).unwrap_err();
    ensure!(
        rejected.to_string() == "no permission to dispatch worker",
        "wrong gate denial"
    );
    let refused = manager::serve_build(compiler.path(), compiler.digest(), timeout).unwrap_err();
    ensure!(
        refused.to_string() == "missing build plan",
        "wrong plan denial"
    );
    manager::serve_build(compiler.path(), compiler.digest(), timeout)?;
    Ok(())
}

pub fn run() -> Result<()> {
    restart(false)
}

// Startup reopens the current executable as a sealed project compiler even
// for a read-only service. Never chmod a Cargo object, run a test image as
// a worker, or change the separately approved worker and gate pins.
fn sealed_reader() -> Result<PathBuf> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let root = env::current_dir()?.join("reader");
    fs::DirBuilder::new().mode(0o700).create(&root)?;
    let service = config(Path::new(&env::var("WATT_BROKER_CONFIG")?))?;
    let admission = &service.admission;
    let floor = admission
        .host
        .service_unit
        .as_ref()
        .and_then(|unit| unit.free_floor_bytes)
        .context("missing cooperative floor")?;
    let reserve = floor
        .checked_add(admission.budget.disk_bytes)
        .context("disk reserve overflow")?;
    let mut source = File::open("/proc/self/exe")?;
    let size = source.metadata()?.len();
    let check = |extra| -> Result<()> {
        let volume = rustix::fs::fstatvfs(File::open(&root)?)?;
        ensure!(
            volume
                .f_bavail
                .checked_mul(volume.f_frsize)
                .context("free space overflow")?
                >= reserve.checked_add(extra).context("image size overflow")?,
            "sealed reader would consume reserved space"
        );
        Ok(())
    };
    check(size)?;
    let image = root.join("unit");
    let mut copy = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&image)?;
    ensure!(
        io::copy(&mut source, &mut copy)? == size,
        "short reader image"
    );
    copy.set_permissions(fs::Permissions::from_mode(0o500))?;
    copy.sync_all()?;
    drop(copy);
    ensure!(
        crate::build_jobs::digest(&image)? == env::var("BROKER_PROOF_SHA256")?,
        "reader differs from the approved Cargo object"
    );
    check(0)?;
    Ok(image)
}

// Exercise production bootstrap and EOF without a manager or any job.
// This separate empty epoch permits no submissions. The live proof below
// retains its original ledger and the operator's ordinary CLI exclusively.
fn readonly_activation() -> Result<()> {
    use serde_json::{json, Value};
    use std::os::unix::fs::DirBuilderExt;
    let root = env::current_dir()?.join("reader");
    let compiler = env::current_exe()?;
    ensure!(compiler == root.join("unit"), "unexpected reader image");
    let path = root.join("config.json");
    let service = PathBuf::from(env::var("WATT_BROKER_CONFIG")?);
    let mut input: Value = serde_json::from_slice(&private_config_bytes(&service)?)?;
    let original = config(&service)?;
    let (_, budget) = original.admission.policy(&original.profiles)?;
    let base = root.join("ledger");
    let pool = Pool::initialize_new(&base, budget)?;
    let ledger = base.join("ledger");
    let initial = fs::read_to_string(&ledger)?;
    let epoch = initial.split('\t').nth(3).context("missing reader epoch")?;
    pool.check_epoch(epoch)?;
    drop(pool);
    for name in [
        "source", "scratch", "profiles", "output", "products", "journal",
    ] {
        fs::DirBuilder::new().mode(0o700).create(root.join(name))?;
    }
    let entry = root.join("source/accept.watt");
    fs::copy(original.source.join("accept.watt"), &entry)?;
    for name in ["source", "scratch", "profiles", "output", "socket"] {
        input[name] = json!(root.join(name));
    }
    input["project"] = json!("reader");
    input["compiler_sha256"] = json!(env::var("BROKER_PROOF_SHA256")?);
    input["admission"]["ledger"] = json!(base);
    input["admission"]["epoch"] = json!(epoch);
    input["grants"] =
        json!({"read":true, "build":false, "cancel":false, "test":false, "pull":false});
    let journal = root.join("journal");
    let products = root.join("products");
    input["durable"] = json!({
        "action":"open", "journal":journal, "journal_bytes":131072, "products":products,
        "systemctl":{"path":env::var("WATT_SYSTEMCTL")?, "sha256":env::var("WATT_SYSTEMCTL_SHA256")?},
        "systemd_run":{"path":env::var("WATT_SYSTEMD_RUN")?, "sha256":env::var("WATT_SYSTEMD_RUN_SHA256")?},
        "cpu_percent":50, "control_ms":6000, "stop_ms":1500, "trust":"cooperative-user-manager"
    });
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;
    serde_json::to_writer(&mut file, &input)?;
    file.sync_all()?;
    drop(file);
    let config = config(&path)?;
    // Enroll once under the original caps and canonical settings. The
    // service must only reopen this exact binding and zero-byte charge.
    {
        let (policy, budget) = config.admission.policy(&config.profiles)?;
        let host = &config.admission.host;
        let unit = host
            .service_unit
            .as_ref()
            .context("missing reader controller")?;
        let settings = config.durable.as_ref().context("missing durable grant")?;
        let digest = Sha256::new_with_prefix(b"watt-local-generation-gate-v1\0")
            .chain_update(serde_json::to_vec(settings)?)
            .finalize();
        let policy = policy
            .service_unit(unit.capture(
                host,
                &config.admission.worker,
                &config.scratch,
                &config.profiles,
                &budget,
            )?)?
            .enforce()?
            .retained_products(products.clone())?
            .bind_activation(digest.into())?;
        let mut project = config.project(compiler)?;
        let store = Journal::initialize(
            &journal,
            policy.journal_binding(&project)?,
            journal::Budget {
                bytes: 131072,
                jobs: config.limits.jobs,
            },
        )?;
        project.attach_durable_queue(&policy, store)?;
        project.restore_durable_history(&policy)?;
    }
    let record = journal.join("journal");
    let history = fs::read(&record)?;
    let enrolled = fs::read(&ledger)?;
    ensure!(
        enrolled.starts_with(b"watt-admission-v4\t") && enrolled.ends_with(b"\t0\n"),
        "reader store was not enrolled empty"
    );
    // The same sealed image and supervisor may not start a direct
    // service on another owner's scratch. No request or worker is needed.
    let mut direct = input;
    direct.as_object_mut().unwrap().remove("durable");
    direct["admission"]["host"]
        .as_object_mut()
        .unwrap()
        .remove("service_unit");
    let probe = root.join("direct.json");
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&probe)?;
    serde_json::to_writer(&mut file, &direct)?;
    file.sync_all()?;
    drop(file);
    let held = claim_scratch(&config.scratch)?;
    let refusal = super::serve(&probe).unwrap_err();
    ensure!(
        refusal.to_string() == "claim private build scratch" && !config.socket.try_exists()?,
        "unexpected direct startup result: {refusal:#}"
    );
    check_empty(&held, &config.scratch)?;
    drop(held);
    super::serve(&path)?;
    ensure!(
        fs::read(&record)? == history
            && fs::read(&ledger)? == enrolled
            && fs::read_dir(products)?.next().is_none()
            && !config.socket.try_exists()?,
        "read-only recovery changed durable state"
    );
    std::println!(
        "\n{}",
        json!({"event":"reader-clean-eof", "pid":std::process::id(),
        "sha256":config.compiler_sha256, "ledger":crate::build_jobs::digest(&ledger)?,
        "journal":crate::build_jobs::digest(&record)?})
    );
    Ok(())
}

fn probe_reader(child: &mut std::process::Child) -> Result<()> {
    use crate::build_jobs::local::Connection;
    let root = env::current_dir()?.join("reader");
    let deadline = Instant::now() + Duration::from_secs(120);
    let config = loop {
        ensure!(
            child.try_wait()?.is_none(),
            "reader exited before activation"
        );
        ensure!(Instant::now() < deadline, "reader activation timed out");
        if fs::symlink_metadata(root.join("socket"))
            .is_ok_and(|m| m.file_type().is_socket() && m.mode() & 0o777 == 0o600)
        {
            break config(&root.join("config.json"))?;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    ensure!(
        !config.grants.build && config.grants.read && config.socket == root.join("socket"),
        "wrong reader authority"
    );
    let client = Connection::open(&config.socket, config.settings())?;
    let error = client
        .send(Request::Submit {
            recipe: Recipe::Build,
            entry: "accept.watt".into(),
        })
        .err()
        .context("read-only activation granted a build")?;
    ensure!(
        error.to_string() == "build operation declined",
        "wrong read-only refusal: {error}"
    );
    std::println!(
        "\n{}",
        serde_json::json!({
            "event":"reader-declined-build", "pid":child.id(), "reader":std::process::id()
        })
    );
    Ok(())
}

fn restart(coverage: bool) -> Result<()> {
    use std::process::{Command, Stdio};
    opt_in()?;
    // The producer first serves only the isolated empty reader in joint
    // coverage. It owns the only live job broker and exits before this
    // process opens the job journal or retained products.
    let image = coverage.then(sealed_reader).transpose()?;
    let mut command = Command::new(
        image
            .as_deref()
            .unwrap_or_else(|| Path::new("/proc/self/exe")),
    );
    if coverage {
        command
            .args(["--exact", COVERAGE_CASE])
            .env(ROLE, "producer");
    } else {
        command.args([
            "--ignored",
            "--exact",
            "supervised_build_producer_on_verified_volume",
        ]);
    }
    let mut child = command
        .args(["--nocapture", "--test-threads=1"])
        .env("WATT_BROKER_PARENT", std::process::id().to_string())
        .stdin(if coverage {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .spawn()?;
    let pid = child.id();
    let probe = coverage.then(|| probe_reader(&mut child)).transpose();
    drop(child.stdin.take());
    let output = child.wait_with_output()?;
    let stdout = std::str::from_utf8(&output.stdout)?;
    std::println!("{stdout}");
    ensure!(
        output.status.success() && pid != std::process::id(),
        "broker producer failed"
    );
    probe?;
    if let Some(image) = image {
        ensure!(
            crate::build_jobs::digest(&image)? == env::var("BROKER_PROOF_SHA256")?,
            "sealed reader changed"
        );
        fs::remove_file(image)?;
    }
    let mut lines = stdout.lines().filter_map(|row| row.strip_prefix(WITNESS));
    let live: Evidence = serde_json::from_str(lines.next().context("missing live evidence")?)?;
    ensure!(
        live.producer == pid && live.jobs.len() == 3 && lines.next().is_none(),
        "wrong or duplicate live witness"
    );
    ensure!(
        !Path::new(&format!("/proc/{pid}")).try_exists()?,
        "producer still visible after wait"
    );
    std::println!(
        "\nWATT_BROKER_REAP {}",
        serde_json::json!({
            "producer":pid, "reader":std::process::id(), "exit":output.status.code()
        })
    );
    exercise(Some(live))
}

fn exercise(prior: Option<Evidence>) -> Result<()> {
    exercise_role(prior, None)
}

fn exercise_role(prior: Option<Evidence>, role: Option<&str>) -> Result<()> {
    let module_pin = env::var("WATT_BROKER_MODULE_SHA256")?;
    ensure!(
        module_pin.len() == 64
            && module_pin
                .bytes()
                .all(|c| c.is_ascii_digit() || matches!(c, b'a'..=b'f')),
        "missing reference module pin"
    );
    let path = PathBuf::from(env::var("WATT_BROKER_CONFIG")?);
    let original = private_config_bytes(&path)?;
    let mut json = serde_json::Deserializer::from_slice(&original);
    let config: Config = object(&mut json)?;
    json.end()?;
    let worker = tool("WATT_BUILD_CLI")?;
    let gate = tool("WATT_GATE")?;
    config.paths(&path, worker.path())?;
    ensure!(
        config.grants.build
            && config.grants.read
            && config.grants.cancel
            && !config.grants.test
            && !config.grants.pull
            && config.immutable_source
            && config.saved_test.is_none()
            && config.limits.jobs >= 3
            && config.limits.time_ms >= 60_000
            && config.limits.output_bytes == 65536
            && config.admission.host.tasks >= 4,
        "expected a private, immutable, build-only proof project"
    );
    let host = &config.admission.host;
    let unit = host
        .service_unit
        .as_ref()
        .context("missing capped controller and volume")?;
    let worker_policy = &config.admission.worker;
    let (policy, budget) = config.admission.policy(&config.profiles)?;
    let policy = policy
        .service_unit(unit.capture(
            host,
            worker_policy,
            &config.scratch,
            &config.profiles,
            &budget,
        )?)?
        .enforce()?;
    let products = PathBuf::from(env::var("WATT_BROKER_PRODUCTS")?);
    let policy = if prior.is_some() || matches!(role, Some("abandon" | "recover")) {
        policy.open_retained_products(products)?
    } else {
        policy.retained_products(products)?
    };
    let claim = |path: &Path| {
        if role == Some("recover") {
            service_cases::claim_unsettled(path)
        } else {
            claim_scratch(path)
        }
    };
    let scratch = claim(&config.scratch)?;
    let profiles = claim(&config.profiles)?;
    let make = || {
        Project::open_reserved(
            config.project.clone(),
            config.source.clone(),
            config.scratch.clone(),
            config.output.clone(),
            config.limits()?,
            worker.path().to_owned(),
            &config.compiler_sha256,
        )
    };
    let journal_root = PathBuf::from(env::var("WATT_BROKER_JOURNAL")?);
    checked_private_root(&journal_root)?;
    policy.journal_separate(&journal_root)?;
    for item in [
        config.source.as_path(),
        &config.output,
        &config.scratch,
        worker.path(),
        gate.path(),
        &config.socket,
        &path,
    ] {
        ensure!(
            !item.starts_with(&journal_root)
                && !journal_root.starts_with(item)
                && !item.starts_with(policy.retained_root()?)
                && !policy.retained_root()?.starts_with(item),
            "journal or product store path overlaps operator inputs"
        );
    }
    let mount = fd_mount_id(&pin_path(&config.scratch)?)?;
    ensure!(
        fd_mount_id(&pin_path(&journal_root)?)? == mount,
        "journal outside approved volume"
    );
    let verify = || -> Result<()> {
        ensure!(
            env::var("WATT_BROKER_PROOF")? == "1" && private_config_bytes(&path)? == original,
            "operator grant changed"
        );
        let volume = rustix::fs::fstatvfs(&scratch)?;
        let within_grant = match (unit.volume_bytes, unit.free_floor_bytes) {
            (Some(cap), None) => volume
                .f_blocks
                .checked_mul(volume.f_frsize)
                .is_some_and(|total| total > 0 && total <= cap),
            (None, Some(floor)) if floor > 0 => {
                let need = floor
                    .checked_add(budget.disk)
                    .context("storage reserve overflow")?;
                host.scratch_available_bytes >= budget.disk
                    && volume
                        .f_bavail
                        .checked_mul(volume.f_frsize)
                        .is_some_and(|free| free >= need)
            }
            _ => false,
        };
        ensure!(
            within_grant && fd_mount_id(&pin_path(&config.scratch)?)? == mount,
            "storage grant no longer satisfied"
        );
        Ok(())
    };
    verify()?;
    let mut project = make()?;
    let accept = project.capture(Path::new("accept.watt"))?;
    let reject = project.capture(Path::new("reject.watt"))?;
    assert_eq!(
        accept.files["accept.watt"],
        br#"(module (func (export "main") (result i32) i32.const 42))"#
    );
    assert_eq!(
        reject.files["reject.watt"],
        b"(module (func (result i32) f32.const 0))"
    );
    let binding = policy.journal_binding(&project)?;
    let limit = journal::Budget {
        bytes: 131072,
        jobs: 3,
    };
    if let Some(role) = role {
        let limits = manager::Limits {
            cpu_percent: 50,
            memory_bytes: worker_policy.memory_bytes,
            tasks: host.tasks,
            runtime: Duration::from_secs(60),
            stop: Duration::from_millis(1500),
        };
        let case = service_cases::Case {
            config: &config,
            policy: &policy,
            worker: &worker,
            gate: &gate,
            limits,
            journal: &journal_root,
            capacity: limit,
            reference: &module_pin,
            verify: &verify,
            budget: &budget,
        };
        case.run(role, project)?;
        verify()?;
        check_empty(&scratch, &config.scratch)?;
        check_empty(&profiles, &config.profiles)?;
        return Ok(());
    }
    let config_hash: [u8; 32] = Sha256::digest(&original).into();
    let (observed, old) = if let Some(prior) = prior {
        ensure!(
            prior.config == config_hash,
            "service configuration changed across restart"
        );
        (prior, None)
    } else {
        ensure!(
            fs::read_dir(policy.retained_root()?)?.next().is_none(),
            "proof needs a fresh retained store"
        );
        let manager = Supervisor::connect(
            manager::Trust::CooperativeUserManager,
            tool("WATT_SYSTEMCTL")?,
            tool("WATT_SYSTEMD_RUN")?,
            Duration::from_secs(6),
        )?;
        project
            .attach_durable_queue(&policy, Journal::initialize(&journal_root, binding, limit)?)?;
        let mut broker = Broker::new(1, 2)?;
        let session = session(&mut broker, &config, project)?;
        let mut jobs = Vec::new();
        for (input, outcome) in [
            (&accept, Status::Cancelled),
            (&accept, Status::Succeeded),
            (&reject, Status::Failed),
        ] {
            let cancelled = std::sync::Arc::new(AtomicBool::new(false));
            verify()?;
            let entry = &input.entry;
            let identity = broker.submit_checked(
                &session,
                Recipe::Build,
                Path::new(entry),
                &policy,
                None,
                |id| {
                    ensure!(
                        id.snapshot == input.digest && id.entry == input.entry,
                        "wrong submitted snapshot"
                    );
                    verify()
                },
            )?;
            let job = &identity.job;
            if outcome == Status::Cancelled {
                assert!(matches!(
                    broker.dispatch(&session, Request::Cancel { job: job.clone() })?,
                    Response::Cancel {
                        status: Status::Cancelled,
                        ..
                    }
                ));
            } else {
                let mut authorize = |observed: &crate::build_jobs::Identity| -> Result<()> {
                    ensure!(
                        serde_json::to_vec(observed)? == serde_json::to_vec(&identity)?,
                        "submitted job changed"
                    );
                    ensure!(
                        snapshot::capture(
                            &config.source,
                            Path::new(entry),
                            config.limits.files,
                            config.limits.input_bytes
                        )? == *input,
                        "operator snapshot changed"
                    );
                    verify()
                };
                let mut run = SupervisedBuild {
                    policy: &policy,
                    supervisor: &manager,
                    worker: &worker,
                    gate: &gate,
                    limits: manager::Limits {
                        cpu_percent: 50,
                        memory_bytes: worker_policy.memory_bytes,
                        tasks: host.tasks,
                        runtime: Duration::from_secs(60),
                        stop: Duration::from_millis(1500),
                    },
                    cancelled: &cancelled,
                    check_grant_and_quota: &mut authorize,
                };
                if outcome == Status::Succeeded {
                    // Neither temporary resource pressure nor a contended ledger
                    // may consume this ticket or start a generation. Retry the
                    // same queued job below with a fresh host observation.
                    let ledger = config.admission.ledger.join("ledger");
                    let ticket = fs::read(&ledger)?;
                    let history = fs::read(journal_root.join("journal"))?;
                    let mut busy = host.available(&budget, &config.scratch)?;
                    busy.tasks = 0;
                    assert!(!broker.run_supervised_build(&session, job, &busy, &mut run)?);
                    let available = host.available(&budget, &config.scratch)?;
                    let lock = File::open(config.admission.ledger.join("gate"))?;
                    lock.try_lock()?;
                    let error = broker
                        .run_supervised_build(&session, job, &available, &mut run)
                        .unwrap_err();
                    drop(lock);
                    let error = error.downcast_ref::<io::Error>().unwrap();
                    assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
                    assert_eq!(error.to_string(), "admission transaction lock busy");
                    assert_eq!(fs::read(&ledger)?, ticket);
                    assert_eq!(fs::read(journal_root.join("journal"))?, history);
                    assert!(matches!(
                        broker.dispatch(&session, Request::Status { job: job.clone() })?,
                        Response::Status {
                            status: Status::Queued,
                            ..
                        }
                    ));
                }
                ensure!(
                    broker.run_supervised_build(
                        &session,
                        job,
                        &host.available(&budget, &config.scratch)?,
                        &mut run
                    )?,
                    "worker unavailable under the actual host reservation"
                );
            }
            let (receipt, live) = read_all(&mut broker, &session, job)?;
            assert_eq!(receipt.status, outcome);
            assert!(receipt.queued_for.is_some());
            assert_eq!(
                serde_json::to_vec(&receipt.identity)?,
                serde_json::to_vec(&identity)?
            );
            if outcome == Status::Succeeded {
                assert_eq!(live.products.len(), 2);
                assert_eq!(
                    format!("{:x}", Sha256::digest(&live.products["module.wasm"])),
                    module_pin
                );
                assert_eq!(live.products["stderr"], b"build cache: bypass (disabled)\n");
            } else if outcome == Status::Failed {
                assert_eq!(live.products.len(), 1);
                assert!(!live.products["stderr"].is_empty());
            } else {
                assert!(receipt.elapsed.is_zero());
                assert!(live.products.is_empty());
            }
            assert_eq!(
                receipt.exit_code,
                match outcome {
                    Status::Cancelled => None,
                    Status::Succeeded => Some(0),
                    Status::Failed => Some(2),
                    _ => unreachable!(),
                }
            );
            ensure!(
                !config.scratch.join(job).try_exists()?
                    && !config.profiles.join(job).try_exists()?,
                "scratch or empty profile directory survived confirmed release"
            );
            jobs.push(live);
        }
        drop(broker);
        (
            Evidence {
                producer: std::process::id(),
                config: config_hash,
                jobs,
            },
            Some(session),
        )
    };
    check_empty(&scratch, &config.scratch)?;
    check_empty(&profiles, &config.profiles)?;
    verify()?;
    let journal = Journal::open(&journal_root, binding, limit)?;
    let records = journal.records()?;
    assert_eq!(records.len(), 3);
    assert!(matches!(
        records[0].state,
        State::Terminal {
            status: TerminalStatus::Cancelled,
            ..
        }
    ));
    for (record, expected) in records[1..]
        .iter()
        .zip([TerminalStatus::Succeeded, TerminalStatus::Failed])
    {
        let State::WorkerTerminal {
            leaf,
            evidence: Some(evidence),
            status,
            child_pid,
            ..
        } = &record.state
        else {
            anyhow::bail!("missing supervised retirement")
        };
        assert_eq!(*status, expected);
        assert_eq!(leaf.binding, record.binding);
        assert_eq!(evidence.worker.seal.binding, record.binding);
        assert_eq!(Some(evidence.worker.seal.plan), leaf.plan);
        assert_eq!(
            evidence.captured,
            Some((
                *child_pid,
                if expected == TerminalStatus::Succeeded {
                    0
                } else {
                    2
                }
            ))
        );
        assert!(leaf.cgroup.is_absolute());
        assert!(leaf.plan.is_some());
        assert_ne!(*child_pid, leaf.main_pid);
        assert!(!Path::new(&format!("/proc/{child_pid}")).try_exists()?);
        assert!(!Path::new(&format!("/proc/{}", leaf.main_pid)).try_exists()?);
        assert!(!config.profiles.join(&record.job).try_exists()?);
        std::println!(
            "{}",
            serde_json::json!({"event":"retired", "leaf":leaf, "child":child_pid, "status":status})
        );
    }
    ensure!(
        records
            .iter()
            .map(|r| &r.job)
            .eq(observed.jobs.iter().map(|r| &r.job)),
        "wrong durable job inventory"
    );
    let restore = || -> Result<Project> {
        let mut next = make()?;
        next.attach_durable_queue(&policy, Journal::open(&journal_root, binding, limit)?)?;
        next.restore_durable_history(&policy)?;
        Ok(next)
    };
    if old.is_none() {
        // Replace a single sealed generation with equal bytes under a new
        // directory inode in our private store. Retain the original intact.
        use std::os::unix::fs::DirBuilderExt;
        let store = policy.retained_root()?;
        let root = store.join(format!("receipt-{}", records[1].job));
        // A negative control must never become an uncharged extra product.
        // Keep both the original and the refused copy outside the store
        // whenever they do not occupy the one authorized generation path.
        let parent = store.parent().context("missing proof parent")?;
        let owner = checked_private_root(parent)?;
        let control = parent.join("broker-control");
        ensure!(
            fd_mount_id(&pin_path(parent)?)? == mount && !control.starts_with(store),
            "expected a private sibling on the admission mount"
        );
        fs::DirBuilder::new().mode(0o700).create(&control)?;
        policy.journal_separate(&control)?;
        let saved = control.join("original");
        let copy = control.join("denied-copy");
        drop(journal);
        fs::rename(&root, &saved)?;
        fs::DirBuilder::new().mode(0o700).create(&root)?;
        for name in ["module.wasm", "stderr"] {
            fs::copy(saved.join(name), root.join(name))?;
            assert_eq!(fs::read(root.join(name))?, observed.jobs[1].products[name]);
        }
        let rejected = restore().err();
        fs::rename(&root, &copy)?;
        fs::rename(saved, &root)?;
        ensure!(
            checked_private_root(parent)? == owner,
            "proof parent changed"
        );
        File::open(store)?.sync_all()?;
        File::open(control)?.sync_all()?;
        File::open(parent)?.sync_all()?;
        ensure!(
            rejected.is_some_and(|e| e
                .to_string()
                .contains("retained product directory replaced")),
            "wrong retained generation did not trigger an identity refusal"
        );
    } else {
        drop(journal);
    }
    let restarted = restore()?;
    let mut fresh = Broker::new(1, 1)?;
    fresh.register(restarted)?;
    let reader = fresh.authorize(
        &config.project,
        Grants {
            read: true,
            test: false,
            build: false,
            cancel: false,
        },
    )?;
    let mut recovered = Vec::new();
    for live in &observed.jobs {
        let job = &live.job;
        if let Some(session) = &old {
            assert!(fresh
                .dispatch(session, Request::Result { job: job.clone() })
                .is_err());
        }
        let (receipt, found) = read_all(&mut fresh, &reader, job)?;
        assert_eq!(&found, live);
        std::println!(
            "{}",
            serde_json::json!({
                "event": "restored-bytes-match",
                "reader":std::process::id(),
                "job":job,
                "sha256":format!("{:x}", Sha256::digest(serde_json::to_vec(&found)?)),
            })
        );
        assert!(fresh
            .dispatch(
                &reader,
                Request::Pull {
                    job: job.clone(),
                    artifact: "module.wasm".into(),
                    destination: "stale.wasm".into(),
                }
            )
            .is_err());
        std::println!("{}", serde_json::to_string(&receipt)?);
        recovered.push(found);
    }
    verify()?;
    assert!(!config.output.join("stale.wasm").try_exists()?);
    drop(fresh);
    check_empty(&scratch, &config.scratch)?;
    check_empty(&profiles, &config.profiles)?;
    if old.is_some() {
        std::println!("\n{WITNESS}{}", serde_json::to_string(&observed)?);
    } else {
        // The second byte witness comes from fresh Result/List/Get requests.
        std::println!(
            "\nWATT_BROKER_RESTART {}",
            serde_json::to_string(&Evidence {
                producer: observed.producer,
                config: config_hash,
                jobs: recovered,
            })?
        );
        std::println!(
            "{}",
            serde_json::json!({"event":"restored", "producer":observed.producer, "reader":std::process::id()})
        );
    }
    Ok(())
}
