use super::*;

const MODULE: &[u8] = b"\0asm\x01\0\0\0";

fn receipt() -> Result<Receipt> {
    Ok(Receipt {
        identity: Identity {
            version: 1,
            project: "tiles".into(),
            job: "worker-job".into(),
            generation: 71,
            recipe: Recipe::Build,
            entry: "main.watt".into(),
            snapshot: "a".repeat(64),
            compiler_sha256: "b".repeat(64),
            os: "linux",
            arch: "x86_64",
            limits: Limits {
                files: 1,
                input_bytes: 4096,
                output_bytes: 10,
                time: Duration::from_secs(30),
                jobs: 3,
            },
            host_limits: HostLimits::read()?,
        },
        status: Status::Succeeded,
        exit_code: Some(0),
        elapsed: Duration::ZERO,
        queued_for: None,
        error: None,
    })
}

#[test]
fn remote_products_match_the_receipt_manifest_and_both_limits() -> Result<()> {
    let mut result = receipt()?;
    let wasm = Product::new("module.wasm", "application/wasm", MODULE.to_vec())
        .info()
        .clone();
    let out = Product::new("stdout", "application/octet-stream", b"ok".to_vec())
        .info()
        .clone();
    let list = [wasm.clone(), out.clone()];
    check_manifest(&result, &list, 10)?;
    wasm.check_listing("module.wasm", &list)?;
    wasm.verify_bytes(MODULE)?;
    assert!(wasm.check_listing("stderr", &list).is_err());
    assert!(wasm.check_listing("stdout", &list).is_err());
    assert!(wasm.verify_bytes(&MODULE[..7]).is_err());
    assert!(wasm.verify_bytes(b"01234567").is_err());
    let other = Product::new("module.wasm", "application/wasm", b"01234567".to_vec());
    assert!(other.info().check_listing("module.wasm", &list).is_err());
    assert!(other.verified().is_err());
    // A module header followed by an incomplete type section has an honest
    // length and digest. Reject the payload without trying to run it.
    let truncated = Product::new(
        "module.wasm",
        "application/wasm",
        [MODULE, &[1, 1]].concat(),
    );
    check_manifest(&result, std::slice::from_ref(truncated.info()), 10)?;
    assert!(truncated
        .verified()
        .unwrap_err()
        .to_string()
        .contains("invalid WebAssembly"));
    assert!(check_manifest(&result, &list, 9).is_err());
    result.identity.limits.output_bytes = 9;
    assert!(check_manifest(&result, &list, 10).is_err());
    result.identity.limits.output_bytes = u64::MAX;
    let mut huge = list.clone();
    huge[1].length = u64::MAX;
    assert!(check_manifest(&result, &huge, u64::MAX).is_err());
    assert!(check_manifest(&result, &[wasm.clone(), wasm], 16).is_err());
    assert!(check_manifest(&result, &list[1..], 10).is_err());
    for (name, media, size) in [
        ("other", out.media_type, 2),
        ("stdout", "application/wasm", 2),
        ("stderr", out.media_type, 0),
        ("module.wasm", "application/wasm", 7),
    ] {
        assert!(Artifact::checked(name, media, size, out.sha256.clone()).is_err());
    }
    assert!(Artifact::checked("stdout", out.media_type, 2, "A".repeat(64)).is_err());
    let err = Artifact::checked("stderr", out.media_type, 2, out.sha256)?;
    result.identity.recipe = Recipe::Test;
    check_manifest(&result, &list[1..], 2)?;
    assert!(check_manifest(&result, &[], 2).is_err());
    assert!(check_manifest(&result, std::slice::from_ref(&err), 2).is_err());
    assert!(check_manifest(&result, &list, 10).is_err());
    result.status = Status::Failed;
    result.exit_code = Some(2);
    check_manifest(&result, std::slice::from_ref(&err), 2)?;
    result.identity.recipe = Recipe::Build;
    check_manifest(&result, &[err], 2)?;
    assert!(check_manifest(&result, &list, 10).is_err());
    result.exit_code = None;
    for status in [Status::Cancelled, Status::Failed] {
        result.status = status;
        check_manifest(&result, &[], 0)?;
        assert!(check_manifest(&result, &list[1..], 2).is_err());
    }
    result.status = Status::Running;
    assert!(check_manifest(&result, &[], 0).is_err());
    Ok(())
}

#[test]
fn remote_pulls_bind_the_original_job_connection_and_local_generation() -> Result<()> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let root = std::env::var_os("WATT_TEST_SCRATCH")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .canonicalize()?
        .join(format!("watt-pull-{}-{now}", std::process::id()));
    DirBuilder::new().mode(0o700).create(&root)?;
    let dir = Scratch(root);
    for name in ["inputs", "work", "output"] {
        DirBuilder::new().mode(0o700).create(dir.0.join(name))?;
    }
    let mut identity = receipt()?.identity;
    let entry = Path::new("main.watt");
    let file = dir.0.join("inputs").join(entry);
    fs::write(&file, "(module $a)")?;
    // No command runs in this test. Only the local publication boundary is used.
    let mut p = Project::with_compiler(
        identity.project.clone(),
        dir.0.join("inputs"),
        dir.0.join("work"),
        dir.0.join("output"),
        identity.limits,
        file.clone(),
    )?;
    let mut request = p.prepare_remote(Recipe::Build, entry)?;
    let peer = Arc::new(());
    assert!(request.bind(&identity, &peer).is_err());
    identity.snapshot = request.snapshot().to_owned();
    assert!(request.check_job(&identity, &peer).is_err());
    request.bind(&identity, &peer)?;
    request.check_job(&identity, &peer)?;
    assert!(request.bind(&identity, &peer).is_err());
    assert!(request.check_job(&identity, &Arc::new(())).is_err());
    let mut other = identity.clone();
    other.job.push('2');
    assert!(request.check_job(&other, &peer).is_err());
    other = identity.clone();
    other.generation += 1;
    assert!(request.check_job(&other, &peer).is_err());

    let wasm = Product::new("module.wasm", "application/wasm", MODULE.to_vec());
    let test = p.prepare_remote(Recipe::Test, entry)?;
    assert!(Arc::ptr_eq(&test.local, &request.local));
    let install = |project: &Project, submission: &RemoteSubmission| {
        project.install(
            "local",
            &submission.local,
            wasm.info(),
            wasm.verified()?,
            "out.wasm",
        )
    };
    fs::write(&file, "(module $b)")?;
    assert!(install(&p, &request)
        .unwrap_err()
        .to_string()
        .contains("changed since submission"));
    assert_eq!(fs::read_dir(&p.output)?.count(), 0);
    p.prepare_remote(Recipe::Build, entry)?;
    fs::write(&file, "(module $a)")?;
    let fresh = p.prepare_remote(Recipe::Build, entry)?;
    assert_eq!(request.snapshot(), fresh.snapshot());
    assert!(install(&p, &request)
        .unwrap_err()
        .to_string()
        .contains("stale build generation"));
    install(&p, &fresh)?;
    assert!(install(&p, &fresh).is_err());
    assert_eq!(fs::read(p.output.join("out.wasm"))?, MODULE);
    assert_eq!(fs::read_dir(&p.output)?.count(), 1);
    Ok(())
}
