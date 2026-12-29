use super::*;
use crate::build_jobs::{execute, Job, Limits, Product, Scratch};
use std::fs::{self, DirBuilder};
use std::os::unix::fs::DirBuilderExt;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn fixture(id: &str) -> Result<(Scratch, Project)> {
    let dir = std::env::var_os("WATT_TEST_SCRATCH")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .canonicalize()?
        .join(format!(
            "watt-broker-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
    DirBuilder::new().mode(0o700).create(&dir)?;
    let cleanup = Scratch(dir.clone());
    let root = dir.join("source");
    let storage = dir.join("jobs");
    let output = dir.join("output");
    for path in [&root, &storage, &output] {
        DirBuilder::new().mode(0o700).create(path)?;
    }
    // The routing tests never launch a real compiler. A small immutable
    // identity fixture avoids hashing or building a second toolchain.
    let compiler = dir.join("compiler");
    fs::write(&compiler, b"broker fixture")?;
    let project = Project::with_compiler(
        id.into(),
        root,
        storage,
        output,
        Limits {
            files: 2,
            input_bytes: 4096,
            output_bytes: 8192,
            time: Duration::from_secs(30),
            jobs: 4,
        },
        compiler,
    )?;
    Ok((cleanup, project))
}
const READER: Grants = Grants {
    build: false,
    test: false,
    read: true,
    cancel: false,
};
const EMPTY: Grants = Grants {
    build: false,
    test: false,
    read: false,
    cancel: false,
};

fn receipt(project: &Project, job: &str, status: Status) -> Receipt {
    Receipt {
        identity: Identity {
            version: 1,
            project: project.id.clone(),
            job: job.into(),
            generation: 1,
            recipe: Recipe::Build,
            entry: "example.watt".into(),
            snapshot: "a".repeat(64),
            compiler_sha256: project.pin.clone(),
            os: std::env::consts::OS,
            arch: std::env::consts::ARCH,
            limits: project.limits,
            host_limits: project.host_limits.clone(),
        },
        status,
        exit_code: (status == Status::Succeeded).then_some(0),
        elapsed: Duration::ZERO,
        error: None,
    }
}

#[test]
fn broker_limits_registration_and_keeps_project_authorization_across_clients() -> Result<()> {
    let (_a, mut a) = fixture("a")?;
    let (_b, b) = fixture("b")?;
    let (_duplicate, duplicate) = fixture("a")?;
    let job = "completed";
    let saved = receipt(&a, job, Status::Succeeded);
    let overlapping = Project::with_compiler(
        "alias".into(),
        a.root.clone(),
        a.storage.clone(),
        a.output.clone(),
        a.limits,
        a.compiler.clone(),
    )?;
    a.jobs.insert(
        job.into(),
        Job {
            receipt: saved,
            cancel: Arc::new(AtomicBool::new(false)),
            worker: None,
            products: vec![Product::new(
                "module.wasm",
                "application/wasm",
                b"\0asm\x01\0\0\0".to_vec(),
            )],
        },
    );
    let mut broker = Broker::new(2, 4)?;
    broker.register(a)?;
    assert!(broker.register(duplicate).is_err());
    assert!(broker.register(overlapping).is_err());
    broker.register(b)?;
    let cli = broker.authorize("a", READER)?;
    let mcp = broker.authorize("a", READER)?;
    let other = broker.authorize("b", READER)?;
    let denied = broker.authorize("a", EMPTY)?;
    assert!(broker.authorize("unknown", READER).is_err());
    assert!(broker.authorize("a", READER).is_err());

    let result = broker.dispatch(&cli, Request::Result { job: job.into() })?;
    assert!(matches!(result, Response::Result { receipt } if receipt.identity.job == job));
    let list = broker.dispatch(&mcp, Request::List { job: job.into() })?;
    assert!(matches!(list, Response::List { artifacts, .. } if artifacts.len() == 1));
    let get = |offset, length| Request::Get {
        job: job.into(),
        artifact: "module.wasm".into(),
        offset,
        length,
    };
    let first = broker.dispatch(&cli, get(0, 4))?;
    assert!(
        matches!(first, Response::Get { bytes, offset: 0, artifact, .. }
        if bytes.as_slice() == b"\0asm" && artifact.length == 8)
    );
    let second = broker.dispatch(&mcp, get(4, CHUNK_BYTES))?;
    assert!(
        matches!(second, Response::Get { bytes, offset: 4, .. } if bytes.as_slice() == b"\x01\0\0\0")
    );
    for request in [get(8, 1), get(0, 0), get(0, CHUNK_BYTES + 1)] {
        assert!(broker.dispatch(&cli, request).is_err());
    }
    assert!(broker.dispatch(&other, get(0, 4)).is_err());
    assert!(broker.dispatch(&denied, get(0, 4)).is_err());
    assert!(broker
        .dispatch(&cli, Request::Cancel { job: job.into() })
        .is_err());
    assert!(broker
        .dispatch(
            &cli,
            Request::Submit {
                recipe: Recipe::Build,
                entry: "example.watt".into()
            }
        )
        .is_err());
    assert!(broker
        .dispatch(
            &cli,
            Request::Pull {
                job: job.into(),
                artifact: "module.wasm".into(),
                destination: "output.wasm".into()
            }
        )
        .is_err());
    assert!(fs::read_dir(&broker.projects["a"].output)?.next().is_none());

    broker.revoke(&cli)?;
    assert!(broker.dispatch(&cli, get(0, 4)).is_err());
    assert!(broker.dispatch(&mcp, get(0, 4)).is_ok());
    let writer = broker.authorize(
        "a",
        Grants {
            build: true,
            cancel: true,
            ..EMPTY
        },
    )?;
    assert!(matches!(
        broker.dispatch(&writer, Request::Cancel { job: job.into() })?,
        Response::Cancel {
            status: Status::Succeeded,
            ..
        }
    ));
    // This grant does not allow test, and an authorized build must still
    // use the registered source closure (no escaping absolute path).
    assert!(broker
        .dispatch(
            &writer,
            Request::Submit {
                recipe: Recipe::Test,
                entry: "example.watt".into(),
            }
        )
        .is_err());
    assert!(broker
        .dispatch(
            &writer,
            Request::Submit {
                recipe: Recipe::Build,
                entry: "../outside.watt".into(),
            }
        )
        .is_err());
    assert!(broker.dispatch(&writer, get(0, 4)).is_err());
    let mut foreign = Broker::new(1, 1)?;
    assert!(foreign.dispatch(&mcp, get(0, 4)).is_err());
    assert!(serde_json::from_str::<Request>(r#"{"op":"status","job":"x","project":"b"}"#).is_err());
    assert!(serde_json::from_str::<Request>(
        r#"{"op":"submit","recipe":"Build","entry":"x","root":"/"}"#
    )
    .is_err());
    Ok(())
}

#[test]
fn broker_polls_without_joining_running_job() -> Result<()> {
    let (_cleanup, p) = fixture("project")?;
    let id = "running";
    let mut broker = Broker::new(1, 2)?;
    broker.register(p)?;
    // Inject only after clean registration, modeling a broker-owned worker.
    // The sender is declared after the broker to unblock a worker on unwind.
    let (release, wait) = mpsc::channel::<()>();
    let worker = std::thread::spawn(move || {
        let result = wait
            .recv_timeout(Duration::from_secs(5))
            .map_err(anyhow::Error::from)
            .map(|()| execute::Execution {
                status: 0,
                stdout: vec![],
                stderr: vec![],
                wasm: Some(b"\0asm\x01\0\0\0".to_vec()),
            });
        (Duration::ZERO, result)
    });
    let p = broker.projects.get_mut("project").unwrap();
    let running = receipt(p, id, Status::Running);
    p.jobs.insert(
        id.into(),
        Job {
            receipt: running,
            cancel: Arc::new(AtomicBool::new(false)),
            worker: Some(worker),
            products: vec![],
        },
    );
    let cli = broker.authorize("project", READER)?;
    let mcp = broker.authorize(
        "project",
        Grants {
            build: true,
            ..READER
        },
    )?;
    assert!(matches!(
        broker.dispatch(&cli, Request::Status { job: id.into() })?,
        Response::Status {
            status: Status::Running,
            ..
        }
    ));
    assert!(broker
        .dispatch(&mcp, Request::Result { job: id.into() })
        .is_err());
    assert!(broker
        .dispatch(&mcp, Request::List { job: id.into() })
        .is_err());
    assert!(broker
        .dispatch(
            &mcp,
            Request::Get {
                job: id.into(),
                artifact: "stdout".into(),
                offset: 0,
                length: 1
            }
        )
        .is_err());
    let busy = broker.dispatch(
        &mcp,
        Request::Submit {
            recipe: Recipe::Build,
            entry: "example.watt".into(),
        },
    );
    assert!(matches!(busy, Err(err) if err.to_string() == "local broker worker busy"));
    release.send(())?;
    // The test owns this synthetic worker and may join it directly.
    broker.projects.get_mut("project").unwrap().result(id)?;
    assert!(
        matches!(broker.dispatch(&mcp, Request::Result { job: id.into() })?,
        Response::Result { receipt } if receipt.status == Status::Succeeded)
    );
    Ok(())
}

#[test]
fn broker_rejects_directory_identity_aliases_and_nested_paths() -> Result<()> {
    let (_cleanup, p) = fixture("project")?;
    let child = p.root.join("nested");
    fs::create_dir(&child)?;
    let parent_id = directory(&p.root)?;
    let child_id = directory(&child)?;
    assert_ne!(parent_id, child_id);
    // Same directory, distinct lexical alias with the same stored identity,
    // and nested directories with different inode IDs must all be denied.
    // The alias is a synthetic identity check; no bind mount is performed.
    assert!(disjoint((&p.root, parent_id), (&p.root, parent_id)).is_err());
    assert!(disjoint((&p.root, parent_id), (&p.output, parent_id)).is_err());
    assert!(disjoint((&p.root, parent_id), (&child, child_id)).is_err());
    assert!(disjoint((&child, child_id), (&p.root, parent_id)).is_err());
    assert!(disjoint((&p.root, parent_id), (&p.output, p.output_id)).is_ok());
    let mut invalid = p;
    invalid.storage_id = invalid.root_id;
    let mut broker = Broker::new(1, 1)?;
    assert!(matches!(broker.register(invalid), Err(err)
        if err.to_string() == "project directory identity changed"));
    assert!(broker.projects.is_empty());
    Ok(())
}

#[test]
fn broker_rejects_and_reaps_preexisting_active_worker() -> Result<()> {
    use std::sync::atomic::Ordering;
    let (_cleanup, mut p) = fixture("active")?;
    let (_clean, clean) = fixture("clean")?;
    let id = "held";
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    let worker = std::thread::spawn(move || {
        // Hold the worker until Project's own drop cancels and reaps it.
        // A bounded deadline prevents a regression from hanging the suite.
        let start = std::time::Instant::now();
        while !flag.load(Ordering::Acquire) && start.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(1));
        }
        let result = if flag.load(Ordering::Acquire) {
            Err(anyhow::Error::new(execute::Cancelled))
        } else {
            Err(anyhow::anyhow!("synthetic worker timed out"))
        };
        (start.elapsed(), result)
    });
    let saved = receipt(&p, id, Status::Running);
    p.jobs.insert(
        id.into(),
        Job {
            receipt: saved,
            cancel: cancel.clone(),
            worker: Some(worker),
            products: vec![],
        },
    );
    let mut broker = Broker::new(2, 1)?;
    broker.register(clean)?;
    assert!(matches!(broker.register(p), Err(err)
        if err.to_string() == "project owns an unsettled worker"));
    assert!(cancel.load(Ordering::Acquire));
    assert_eq!(broker.projects.len(), 1);
    assert!(!broker.projects.contains_key("active"));
    Ok(())
}

#[test]
fn broker_checks_successful_recipe_outputs_before_returning_a_result_or_list() -> Result<()> {
    for (recipe, missing) in [
        (Recipe::Build, "unexpected build artifact manifest"),
        (Recipe::Test, "missing test output"),
    ] {
        let (_cleanup, mut p) = fixture("project")?;
        let diagnostic =
            || Product::new("stderr", "application/octet-stream", b"detail\n".to_vec());
        let output = match recipe {
            Recipe::Build => Product::new(
                "module.wasm",
                "application/wasm",
                b"\0asm\x01\0\0\0".to_vec(),
            ),
            Recipe::Test => Product::new(
                "stdout",
                "application/octet-stream",
                b"PASS test_main (1)\n".to_vec(),
            ),
        };
        let expected = output.info().clone();
        for (id, status, products) in [
            ("empty", Status::Succeeded, vec![]),
            ("diagnostic", Status::Succeeded, vec![diagnostic()]),
            ("complete", Status::Succeeded, vec![output]),
            ("failed", Status::Failed, vec![diagnostic()]),
        ] {
            let mut receipt = receipt(&p, id, status);
            receipt.identity.recipe = recipe;
            if status == Status::Failed {
                receipt.exit_code = Some(2);
            }
            p.jobs.insert(
                id.into(),
                Job {
                    receipt,
                    cancel: Arc::new(AtomicBool::new(false)),
                    worker: None,
                    products,
                },
            );
        }
        let mut broker = Broker::new(1, 1)?;
        broker.register(p)?;
        let reader = broker.authorize("project", READER)?;
        for id in ["empty", "diagnostic"] {
            for request in [
                Request::List { job: id.into() },
                Request::Result { job: id.into() },
            ] {
                assert!(
                    matches!(broker.dispatch(&reader, request), Err(err) if err.to_string() == missing)
                );
            }
        }
        for (id, status, item) in [
            ("complete", Status::Succeeded, expected),
            ("failed", Status::Failed, diagnostic().info().clone()),
        ] {
            assert!(
                matches!(broker.dispatch(&reader, Request::Result { job: id.into() })?,
                Response::Result { receipt } if receipt.status == status)
            );
            assert!(
                matches!(broker.dispatch(&reader, Request::List { job: id.into() })?,
                Response::List { artifacts, .. } if artifacts.as_slice() == std::slice::from_ref(&item))
            );
        }
        assert!(fs::read_dir(&broker.projects["project"].output)?
            .next()
            .is_none());
    }
    Ok(())
}

#[test]
fn broker_checks_each_chunk_grant_but_validates_each_immutable_product_only_once() -> Result<()> {
    use sha2::{Digest, Sha256};
    let (_cleanup, mut p) = fixture("project")?;
    let (_other_cleanup, other) = fixture("other")?;
    let size = 2 * CHUNK_BYTES as usize + 17;
    let source = (0..size).map(|i| (i % 251) as u8).collect::<Vec<_>>();
    p.limits.output_bytes = size as u64;
    let good = Product::new("stdout", "application/octet-stream", source.clone());
    let bad = good.corrupted_for_test();
    assert_eq!(good.info(), bad.info());
    for (id, product) in [("good", good), ("bad", bad)] {
        let mut saved = receipt(&p, id, Status::Succeeded);
        saved.identity.recipe = Recipe::Test;
        p.jobs.insert(
            id.into(),
            Job {
                receipt: saved,
                cancel: Arc::new(AtomicBool::new(false)),
                worker: None,
                products: vec![product],
            },
        );
    }
    let mut broker = Broker::new(2, 4)?;
    broker.register(p)?;
    broker.register(other)?;
    let cli = broker.authorize("project", READER)?;
    let mcp = broker.authorize("project", READER)?;
    let outsider = broker.authorize("other", READER)?;
    let denied = broker.authorize("project", EMPTY)?;
    let chunk = |job: &str, offset: u64, length: u32| Request::Get {
        job: job.into(),
        artifact: "stdout".into(),
        offset,
        length,
    };
    let checks = |broker: &Broker, id: &str| {
        broker.projects["project"]
            .product(id, "stdout")
            .unwrap()
            .validation_count()
    };
    // Unauthorized and invalid-bound requests do not validate or expose bytes.
    for session in [&outsider, &denied] {
        assert!(broker
            .dispatch(session, chunk("good", 0, CHUNK_BYTES))
            .is_err());
    }
    for (offset, length) in [
        (size as u64, 1),
        (u64::MAX, 1),
        (0, 0),
        (0, CHUNK_BYTES + 1),
    ] {
        assert!(broker
            .dispatch(&cli, chunk("good", offset, length))
            .is_err());
    }
    assert_eq!(checks(&broker, "good"), 0);
    let mut received = Vec::new();
    for (index, session) in [(0, &cli), (1, &mcp), (2, &cli)] {
        let offset = index * CHUNK_BYTES as u64;
        let Response::Get {
            artifact,
            offset: actual,
            bytes,
            ..
        } = broker.dispatch(session, chunk("good", offset, CHUNK_BYTES))?
        else {
            panic!("unexpected artifact chunk")
        };
        assert_eq!(actual, offset);
        assert_eq!(artifact.length, size as u64);
        assert_eq!(artifact.sha256, format!("{:x}", Sha256::digest(&source)));
        assert_eq!(
            bytes.len(),
            (size - offset as usize).min(CHUNK_BYTES as usize)
        );
        received.extend(bytes);
        assert_eq!(checks(&broker, "good"), 1);
    }
    assert_eq!(received, source);
    broker.revoke(&cli)?;
    assert!(broker.dispatch(&cli, chunk("good", 0, 1)).is_err());
    assert!(
        matches!(broker.dispatch(&mcp,chunk("good",0,1))?,Response::Get{bytes,..} if bytes==source[..1])
    );
    assert_eq!(checks(&broker, "good"), 1);
    // Same manifest digest, different sealed payload: no validation state
    // is shared across products, and repeated failed requests never return bytes.
    for offset in [0, CHUNK_BYTES as u64] {
        assert!(broker.dispatch(&mcp, chunk("bad", offset, 1)).is_err());
        assert_eq!(checks(&broker, "bad"), 1);
    }
    assert_eq!(checks(&broker, "good"), 1);
    Ok(())
}
