use super::super::tests::fixture;
use super::*;
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;

fn settings_json(root: &Path) -> Value {
    json!({
        "action": "initialize",
        "journal": root.join("journal"),
        "journal_bytes": 131072,
        "products": root.join("products"),
        "systemctl": {"path": root.join("ctl"), "sha256": "a".repeat(64)},
        "systemd_run": {"path": root.join("run"), "sha256": "b".repeat(64)},
        "cpu_percent": 50,
        "control_ms": 6000,
        "stop_ms": 1500,
        "trust": "cooperative-user-manager"
    })
}

#[test]
fn durable_config_requires_explicit_build_or_read_only_restart() -> Result<()> {
    let (root, mut input) = fixture()?;
    let path = root.0.join("service.json");
    File::create(&path)?.set_permissions(fs::Permissions::from_mode(0o600))?;
    let parse = |value: &Value| -> Result<Config> {
        fs::write(&path, serde_json::to_vec(value)?)?;
        config(&path)
    };
    assert!(parse(&input)?.durable.is_none());
    let settings = settings_json(&root.0);
    for invalid in [Value::Null, json!([settings]), json!({})] {
        input["durable"] = invalid;
        assert!(parse(&input).is_err());
    }
    input["durable"] = settings;
    let validate = |value: &Value| -> Result<journal::Binding> {
        let config = parse(value)?;
        let durable = config.durable.as_ref().unwrap();
        durable.limits(&config)?;
        durable.binding()
    };
    assert!(validate(&input).is_err());
    input["immutable_source"] = json!(true);
    input["grants"]["cancel"] = json!(true);
    let initialization = validate(&input)?;
    for (field, invalid) in [
        ("/durable/action", json!("auto")),
        ("/durable/trust", json!("inherited")),
        ("/durable/cpu_percent", json!(101)),
        ("/durable/stop_ms", json!(0)),
        ("/durable/control_ms", json!(20001)),
        ("/limits/time_ms", json!(5999)),
        ("/grants/pull", json!(true)),
        ("/grants/test", json!(true)),
        ("/grants/read", json!(false)),
        ("/grants/cancel", json!(false)),
        ("/durable/systemctl", json!(["ctl", "a".repeat(64)])),
    ] {
        let mut bad = input.clone();
        *bad.pointer_mut(field).unwrap() = invalid;
        assert!(validate(&bad).is_err(), "{field}");
    }
    let mut longer = input.clone();
    longer["limits"]["time_ms"] = json!(120000);
    let config = parse(&longer)?;
    assert_eq!(
        config.durable.as_ref().unwrap().limits(&config)?.runtime,
        Duration::from_secs(120)
    );
    input["grants"]["build"] = json!(false);
    input["grants"]["cancel"] = json!(false);
    assert!(validate(&input).is_err());
    input["durable"]["action"] = json!("open");
    assert_eq!(validate(&input)?, initialization);
    input["durable"]["systemctl"]["sha256"] = json!("c".repeat(64));
    assert_ne!(validate(&input)?, initialization);
    input["durable"]["gate"] = json!("another-program");
    assert!(validate(&input).is_err());
    Ok(())
}

#[test]
fn durable_authority_requires_the_original_private_configuration() -> Result<()> {
    let (root, mut input) = fixture()?;
    input["durable"] = settings_json(&root.0);
    let bytes = serde_json::to_vec(&input)?;
    let path = root.0.join("service.json");
    fs::write(&path, &bytes)?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
    let (authority, config) = Authority::open(&path)?;
    authority.check()?;
    let replacement = root.0.join("new.json");
    fs::write(&replacement, &bytes)?;
    fs::set_permissions(&replacement, fs::Permissions::from_mode(0o600))?;
    fs::rename(replacement, &path)?;
    assert!(authority.check().is_err());
    let durable = config.durable.as_ref().unwrap();
    assert_eq!(hash(&durable.systemctl.sha256)?, [0xaa; 32]);
    assert!(hash(&"A".repeat(64)).is_err());
    assert!(hash("1234").is_err());
    assert!(disjoint(&durable.journal, &durable.journal.join("products")).is_err());
    Ok(())
}

#[test]
fn durable_eof_never_confirms_an_unsettled_worker() -> Result<()> {
    let cancelled = AtomicBool::new(true);
    let unresolved = || Err(anyhow::anyhow!("no retirement proof"));
    let contended = || Err(io::Error::from(io::ErrorKind::WouldBlock).into());
    for serving in [false, true] {
        assert!(continue_serving(serving, false, &cancelled, unresolved()).is_err());
        assert!(continue_serving(serving, false, &cancelled, contended()).is_err());
        assert_eq!(
            continue_serving(serving, false, &cancelled, Ok(true))?,
            serving
        );
        assert_eq!(
            continue_serving(serving, true, &cancelled, unresolved())?,
            serving
        );
    }
    cancelled.store(false, Ordering::Release);
    assert!(continue_serving(true, true, &cancelled, unresolved()).is_err());
    assert!(continue_serving(true, true, &cancelled, contended())?);
    check_controller_refusal(false)?;
    check_controller_refusal(true)
}

#[test]
fn runtime_must_fit_the_single_dispatch_frame() -> Result<()> {
    let (root, mut input) = fixture()?;
    input["durable"] = settings_json(&root.0);
    input["immutable_source"] = json!(true);
    input["grants"]["cancel"] = json!(true);
    let mut config: Config = serde_json::from_slice(&serde_json::to_vec(&input)?)?;
    let settings = config.durable.as_ref().unwrap();
    config.limits.time_ms = u64::MAX / 1_000_000;
    settings.limits(&config)?;
    config.limits.time_ms += 1;
    assert!(settings.limits(&config).is_err());
    Ok(())
}

#[test]
fn read_only_restart_never_reserves_new_build_capacity() -> Result<()> {
    let (root, mut input) = fixture()?;
    input["durable"] = settings_json(&root.0);
    input["durable"]["action"] = json!("open");
    input["immutable_source"] = json!(true);
    input["grants"]["build"] = json!(false);
    input["admission"]["host"]["service_unit"] = json!({
        "path": "/sys/fs/cgroup/worker", "cpu_quota_us": 50, "cpu_period_us": 100,
        "memory_bytes": 100, "swap_bytes": 0, "tasks": 16,
        "storage": "trusted-cooperative", "free_floor_bytes": u64::MAX - 100
    });
    let mut config: Config = serde_json::from_slice(&serde_json::to_vec(&input)?)?;
    let budget = Budget {
        cpus: [0].into(),
        tasks: 16,
        memory: 100,
        disk: 100,
        jobs: 1,
    };
    let settings = config.durable.as_ref().unwrap();
    settings.limits(&config)?;
    assert!(dispatch_capacity(&config, &budget)?.is_none());
    config.grants.build = true;
    config.grants.cancel = true;
    settings.limits(&config)?;
    assert!(dispatch_capacity(&config, &budget)
        .unwrap_err()
        .to_string()
        .contains("free floor exhausted"));
    Ok(())
}

#[test]
fn rejected_product_root_leaves_ledger_and_other_projects_usable() -> Result<()> {
    use crate::build_jobs::{admission::Claim, digest};
    use std::os::unix::fs::DirBuilderExt;

    let (root, input) = fixture()?;
    let config: Config = serde_json::from_slice(&serde_json::to_vec(&input)?)?;
    let mut settings: Settings =
        serde_json::from_slice(&serde_json::to_vec(&settings_json(&root.0))?)?;
    let private = |name: &str| -> Result<PathBuf> {
        let path = root.0.join(name);
        fs::DirBuilder::new().mode(0o700).create(&path)?;
        Ok(path)
    };
    let products = private("products")?;
    private("journal")?;
    let compiler = root.0.join("compiler");
    fs::write(&compiler, b"sealed")?;
    fs::set_permissions(&compiler, fs::Permissions::from_mode(0o500))?;
    let hash = digest(&compiler)?;
    let ledger = &config.admission.ledger;
    let budget = Budget {
        cpus: [0].into(),
        tasks: 16,
        memory: 100,
        disk: 100,
        jobs: 1,
    };
    let pool = Pool::initialize_new(ledger, budget.clone())?;
    let policy = || Policy::new(pool.clone(), [0].into(), 40, 40, config.profiles.clone());
    let attach = |settings: &Settings| -> Result<()> {
        let policy = settings.products_policy(policy()?)?;
        let mut project = Project::open_reserved(
            config.project.clone(),
            config.source.clone(),
            config.scratch.clone(),
            config.output.clone(),
            config.limits()?,
            compiler.clone(),
            &hash,
        )?;
        let mut bad: Settings =
            serde_json::from_slice(&serde_json::to_vec(&settings_json(&root.0))?)?;
        bad.action = "unknown".into();
        assert_eq!(
            bad.attach(&mut project, &policy).unwrap_err().to_string(),
            "unknown durable action"
        );
        settings.attach(&mut project, &policy)
    };
    settings.action = "invalid".into();
    assert!(settings.products_policy(policy()?).is_err());
    settings.action = "initialize".into();
    attach(&settings)?;
    let original = fs::read(ledger.join("ledger"))?;
    settings.action = "open".into();
    settings.products = private("wrong")?;
    assert!(attach(&settings).is_err());
    fs::remove_dir(&settings.products)?;
    assert_eq!(fs::read(ledger.join("ledger"))?, original);
    settings.products = products;
    // A bound store may not acquire a receipt outside its journal. The
    // failed restart must preserve both the extra file and the accounting.
    let unexpected = settings.products.join("receipt-unknown");
    fs::write(&unexpected, b"unpublished")?;
    assert_eq!(
        attach(&settings).unwrap_err().to_string(),
        "retained store differs from journal"
    );
    assert_eq!(fs::read(&unexpected)?, b"unpublished");
    assert_eq!(fs::read(ledger.join("ledger"))?, original);
    fs::remove_file(unexpected)?;
    attach(&settings)?;
    assert_eq!(fs::read(ledger.join("ledger"))?, original);

    let other = Pool::open(ledger, budget)?;
    let ticket = other.submit(Claim::isolated(
        [0].into(),
        40,
        40,
        &[(&compiler, &hash)],
        &private("work")?,
        &private("raw")?,
    )?)?;
    let available = Available {
        cpus: [0].into(),
        tasks: 16,
        memory: 100,
        disk: 100,
    };
    let mut lease = other
        .try_start(ticket, &available)?
        .expect("other project admitted");
    lease.release()?;

    // A previous, interrupted enrollment is not a valid open either.
    settings.products = private("unbound")?;
    pool.protect_store(&settings.products)?;
    let before = fs::read(ledger.join("ledger"))?;
    assert!(settings.products_policy(policy()?).is_err());
    assert_eq!(fs::read(ledger.join("ledger"))?, before);
    Ok(())
}

// Exercise the real supervisor pipe, endpoint and queued ticket without
// a manager. No authority check here may reach an actual worker launch.
fn check_controller_refusal(shared: bool) -> Result<()> {
    use crate::build_jobs::{broker::PendingObservationFailure, digest, Recipe};
    use std::os::unix::fs::DirBuilderExt;

    let (root, mut input) = fixture()?;
    let compiler = root.0.join("compiler");
    fs::write(&compiler, b"sealed")?;
    fs::set_permissions(&compiler, fs::Permissions::from_mode(0o500))?;
    let pin = digest(&compiler)?;
    input["compiler_sha256"] = json!(pin);
    input["durable"] = settings_json(&root.0);
    input["durable"]["shared_host_affinity"] = json!(shared);
    input["immutable_source"] = json!(true);
    input["grants"]["cancel"] = json!(true);
    // This directory is deliberately not a kernel cgroup mount.
    input["admission"]["host"]["cgroup_root"] = json!(root.0);
    let path = root.0.join("service.json");
    fs::write(&path, serde_json::to_vec(&input)?)?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
    let (authority, config) = Authority::open(&path)?;
    let settings = config.durable.as_ref().unwrap();
    for dir in [&settings.products, &settings.journal] {
        fs::DirBuilder::new().mode(0o700).create(dir)?;
    }
    let budget = Budget {
        cpus: [0].into(),
        tasks: 16,
        memory: 100,
        disk: 100,
        jobs: 1,
    };
    let pool = Pool::initialize_new(&config.admission.ledger, budget.clone())?;
    let policy = settings.products_policy(
        Policy::new(pool, [0].into(), 40, 40, config.profiles.clone())?.tasks(8),
    )?;
    let worker = manager::Tool::open(&compiler, hash(&pin)?)?;
    let mut project = Project::open_reserved(
        config.project.clone(),
        config.source.clone(),
        config.scratch.clone(),
        config.output.clone(),
        config.limits()?,
        compiler,
        &pin,
    )?;
    settings.attach(&mut project, &policy)?;
    let source = config.source.join("main.watt");
    fs::write(&source, "(module)")?;
    let mut broker = Broker::new(1, 1)?;
    let session = session(&mut broker, &config, project)?;
    let mut endpoint = Endpoint::bind(&config.socket, config.settings())?;
    let controller = Controller {
        config: &config,
        saved: None,
        authority,
        policy,
        budget,
        worker,
        manager: None,
        limits: settings.limits(&config)?,
        socket: endpoint.witness()?,
    };
    let identity = broker.submit_checked(
        &session,
        Recipe::Build,
        Path::new("main.watt"),
        &controller.policy,
        None,
        |_| Ok(()),
    )?;
    let (reader, writer) = io::pipe()?;
    let mut pipe = supervisor(reader)?;
    let error = controller
        .poll(&mut pipe, &mut endpoint, &mut broker, &session)
        .unwrap_err();
    assert!(error.is::<PendingObservationFailure>());
    let (flight, mut project) = broker.begin_flight(&session, &controller.policy)?.unwrap();
    let mut foreign = identity.clone();
    foreign.generation += 1;
    assert_eq!(
        controller
            .authorize(&flight, &foreign, &mut pipe)
            .unwrap_err()
            .to_string(),
        "supervised build identity changed"
    );
    // Selection cannot survive a vanished entry even if the remaining
    // directory and the connection still have their original identities.
    fs::remove_file(&source)?;
    assert_eq!(
        controller
            .authorize(&flight, &identity, &mut pipe)
            .unwrap_err()
            .to_string(),
        "read source main.watt"
    );
    assert!(!flight.cancelled.load(Ordering::Acquire));
    fs::write(&source, "(module $different)")?;
    assert_eq!(
        controller
            .authorize(&flight, &identity, &mut pipe)
            .unwrap_err()
            .to_string(),
        "supervised source changed"
    );
    fs::write(&source, "(module)")?;
    let observation = controller.observe().unwrap_err().to_string();
    assert_eq!(
        controller
            .authorize(&flight, &identity, &mut pipe)
            .unwrap_err()
            .to_string(),
        observation
    );
    assert_eq!(
        controller
            .attempt(&mut project, &flight, pipe.try_clone()?)
            .unwrap_err()
            .to_string(),
        observation
    );
    // While the controller owns the job the normal broker has no copy.
    // Poll the real endpoint for each new connection. Only this flight
    // can answer status and cancellation, and it cannot admit another job.
    use crate::build_jobs::{broker::Request, Unconfirmed};
    let mut exchange = |request| -> Result<Value> {
        let connection = Connection::open(&config.socket, config.settings())?;
        thread::scope(|scope| {
            let client = scope.spawn(move || connection.send(request));
            let started = Instant::now();
            while !client.is_finished() {
                ensure!(
                    started.elapsed() < config.settings().timeout,
                    "flight reply timed out"
                );
                endpoint.tick_with(
                    &mut broker,
                    &session,
                    &controller.policy,
                    || panic!("a detached worker cannot admit another job"),
                    Some(&flight),
                )?;
                pause();
            }
            client.join().unwrap()
        })
    };
    let job = identity.job.clone();
    let status = exchange(Request::Status { job: job.clone() })?;
    assert_eq!(status["job"], job);
    assert_eq!(status["status"], "Queued");
    assert_eq!(status["project"], config.project);
    assert!(status["queued_for"].is_object());
    for denied in [
        Request::Status {
            job: "other".into(),
        },
        Request::Submit {
            recipe: Recipe::Build,
            entry: "main.watt".into(),
        },
    ] {
        assert_eq!(
            exchange(denied).unwrap_err().to_string(),
            "build operation declined"
        );
    }
    assert!(!flight.cancelled.load(Ordering::Acquire));
    let refused = exchange(Request::Cancel { job }).unwrap_err();
    assert!(matches!(
        refused.downcast_ref::<Unconfirmed>(),
        Some(Unconfirmed::Cancel)
    ));
    assert!(flight.cancelled.load(Ordering::Acquire));
    drop(writer);
    controller.poll(&mut pipe, &mut endpoint, &mut broker, &session)?;
    flight.interrupt();
    broker.finish_flight(&flight, project)?;
    // A second queued ticket loses its supervisor before any launch.
    // Only the detached flight can answer while the scoped task is alive.
    let next = broker.submit_checked(
        &session,
        Recipe::Build,
        Path::new("main.watt"),
        &controller.policy,
        None,
        |_| Ok(()),
    )?;
    assert_ne!(next.job, identity.job);
    let (active, detached) = broker
        .begin_flight(&session, &controller.policy)?
        .context("missing queued flight")?;
    let (reader, writer) = io::pipe()?;
    let mut pipe = supervisor(reader)?;
    controller.confirm_supervisor(&active, &mut pipe)?;
    assert!(!active.cancelled.load(Ordering::Acquire));
    let connection = Connection::open(&config.socket, config.settings())?;
    thread::scope(|scope| -> Result<()> {
        let job = next.job.clone();
        let client = scope.spawn(move || {
            let _keep_open = writer;
            connection.send(Request::Status { job })
        });
        let task = scope.spawn(|| -> Result<bool> {
            let start = Instant::now();
            while !active.cancelled.load(Ordering::Acquire) {
                ensure!(
                    start.elapsed() < config.settings().timeout,
                    "flight not interrupted"
                );
                pause();
            }
            Ok(false)
        });
        let (serving, outcome) = controller.supervise(
            &mut pipe,
            &mut endpoint,
            &mut broker,
            &session,
            &active,
            task,
        )?;
        assert!(!serving);
        let outcome = outcome?;
        assert!(!outcome);
        let resume = continue_serving(
            serving,
            detached.pending.is_some(),
            &active.cancelled,
            Ok(outcome),
        )?;
        assert!(!finish_turn(&mut pipe, resume)?);
        assert!(active.cancelled.load(Ordering::Acquire));
        let status = client.join().unwrap()?;
        assert_eq!(status["job"], next.job);
        assert_eq!(status["status"], "Queued");
        Ok(())
    })?;
    assert_eq!(
        controller
            .confirm_supervisor(&active, &mut pipe)
            .unwrap_err()
            .to_string(),
        "service supervisor disconnected"
    );
    #[cfg(panic = "unwind")]
    thread::scope(|scope| {
        // EOF must never mask a lost worker result at the join boundary.
        let task = scope.spawn(|| -> Result<bool> { panic!("lost supervisor result") });
        let error = controller
            .supervise(
                &mut pipe,
                &mut endpoint,
                &mut broker,
                &session,
                &active,
                task,
            )
            .unwrap_err();
        assert_eq!(error.to_string(), "supervised build thread failed");
    });
    let gate = File::open(config.admission.ledger.join("gate"))?;
    gate.try_lock()?;
    broker.finish_flight(&active, detached)?;
    assert!(busy(&broker.reap_finished().unwrap_err()));
    // A busy maintenance turn may process requests, but cannot announce
    // terminal status until the ledger confirms that the ticket is gone.
    let (reader, writer) = io::pipe()?;
    let mut pipe = supervisor(reader)?;
    let connection = Connection::open(&config.socket, config.settings())?;
    thread::scope(|scope| -> Result<()> {
        let job = next.job.clone();
        let client = scope.spawn(move || {
            let _keep_open = writer;
            connection.send(Request::Status { job })
        });
        controller.poll(&mut pipe, &mut endpoint, &mut broker, &session)?;
        assert_eq!(
            client.join().unwrap().unwrap_err().to_string(),
            "build operation declined"
        );
        Ok(())
    })?;
    drop(gate);
    broker.reap_finished()?;
    let response = broker.dispatch(&session, Request::Status { job: next.job })?;
    assert_eq!(serde_json::to_value(response)?["status"], "Cancelled");
    assert!(fs::read_dir(&config.scratch)?.next().is_none());
    assert!(fs::read_dir(&settings.products)?.next().is_none());
    Ok(())
}

#[test]
fn dispatch_needs_a_matching_sealed_worker_and_capped_controller() -> Result<()> {
    use crate::build_jobs::digest;
    use std::os::unix::fs::DirBuilderExt;

    let (root, mut input) = fixture()?;
    super::super::tests::service_ledger(&mut input)?;
    let compiler = root.0.join("compiler");
    fs::write(&compiler, b"sealed")?;
    fs::set_permissions(&compiler, fs::Permissions::from_mode(0o500))?;
    let pin = digest(&compiler)?;
    let reviewed = manager::Tool::open(&compiler, hash(&pin)?)?;
    let path = root.0.join("config.json");
    File::create_new(&path)?.set_permissions(fs::Permissions::from_mode(0o600))?;
    fs::write(&path, serde_json::to_vec(&input)?)?;
    assert_eq!(
        serve_dispatch(&path, &reviewed).unwrap_err().to_string(),
        "missing durable grant"
    );
    for name in ["journal", "products"] {
        fs::DirBuilder::new()
            .mode(0o700)
            .create(root.0.join(name))?;
    }
    input["durable"] = settings_json(&root.0);
    input["immutable_source"] = json!(true);
    input["grants"]["cancel"] = json!(true);
    let decline = |input: &Value, disconnect: bool| -> Result<String> {
        fs::write(&path, serde_json::to_vec(input)?)?;
        let (reader, writer) = io::pipe()?;
        if disconnect {
            drop(writer);
        }
        Ok(dispatch_with_input(&path, &reviewed, reader)
            .unwrap_err()
            .to_string())
    };
    let ledger = root.0.join("ledger/ledger");
    let prior = fs::read(&ledger)?;
    assert_eq!(
        decline(&input, true)?,
        "build supervisor disconnected at startup"
    );
    assert_eq!(
        decline(&input, false)?,
        "dispatch compiler differs from reviewed CLI"
    );
    input["compiler_sha256"] = json!(pin);
    assert_eq!(
        decline(&input, false)?,
        "durable service requires a capped controller"
    );

    // A read-only reopen skips the build-only input seal but must still
    // verify the pinned compiler before accepting any stored products.
    let mut read = input.clone();
    read["durable"]["action"] = json!("open");
    read["grants"]["build"] = json!(false);
    read["grants"]["cancel"] = json!(false);
    let reopen = |input: &Value| -> Result<manager::Tool> {
        fs::write(&path, serde_json::to_vec(input)?)?;
        let config = config(&path)?;
        let settings = config.durable.as_ref().unwrap();
        settings.limits(&config)?;
        open_worker(&path, &config, settings, &compiler)
    };
    assert_eq!(reopen(&read)?.digest(), reviewed.digest());
    read["compiler_sha256"] = json!("0".repeat(64));
    assert_eq!(
        reopen(&read)
            .err()
            .context("accepted a different compiler")?
            .to_string(),
        "supervisor tool digest changed"
    );

    // A plausible budget and path alone cannot establish a live cgroup.
    let unit = root.0.join("unit");
    File::create_new(&unit)?;
    input["admission"]["host"]["cgroup_root"] = json!(root.0);
    input["admission"]["host"]["service_unit"] = json!({
        "path": unit, "cpu_quota_us": 50_000, "cpu_period_us": 100_000,
        "memory_bytes": 64, "swap_bytes": 0, "tasks": 12, "volume_bytes": 64
    });
    assert_eq!(decline(&input, false)?, "expected worker cgroup directory");

    // Exercise both the startup budget check and the independent connection
    // guard. Neither denial may invoke the tools or contact a user manager.
    for (field, name) in [("systemctl", "ctl"), ("systemd_run", "run")] {
        let tool = root.0.join(name);
        fs::write(&tool, name)?;
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o500))?;
        input["durable"][field]["sha256"] = json!(digest(&tool)?);
    }
    input["durable"]["control_ms"] = json!(0);
    assert_eq!(
        decline(&input, false)?,
        "invalid supervised worker or journal budget"
    );
    let (authority, config) = Authority::open(&path)?;
    let settings = config.durable.as_ref().unwrap();
    let connect = || {
        authority.connect_manager(
            settings,
            settings.systemctl.open()?,
            settings.systemd_run.open()?,
        )
    };
    let error = connect().err().context("unexpected manager connection")?;
    assert_eq!(error.to_string(), "missing supervisor command deadline");
    assert_eq!(
        error.downcast_ref::<io::Error>().unwrap().kind(),
        io::ErrorKind::InvalidData
    );
    fs::write(&path, b"{}")?;
    assert_eq!(
        connect()
            .err()
            .context("changed authority accepted")?
            .to_string(),
        "durable build authority changed"
    );
    assert_eq!(fs::read(ledger)?, prior);
    assert!(!root.0.join("service").try_exists()?);
    for name in ["journal", "products", "scratch", "profiles"] {
        assert!(fs::read_dir(root.0.join(name))?.next().is_none());
    }
    Ok(())
}

#[test]
fn saved_dispatch_requires_a_sealed_pair_and_exclusive_test_authority() -> Result<()> {
    use crate::build_jobs::digest;
    let (root, mut input) = fixture()?;
    input["durable"] = settings_json(&root.0);
    input["immutable_source"] = json!(true);
    input["grants"]["cancel"] = json!(true);
    input["grants"]["build"] = json!(false);
    input["grants"]["test"] = json!(true);
    let decode = |value: &Value| serde_json::from_value::<Config>(value.clone());
    let check = |config: &Config| config.durable.as_ref().unwrap().limits(config);
    assert!(check(&decode(&input)?).is_err());
    let source = root.0.join("source");
    let suite = source.join(snapshot::SUITE);
    let target = source.join(snapshot::TARGET);
    for file in [&suite, &target] {
        fs::write(file, b"\0asm\x01\0\0\0")?;
        fs::set_permissions(file, fs::Permissions::from_mode(0o400))?;
    }
    input["saved_test"] = json!({
        "suite": snapshot::SUITE, "suite_sha256": digest(&suite)?,
        "target": snapshot::TARGET, "target_sha256": digest(&target)?,
    });
    let config = decode(&input)?;
    check(&config)?;
    let saved = config.saved_pair()?.unwrap();
    let limits = config.limits()?;
    let capture = |config: &Config, recipe, entry: &str| {
        authorized_input(config, Some(&saved), recipe, entry, limits)
    };
    let original = capture(&config, Recipe::Test, snapshot::SUITE)?;
    assert_eq!(original.files.len(), 2);
    assert!(capture(&config, Recipe::Test, "main.watt").is_err());
    assert!(capture(&config, Recipe::Build, snapshot::SUITE).is_err());
    assert!(authorized_input(&config, None, Recipe::Test, snapshot::SUITE, limits).is_err());
    for (field, invalid) in [
        ("/grants/build", true),
        ("/grants/read", false),
        ("/grants/cancel", false),
        ("/grants/pull", true),
        ("/immutable_source", false),
    ] {
        let mut bad = input.clone();
        *bad.pointer_mut(field).unwrap() = json!(invalid);
        assert!(check(&decode(&bad)?).is_err(), "{field}");
    }
    input["grants"]["test"] = json!(false);
    input["grants"]["build"] = json!(true);
    assert!(check(&decode(&input)?).is_err());
    input["grants"]["build"] = json!(false);
    input["grants"]["cancel"] = json!(false);
    assert!(decode(&input)?.saved_pair().is_err());
    input["durable"]["action"] = json!("open");
    let reader = decode(&input)?;
    check(&reader)?;
    assert_eq!(reader.saved_pair()?.unwrap().capture()?, original);
    assert!(capture(&reader, Recipe::Test, snapshot::SUITE).is_err());
    for file in [&suite, &target] {
        fs::set_permissions(file, fs::Permissions::from_mode(0o500))?;
        for policy in [&config, &reader] {
            assert_eq!(
                policy.saved_pair().err().unwrap().to_string(),
                "expected private, single-link sealed input"
            );
        }
        fs::set_permissions(file, fs::Permissions::from_mode(0o400))?;
    }
    input["saved_test"]["suite_sha256"] = json!("0".repeat(64));
    assert!(decode(&input)?.saved_pair().is_err());
    // An identical replacement cannot satisfy the writer's original pin.
    let repinned = config.saved_pair()?.unwrap();
    assert_eq!(repinned.capture()?, original);
    fs::rename(&suite, source.join("prior"))?;
    fs::copy(&target, &suite)?;
    assert!(authorized_input(
        &config,
        Some(&repinned),
        Recipe::Test,
        snapshot::SUITE,
        limits
    )
    .is_err());
    Ok(())
}

#[test]
fn shared_affinity_narrows_only_the_disposable_attempt() -> Result<()> {
    let (root, mut input) = fixture()?;
    input["durable"] = settings_json(&root.0);
    input["immutable_source"] = json!(true);
    input["grants"]["cancel"] = json!(true);
    let decode = |value: &Value| serde_json::from_value::<Config>(value.clone());
    let binding = |value: &Value| decode(value)?.durable.unwrap().binding();
    let legacy = binding(&input)?;
    input["durable"]["shared_host_affinity"] = json!(false);
    assert_eq!(binding(&input)?, legacy);
    input["durable"]["shared_host_affinity"] = json!("true");
    assert!(decode(&input).is_err());
    input["durable"]["shared_host_affinity"] = json!(true);
    assert_ne!(binding(&input)?, legacy);
    let inherited = sched_getaffinity(None)?;
    let allowed: BTreeSet<_> = (0..CpuSet::MAX_CPU)
        .filter(|&cpu| inherited.is_set(cpu))
        .map(|cpu| cpu as u32)
        .collect();
    let worker = *allowed.first().unwrap();
    input["admission"]["budget"]["cpus"] = json!(allowed);
    input["admission"]["worker"]["cpus"] = json!([worker]);
    let config = decode(&input)?;
    let settings = config.durable.as_ref().unwrap();
    settings.limits(&config)?;
    let outside = CpuSet::MAX_CPU as u32;
    input["admission"]["worker"]["cpus"] = json!([outside]);
    assert!(settings.limits(&decode(&input)?).is_err());
    input["admission"]["budget"]["cpus"] = json!([worker, worker]);
    assert!(settings.limits(&decode(&input)?).is_err());
    let budget = Budget {
        cpus: allowed,
        tasks: 16,
        memory: 100,
        disk: 100,
        jobs: 1,
    };
    check_affinity(&budget.cpus)?;
    let mut wrong = budget.clone();
    wrong.cpus.insert(outside);
    assert!(dispatch_capacity(&config, &wrong).is_err());
    thread::scope(|scope| {
        scope
            .spawn(|| -> Result<()> {
                assert!(bind_attempt(&[outside], &budget).is_err());
                assert!(bind_attempt(&[worker], &wrong).is_err());
                bind_attempt(&[worker], &budget)?;
                check_affinity(&[worker].into())?;
                if budget.cpus.len() > 1 {
                    assert!(dispatch_capacity(&config, &budget).is_err());
                    assert!(bind_attempt(&[worker], &budget).is_err());
                }
                Ok(())
            })
            .join()
            .unwrap()
    })?;
    assert!(sched_getaffinity(None)? == inherited);
    Ok(())
}
