use super::*;
use std::os::unix::fs::symlink;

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
        .find(|prod| prod.info.name == MODULE)
        .unwrap();
    file.bytes[0] ^= 1;
    assert!(p.get(&back.job, MODULE).is_err());
    assert!(p.pull(&back.job, MODULE, "bad.wasm").is_err());
    assert_eq!(fs::read_dir(&p.output)?.count(), 2);
    Ok(())
}

#[test]
fn cancellation_timeout_and_failed_build_leave_no_publishable_module() -> Result<()> {
    let (_cleanup, mut p) = project()?;
    let entry = Path::new("main.watt");
    let job = p.submit(Recipe::Build, entry)?;
    assert!(p.list(&job.job).is_err());
    assert_eq!(p.cancel(&job.job)?, Status::Cancelled);
    assert!(p.list(&job.job)?.is_empty());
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
