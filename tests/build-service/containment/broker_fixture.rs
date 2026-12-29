//! A separate operator test for a verified private volume. Refuse missing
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

fn get(broker: &mut Broker, session: &Session, job: &str, name: &str) -> Result<Vec<u8>> {
    let Response::Get { bytes, .. } = broker.dispatch(
        session,
        Request::Get {
            job: job.to_owned(),
            artifact: name.into(),
            offset: 0,
            length: 65536,
        },
    )?
    else {
        anyhow::bail!("missing product")
    };
    Ok(bytes)
}

pub fn run() -> Result<()> {
    ensure!(
        env::var("WATT_BROKER_PROOF")? == "1",
        "missing explicit operator approval"
    );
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
        .service_unit(unit.capture(host, worker_policy, &config.scratch, &config.profiles)?)?
        .enforce()?
        .retained_products(PathBuf::from(env::var("WATT_BROKER_PRODUCTS")?))?;
    let scratch = claim_scratch(&config.scratch)?;
    let profiles = claim_scratch(&config.profiles)?;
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
            !item.starts_with(&journal_root) && !journal_root.starts_with(item),
            "journal path overlaps operator inputs"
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
        ensure!(
            volume
                .f_blocks
                .checked_mul(volume.f_frsize)
                .is_some_and(|total| total > 0 && total <= unit.volume_bytes)
                && fd_mount_id(&pin_path(&config.scratch)?)? == mount,
            "private volume exceeds grant"
        );
        Ok(())
    };
    verify()?;
    let manager = Supervisor::connect(
        manager::Trust::CooperativeUserManager,
        tool("WATT_SYSTEMCTL")?,
        tool("WATT_SYSTEMD_RUN")?,
        Duration::from_secs(6),
    )?;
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
    project.attach_durable_queue(&policy, Journal::initialize(&journal_root, binding, limit)?)?;
    let mut broker = Broker::new(1, 2)?;
    let session = session(&mut broker, &config, project)?;
    let mut identities = Vec::new();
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
        let Response::Result { receipt } =
            broker.dispatch(&session, Request::Result { job: job.clone() })?
        else {
            anyhow::bail!("missing live receipt")
        };
        assert_eq!(receipt.status, outcome);
        assert!(receipt.queued_for.is_some());
        assert_eq!(
            serde_json::to_vec(&receipt.identity)?,
            serde_json::to_vec(&identity)?
        );
        if outcome == Status::Succeeded {
            let bytes = get(&mut broker, &session, job, "module.wasm")?;
            assert_eq!(format!("{:x}", Sha256::digest(&bytes)), module_pin);
            assert_eq!(
                get(&mut broker, &session, job, "stderr")?,
                b"build cache: bypass (disabled)\n"
            );
        } else {
            assert!(get(&mut broker, &session, job, "module.wasm").is_err());
            if outcome == Status::Failed {
                assert!(!get(&mut broker, &session, job, "stderr")?.is_empty());
            } else {
                assert!(receipt.elapsed.is_zero());
                assert!(get(&mut broker, &session, job, "stderr").is_err());
            }
        }
        assert!(get(&mut broker, &session, job, "stdout").is_err());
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
            !config.scratch.join(job).try_exists()? && !config.profiles.join(job).try_exists()?,
            "scratch or empty profile directory survived confirmed release"
        );
        identities.push(receipt);
    }
    drop(broker);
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
            status,
            child_pid,
            ..
        } = &record.state
        else {
            anyhow::bail!("missing supervised retirement")
        };
        assert_eq!(*status, expected);
        assert_eq!(leaf.binding, record.binding);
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
    let mut restarted = make()?;
    restarted.attach_durable_queue(&policy, journal)?;
    restarted.restore_durable_history(&policy)?;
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
    for prior in identities {
        let job = &prior.identity.job;
        let result = || Request::Result { job: job.clone() };
        assert!(fresh.dispatch(&session, result()).is_err());
        let Response::Result { receipt } = fresh.dispatch(&reader, result())? else {
            anyhow::bail!("missing restored receipt")
        };
        assert_eq!(serde_json::to_vec(&receipt)?, serde_json::to_vec(&prior)?);
        let Response::List { artifacts, .. } =
            fresh.dispatch(&reader, Request::List { job: job.clone() })?
        else {
            anyhow::bail!("missing restored manifest")
        };
        let success = prior.status == Status::Succeeded;
        assert_eq!(artifacts.iter().any(|a| a.name == "module.wasm"), success);
        let module = get(&mut fresh, &reader, job, "module.wasm");
        if success {
            assert_eq!(format!("{:x}", Sha256::digest(module?)), module_pin);
        } else {
            assert!(module.is_err());
        }
        assert_eq!(artifacts.is_empty(), prior.status == Status::Cancelled);
        for artifact in artifacts {
            let bytes = get(&mut fresh, &reader, job, artifact.name)?;
            assert_eq!(format!("{:x}", Sha256::digest(&bytes)), artifact.sha256);
            assert_eq!(bytes.len() as u64, artifact.length);
        }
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
    }
    verify()?;
    assert!(!config.output.join("stale.wasm").try_exists()?);
    Ok(())
}
