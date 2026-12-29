use super::*;
use crate::build_jobs::{
    admission::Claim, broker::Request, digest, local::Connection, Recipe, Scratch,
};
use serde_json::{json, Value};
use std::io::Write;
use std::os::unix::fs::{symlink, DirBuilderExt, PermissionsExt};
use std::time::{SystemTime, UNIX_EPOCH};

fn fixture() -> Result<(Scratch, Value)> {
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
    let (read, writer) = io::pipe()?;
    let mut writer = Some(writer);
    let mut control = supervisor(read)?;
    let mut observed = 0;
    let end = Instant::now() + Duration::from_secs(8);
    std::thread::scope(|scope| -> Result<()> {
        let mut client = None;
        run(
            &c,
            project(&c)?,
            &policy,
            || {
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
