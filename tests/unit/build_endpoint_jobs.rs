use super::{Connection, Endpoint, Settings};
use crate::build_jobs::{
    admission::{Available, Budget, Claim, Pool},
    broker::{Broker, Grants},
    digest, frontend,
    reserved::Policy,
    Limits, Project, Scratch,
};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn private_dir(path: PathBuf) -> Result<Scratch> {
    DirBuilder::new().mode(0o700).create(&path)?;
    Ok(Scratch(path))
}

fn mcp_artifacts(conn: &Connection, limit: usize, job: &str) -> Result<Vec<Value>> {
    let mut input = Vec::from(concat!(
        r#"{"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        "\n"
    ));
    for (i, (name, args)) in [
        ("build_result", json!({"job":job})),
        ("build_artifact_list", json!({"job":job})),
        (
            "build_artifact_get",
            json!({"job":job,"artifact":"module.wasm","offset":1,"length":3}),
        ),
        (
            "build_artifact_pull",
            json!({"job":job,"artifact":"module.wasm","destination":"app.wasm"}),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let call = json!({"jsonrpc":"2.0","id":i+1,"method":"tools/call",
            "params":{"name":name,"arguments":args}});
        serde_json::to_writer(&mut input, &call)?;
        input.push(b'\n');
    }
    let mut output = Vec::new();
    frontend::stdio(&input[..], &mut output, limit, |r| conn.send(r))?;
    let replies = serde_json::Deserializer::from_slice(&output)
        .into_iter::<Value>()
        .collect::<serde_json::Result<Vec<_>>>()?;
    assert_eq!(replies.len(), 5);
    assert_eq!(replies[0]["id"], 0);
    let mut rows = Vec::new();
    for (i, reply) in replies[1..].iter().enumerate() {
        assert_eq!(reply["id"], i + 1);
        assert_eq!(reply["result"]["isError"], false, "{reply}");
        rows.push(reply["result"]["structuredContent"].clone());
    }
    Ok(rows)
}

#[test]
fn cli_and_mcp_share_a_reserved_job_reaped_by_idle_socket_ticks() -> Result<()> {
    let suffix = format!(
        "{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    );
    let home = PathBuf::from(std::env::var_os("HOME").context("private HOME")?).canonicalize()?;
    let root = private_dir(home.join(format!("watt-endpoint-{suffix}")))?;
    let socket_dir = private_dir(home.join(format!("watt-ipc-{suffix}")))?;
    let socket = socket_dir.0.join("s");
    let base = &root.0;
    for dir in ["src", "jobs", "out", "profiles", "probe", "probe-profiles"] {
        DirBuilder::new().mode(0o700).create(base.join(dir))?;
    }
    fs::write(base.join("src/app.watt"), "(module)\n")?;
    fs::write(base.join("out/kept.wasm"), b"saved output")?;

    // A fixed test fixture, sealed before registration. Open the private
    // Linux FIFO read/write so neither end depends on launch timing.
    let release = base.join("release");
    ensure!(
        std::process::Command::new("mkfifo")
            .arg(&release)
            .status()?
            .success(),
        "create test barrier"
    );
    let mut gate = OpenOptions::new().read(true).write(true).open(release)?;
    let compiler = base.join("compiler");
    fs::write(
        &compiler,
        r#"#!/bin/sh
set -eu
[ "$*" = "build ./app.watt --root . --no-cache -o ../result.wasm" ]
IFS= read -r source < "$2"
[ "$source" = "(module)" ]
IFS= read -r token < ../../../release
[ "$token" = go ]
printf '\000asm\001\000\000\000' > "$7"
"#,
    )?;
    fs::set_permissions(&compiler, fs::Permissions::from_mode(0o500))?;
    let pin = digest(&compiler)?;
    let project = Project::open_reserved(
        "ipc".into(),
        base.join("src"),
        base.join("jobs"),
        base.join("out"),
        Limits {
            files: 2,
            input_bytes: 4096,
            output_bytes: 4096,
            time: Duration::from_secs(10),
            jobs: 2,
        },
        compiler.clone(),
        &pin,
    )?;
    let mut broker = Broker::new(1, 2)?;
    let editor = broker.register_coordinated(project)?;
    let session = broker.authorize_pull(
        &editor,
        Grants {
            build: true,
            test: false,
            read: true,
            cancel: true,
        },
    )?;
    let available = || Available {
        tasks: 16,
        cpus: [0].into(),
        memory: 100,
        disk: 100,
    };
    let pool = Pool::initialize_new(
        &base.join("ledger"),
        Budget {
            tasks: 16,
            cpus: [0].into(),
            memory: 100,
            disk: 100,
            jobs: 2,
        },
    )?;
    let policy = Policy::new(pool.clone(), [0].into(), 40, 40, base.join("profiles"))?;
    let settings = Settings {
        message_bytes: 8192,
        clients: 2,
        timeout: Duration::from_secs(5),
    };
    let mut endpoint = Endpoint::bind(&socket, settings)?;
    let observer = broker.authorize(
        "ipc",
        Grants {
            build: false,
            test: false,
            read: true,
            cancel: false,
        },
    )?;
    endpoint.tick(&mut broker, &session, &policy, || Ok(available()))?;
    assert!(endpoint
        .tick(&mut broker, &observer, &policy, || Ok(available()))
        .is_err());
    let cli = Connection::open(&socket, settings)?;
    let small = Connection::open(
        &socket,
        Settings {
            message_bytes: 192,
            ..settings
        },
    )?;
    let send = |words: &str| {
        let args = words
            .split_whitespace()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        cli.send(frontend::command(&args)?.context("expected job request")?)
    };
    let headroom = AtomicBool::new(true);
    let observed_exhaustion = AtomicBool::new(false);
    let malformed = AtomicBool::new(false);
    let mut exercise = || -> Result<()> {
        // The request fits, but its identity would exceed the client's
        // frame. Reject before acquiring a lease or creating any scratch.
        let request = frontend::command(
            &["submit", "--source", "app.watt", "--recipe", "build"].map(str::to_owned),
        )?
        .unwrap();
        assert_eq!(
            small.send(request).unwrap_err().to_string(),
            "build operation declined"
        );
        assert_eq!(fs::read_dir(base.join("jobs"))?.count(), 0);
        // An older conflicting holder leaves the acknowledged ticket queued.
        // No child may materialize files and cancellation must retire only
        // this ticket, never the older holder. Take a new socket per request.
        let blocker = pool.submit(Claim::isolated(
            [0].into(),
            40,
            40,
            &[(&compiler, &pin)],
            &base.join("probe"),
            &base.join("probe-profiles"),
        )?)?;
        let mut lease = pool
            .try_start(blocker, &available())?
            .context("start blocker")?;
        malformed.store(true, Ordering::Release);
        let first = send("submit --source app.watt --recipe build")?;
        let cancelled = first["identity"]["job"]
            .as_str()
            .context("missing queued job")?;
        assert_eq!(
            send(&format!("status --job {cancelled}"))?["status"],
            "Queued"
        );
        assert!(!base.join("jobs").join(cancelled).join("input").exists());
        assert!(send(&format!("result --job {cancelled}")).is_err());
        assert_eq!(
            send(&format!("cancel --job {cancelled}"))?["status"],
            "Cancelled"
        );
        let retired = send(&format!("result --job {cancelled}"))?;
        assert_eq!(retired["receipt"]["status"], "Cancelled");
        assert_eq!(retired["receipt"]["identity"], first["identity"]);
        assert!(retired["receipt"]["queued_for"].is_object());
        assert!(!base.join("jobs").join(cancelled).exists());
        malformed.store(false, Ordering::Release);
        let submitted = send("submit --source app.watt --recipe build")?;
        let identity = &submitted["identity"];
        let job = identity["job"].as_str().context("missing job")?;
        assert_eq!(identity["compiler_sha256"], pin);
        let scratch = base.join("jobs").join(job);
        assert!(scratch.is_dir());
        let status = format!("status --job {job}");
        let pending_ledger = fs::read(base.join("ledger/ledger"))?;
        assert_eq!(send(&status)?["status"], "Queued");
        assert_eq!(send(&status)?["status"], "Queued");
        assert_eq!(fs::read(base.join("ledger/ledger"))?, pending_ledger);
        assert!(!scratch.join("input").exists());
        assert!(send(&format!("result --job {job}")).is_err());
        // Even after the conflicting holder releases, temporarily exhausted
        // live resources must preserve the ticket rather than start or retry.
        headroom.store(false, Ordering::Release);
        // The previous tick may have already observed spare capacity.
        // Release the blocker only after a fresh, empty observation.
        let deadline = Instant::now() + settings.timeout;
        while !observed_exhaustion.load(Ordering::Acquire) {
            ensure!(Instant::now() < deadline, "missing empty host observation");
            thread::sleep(Duration::from_millis(2));
        }
        lease.release()?;
        assert_eq!(send(&status)?["status"], "Queued");
        assert!(!scratch.join("input").exists());
        headroom.store(true, Ordering::Release);
        let deadline = Instant::now() + settings.timeout;
        let running = loop {
            let state = send(&status)?;
            if state["status"] == "Running" {
                break state;
            }
            assert_eq!(state["status"], "Queued");
            ensure!(Instant::now() < deadline, "queued ticket did not start");
            thread::sleep(Duration::from_millis(2));
        };
        assert_eq!(running["status"], "Running");
        assert_eq!(running["project"], "ipc");
        assert_eq!(running["worker"], "local");

        // A second claim fits the byte budgets, but needs the same CPU.
        let ticket = pool.submit(Claim::isolated(
            [0].into(),
            40,
            40,
            &[(&compiler, &pin)],
            &base.join("probe"),
            &base.join("probe-profiles"),
        )?)?;
        assert!(pool.try_start(ticket, &available())?.is_none());
        gate.write_all(b"go\n")?;
        // No status, result or submit can perform maintenance for the host.
        let deadline = Instant::now() + settings.timeout;
        while scratch.try_exists()? {
            ensure!(
                Instant::now() < deadline,
                "idle endpoint failed to reap job"
            );
            thread::sleep(Duration::from_millis(2));
        }
        pool.try_start(ticket, &available())?
            .context("idle endpoint left the CPU reserved")?
            .release()?;
        assert_eq!(send(&status)?["status"], "Succeeded");

        let mcp = Connection::open(&socket, settings)?;
        let pull = super::Request::Pull {
            job: job.into(),
            artifact: "module.wasm".into(),
            destination: "app.wasm".into(),
        };
        assert_eq!(
            small.send(pull).unwrap_err().to_string(),
            "build operation declined"
        );
        assert!(!base.join("out/app.wasm").try_exists()?);
        let rows = mcp_artifacts(&mcp, settings.message_bytes, job)?;
        assert_eq!(&rows[0]["receipt"]["identity"], identity);
        assert_eq!(rows[0]["receipt"]["status"], "Succeeded");
        assert_eq!(rows[0]["receipt"]["exit_code"], 0);
        assert!(rows[0]["receipt"]["queued_for"].is_object());
        let module = base.join("out/app.wasm");
        let wasm = b"\0asm\x01\0\0\0";
        assert_eq!(fs::read(&module)?, wasm);
        let artifact = json!({"name":"module.wasm","length":8,
            "media_type":"application/wasm","sha256":digest(&module)?});
        assert_eq!(
            rows[1],
            json!({"op":"list","job":job,"artifacts":[artifact]})
        );
        assert_eq!(
            rows[2],
            json!({"op":"get","job":job,"artifact":artifact,
            "offset":1,"bytes":[97,115,109]})
        );
        assert_eq!(
            rows[3],
            json!({"op":"pull","job":job,"artifact":artifact,
            "destination":"app.wasm"})
        );

        let pull = format!("artifact pull --job {job} --artifact module.wasm --destination");
        assert_eq!(
            send(&format!("{pull} kept.wasm")).unwrap_err().to_string(),
            "build operation declined"
        );
        editor.edit(|src| {
            fs::write(src.join("app.watt"), "(module $b)")?;
            Ok(())
        })?;
        assert_eq!(
            send(&format!("{pull} stale.wasm")).unwrap_err().to_string(),
            "build operation declined"
        );
        assert_eq!(fs::read(&module)?, wasm);
        assert_eq!(fs::read(base.join("out/kept.wasm"))?, b"saved output");
        assert_eq!(fs::read_dir(base.join("out"))?.count(), 2);
        let get = send(&format!("artifact get --job {job} --artifact module.wasm"))?;
        assert_eq!(get["artifact"], artifact);
        assert_eq!(get["bytes"], json!(wasm));
        Ok(())
    };
    thread::scope(|scope| {
        let (stop, rx) = mpsc::channel::<()>();
        let headroom = &headroom;
        let observed_exhaustion = &observed_exhaustion;
        let malformed = &malformed;
        let host = scope.spawn(move || -> Result<()> {
            while let Err(RecvTimeoutError::Timeout) = rx.recv_timeout(Duration::from_millis(2)) {
                let outcome = endpoint.tick(&mut broker, &session, &policy, || {
                    if malformed.load(Ordering::Acquire) {
                        anyhow::bail!("malformed host sample");
                    }
                    Ok(if headroom.load(Ordering::Acquire) {
                        available()
                    } else {
                        observed_exhaustion.store(true, Ordering::Release);
                        Available {
                            tasks: 0,
                            cpus: [].into(),
                            memory: 0,
                            disk: 0,
                        }
                    })
                });
                if let Err(error) = outcome {
                    assert!(error.is::<crate::build_jobs::broker::PendingObservationFailure>());
                }
            }
            // A buffered reply and a queued connection both predate revocation.
            // Neither may advance on a denied maintenance turn.
            let (mut peer, stream) = std::os::unix::net::UnixStream::pair()?;
            peer.set_nonblocking(true)?;
            endpoint.clients.push(super::Pending {
                stream,
                accepted: Instant::now(),
                bytes: b"buffered".to_vec(),
                written: Some(0),
            });
            let queued = endpoint.connection.connect()?;
            broker.revoke(&session)?;
            assert!(endpoint
                .tick(&mut broker, &session, &policy, || Ok(available()))
                .is_err());
            assert!(endpoint.clients.is_empty());
            assert_eq!(peer.read(&mut [0u8; 1])?, 0);
            drop(endpoint.listener.accept()?);
            drop(queued);
            assert!(endpoint
                .tick(&mut broker, &observer, &policy, || Ok(available()))
                .is_err());
            Ok(())
        });
        let result = exercise();
        drop(stop);
        host.join().expect("endpoint host panicked")?;
        result
    })
}
