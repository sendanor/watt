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
fn loopback_worker_builds_the_saved_closure_and_pull_rechecks_the_dependency() -> Result<()> {
    use std::io::BufReader;
    use std::os::unix::{fs::symlink, net::UnixStream};
    use std::time::Instant;

    let base = std::env::var_os("WATT_TEST_SCRATCH")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .canonicalize()?
        .join(format!(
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
    for dir in [base.join("app"), base.join("input")] {
        fs::write(
            dir.join(ENTRY),
            r#"(module
          (import-source "a.watt" "f" (func $f (result i32)))
          (func (export "main") (result i32) call $f))"#,
        )?;
        fs::write(
            dir.join("a.watt"),
            r#"(module (func (export "f") (result i32) i32.const 42))"#,
        )?;
    }
    let cli = std::env::current_exe()?
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("watt");
    symlink(&cli, base.join("watt"))?;
    let limits = Limits {
        files: 2,
        input_bytes: 4096,
        output_bytes: 8192,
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
    let returned = std::thread::scope(|scope| -> Result<_> {
        let handle = scope.spawn(move || wire::serve(worker, BufReader::new(&peer), &peer));
        let mut client = Client::connect(
            BufReader::new(host.try_clone()?),
            host,
            &project,
            entry,
            pins,
        )?;
        let job = client.submit(&mut submission)?.job;
        let deadline = Instant::now() + timeout;
        while client.status(&job)? == Status::Running {
            ensure!(Instant::now() < deadline, "loopback worker did not finish");
            std::thread::sleep(Duration::from_millis(10));
        }
        let receipt = client.result(&job)?;
        assert_eq!(receipt.identity.job, job);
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
        assert_eq!(
            item.sha256,
            format!("{:x}", Sha256::digest(returned.bytes()))
        );
        wasmparser::Validator::new().validate_all(returned.bytes())?;
        assert_eq!(client.cancel(&job)?, Status::Succeeded);
        drop(client);
        handle.join().unwrap()?;
        Ok(returned)
    })?;
    for dir in ["jobs", "exports", "work", "output"] {
        assert_eq!(fs::read_dir(base.join(dir))?.count(), 0, "{dir}");
    }
    project.pull_remote(&submission, MODULE, &returned, "saved.wasm")?;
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
