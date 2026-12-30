//! Optional WATT-064 actual-process acceptance. The ordinary suite does not
//! select this feature; no guest job or test is counted as a compile-only pass.
#![cfg(target_os = "linux")]

#[cfg(watt_coverage)]
#[path = "../common/coverage_process.rs"]
mod coverage_process;

use sha2::{Digest, Sha256};
use std::fs::{self, DirBuilder};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{symlink, DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const SOURCE: &str = include_str!("pair.wat.txt");
const PAIR: &str = env!("CARGO_BIN_EXE_watt-thread-pair");
const WATT: &str = env!("CARGO_BIN_EXE_watt");

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "watt-thread-pair-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }
    fn module(&self, name: &str, source: &str) -> (PathBuf, String) {
        let bytes = wat::parse_str(source).unwrap();
        let path = self.0.join(name);
        fs::write(&path, &bytes).unwrap();
        (path, format!("{:x}", Sha256::digest(&bytes)))
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Running(Option<Child>);
impl Drop for Running {
    fn drop(&mut self) {
        if let Some(child) = self.0.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}
impl Running {
    fn finish(mut self) -> Output {
        let deadline = Instant::now() + Duration::from_secs(8);
        let child = self.0.as_mut().unwrap();
        loop {
            if child.try_wait().unwrap().is_some() {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "native pair supervisor failed to settle"
            );
            thread::sleep(Duration::from_millis(5));
        }
        self.0.take().unwrap().wait_with_output().unwrap()
    }
}

fn command(input: &(PathBuf, String), first: &str, second: &str) -> Command {
    let mut command = Command::new(PAIR);
    command
        .env_clear()
        .env("WATT_COMMAND_TIMEOUT_MS", "2500")
        .env("WATT_MEMORY_BYTES", "65536")
        .arg("run")
        .arg(&input.0)
        .arg(&input.1)
        .arg(first)
        .arg(second)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(watt_coverage)]
    coverage_process::forward(&mut command).unwrap();
    command
}
fn run(mut command: Command) -> Output {
    #[cfg(watt_coverage)]
    coverage_process::forward(&mut command).unwrap();
    Running(Some(command.spawn().unwrap())).finish()
}
fn success(output: Output, expected: &[u8]) {
    assert!(
        output.status.success(),
        "{:?}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, expected);
}
fn failure(output: Output) {
    assert_eq!(output.status.code(), Some(2), "{:?}", output.status);
    assert!(output.stdout.is_empty(), "a failed pair published a result");
}
fn failure_reason(output: Output, reason: &str) {
    let diagnostic = String::from_utf8_lossy(&output.stderr);
    assert!(
        diagnostic.contains(reason),
        "expected {reason:?}: {diagnostic}"
    );
    assert!(
        !diagnostic.contains("deadline exceeded"),
        "timeout is not rejection: {diagnostic}"
    );
    failure(output);
}

#[test]
fn explicit_fixed_shared_pair_preserves_default_denial_and_checks_real_atomic_operations() {
    let scratch = Scratch::new();
    let input = scratch.module("pair.wasm", SOURCE);
    check_engine_grants(&scratch, &input);
    for (first, second, result) in [
        ("send", "receive32", &b"1 42\n"[..]),
        ("receive64", "send", &b"42 1\n"[..]),
        ("race", "race", &b"512 512\n"[..]),
        ("fixed", "fixed", &b"-1 -1\n"[..]),
    ] {
        success(run(command(&input, first, second)), result);
    }

    // One two-page allocation, not two allocations charged through two
    // stores. No arbitrary one-page language cap. One byte too few fails.
    let bigger = scratch.module(
        "two-pages.wasm",
        &SOURCE.replace("memory 1 1 shared", "memory 2 2 shared"),
    );
    let mut exact = command(&bigger, "send", "receive32");
    exact.env("WATT_MEMORY_BYTES", "131072");
    success(run(exact), b"1 42\n");
    let mut short = command(&bigger, "send", "receive32");
    short.env("WATT_MEMORY_BYTES", "131071");
    failure_reason(
        run(short),
        "WATT_MEMORY_BYTES below fixed shared allocation",
    );

    let mut invalid_pin = input.clone();
    invalid_pin.1 = "0".repeat(64);
    failure_reason(
        run(command(&invalid_pin, "send", "receive32")),
        "pinned module changed",
    );
    for (first, second, reason) in [
        ("misaligned", "fixed", "misaligned atomic access"),
        ("fixed", "outside", "memory out of bounds"),
        ("park", "fail", "unreachable instruction"),
        ("missing", "fixed", "expected selected entry () -> i32"),
    ] {
        failure_reason(run(command(&input, first, second)), reason);
    }
    let mut fuel = command(&input, "spin", "fixed");
    fuel.env("WATT_RUN_FUEL", "4096");
    failure_reason(run(fuel), "fuel exhausted");

    // Independent validation/binding controls. No unapproved allocation,
    // start, initializer, growing maximum or authority from another import.
    for (i, (fields, reason)) in [
        ("(import \"watt\" \"memory\" (memory 1 2 shared))", "expected fixed shared memory32"),
        ("(import \"watt\" \"memory\" (memory 1 shared))", "shared memory must have maximum size"),
        ("(import \"watt\" \"memory\" (memory 2 1 shared))", "minimum must not be greater than maximum"),
        ("(import \"watt\" \"memory\" (memory 1 1))", "expected fixed shared memory32"),
        ("(import \"other\" \"memory\" (memory 1 1 shared))", "expected exactly one watt.memory binding"),
        ("(import \"watt\" \"memory\" (memory 1 1 shared)) (memory 1)", "additional memory allocation"),
        ("(import \"watt\" \"memory\" (memory 1 1 shared)) (table 1 funcref)", "table allocation is not authorized"),
        ("(import \"watt\" \"memory\" (memory 1 1 shared)) (func $s) (start $s)", "automatic start is not authorized"),
        ("(import \"watt\" \"memory\" (memory 1 1 shared)) (data (i32.const 0) \"x\")", "shared data initializer is not authorized"),
        ("(import \"host\" \"call\" (func)) (import \"watt\" \"memory\" (memory 1 1 shared))", "only the fixed shared memory import is authorized"),
        ("(memory 1 1 shared)", "additional memory allocation"),
        ("(import \"watt\" \"memory\" (memory 1 1 shared)) (func (param i32) local.get 0 i32.atomic.load align=2 drop)", "maximum alignment"),
        ("(import \"watt\" \"memory\" (memory 1 1 shared)) (func (param i32) local.get 0 i32.atomic.load align=8 drop)", "maximum alignment"),
    ].into_iter().enumerate() {
        let source = format!("(module {fields} (func (export \"main\") (result i32) i32.const 42))");
        let bad = scratch.module(&format!("denied-{i}.wasm"), &source);
        failure_reason(run(command(&bad, "main", "main")), reason);
    }

    // TODO WATT-160: require successful compilation and retain the independent execution denial.
    let mut deny = Command::new(WATT);
    deny.env_clear()
        .arg("run")
        .arg(&input.0)
        .args(["--invoke", "send"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    failure_reason(run(deny), "threads must be enabled");
    let scalar = scratch.module(
        "scalar.wasm",
        "(module (func (export \"main\") (result i32) i32.const 42))",
    );
    let mut plain = Command::new(WATT);
    plain
        .env_clear()
        .arg("run")
        .arg(&scalar.0)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    success(run(plain), b"42\n");
    let source = scratch.0.join("atomic.wat");
    fs::write(&source, SOURCE).unwrap();
    let saved = fs::read(&scalar.0).unwrap();
    let build = |out: &Path| {
        let mut command = Command::new(WATT);
        command
            .env_clear()
            .current_dir(&scratch.0)
            .arg("build")
            .arg("--no-cache")
            .arg(&source)
            .arg("-o")
            .arg(out)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        run(command)
    };
    let product = scratch.0.join("compiled.wasm");
    success(build(&product), b"");
    let bytes = fs::read(&product).unwrap();
    wasmparser::Validator::new_with_features(
        wasmparser::WasmFeatures::WASM2 | wasmparser::WasmFeatures::THREADS,
    )
    .validate_all(&bytes)
    .unwrap();
    fs::write(
        &source,
        SOURCE.replace("memory 1 1 shared", "memory 1 shared"),
    )
    .unwrap();
    failure(build(&scalar.0));
    assert_eq!(
        fs::read(&scalar.0).unwrap(),
        saved,
        "denied build changed prior output"
    );
}

fn starttime(pid: u32) -> std::io::Result<u64> {
    let stat = fs::read_to_string(Path::new("/proc").join(pid.to_string()).join("stat"))?;
    stat.rsplit_once(')')
        .and_then(|(_, rest)| rest.split_whitespace().nth(19))
        .and_then(|value| value.parse().ok())
        .ok_or_else(|| std::io::Error::other("invalid proc starttime"))
}

fn observe_wake(child: &mut Child) -> ((u32, u64), mpsc::Receiver<String>, thread::JoinHandle<()>) {
    let stderr = child.stderr.take().unwrap();
    let (send, receive) = mpsc::channel();
    let reader = thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            if send.send(line).is_err() {
                break;
            }
        }
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut pid = None;
    loop {
        let line = receive
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap();
        if let Some(identity) = line.strip_prefix("supervised child ") {
            let (id, started) = identity.split_once(' ').unwrap();
            pid = Some((id.parse::<u32>().unwrap(), started.parse::<u64>().unwrap()));
        }
        // In the park/send fixture the sender returns only after notify
        // wakes its peer. In the busy fixture it first observes two RMWs.
        if line == "worker 1 returned" {
            let identity = pid.unwrap();
            assert_eq!(starttime(identity.0).unwrap(), identity.1);
            return (identity, receive, reader);
        }
    }
}

#[test]
fn after_actual_wake_deadline_or_cancellation_reaps_the_pair_without_publishing() {
    let scratch = Scratch::new();
    let input = scratch.module("pair.wasm", SOURCE);
    for cancel in [false, true] {
        let mut launch_command = command(&input, "park", "send");
        launch_command.arg("--trace").env(
            "WATT_COMMAND_TIMEOUT_MS",
            if cancel { "10000" } else { "2500" },
        );
        if cancel {
            launch_command.arg("--cancel-on-eof").stdin(Stdio::piped());
        }
        let mut running = Running(Some(launch_command.spawn().unwrap()));
        let child = running.0.as_mut().unwrap();
        let ((pid, started), diagnostics, reader) = observe_wake(child);
        if cancel {
            drop(child.stdin.take());
        }
        let output = running.finish();
        failure(output);
        reader.join().unwrap();
        let messages: Vec<_> = diagnostics.try_iter().collect();
        let reason = if cancel {
            "native pair cancelled"
        } else {
            "native pair deadline exceeded"
        };
        assert!(
            messages.iter().any(|line| line.contains(reason)),
            "{messages:?}"
        );
        match starttime(pid) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Ok(current) => assert_ne!(current, started, "original native child not reaped"),
            Err(error) => panic!("could not verify child identity: {error}"),
        }
        // Fresh shared page after each forced teardown; first compare-and-
        // exchange would fail if this reused the previous page.
        success(run(command(&input, "send", "receive32")), b"1 42\n");
    }
}

fn command_boundary(input: &(PathBuf, String)) {
    let help = |args: &[&str]| {
        let mut cli = Command::new(PAIR);
        cli.env_clear()
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let output = run(cli);
        assert!(output.status.success() && output.stderr.is_empty());
        output.stdout
    };
    let usage = help(&[]);
    assert!(
        usage.starts_with(b"watt-thread-pair ") && usage.ends_with(b"after complete reaping.\n")
    );
    assert_eq!(help(&["help"]), usage);
    assert_eq!(help(&["--help"]), usage);
    assert_eq!(
        help(&["--version"]),
        format!(
            "watt-thread-pair {} Wasmtime 48.0.12\n",
            env!("CARGO_PKG_VERSION")
        )
        .as_bytes()
    );
    let relative = (PathBuf::from(input.0.file_name().unwrap()), input.1.clone());
    let mut launch = command(&relative, "send", "receive32");
    launch.current_dir(input.0.parent().unwrap());
    success(run(launch), b"1 42\n");
    failure_reason(
        run(command(
            &(input.0.clone(), "A".repeat(64)),
            "send",
            "receive32",
        )),
        "expected the pinned lowercase SHA-256",
    );
    for options in [
        &["--unknown"][..],
        &["--trace", "--trace"],
        &["--cancel-on-eof", "--cancel-on-eof"],
    ] {
        let mut invalid = command(input, "send", "receive32");
        invalid.args(options);
        failure_reason(run(invalid), "unknown or repeated native pair option");
    }
}

#[test]
fn pin_rejects_nonregular_or_replaced_inode_and_hidden_ticket_wait_is_bounded() {
    let scratch = Scratch::new();
    let input = scratch.module("pair.wasm", SOURCE);
    command_boundary(&input);
    let link = scratch.0.join("link.wasm");
    symlink(&input.0, &link).unwrap();
    failure_reason(
        run(command(&(link, input.1.clone()), "send", "receive32")),
        "expected a regular Wasm binary",
    );
    let fifo = scratch.0.join("waiting.fifo");
    assert!(Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap()
        .success());
    failure_reason(
        run(command(&(fifo, input.1.clone()), "send", "receive32")),
        "expected a regular Wasm binary",
    );

    let info = fs::metadata(&input.0).unwrap();
    let replacement = scratch.0.join("replacement.wasm");
    fs::copy(&input.0, &replacement).unwrap();
    let hidden = |path: &Path, timeout: &str| {
        let mut command = Command::new(PAIR);
        command
            .env_clear()
            .env("WATT_COMMAND_TIMEOUT_MS", timeout)
            .arg("--worker")
            .arg(path)
            .arg(&input.1)
            .arg(info.len().to_string())
            .arg(info.dev().to_string())
            .arg(info.ino().to_string())
            .args(["send", "receive32", "0"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(watt_coverage)]
        coverage_process::forward(&mut command).unwrap();
        command
    };
    let mut launch = Running(Some(hidden(&replacement, "2500").spawn().unwrap()));
    launch
        .0
        .as_mut()
        .unwrap()
        .stdin
        .as_mut()
        .unwrap()
        .write_all(&[1])
        .unwrap();
    failure_reason(launch.finish(), "pinned module identity changed");
    // No supervisor sends the private launch byte, but its own watchdog
    // must terminate this hidden worker even with a still-open input pipe.
    let waiting = Running(Some(hidden(&input.0, "120").spawn().unwrap())).finish();
    assert_eq!(waiting.status.code(), Some(124));
    assert!(waiting.stdout.is_empty());

    // EOF on the private pipe before the launch byte has a distinct
    // cancellation status. The child cannot have entered either guest.
    let mut startup = hidden(&input.0, "2500");
    startup.stdin(Stdio::null());
    let cancelled = run(startup);
    assert_eq!(cancelled.status.code(), Some(125));
    assert!(cancelled.stdout.is_empty());
    assert!(cancelled.stderr.is_empty());
}

#[test]
fn fixed_pair_checks_memory_indices_zero_growth_and_busy_cancellation() {
    let scratch = Scratch::new();
    let source = include_str!("lifecycle.wat.txt");
    let input = scratch.module("lifecycle.wasm", source);
    let load = "i32.atomic.load (i32.const 0)";
    let import = r#"(import "watt" "memory" (memory 1 1 shared))"#;
    let unknown = scratch.module(
        "index.wasm",
        &source.replace(load, "i32.atomic.load 1 (i32.const 0)"),
    );
    failure_reason(run(command(&unknown, "size", "size")), "unknown memory 1");
    let duplicate = scratch.module(
        "twice.wasm",
        &source.replace(import, &format!("{import} {import}")),
    );
    failure_reason(
        run(command(&duplicate, "size", "size")),
        "expected exactly one watt.memory binding",
    );

    // A zero delta reports the current page count at the exact byte grant.
    let bigger = scratch.module("double.wasm", &source.replace("memory 1 1", "memory 2 2"));
    let mut two = command(&bigger, "size", "size");
    two.env("WATT_MEMORY_BYTES", "131072");
    success(run(two), b"2 2\n");

    let busy = || {
        let mut launch = command(&input, "busy", "observe");
        launch
            .arg("--cancel-on-eof")
            .env("WATT_COMMAND_TIMEOUT_MS", "10000");
        // Keep all three test grants finite but well above the fuel burned
        // during the two pipe handoffs. The original spin test checks fuel.
        for key in ["WATT_RUN_FUEL", "WATT_TEST_FUEL", "WATT_COMMAND_FUEL"] {
            launch.env(key, "1000000000000");
        }
        launch
    };
    // Pre-closed public input requests cancellation from process startup.
    // The test above separately pins cancellation before the launch byte.
    let mut immediate = busy();
    immediate.stdin(Stdio::null());
    failure_reason(run(immediate), "native pair cancelled");

    let mut command_line = busy();
    command_line.arg("--trace").stdin(Stdio::piped());
    let mut running = Running(Some(command_line.spawn().unwrap()));
    let child = running.0.as_mut().unwrap();
    // Here worker 1 returns only after observing two RMWs by the worker
    // that never waits. Do not schedule cancellation using a fixed sleep.
    let ((pid, started), diagnostics, reader) = observe_wake(child);
    drop(child.stdin.take());
    failure(running.finish());
    reader.join().unwrap();
    let messages: Vec<_> = diagnostics.try_iter().collect();
    assert!(
        messages
            .iter()
            .any(|line| line.contains("native pair cancelled")),
        "{messages:?}"
    );
    match starttime(pid) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Ok(current) => assert_ne!(current, started, "original busy child not reaped"),
        Err(error) => panic!("could not verify child identity: {error}"),
    }
    success(run(command(&input, "size", "size")), b"1 1\n");
    let fresh = scratch.module("fresh.wasm", SOURCE);
    success(run(command(&fresh, "send", "receive32")), b"1 42\n");
}

fn check_engine_grants(scratch: &Scratch, input: &(PathBuf, String)) {
    for key in [
        "WATT_MEMORY_BYTES",
        "WATT_TABLE_ELEMENTS",
        "WATT_RUN_FUEL",
        "WATT_TEST_FUEL",
        "WATT_COMMAND_FUEL",
        "WATT_COMMAND_TIMEOUT_MS",
    ] {
        let mut invalid = command(input, "fixed", "fixed");
        invalid.env(key, "0");
        failure_reason(
            run(invalid),
            &format!("{key} must be a positive decimal integer"),
        );
    }
    let mut overflow = command(input, "fixed", "fixed");
    overflow.env("WATT_TABLE_ELEMENTS", "4294967296");
    failure_reason(run(overflow), "WATT_TABLE_ELEMENTS exceeds a table index");
    let mut underfunded = command(input, "fixed", "fixed");
    underfunded.env("WATT_COMMAND_FUEL", "1");
    failure_reason(
        run(underfunded),
        "insufficient total fuel for the selected pair",
    );

    let divide = scratch.module(
        "division.wasm",
        r#"(module
        (import "watt" "memory" (memory 1 1 shared))
        (func (export "divide") (result i32) i32.const 1 i32.const 0 i32.div_s))"#,
    );
    failure_reason(
        run(command(&divide, "divide", "divide")),
        "native worker trapped",
    );

    let mut traced = command(input, "fixed", "fixed");
    traced
        .env("WATT_TABLE_ELEMENTS", "4294967295")
        .arg("--trace");
    let output = run(traced);
    let log = std::str::from_utf8(&output.stderr).unwrap();
    for message in ["worker 0 returned", "worker 1 returned"] {
        assert_eq!(log.lines().filter(|line| *line == message).count(), 1);
    }
    success(output, b"-1 -1\n");
}
