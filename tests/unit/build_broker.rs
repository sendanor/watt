use super::*;
use crate::build_jobs::tests::check_submission_reply;
use crate::build_jobs::{execute, Job, Limits, Product, Scratch};
use std::fs::{self, DirBuilder};
use std::os::unix::fs::DirBuilderExt;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn fixture(id: &str) -> Result<(Scratch, Project)> {
    fixture_with_compiler(id, None)
}

fn fixture_with_compiler(id: &str, cli: Option<std::path::PathBuf>) -> Result<(Scratch, Project)> {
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
    let compiler = if let Some(path) = cli {
        path
    } else {
        // Routing-only tests need just a small immutable identity.
        let path = dir.join("compiler");
        fs::write(&path, b"broker fixture")?;
        path
    };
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
        queued_for: None,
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
fn revocation_survives_a_detached_project() -> Result<()> {
    let (_root, project) = fixture("work")?;
    let mut broker = Broker::new(1, 1)?;
    broker.register(project)?;
    let owner = broker.authorize("work", READER)?;
    let marker = broker.binding(&owner)?;
    // Model teardown in the opposite order. The session must stay revoked
    // even if the same project is subsequently attached again.
    let project = broker.projects.remove("work").unwrap();
    broker.revoke(&owner)?;
    assert!(!broker.live_binding(&owner, &marker)?);
    broker.register(project)?;
    assert!(broker.binding(&owner).is_err());
    let next = broker.authorize("work", READER)?;
    assert!(broker.live_binding(&next, &broker.binding(&next)?)?);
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
                profile_manifest: None,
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

struct MaintenanceFixture {
    root: Scratch,
    compiler: std::path::PathBuf,
    profiles: std::path::PathBuf,
    pool: crate::build_jobs::admission::Pool,
}
impl MaintenanceFixture {
    fn new() -> Result<Self> {
        Self::with_capacity(32)
    }
    fn with_capacity(jobs: usize) -> Result<Self> {
        use crate::build_jobs::admission::{Budget, Pool};
        use std::os::unix::fs::PermissionsExt;
        let root = std::path::PathBuf::from(std::env::var_os("HOME").context("private HOME")?)
            .canonicalize()?
            .join(format!(
                "watt-broker-reap-{}-{}",
                std::process::id(),
                SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
            ));
        DirBuilder::new().mode(0o700).create(&root)?;
        let cleanup = Scratch(root.clone());
        let profiles = root.join("profiles");
        DirBuilder::new().mode(0o700).create(&profiles)?;
        let compiler = root.join("compiler");
        fs::write(&compiler, b"#!/bin/sh\nprintf 'PASS fixture\\n'\n")?;
        fs::set_permissions(&compiler, fs::Permissions::from_mode(0o500))?;
        let pool = Pool::initialize_new(
            &root.join("ledger"),
            Budget {
                tasks: 16,
                cpus: [0, 1].into_iter().collect(),
                memory: 100,
                disk: 100,
                jobs,
            },
        )?;
        Ok(Self {
            root: cleanup,
            compiler,
            profiles,
            pool,
        })
    }
    fn project(&self, id: &str) -> Result<Project> {
        let base = self.root.0.join(id);
        DirBuilder::new().mode(0o700).create(&base)?;
        let root = base.join("source");
        let storage = base.join("jobs");
        let output = base.join("output");
        for path in [&root, &storage, &output] {
            DirBuilder::new().mode(0o700).create(path)?;
        }
        fs::write(root.join("short.watt"), "(module)")?;
        Project::open_reserved(
            id.into(),
            root,
            storage,
            output,
            Limits {
                files: 2,
                input_bytes: 4096,
                output_bytes: 4096,
                time: Duration::from_secs(8),
                jobs: 8,
            },
            self.compiler.clone(),
            &crate::build_jobs::digest(&self.compiler)?,
        )
    }
    fn policy(&self, cpu: u32) -> Result<crate::build_jobs::reserved::Policy> {
        crate::build_jobs::reserved::Policy::new(
            self.pool.clone(),
            [cpu].into_iter().collect(),
            40,
            40,
            self.profiles.clone(),
        )
    }
    fn available(&self) -> crate::build_jobs::admission::Available {
        crate::build_jobs::admission::Available {
            tasks: 16,
            cpus: [0, 1].into_iter().collect(),
            memory: 100,
            disk: 100,
        }
    }
    fn held(
        &self,
        p: &mut Project,
        policy: &crate::build_jobs::reserved::Policy,
        name: &str,
        safe: bool,
    ) -> Result<std::path::PathBuf> {
        let dir = p.storage.join(name);
        DirBuilder::new().mode(0o700).create(&dir)?;
        let mut reservation = policy.prepare(p, name, Scratch(dir.clone()), false, None)?;
        assert!(reservation.start(&self.available())?);
        // Deliberately withhold the no-process/reap proof for the orphan
        // fixture. No actual child is launched by this helper.
        if !safe {
            reservation.before_spawn();
        }
        p.reservations.insert(name.into(), reservation);
        Ok(dir)
    }
}

// A tick may consult the host only for a live, eligible queue.
fn maintenance_tick(
    broker: &mut Broker,
    observation: Option<&crate::build_jobs::admission::Available>,
) -> Result<()> {
    broker.maintain_pending(|| {
        Ok(observation
            .expect("sampled without an eligible queue")
            .clone())
    })
}

#[test]
fn maintenance_tick_attempts_one_reservation_and_advances_even_on_busy_gate() -> Result<()> {
    let f = MaintenanceFixture::new()?;
    let mut b = Broker::new(2, 2)?;
    // A listener can drain maintenance before its first registration.
    b.reap_finished()?;
    maintenance_tick(&mut b, None)?;
    b.register(f.project("a")?)?;
    b.register(f.project("b")?)?;
    let p0 = f.policy(0)?;
    let p1 = f.policy(1)?;
    let a = f.held(b.projects.get_mut("a").unwrap(), &p0, "a-held", true)?;
    let c = f.held(b.projects.get_mut("b").unwrap(), &p1, "b-held", true)?;
    // The same immediate submission must distinguish temporary contention
    // from a replaced active root. Neither failure may strand a new ticket.
    let mut candidate = f.project("candidate")?;
    let submit = |project: &mut Project| {
        project.submit_inner(
            Recipe::Test,
            crate::build_jobs::Input::Source(Path::new("short.watt")),
            None,
            Some((
                &p0,
                crate::build_jobs::AdmissionMode::Immediate(&f.available()),
            )),
            check_submission_reply,
        )
    };
    let busy = submit(&mut candidate).unwrap_err();
    assert_eq!(
        busy.downcast_ref::<std::io::Error>().map(|e| e.kind()),
        Some(std::io::ErrorKind::WouldBlock)
    );
    assert!(candidate.reservations.is_empty());
    let saved = a.with_extension("original");
    fs::rename(&a, &saved)?;
    DirBuilder::new().mode(0o700).create(&a)?;
    let drift = submit(&mut candidate).unwrap_err();
    assert!(drift
        .to_string()
        .contains("resource changed opening pinned identity"));
    assert!(candidate.reservations.is_empty());
    fs::remove_dir(&a)?;
    fs::rename(&saved, &a)?;
    let gate = std::fs::File::open(f.root.0.join("ledger/gate"))?;
    gate.lock()?;
    let err = b.reap_finished().unwrap_err();
    assert_eq!(
        err.downcast_ref::<std::io::Error>().map(|e| e.kind()),
        Some(std::io::ErrorKind::WouldBlock)
    );
    assert!(a.is_dir() && c.is_dir());
    // B fails during submission, then A fails again on the host tick.
    b.maintain_on_submit();
    let combined = b.reap_finished().unwrap_err();
    let detail = format!("{combined:#}");
    assert!(detail.contains("first failure: reap project b"));
    assert!(detail.contains("reap project a"));
    assert!(a.is_dir() && c.is_dir());
    drop(gate);
    // Cursor advances after failed A, so B releases on the second tick only.
    b.reap_finished()?;
    assert!(a.is_dir() && !c.exists());
    assert!(b.projects["a"].reservations.contains_key("a-held"));
    b.reap_finished()?;
    assert!(!a.exists());
    assert!(b.projects["a"].reservations.is_empty());
    // A hold on the first ticket must not starve a later one in the
    // same project. Both CPU slots are now free.
    let first = f.held(&mut candidate, &p0, "first", true)?;
    let second = f.held(&mut candidate, &p1, "second", true)?;
    let gate = fs::File::open(f.root.0.join("ledger/gate"))?;
    gate.lock()?;
    let error = candidate.retry_one_settled_reservation(false).unwrap_err();
    assert_eq!(
        error.downcast_ref::<std::io::Error>().unwrap().kind(),
        std::io::ErrorKind::WouldBlock
    );
    drop(gate);
    candidate.retry_one_settled_reservation(false)?;
    assert!(first.is_dir() && !second.exists());
    candidate.retry_one_settled_reservation(false)?;
    assert!(!first.exists() && candidate.reservations.is_empty());
    let admitted = submit(&mut candidate)?;
    assert_eq!(candidate.result(&admitted.job)?.status, Status::Succeeded);
    assert!(candidate.reservations.is_empty());
    Ok(())
}

#[test]
fn retained_orphan_blocks_conflicts_and_legacy_but_not_disjoint_reserved_worker() -> Result<()> {
    let f = MaintenanceFixture::new()?;
    let mut b = Broker::new(2, 1)?;
    b.register(f.project("a-orphan")?)?;
    b.register(f.project("b-light")?)?;
    let p0 = f.policy(0)?;
    let p1 = f.policy(1)?;
    let orphan = f.held(
        b.projects.get_mut("a-orphan").unwrap(),
        &p0,
        "orphan",
        false,
    )?;
    b.reservation_pool = Some(f.pool.clone());
    let session = b.authorize(
        "b-light",
        Grants {
            build: false,
            test: true,
            read: true,
            cancel: true,
        },
    )?;
    // First maintenance visits the older orphan and refuses release. Independent
    // CPU1, same verified pool, must still be admitted by the real ledger.
    let short = b.submit_reserved(
        &session,
        Recipe::Test,
        Path::new("short.watt"),
        &p1,
        &f.available(),
    )?;
    let deadline = std::time::Instant::now() + Duration::from_secs(4);
    loop {
        if matches!(
            b.dispatch(
                &session,
                Request::Status {
                    job: short.job.clone()
                }
            )?,
            Response::Status {
                status: Status::Succeeded,
                ..
            }
        ) {
            break;
        }
        ensure!(
            std::time::Instant::now() < deadline,
            "short reserved fixture timed out"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(orphan.is_dir() && b.projects["a-orphan"].reservations.contains_key("orphan"));
    let conflict = b
        .submit_reserved(
            &session,
            Recipe::Test,
            Path::new("short.watt"),
            &p0,
            &f.available(),
        )
        .unwrap_err();
    assert!(conflict.to_string().contains("host admission busy"));
    assert!(
        matches!(b.dispatch(&session,Request::Submit{recipe:Recipe::Test,entry:"short.watt".into()}),Err(err) if err.to_string()=="local broker worker busy")
    );
    assert!(orphan.is_dir());
    // Both failed attempts on A fell on submissions. Host ticks must see
    // the fault even when their own turn always lands on healthy B.
    for expected in [2, 1] {
        if expected == 1 {
            let denied = b.dispatch(
                &session,
                Request::Submit {
                    recipe: Recipe::Test,
                    entry: "short.watt".into(),
                },
            );
            let Err(error) = denied else {
                panic!("legacy job admitted")
            };
            assert_eq!(error.to_string(), "local broker worker busy");
        }
        let error = b.reap_finished().unwrap_err();
        let detail = format!("{error:#}");
        assert!(detail.contains(&format!("submission maintenance failures: {expected}")));
        assert!(detail.contains("a-orphan") && detail.contains("not confirmed stopped and reaped"));
        assert!(orphan.is_dir());
    }
    // The test created this reservation without any child; now explicitly
    // provide that no-launch proof and permit its own durable release.
    b.projects
        .get_mut("a-orphan")
        .unwrap()
        .reservations
        .get_mut("orphan")
        .unwrap()
        .spawn_failed();
    for _ in 0..2 {
        b.reap_finished()?;
    }
    assert!(!orphan.exists());
    Ok(())
}

#[test]
fn broker_withholds_sealed_chunks_until_the_reservation_is_released() -> Result<()> {
    let f = MaintenanceFixture::new()?;
    let mut b = Broker::new(1, 1)?;
    b.register(f.project("read")?)?;
    let session = b.authorize(
        "read",
        Grants {
            build: false,
            test: true,
            read: true,
            cancel: false,
        },
    )?;
    let job = b
        .submit_reserved(
            &session,
            Recipe::Test,
            Path::new("short.watt"),
            &f.policy(0)?,
            &f.available(),
        )?
        .job;
    let deadline = Instant::now() + Duration::from_secs(4);
    while !b.projects["read"].jobs[&job]
        .worker
        .as_ref()
        .unwrap()
        .is_finished()
    {
        ensure!(Instant::now() < deadline, "reserved fixture timed out");
        std::thread::sleep(Duration::from_millis(5));
    }
    let get = || Request::Get {
        job: job.clone(),
        artifact: "stdout".into(),
        offset: 0,
        length: 4,
    };
    let gate = std::fs::File::open(f.root.0.join("ledger/gate"))?;
    gate.lock()?;
    for request in [
        Request::Status { job: job.clone() },
        Request::Result { job: job.clone() },
        Request::List { job: job.clone() },
        get(),
    ] {
        let started = Instant::now();
        let Err(error) = b.dispatch(&session, request) else {
            panic!("published before durable reservation retirement");
        };
        assert_eq!(
            error.downcast_ref::<std::io::Error>().map(|e| e.kind()),
            Some(std::io::ErrorKind::WouldBlock)
        );
        assert!(started.elapsed() < Duration::from_millis(250));
        assert!(b.projects["read"].reservations.contains_key(&job));
    }
    drop(gate);
    let Response::Get { bytes, .. } = b.dispatch(&session, get())? else {
        panic!("missing product")
    };
    assert_eq!(bytes, b"PASS");
    assert!(b.projects["read"].reservations.is_empty());
    assert!(matches!(
        b.dispatch(&session, Request::Status { job: job.clone() })?,
        Response::Status {
            status: Status::Succeeded,
            ..
        }
    ));
    assert!(
        matches!(b.dispatch(&session, Request::Result { job: job.clone() })?,
        Response::Result { receipt } if receipt.status == Status::Succeeded)
    );
    assert!(matches!(b.dispatch(&session, Request::List { job })?,
        Response::List { artifacts, .. } if artifacts.iter().any(|a| a.name == "stdout")));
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

fn complete_example(broker: &mut Broker, id: &str) -> Result<u64> {
    let project = broker.projects.get_mut("guarded").unwrap();
    let (_, input) = project.observe(Path::new("example.watt"))?;
    let mut saved = receipt(project, id, Status::Succeeded);
    saved.identity.generation = input.number;
    saved.identity.snapshot.clone_from(&input.snapshot);
    project.current = Some(input.clone());
    project.jobs.insert(
        id.into(),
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
    Ok(input.number)
}

fn pull(id: &str, name: &str) -> Request {
    Request::Pull {
        job: id.into(),
        artifact: "module.wasm".into(),
        destination: name.into(),
    }
}

#[test]
fn broker_delivers_memory64_without_granting_ordinary_run_or_test() -> Result<()> {
    use sha2::{Digest, Sha256};

    // Use the ordinary CLI next to deps/. The broker supplies --no-cache.
    let cli = std::env::current_exe()?
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("watt");
    let (_keep, project) = fixture_with_compiler("wide", Some(cli))?;
    let source = include_str!("../memory64/access.wat.txt");
    fs::write(project.root.join("wide.wat"), source)?;
    let installed = project.output.join("wide.wasm");
    let mut broker = Broker::new(1, 1)?;
    let editor = broker.register_coordinated(project)?;
    let session = broker.authorize_pull(
        &editor,
        Grants {
            build: true,
            ..READER
        },
    )?;
    let Response::Submit { identity } = broker.dispatch(
        &session,
        Request::Submit {
            recipe: Recipe::Build,
            entry: "wide.wat".into(),
        },
    )?
    else {
        anyhow::bail!("expected build submission");
    };
    let job = identity.job;
    // Join this test's one worker without polling or synthesizing a receipt.
    let result = broker.projects.get_mut("wide").unwrap().result(&job)?;
    assert_eq!(result.status, Status::Succeeded, "{result:?}");
    assert_eq!(result.exit_code, Some(0));
    let Response::List { artifacts, .. } =
        broker.dispatch(&session, Request::List { job: job.clone() })?
    else {
        anyhow::bail!("expected artifact list");
    };
    let item = artifacts
        .iter()
        .find(|a| a.name == "module.wasm")
        .context("missing module")?;
    let Response::Get {
        artifact, bytes, ..
    } = broker.dispatch(
        &session,
        Request::Get {
            job: job.clone(),
            artifact: item.name.into(),
            offset: 0,
            length: CHUNK_BYTES,
        },
    )?
    else {
        anyhow::bail!("expected module bytes");
    };
    // Omit generated debug names from the WAT reference as C0 does.
    // Compare every core byte, including the 2^32 offset.
    let expected = crate::compiler::hints::strip_custom(&wat::parse_str(source)?)?;
    assert_eq!(bytes, expected);
    assert_eq!(&artifact, item);
    assert_eq!(item.length, bytes.len() as u64);
    assert_eq!(item.sha256, format!("{:x}", Sha256::digest(&bytes)));
    assert!(matches!(
        broker.dispatch(&session, pull(&job, "wide.wasm"))?,
        Response::Pull { artifact, .. } if &artifact == item
    ));
    let saved = fs::read(&installed)?;
    assert_eq!(saved, bytes);

    let suite = wat::parse_str(
        r#"(module
        (import "target" "main" (func (result i32)))
        (func (export "test_main") (result i32) call 0 i32.const 42 i32.eq))"#,
    )?;
    for error in [
        crate::host::run(&saved, "main").unwrap_err(),
        crate::host::test(&suite, &saved).unwrap_err(),
    ] {
        assert!(error.is::<crate::host::Rejection>(), "{error:#}");
        assert_eq!(
            error.to_string(),
            "WebAssembly memory64 is not supported by the Wasmtime runtime"
        );
    }
    assert_eq!(fs::read(installed)?, bytes);
    Ok(())
}

#[test]
fn broker_requires_a_separate_install_grant_and_never_replaces_output() -> Result<()> {
    use std::os::unix::fs::{symlink, MetadataExt};
    let (_keep, p) = fixture("guarded")?;
    fs::write(p.root.join("example.watt"), "(module)")?;
    let out = p.output.clone();
    let mut broker = Broker::new(1, 2)?;
    let editor = broker.register_coordinated(p)?;
    let (_other, other) = fixture("guarded")?;
    let mut foreign = Broker::new(1, 1)?;
    let foreign_editor = foreign.register_coordinated(other)?;
    assert!(broker.authorize_pull(&foreign_editor, READER).is_err());
    assert!(broker.authorize_pull(&editor, EMPTY).is_err());
    let reader = broker.authorize("guarded", READER)?;
    let writer = broker.authorize_pull(&editor, READER)?;
    assert_eq!(complete_example(&mut broker, "first")?, 1);
    let request = || pull("first", "out.wasm");
    assert!(broker.dispatch(&reader, request()).is_err());
    assert!(broker
        .dispatch(&writer, pull("first", "../escaped"))
        .is_err());
    assert!(fs::read_dir(&out)?.next().is_none());
    // A reply that cannot fit the transport must leave the destination free.
    let install = |broker: &mut Broker, budget: usize| {
        broker.dispatch_checked(&writer, request(), &|reply| {
            assert!(matches!(reply, Response::Pull {job,artifact,destination}
                if job=="first" && artifact.length==8 && destination=="out.wasm"));
            let encoded = serde_json::to_vec(reply)?;
            anyhow::ensure!(encoded.len() <= budget, "pull reply exceeds budget");
            Ok(())
        })
    };
    let refused = install(&mut broker, 32);
    assert_eq!(
        refused.err().unwrap().to_string(),
        "pull reply exceeds budget"
    );
    assert!(fs::read_dir(&out)?.next().is_none());
    let result = install(&mut broker, 4096)?;
    assert!(matches!(result, Response::Pull {job,artifact,destination}
        if job=="first" && artifact.length==8 && destination=="out.wasm"));
    let file = out.join("out.wasm");
    let meta = fs::symlink_metadata(&file)?;
    assert_eq!(meta.nlink(), 1);
    assert_eq!(meta.mode() & 0o777, 0o600);
    assert_eq!(fs::read(&file)?, b"\0asm\x01\0\0\0");
    fs::write(&file, b"local edit")?;
    symlink("out.wasm", out.join("link"))?;
    symlink("missing", out.join("dangling"))?;
    for name in ["out.wasm", "link", "dangling"] {
        assert!(broker.dispatch(&writer, pull("first", name)).is_err());
    }
    assert_eq!(fs::read(&file)?, b"local edit");
    assert_eq!(fs::metadata(&file)?.ino(), meta.ino());
    assert_eq!(fs::read_link(out.join("link"))?, Path::new("out.wasm"));
    assert_eq!(fs::read_link(out.join("dangling"))?, Path::new("missing"));
    broker.revoke(&writer)?;
    assert!(broker.dispatch(&writer, pull("first", "fresh")).is_err());
    assert_eq!(fs::read_dir(out)?.count(), 3);
    drop(broker);
    assert_eq!(
        editor.edit(|_| Ok(())).unwrap_err().to_string(),
        "workspace closed"
    );
    Ok(())
}

#[test]
fn broker_observes_editor_revisions_even_when_the_bytes_return_to_the_original() -> Result<()> {
    let (_keep, p) = fixture("guarded")?;
    let source = p.root.join("example.watt");
    fs::write(&source, "(module $a)")?;
    let out = p.output.clone();
    let mut broker = Broker::new(1, 1)?;
    let editor = broker.register_coordinated(p)?;
    let writer = broker.authorize_pull(&editor, READER)?;
    assert_eq!(complete_example(&mut broker, "before")?, 1);
    assert_eq!(complete_example(&mut broker, "same")?, 1);
    let request = || pull("before", "out.wasm");
    editor.edit(|root| {
        let busy = broker.dispatch(&writer, request()).err().unwrap();
        assert_eq!(busy.to_string(), "workspace busy");
        assert!(fs::read_dir(&out)?.next().is_none());
        assert!(complete_example(&mut broker, "during").is_err());
        fs::write(root.join("example.watt"), "(module $b)")?;
        Ok(())
    })?;
    editor.edit(|root| {
        fs::write(root.join("example.watt"), "(module $a)")?;
        Ok(())
    })?;
    // Neither edit submitted a job. A content-only check would accept this.
    let stale = broker.dispatch(&writer, request()).err().unwrap();
    assert_eq!(stale.to_string(), "project edited since submission");
    assert_eq!(complete_example(&mut broker, "after")?, 2);
    assert!(broker.dispatch(&writer, request()).is_err());
    assert!(matches!(broker.dispatch(&writer, Request::Get {
        job:"before".into(),artifact:"module.wasm".into(),offset:0,length:8,
    })?,Response::Get{bytes,..} if bytes==b"\0asm\x01\0\0\0"));
    let failed: Result<()> = editor.edit(|_| anyhow::bail!("interrupted save"));
    assert!(failed.is_err());
    assert!(broker.dispatch(&writer, pull("after", "old")).is_err());
    assert_eq!(complete_example(&mut broker, "last")?, 3);
    // A changed file also fails the final live snapshot check.
    fs::write(&source, "(module $b)")?;
    assert!(broker.dispatch(&writer, pull("last", "invalid")).is_err());
    assert!(fs::read_dir(out)?.next().is_none());
    // A panic while saving must permanently withhold subsequent edits.
    let interrupted =
        std::panic::catch_unwind(|| editor.edit::<()>(|_| panic!("save interrupted")));
    assert!(interrupted.is_err());
    let refused = editor.edit(|_| Ok(())).unwrap_err();
    assert_eq!(refused.to_string(), "workspace edit interrupted");
    Ok(())
}

#[test]
fn abandoned_install_leaves_a_replacement_file_alone() -> Result<()> {
    let (_keep, p) = fixture("staged")?;
    let path = p.output.join(".private.part");
    let staged = crate::build_jobs::Staged {
        file: fs::File::create_new(&path)?,
        path: path.clone(),
    };
    fs::rename(&path, p.output.join("moved"))?;
    // A second abandoned stage may already have lost its name altogether.
    let orphan = crate::build_jobs::Staged {
        file: fs::File::create_new(&path)?,
        path: path.clone(),
    };
    fs::remove_file(&path)?;
    drop(orphan);
    assert!(!path.try_exists()?);
    assert!(p.output.join("moved").is_file());
    fs::write(&path, b"replacement")?;
    drop(staged);
    assert_eq!(fs::read(path)?, b"replacement");
    Ok(())
}

#[test]
fn queued_admission_wait_deadline_retires_only_its_ticket() -> Result<()> {
    let fixture = MaintenanceFixture::new()?;
    let mut broker = Broker::new(2, 1)?;
    broker.register(fixture.project("idle")?)?;
    broker.register(fixture.project("queued")?)?;
    let session = broker.authorize(
        "queued",
        Grants {
            build: false,
            test: true,
            read: true,
            cancel: true,
        },
    )?;
    let policy = fixture.policy(0)?;
    let identity = broker.submit_checked(
        &session,
        Recipe::Test,
        Path::new("short.watt"),
        &policy,
        None,
        check_submission_reply,
    )?;
    let job = &identity.job;
    let project = broker.projects.get_mut("queued").unwrap();
    let scratch = project.storage.join(job);
    assert!(scratch.is_dir());
    assert_eq!(project.status(job)?, Status::Queued);
    // Deterministically age the captured monotonic admission instant. Never
    // sleep for the configured deadline or run even the sealed fixture.
    let expired = project.limits.time + Duration::from_secs(1);
    project.pending.as_mut().unwrap().since = std::time::Instant::now() - expired;
    maintenance_tick(&mut broker, None)?;
    assert_eq!(broker.pending_cursor.as_deref(), Some("idle"));
    assert!(broker.has_pending(&session)?);
    maintenance_tick(&mut broker, None)?;
    let project = broker.projects.get_mut("queued").unwrap();
    let receipt = project.result(job)?;
    assert_eq!(receipt.status, Status::Failed);
    assert_eq!(receipt.identity.job, *job);
    assert_eq!(receipt.elapsed, Duration::ZERO);
    assert!(receipt.queued_for.unwrap() >= expired);
    assert_eq!(
        receipt.error.as_deref(),
        Some("host admission wait deadline exceeded")
    );
    assert!(!scratch.exists());
    assert!(!fixture.profiles.join(job).exists());
    assert!(project.reservations.is_empty());
    assert!(project.pending.is_none());
    Ok(())
}

#[test]
fn queued_owner_revocation_or_cancellation_removes_start_authority_before_release() -> Result<()> {
    for (revoke, detached) in [(true, false), (false, false), (false, true)] {
        let f = MaintenanceFixture::new()?;
        let mut b = Broker::new(1, 2)?;
        b.register(f.project("work")?)?;
        let grants = Grants {
            build: false,
            test: true,
            read: true,
            cancel: true,
        };
        let owner = b.authorize("work", grants)?;
        let other = b.authorize("work", grants)?;
        let id = b
            .submit_checked(
                &owner,
                Recipe::Test,
                Path::new("short.watt"),
                &f.policy(0)?,
                None,
                check_submission_reply,
            )?
            .job;
        let scratch = b.projects["work"].storage.join(&id);
        assert!(b.has_pending(&owner)?);
        assert!(!b.has_pending(&other)?);
        assert!(b.advance_pending(&other, &f.available()).is_err());
        let gate = fs::File::open(f.root.0.join("ledger/gate"))?;
        gate.lock()?;
        let parked = fs::read(f.root.0.join("ledger/ledger"))?;
        let error = b
            .maintain_pending(|| anyhow::bail!("malformed host sample"))
            .unwrap_err();
        assert!(error.is::<PendingObservationFailure>());
        assert_eq!(error.to_string(), "queued build host observation failed");
        assert!(matches!(
            b.dispatch(&other, Request::Status { job: id.clone() })?,
            Response::Status {
                status: Status::Queued,
                ..
            }
        ));
        assert_eq!(fs::read(f.root.0.join("ledger/ledger"))?, parked);
        assert!(b
            .dispatch(&other, Request::Result { job: id.clone() })
            .is_err());
        if detached {
            // If session ownership has already disappeared, maintenance
            // must withdraw the queued ticket before consulting the host.
            b.sessions.remove(&owner.id).unwrap();
            let err = maintenance_tick(&mut b, None).unwrap_err();
            assert_eq!(
                err.downcast_ref::<std::io::Error>().map(|e| e.kind()),
                Some(std::io::ErrorKind::WouldBlock)
            );
        } else if revoke {
            b.revoke(&owner)?;
        } else {
            let Err(error) = b.dispatch(&owner, Request::Cancel { job: id.clone() }) else {
                anyhow::bail!("published cancellation before durable retirement");
            };
            assert!(error.is::<crate::build_jobs::Unconfirmed>());
        }
        let project = &b.projects["work"];
        assert!(project.pending.is_none());
        assert_eq!(project.jobs[&id].receipt.status, Status::Cancelled);
        assert!(project.jobs[&id].worker.is_none());
        assert!(project.completed(&id).is_err());
        assert!(!scratch.join("input").exists());
        assert!(scratch.is_dir());
        maintenance_tick(&mut b, None)?;
        drop(gate);
        b.reap_finished()?;
        assert!(!scratch.exists());
        assert!(!f.profiles.join(&id).exists());
        let receipt = &b.projects["work"].completed(&id)?.receipt;
        assert_eq!(receipt.status, Status::Cancelled);
        assert!(receipt.queued_for.is_some());
        assert_eq!(receipt.elapsed, Duration::ZERO);
        assert_eq!(
            fs::read_to_string(f.root.0.join("ledger/ledger"))?
                .lines()
                .count(),
            1
        );
    }
    Ok(())
}

#[test]
fn rejected_ticket_leaves_no_private_paths_or_blocked_service() -> Result<()> {
    let f = MaintenanceFixture::with_capacity(1)?;
    let policy = f.policy(0)?;
    let service = |name| -> Result<_> {
        let mut b = Broker::new(1, 1)?;
        b.register(f.project(name)?)?;
        let session = b.authorize(
            name,
            Grants {
                build: false,
                test: true,
                read: true,
                cancel: true,
            },
        )?;
        Ok((b, session))
    };
    let (mut a, sa) = service("first")?;
    let (mut b, sb) = service("second")?;
    let submit = |b: &mut Broker, s: &Session| {
        b.submit_checked(
            s,
            Recipe::Test,
            Path::new("short.watt"),
            &policy,
            None,
            check_submission_reply,
        )
    };
    let one = submit(&mut a, &sa)?;
    let before = fs::read(f.root.0.join("ledger/ledger"))?;
    assert!(submit(&mut b, &sb).is_err());
    assert_eq!(fs::read(f.root.0.join("ledger/ledger"))?, before);
    assert_eq!(fs::read_dir(f.profiles.clone())?.count(), 1);
    assert!(fs::read_dir(&b.projects["second"].storage)?
        .next()
        .is_none());
    a.dispatch(&sa, Request::Cancel { job: one.job })?;
    let two = submit(&mut b, &sb)?;
    b.dispatch(&sb, Request::Cancel { job: two.job })?;
    assert_eq!(fs::read_dir(&f.profiles)?.count(), 0);
    Ok(())
}

#[test]
fn compiler_feature_admission_is_operator_pinned_and_project_scoped() -> Result<()> {
    use crate::build_jobs::compiler_features as feature;
    let (_a, a) = fixture("compiler-a")?;
    fs::write(a.root.join("existing.watt"), "(module)")?;
    let (_b, b) = fixture("compiler-b")?;
    let mut broker = Broker::new(2, 4)?;
    broker.register(a)?;
    broker.register(b)?;
    let grant = Grants {
        test: true,
        ..EMPTY
    };
    let session = broker.authorize("compiler-a", grant)?;
    let other = broker.authorize("compiler-b", grant)?;
    let reader = broker.authorize("compiler-a", READER)?;
    let identity = feature::Identity {
        snapshot: [1; 32],
        build: [2; 32],
        toolchain: [3; 32],
        adapter: [4; 32],
    };
    let profile = feature::ProfileId {
        name: "feature-a".into(),
        version: 1,
    };
    let case = feature::Case {
        phase: feature::Phase::Rust,
        target: "cli".into(),
        name: "exact_case".into(),
    };
    let make = |project: &str| {
        feature::Registry::new(
            project.into(),
            identity.clone(),
            vec![feature::Profile {
                id: profile.clone(),
                cases: vec![case.clone()],
                artifacts: vec![feature::ArtifactId {
                    phase: feature::Phase::Rust,
                    kind: feature::ArtifactKind::Report,
                    name: "report".into(),
                }],
            }],
        )
        .unwrap()
    };
    assert!(broker.register_compiler_features(make("unknown")).is_err());
    broker.register_compiler_features(make("compiler-a"))?;
    assert!(broker
        .register_compiler_features(make("compiler-a"))
        .is_err());
    let selected = broker.prepare_compiler_feature(
        &session,
        &profile,
        &identity,
        &identity,
        std::slice::from_ref(&case),
        [9; 32],
    )?;
    assert_eq!(selected.project(), "compiler-a");
    assert_eq!(selected.profile().cases, vec![case.clone()]);
    assert!(broker
        .prepare_compiler_feature(
            &other,
            &profile,
            &identity,
            &identity,
            std::slice::from_ref(&case),
            [9; 32]
        )
        .is_err());
    assert!(broker
        .prepare_compiler_feature(
            &reader,
            &profile,
            &identity,
            &identity,
            std::slice::from_ref(&case),
            [9; 32]
        )
        .is_err());
    let mut changed = identity.clone();
    changed.snapshot = [8; 32];
    assert!(broker
        .prepare_compiler_feature(
            &session,
            &profile,
            &changed,
            &changed,
            std::slice::from_ref(&case),
            [9; 32]
        )
        .is_err());
    assert!(broker
        .prepare_compiler_feature(&session, &profile, &identity, &identity, &[], [9; 32])
        .is_err());
    // Public wire protocol deliberately has no compiler-profile submission.
    assert!(serde_json::from_str::<Request>(
        r#"{"op":"submit","recipe":"Test","entry":"existing.watt"}"#
    )
    .is_ok());
    assert!(serde_json::from_str::<Request>(
        r#"{"op":"submit","recipe":"Test","entry":"existing.watt","profile":"feature-a"}"#
    )
    .is_err());
    assert!(broker
        .projects
        .values()
        .all(|project| project.jobs.is_empty()));
    Ok(())
}

fn rust_worker_policy(
    fixture: &MaintenanceFixture,
) -> Result<(
    crate::build_jobs::reserved::Policy,
    crate::build_jobs::admission::Available,
)> {
    use crate::build_jobs::{
        admission::{Available, Budget, Pool},
        reserved::Policy,
    };
    use rustix::thread::{sched_getaffinity, CpuSet};

    // The small synthetic fixture pool has fictitious CPU numbers and byte
    // budgets. Use a separate ledger with an actual inherited CPU for this job.
    let mask = sched_getaffinity(None)?;
    let cpu = (0..CpuSet::MAX_CPU)
        .find(|&n| mask.is_set(n))
        .context("no CPU")? as u32;
    let available = Available {
        cpus: [cpu].into(),
        memory: 1 << 30,
        disk: 1 << 29,
        tasks: 6,
    };
    let ledger = fixture.root.0.join("rust-ledger");
    let pool = Pool::initialize_new(
        &ledger,
        Budget {
            cpus: available.cpus.clone(),
            memory: available.memory,
            disk: available.disk,
            tasks: available.tasks,
            jobs: 1,
        },
    )?;
    let policy = Policy::new(
        pool,
        [cpu].into(),
        available.memory,
        available.disk,
        fixture.profiles.clone(),
    )?
    .tasks(6)
    .enforce()?;
    Ok((policy, available))
}

#[test]
fn reserved_rust_feature_runs_only_the_registered_libtest_cases() -> Result<()> {
    reserved_rust_feature(false)
}

#[test]
fn reserved_rust_profiles_verify_both_child_products() -> Result<()> {
    reserved_rust_feature(true)
}

// Rebuild the plan from admission and registration, without trusting the
// output roster, case names or raw digests to describe what was required.
fn check_rust_profiles(
    bytes: &[u8],
    receipt: &Receipt,
    root: &Path,
    candidate: &feature::Identity,
    target: &str,
    names: [&str; 2],
    ticket: [u8; 32],
) -> Result<()> {
    use crate::build_jobs::profile_manifest as pm;
    use serde_json::json;
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::MetadataExt;
    let meta = root.metadata()?;
    let worker = Sha256::new_with_prefix(b"watt-rust-worker-v1\0")
        .chain_update(ticket)
        .chain_update(serde_json::to_vec(&(
            meta.dev(),
            meta.ino(),
            1u64 << 30,
            1u64 << 29,
            3u64,
        ))?)
        .finalize()
        .into();
    let job = pm::Job {
        project: "rust".into(),
        job: receipt.identity.job.clone(),
        generation: receipt.identity.generation,
        submission: Sha256::digest(serde_json::to_vec(&receipt.identity)?).into(),
        worker,
        snapshot: candidate.snapshot,
        build: candidate.build,
        toolchain: candidate.toolchain,
        adapter: candidate.adapter,
        instrumentation: Sha256::new_with_prefix(b"watt-rust-instrument-coverage-v1\0")
            .chain_update(candidate.snapshot)
            .chain_update(candidate.build)
            .finalize()
            .into(),
    };
    let manifest: serde_json::Value = serde_json::from_slice(bytes)?;
    assert_eq!(manifest["version"], 1);
    assert_eq!(manifest["job"], json!(job));
    assert_eq!(fs::read_dir(root)?.count(), 2);
    let records = manifest["producers"].as_array().unwrap();
    assert_eq!(records.len(), 2);
    let cases = names.map(|name| pm::Case {
        phase: pm::Phase::Rust,
        target: target.into(),
        name: name.into(),
    });
    let mut producers = Vec::new();
    let mut total = 0;
    for role in [pm::Role::Discovery, pm::Role::Execution] {
        let process: pm::Pin = Sha256::new_with_prefix(b"watt-rust-leaf-process-v1\0")
            .chain_update(serde_json::to_vec(&(&job, role))?)
            .finalize()
            .into();
        let id = Sha256::new_with_prefix(b"watt-rust-leaf-slot-v1\0")
            .chain_update(process)
            .finalize()
            .into();
        let owned = if role == pm::Role::Execution {
            cases.to_vec()
        } else {
            vec![]
        };
        let raw = root.join(pm::slot_name(id, pm::Format::LlvmRaw));
        let meta = raw.symlink_metadata()?;
        assert!(meta.is_file() && meta.nlink() == 1 && meta.len() > 0);
        let mut hash = Sha256::new();
        std::io::copy(&mut fs::File::open(raw)?, &mut hash)?;
        let observed = pm::Observed {
            job: job.clone(),
            producer: id,
            process,
            object: candidate.build,
            role,
            format: pm::Format::LlvmRaw,
            completion: pm::Completion::Exited {
                code: 0,
                reaped: true,
                output_closed: true,
            },
            file: pm::FileId {
                device: meta.dev(),
                inode: meta.ino(),
            },
            length: meta.len(),
            sha256: hash.finalize().into(),
            results: owned
                .iter()
                .cloned()
                .map(|case| pm::CaseResult {
                    case,
                    outcome: pm::Outcome::Passed,
                })
                .collect(),
        };
        assert!(records.contains(&json!(observed)));
        total += meta.len();
        producers.push(pm::Producer {
            id,
            process,
            object: candidate.build,
            role,
            format: pm::Format::LlvmRaw,
            expected_exit: 0,
            cases: owned,
        });
    }
    let expected = pm::Expected::new(job, &cases, producers, 1 << 29)?;
    assert_eq!(manifest["profile_bytes"], total);
    assert_eq!(manifest["expected_sha256"], json!(expected.sha256()));
    let digest = Sha256::new_with_prefix(b"watt-coverage-manifest-v1\0")
        .chain_update(bytes)
        .finalize();
    println!("reserved Rust coverage manifest {digest:x} ({total} profile bytes)");
    println!("{}", std::str::from_utf8(bytes)?);
    Ok(())
}

fn reserved_rust_feature(profiled: bool) -> Result<()> {
    use crate::build_jobs::compiler_features as feature;
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::PermissionsExt;

    let mut fixture = MaintenanceFixture::new()?;
    let root = &fixture.root.0;
    let integrated = if profiled {
        std::env::var_os("WATT_COVERAGE_RUST_LEAF").map(std::path::PathBuf::from)
    } else {
        None
    };

    // An external instrumented leaf has a fixed, independently known
    // inventory. Never execute it to derive its own expected names or pin.
    let (leaf, leaf_pin) = if profiled {
        (
            std::env::var_os("WATT_TEST_RUST_LEAF"),
            std::env::var_os("WATT_TEST_RUST_LEAF_SHA256"),
        )
    } else {
        (None, None)
    };
    assert_eq!(
        leaf.is_some(),
        leaf_pin.is_some(),
        "incomplete instrumented fixture"
    );
    let target = if leaf.is_some() {
        "profile-leaf"
    } else {
        "watt"
    };
    let approved = [
        "build_jobs::compiler_features::tests::deterministic_selection_and_all_phases",
        "build_jobs::compiler_features::tests::invalid_registry_and_unsafe_ids_rejected",
    ];
    let (original, inventory, names, source, instrumented) = if let Some(work) = &integrated {
        // The entire reviewed inventory is the sealed source-tree manifest.
        // Never derive the expected cases, or whether profiles are required,
        // by probing the executable under test in the joint gate.
        assert!(leaf.is_none() && leaf_pin.is_none());
        assert_eq!(&work.canonicalize()?, work);
        let group = std::path::PathBuf::from(
            std::env::var_os("WATT_TEST_SCRATCH").context("missing group")?,
        );
        assert_eq!(group.parent(), Some(work.as_path()));
        let source = fs::read(work.join("reviewed-inventory.json"))?;
        assert_eq!(
            format!("{:x}", Sha256::digest(&source)),
            std::env::var("WATT_COVERAGE_INVENTORY_SHA256")?
        );
        let reviewed: serde_json::Value = serde_json::from_slice(&source)?;
        let inventory = serde_json::from_value(reviewed["targets"]["watt"].clone())?;
        let original = std::env::current_exe()?;
        let cli = original
            .parent()
            .and_then(Path::parent)
            .context("missing Cargo target")?
            .join("watt");
        fixture.compiler = root.join("reviewed-watt");
        fs::copy(cli, &fixture.compiler)?;
        fs::set_permissions(&fixture.compiler, fs::Permissions::from_mode(0o500))?;
        (original, inventory, approved, source, true)
    } else if let Some(path) = leaf {
        let path = std::path::PathBuf::from(path);
        assert!(path.is_absolute() && path.canonicalize()? == path);
        assert!(fs::symlink_metadata(&path)?.is_file());
        let names = ["isolated_worker_directory", "private_llvm_output_slot"];
        let inventory: Vec<String> = vec![
            names[0].into(),
            names[1].into(),
            "unselected_control".into(),
        ];
        (
            path,
            inventory,
            names,
            Sha256::digest(include_bytes!("../build-service/profile-leaf.rs")).to_vec(),
            true,
        )
    } else {
        // The ordinary unit binary must fail closed if the operator requests
        // profiles of an uninstrumented object. In a coverage build the same
        // two real WATT feature tests must produce a complete manifest.
        let original = std::env::current_exe()?;
        let probe = root.join("inventory.profraw");
        let listing = std::process::Command::new(&original)
            .args(["--list", "--format", "pretty"])
            .env("LLVM_PROFILE_FILE", &probe)
            .output()?;
        assert!(listing.status.success() && listing.stderr.is_empty());
        let inventory = std::str::from_utf8(&listing.stdout)?
            .lines()
            .filter_map(|s| s.strip_suffix(": test").map(str::to_owned))
            .collect();
        (
            original,
            inventory,
            approved,
            Sha256::digest(include_bytes!("../../src/build_jobs/compiler_features.rs")).to_vec(),
            probe.try_exists()?,
        )
    };
    let count = inventory.len();
    assert!(count > names.len());
    let executable = root.join("unit");
    fs::copy(&original, &executable)?;
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o500))?;
    let mut hash = Sha256::new();
    std::io::copy(&mut fs::File::open(original)?, &mut hash)?;
    let digest = hash.finalize();
    if let Some(expected) = leaf_pin {
        assert_eq!(expected, std::ffi::OsString::from(format!("{digest:x}")));
    }
    let build: [u8; 32] = digest.into();
    let mut project = fixture.project("rust")?;
    project.limits.output_bytes = 1 << 20;
    project.limits.time = Duration::from_secs(30);
    let snapshot = project.root.join("compiler.snapshot");
    fs::write(&snapshot, &source)?;
    fs::set_permissions(&snapshot, fs::Permissions::from_mode(0o400))?;
    let mut cli = Sha256::new();
    std::io::copy(&mut fs::File::open(&fixture.compiler)?, &mut cli)?;
    let candidate = feature::Identity {
        snapshot: Sha256::digest(&source).into(),
        build,
        toolchain: cli.finalize().into(),
        adapter: if profiled {
            feature::rust_llvm_adapter_id()
        } else {
            feature::rust_adapter_id()
        },
    };
    let profile = feature::ProfileId {
        name: "rust-only".into(),
        version: 1,
    };
    let mut wrong = profile.clone();
    wrong.name = "wrong-artifacts".into();
    let make_profile = |id, required: bool| {
        let mut reports = vec!["stdout"];
        if required {
            reports.push("profile-manifest");
        }
        feature::Profile {
            id,
            cases: names
                .map(|name| feature::Case {
                    phase: feature::Phase::Rust,
                    target: target.into(),
                    name: name.into(),
                })
                .into(),
            artifacts: reports
                .into_iter()
                .map(|name| feature::ArtifactId {
                    phase: feature::Phase::Rust,
                    kind: feature::ArtifactKind::Report,
                    name: name.into(),
                })
                .collect(),
        }
    };
    let registry = feature::Registry::new(
        "rust".into(),
        candidate.clone(),
        vec![
            make_profile(profile.clone(), profiled),
            make_profile(wrong.clone(), !profiled),
        ],
    )
    .unwrap();
    let mut broker = Broker::new(1, 2)?;
    if profiled {
        broker.register(project)?;
    } else {
        broker.register_coordinated(project)?;
    }
    broker.register_compiler_features(registry)?;
    let mut stale_build = build;
    stale_build[0] ^= 1;
    let rejected = broker
        .register_rust_target(
            "rust",
            feature::RustArtifact {
                target: target.into(),
                sha256: stale_build,
                inventory: inventory.clone(),
            },
            executable.clone(),
        )
        .unwrap_err();
    assert_eq!(
        rejected.to_string(),
        "compiler project or build identity mismatch"
    );
    broker.register_rust_target(
        "rust",
        feature::RustArtifact {
            target: target.into(),
            sha256: build,
            inventory,
        },
        executable,
    )?;

    let (policy, available) = rust_worker_policy(&fixture)?;
    let ledger = root.join("rust-ledger");
    let reader = broker.authorize("rust", READER)?;
    let session = broker.authorize(
        "rust",
        Grants {
            test: true,
            cancel: true,
            ..READER
        },
    )?;
    let mut unknown = profile.clone();
    unknown.version += 1;
    let before = fs::read(ledger.join("ledger"))?;
    let error = broker
        .submit_rust_feature(&session, &unknown, &policy)
        .unwrap_err();
    assert_eq!(error.to_string(), "unknown compiler feature");
    assert!(broker
        .submit_rust_feature(&session, &wrong, &policy)
        .is_err());
    assert!(broker
        .submit_rust_feature(&reader, &profile, &policy)
        .is_err());
    assert_eq!(fs::read(ledger.join("ledger"))?, before);
    assert!(broker.projects["rust"].jobs.is_empty());

    let job = broker.submit_rust_feature(&session, &profile, &policy)?.job;
    assert!(broker.has_pending(&session)?);
    let ticket = broker.projects["rust"].reservations[&job].journal_ticket()?;
    let identity = &broker.projects["rust"].jobs[&job].receipt.identity;
    let registered = &broker.rust_targets["rust"];
    let error = registered.bind(&unknown, identity).err().unwrap();
    assert_eq!(error.to_string(), "unavailable compiler feature cases");
    // A registered case list cannot be satisfied by an empty result.
    let unadmitted = registered.bind(&profile, identity)?;
    let error = unadmitted.verify_result(&[], b"", None).unwrap_err();
    assert_eq!(error.to_string(), "compiler feature result mismatch");
    if profiled {
        let project = &broker.projects["rust"];
        let pending = project.pending.as_ref().unwrap();
        let bound = pending.rust.as_ref().unwrap();
        let reservation = &project.reservations[&job];
        let placement = reservation.resources.as_ref().unwrap();
        let error = unadmitted
            .profiles(identity, &reservation.profiles, placement)
            .err()
            .unwrap();
        assert_eq!(error.to_string(), "missing Rust admission ticket");
        let mut changed = project.jobs[&job].receipt.identity.clone();
        changed.generation += 1;
        let error = bound
            .profiles(&changed, &reservation.profiles, placement)
            .err()
            .unwrap();
        assert_eq!(error.to_string(), "Rust worker submission changed");
        assert_eq!(fs::read_dir(&reservation.profiles)?.count(), 0);
    }
    if profiled {
        // The output budget is an input to the plan. Refuse an exhausted
        // budget before creating any slots. Restore the exact admission
        // limit before constructing the real plan and launching the worker.
        let project = broker.projects.get_mut("rust").unwrap();
        let bound = project.pending.as_ref().unwrap().rust.as_ref().unwrap();
        let identity = &project.jobs[&job].receipt.identity;
        let reservation = project.reservations.get_mut(&job).unwrap();
        let placement = reservation.resources.as_mut().unwrap();
        let original = std::mem::take(&mut placement.limit.disk);
        let refused = bound.profiles(identity, &reservation.profiles, placement);
        placement.limit.disk = original;
        assert_eq!(
            refused.err().unwrap().to_string(),
            "invalid coverage job identity or byte budget"
        );
        assert!(bound
            .profiles(identity, &reservation.profiles, placement)?
            .is_some());
        assert_eq!(fs::read_dir(&reservation.profiles)?.count(), 0);
    }
    let list = |job: &str| Request::List { job: job.into() };
    assert!(broker.dispatch(&reader, list(&job)).is_err());
    maintenance_tick(&mut broker, Some(&available))?;
    let limit = Instant::now() + Duration::from_secs(30);
    while broker.projects["rust"].jobs[&job]
        .worker
        .as_ref()
        .is_some_and(|w| !w.is_finished())
    {
        assert!(Instant::now() < limit, "compiler job never finished");
        std::thread::sleep(Duration::from_millis(5));
    }
    let Response::Result { receipt } =
        broker.dispatch(&session, Request::Result { job: job.clone() })?
    else {
        panic!("missing compiler test result")
    };
    if profiled && !instrumented {
        assert_eq!(receipt.status, Status::Failed, "{receipt:?}");
        assert_eq!(
            receipt.error.as_deref(),
            Some("missing coverage output slot")
        );
        assert!(
            matches!(broker.dispatch(&reader, list(&job))?, Response::List { artifacts, .. } if artifacts.is_empty())
        );
        assert!(broker.projects["rust"].reservations.is_empty());
        return Ok(());
    }
    assert_eq!(receipt.status, Status::Succeeded, "{receipt:?}");
    assert_eq!(receipt.exit_code, Some(0));
    assert!(receipt.queued_for.is_some());
    assert!(
        matches!(broker.dispatch(&reader, list(&job))?, Response::List { artifacts, .. } if artifacts.iter().any(|a| a.name == "stdout"))
    );
    let get = |job: &str| Request::Get {
        job: job.into(),
        artifact: "stdout".into(),
        offset: 0,
        length: CHUNK_BYTES,
    };
    let Response::Get { bytes, .. } = broker.dispatch(&reader, get(&job))? else {
        panic!("missing compiler test output")
    };
    let stdout = std::str::from_utf8(&bytes)?;
    let passed: Vec<_> = stdout
        .lines()
        .filter_map(|line| line.strip_prefix("test ")?.strip_suffix(" ... ok"))
        .collect();
    assert_eq!(passed, names);
    assert!(stdout.contains(&format!(
        "2 passed; 0 failed; 0 ignored; 0 measured; {} filtered out",
        count - 2
    )));
    assert_eq!(
        fs::read_to_string(ledger.join("ledger"))?.lines().count(),
        1
    );
    if profiled {
        let Response::Get {
            artifact, bytes, ..
        } = broker.dispatch(
            &reader,
            Request::Get {
                job: job.clone(),
                artifact: "profile-manifest".into(),
                offset: 0,
                length: CHUNK_BYTES,
            },
        )?
        else {
            panic!("missing profile manifest")
        };
        assert_eq!(artifact.media_type, "application/json");
        artifact.verify_bytes(&bytes)?;
        check_rust_profiles(
            &bytes,
            &receipt,
            &fixture.profiles.join(&job),
            &candidate,
            target,
            names,
            ticket,
        )?;
        if let Some(work) = integrated {
            // Preserve only this job's already verified evidence. The test
            // fixture owns the originals and deletes them on teardown.
            use std::os::unix::fs::MetadataExt;
            let source = fixture.profiles.join(&job);
            let meta = source.metadata()?;
            let proof = work.join("rust-leaf");
            DirBuilder::new().mode(0o700).create(&proof)?;
            fs::write(proof.join("manifest.json"), bytes)?;
            fs::write(
                proof.join("identity.json"),
                serde_json::to_vec(&(ticket, meta.dev(), meta.ino(), &receipt.identity))?,
            )?;
            for entry in fs::read_dir(source)? {
                let entry = entry?;
                assert!(entry.file_type()?.is_file());
                fs::copy(entry.path(), proof.join(entry.file_name()))?;
            }
        }
        return Ok(());
    }
    // A checked Rust acknowledgement reserves only the selected target.
    // Cancel before dispatch, then exercise the public feature API as usual.
    let target = broker.rust_targets["rust"].clone();
    let acknowledged = broker.submit_input(
        &session,
        Recipe::Test,
        crate::build_jobs::Input::Rust(target, &profile),
        &policy,
        None,
        check_submission_reply,
    )?;
    assert!(matches!(
        broker.dispatch(
            &session,
            Request::Cancel {
                job: acknowledged.job
            }
        )?,
        Response::Cancel {
            status: Status::Cancelled,
            ..
        }
    ));
    let cancelled = broker.submit_rust_feature(&session, &profile, &policy)?.job;
    assert!(matches!(
        broker.dispatch(
            &session,
            Request::Cancel {
                job: cancelled.clone()
            }
        )?,
        Response::Cancel {
            status: Status::Cancelled,
            ..
        }
    ));
    assert!(broker.dispatch(&reader, get(&cancelled)).is_err());
    // A changed manifest *after* the admission transaction must still
    // prevent the inventory child from running. Drop the write bit again
    // only after the worker finishes, before retiring its lease.
    let late = broker.submit_rust_feature(&session, &profile, &policy)?.job;
    {
        let project = broker.projects.get_mut("rust").unwrap();
        assert!(project
            .reservations
            .get_mut(&late)
            .unwrap()
            .start_now(&available)?);
        let pending = project.pending.take().unwrap();
        fs::set_permissions(&snapshot, fs::Permissions::from_mode(0o600))?;
        project.launch_admitted(late.clone(), pending)?;
        project.jobs.get_mut(&late).unwrap().finish(false);
        fs::set_permissions(&snapshot, fs::Permissions::from_mode(0o400))?;
        let failed = project.result(&late)?;
        assert_eq!(failed.status, Status::Failed);
        assert_eq!(
            failed.error.as_deref(),
            Some("expected private, single-link sealed input")
        );
        assert!(failed.exit_code.is_none());
        assert!(project.list(&late)?.is_empty());
        assert!(project.reservations.is_empty());
    }
    // A disposable launcher can lose its reserved CPU after approval.
    // Narrow only that thread and only within its actual inherited set.
    use rustix::thread::{sched_getaffinity, sched_setaffinity, CpuSet};
    let inherited = sched_getaffinity(None)?;
    if let Some(other) = (0..CpuSet::MAX_CPU)
        .find(|&cpu| inherited.is_set(cpu) && !available.cpus.contains(&(cpu as u32)))
    {
        let lost = broker.submit_rust_feature(&session, &profile, &policy)?.job;
        let project = broker.projects.get_mut("rust").unwrap();
        std::thread::scope(|scope| {
            scope
                .spawn(|| -> Result<()> {
                    let mut narrowed = CpuSet::new();
                    narrowed.set(other);
                    sched_setaffinity(None, &narrowed)?;
                    project.advance_pending(&available)?;
                    Ok(())
                })
                .join()
                .unwrap()
        })?;
        let failed = project.result(&lost)?;
        assert_eq!(failed.status, Status::Failed);
        assert_eq!(failed.error.as_deref(), Some("worker CPU grant changed"));
        assert!(failed.exit_code.is_none());
        assert!(project.list(&lost)?.is_empty());
        assert!(project.reservations.is_empty());
        assert!(sched_getaffinity(None)? == inherited);
    } else {
        eprintln!("CPU withdrawal control requires two inherited CPUs");
    }
    let stale = broker.submit_rust_feature(&session, &profile, &policy)?.job;
    fs::rename(&snapshot, snapshot.with_extension("prior"))?;
    fs::write(&snapshot, source)?;
    fs::set_permissions(&snapshot, fs::Permissions::from_mode(0o400))?;
    // Even an identical replacement must fail the target's own seal
    // check, independently of admission's subsequent inode check.
    let stale_input = broker.rust_targets["rust"]
        .snapshot(&profile)
        .err()
        .unwrap();
    assert_eq!(stale_input.to_string(), "sealed compiler input changed");
    maintenance_tick(&mut broker, Some(&available))?;
    let project = &broker.projects["rust"];
    assert_eq!(project.jobs[&stale].receipt.status, Status::Failed);
    assert!(project.jobs[&stale].worker.is_none());
    assert_eq!(
        fs::read_to_string(ledger.join("ledger"))?.lines().count(),
        1
    );
    assert!(project.reservations.is_empty());
    assert!(!project.storage.join(&job).exists());
    Ok(())
}

#[test]
fn durable_queue_retires_only_exact_never_started_ticket_and_preserves_generation() -> Result<()> {
    use crate::build_jobs::journal::{Budget, Journal, State, TerminalStatus};
    let fixture = MaintenanceFixture::new()?;
    let mut project = fixture.project("durable")?;
    let policy = fixture.policy(0)?;
    let root = fixture.root.0.join("journal");
    DirBuilder::new().mode(0o700).create(&root)?;
    let binding = policy.journal_binding(&project)?;
    let budget = Budget {
        bytes: 16384,
        jobs: 8,
    };
    project.attach_durable_queue(&policy, Journal::initialize(&root, binding, budget)?)?;
    let refusal = project
        .submit_inner(
            Recipe::Test,
            crate::build_jobs::Input::Source(Path::new("short.watt")),
            None,
            None,
            check_submission_reply,
        )
        .unwrap_err();
    assert_eq!(
        refusal.to_string(),
        "durable jobs require queued reserved admission"
    );
    assert!(project
        .submit(Recipe::Test, Path::new("short.watt"))
        .is_err());
    assert!(project
        .prepare_remote(Recipe::Test, Path::new("short.watt"))
        .is_err());
    assert!(project
        .submit_reserved(
            Recipe::Test,
            Path::new("short.watt"),
            &policy,
            &fixture.available()
        )
        .is_err());
    let mut broker = Broker::new(1, 1)?;
    broker.register(project)?;
    let grants = Grants {
        build: false,
        test: true,
        read: true,
        cancel: true,
    };
    let session = broker.authorize("durable", grants)?;
    let first = broker.submit_checked(
        &session,
        Recipe::Test,
        Path::new("short.watt"),
        &policy,
        None,
        check_submission_reply,
    )?;
    let scratch = broker.projects["durable"].storage.join(&first.job);
    assert_eq!(first.generation, 1);
    assert!(scratch.is_dir());
    assert!(broker
        .advance_pending(&session, &fixture.available())
        .is_ok());
    assert!(broker.projects["durable"].jobs[&first.job].worker.is_none());
    assert!(!scratch.join("input").exists());
    assert!(matches!(
        broker.dispatch(
            &session,
            Request::Status {
                job: first.job.clone()
            }
        )?,
        Response::Status {
            status: Status::Queued,
            ..
        }
    ));
    // A second, unresolved publication must block even a queued status read.
    let staged = root.join("journal.next");
    let prior = fs::read(root.join("journal"))?;
    fs::write(&staged, b"unresolved")?;
    let status = || Request::Status {
        job: first.job.clone(),
    };
    assert_eq!(
        broker
            .dispatch(&session, status())
            .err()
            .unwrap()
            .to_string(),
        "journal files are missing or unsettled"
    );
    assert_eq!(fs::read(&staged)?, b"unresolved");
    assert_eq!(fs::read(root.join("journal"))?, prior);
    assert!(scratch.is_dir() && !scratch.join("input").exists());
    fs::remove_file(staged)?;
    assert!(matches!(
        broker.dispatch(&session, status())?,
        Response::Status {
            status: Status::Queued,
            ..
        }
    ));
    assert!(broker
        .dispatch(
            &session,
            Request::Result {
                job: first.job.clone()
            }
        )
        .is_err());
    let gate = fs::File::open(fixture.root.0.join("ledger/gate"))?;
    gate.lock()?;
    assert!(broker
        .dispatch(
            &session,
            Request::Cancel {
                job: first.job.clone()
            }
        )
        .is_err());
    assert!(broker
        .dispatch(
            &session,
            Request::Result {
                job: first.job.clone()
            }
        )
        .is_err());
    assert!(scratch.is_dir());
    drop(gate);
    // Neither an unrelated generation nor a forged worker exit may
    // retire the original pending reservation.
    let project = broker.projects.get_mut("durable").unwrap();
    let job = &first.job;
    project
        .jobs
        .get_mut(job)
        .unwrap()
        .receipt
        .identity
        .generation += 1;
    let err = project.settle_durable_queue(job, false).unwrap_err();
    assert!(err.to_string().contains("binding differs"));
    project
        .jobs
        .get_mut(job)
        .unwrap()
        .receipt
        .identity
        .generation -= 1;
    project.jobs.get_mut(job).unwrap().receipt.exit_code = Some(0);
    let err = project.settle_durable_queue(job, false).unwrap_err();
    assert!(err.to_string().contains("unexpected exit"));
    project.jobs.get_mut(job).unwrap().receipt.exit_code = None;
    assert!(project.reservations.contains_key(job) && scratch.is_dir());
    assert!(
        matches!(broker.dispatch(&session,Request::Result{job:first.job.clone()})?,Response::Result{receipt} if receipt.status==Status::Cancelled && receipt.exit_code.is_none())
    );
    assert!(
        matches!(broker.dispatch(&session,Request::List{job:first.job.clone()})?,Response::List{artifacts,..} if artifacts.is_empty())
    );
    assert!(!scratch.exists());
    let old = &broker.projects["durable"];
    let mut reopened = Project::open_reserved(
        old.id.clone(),
        old.root.clone(),
        old.storage.clone(),
        old.output.clone(),
        old.limits,
        old.compiler.clone(),
        &old.pin,
    )?;
    drop(broker);
    let journal = Journal::open(&root, binding, budget)?;
    let recorded = journal.records()?;
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].job, first.job);
    assert_eq!(recorded[0].binding.generation, first.generation);
    assert!(matches!(
        recorded[0].state,
        State::Terminal {
            status: TerminalStatus::Cancelled,
            ..
        }
    ));
    let wrong = fixture.policy(1)?;
    assert_ne!(wrong.journal_binding(&reopened)?, binding);
    reopened.attach_durable_queue(&policy, journal)?;
    let mut broker = Broker::new(1, 1)?;
    broker.register(reopened)?;
    assert!(broker
        .dispatch(
            &session,
            Request::Result {
                job: first.job.clone()
            }
        )
        .is_err());
    let fresh = broker.authorize("durable", grants)?;
    assert!(broker
        .dispatch(
            &fresh,
            Request::Result {
                job: first.job.clone()
            }
        )
        .is_err());
    let second = broker.submit_checked(
        &fresh,
        Recipe::Test,
        Path::new("short.watt"),
        &policy,
        None,
        check_submission_reply,
    )?;
    assert_eq!(second.generation, 2);
    drop(broker);
    let journal = Journal::open(&root, binding, budget)?;
    assert_eq!(journal.records()?.len(), 2);
    assert!(journal.records()?.iter().all(|record| matches!(
        record.state,
        State::Terminal {
            status: TerminalStatus::Cancelled,
            ..
        }
    )));
    Ok(())
}

#[test]
fn durable_queue_never_publishes_or_recovers_after_terminal_write_budget_failure() -> Result<()> {
    use crate::build_jobs::journal::{Budget, Journal, State};
    let fixture = MaintenanceFixture::new()?;
    let mut project = fixture.project("withheld")?;
    let policy = fixture.policy(0)?;
    let root = fixture.root.0.join("journal");
    DirBuilder::new().mode(0o700).create(&root)?;
    let binding = policy.journal_binding(&project)?;
    let budget = Budget {
        bytes: 1024,
        jobs: 8,
    };
    project.attach_durable_queue(&policy, Journal::initialize(&root, binding, budget)?)?;
    let mut broker = Broker::new(1, 1)?;
    broker.register(project)?;
    let grants = Grants {
        build: false,
        test: true,
        read: true,
        cancel: true,
    };
    let session = broker.authorize("withheld", grants)?;
    let id = broker.submit_checked(
        &session,
        Recipe::Test,
        Path::new("short.watt"),
        &policy,
        None,
        check_submission_reply,
    )?;
    assert!(broker
        .dispatch(
            &session,
            Request::Cancel {
                job: id.job.clone()
            }
        )
        .is_err());
    let p = &broker.projects["withheld"];
    assert!(
        !p.reservations.contains_key(&id.job),
        "never-started ticket was not retired"
    );
    assert!(!p.storage.join(&id.job).exists());
    let mut reopened = Project::open_reserved(
        p.id.clone(),
        p.root.clone(),
        p.storage.clone(),
        p.output.clone(),
        p.limits,
        p.compiler.clone(),
        &p.pin,
    )?;
    // A history reader sharing the live journal must also refuse the
    // unresolved record, before an independent reopen can even attach.
    reopened.durable = p.durable.clone();
    assert_eq!(
        reopened
            .restore_durable_history(&policy)
            .unwrap_err()
            .to_string(),
        "durable journal has unresolved work"
    );
    assert!(reopened.jobs.is_empty());
    reopened.durable = None;
    for request in [
        Request::Status {
            job: id.job.clone(),
        },
        Request::Result {
            job: id.job.clone(),
        },
        Request::List {
            job: id.job.clone(),
        },
    ] {
        assert!(broker.dispatch(&session, request).is_err());
    }
    assert!(broker
        .submit_checked(
            &session,
            Recipe::Test,
            Path::new("short.watt"),
            &policy,
            None,
            check_submission_reply
        )
        .is_err());
    drop(broker);
    let journal = Journal::open(&root, binding, budget)?;
    assert_eq!(journal.records()?[0].state, State::Queued);
    assert!(reopened.attach_durable_queue(&policy, journal).is_err());
    Ok(())
}

#[test]
fn durable_queue_capacity_refusal_retires_only_the_unpublished_ticket() -> Result<()> {
    use crate::build_jobs::journal::{Budget, JobBinding, Journal, TerminalStatus};
    for full in ["records", "bytes"] {
        let fixture = MaintenanceFixture::with_capacity(1)?;
        let mut project = fixture.project("full-journal")?;
        let policy = fixture.policy(0)?;
        let root = fixture.root.0.join("journal");
        DirBuilder::new().mode(0o700).create(&root)?;
        let binding = policy.journal_binding(&project)?;
        let mut budget = Budget {
            bytes: 16384,
            jobs: 1,
        };
        let mut journal = Journal::initialize(&root, binding, budget)?;
        if full == "records" {
            let generation = journal.allocate_generation()?;
            let old = JobBinding {
                generation,
                submission: [3; 32],
                ticket: [4; 32],
            };
            journal.queue("older", old)?;
            journal.publish_terminal("older", old, TerminalStatus::Cancelled, vec![1])?;
        } else {
            // Reserve enough for the first generation, but not a job row.
            budget.bytes = fs::metadata(root.join("journal"))?.len() + 1;
            drop(journal);
            journal = Journal::open(&root, binding, budget)?;
        }
        let records = journal.records()?.to_vec();
        project.attach_durable_queue(&policy, journal)?;
        let mut broker = Broker::new(1, 1)?;
        broker.register(project)?;
        let session = broker.authorize(
            "full-journal",
            Grants {
                test: true,
                ..READER
            },
        )?;
        let ledger = fixture.root.0.join("ledger/ledger");
        let before = fs::read_to_string(&ledger)?;
        let expected = if full == "records" {
            "journal job budget exceeded"
        } else {
            "journal metadata byte budget exceeded"
        };
        for attempt in 1..=2 {
            let error = broker
                .submit_checked(
                    &session,
                    Recipe::Test,
                    Path::new("short.watt"),
                    &policy,
                    None,
                    check_submission_reply,
                )
                .unwrap_err();
            assert_eq!(error.to_string(), expected);
            let after = fs::read_to_string(&ledger)?;
            let sequence = |data: &str| data.trim_end().rsplit('\t').next().unwrap().parse::<u64>();
            assert_eq!(after.lines().count(), 1);
            assert_eq!(sequence(&after)?, sequence(&before)? + attempt);
            let project = &broker.projects["full-journal"];
            assert!(project.reservations.is_empty() && project.jobs.is_empty());
            assert_eq!(fs::read_dir(&project.storage)?.count(), 0);
            assert_eq!(fs::read_dir(&fixture.profiles)?.count(), 0);
            assert!(!broker.has_pending(&session)?);
        }
        drop(broker);
        assert_eq!(Journal::open(&root, binding, budget)?.records()?, records);
    }
    Ok(())
}

#[test]
fn durable_queue_unsettled_state_retains_ticket_and_scratch_across_drop() -> Result<()> {
    use crate::build_jobs::journal::{Budget, Journal};
    let fixture = MaintenanceFixture::new()?;
    let mut project = fixture.project("uncertain")?;
    let policy = fixture.policy(0)?;
    let root = fixture.root.0.join("journal");
    DirBuilder::new().mode(0o700).create(&root)?;
    let binding = policy.journal_binding(&project)?;
    let budget = Budget {
        bytes: 16384,
        jobs: 1,
    };
    project.attach_durable_queue(&policy, Journal::initialize(&root, binding, budget)?)?;
    let mut broker = Broker::new(1, 1)?;
    broker.register(project)?;
    let session = broker.authorize(
        "uncertain",
        Grants {
            test: true,
            ..READER
        },
    )?;
    let staging = root.join("journal.next");
    let error = broker
        .submit_checked(
            &session,
            Recipe::Test,
            Path::new("short.watt"),
            &policy,
            None,
            |_| {
                // The generation is durable, but a competing staging file now
                // prevents the queue writer from proving its prior state.
                fs::write(&staging, b"unresolved")?;
                Ok(())
            },
        )
        .unwrap_err();
    assert_eq!(error.to_string(), "journal files are missing or unsettled");
    assert!(!broker.has_pending(&session)?);
    let project = &broker.projects["uncertain"];
    assert_eq!(project.reservations.len(), 1);
    assert!(project.jobs.is_empty());
    let name = project.reservations.keys().next().unwrap().clone();
    let scratch = project.storage.join(&name);
    let ledger = fixture.root.0.join("ledger/ledger");
    let retained = fs::read_to_string(&ledger)?;
    assert_eq!(retained.lines().count(), 2);
    assert!(broker.reap_finished().is_err());
    drop(broker);
    assert_eq!(fs::read_to_string(ledger)?, retained);
    assert!(scratch.is_dir() && fixture.profiles.join(name).is_dir());
    assert_eq!(fs::read(staging)?, b"unresolved");
    assert!(Journal::open(&root, binding, budget).is_err());
    Ok(())
}

#[test]
fn durable_history_requires_explicit_restore_and_fresh_authorization() -> Result<()> {
    use crate::build_jobs::journal::{Budget, Journal, TerminalStatus};
    let fixture = MaintenanceFixture::new()?;
    let mut project = fixture.project("history")?;
    let policy = fixture.policy(0)?;
    let root = fixture.root.0.join("journal");
    DirBuilder::new().mode(0o700).create(&root)?;
    let binding = policy.journal_binding(&project)?;
    let budget = Budget {
        bytes: 32768,
        jobs: 8,
    };
    project.attach_durable_queue(&policy, Journal::initialize(&root, binding, budget)?)?;
    let mut broker = Broker::new(1, 1)?;
    broker.register(project)?;
    let old = broker.authorize(
        "history",
        Grants {
            test: true,
            cancel: true,
            ..READER
        },
    )?;
    let ledger = fixture.root.0.join("ledger/ledger");
    let mut waiting = Vec::new();
    let mut receipts = Vec::new();
    for deadline in [false, true] {
        let id = broker.submit_checked(
            &old,
            Recipe::Test,
            Path::new("short.watt"),
            &policy,
            None,
            check_submission_reply,
        )?;
        if deadline {
            waiting = fs::read(&ledger)?;
            let p = broker.projects.get_mut("history").unwrap();
            p.pending.as_mut().unwrap().since = Instant::now() - p.limits.time;
            assert!(p.expire_pending()?);
        } else {
            broker.dispatch(
                &old,
                Request::Cancel {
                    job: id.job.clone(),
                },
            )?;
        }
        let Response::Result { receipt } =
            broker.dispatch(&old, Request::Result { job: id.job })?
        else {
            panic!("missing completed cancellation")
        };
        receipts.push(receipt);
    }
    let prior = &broker.projects["history"];
    let mut reopened = Project::open_reserved(
        prior.id.clone(),
        prior.root.clone(),
        prior.storage.clone(),
        prior.output.clone(),
        prior.limits,
        prior.compiler.clone(),
        &prior.pin,
    )?;
    let mut rejected = Project::open_reserved(
        prior.id.clone(),
        prior.root.clone(),
        prior.storage.clone(),
        prior.output.clone(),
        prior.limits,
        prior.compiler.clone(),
        &prior.pin,
    )?;
    drop(broker);
    reopened.attach_durable_queue(&policy, Journal::open(&root, binding, budget)?)?;
    assert!(reopened
        .restore_durable_history(&fixture.policy(1)?)
        .is_err());
    assert!(reopened.jobs.is_empty());
    let settled = fs::read(&ledger)?;
    fs::write(&ledger, &waiting)?;
    assert_eq!(
        reopened
            .restore_durable_history(&policy)
            .unwrap_err()
            .to_string(),
        "historical reservation remains in ledger"
    );
    assert!(reopened.jobs.is_empty());
    assert_eq!(fs::read(&ledger)?, waiting);
    fs::write(&ledger, settled)?;
    reopened.restore_durable_history(&policy)?;
    assert!(reopened.current.is_none());
    assert!(reopened.restore_durable_history(&policy).is_err());
    let mut broker = Broker::new(1, 2)?;
    broker.register(reopened)?;
    let denied = broker.authorize("history", EMPTY)?;
    let reader = broker.authorize("history", READER)?;
    for expected in receipts {
        let job = expected.identity.job.clone();
        let request = || Request::Result { job: job.clone() };
        assert!(broker.dispatch(&old, request()).is_err());
        assert!(broker.dispatch(&denied, request()).is_err());
        let Response::Result { receipt } = broker.dispatch(&reader, request())? else {
            panic!("missing recovered receipt")
        };
        assert_eq!(
            serde_json::to_vec(&receipt)?,
            serde_json::to_vec(&expected)?
        );
        assert!(
            matches!(broker.dispatch(&reader, Request::List { job })?, Response::List { artifacts, .. } if artifacts.is_empty())
        );
    }
    drop(broker);
    // Even a well-formed journal can contain a misbound application
    // envelope. Do not retain earlier successfully decoded jobs on error.
    let mut journal = Journal::open(&root, binding, budget)?;
    let first = journal.records()?[0].clone();
    let mut other = first.binding;
    other.ticket = [4; 32];
    other.submission = [5; 32];
    journal.queue("other", other)?;
    let crate::build_jobs::journal::State::Terminal { envelope, .. } = first.state else {
        panic!("missing terminal record")
    };
    journal.publish_terminal("other", other, TerminalStatus::Cancelled, envelope)?;
    rejected.attach_durable_queue(&policy, journal)?;
    assert!(rejected.restore_durable_history(&policy).is_err());
    assert!(rejected.jobs.is_empty());
    Ok(())
}

#[test]
fn durable_history_rejects_timeout_before_the_admission_deadline() -> Result<()> {
    use crate::build_jobs::journal::{Budget, JobBinding, Journal, TerminalStatus};
    use sha2::{Digest, Sha256};
    let fixture = MaintenanceFixture::new()?;
    let policy = fixture.policy(0)?;
    let mut project = fixture.project("early-timeout")?;
    let root = fixture.root.0.join("journal");
    DirBuilder::new().mode(0o700).create(&root)?;
    let mut journal = Journal::initialize(
        &root,
        policy.journal_binding(&project)?,
        Budget {
            bytes: 16384,
            jobs: 1,
        },
    )?;
    let mut early = receipt(&project, "early", Status::Failed);
    early.identity.generation = journal.allocate_generation()?;
    early.queued_for = Some(Duration::ZERO);
    early.error = Some("host admission wait deadline exceeded".into());
    let binding = JobBinding {
        generation: early.identity.generation,
        submission: Sha256::new_with_prefix(b"watt-build-submission-v1\0")
            .chain_update(serde_json::to_vec(&early.identity)?)
            .finalize()
            .into(),
        ticket: [42; 32],
    };
    let envelope = serde_json::to_vec(&(early, Vec::<Artifact>::new(), "never-started", binding))?;
    journal.queue("early", binding)?;
    journal.publish_terminal("early", binding, TerminalStatus::Failed, envelope)?;
    project.attach_durable_queue(&policy, journal)?;
    assert_eq!(
        project
            .restore_durable_history(&policy)
            .unwrap_err()
            .to_string(),
        "invalid never-started outcome"
    );
    assert!(project.jobs.is_empty());
    Ok(())
}

#[test]
fn supervised_flight_preserves_history_and_cancels_the_original_ticket() -> Result<()> {
    for fault in [
        None,
        Some(SettlementFault::Busy),
        Some(SettlementFault::WrongGeneration),
    ] {
        check_flight_cancellation(fault)?;
    }
    Ok(())
}

enum SettlementFault {
    Busy,
    WrongGeneration,
}

fn check_flight_cancellation(fault: Option<SettlementFault>) -> Result<()> {
    use crate::build_jobs::{
        journal::{Budget, Journal},
        Unconfirmed,
    };

    let fixture = MaintenanceFixture::new()?;
    let mut project = fixture.project("flight")?;
    let policy = fixture.policy(0)?;
    let root = fixture.root.0.join("journal");
    DirBuilder::new().mode(0o700).create(&root)?;
    let binding = policy.journal_binding(&project)?;
    let budget = Budget {
        bytes: 16384,
        jobs: 8,
    };
    project.attach_durable_queue(&policy, Journal::initialize(&root, binding, budget)?)?;
    let mut broker = Broker::new(1, 2)?;
    broker.register(project)?;
    let grants = Grants {
        build: true,
        test: false,
        read: true,
        cancel: true,
    };
    let session = broker.authorize("flight", grants)?;
    let foreign = broker.authorize("flight", grants)?;
    let submit = |broker: &mut Broker| {
        broker.submit_checked(
            &session,
            Recipe::Build,
            Path::new("short.watt"),
            &policy,
            None,
            check_submission_reply,
        )
    };
    let prior = submit(&mut broker)?;
    broker.dispatch(
        &session,
        Request::Cancel {
            job: prior.job.clone(),
        },
    )?;
    let current = submit(&mut broker)?;
    assert!(broker.begin_flight(&foreign, &policy).is_err());
    let (flight, mut worker) = broker.begin_flight(&session, &policy)?.unwrap();
    let status = Request::Status {
        job: current.job.clone(),
    };
    let cancel = Request::Cancel {
        job: current.job.clone(),
    };
    assert!(matches!(
        broker.flight_request(&session, &flight, &status)?,
        Some(Response::Status {
            status: Status::Queued,
            ..
        })
    ));
    assert!(broker.flight_request(&foreign, &flight, &cancel).is_err());
    assert!(broker
        .flight_request(
            &session,
            &flight,
            &Request::Status {
                job: prior.job.clone()
            }
        )?
        .is_none());
    assert!(!flight.cancelled.load(std::sync::atomic::Ordering::Acquire));
    assert!(
        matches!(broker.dispatch(&session, Request::Result {job: prior.job})?,
        Response::Result {receipt} if receipt.status == Status::Cancelled)
    );
    assert!(broker
        .dispatch(
            &session,
            Request::Result {
                job: current.job.clone()
            }
        )
        .is_err());
    let error = broker
        .flight_request(&session, &flight, &cancel)
        .err()
        .unwrap();
    assert!(error.is::<Unconfirmed>());
    assert!(flight.cancelled.load(std::sync::atomic::Ordering::Acquire));
    let scratch = worker.storage.join(&current.job);
    assert!(scratch.is_dir());
    match fault {
        None => broker.finish_flight(&flight, worker)?,
        Some(SettlementFault::Busy) => {
            let gate = fs::File::open(fixture.root.0.join("ledger/gate"))?;
            gate.lock()?;
            broker.finish_flight(&flight, worker)?;
            assert!(scratch.is_dir());
            drop(gate);
            broker.reap_finished()?;
        }
        Some(SettlementFault::WrongGeneration) => {
            // A mismatched receipt must surface even though the worker
            // has returned. Only the original job may release the ticket.
            worker
                .jobs
                .get_mut(&current.job)
                .unwrap()
                .receipt
                .identity
                .generation += 1;
            let err = broker.finish_flight(&flight, worker).unwrap_err();
            assert!(err.to_string().contains("binding differs"));
            let project = broker.projects.get_mut("flight").unwrap();
            assert!(project.reservations.contains_key(&current.job));
            project.jobs.get_mut(&current.job).unwrap().receipt.identity = current.clone();
            broker.reap_finished()?;
        }
    }
    assert!(matches!(
        broker.dispatch(&session, status)?,
        Response::Status {
            status: Status::Cancelled,
            ..
        }
    ));
    assert!(!scratch.exists());
    drop(broker);
    assert_eq!(Journal::open(&root, binding, budget)?.records()?.len(), 2);
    Ok(())
}

#[test]
fn recorded_start_keeps_only_retryable_tickets_pending() -> Result<()> {
    check_recorded_start(false)?;
    check_recorded_start(true)
}

fn check_recorded_start(cancel_before_write: bool) -> Result<()> {
    use crate::build_jobs::{
        generation_supervisor::VolumeWatch,
        journal::{Budget, JobBinding, Journal},
        AdmissionMode, Input,
    };
    use sha2::{Digest, Sha256};

    let fixture = MaintenanceFixture::new()?;
    let mut project = fixture.project("handoff")?;
    let policy = fixture.policy(0)?;
    let root = fixture.root.0.join("journal");
    DirBuilder::new().mode(0o700).create(&root)?;
    let budget = Budget {
        bytes: 16384,
        jobs: 1,
    };
    let store = Journal::initialize(&root, policy.journal_binding(&project)?, budget)?;
    project.attach_durable_queue(&policy, store)?;
    let identity = project.submit_inner(
        Recipe::Build,
        Input::Source(Path::new("short.watt")),
        None,
        Some((&policy, AdmissionMode::Queue(1))),
        check_submission_reply,
    )?;
    let queue = project.durable.as_ref().unwrap().worker_handle();
    let lease = project.reservations.get_mut(&identity.job).unwrap();
    queue.check_queued(&identity, lease)?;
    let binding = JobBinding {
        ticket: lease.journal_ticket()?,
        generation: identity.generation,
        submission: Sha256::new_with_prefix(b"watt-build-submission-v1\0")
            .chain_update(serde_json::to_vec(&identity)?)
            .finalize()
            .into(),
    };
    let scratch = project.storage.join(&identity.job);
    let watch = VolumeWatch::open(&scratch, &lease.profiles, 1 << 20, 1, 1 << 20)?;
    let ledger = fixture.root.0.join("ledger/ledger");
    let ticket = fs::read(&ledger)?;
    let before = fs::read(root.join("journal"))?;
    let message = serde_json::to_vec(&identity)?;
    let submission = || (&identity, message.clone());
    let pending = &mut project.pending;
    let mut busy = fixture.available();
    busy.tasks = 0;
    assert!(!queue.start_recorded_build(submission(), binding, lease, pending, &busy, &watch)?);
    assert!(lease.never_started());
    assert_eq!(pending.as_ref().unwrap().id, identity.job);
    assert_eq!(fs::read(&ledger)?, ticket);
    assert_eq!(fs::read(root.join("journal"))?, before);

    // Loss of the pinned profiles directory precedes journal recording.
    // Restoring that exact directory permits a fresh admission attempt.
    let saved = fixture.root.0.join("saved");
    fs::rename(&lease.profiles, &saved)?;
    let available = fixture.available();
    assert!(queue
        .start_recorded_build(submission(), binding, lease, pending, &available, &watch)
        .is_err());
    fs::rename(&saved, &lease.profiles)?;
    assert!(lease.never_started());
    assert_eq!(pending.as_ref().unwrap().id, identity.job);
    queue.check_queued(&identity, lease)?;

    if cancel_before_write {
        assert!(queue.start_recorded_build(
            submission(),
            binding,
            lease,
            pending,
            &available,
            &watch
        )?);
        lease.before_spawn();
        let admitted = pending.take().unwrap();
        let active = fs::read(&ledger)?;
        let recorded = fs::read(root.join("journal"))?;
        assert_ne!(active, ticket);
        assert_ne!(recorded, before);
        let budget = identity.limits.input_bytes.min(policy.disk_bytes());
        let error = admitted
            .stage_source(
                &watch,
                &scratch,
                budget,
                Instant::now() + identity.limits.time,
                &AtomicBool::new(true),
            )
            .unwrap_err();
        assert!(error.is::<execute::Cancelled>());
        assert!(!scratch.join("input").try_exists()?);
        lease.check_worker(binding.ticket)?;
        assert!(lease.settle_now().is_err());
        drop(project);
        assert!(scratch.is_dir());
        assert_eq!(fs::read(&ledger)?, active);
        assert_eq!(fs::read(root.join("journal"))?, recorded);
        return Ok(());
    }

    // An unsettled journal after the ledger has accepted the claim must
    // retain the ticket. Even dropping the project cannot sweep its roots.
    let staged = root.join("journal.next");
    fs::write(&staged, b"unfinished")?;
    let error = queue
        .start_recorded_build(submission(), binding, lease, pending, &available, &watch)
        .unwrap_err();
    assert_eq!(error.to_string(), "journal files are missing or unsettled");
    assert!(pending.is_none());
    assert!(!lease.never_started());
    assert!(lease.settle_now().is_err());
    drop(project);
    assert_eq!(fs::read(&ledger)?, ticket);
    assert_eq!(fs::read(root.join("journal"))?, before);
    assert_eq!(fs::read(staged)?, b"unfinished");
    assert!(scratch.is_dir());
    Ok(())
}

#[test]
fn saved_flight_owns_the_pinned_pair_and_only_the_authorized_ticket() -> Result<()> {
    use crate::build_jobs::{
        digest,
        journal::{Budget, Journal},
        snapshot::{SavedPair, SUITE, TARGET},
    };
    use std::os::unix::fs::PermissionsExt;
    for valid in [false, true] {
        let fixture = MaintenanceFixture::new()?;
        let mut project = fixture.project("saved")?;
        let suite = if valid {
            r#"(module (func (export "test_saved") (result i32) i32.const 1))"#
        } else {
            r#"(module (func (export "test_saved") (result i64) i64.const 1))"#
        };
        for (name, source) in [(SUITE, suite), (TARGET, "(module)")] {
            let path = project.root.join(name);
            fs::write(&path, wat::parse_str(source)?)?;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o400))?;
        }
        let pins = [
            digest(&project.root.join(SUITE))?,
            digest(&project.root.join(TARGET))?,
        ];
        let pair = Arc::new(SavedPair::open(
            &project.root,
            pins,
            project.limits.input_bytes,
        )?);
        project.saved = Some(pair.clone());
        let policy = fixture.policy(0)?;
        let root = fixture.root.0.join("journal");
        DirBuilder::new().mode(0o700).create(&root)?;
        let journal = Journal::initialize(
            &root,
            policy.journal_binding(&project)?,
            Budget {
                bytes: 16384,
                jobs: 8,
            },
        )?;
        project.attach_durable_queue(&policy, journal)?;
        let mut broker = Broker::new(1, 3)?;
        let grants = Grants {
            build: false,
            test: true,
            read: true,
            cancel: true,
        };
        let build = Grants {
            build: true,
            test: false,
            ..grants
        };
        assert!(!build.supervised(&project));
        assert!(!Grants {
            build: true,
            ..grants
        }
        .supervised(&project));
        broker.register(project)?;
        let owner = broker.authorize("saved", grants)?;
        let foreign = broker.authorize("saved", build)?;
        let mixed = broker.authorize(
            "saved",
            Grants {
                build: true,
                ..grants
            },
        )?;
        let submit = |b: &mut Broker, s: &Session, r, path: &str| {
            b.submit_checked(s, r, Path::new(path), &policy, None, check_submission_reply)
        };
        let ledger = fixture.root.0.join("ledger/ledger");
        let before = fs::read(&ledger)?;
        assert!(submit(&mut broker, &mixed, Recipe::Test, SUITE).is_err());
        assert!(submit(&mut broker, &foreign, Recipe::Build, "short.watt").is_err());
        assert!(submit(&mut broker, &foreign, Recipe::Test, SUITE).is_err());
        assert!(submit(&mut broker, &owner, Recipe::Test, "short.watt").is_err());
        assert_eq!(fs::read(&ledger)?, before);
        let submitted = submit(&mut broker, &owner, Recipe::Test, SUITE);
        if !valid {
            assert_eq!(
                submitted.unwrap_err().to_string(),
                "invalid saved suite test export"
            );
            assert_eq!(fs::read(&ledger)?, before);
            assert!(broker.projects["saved"].reservations.is_empty());
            continue;
        }
        let job = submitted?.job;
        assert!(broker.begin_flight(&foreign, &policy).is_err());
        let (flight, worker) = broker.begin_flight(&owner, &policy)?.unwrap();
        assert!(Arc::ptr_eq(worker.saved.as_ref().unwrap(), &pair));
        assert_eq!(flight.identity.snapshot, pair.capture()?.digest);
        assert!(worker.reservations.contains_key(&job));
        flight.interrupt();
        broker.finish_flight(&flight, worker)?;
        assert!(broker.projects["saved"].reservations.is_empty());
        assert_eq!(fs::read_to_string(&ledger)?.lines().count(), 1);
        assert!(
            matches!(broker.dispatch(&owner,Request::Result{job: job.clone()})?,Response::Result{receipt} if receipt.status==Status::Cancelled)
        );
        let prior = &broker.projects["saved"];
        let mut reader = Project::open_reserved(
            prior.id.clone(),
            prior.root.clone(),
            prior.storage.clone(),
            prior.output.clone(),
            prior.limits,
            prior.compiler.clone(),
            &prior.pin,
        )?;
        reader.saved = Some(Arc::new(SavedPair::open(
            &reader.root,
            pair.pins.clone(),
            reader.limits.input_bytes,
        )?));
        drop(broker);
        let reopened = Journal::open(
            &root,
            policy.journal_binding(&reader)?,
            Budget {
                bytes: 16384,
                jobs: 8,
            },
        )?;
        reader.attach_durable_queue(&policy, reopened)?;
        reader.restore_durable_history(&policy)?;
        let receipt = reader.result(&job)?;
        assert_eq!(receipt.status, Status::Cancelled);
        assert_eq!(receipt.identity.recipe, Recipe::Test);
        assert_eq!(receipt.identity.snapshot, pair.capture()?.digest);
        let cancelled = receipt.clone();
        reader.check_wrong_history_recipe(&policy, &cancelled);
        assert_eq!(fs::read_to_string(&ledger)?.lines().count(), 1);
    }
    Ok(())
}
