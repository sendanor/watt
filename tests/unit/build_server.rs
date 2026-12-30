use super::*;
use crate::build_jobs::{
    admission::Claim, broker::Request, digest, local::Connection, Recipe, Scratch,
};
use serde_json::{json, Value};
use std::io::Write;
use std::os::unix::fs::{symlink, DirBuilderExt, PermissionsExt};
use std::time::{SystemTime, UNIX_EPOCH};

pub(super) fn fixture() -> Result<(Scratch, Value)> {
    let home = PathBuf::from(std::env::var_os("HOME").context("private HOME")?).canonicalize()?;
    let path = home.join(format!(
        "watt-server-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    fs::DirBuilder::new().mode(0o700).create(&path)?;
    let root = Scratch(path.clone());
    for name in ["source", "scratch", "output", "profiles"] {
        fs::DirBuilder::new().mode(0o700).create(path.join(name))?;
    }
    let config = json!({
        "project": "demo", "source": path.join("source"),
        "scratch": path.join("scratch"), "output": path.join("output"),
        "profiles": path.join("profiles"), "socket": path.join("service"),
        "compiler_sha256": "0".repeat(64), "immutable_source": false,
        "grants": {"build": true, "test": false, "read": true, "cancel": false, "pull": false},
        "limits": {"files": 4, "input_bytes": 4096, "output_bytes": 4096, "time_ms": 20000, "jobs": 2},
        "transport": {"message_bytes": 8192, "clients": 2, "timeout_ms": 5000},
        "admission": {
            "ledger": path.join("ledger"), "epoch": "0".repeat(32),
            "budget": {"cpus":[0], "memory_bytes":100, "disk_bytes":100, "tasks":16, "jobs":1},
            "worker": {"cpus":[0], "memory_bytes":40, "disk_bytes":40},
            "host": {
                "cgroup_root": "/sys/fs/cgroup", "memory_floor": 1, "pid_floor": 1,
                "pid_headroom": 16, "scratch_available_bytes": 100, "tasks": 8,
                "pressure": {"cpu": 2000, "memory": 50, "io": 500}
            }
        }
    });
    Ok((root, config))
}

#[test]
fn operator_policy_is_private_explicit_and_never_issued_by_a_request() -> Result<()> {
    let (root, mut json) = fixture()?;
    let path = root.0.join("service.json");
    let bytes = serde_json::to_vec(&json)?;
    fs::write(&path, &bytes)?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
    let mut c = config(&path)?;
    assert_eq!(c.limits()?.jobs, 2);
    assert!(!c.grants.pull);
    assert!(c.admission.policy(&c.profiles).is_err());
    assert!(!c.admission.ledger.exists());
    c.limits.files = 0;
    assert!(c.limits().is_err());
    c.limits.files = 1;
    let fake = root.0.join("fake");
    fs::write(&fake, b"fake compiler")?;
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o500))?;
    c.compiler_sha256 = digest(&fake)?;
    assert!(c.project(fake.clone()).is_err());
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&c.admission.ledger)?;
    c.paths(&path, &fake)?;
    // The operator document pins the wrong compiler. Admission must fail
    // before claiming scratch or starting a listener.
    assert!(serve(&path).is_err());
    assert!(!c.socket.try_exists()?);
    assert!(fs::read_dir(&c.scratch)?.next().is_none());
    c.socket = c.source.join("socket");
    assert!(c.paths(&path, &fake).is_err());
    let link = root.0.join("link");
    symlink(&path, &link)?;
    assert!(config(&link).is_err());
    fs::hard_link(&path, root.0.join("other"))?;
    assert!(config(&path).is_err());
    fs::remove_file(root.0.join("other"))?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o640))?;
    assert!(config(&path).is_err());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
    json["grants"]["executor"] = json!("foreign");
    fs::write(&path, serde_json::to_vec(&json)?)?;
    assert!(config(&path).is_err());
    json["grants"].as_object_mut().unwrap().remove("executor");
    json["grants"].as_object_mut().unwrap().remove("read");
    fs::write(&path, serde_json::to_vec(&json)?)?;
    assert!(config(&path).is_err());
    Ok(())
}

#[test]
fn operator_policy_requires_objects_and_keeps_cpu_arrays() -> Result<()> {
    let (root, value) = fixture()?;
    let path = root.0.join("service.json");
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;
    fs::write(&path, serde_json::to_vec(&value)?)?;
    let parsed = config(&path)?;
    assert_eq!(parsed.admission.budget.cpus, [0]);
    assert_eq!(parsed.admission.worker.cpus, [0]);

    // Each array uses the struct's field order and the otherwise valid
    // values, so rejection tests the JSON shape rather than the contents.
    for (pointer, fields) in [
        (
            "",
            &[
                "project",
                "source",
                "scratch",
                "output",
                "profiles",
                "socket",
                "compiler_sha256",
                "immutable_source",
                "grants",
                "limits",
                "transport",
                "admission",
            ][..],
        ),
        ("/grants", &["build", "test", "read", "cancel", "pull"][..]),
        (
            "/limits",
            &["files", "input_bytes", "output_bytes", "time_ms", "jobs"][..],
        ),
        (
            "/transport",
            &["message_bytes", "clients", "timeout_ms"][..],
        ),
        (
            "/admission",
            &["ledger", "epoch", "budget", "worker", "host"][..],
        ),
        (
            "/admission/budget",
            &["cpus", "memory_bytes", "disk_bytes", "tasks", "jobs"][..],
        ),
        (
            "/admission/worker",
            &["cpus", "memory_bytes", "disk_bytes"][..],
        ),
        (
            "/admission/host",
            &[
                "cgroup_root",
                "memory_floor",
                "pid_floor",
                "pid_headroom",
                "scratch_available_bytes",
                "tasks",
                "pressure",
            ][..],
        ),
        ("/admission/host/pressure", &["cpu", "memory", "io"][..]),
    ] {
        let mut malformed = value.clone();
        let slot = malformed.pointer_mut(pointer).context("fixture object")?;
        let values = fields
            .iter()
            .map(|name| slot.get(*name).expect("fixture key").clone())
            .collect();
        *slot = Value::Array(values);
        fs::write(&path, serde_json::to_vec(&malformed)?)?;
        let Err(error) = config(&path) else {
            panic!("accepted positional policy at {pointer:?}")
        };
        assert!(
            format!("{error:#}").contains("invalid build service configuration"),
            "{error:#}"
        );
    }

    let text = serde_json::to_string(&value)?;
    let duplicate = text.replacen("\"build\":true", "\"build\":true,\"build\":false", 1);
    assert_ne!(duplicate, text);
    fs::write(&path, duplicate)?;
    let Err(error) = config(&path) else {
        panic!("accepted duplicate grant")
    };
    assert!(
        format!("{error:#}").contains("duplicate field `build`"),
        "{error:#}"
    );
    Ok(())
}

#[test]
fn supervisor_eof_is_distinct_from_unexpected_input_and_busy_scratch() -> Result<()> {
    let (read, mut writer) = io::pipe()?;
    assert!(supervisor(&writer).is_err());
    let mut write_only = File::from(std::os::fd::OwnedFd::from(writer.try_clone()?));
    assert_eq!(
        connected(&mut write_only)
            .unwrap_err()
            .downcast_ref::<io::Error>()
            .unwrap()
            .raw_os_error(),
        Some(rustix::io::Errno::BADF.raw_os_error())
    );
    // EOF requires closing every writer, including the invalid-read control.
    drop(write_only);
    let mut control = supervisor(read)?;
    assert!(connected(&mut control)?);
    writer.write_all(b"x")?;
    assert!(connected(&mut control).is_err());
    drop(writer);
    assert!(!connected(&mut control)?);

    let (root, _) = fixture()?;
    let path = root.0.join("scratch");
    let claim = claim_scratch(&path)?;
    assert!(claim_scratch(&path).is_err());
    fs::write(path.join("pending"), b"keep")?;
    assert!(check_empty(&claim, &path).is_err());
    drop(claim);
    assert!(claim_scratch(&path).is_err());
    assert_eq!(fs::read(path.join("pending"))?, b"keep");
    Ok(())
}

#[test]
fn supervisor_disconnect_reaps_a_blocked_reserved_job_and_releases_the_ledger() -> Result<()> {
    let (root, value) = fixture()?;
    let mut c: Config = serde_json::from_value(value)?;
    let base = &root.0;
    let compiler = base.join("compiler");
    // No fabricated verdict. The sole child waits on the FIFO until the
    // supervisor closes its pipe. No shell descendant keeps a reader alive.
    ensure!(
        std::process::Command::new("mkfifo")
            .arg(base.join("gate"))
            .status()?
            .success(),
        "test barrier"
    );
    fs::write(
        &compiler,
        r#"#!/bin/sh
set -eu
[ "$*" = "build ./app.watt --root . --no-cache -o ../result.wasm" ]
IFS= read -r source < "$2"
[ "$source" = "(module)" ]
printf ready > ../../../ready
IFS= read -r line < ../../../gate
exit 1
"#,
    )?;
    fs::set_permissions(&compiler, fs::Permissions::from_mode(0o500))?;
    let pin = digest(&compiler)?;
    fs::write(c.source.join("app.watt"), "(module)\n")?;
    let project = |c: &Config| {
        Project::open_reserved(
            c.project.clone(),
            c.source.clone(),
            c.scratch.clone(),
            c.output.clone(),
            c.limits()?,
            compiler.clone(),
            &pin,
        )
    };
    let pool = Pool::initialize_new(
        &c.admission.ledger,
        Budget {
            tasks: 16,
            cpus: [0].into(),
            memory: 100,
            disk: 100,
            jobs: 1,
        },
    )?;
    let ledger = fs::read_to_string(c.admission.ledger.join("ledger"))?;
    c.admission.epoch = "wrong".into();
    assert!(c.admission.policy(&c.profiles).is_err());
    c.admission.epoch = ledger
        .split_whitespace()
        .nth(3)
        .context("fixture epoch")?
        .to_owned();
    c.admission.worker.cpus = vec![0, 0];
    assert!(c.admission.policy(&c.profiles).is_err());
    c.admission.worker.cpus = vec![0];
    assert!(c.admission.policy(&base.join("missing-profiles")).is_err());
    let (policy, _) = c.admission.policy(&c.profiles)?;
    assert!(policy.pool().same_epoch(&pool));
    c.grants.pull = true;
    assert!(session(&mut Broker::new(1, 1)?, &c, project(&c)?).is_err());
    c.immutable_source = true;
    session(&mut Broker::new(1, 1)?, &c, project(&c)?)?;
    c.grants.pull = false;
    c.immutable_source = false;
    let available = || Available {
        tasks: 16,
        cpus: [0].into(),
        memory: 100,
        disk: 100,
    };
    // Loss of the socket is a service failure, not a transient host sample.
    let stopped = run(
        &c,
        project(&c)?,
        &policy,
        || Ok(available()),
        || {
            fs::remove_file(&c.socket)?;
            Ok(true)
        },
    )
    .unwrap_err();
    assert_eq!(
        stopped.downcast_ref::<io::Error>().map(|err| err.kind()),
        Some(io::ErrorKind::NotFound)
    );
    assert!(!c.socket.try_exists()?);

    let (read, writer) = io::pipe()?;
    let mut writer = Some(writer);
    let mut control = supervisor(read)?;
    let mut observed = 0;
    let mut missing_samples = 0;
    let end = Instant::now() + Duration::from_secs(8);
    std::thread::scope(|scope| -> Result<()> {
        let mut client = None;
        run(
            &c,
            project(&c)?,
            &policy,
            || {
                // A failed observation can repeat without dropping the
                // client or admitting a worker on stale information.
                if missing_samples < 2 {
                    assert!(!base.join("ready").exists());
                    missing_samples += 1;
                    anyhow::bail!("host counters unavailable");
                }
                observed += 1;
                Ok(available())
            },
            || {
                ensure!(Instant::now() < end, "worker did not reach test barrier");
                if client.is_none() {
                    let conn = Connection::open(&c.socket, c.settings())?;
                    client = Some(scope.spawn(move || {
                        conn.send(Request::Submit {
                            recipe: Recipe::Build,
                            entry: "app.watt".into(),
                        })
                    }));
                }
                if client.as_ref().unwrap().is_finished()
                    && fs::read(base.join("ready")).is_ok_and(|bytes| bytes == b"ready")
                {
                    drop(writer.take());
                }
                connected(&mut control)
            },
        )?;
        // A 20-second job timeout must not pass as prompt shutdown on EOF.
        assert!(Instant::now() < end, "worker outlived the shutdown barrier");
        let reply = client.unwrap().join().unwrap()?;
        assert_eq!(reply["identity"]["compiler_sha256"], pin);
        Ok(())
    })?;
    assert_eq!(missing_samples, 2);
    assert_eq!(observed, 1);
    assert!(writer.is_none());
    assert_eq!(fs::read(base.join("ready"))?, b"ready");
    assert!(!c.socket.try_exists()?);
    assert!(fs::read_dir(&c.scratch)?.next().is_none());
    assert!(fs::read_dir(&c.output)?.next().is_none());

    // A one-ticket ledger admits this claim only after the actual reap.
    let ticket = pool.submit(Claim::isolated(
        [0].into(),
        40,
        40,
        &[(&compiler, &pin)],
        &c.scratch,
        &c.profiles,
    )?)?;
    pool.try_start(ticket, &available())?
        .context("CPU remained reserved")?
        .release()?;
    Ok(())
}

fn saved_test_fixture() -> Result<(Scratch, PathBuf, Value)> {
    let (root, mut policy) = fixture()?;
    let path = root.0.join("service.json");
    fs::write(&path, serde_json::to_vec(&policy)?)?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
    assert!(config(&path)?.saved_pair()?.is_none());

    let source = root.0.join("source");
    for (name, mode) in [("suite.wasm", 0o400), ("target.wasm", 0o500)] {
        let file = source.join(name);
        fs::write(&file, b"\0asm\x01\0\0\0")?;
        fs::set_permissions(&file, fs::Permissions::from_mode(mode))?;
    }
    policy["immutable_source"] = json!(true);
    policy["grants"]["test"] = json!(true);
    policy["limits"]["files"] = json!(2);
    policy["limits"]["input_bytes"] = json!(16);
    policy["saved_test"] = json!({
        "suite": "suite.wasm", "suite_sha256": digest(&source.join("suite.wasm"))?,
        "target": "target.wasm", "target_sha256": digest(&source.join("target.wasm"))?,
    });
    fs::write(&path, serde_json::to_vec(&policy)?)?;
    assert!(config(&path)?.saved_pair()?.is_some());
    Ok((root, path, policy))
}

#[test]
fn saved_test_requires_one_complete_operator_object() -> Result<()> {
    let (_root, path, policy) = saved_test_fixture()?;
    let pair = &policy["saved_test"];
    let mut extra = pair.clone();
    extra["grant"] = json!(true);
    let mut missing = pair.clone();
    missing.as_object_mut().unwrap().remove("target_sha256");
    for bad in [
        Value::Null,
        json!([
            pair["suite"],
            pair["suite_sha256"],
            pair["target"],
            pair["target_sha256"]
        ]),
        extra,
        missing,
    ] {
        let mut candidate = policy.clone();
        candidate["saved_test"] = bad;
        fs::write(&path, serde_json::to_vec(&candidate)?)?;
        assert!(config(&path).is_err());
    }
    let text = policy.to_string();
    for field in [
        format!(r#""saved_test":{pair}"#),
        r#""suite":"suite.wasm""#.to_owned(),
    ] {
        let duplicate = text.replacen(&field, &format!("{field},{field}"), 1);
        assert_ne!(duplicate, text);
        assert_eq!(serde_json::from_str::<Value>(&duplicate)?, policy);
        fs::write(&path, duplicate)?;
        assert!(config(&path).is_err());
    }
    Ok(())
}

#[test]
fn saved_test_checks_grants_limits_names_and_both_pins() -> Result<()> {
    let (_root, path, policy) = saved_test_fixture()?;
    for (key, value) in [
        ("/grants/test", json!(false)),
        ("/immutable_source", json!(false)),
        ("/limits/files", json!(1)),
        ("/limits/input_bytes", json!(15)),
        ("/saved_test/suite", json!("./suite.wasm")),
        ("/saved_test/target", json!("../source/target.wasm")),
        ("/saved_test/target", json!("suite.wasm")),
        ("/saved_test/suite_sha256", json!("0".repeat(64))),
        ("/saved_test/target_sha256", json!("0".repeat(64))),
        (
            "/saved_test/suite_sha256",
            json!(policy["saved_test"]["suite_sha256"]
                .as_str()
                .unwrap()
                .to_ascii_uppercase()),
        ),
    ] {
        let mut candidate = policy.clone();
        *candidate.pointer_mut(key).unwrap() = value;
        fs::write(&path, serde_json::to_vec(&candidate)?)?;
        assert!(config(&path).and_then(|c| c.saved_pair()).is_err(), "{key}");
    }
    Ok(())
}

#[test]
fn saved_test_rechecks_each_private_regular_file() -> Result<()> {
    let (root, path, _) = saved_test_fixture()?;
    let policy = config(&path)?;
    for name in ["suite.wasm", "target.wasm"] {
        let file = root.0.join("source").join(name);
        let saved = root.0.join(name);
        let permissions = fs::metadata(&file)?.permissions();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600))?;
        assert!(policy.saved_pair().is_err());
        fs::set_permissions(&file, permissions)?;
        fs::rename(&file, &saved)?;
        assert!(policy.saved_pair().is_err());
        symlink(&saved, &file)?;
        assert!(policy.saved_pair().is_err());
        fs::remove_file(&file)?;
        fs::hard_link(&saved, &file)?;
        assert!(policy.saved_pair().is_err());
        fs::remove_file(&file)?;
        fs::create_dir(&file)?;
        assert!(policy.saved_pair().is_err());
        fs::remove_dir(&file)?;
        fs::rename(&saved, &file)?;
        assert!(policy.saved_pair()?.is_some());
    }
    Ok(())
}

#[test]
fn queued_saved_pair_replacement_retires_the_original_ticket_without_launch() -> Result<()> {
    use crate::build_jobs::{broker::Response, Status};

    for name in [snapshot::SUITE, snapshot::TARGET] {
        let (root, path, _) = saved_test_fixture()?;
        let c = config(&path)?;
        let compiler = root.0.join("compiler");
        fs::write(&compiler, "#!/bin/sh\nprintf started > ../../../started\n")?;
        fs::set_permissions(&compiler, fs::Permissions::from_mode(0o500))?;
        let mut project = Project::open_reserved(
            c.project.clone(),
            c.source.clone(),
            c.scratch.clone(),
            c.output.clone(),
            c.limits()?,
            compiler.clone(),
            &digest(&compiler)?,
        )?;
        project.saved = c.saved_pair()?.map(std::sync::Arc::new);
        let mut broker = Broker::new(1, 1)?;
        let owner = session(&mut broker, &c, project)?;
        let pool = Pool::initialize_new(
            &c.admission.ledger,
            Budget {
                tasks: 1,
                cpus: [0].into(),
                memory: 40,
                disk: 40,
                jobs: 1,
            },
        )?;
        let policy = Policy::new(pool, [0].into(), 40, 40, c.profiles.clone())?;
        let available = |memory| Available {
            tasks: 1,
            cpus: [0].into(),
            memory,
            disk: 40,
        };
        let submitted = broker.submit_checked(
            &owner,
            Recipe::Test,
            Path::new(snapshot::SUITE),
            &policy,
            None,
            crate::build_jobs::tests::check_submission_reply,
        )?;
        let ledger = c.admission.ledger.join("ledger");
        let parked = fs::read_to_string(&ledger)?;
        let (header, ticket) = parked.split_once('\n').context("missing ledger header")?;
        assert!(ticket.starts_with("1\t0\t"));
        broker.maintain_pending(|| Ok(available(39)))?;
        assert_eq!(fs::read_to_string(&ledger)?, parked);
        assert!(broker.has_pending(&owner)?);
        assert!(c.scratch.join(&submitted.job).is_dir());
        assert!(c.profiles.join(&submitted.job).is_dir());

        // The digest and mode still match. Only the original file was authorized.
        let original = root.0.join(name);
        let input = c.source.join(name);
        fs::rename(&input, &original)?;
        fs::copy(&original, &input)?;
        assert_eq!(digest(&original)?, digest(&input)?);
        assert_ne!(id(&fs::metadata(&original)?), id(&fs::metadata(&input)?));
        assert!(c.saved_pair()?.is_some());
        broker.maintain_pending(|| Ok(available(40)))?;

        // Reading a result can perform maintenance. Check retirement first.
        assert!(!broker.has_pending(&owner)?);
        assert_eq!(fs::read_to_string(&ledger)?, format!("{header}\n"));
        for dir in [&c.scratch, &c.profiles, &c.output] {
            assert!(fs::read_dir(dir)?.next().is_none());
        }
        let Response::Result { receipt } = broker.dispatch(
            &owner,
            Request::Result {
                job: submitted.job.clone(),
            },
        )?
        else {
            anyhow::bail!("expected a terminal saved-test receipt");
        };
        assert_eq!(receipt.identity.job, submitted.job);
        assert_eq!(receipt.identity.snapshot, submitted.snapshot);
        assert_eq!(receipt.status, Status::Failed);
        assert_eq!(
            receipt.error.as_deref(),
            Some("host admission rejected before launch")
        );
        assert!(receipt.queued_for.is_some());
        assert_eq!(receipt.elapsed, Duration::ZERO);
        assert_eq!(receipt.exit_code, None);
        broker.maintain_pending(|| anyhow::bail!("retired ticket observed again"))?;
        assert!(!root.0.join("started").try_exists()?);
    }
    Ok(())
}

#[test]
fn saved_worker_exit_zero_cannot_publish_an_incomplete_inventory() -> Result<()> {
    use crate::build_jobs::Status;
    let (root, path, mut cfg) = saved_test_fixture()?;
    let suite = root.0.join("source/suite.wasm");
    fs::remove_file(&suite)?;
    fs::write(
        &suite,
        wat::parse_str(
            r#"(module
      (func (export "test_x") (result i32) i32.const 1)
      (func (export "test_y") (result i32) i32.const 1))"#,
        )?,
    )?;
    fs::set_permissions(&suite, fs::Permissions::from_mode(0o400))?;
    cfg["limits"]["input_bytes"] = json!(4096);
    cfg["saved_test"]["suite_sha256"] = json!(digest(&suite)?);
    fs::write(&path, serde_json::to_vec(&cfg)?)?;
    let c = config(&path)?;
    // The operator's test double exits successfully but omits the second case.
    let compiler = root.0.join("compiler");
    fs::write(&compiler, "#!/bin/sh\nprintf 'PASS test_x (1)\\n'\n")?;
    fs::set_permissions(&compiler, fs::Permissions::from_mode(0o500))?;
    let mut project = Project::open_reserved(
        c.project.clone(),
        c.source.clone(),
        c.scratch.clone(),
        c.output.clone(),
        c.limits()?,
        compiler.clone(),
        &digest(&compiler)?,
    )?;
    project.saved = c.saved_pair()?.map(std::sync::Arc::new);
    let pool = Pool::initialize_new(
        &c.admission.ledger,
        Budget {
            tasks: 1,
            cpus: [0].into(),
            memory: 40,
            disk: 40,
            jobs: 1,
        },
    )?;
    let policy = Policy::new(pool, [0].into(), 40, 40, c.profiles.clone())?;
    let free = Available {
        tasks: 1,
        cpus: [0].into(),
        memory: 40,
        disk: 40,
    };
    let identity =
        project.submit_reserved(Recipe::Test, Path::new(snapshot::SUITE), &policy, &free)?;
    let receipt = project.result(&identity.job)?;
    assert_eq!(receipt.status, Status::Failed);
    assert_eq!(
        receipt.error.as_deref(),
        Some("saved suite result mismatch")
    );
    assert_eq!(receipt.exit_code, None);
    assert!(project.list(&identity.job)?.is_empty());
    assert!(fs::read_dir(&c.scratch)?.next().is_none());
    Ok(())
}

#[test]
fn operator_service_unit_is_optional_but_requires_named_bounded_ceilings() -> Result<()> {
    let (root, mut value) = fixture()?;
    let path = root.0.join("service.json");
    File::create_new(&path)?.set_permissions(fs::Permissions::from_mode(0o600))?;
    fs::write(&path, serde_json::to_vec(&value)?)?;
    assert!(config(&path)?.admission.host.service_unit.is_none());

    let unit = json!({
        "path": "/sys/fs/cgroup/user.slice/watt.service",
        "cpu_quota_us": 50_000, "cpu_period_us": 100_000,
        "memory_bytes": 64, "swap_bytes": 0, "tasks": 12, "volume_bytes": 64
    });
    let config_at = |unit: Value, value: &mut Value| -> Result<Config> {
        value["admission"]["host"]["service_unit"] = unit;
        fs::write(&path, serde_json::to_vec(value)?)?;
        config(&path)
    };
    let check = |c: &Config| -> Result<()> {
        let host = &c.admission.host;
        let budget = Budget {
            cpus: [0].into(),
            memory: 100,
            disk: 100,
            tasks: 16,
            jobs: 1,
        };
        host.service_unit
            .as_ref()
            .unwrap()
            .check(host, &c.admission.worker, &budget)
    };
    check(&config_at(unit.clone(), &mut value)?)?;
    for malformed in [Value::Null, json!([unit.clone()]), json!({})] {
        assert!(config_at(malformed, &mut value).is_err());
    }
    let mut bad = unit.clone();
    bad["delegate"] = json!(true);
    assert!(config_at(bad, &mut value).is_err());
    for (field, invalid) in [
        ("path", json!("/sys/fs/cgroup/../elsewhere")),
        ("path", json!("/sys/fs/cgroup")),
        ("cpu_quota_us", json!(100_001)),
        ("cpu_period_us", json!(0)),
        ("memory_bytes", json!(40)),
        ("memory_bytes", json!(101)),
        ("swap_bytes", json!(1)),
        ("tasks", json!(8)),
        ("tasks", json!(9)),
        ("tasks", json!(17)),
        ("volume_bytes", json!(39)),
        ("volume_bytes", json!(101)),
    ] {
        let mut bad = unit.clone();
        bad[field] = invalid;
        assert!(check(&config_at(bad, &mut value)?).is_err(), "{field}");
    }
    Ok(())
}

#[test]
fn service_startup_rejects_impossible_configured_headroom_and_floors() -> Result<()> {
    let (_root, json) = fixture()?;
    let mut config: Config = serde_json::from_value(json)?;
    let worker = &config.admission.worker;
    let host = &mut config.admission.host;
    let minimum = host.service_minimum(worker)?;
    assert_eq!((minimum.memory, minimum.tasks, minimum.disk), (41, 10, 40));
    host.pid_headroom = 8;
    assert!(host.service_minimum(worker).is_err());
    host.pid_headroom = 9;
    host.service_minimum(worker)?;
    host.scratch_available_bytes = 39;
    assert!(host.service_minimum(worker).is_err());
    host.scratch_available_bytes = 40;
    host.memory_floor = u64::MAX;
    assert!(host.service_minimum(worker).is_err());
    host.memory_floor = 1;
    host.pid_floor = u64::MAX;
    assert!(host.service_minimum(worker).is_err());
    Ok(())
}

#[test]
fn only_explicit_cooperative_storage_accepts_an_uncapped_volume() -> Result<()> {
    let (_root, mut json) = fixture()?;
    let unit = json!({
        "path": "/sys/fs/cgroup/user.slice/watt.service",
        "cpu_quota_us": 50_000, "cpu_period_us": 100_000,
        "memory_bytes": 64, "swap_bytes": 0, "tasks": 12
    });
    let grant = |base: &Value, extra: Value| -> Result<StorageGrant> {
        let mut candidate = base.clone();
        let mut fields = unit.clone();
        fields
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        candidate["admission"]["host"]["service_unit"] = fields;
        let config: Config = serde_json::from_value(candidate)?;
        let host = &config.admission.host;
        let budget = Budget {
            cpus: [0].into(),
            memory: 100,
            disk: 100,
            tasks: 16,
            jobs: 1,
        };
        let unit = host.service_unit.as_ref().unwrap();
        unit.check(host, &config.admission.worker, &budget)?;
        unit.storage_grant(host, &budget)
    };
    for extra in [
        json!({"volume_bytes":64}),
        json!({"storage":"quota","volume_bytes":64}),
    ] {
        assert_eq!(grant(&json, extra)?, StorageGrant::Quota(64));
    }
    for bad in [
        json!({}),
        json!({"storage":"quota"}),
        json!({"free_floor_bytes":12}),
        json!({"storage":"untrusted","free_floor_bytes":12}),
        json!({"storage":"isolated","free_floor_bytes":12}),
        json!({"storage":null,"volume_bytes":64}),
        json!({"storage":{"trusted-cooperative":null},"free_floor_bytes":12}),
        json!({"storage":"trusted-cooperative"}),
        json!({"storage":"trusted-cooperative","free_floor_bytes":0}),
        json!({"storage":"trusted-cooperative","free_floor_bytes":u64::MAX}),
        json!({"storage":"trusted-cooperative","free_floor_bytes":12,"volume_bytes":null}),
        json!({"storage":"trusted-cooperative","free_floor_bytes":12,"volume_bytes":64}),
        json!({"storage":"quota","volume_bytes":64,"free_floor_bytes":0}),
    ] {
        assert!(grant(&json, bad.clone()).is_err(), "{bad}");
    }
    let approved = json!({"storage":"trusted-cooperative","free_floor_bytes":12});
    assert_eq!(
        grant(&json, approved.clone())?,
        StorageGrant::TrustedCooperative {
            free_floor: 12,
            aggregate: 100
        }
    );
    // The single worker would still fit. The shared ledger would not.
    json["admission"]["host"]["scratch_available_bytes"] = json!(99);
    assert!(grant(&json, approved.clone()).is_err());
    json["admission"]["host"]["scratch_available_bytes"] = json!(100);
    json["admission"]["host"]["tasks"] = json!(12);
    assert!(grant(&json, approved).is_err());
    Ok(())
}

pub(super) fn service_ledger(value: &mut Value) -> Result<()> {
    // Match this test thread's actual affinity without changing it.
    let allowed = rustix::thread::sched_getaffinity(None)?;
    let cpus = (0..rustix::thread::CpuSet::MAX_CPU)
        .filter(|&n| allowed.is_set(n))
        .map(u32::try_from)
        .collect::<Result<BTreeSet<_>, _>>()?;
    let admission = &mut value["admission"];
    admission["budget"]["cpus"] = json!(cpus);
    admission["worker"]["cpus"] = json!(cpus);
    let ledger = PathBuf::from(admission["ledger"].as_str().unwrap());
    Pool::initialize_new(
        &ledger,
        Budget {
            cpus,
            tasks: 16,
            memory: 100,
            disk: 100,
            jobs: 1,
        },
    )?;
    let text = fs::read_to_string(ledger.join("ledger"))?;
    admission["epoch"] = json!(text.split_whitespace().nth(3).context("fixture epoch")?);
    Ok(())
}

#[test]
fn direct_service_refuses_cooperative_and_unverifiable_capacity() -> Result<()> {
    let (root, mut value) = fixture()?;
    service_ledger(&mut value)?;
    let compiler = root.0.join("compiler");
    fs::write(&compiler, b"sealed")?;
    fs::set_permissions(&compiler, fs::Permissions::from_mode(0o500))?;
    value["compiler_sha256"] = json!(digest(&compiler)?);
    let live = value.clone();
    let parent = &root.0;
    value["admission"]["host"]["cgroup_root"] = json!(parent);
    fs::DirBuilder::new()
        .mode(0o700)
        .create(parent.join("unit"))?;
    value["grants"]["cancel"] = json!(true);
    let unit = json!({
        "path": parent.join("unit"), "cpu_quota_us": 50_000, "cpu_period_us": 100_000,
        "memory_bytes": 64, "swap_bytes": 0, "tasks": 12,
        "storage": "trusted-cooperative", "free_floor_bytes": 1
    });
    let decline = |value: &Value, disconnect: bool| -> Result<String> {
        let config: Config = serde_json::from_value(value.clone())?;
        let project = config.reserved_project(compiler.clone())?;
        let (reader, writer) = io::pipe()?;
        if disconnect {
            drop(writer);
        }
        let error = direct_startup(&config, project, reader).unwrap_err();
        assert!(!config.socket.try_exists()?);
        assert!(fs::read_dir(&config.scratch)?.next().is_none());
        Ok(error.to_string())
    };
    let mut capped = value.clone();
    capped["admission"]["host"]["service_unit"] = unit;
    assert_eq!(
        decline(&capped, false)?,
        "cooperative storage requires the supervised build adapter"
    );
    let fields = capped["admission"]["host"]["service_unit"]
        .as_object_mut()
        .unwrap();
    fields.remove("storage");
    fields.remove("free_floor_bytes");
    fields.insert("volume_bytes".into(), json!(64));
    let refusal = decline(&capped, false)?;
    assert!(refusal.contains("cgroup"), "{refusal}");
    assert_eq!(
        decline(&value, true)?,
        "build supervisor disconnected at startup"
    );
    assert_eq!(decline(&value, false)?, "check build host admission");

    // With a readable host hierarchy the live pipe reaches the listener,
    // which must refuse a second owner before binding the socket. Hosts
    // hiding cgroup ancestors must instead refuse the initial observation.
    {
        let config: Config = serde_json::from_value(live.clone())?;
        let (_, budget) = config.admission.policy(&config.profiles)?;
        let held = claim_scratch(&config.scratch)?;
        let ledger = config.admission.ledger.join("ledger");
        let before = fs::read(&ledger)?;
        let expected = if config
            .admission
            .host
            .available(&budget, &config.scratch)
            .is_ok()
        {
            "claim private build scratch"
        } else {
            "check build host admission"
        };
        assert_eq!(decline(&live, false)?, expected);
        check_empty(&held, &config.scratch)?;
        assert_eq!(fs::read(ledger)?, before);
    }

    // Model loss of the host counters after startup. A socket client can
    // submit and query a real queued job, but no sample can authorize GO.
    let config: Config = serde_json::from_value(value)?;
    let project = config.reserved_project(compiler)?;
    let (policy, budget) = config.admission.policy(&config.profiles)?;
    let policy = policy.enforce()?;
    fs::write(config.source.join("main.watt"), "(module)")?;
    let (read, writer) = io::pipe()?;
    let pipe = supervisor(read)?;
    std::thread::scope(|scope| -> Result<()> {
        let c = &config;
        let client = scope.spawn(move || -> Result<()> {
            let _supervisor = writer;
            let start = Instant::now();
            let conn = loop {
                if let Ok(conn) = Connection::open(&c.socket, c.settings()) {
                    break conn;
                }
                ensure!(
                    start.elapsed() < c.settings().timeout,
                    "listener did not start"
                );
                std::thread::sleep(Duration::from_millis(2));
            };
            let submitted = conn.send(Request::Submit {
                recipe: Recipe::Build,
                entry: "main.watt".into(),
            })?;
            let job = submitted["identity"]["job"]
                .as_str()
                .context("missing job")?
                .to_owned();
            let status = conn.send(Request::Status { job: job.clone() })?;
            assert_eq!(status["job"], job);
            assert_eq!(status["status"], "Queued");

            // A cancellation cannot be confirmed until this exact ticket retires.
            // A contended maintenance turn must keep serving the same client.
            let gate = File::open(c.admission.ledger.join("gate"))?;
            gate.try_lock()?;
            let denied = conn.send(Request::Cancel { job: job.clone() }).unwrap_err();
            assert!(matches!(
                denied.downcast_ref::<crate::build_jobs::Unconfirmed>(),
                Some(crate::build_jobs::Unconfirmed::Cancel)
            ));
            assert_eq!(
                conn.send(Request::Status { job: job.clone() })
                    .unwrap_err()
                    .to_string(),
                "build operation declined"
            );
            drop(gate);
            assert_eq!(conn.send(Request::Status { job })?["status"], "Cancelled");
            Ok(())
        });
        listen_direct(&config, project, &policy, &budget, pipe)?;
        client.join().unwrap()
    })?;
    assert!(!config.socket.try_exists()?);
    assert!(fs::read_dir(&config.scratch)?.next().is_none());
    assert!(fs::read_dir(&config.output)?.next().is_none());
    let ledger = fs::read_to_string(config.admission.ledger.join("ledger"))?;
    assert_eq!(ledger.lines().count(), 1);
    Ok(())
}

#[test]
fn direct_listener_reports_disappearing_socket_and_releases_scratch() -> Result<()> {
    let (root, mut value) = fixture()?;
    service_ledger(&mut value)?;
    let compiler = root.0.join("compiler");
    fs::write(&compiler, b"sealed")?;
    fs::set_permissions(&compiler, fs::Permissions::from_mode(0o500))?;
    value["compiler_sha256"] = json!(digest(&compiler)?);
    let config: Config = serde_json::from_value(value)?;
    let project = config.reserved_project(compiler)?;
    let (policy, budget) = config.admission.policy(&config.profiles)?;
    let policy = policy.enforce()?;
    let (reader, writer) = io::pipe()?;
    let pipe = supervisor(reader)?;
    std::thread::scope(|scope| -> Result<()> {
        let c = &config;
        let client = scope.spawn(move || -> Result<()> {
            let _supervisor = writer;
            let start = Instant::now();
            let conn = loop {
                if let Ok(conn) = Connection::open(&c.socket, c.settings()) {
                    break conn;
                }
                ensure!(start.elapsed() < c.settings().timeout, "listener not ready");
                std::thread::sleep(Duration::from_millis(2));
            };
            // Opening only pins the socket. Wait for a real reply so unlink
            // tests failure during polling rather than failure during bind.
            let denied = conn
                .send(Request::Status {
                    job: "missing".into(),
                })
                .unwrap_err();
            assert_eq!(denied.to_string(), "build operation declined");
            fs::remove_file(&c.socket)?;
            // Keep the supervisor alive until the tick has failed on its
            // own and the listener has returned its exclusive scratch.
            while claim_scratch(&c.scratch).is_err() {
                ensure!(
                    start.elapsed() < c.settings().timeout,
                    "scratch not released"
                );
                std::thread::sleep(Duration::from_millis(2));
            }
            Ok(())
        });
        let result = listen_direct(&config, project, &policy, &budget, pipe);
        client.join().unwrap()?;
        let error = result.unwrap_err();
        assert_eq!(
            error.downcast_ref::<io::Error>().unwrap().kind(),
            io::ErrorKind::NotFound
        );
        Ok(())
    })?;
    assert!(!config.socket.try_exists()?);
    assert!(fs::read_dir(&config.profiles)?.next().is_none());
    Ok(())
}

#[test]
fn shared_build_product_is_readable_but_reserved_saved_test_denies_execution() -> Result<()> {
    let source = r#"(module (memory 1 1 shared)
        (func (export "value") (result i32) i32.const 1))"#;
    check_build_and_saved_test_denial(source, "threads must be enabled")
}

#[test]
fn gc_relaxed_and_table64_builds_are_readable_but_saved_tests_deny_execution() -> Result<()> {
    check_build_and_saved_test_denial(
        r#"(module (type (struct (field i32)))
            (func (export "value") (result i32)
                i32.const 1 struct.new 0 struct.get 0 0))"#,
        "GC is not supported",
    )?;
    check_build_and_saved_test_denial(
        r#"(module (func (export "value") (result i32)
            v128.const i32x4 0 0 0 0 v128.const i32x4 0 0 0 0
            i8x16.relaxed_swizzle drop i32.const 1))"#,
        "relaxed SIMD is not supported",
    )?;
    check_build_and_saved_test_denial(
        r#"(module (table i64 1 2 funcref)
            (func (export "value") (result i32) table.size 0 i32.wrap_i64))"#,
        "table64 is not supported",
    )
}

fn check_build_and_saved_test_denial(source: &str, denial: &str) -> Result<()> {
    use crate::build_jobs::Status;
    use sha2::Digest;

    let (root, mut settings) = fixture()?;
    let compiler = root.0.join("compiler");
    let unit = std::env::current_exe()?;
    fs::copy(
        unit.parent().unwrap().parent().unwrap().join("watt"),
        &compiler,
    )?;
    fs::set_permissions(&compiler, fs::Permissions::from_mode(0o500))?;
    settings["compiler_sha256"] = json!(digest(&compiler)?);
    let path = root.0.join("service.json");
    fs::write(&path, serde_json::to_vec(&settings)?)?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
    let c = config(&path)?;
    let mut project = Project::open_reserved(
        c.project.clone(),
        c.source.clone(),
        c.scratch.clone(),
        c.output.clone(),
        c.limits()?,
        compiler,
        &c.compiler_sha256,
    )?;

    // Use the fixture's logical admission budget for both actual CLI children.
    // No listener, cgroup or enforced volume is involved.
    let budget = &c.admission.budget;
    let free = Available {
        tasks: budget.tasks,
        cpus: cpus(&budget.cpus)?,
        memory: budget.memory_bytes,
        disk: budget.disk_bytes,
    };
    let pool = Pool::initialize_new(
        &c.admission.ledger,
        Budget {
            tasks: free.tasks,
            cpus: free.cpus.clone(),
            memory: free.memory,
            disk: free.disk,
            jobs: budget.jobs,
        },
    )?;
    let worker = &c.admission.worker;
    let policy = Policy::new(
        pool,
        cpus(&worker.cpus)?,
        worker.memory_bytes,
        worker.disk_bytes,
        c.profiles.clone(),
    )?;
    fs::write(c.source.join("main.wat"), source)?;
    let built = project.submit_reserved(Recipe::Build, Path::new("main.wat"), &policy, &free)?;
    let receipt = project.result(&built.job)?;
    assert_eq!(receipt.status, Status::Succeeded, "{receipt:?}");
    assert_eq!(receipt.exit_code, Some(0));
    let bytes = project.get(&built.job, "module.wasm")?;
    assert_eq!(bytes, wat::parse_str(source)?);
    let module = project
        .list(&built.job)?
        .into_iter()
        .find(|m| m.name == "module.wasm")
        .context("missing build product")?;
    assert_eq!(module.media_type, "application/wasm");
    assert_eq!(module.length, bytes.len() as u64);
    assert_eq!(module.sha256, format!("{:x}", sha2::Sha256::digest(bytes)));

    // Bind the actual retrieved product and an ABI-compatible saved suite.
    let suite = c.source.join(snapshot::SUITE);
    let target = c.source.join(snapshot::TARGET);
    fs::write(
        &suite,
        wat::parse_str(
            r#"(module
        (import "target" "value" (func $value (result i32)))
        (func (export "test_value") (result i32) call $value))"#,
        )?,
    )?;
    fs::write(&target, bytes)?;
    for file in [&suite, &target] {
        fs::set_permissions(file, fs::Permissions::from_mode(0o400))?;
    }
    settings["immutable_source"] = json!(true);
    settings["grants"]["build"] = json!(false);
    settings["grants"]["test"] = json!(true);
    settings["saved_test"] = json!({
        "suite": snapshot::SUITE, "suite_sha256": digest(&suite)?,
        "target": snapshot::TARGET, "target_sha256": module.sha256,
    });
    fs::write(&path, serde_json::to_vec(&settings)?)?;
    project.saved = config(&path)?.saved_pair()?.map(std::sync::Arc::new);
    let tested =
        project.submit_reserved(Recipe::Test, Path::new(snapshot::SUITE), &policy, &free)?;
    let receipt = project.result(&tested.job)?;
    assert_eq!(receipt.status, Status::Failed, "{receipt:?}");
    assert_eq!(receipt.exit_code, Some(2), "{receipt:?}");
    let error = std::str::from_utf8(project.get(&tested.job, "stderr")?)?;
    assert!(error.contains(denial), "{error}");
    assert!(project.get(&tested.job, "stdout").is_err());
    assert!(project.get(&tested.job, "module.wasm").is_err());
    // A denied run must leave the original sealed suite and target intact.
    project.saved.as_ref().unwrap().capture()?;
    assert_eq!(project.get(&built.job, "module.wasm")?, fs::read(target)?);
    assert!(project.reservations.is_empty());
    assert!(fs::read_dir(&c.scratch)?.next().is_none());
    Ok(())
}
