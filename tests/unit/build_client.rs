use super::*;
use crate::build_jobs::{wire, Scratch};
use std::fs;
use std::io::Cursor;
use std::os::unix::fs::DirBuilderExt;
use std::time::{SystemTime, UNIX_EPOCH};

const ENTRY: &str = "main.watt";
const JOB: &str = "111-222-0";
const MODULE: &str = "module.wasm";
const WASM: &[u8] = b"\0asm\x01\0\0\0";

struct Fixture {
    _scratch: Scratch,
    project: Project,
    pin: String,
    toolchain: String,
    compiler: String,
    hello: Vec<u8>,
    identity: Value,
}

type Session<'a> = Client<'a, Cursor<Vec<u8>>, Vec<u8>>;

impl Fixture {
    fn new() -> Result<Self> {
        let base = std::env::var_os("WATT_TEST_SCRATCH")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .canonicalize()?
            .join(format!(
                "watt-client-{}-{}",
                std::process::id(),
                SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
            ));
        fs::DirBuilder::new().mode(0o700).create(&base)?;
        let scratch = Scratch(base.clone());
        for sub in ["input", "work", "output"] {
            fs::DirBuilder::new().mode(0o700).create(base.join(sub))?;
        }
        fs::write(
            base.join("input").join(ENTRY),
            r#"(module (import-source "a.watt" "f" (func $f)))"#,
        )?;
        fs::write(base.join("input/a.watt"), r#"(module (func (export "f")))"#)?;
        // Only the handshake uses the actual worker. No subprocess, network
        // or clock-dependent job scheduling is needed to test wire faults.
        fs::write(base.join("watt"), b"fixture compiler")?;
        let limits = Limits {
            files: 2,
            input_bytes: 4096,
            output_bytes: 8192,
            time: Duration::from_secs(30),
            jobs: 3,
        };
        let project = Project::with_compiler(
            "tiles".into(),
            base.join("input"),
            base.join("work"),
            base.join("output"),
            limits,
            base.join("watt"),
        )?;
        let compiler = project.pin.clone();
        let toolchain = format!("{:x}", Sha256::digest(b"fixture toolchain"));
        let snapshot = project.capture(Path::new(ENTRY))?.digest;
        let permit = serde_json::to_vec(&json!({
            "protocol":1,"project":project.id,"entry":ENTRY,"snapshot":snapshot,
            "compiler":compiler,"toolchain":toolchain,"build":true,"test":false,
            "max_files":2,"max_input":4096,"max_output":8192,"max_ms":30000,"jobs":3
        }))?;
        let pin = format!("{:x}", Sha256::digest(&permit));
        fs::write(base.join("permit.json"), permit)?;
        let mut hello = Vec::new();
        wire::serve(&base, &b""[..], &mut hello)?;
        let identity = json!({
            "version":1,"project":project.id,"job":JOB,"generation":1,"recipe":"Build",
            "entry":ENTRY,"snapshot":snapshot,"compiler_sha256":compiler,
            "os":std::env::consts::OS,"arch":std::env::consts::ARCH,
            "limits":limits,"host_limits":project.host_limits
        });
        Ok(Self {
            _scratch: scratch,
            project,
            pin,
            compiler,
            toolchain,
            hello,
            identity,
        })
    }

    fn pins(&self) -> WorkerPins<'_> {
        WorkerPins {
            permit_sha256: &self.pin,
            compiler_sha256: &self.compiler,
            toolchain_sha256: &self.toolchain,
            os: std::env::consts::OS,
            arch: std::env::consts::ARCH,
            build: true,
            test: false,
        }
    }

    fn submit(&mut self, recipe: Recipe) -> Result<RemoteSubmission> {
        self.project.prepare_remote(recipe, Path::new(ENTRY))
    }

    fn input(&self, replies: &[Value]) -> Vec<u8> {
        let mut bytes = self.hello.clone();
        for (i, response) in replies.iter().enumerate() {
            writeln!(
                &mut bytes,
                "{}",
                json!({"protocol":1,"sequence":i+1,"permit":self.pin,"response":response})
            )
            .unwrap();
        }
        bytes
    }

    fn session(&self, replies: &[Value]) -> Result<Session<'_>> {
        Client::connect(
            Cursor::new(self.input(replies)),
            vec![],
            &self.project,
            Path::new(ENTRY),
            self.pins(),
        )
    }

    fn replies(&self) -> [Value; 4] {
        let artifact = json!({"name":MODULE,"length":WASM.len(),"media_type":"application/wasm","sha256":format!("{:x}",Sha256::digest(WASM))});
        let stdout = json!({"name":"stdout","length":1,"media_type":"application/octet-stream","sha256":format!("{:x}",Sha256::digest(b"x"))});
        [
            ok(self.identity.clone()),
            ok(
                json!({"identity":self.identity,"status":"Succeeded","exit_code":0,"elapsed":Duration::ZERO,"error":null}),
            ),
            ok(json!({"job":JOB,"artifacts":[stdout,artifact]})),
            ok(json!({"job":JOB,"artifact":artifact,"bytes":WASM})),
        ]
    }
}

fn ok(data: Value) -> Value {
    json!({"ok":true,"data":data})
}

#[test]
fn metadata_and_transfer_share_reply_binding_and_sequence_rules() -> Result<()> {
    let fixture = Fixture::new()?;
    for (request, length, data) in [
        (
            json!({"op":"status","job":JOB}),
            0,
            json!({"job":JOB,"status":"Running"}),
        ),
        (
            json!({"op":"get","job":JOB,"artifact":MODULE}),
            WASM.len() as u64,
            fixture.replies()[3]["data"].clone(),
        ),
    ] {
        let replies = [
            ok(data.clone()),
            json!({"ok":false,"error":"denied"}),
            json!({"ok":false,"data":data}),
        ];
        let mut client = fixture.session(&replies)?;
        let mut seen = 0;
        for (index, error) in [
            None,
            Some(r#"worker rejected request: "denied""#),
            Some("invalid worker reply"),
        ]
        .into_iter()
        .enumerate()
        {
            let result = client.exchange(request.clone(), length, |_, value: Value| {
                seen += 1;
                assert_eq!(value["job"], JOB);
                Ok(value)
            });
            match error {
                Some(message) => assert_eq!(result.unwrap_err().to_string(), message),
                None => assert_eq!(result?, data),
            }
            assert_eq!(client.next, [Some(2), Some(3), None][index]);
        }
        assert_eq!(seen, 1);
    }
    Ok(())
}

#[test]
fn request_framing_distinguishes_short_json_from_missing_newline() -> Result<()> {
    let permit = "a".repeat(64);
    let request = json!({"op":"list","job":JOB});
    let mut frame = Vec::new();
    write_request(&mut frame, &permit, 1, request.clone())?;
    let mut expected = serde_json::to_vec(&json!({
        "protocol":1,"permit":permit,"sequence":1,"request":request
    }))?;
    expected.push(b'\n');
    assert_eq!(frame, expected);
    for length in [frame.len() - 2, frame.len() - 1] {
        let mut buf = vec![0; length];
        let error =
            write_request(&mut buf.as_mut_slice(), &permit, 1, request.clone()).unwrap_err();
        if length == frame.len() - 1 {
            assert_eq!(
                error.downcast_ref::<std::io::Error>().unwrap().kind(),
                std::io::ErrorKind::WriteZero
            );
        } else {
            assert_eq!(
                error
                    .downcast_ref::<serde_json::Error>()
                    .unwrap()
                    .io_error_kind(),
                Some(std::io::ErrorKind::WriteZero)
            );
        }
        assert_eq!(buf, &frame[..length]);
    }
    Ok(())
}

#[test]
fn one_connection_and_one_exact_submission_authorize_the_explicit_pull() -> Result<()> {
    let mut f = Fixture::new()?;
    let mut submission = f.submit(Recipe::Build)?;
    let mut other = f.submit(Recipe::Build)?;
    let mut denied = f.submit(Recipe::Test)?;
    let items = f.replies();
    let mut client = f.session(&items)?;
    assert!(client.status(JOB).is_err());
    assert!(client.submit(&mut denied).is_err());
    assert!(client.output.is_empty());
    assert_eq!(client.submit(&mut submission)?.job, JOB);
    assert!(client.submit(&mut submission).is_err());
    assert!(client.list(JOB).is_err());
    assert_eq!(client.result(JOB)?.status, Status::Succeeded);
    assert!(client.get(JOB, MODULE).is_err());
    assert_eq!(client.list(JOB)?.len(), 2);
    // The verified terminal receipt and manifest are immutable. Re-reading
    // either must leave the following artifact response unconsumed.
    let after_list = (client.input.position(), client.output.len(), client.next);
    assert_eq!(client.result(JOB)?.status, Status::Succeeded);
    assert_eq!(client.list(JOB)?.len(), 2);
    assert_eq!(
        (client.input.position(), client.output.len(), client.next),
        after_list
    );
    assert!(client.get(JOB, "../module.wasm").is_err());
    let returned = client.get(JOB, MODULE)?;
    assert_eq!(returned.bytes(), WASM);
    let requests = client
        .output
        .split(|b| *b == b'\n')
        .filter(|l| !l.is_empty())
        .map(serde_json::from_slice::<Value>)
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let expected = [
        json!({"op":"submit","recipe":"Build"}),
        json!({"op":"result","job":JOB}),
        json!({"op":"list","job":JOB}),
        json!({"op":"get","job":JOB,"artifact":MODULE}),
    ];
    assert_eq!(requests.len(), expected.len());
    for (i, request) in expected.iter().enumerate() {
        assert_eq!(
            requests[i],
            json!({"protocol":1,"permit":f.pin,"sequence":i+1,"request":request})
        );
    }
    drop(client);
    // A second authenticated session can assign the very same textual ID.
    assert_eq!(f.session(&items[..1])?.submit(&mut other)?.job, JOB);
    let p = &mut f.project;
    for (ticket, name) in [
        (&other, MODULE),
        (&submission, "stderr"),
        (&submission, "stdout"),
    ] {
        assert!(p.pull_remote(ticket, name, &returned, "bad.wasm").is_err());
    }
    assert_eq!(fs::read_dir(&p.output)?.count(), 0);
    p.pull_remote(&submission, MODULE, &returned, "saved.wasm")?;
    assert_eq!(fs::read(p.output.join("saved.wasm"))?, WASM);
    Ok(())
}

#[test]
fn worker_boundaries_reject_changed_pins_jobs_receipts_and_unlisted_bytes() -> Result<()> {
    let mut f = Fixture::new()?;
    for path in [
        "/protocol",
        "/permit",
        "/project",
        "/compiler",
        "/toolchain",
        "/arch",
        "/os",
        "/recipes/test",
        "/snapshot",
        "/members/0/sha256",
        "/limits/jobs",
        "/host_limits",
    ] {
        let mut hello: Value = serde_json::from_slice(&f.hello)?;
        *hello.pointer_mut(path).unwrap() = Value::Null;
        let text = format!("{hello}\n");
        assert!(
            Client::connect(
                text.as_bytes(),
                vec![],
                &f.project,
                Path::new(ENTRY),
                f.pins()
            )
            .is_err(),
            "{path}"
        );
    }
    for (n, path, value) in [
        (0, "/job", json!("../other")),
        (0, "/generation", json!(2)),
        (0, "/recipe", json!("Test")),
        (1, "/identity/host_limits", json!({"WATT_TEST_CASES":0})),
        (1, "/identity/job", json!("111-222-1")),
        (1, "/exit_code", json!(2)),
        (1, "/status", json!("Running")),
        (2, "/job", json!("111-222-1")),
        (2, "/artifacts/1/name", json!("../x")),
        (2, "/artifacts/0/length", json!(8192)),
        (3, "/artifact/length", json!(9)),
        (3, "/bytes/4", json!(0)),
        // Reject out-of-range bytes during transfer decoding, independently
        // of a valid byte with the wrong digest.
        (3, "/bytes/4", json!(256)),
        (3, "/job", json!("111-222-1")),
    ] {
        let mut replies = f.replies();
        *replies[n]["data"].pointer_mut(path).unwrap() = value;
        let mut submission = f.submit(Recipe::Build)?;
        let mut client = f.session(&replies)?;
        let result = (|| -> Result<()> {
            client.submit(&mut submission)?;
            client.result(JOB)?;
            client.list(JOB)?;
            client.get(JOB, MODULE)?;
            Ok(())
        })();
        assert!(result.is_err(), "{path}");
        assert_eq!(
            client.output.iter().filter(|&&b| b == b'\n').count(),
            n + 1,
            "{path}"
        );
        assert!(client.next.is_none());
    }
    Ok(())
}

#[test]
fn denial_is_recoverable_but_disconnect_bad_binding_and_oversize_end_the_session() -> Result<()> {
    let mut f = Fixture::new()?;
    let mut submission = f.submit(Recipe::Build)?;
    let mut client = f.session(&[
        ok(f.identity.clone()),
        json!({"ok":false,"error":"job still running"}),
        ok(json!({"job":JOB,"status":"Running"})),
        ok(json!({"job":JOB,"status":"Cancelled"})),
        ok(json!({
            "identity":f.identity,"status":"Cancelled","exit_code":null,
            "elapsed":Duration::ZERO,"error":null
        })),
        ok(json!({"job":JOB,"artifacts":[]})),
    ])?;
    client.submit(&mut submission)?;
    assert!(client.result(JOB).is_err());
    assert_eq!(client.status(JOB)?, Status::Running);
    assert_eq!(client.cancel(JOB)?, Status::Cancelled);
    assert_eq!(client.result(JOB)?.status, Status::Cancelled);
    assert!(client.list(JOB)?.is_empty());
    drop(client);

    // A worker-side error is a terminal result, distinct from refusal
    // of an operation and from a completed command's nonzero exit.
    for (exit, error) in [(Some(2), None), (None, Some("timed out"))] {
        let mut submission = f.submit(Recipe::Build)?;
        let mut client = f.session(&[
            ok(f.identity.clone()),
            ok(json!({
                "identity":f.identity, "status":"Failed", "exit_code":exit,
                "elapsed":Duration::ZERO, "error":error
            })),
            ok(json!({"job":JOB,"artifacts":[]})),
        ])?;
        client.submit(&mut submission)?;
        let receipt = client.result(JOB)?;
        assert_eq!(receipt.status, Status::Failed);
        assert_eq!(receipt.exit_code, exit);
        assert_eq!(receipt.error.as_deref(), error);
        assert!(client.list(JOB)?.is_empty());
    }
    // A contradictory response is not a recoverable denial.
    for inconsistent in [
        json!({"ok":true,"error":"failed"}),
        json!({"ok":false,"data":f.identity}),
    ] {
        let mut submission = f.submit(Recipe::Build)?;
        let mut client = f.session(&[inconsistent])?;
        assert_eq!(
            client.submit(&mut submission).unwrap_err().to_string(),
            "invalid worker reply"
        );
        assert!(!submission.is_bound());
        assert!(client.next.is_none());
    }
    for bad in [
        vec![],
        b"{}".to_vec(),
        vec![b' '; 70000],
        format!(
            "{}\n",
            json!({"protocol":1,"permit":f.pin,"sequence":2,"response":ok(f.identity.clone())})
        )
        .into_bytes(),
    ] {
        let mut submission = f.submit(Recipe::Build)?;
        let mut client = f.session(&[])?;
        client.input.get_mut().extend(bad);
        assert!(client.submit(&mut submission).is_err());
        assert!(!submission.is_bound());
        assert!(client.next.is_none());
        assert!(client.input.position() <= f.hello.len() as u64 + 65537);
    }
    Ok(())
}

#[test]
fn v1_frames_require_named_unique_fields_before_dispatch() -> Result<()> {
    let f = Fixture::new()?;
    // A valid but ungranted request gets an ordinary denial. No child is
    // needed to distinguish dispatch from a malformed frame ending the stream.
    let submit = r#"{"recipe":"Test","op":"submit"}"#;
    let frame = format!(
        r#"{{"sequence":1,"request":{submit},"permit":"{}","protocol":1}}"#,
        f.pin
    );
    let mut reply = Vec::new();
    wire::serve(&f._scratch.0, format!(" {frame} \n").as_bytes(), &mut reply)?;
    assert_eq!(
        reply,
        f.input(&[json!({"ok":false,"error":"recipe not authorized"})])
    );

    // The greeting fits exactly. A write failure on the first reply
    // must terminate the session without trying the second operation.
    let mut buffer = vec![0; f.hello.len()];
    let err = wire::serve(
        &f._scratch.0,
        format!("{frame}\n{frame}\n").as_bytes(),
        buffer.as_mut_slice(),
    )
    .unwrap_err();
    assert!(err.is::<serde_json::Error>() || err.is::<std::io::Error>());
    assert_eq!(buffer, f.hello);
    // Keep the duplicate keys in the raw text. Even a valid following
    // request must not run after any of these invalid envelopes.
    for bad in [
        format!(r#"[1,"{}",1,{submit}]"#, f.pin),
        frame.replace(submit, r#"["submit",{"recipe":"Test"}]"#),
        frame.replace(r#""sequence":1"#, r#""sequence":1,"sequence":1"#),
        frame.replace(r#""sequence":1"#, r#""sequence":1,"extra":0"#),
        frame.replace(submit, r#"{"op":"submit","recipe":"Test","extra":0}"#),
        frame.replace(submit, r#"{"op":"submit","op":"submit","recipe":"Test"}"#),
        frame.replace(submit, r#"{"op":"submit","recipe":"Test","recipe":"Test"}"#),
        format!("{frame} {{}}"),
    ] {
        let mut reply = Vec::new();
        let input = format!("{bad}\n{frame}\n");
        let error = wire::serve(&f._scratch.0, input.as_bytes(), &mut reply).unwrap_err();
        assert_eq!(error.to_string(), "invalid worker request", "{bad}");
        assert_eq!(reply, f.hello, "{bad}");
    }
    assert_eq!(fs::read_dir(&f.project.storage)?.count(), 0);
    fs::remove_dir(&f.project.output)?;
    let mut reply = Vec::new();
    assert!(wire::serve(&f._scratch.0, &b""[..], &mut reply).is_err());
    assert!(reply.is_empty());
    Ok(())
}

#[test]
fn loopback_worker_builds_the_saved_closure_and_pull_rechecks_the_dependency() -> Result<()> {
    loopback_build(Loopback::Legacy)
}

#[test]
fn reserved_worker_retries_the_authorized_snapshot_and_retires_its_lease() -> Result<()> {
    loopback_build(Loopback::Reserved)
}

#[test]
fn reserved_worker_confirms_cancellation_of_an_active_ticket() -> Result<()> {
    loopback_build(Loopback::Cancel)
}

#[test]
fn reserved_worker_reaps_an_active_ticket_on_eof() -> Result<()> {
    loopback_build(Loopback::Eof)
}

#[test]
fn reserved_worker_redacts_private_output_failure_after_reaping() -> Result<()> {
    loopback_build(Loopback::OutputLimit)
}

#[test]
fn reserved_worker_reports_ledger_failure_even_after_successful_retry() -> Result<()> {
    loopback_build(Loopback::LedgerFault)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Loopback {
    Legacy,
    Reserved,
    OutputLimit,
    LedgerFault,
    Cancel,
    Eof,
}

// Register before the action. The child opens the FIFO and the supervisor
// removes its private job directory only after reaping and releasing the lease.
fn worker_event(
    path: &Path,
    expected: rustix::fs::inotify::WatchFlags,
) -> Result<impl FnOnce() -> Result<()>> {
    use rustix::fs::inotify;
    use std::sync::mpsc::{channel, RecvTimeoutError};

    let monitor = inotify::init(inotify::CreateFlags::CLOEXEC)?;
    let id = inotify::add_watch(&monitor, path, expected)?;
    Ok(move || {
        std::thread::scope(|scope| {
            let (done, stop) = channel::<()>();
            let fd = &monitor;
            scope.spawn(move || {
                // Removing a live watch sends IGNORED and wakes a stuck reader.
                if let Err(RecvTimeoutError::Timeout) = stop.recv_timeout(Duration::from_secs(10)) {
                    let _ = inotify::remove_watch(fd, id);
                }
            });
            let mut buf = [std::mem::MaybeUninit::uninit(); 512];
            let mut reader = inotify::Reader::new(&monitor, &mut buf);
            let event = reader.next()?;
            drop(done);
            ensure!(
                event.wd() == id && event.events().bits() & expected.bits() != 0,
                "missing worker event {expected:?}: {event:?}"
            );
            Ok(())
        })
    })
}

fn reserved_loopback(
    base: &Path,
    mut input: impl BufRead,
    mut output: impl Write,
    busy: &std::sync::atomic::AtomicBool,
) -> Result<()> {
    use crate::build_jobs::{
        admission::{Available, Budget, Pool},
        reserved::Policy,
    };
    use rustix::thread::{sched_getaffinity, CpuSet};

    let mask = sched_getaffinity(None)?;
    let cpu = (0..CpuSet::MAX_CPU)
        .find(|&n| mask.is_set(n))
        .context("no CPU")? as u32;
    let budget = Budget {
        cpus: [cpu].into(),
        memory: 1 << 30,
        disk: 1 << 29,
        tasks: 16,
        jobs: 1,
    };
    let pool = Pool::initialize_new(&base.join("ledger"), budget.clone())?;
    let profiles = base.join("profiles");
    fs::DirBuilder::new().mode(0o700).create(&profiles)?;
    let policy = Policy::new(
        pool,
        budget.cpus.clone(),
        budget.memory,
        budget.disk,
        profiles,
    )?
    .tasks(budget.tasks)
    .enforce()?;
    // Use the same transport adapter for refused and admitted sessions.
    let serve = |reader: &mut dyn BufRead,
                 writer: &mut dyn Write,
                 observe: &mut dyn FnMut() -> Result<Available>| {
        wire::serve_reserved(base, reader, writer, &policy, observe)
    };
    // Preflight must reject a missing output root before greeting or
    // sampling the host. Restore the original directory before real use.
    let output_root = base.join("output");
    let held = base.join("held-output");
    fs::rename(&output_root, &held)?;
    let mut greeting = Vec::new();
    let result = serve(&mut &b""[..], &mut greeting, &mut || {
        panic!("invalid project must not request admission")
    });
    fs::rename(held, output_root)?;
    assert!(result.is_err());
    assert!(greeting.is_empty());
    serve(&mut input, &mut output, &mut || {
        Ok(Available {
            cpus: if busy.load(std::sync::atomic::Ordering::SeqCst) {
                Default::default()
            } else {
                budget.cpus.clone()
            },
            memory: budget.memory,
            disk: budget.disk,
            tasks: budget.tasks,
        })
    })
}

fn loopback_build(case: Loopback) -> Result<()> {
    use rustix::fs::inotify::WatchFlags;
    use std::io::BufReader;
    use std::os::unix::{
        fs::{symlink, PermissionsExt},
        net::UnixStream,
    };
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Instant;

    let reserved = case != Loopback::Legacy;
    let blocked = matches!(
        case,
        Loopback::Cancel | Loopback::Eof | Loopback::LedgerFault
    );
    let parent = if reserved {
        // The admission ledger needs the same trusted private HOME as the broker.
        std::path::PathBuf::from(std::env::var_os("HOME").context("private HOME")?)
    } else {
        std::env::var_os("WATT_TEST_SCRATCH")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
    };
    let base = parent.canonicalize()?.join(format!(
        "watt-loopback-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    fs::DirBuilder::new().mode(0o700).create(&base)?;
    let _scratch = Scratch(base.clone());
    for path in ["app", "jobs", "exports", "input", "work", "output"] {
        fs::DirBuilder::new().mode(0o700).create(base.join(path))?;
    }
    // Separate saved workspace and worker files. Only the operator provisions
    // the two authorized inputs and the same CLI used by the local job tests.
    // A real C0 build crosses the broker's chunk boundary. Check the
    // complete payload and its distinctive tail after V1 reassembly.
    let payload = if case == Loopback::Reserved {
        format!("{}:second-chunk", "p".repeat(64 * 1024))
    } else {
        String::new()
    };
    let extra = payload.len() as u64;
    let section = if payload.is_empty() {
        String::new()
    } else {
        format!(r#" (@custom "payload" (after last) "{payload}")"#)
    };
    for dir in [base.join("app"), base.join("input")] {
        fs::write(
            dir.join(ENTRY),
            format!(
                r#"(module{section}
          (import-source "a.watt" "f" (func $f (result i32)))
          (func (export "main") (result i32) call $f))"#
            ),
        )?;
        fs::write(
            dir.join("a.watt"),
            r#"(module (func (export "f") (result i32) i32.const 42))"#,
        )?;
    }
    let cli = if blocked {
        // Only blocked tests use a sealed stand-in. The single child
        // opens both ends of a private Linux FIFO and cannot finish on its own.
        ensure!(
            std::process::Command::new("mkfifo")
                .arg(base.join("gate"))
                .status()?
                .success(),
            "create worker barrier"
        );
        let fixture = base.join("watt");
        fs::write(
            &fixture,
            r#"#!/bin/sh
set -eu
[ "$*" = "build ./main.watt --root . --no-cache -o ../result.wasm" ]
exec 3<>../../../gate
IFS= read -r line <&3
exit 1
"#,
        )?;
        fixture
    } else {
        std::env::current_exe()?
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("watt")
    };
    if reserved {
        if !blocked {
            fs::copy(&cli, base.join("watt"))?;
        }
        fs::set_permissions(base.join("watt"), fs::Permissions::from_mode(0o500))?;
    } else {
        symlink(&cli, base.join("watt"))?;
    }
    let limits = Limits {
        files: 2,
        input_bytes: 4096 + extra,
        output_bytes: if case == Loopback::OutputLimit {
            1
        } else {
            8192 + extra
        },
        time: Duration::from_secs(30),
        jobs: 1,
    };
    let mut project = Project::with_compiler(
        "tiles".into(),
        base.join("app"),
        base.join("jobs"),
        base.join("exports"),
        limits,
        cli,
    )?;
    let entry = Path::new(ENTRY);
    let mut submission = project.prepare_remote(Recipe::Build, entry)?;
    let os = std::env::consts::OS;
    let arch = std::env::consts::ARCH;
    let toolchain = format!(
        "{:x}",
        Sha256::digest(format!("watt-loopback-v1/{os}/{arch}/{}", project.pin))
    );
    let permit = serde_json::to_vec(&json!({
        "protocol":1, "project":project.id, "entry":ENTRY, "snapshot":submission.snapshot(),
        "compiler":project.pin, "toolchain":toolchain, "build":true, "test":false,
        "max_files":limits.files, "max_input":limits.input_bytes, "max_output":limits.output_bytes,
        "max_ms":limits.time.as_millis(), "jobs":limits.jobs
    }))?;
    let digest = format!("{:x}", Sha256::digest(&permit));
    fs::write(base.join("permit.json"), permit)?;
    if reserved {
        fs::set_permissions(base.join("permit.json"), fs::Permissions::from_mode(0o600))?;
    }
    let pins = WorkerPins {
        permit_sha256: &digest,
        compiler_sha256: &project.pin,
        toolchain_sha256: &toolchain,
        os,
        arch,
        build: true,
        test: false,
    };
    let (host, peer) = UnixStream::pair()?;
    let timeout = limits.time + Duration::from_secs(5);
    for stream in [&host, &peer] {
        stream.set_read_timeout(Some(timeout))?;
        stream.set_write_timeout(Some(timeout))?;
    }
    let worker = &base;
    let busy = &AtomicBool::new(false);
    let returned = std::thread::scope(|scope| -> Result<_> {
        let handle = scope.spawn(move || {
            let input = BufReader::new(&peer);
            if reserved {
                reserved_loopback(worker, input, &peer, busy)
            } else {
                wire::serve(worker, input, &peer)
            }
        });
        let mut client = Client::connect(
            BufReader::new(host.try_clone()?),
            host,
            &project,
            entry,
            pins,
        )?;
        if case == Loopback::Reserved {
            // Bypass only the client's local recipe check to exercise the
            // worker's own permission check. A denial consumes no job slot.
            let denied = client
                .exchange(json!({"op":"submit","recipe":"Test"}), 0, |_, _: Value| {
                    Ok(())
                })
                .unwrap_err();
            assert_eq!(
                denied.to_string(),
                r#"worker rejected request: "worker request declined""#
            );
        }
        if blocked {
            let started = worker_event(&worker.join("gate"), WatchFlags::OPEN)?;
            let identity = client.submit(&mut submission)?;
            let job = &identity.job;
            started()?;
            assert_eq!(client.status(job)?, Status::Running);
            let path = worker.join("ledger/ledger");
            let active = fs::read_to_string(&path)?;
            let (header, row) = active.split_once('\n').unwrap();
            assert!(header.ends_with("\t2"));
            assert!(row.starts_with("1\t1\t") && row.lines().count() == 1);
            let scratch = worker.join("work").join(job);
            let retired = worker_event(&scratch, WatchFlags::DELETE_SELF)?;
            if matches!(case, Loopback::Cancel | Loopback::LedgerFault) {
                // Hold the real ledger gate across reap. Two separate opens
                // prove that maintenance retried the busy release, without a
                // sleep or an intervening status request to drive cleanup.
                let path_gate = worker.join("ledger/gate");
                let gate = fs::File::open(&path_gate)?;
                gate.try_lock()?;
                let attempted = worker_event(&path_gate, WatchFlags::OPEN)?;
                let err = client.cancel(job).unwrap_err();
                assert_eq!(
                    err.to_string(),
                    r#"worker rejected request: "worker cancellation unconfirmed; check status""#
                );
                attempted()?;
                worker_event(&path_gate, WatchFlags::OPEN)?()?;
                assert_eq!(fs::read_to_string(&path)?, active);
                assert!(scratch.is_dir());
                if case == Loopback::LedgerFault {
                    // A control file with lost write permissions is a real
                    // admission failure. Leave the gate itself pinned. Two
                    // new opens after unlocking prove at least one full
                    // maintenance turn saw the bad ledger before repair.
                    fs::set_permissions(&path, fs::Permissions::from_mode(0o400))?;
                    drop(gate);
                    worker_event(&path_gate, WatchFlags::OPEN)?()?;
                    worker_event(&path_gate, WatchFlags::OPEN)?()?;
                    assert_eq!(fs::read_to_string(&path)?, active);
                    assert!(scratch.is_dir());
                    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
                } else {
                    drop(gate);
                }
                retired()?;
                assert_eq!(client.status(job)?, Status::Cancelled);
                let receipt = client.result(job)?;
                assert_eq!(receipt.status, Status::Cancelled);
                assert_eq!(receipt.identity.job, *job);
                assert!(client.list(job)?.is_empty());
                drop(client);
            } else {
                drop(client);
                retired()?;
            }
            let closed = handle.join().unwrap();
            if case == Loopback::LedgerFault {
                let error = closed.unwrap_err();
                assert_eq!(error.to_string(), "reserved worker maintenance failed");
                assert!(format!("{error:#}").contains("invalid admission control file"));
            } else {
                closed?;
            }
            assert_eq!(fs::read_to_string(path)?, format!("{header}\n"));
            assert!(worker.join("profiles").join(job).is_dir());
            return Ok(None);
        }
        if reserved {
            let ledger = worker.join("ledger/ledger");
            let before = fs::read(&ledger)?;
            let dependency = worker.join("input/a.watt");
            let original = fs::read_to_string(&dependency)?;
            // Change only the worker copy after the hello. Keep CPU available
            // so that resource pressure cannot mask a stale snapshot.
            fs::write(&dependency, original.replace("42", "43"))?;
            for exhausted in [false, true] {
                if exhausted {
                    fs::write(&dependency, &original)?;
                    busy.store(true, Ordering::SeqCst);
                }
                let err = client.submit(&mut submission).unwrap_err();
                assert_eq!(
                    err.to_string(),
                    r#"worker rejected request: "worker request declined""#
                );
                assert!(!submission.is_bound());
                if exhausted {
                    // This denial must have acquired and retired its own
                    // ticket, unlike the stale snapshot refusal.
                    let header = fs::read_to_string(&ledger)?;
                    let (prior, next) = std::str::from_utf8(&before)?
                        .trim_end()
                        .rsplit_once('\t')
                        .unwrap();
                    assert_eq!(header, format!("{prior}\t{}\n", next.parse::<u64>()? + 1));
                } else {
                    assert_eq!(fs::read(&ledger)?, before);
                }
                assert_eq!(fs::read_to_string(&ledger)?.lines().count(), 1);
                for name in ["work", "profiles", "output", "exports"] {
                    assert_eq!(fs::read_dir(worker.join(name))?.count(), 0, "{name}");
                }
            }
            busy.store(false, Ordering::SeqCst);
        }
        let identity = client.submit(&mut submission)?;
        assert_eq!(identity.snapshot, submission.snapshot());
        let job = identity.job;
        let deadline = Instant::now() + timeout;
        if reserved {
            // No status, cancel, submit, or EOF wakes the service. Only
            // trusted idle maintenance can release the active lease.
            let ledger = worker.join("ledger/ledger");
            while fs::read_to_string(&ledger)?.lines().count() > 1 {
                ensure!(
                    Instant::now() < deadline,
                    "idle worker failed to release lease"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        while client.status(&job)? == Status::Running {
            ensure!(Instant::now() < deadline, "loopback worker did not finish");
            std::thread::sleep(Duration::from_millis(10));
        }
        let receipt = client.result(&job)?;
        assert_eq!(receipt.identity.job, job);
        if case == Loopback::OutputLimit {
            // The real CLI emits a diagnostic and module exceeding the
            // one-byte allowance. No internal diagnostic crosses the wire.
            assert_eq!(receipt.status, Status::Failed);
            assert!(receipt.exit_code.is_none());
            assert_eq!(receipt.error.as_deref(), Some("build worker failure"));
            assert!(client.list(&job)?.is_empty());
            assert!(client.get(&job, MODULE).is_err());
            drop(client);
            handle.join().unwrap()?;
            assert_eq!(
                fs::read_to_string(worker.join("ledger/ledger"))?
                    .lines()
                    .count(),
                1
            );
            return Ok(None);
        }
        assert_eq!(receipt.status, Status::Succeeded, "{receipt:?}");
        assert_eq!(receipt.exit_code, Some(0));
        let item = client
            .list(&job)?
            .iter()
            .find(|i| i.name == MODULE)
            .context("missing module")?
            .clone();
        let returned = client.get(&job, MODULE)?;
        assert_eq!(returned.info(), &item);
        assert_eq!(item.length, returned.bytes().len() as u64);
        if reserved {
            assert!(item.length > 64 * 1024);
            assert!(returned.bytes().ends_with(payload.as_bytes()));
        }
        assert_eq!(
            item.sha256,
            format!("{:x}", Sha256::digest(returned.bytes()))
        );
        wasmparser::Validator::new().validate_all(returned.bytes())?;
        assert_eq!(client.cancel(&job)?, Status::Succeeded);
        drop(client);
        handle.join().unwrap()?;
        Ok(Some(returned))
    })?;
    for dir in ["jobs", "exports", "work", "output"] {
        assert_eq!(fs::read_dir(base.join(dir))?.count(), 0, "{dir}");
    }
    if case == Loopback::OutputLimit {
        assert!(returned.is_none());
        return Ok(());
    }
    let Some(returned) = returned else {
        assert!(blocked);
        return Ok(());
    };
    if reserved {
        assert_eq!(
            fs::read_to_string(base.join("ledger/ledger"))?
                .lines()
                .count(),
            1
        );
        assert!(base
            .join("profiles")
            .join(&returned.receipt().identity.job)
            .is_dir());
        let kept = project.output.join("saved.wasm");
        fs::write(&kept, b"prior")?;
        assert!(project
            .pull_remote(&submission, MODULE, &returned, "saved.wasm")
            .is_err());
        assert_eq!(fs::read(&kept)?, b"prior");
        fs::remove_file(kept)?;
    }
    project.pull_remote(&submission, MODULE, &returned, "saved.wasm")?;
    if reserved {
        assert_eq!(
            crate::host::run(&fs::read(project.output.join("saved.wasm"))?, "main")?,
            42
        );
    }
    fs::write(
        project.root.join("a.watt"),
        r#"(module (func (export "f") (result i32) i32.const 43))"#,
    )?;
    let err = project
        .pull_remote(&submission, MODULE, &returned, "stale.wasm")
        .unwrap_err();
    assert_eq!(err.to_string(), "project changed since submission");
    assert_eq!(fs::read_dir(&project.output)?.count(), 1);
    assert_eq!(
        fs::read(project.output.join("saved.wasm"))?,
        returned.bytes()
    );
    Ok(())
}
