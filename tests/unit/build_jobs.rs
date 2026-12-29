use super::*;
use std::os::unix::fs::symlink;

// All transports must be able to acknowledge the same submission identity
// before admission, regardless of the recipe or worker selected.
pub(super) fn check_submission_reply(identity: &Identity) -> Result<()> {
    let reply = serde_json::to_value(identity)?;
    ensure!(
        reply["version"] == 1 && reply["job"] == identity.job && !identity.job.is_empty(),
        "invalid submission acknowledgement"
    );
    Ok(())
}

fn project() -> Result<(Scratch, Project)> {
    let dir = std::env::var_os("WATT_TEST_SCRATCH")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .canonicalize()?
        .join(format!(
            "watt-jobs-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
    DirBuilder::new().mode(0o700).create(&dir)?;
    let cleanup = Scratch(dir.clone());
    let root = dir.join("app");
    let storage = dir.join("jobs");
    let output = dir.join("exports");
    for path in [&root, &storage, &output] {
        DirBuilder::new().mode(0o700).create(path)?;
    }
    fs::create_dir(root.join("lib"))?;
    let limits = Limits {
        files: 2,
        input_bytes: 4096,
        output_bytes: 8192,
        time: Duration::from_secs(30),
        jobs: 12,
    };
    // cargo build --locked supplies the matching CLI next to deps/. A
    // request cannot select a compiler from PATH or inject a new program.
    let compiler = std::env::current_exe()?
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("watt");
    let p = Project::with_compiler("tiles".into(), root, storage, output, limits, compiler)?;
    save(&p, 21, 42)?;
    Ok((cleanup, p))
}

fn save(p: &Project, width: u32, expected: u32) -> Result<()> {
    fs::write(
        p.root.join("main.watt"),
        format!(
            r#"(module
  (import-source "lib/size.watt" "width" (func $width (result i32)))
  (func (export "main") (result i32)
    (test (args) (expect {expected}))
    call $width i32.const 2 i32.mul))"#
        ),
    )?;
    fs::write(
        p.root.join("lib/size.watt"),
        format!(r#"(module (func (export "width") (result i32) i32.const {width}))"#),
    )?;
    Ok(())
}

fn execute(p: &mut Project, recipe: Recipe, exit: i32) -> Result<Identity> {
    let job = p.submit(recipe, Path::new("main.watt"))?;
    let result = p.result(&job.job)?;
    let actual = result.exit_code;
    let err = result.error.clone();
    assert_eq!(
        actual,
        Some(exit),
        "{err:?} {:?}",
        p.get(&job.job, "stderr").map(String::from_utf8_lossy)
    );
    let expected = if exit == 0 {
        Status::Succeeded
    } else {
        Status::Failed
    };
    assert_eq!(p.status(&job.job)?, expected);
    assert_eq!(p.cancel(&job.job)?, expected);
    assert_eq!(fs::read_dir(&p.storage)?.count(), 0);
    Ok(job)
}

#[test]
fn build_test_and_pull_use_saved_dependency_and_test_bytes() -> Result<()> {
    let (_cleanup, mut p) = project()?;
    let a = execute(&mut p, Recipe::Build, 0)?;
    const MODULE: &str = "module.wasm";
    let wasm = p.get(&a.job, MODULE)?.to_vec();
    assert!(wasm.starts_with(b"\0asm\x01\0\0\0"));
    let list = p.list(&a.job)?;
    let m = list.iter().find(|item| item.name == MODULE).unwrap();
    assert_eq!(m.media_type, "application/wasm");
    assert_eq!(m.length, wasm.len() as u64);
    assert_eq!(m.sha256, format!("{:x}", Sha256::digest(&wasm)));
    assert!(p.get("unrecognized", MODULE).is_err());
    assert!(p.get(&a.job, "../result.wasm").is_err());
    fs::write(p.root.join("notes.txt"), "unrelated")?;
    let test = execute(&mut p, Recipe::Test, 0)?;
    assert_eq!(a.snapshot, test.snapshot);
    assert_eq!(a.generation, test.generation);
    assert_ne!(a.job, test.job);
    assert!(p.get(&test.job, MODULE).is_err());
    assert!(p.get(&test.job, "stdout")?.windows(4).any(|s| s == b"PASS"));
    p.pull(&a.job, MODULE, "a.wasm")?;
    assert_eq!(fs::read(p.output.join("a.wasm"))?, wasm);
    assert_eq!(fs::metadata(p.output.join("a.wasm"))?.mode() & 0o777, 0o600);
    symlink(p.root.join("notes.txt"), p.output.join("reserved"))?;
    for name in ["../bad", "dir/output", "reserved", "a.wasm", ".private", ""] {
        assert!(p.pull(&a.job, MODULE, name).is_err());
    }
    assert_eq!(fs::read_to_string(p.root.join("notes.txt"))?, "unrelated");
    save(&p, 24, 42)?;
    assert!(p.pull(&a.job, MODULE, "expired.wasm").is_err());
    let b = execute(&mut p, Recipe::Test, 1)?;
    assert_ne!(a.snapshot, b.snapshot);
    assert!(p.get(&b.job, MODULE).is_err());
    let c = execute(&mut p, Recipe::Build, 0)?;
    let changed = p.get(&c.job, MODULE)?.to_vec();
    assert_ne!(wasm, changed);
    save(&p, 24, 48)?;
    let d = execute(&mut p, Recipe::Test, 0)?;
    assert_ne!(d.snapshot, c.snapshot);
    let e = execute(&mut p, Recipe::Build, 0)?;
    assert_eq!(changed, p.get(&e.job, MODULE)?);
    let entry = p.root.join("main.watt");
    let dotted = fs::read_to_string(&entry)?.replace("lib/size.watt", "lib/./size.watt");
    fs::write(&entry, dotted)?;
    let alias = execute(&mut p, Recipe::Build, 0)?;
    assert_ne!(alias.snapshot, e.snapshot);
    assert_eq!(changed, p.get(&alias.job, MODULE)?);
    save(&p, 21, 42)?;
    let back = execute(&mut p, Recipe::Build, 0)?;
    assert_eq!(a.snapshot, back.snapshot);
    assert!(back.generation > d.generation);
    assert!(p.pull(&a.job, MODULE, "stale.wasm").is_err());
    assert_eq!(p.get(&a.job, MODULE)?, wasm);
    let file = p
        .jobs
        .get_mut(&back.job)
        .unwrap()
        .products
        .iter_mut()
        .find(|prod| prod.info().name == MODULE)
        .unwrap();
    // The verified payload cannot be mutated. Replace the whole object with
    // a test-only unverified payload carrying the original pinned metadata;
    // the old object's cached validation must never attach to the replacement.
    file.verified()?;
    *file = file.corrupted_for_test();
    assert!(p.get(&back.job, MODULE).is_err());
    assert!(p.pull(&back.job, MODULE, "bad.wasm").is_err());
    assert_eq!(fs::read_dir(&p.output)?.count(), 2);
    Ok(())
}

#[test]
fn materialization_checks_input_grant_and_stop_before_writing() -> Result<()> {
    let (_cleanup, p) = project()?;
    let snapshot = p.capture(Path::new("main.watt"))?;
    assert_eq!(snapshot.files.len(), 2);
    let bytes: u64 = snapshot.files.values().map(|file| file.len() as u64).sum();
    let deadline = Instant::now() + Duration::from_secs(30);
    let cancelled = AtomicBool::new(false);

    let error = materialize(&p.storage, &snapshot, bytes - 1, deadline, &cancelled).unwrap_err();
    assert_eq!(
        error.to_string(),
        format!("WATT job input exceeds {} bytes", bytes - 1)
    );
    assert_eq!(fs::read_dir(&p.storage)?.count(), 0);

    let error = materialize(&p.storage, &snapshot, bytes, Instant::now(), &cancelled).unwrap_err();
    assert_eq!(error.to_string(), "WATT job timed out");
    assert_eq!(fs::read_dir(&p.storage)?.count(), 0);

    cancelled.store(true, Ordering::Release);
    let error = materialize(&p.storage, &snapshot, bytes, deadline, &cancelled).unwrap_err();
    assert!(error.is::<execute::Cancelled>());
    assert_eq!(fs::read_dir(&p.storage)?.count(), 0);

    cancelled.store(false, Ordering::Release);
    materialize(&p.storage, &snapshot, bytes, deadline, &cancelled)?;
    for (name, expected) in &snapshot.files {
        assert_eq!(&fs::read(p.storage.join("input").join(name))?, expected);
    }
    Ok(())
}

#[test]
fn cancellation_timeout_and_failed_build_leave_no_publishable_module() -> Result<()> {
    let (_cleanup, mut p) = project()?;
    assert!(Project::open(
        String::new(),
        p.root.clone(),
        p.storage.clone(),
        p.output.clone(),
        p.limits
    )
    .is_err());
    let idle = admission::Available {
        cpus: Default::default(),
        memory: 0,
        disk: 0,
        tasks: 0,
    };
    p.advance_pending(&idle)?;
    assert!(p.pending.is_none());
    let entry = Path::new("main.watt");
    let job = p.submit(Recipe::Build, entry)?;
    assert!(p.list(&job.job).is_err());
    assert_eq!(p.cancel(&job.job)?, Status::Cancelled);
    assert!(p.list(&job.job)?.is_empty());
    // A panic is a worker failure even if a cancellation races the join.
    let mut interrupted = Job {
        receipt: Receipt {
            identity: job.clone(),
            status: Status::Running,
            exit_code: None,
            elapsed: Duration::ZERO,
            queued_for: None,
            error: None,
        },
        cancel: Arc::new(AtomicBool::new(true)),
        worker: Some(std::thread::spawn(|| {
            panic!("intentional test worker loss")
        })),
        products: Vec::new(),
    };
    interrupted.finish(false);
    assert_eq!(interrupted.receipt.status, Status::Failed);
    assert_eq!(
        interrupted.receipt.error.as_deref(),
        Some("local build worker stopped unexpectedly")
    );
    assert!(interrupted.receipt.exit_code.is_none());
    assert!(interrupted.products.is_empty());
    let time = p.limits.time;
    p.limits.time = Duration::ZERO;
    let job = p.submit(Recipe::Test, entry)?;
    let receipt = p.result(&job.job)?;
    assert_eq!(receipt.status, Status::Failed);
    assert!(receipt.error.as_deref().unwrap().contains("timed out"));
    p.limits.time = time;
    p.limits.output_bytes = 1;
    let job = p.submit(Recipe::Build, entry)?;
    assert!(p
        .result(&job.job)?
        .error
        .as_deref()
        .unwrap()
        .contains("output exceeds"));
    assert!(p.list(&job.job)?.is_empty());
    p.limits.output_bytes = 8192;
    fs::write(
        p.root.join(entry),
        "(module (func (result i32) f32.const 0))",
    )?;
    let failed = execute(&mut p, Recipe::Build, 2)?;
    assert!(!p.get(&failed.job, "stderr")?.is_empty());
    assert!(p.pull(&failed.job, "module.wasm", "no.wasm").is_err());
    assert_eq!(fs::read_dir(&p.output)?.count(), 0);
    p.limits.jobs = p.jobs.len();
    assert!(p.submit(Recipe::Test, entry).is_err());
    Ok(())
}

#[test]
fn worker_pins_only_operator_limits_for_both_recipes() -> Result<()> {
    use serde_json::{json, Value};
    let expected = json!({
        "WATT_TEST_CASES":1, "WATT_TEST_FUEL":800000, "WATT_RUN_FUEL":900000,
        "WATT_MEMORY_BYTES":67108864, "WATT_TABLE_ELEMENTS":1024,
        "WATT_COMMAND_FUEL":350000000, "WATT_COMPILER_FUEL":360000000,
        "WATT_COMMAND_TIMEOUT_MS":20000, "WATT_COMPILER_TIMEOUT_MS":25000,
        "WATT_DISK_FILES":17, "WATT_DISK_DIRECTORIES":11,
        "WATT_DISK_FILE_BYTES":1048576, "WATT_DISK_BYTES":2097152
    });
    // Keep host policy changes out of other tests in this process.
    const CHILD: &str = "WATT_UNIT_JOB_LIMITS";
    if std::env::var_os(CHILD).is_none() {
        for value in ["0001", "0", "private-value"] {
            let mut child = std::process::Command::new(std::env::current_exe()?);
            for (key, n) in expected.as_object().unwrap() {
                child.env(key, n.to_string());
            }
            let output = child
                .args([
                    "--exact",
                    "build_jobs::tests::worker_pins_only_operator_limits_for_both_recipes",
                ])
                .env(CHILD, "1")
                .env("WATT_TEST_CASES", value)
                .env("WATT_SHELL_LAUNCHES", "9")
                .env("WATT_MCP_TOKEN", "private-value")
                .env("WATT_BUILD_CACHE_DIR", "private-value")
                .output()?;
            let log = String::from_utf8_lossy(&output.stdout);
            ensure!(
                output.status.success() && log.contains("1 passed"),
                "{log}{}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        return Ok(());
    }
    if std::env::var("WATT_TEST_CASES")? != "0001" {
        assert_eq!(
            HostLimits::read().unwrap_err().to_string(),
            "WATT_TEST_CASES must be a positive decimal integer"
        );
        return Ok(());
    }

    let (base, mut p) = project()?;
    let accepted = execute(&mut p, Recipe::Test, 0)?;
    assert_eq!(json!(accepted.host_limits), expected);
    fs::write(
        p.root.join("main.watt"),
        r#"(module (func (export "id") (param i32) (result i32)
            (test (args 1) (expect 1)) (test (args 2) (expect 2)) local.get 0))"#,
    )?;
    for recipe in [Recipe::Build, Recipe::Test] {
        let job = execute(&mut p, recipe, 2)?;
        let receipt = json!(p.result(&job.job)?);
        assert_eq!(receipt["identity"]["host_limits"], expected);
        assert!(!receipt.to_string().contains("private-value"));
        let error = String::from_utf8_lossy(p.get(&job.job, "stderr")?);
        assert!(
            error.contains("2 cases (limit 1, WATT_TEST_CASES)"),
            "{error}"
        );
        assert!(p.get(&job.job, "module.wasm").is_err());
    }

    // Advertise the same settings, but never accept them from a frame.
    let source = p.capture(Path::new("main.watt"))?;
    let grant = serde_json::to_vec(&json!({
        "protocol":1, "project":p.id, "entry":source.entry, "snapshot":source.digest,
        "compiler":p.pin, "toolchain":"test", "build":true, "test":true,
        "max_files":2, "max_input":4096, "max_output":8192, "max_ms":30000, "jobs":1
    }))?;
    let permit = format!("{:x}", Sha256::digest(&grant));
    fs::write(base.0.join("permit.json"), grant)?;
    symlink(&p.compiler, base.0.join("watt"))?;
    fs::rename(&p.root, base.0.join("input"))?;
    fs::rename(&p.storage, base.0.join("work"))?;
    fs::rename(&p.output, base.0.join("output"))?;
    let frame = json!({
        "protocol":1, "permit":permit, "sequence":1,
        "request":{"op":"submit","recipe":"Test","host_limits":{"WATT_TEST_CASES":2}}
    });
    let mut reply = Vec::new();
    let error = wire::serve(&base.0, format!("{frame}\n").as_bytes(), &mut reply).unwrap_err();
    assert_eq!(error.to_string(), "invalid worker request");
    let hello: Value = serde_json::from_slice(&reply)?;
    assert_eq!(hello["host_limits"], expected);
    assert!(!hello.to_string().contains("private-value"));
    assert_eq!(fs::read_dir(base.0.join("work"))?.count(), 0);
    Ok(())
}
