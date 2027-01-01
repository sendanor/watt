mod common;
#[path = "common/file_uri.rs"]
mod file_uri;
use common::Project;
use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::OnceLock;

const BOOTSTRAP: [(&str, &str); 5] = [
    ("compiler", include_str!("../bootstrap/compiler.watt")),
    ("shell", include_str!("../bootstrap/shell.watt")),
    ("tools", include_str!("../bootstrap/tools.watt")),
    ("source", include_str!("../bootstrap/source.watt")),
    ("library", include_str!("../bootstrap/library.watt")),
];

fn empty_workspace(name: &str, directory: bool) -> Project {
    let p = Project::new(name);
    p.cli(
        if directory {
            &["disk", "create", "--dir", "dev"]
        } else {
            &["disk", "create", "dev"]
        },
        0,
    );
    p
}

fn build_bootstrap(p: &Project, name: &str, source: &str) -> String {
    let source_name = format!("{name}.watt");
    let module = format!("{name}.wasm");
    p.put(&source_name, source);
    p.cli(&["build", &source_name, "-o", &module, "--no-cache"], 0);
    module
}

fn bootstrap_modules() -> &'static [Vec<u8>; BOOTSTRAP.len()] {
    // The test executable embeds the exact sources and fixes the CLI binary for
    // this invocation. Never reuse compiled bytes across test processes or use
    // the product build/test caches to populate this fixture.
    static MODULES: OnceLock<[Vec<u8>; BOOTSTRAP.len()]> = OnceLock::new();
    MODULES.get_or_init(|| {
        let p = Project::new("environment-bootstrap-fixture");
        std::array::from_fn(|i| {
            let (name, source) = BOOTSTRAP[i];
            p.read(&build_bootstrap(&p, name, source))
        })
    })
}

fn workspace(name: &str, directory: bool) -> Project {
    let p = empty_workspace(name, directory);
    for ((name, source), bytes) in BOOTSTRAP.into_iter().zip(bootstrap_modules()) {
        let module = format!("{name}.wasm");
        // Host tools may be replaced during a test. Keep their files
        // independent of both the fixture and the guest's disk.
        p.put(&format!("{name}.watt"), source);
        std::fs::write(p.0.join(module), bytes).unwrap();
    }
    install_bootstrap(&p, directory);
    p
}

#[test]
fn shared_workspace_fixture_matches_cold_builds_and_isolates_writes() {
    for directory in [true, false] {
        let cold = empty_workspace("environment-bootstrap-cold", directory);
        for (name, source) in BOOTSTRAP {
            let module = build_bootstrap(&cold, name, source);
            cold.cli(&["disk", "put", "dev", &module, &module], 0);
        }
        let warm = workspace("environment-bootstrap-warm", directory);
        let compare = |p: &Project| {
            for (name, _) in BOOTSTRAP {
                let source = format!("{name}.watt");
                let module = format!("{name}.wasm");
                assert_eq!(cold.read(&source), p.read(&source), "{source}");
                assert_eq!(cold.read(&module), p.read(&module), "{module}");
                if directory {
                    let path = format!("dev/files/{module}");
                    assert_eq!(cold.read(&path), p.read(&path), "{path}");
                }
            }
            if directory {
                assert_eq!(cold.read("dev/.watt-disk"), p.read("dev/.watt-disk"));
            } else {
                assert_eq!(cold.read("dev"), p.read("dev"));
            }
            assert_eq!(
                cold.cli(&["disk", "list", "dev", "--json"], 0),
                p.cli(&["disk", "list", "dev", "--json"], 0)
            );
        };
        compare(&warm);

        // Mutations of a workspace's host and disk files must not change the
        // immutable fixture or the next workspace.
        warm.put("shell.wasm", "modified workspace only");
        warm.cli(&["disk", "put", "dev", "shell.wasm", "shell.wasm"], 0);
        assert_ne!(cold.read("shell.wasm"), warm.read("shell.wasm"));
        let fresh = workspace("environment-bootstrap-fresh", directory);
        compare(&fresh);
    }
}

fn command(p: &Project, name: &str, source: &str) {
    let source_name = format!("{name}.watt");
    let module = format!("{name}.wasm");
    p.put(&source_name, source);
    p.cli(&["build", &source_name, "-o", &module], 0);
    p.cli(&["disk", "put", "dev", &module, &module], 0);
}

fn put(p: &Project, name: &str, content: &str) {
    p.put("seed", content);
    p.cli(&["disk", "put", "dev", name, "seed"], 0);
}

fn shell(p: &Project, args: &[&str], code: i32) -> String {
    let mut cmd = vec!["run", "--shell", "--disk", "dev", "shell.wasm", "--"];
    cmd.extend(args);
    p.cli(&cmd, code)
}

fn script(p: &Project, input: &str, code: i32) -> String {
    session(p, &[], input, code)
}

fn session(p: &Project, args: &[&str], input: &str, code: i32) -> String {
    let mut command = vec!["run", "--shell", "--disk", "dev", "shell.wasm", "--"];
    command.extend(args);
    with_input(p, &command, input, code)
}

fn with_input(p: &Project, args: &[&str], input: &str, code: i32) -> String {
    let mut child = Command::new(env!("CARGO_BIN_EXE_watt"))
        .current_dir(&p.0)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // A reply may fill stdout before the client has sent the next frame.
    let mut stdin = child.stdin.take().unwrap();
    let output = std::thread::scope(|scope| {
        let writer = scope.spawn(move || stdin.write_all(input.as_bytes()));
        let output = child.wait_with_output().unwrap();
        writer.join().unwrap().unwrap();
        output
    });
    if args.last() == Some(&"lsp") && code == 0 {
        assert!(output.status.success(), "{:?}", output);
        return String::from_utf8(output.stdout).unwrap();
    }
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.status.code(), Some(code), "{log}");
    log
}

#[test]
fn shell_commits_one_batch_and_propagates_child_status() {
    let p = workspace("session", true);
    put(&p, "hello.wat", include_str!("../examples/hello.wat"));
    put(
        &p,
        "square.watt",
        include_str!("../examples/square/square.watt"),
    );
    put(&p, "bad.wat", include_str!("../examples/square/bad.wat"));
    assert_eq!(script(&p,"cp hello.wat clone\nbuild clone hello.wasm\nrun hello.wasm\ntest square.watt sq.wasm cases.wasm\nbuild bad.wat bad.wasm\nexit\n",0),"42\nPASS test_square (1)\n");
    assert_eq!(shell(&p, &["run", "hello.wasm"], 0), "42\n");
    assert!(shell(&p, &["check", "cases.wasm", "hello.wasm"], 2).contains("missing binding"));
    assert_eq!(
        shell(&p, &["check", "cases.wasm", "bad.wasm"], 1),
        "FAIL test_square (0)\n"
    );
    script(&p, "cp clone temporary\ncheck cases.wasm bad.wasm\n", 1);
    assert!(!p.0.join("dev/files/temporary").exists());
    shell(&p, &["cp", "hello.wat", "name with spaces"], 0);
    assert_eq!(
        shell(&p, &["cat", "name with spaces"], 0),
        include_str!("../examples/hello.wat")
    );
    assert!(shell(&p, &["ls"], 0).contains("name with spaces\n"));
    shell(&p, &["cp", "clone", "clone"], 2);
    shell(&p, &["cp", "clone", ".git/config"], 2);
    shell(&p, &["cat", "../.watt-disk"], 2);
    shell(&p, &["exec", "shell.wasm", "ls"], 2);
    shell(&p, &["run", "../hello.wasm"], 2);
    assert_eq!(shell(&p, &["run", "hello.wat"], 0), "42\n");
    shell(&p, &["run", "host-only.wasm"], 2);
    shell(&p, &["unknown"], 2);
    p.cli(&["run", "--wasi", "--disk", "dev", "shell.wasm"], 2);
    p.cli(&["run", "--shell", "shell.wasm"], 2);
    let exhausted = script(&p, &"ls\n".repeat(33), 2);
    assert_eq!(exhausted.matches("name with spaces\n").count(), 32);
    assert!(
        exhausted.contains("shell launch 33 exceeds limit 32"),
        "{exhausted}"
    );
    assert!(exhausted.contains("WATT_SHELL_LAUNCHES"), "{exhausted}");
    assert!(!exhausted.contains("backtrace"), "{exhausted}");
}

#[test]
fn guest_linker_resolves_a_diamond_and_preserves_native_imports() {
    let p = workspace("resolve", true);
    put(
        &p,
        "lib/add.watt",
        include_str!("../examples/link/lib/math.watt"),
    );
    put(
        &p,
        "lib/more.watt",
        r#"(module
        (import-source "add.watt" "add" (func $x (param i32 i32) (result i32)))
        (func $double (export "double") (param i32) (result i32) local.get 0 local.get 0 call 0))"#,
    );
    let entry = r#"(module
        (import-source "../lib/more.watt" "double" (func $x (param i32) (result i32)))
        (import-source "../lib/./add.watt" "add" (func $add (param i32 i32) (result i32)))
        (func (export "main") (result i32) (test (args) (expect 8))
            (call $add (call $x (i32.const 3)) (i32.const 2))))"#;
    put(&p, "src/main.watt", entry);
    shell(&p, &["test", "src/main.watt", "main.wasm", "tests.wasm"], 0);
    assert_eq!(shell(&p, &["run", "main.wasm"], 0), "8\n");
    let module =
        wasmtime::Module::from_binary(&wasmtime::Engine::default(), &p.read("dev/files/main.wasm"))
            .unwrap();
    assert_eq!(module.imports().len(), 0);
    assert_eq!(module.exports().len(), 1);
    let control = entry.replace(
        "(func (export",
        r#"(import "../missing.watt" "native" (func $native)) (func (export"#,
    );
    put(&p, "src/main.watt", &control);
    shell(&p, &["build", "src/main.watt", "control.wasm"], 0);
    let module = wasmtime::Module::from_binary(
        &wasmtime::Engine::default(),
        &p.read("dev/files/control.wasm"),
    )
    .unwrap();
    let imports = module
        .imports()
        .map(|i| (i.module(), i.name()))
        .collect::<Vec<_>>();
    assert_eq!(imports, [("../missing.watt", "native")]);
    let previous = p.read("dev/files/main.wasm");
    for broken in [
        entry.replace("../lib/more.watt", "main.watt"),
        entry.replace("../lib/more.watt", "../../escape.watt"),
        entry.replace("../lib/more.watt", "/lib/more.watt"),
        entry.replace("../lib/more.watt", "https://example.test"),
        entry.replace("../lib/more.watt", "missing.watt"),
        entry.replace("\"double\"", "\"missing\""),
        entry.replace("(param i32)", "(param i64)"),
    ] {
        put(&p, "src/main.watt", &broken);
        let error = shell(&p, &["build", "src/main.watt", "main.wasm"], 2);
        assert!(
            error.contains("src/main.watt: compiler:") && error.contains("near byte"),
            "{error}"
        );
        assert_eq!(p.read("dev/files/main.wasm"), previous);
    }
    put(&p, "src/main.watt", entry);
    shell(&p, &["build", "src/main.watt", "lib/add.watt"], 2);
    put(&p, "lib/more.watt", r#"(module (memory 1))"#);
    shell(&p, &["build", "src/main.watt", "main.wasm"], 2);
}

#[test]
fn malformed_loader_requests_and_stream_quota_fail_closed() {
    let p = workspace("bad-loader", false);
    for (mode, count, ptr) in [(0, 0, 0), (0, 1, 65535), (9, 1, 0), (8, 1, 0), (2, 1, 0)] {
        command(
            &p,
            "probe",
            &format!(
                r#"(module
          (import "watt_host_v1" "launch" (func $launch (param i32 i32 i32) (result i32)))
          (memory (export "memory") 1) (data (i32.const 8) "tools.wasm\00")
          (func (export "_start") i32.const 0 i32.const 8 i32.store
            i32.const {mode} i32.const {count} i32.const {ptr} call $launch drop))"#
            ),
        );
        p.cli(&["run", "--shell", "--disk", "dev", "probe.wasm"], 2);
    }
    command(
        &p,
        "bad-bench",
        r#"(module
          (import "watt_host_v1" "launch" (func $launch (param i32 i32 i32) (result i32)))
          (memory (export "memory") 1) (data (i32.const 0) "\04\00\00\00bench\00")
          (func (export "_start") i32.const 3 i32.const 1 i32.const 0 call $launch drop))"#,
    );
    let error = p.cli(&["run", "--shell", "--disk", "dev", "bad-bench.wasm"], 2);
    assert!(error.contains("invalid measurement request"), "{error}");
    // A caller cannot attach an arbitrary command to a suite launch.
    command(
        &p,
        "bad-cover",
        r#"(module
          (import "watt_host_v1" "launch" (func $launch (param i32 i32 i32) (result i32)))
          (memory (export "memory") 1)
          (data (i32.const 0) "\20\00\00\00\20\00\00\00\1f\00\00\00\30\00\00\00\40\00\00\00\50\00\00\00\60\00\00\00")
          (data (i32.const 32) "tools.wasm\00")
          (data (i32.const 48) "build\00")
          (data (i32.const 64) "src.watt\00")
          (data (i32.const 80) "-o\00")
          (data (i32.const 96) "copy.wasm\00")
          (func (export "_start") i32.const 2 i32.const 7 i32.const 0 call $launch drop))"#,
    );
    let error = p.cli(&["run", "--shell", "--disk", "dev", "bad-cover.wasm"], 2);
    assert!(error.contains("invalid loader request"), "{error}");
    command(
        &p,
        "flood",
        r#"(module
        (import "wasi_snapshot_preview1" "fd_write" (func $write (param i32 i32 i32 i32) (result i32)))
        (memory (export "memory") 1)
        (func (export "_start") (local $i i32)
           i32.const 4 i32.const 65536 i32.store
           (loop $more
             (if (call $write (i32.const 1) (i32.const 0) (i32.const 1) (i32.const 8)) (then unreachable))
             (br_if $more (i32.lt_u (local.tee $i (i32.add (local.get $i) (i32.const 1))) (i32.const 128))))
           (if (i32.ne (call $write (i32.const 1) (i32.const 0) (i32.const 1) (i32.const 8)) (i32.const 51))
              (then unreachable))))"#,
    );
    let status = Command::new(env!("CARGO_BIN_EXE_watt"))
        .current_dir(&p.0)
        .args(["run", "--wasi", "--disk", "dev", "flood.wasm"])
        .stdout(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
}

#[test]
fn command_names_are_exact_and_copy_spans_multiple_buffers() {
    let p = workspace("streams", false);
    let bytes = "abc".repeat(22000);
    put(&p, "input", &bytes);
    for cmd in ["ca", "cats"] {
        let error = shell(&p, &[cmd, "input"], 2);
        assert!(error.contains("Unknown command. Did you mean 'watt "));
        assert!(error.contains("Run 'watt help' for usage."));
        assert!(!error.contains("abc"));
    }
    shell(&p, &["cp", "input", "input-copy"], 0);
    assert_eq!(shell(&p, &["cat", "input-copy"], 0), bytes);
    assert_eq!(shell(&p, &["cat", "input"], 0), bytes);
}

#[test]
fn writing_guide_and_guest_utilities_stay_checked() {
    let p = Project::new("authoring");
    let example = include_str!("../docs/writing-watt.md")
        .split_once("```watt\n")
        .unwrap()
        .1
        .split_once("```")
        .unwrap()
        .0;
    for (name, src) in [
        ("count.watt", example),
        ("measure.watt", include_str!("../bootstrap/measure.watt")),
        ("shell.watt", include_str!("../bootstrap/shell.watt")),
        ("tools.watt", include_str!("../bootstrap/tools.watt")),
        ("source.watt", include_str!("../bootstrap/source.watt")),
        ("library.watt", include_str!("../bootstrap/library.watt")),
    ] {
        p.put(name, src);
        p.cli(&["fmt", name, "--check"], 0);
        p.cli(&["lint", name, "--strict"], 0);
    }
    assert_eq!(p.cli(&["test", "count.watt"], 0).matches("PASS").count(), 3);
    assert!(p.read("count.watt").starts_with(b"(module"));
}

#[test]
fn shared_cli_accepts_commands_and_scripted_sessions() {
    for directory in [true, false] {
        let p = workspace(
            if directory {
                "shared-tree"
            } else {
                "shared-image"
            },
            directory,
        );
        put(&p, "main.watt", include_str!("../examples/hello.wat"));
        put(&p, "out.wasm", "preserve");
        let text = r#"pwd
watt mkdir "my work"
cd 'my work'
mkdir empty
pwd
cp ../main.watt hello.watt
ls .
run hello.watt
cd ..
ls "my work"
exit
"#;
        let output = script(&p, text, 0);
        assert!(
            output.contains("/home\n/home/my work\nempty/\nhello.watt\n42\nempty/\nhello.watt\n"),
            "{output}"
        );
        assert_eq!(shell(&p, &["run"], 0), "42\n");
        assert_eq!(shell(&p, &["cat", "out.wasm"], 0), "preserve");
        assert!(shell(&p, &["ls", "my work"], 0).contains("empty/"));
        shell(&p, &["rmdir", "my work"], 2);
        script(&p, "cd 'my work'\nrmdir empty\ncd\npwd\n", 0);
        assert!(!shell(&p, &["ls", "my work"], 0).contains("empty/"));
        script(&p, "mkdir pending\nunknown\n", 2);
        shell(&p, &["cd", "pending"], 2);
        shell(&p, &["cd", "/home/my work"], 0);
        shell(&p, &["cd", "/tmp"], 2);
        shell(&p, &["cd", "../outside"], 2);
        shell(&p, &["cd", "missing/.."], 2);
        shell(&p, &["mkdir", "main.watt"], 2);
        assert!(shell(&p, &["explain", "main.watt"], 2).contains("--ai-command explain"));
        assert!(shell(&p, &["open", "main.watt"], 2).contains("unsupported host capability"));
        shell(&p, &["library", "projects"], 0);
        shell(&p, &["library", "install", "watt/examples/link"], 0);
        shell(&p, &["library", "install", "watt/examples/link"], 2);
        shell(
            &p,
            &["library", "install", "watt/bootstrap", "--disk", "host"],
            2,
        );
        assert_eq!(
            shell(&p, &["run", "watt/examples/link/src/main.watt"], 0),
            "8\n"
        );
        assert!(
            shell(&p, &["test", "watt/examples/link/src/main.watt"], 0).contains("PASS test_main")
        );
        assert!(!shell(&p, &["ls"], 0).contains("tests.wasm"));
        put(
            &p,
            "square.watt",
            include_str!("../examples/square/square.watt"),
        );
        assert_eq!(
            shell(&p, &["run", "square.watt", "--invoke", "square", "-9"], 0),
            "81\n"
        );
    }
}

#[test]
fn cli_scalar_invocation_checks_argument_types() {
    let p = workspace("cli-scalars", false);
    command(
        &p,
        "scalar",
        r#"(module
      (func (export "echo") (param i64 f32 f64) (result i64 f32 f64) local.get 0 local.get 1 local.get 2))"#,
    );
    assert_eq!(
        shell(&p, &["run", "scalar.wasm", "echo", "2", "3.5", "4"], 0),
        "2 3.5 4\n"
    );
    for name in ["echo", "unknown"] {
        shell(&p, &["run", "scalar.wasm", name], 2);
    }
    for args in [
        ["9223372036854775808", "0", "0"],
        ["1", "invalid", "0"],
        ["1", "0", "invalid"],
    ] {
        shell(
            &p,
            &["run", "scalar.wasm", "echo", args[0], args[1], args[2]],
            2,
        );
    }
}

#[test]
fn configured_test_case_budget_is_shared_by_compilers_and_runner() {
    let p = workspace("case-grants", false);
    let invoke = |args: &[&str], budget: &str, status: i32| {
        let out = Command::new(env!("CARGO_BIN_EXE_watt"))
            .current_dir(&p.0)
            .args(args)
            .env("WATT_TEST_CASES", budget)
            .output()
            .unwrap();
        let log = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(status), "{args:?}: {log}");
        log.into_owned()
    };
    let source = |n: usize| {
        let mut text = String::from(
            "(module (distinct $T i32) (func (export \"id\") (param i32) (result i32)\n",
        );
        for i in 0..n {
            text.push_str(&format!("(test (args {i}) (expect {i}))\n"));
        }
        text.push_str("local.get 0))");
        text
    };
    let large = source(1025);
    p.put("large.watt", &large);
    put(&p, "large.watt", &large);
    let build = ["build", "large.watt", "-o", "large.wasm"];
    let nested = [
        "run",
        "--shell",
        "--disk",
        "dev",
        "shell.wasm",
        "--",
        "build",
        "large.watt",
        "large.wasm",
    ];
    let direct = [
        "run",
        "--wasi",
        "--root",
        ".",
        "compiler.wasm",
        "--",
        "build",
        "large.watt",
        "-o",
        "direct.wasm",
    ];
    for args in [&build[..], &direct, &nested] {
        let error = invoke(args, "1024", 2);
        assert!(
            error.contains("large.watt") && error.contains("1025 cases (limit 1024) near byte"),
            "{error}"
        );
        invoke(args, "1025", 0);
    }
    assert_eq!(p.read("large.wasm"), p.read("direct.wasm"));
    for command in ["build", "test"] {
        assert!(p.cli(&[command, "--help"], 0).contains("WATT_TEST_CASES"));
    }
    invoke(&build, "4294967295", 0);
    for bad in ["0", "4294967296", "-1"] {
        assert!(invoke(&build, bad, 2).contains("WATT_TEST_CASES"));
    }
    let small = source(2).replace("(distinct $T i32)", "");
    p.put("small.watt", &small);
    assert!(invoke(&["check", "small.watt"], "1", 2).contains("2 cases"));
    invoke(&["build", "small.watt", "-o", "small.wasm"], "2", 0);
    invoke(
        &["test", "--emit-wasm", "small.watt", "-o", "tests.wasm"],
        "2",
        0,
    );
    let replay = ["test", "tests.wasm", "--target", "small.wasm"];
    assert!(invoke(&replay, "1", 2).contains("2 cases"));
    invoke(&replay, "2", 0);
}

#[test]
fn command_and_compiler_budgets_are_host_owned() {
    let p = workspace("host-budgets", false);
    let source = r#"(module (distinct $T i32) (func (export "probe") (result i32) (test (args) (expect 7)) i32.const 7))"#;
    p.put("case.watt", source);
    put(&p, "case.watt", source);
    let invoke = |args: &[&str], settings: &[(&str, &str)], expected: i32| {
        let out = Command::new(env!("CARGO_BIN_EXE_watt"))
            .current_dir(&p.0)
            .args(args)
            .env_remove("WATT_MEMORY_BYTES")
            .env_remove("WATT_TABLE_ELEMENTS")
            .envs(settings.iter().copied())
            .output()
            .unwrap();
        let log = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(expected), "{args:?}: {log}");
        log.into_owned()
    };
    p.put(
        "limits.wat",
        r#"(module (memory 2) (table 3 funcref)
      (func (export "main") (result i32) (memory.grow (i32.const 1))))"#,
    );
    let scalar = ["run", "limits.wat"];
    for (key, value) in [
        ("WATT_MEMORY_BYTES", "4294967297"),
        ("WATT_TABLE_ELEMENTS", "4294967296"),
        ("WATT_MEMORY_BYTES", "0"),
        ("WATT_TABLE_ELEMENTS", "0"),
        ("WATT_RUN_FUEL", "0"),
    ] {
        assert!(invoke(&scalar, &[(key, value)], 2).contains(key));
    }
    assert!(invoke(&scalar, &[("WATT_MEMORY_BYTES", "131071")], 2).contains("memory"));
    assert!(invoke(&scalar, &[("WATT_TABLE_ELEMENTS", "2")], 2).contains("table"));
    invoke(
        &scalar,
        &[
            ("WATT_MEMORY_BYTES", "131072"),
            ("WATT_TABLE_ELEMENTS", "3"),
        ],
        0,
    );
    for (bytes, result) in [("131072", "-1\n"), ("196608", "2\n")] {
        let out = Command::new(env!("CARGO_BIN_EXE_watt"))
            .current_dir(&p.0)
            .args(scalar)
            .env("WATT_MEMORY_BYTES", bytes)
            .output()
            .unwrap();
        assert_eq!(out.stdout, result.as_bytes());
    }
    p.put(
        "wide.wat",
        r#"(module (memory 257) (table 10001 funcref)
      (func (export "main") (result i32) memory.size))"#,
    );
    let wide = ["run", "wide.wat"];
    invoke(&wide, &[], 0);
    assert!(invoke(&wide, &[("WATT_MEMORY_BYTES", "16777216")], 2).contains("memory"));
    assert!(invoke(&wide, &[("WATT_TABLE_ELEMENTS", "10000")], 2).contains("table"));
    invoke(
        &wide,
        &[
            ("WATT_MEMORY_BYTES", "16842752"),
            ("WATT_TABLE_ELEMENTS", "10001"),
        ],
        0,
    );
    p.put(
        "grow.wat",
        r#"(module (memory 256)
      (func (export "main") (result i32) (memory.grow (i32.const 1))))"#,
    );
    let grow = |cap: Option<&str>| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_watt"));
        cmd.current_dir(&p.0)
            .args(["run", "grow.wat"])
            .env_remove("WATT_MEMORY_BYTES")
            .env_remove("WATT_TABLE_ELEMENTS");
        if let Some(cap) = cap {
            cmd.env("WATT_MEMORY_BYTES", cap);
        }
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "{:?}", out.stderr);
        out.stdout
    };
    assert_eq!(grow(None), b"256\n");
    assert_eq!(grow(Some("16777216")), b"-1\n");
    assert_eq!(grow(Some("16842752")), b"256\n");
    let run = ["run", "case.watt", "--invoke", "probe"];
    let tests = ["test", "case.watt"];
    let low_run = [("WATT_RUN_FUEL", "1")];
    let low_test = [("WATT_TEST_FUEL", "1")];
    assert!(invoke(&run, &low_run, 2).contains("fuel"));
    assert!(invoke(&tests, &low_test, 2).contains("fuel"));
    invoke(&run, &low_test, 0);
    invoke(&tests, &low_run, 0);
    let build = ["build", "case.watt", "-o", "case.wasm"];
    let command = [
        "run",
        "--wasi",
        "--root",
        ".",
        "compiler.wasm",
        "--",
        "build",
        "case.watt",
        "-o",
        "case.wasm",
    ];
    let nested = [
        "run",
        "--shell",
        "--disk",
        "dev",
        "shell.wasm",
        "--",
        "build",
        "case.watt",
        "case.wasm",
    ];
    // A one-file check launches the disk compiler on a temporary image.
    let check = [
        "run",
        "--shell",
        "--disk",
        "dev",
        "shell.wasm",
        "--",
        "check",
        "case.watt",
    ];
    let before = p.read("dev");
    p.put("case.wasm", "original");
    let low = [("WATT_COMPILER_FUEL", "1")];
    for args in [&build[..], &["test", "case.watt"], &nested, &check] {
        let error = invoke(args, &low, 2);
        assert!(
            error.contains("fuel limit 1, set WATT_COMPILER_FUEL"),
            "{error}"
        );
        assert!(!error.contains("WATT_COMMAND_FUEL"), "{error}");
        assert!(
            !error.contains("wasm backtrace") && !error.contains("<unknown>"),
            "{error}"
        );
        assert_eq!(error.matches("fuel limit").count(), 1, "{error}");
    }
    assert_eq!(p.read("dev"), before);
    assert_eq!(p.read("case.wasm"), b"original");
    for (key, value) in [
        ("WATT_COMMAND_TIMEOUT_MS", "0"),
        ("WATT_COMMAND_FUEL", "-1"),
        ("WATT_COMPILER_FUEL", "+2"),
        ("WATT_COMPILER_TIMEOUT_MS", " 30000"),
        ("WATT_COMPILER_TIMEOUT_MS", "18446744073709551616"),
        ("WATT_COMMAND_FUEL", ""),
    ] {
        assert!(invoke(&build, &[(key, value)], 2).contains(key));
    }
    let overrides = [
        ("WATT_COMMAND_FUEL", "1"),
        ("WATT_COMPILER_FUEL", "700000000"),
        ("WATT_COMPILER_TIMEOUT_MS", "60000"),
    ];
    let error = invoke(&command, &overrides, 2);
    assert!(
        error.contains("fuel limit 1, set WATT_COMMAND_FUEL"),
        "{error}"
    );
    assert!(!error.contains("WATT_COMPILER_FUEL"), "{error}");
    invoke(&build, &overrides, 0);
    let expected = p.read("case.wasm");
    invoke(&command, &low, 0);
    assert_eq!(p.read("case.wasm"), expected);
    invoke(&nested, &overrides[1..], 0);
    assert_eq!(p.read("case.wasm"), expected);
}

#[test]
fn draft_indices_must_end_in_a_digit() {
    let p = workspace("draft-indices", false);
    let source = "(module
      (func (local $hidden i32) local.get 0x drop local.get _0 drop local.get 0__0 drop)
      (func (local $used i32) local.get 0x0_0 drop))";
    p.put("draft.watt", source);
    put(&p, "draft.watt", source);
    let args = ["lint", "draft.watt", "--style", "--source-only", "--strict"];
    let native = p.cli(&args, 1);
    assert!(native.contains("Unused local $hidden"), "{native}");
    assert!(!native.contains("Unused local $used"), "{native}");
    assert_eq!(shell(&p, &args, 1), native);
}

#[test]
fn shared_unlinked_source_review() {
    let p = workspace("unlinked-source", false);
    let source = "(module\n  ;; TODO Finish integration\n  (func (export \"probe\") (result i32) call $missing))\n";
    p.put("unit.watt", source);
    put(&p, "unit.watt", source);
    let style = ["lint", "unit.watt", "--style", "--source-only", "--strict"];
    let tasks = ["doc", "--source-only", "unit.watt", "--format", "tasks"];
    for (args, code, marker) in [
        (style, 1, "NO_INLINE_TEST"),
        (tasks, 0, "TODO Finish integration"),
    ] {
        let native = p.cli(&args, code);
        assert!(
            native.contains(marker) && !native.contains("INVALID_SOURCE"),
            "{native}"
        );
        assert_eq!(shell(&p, &args, code), native);
    }
    for args in [
        &["lint", "unit.watt", "--style"][..],
        &["lint", "unit.watt", "--source-only"],
        &[
            "doc",
            "unit.watt",
            "--source-only",
            "--format",
            "tasks",
            "--external",
            "unit.watt",
        ],
        &[
            "lint",
            "unit.watt",
            "--style",
            "--source-only",
            "--root",
            ".",
        ],
        &[
            "lint",
            "unit.watt",
            "--style",
            "--source-only",
            "--source-only",
        ],
        &["check", "unit.watt"],
    ] {
        p.cli(args, 2);
        shell(&p, args, 2);
    }
    assert_eq!(shell(&p, &["cat", "unit.watt"], 0), source);
}

#[test]
fn shared_style_distinguishes_tasks_from_documentation() {
    let p = workspace("task-docs", true);
    // The generic keeps both builds on the same compiler. Its documentation
    // can attach to the wrapper, so check the nested function's line too.
    let source = r#"(module
  ;; TODO: Document the identity.
  (generic $id (param $T scalar)
    (func $id (param $x $T) (result $T)
      (test (args 42) (expect 42))
      local.get $x))
  (specialize $id32 $id i32)
  (export "id32" (func $id32))
  ;; TODO: Document this function.
  (func $a (result i32) i32.const 1)
  ;; @todo Name the units.
  (func $b (result i32) i32.const 2)
  ;; FIXME Check overflow.
  (func $c (result i32) i32.const 3)
  ;; @fixme: Verify the bound.
  (func $d (result i32) i32.const 4)
  ;;
  (func $empty (result i32) i32.const 5)
  ;;<space>
  (func $space (result i32) i32.const 6)
  (; ;)
  (func $blank (result i32) i32.const 7)
  (; TODO: Name the rate. ;)
  (func $block (result i32) i32.const 8)
  ;; Return the item limit.
  ;; TODO Add a test.
  (func $mixed (result i32) i32.const 9)
  ;; @todo Add a test.
  ;; Return the row count.
  (func $reverse (result i32) i32.const 10)
  ;; Return the column count.
  ;;
  (func $tail (result i32) i32.const 11)
  ;; TODOs are counted once per line.
  (func $prefix (result i32) i32.const 12)
  ;; Count every FIXME in the report.
  (func $middle (result i32) i32.const 13)
  ;; This description is detached.

  (func $detached (result i32) i32.const 14)
  (func $none (result i32) i32.const 15)
  ;; FIXME: Use a domain type.
  ;; @todo Document this.
  (func $multiple (result i32) i32.const 16)
  (; Return the retry limit.
     @fixme Verify the limit.
  ;)
  (func $block_mixed (result i32) i32.const 17)
)

;; @copyright 2026 Sendanor <info@sendanor.fi>
;; @license MIT
"#
    .replace("<space>", " \t ");
    let tasks = "unit.watt:2:6 TODO Document the identity.
unit.watt:9:6 TODO Document this function.
unit.watt:11:6 TODO Name the units.
unit.watt:13:6 FIXME Check overflow.
unit.watt:15:6 FIXME Verify the bound.
unit.watt:23:6 TODO Name the rate.
unit.watt:26:6 TODO Add a test.
unit.watt:28:6 TODO Add a test.
unit.watt:42:6 FIXME Use a domain type.
unit.watt:43:6 TODO Document this.
unit.watt:46:6 FIXME Verify the limit.
";
    let mut missing = Vec::new();
    for (ending, code) in [
        ("lf", source.clone()),
        ("crlf", source.replace('\n', "\r\n")),
    ] {
        p.put("unit.watt", &code);
        put(&p, "unit.watt", &code);
        let wasm = format!("{ending}.wasm");
        p.cli(&["build", "unit.watt", "-o", &wasm], 0);
        shell(&p, &["build", "unit.watt", &wasm], 0);
        let doc = ["doc", "unit.watt", "--format", "tasks", "--source-only"];
        assert_eq!(p.cli(&doc, 0), tasks);
        assert_eq!(shell(&p, &doc, 0), tasks);
        let lint = ["lint", "unit.watt", "--style", "--source-only", "--strict"];
        let report = p.cli(&lint, 1);
        assert_eq!(shell(&p, &lint, 1), report);
        let rows: Vec<usize> = report
            .lines()
            .map(|line| {
                let (row, _) = line
                    .strip_prefix("unit.watt:")
                    .unwrap()
                    .split_once(": MISSING_DOC ")
                    .unwrap();
                row.parse().unwrap()
            })
            .collect();
        missing.push(rows);
        assert_eq!(p.read("unit.watt"), code.as_bytes());
        assert_eq!(p.read("dev/files/unit.watt"), code.as_bytes());
        assert_eq!(p.read(&wasm), p.read(&format!("dev/files/{wasm}")));
    }
    assert_eq!(p.read("lf.wasm"), p.read("crlf.wasm"));
    // Supply descriptions without deleting the tasks. Strict linked lint
    // must accept the result and no comment edit may change production bytes.
    let documented = source
        .replace("  (generic", "  ;; Return the input unchanged.\n  (generic")
        .replace("\n  (func", "\n  ;; Return the item count.\n  (func");
    p.put("unit.watt", &documented);
    put(&p, "unit.watt", &documented);
    let lint = ["lint", "unit.watt", "--style", "--strict"];
    assert_eq!(p.cli(&lint, 0), "");
    assert_eq!(shell(&p, &lint, 0), "");
    p.cli(&["build", "unit.watt", "-o", "documented.wasm"], 0);
    shell(&p, &["build", "unit.watt", "documented.wasm"], 0);
    assert_eq!(p.read("lf.wasm"), p.read("documented.wasm"));
    assert_eq!(p.read("lf.wasm"), p.read("dev/files/documented.wasm"));
    let expected = [4, 10, 12, 14, 16, 18, 20, 22, 24, 40, 41, 44];
    assert_eq!(missing, [expected, expected], "LF and CRLF, respectively");
}

#[test]
fn shared_formatter_and_style_checks_keep_edits_transactional() {
    let p = workspace("source-tools", false);
    let code = "(module\n(func $main (export \"main\") (result i32)\n;; (test (args) (expect 1))\ni32.const 1))\n";
    p.put("main.watt", code);
    put(&p, "main.watt", code);
    let native = p.cli(&["lint", "main.watt", "--style", "--strict"], 1);
    assert!(native.contains("MISSING_DOC") && native.contains("NO_INLINE_TEST"));
    assert_eq!(
        shell(&p, &["lint", "main.watt", "--strict", "--style"], 1),
        native
    );
    assert!(p
        .cli(&["lint", "./main.watt", "--style"], 0)
        .contains("NO_INLINE_TEST"));
    p.cli(&["lint", "main.watt", "--style", "--json"], 0);
    let expected = p.cli(&["fmt", "main.watt"], 0);
    assert_eq!(shell(&p, &["fmt"], 0), expected);
    shell(&p, &["fmt", "main.watt", "--check"], 1);
    assert_eq!(shell(&p, &["cat", "main.watt"], 0), code);
    shell(&p, &["fmt", "main.watt", "--write"], 0);
    shell(&p, &["fmt", "main.watt", "--check"], 0);
    assert_eq!(shell(&p, &["cat", "main.watt"], 0), expected);
    let broken = "(module\n(func bad.op))";
    put(&p, "broken.watt", broken);
    shell(&p, &["fmt", "broken.watt", "--write"], 2);
    assert_eq!(shell(&p, &["cat", "broken.watt"], 0), broken);
    let ok = include_str!("../bootstrap/source.watt");
    put(&p, "src/tool.watt", ok);
    script(
        &p,
        "cd src\nfmt tool.watt --check\nlint tool.watt --style --strict\n",
        0,
    );
}

#[test]
fn warm_shell_reloads_bytes_and_never_reuses_mutable_state() {
    let p = workspace("warm", false);
    let code = r#"(module (global $n (mut i32) (i32.const 0))
        (func (export "main") (result i32)
          global.get $n i32.const 1 i32.add global.set $n global.get $n))"#;
    command(&p, "one", code);
    command(&p, "two", &code.replace("const 1", "const 2"));
    put(&p, "two.wat", &code.replace("const 1", "const 2"));
    assert_eq!(
        script(
            &p,
            "run one.wasm\nrun one.wasm\nbuild two.wat one.wasm\nrun one.wasm\n",
            0
        ),
        "1\n1\n2\n"
    );
}

#[test]
fn private_inline_test_diagnostic_names_the_function_at_the_test() {
    let p = workspace("private-inline-diagnostic", false);
    let save = |file: &str, text: &str| {
        p.put(file, text);
        put(&p, file, text);
    };
    let source = "(module (distinct $Samples i32)\r\n\
        ;; Count samples after a delay of 1 µs.\r\n\
        (func $rise (param $v $Samples) (result i32)\r\n\
        (test $one (args 1) (expect 2))\r\n\
        (i32.add (unwrap $Samples (local.get $v)) (i32.const 1))))";
    let plain = source
        .replace("(distinct $Samples i32)", "")
        .replace("$v $Samples", "$v i32")
        .replace("(unwrap $Samples (local.get $v))", "(local.get $v)");
    let anonymous = source.replace("$rise ", "");
    let library = format!(
        "{} (func (export \"public\") (result i32) i32.const 5))",
        source.strip_suffix(')').unwrap()
    );
    save(
        "entry.watt",
        r#"(module (distinct $T i32)
        (import-source "lib.watt" "public" (func $p (result i32)))
        (func (export "main") (result i32) (test (args) (expect 5)) call $p))"#,
    );

    // Both inline and separate module exports satisfy the current rule.
    let inline = source.replace("$rise ", "$rise (export \"rise\") ");
    let separate = format!(
        "{} (export \"rise\" (func $rise)))",
        source.strip_suffix(')').unwrap()
    );
    for public in [inline, separate] {
        save("public.watt", &public);
        let args = ["test", "public.watt"];
        for log in [p.cli(&args, 0), shell(&p, &args, 0)] {
            assert!(log.contains("PASS test_rise@one"), "{log}");
        }
    }

    let mut failures = Vec::new();
    for (file, text) in [
        ("plain.watt", plain.as_str()),
        ("typed.watt", source),
        ("anonymous.watt", anonymous.as_str()),
        ("lib.watt", library.as_str()),
    ] {
        save(file, text);
        let entry = if file == "lib.watt" {
            "entry.watt"
        } else {
            file
        };
        let args = ["test", entry];
        let at = format!("byte {}", text.find("(test ").unwrap());
        for (host, log) in [("CLI", p.cli(&args, 2)), ("WATTLE", shell(&p, &args, 2))] {
            let ok = log.lines().any(|line| {
                if !line.contains(file) || !line.contains("test requires an exported function") {
                    return false;
                }
                if host == "CLI" && file == "plain.watt" {
                    return line.contains("4:1:");
                }
                let named = if file == "anonymous.watt" {
                    !line.contains("$one")
                } else {
                    line.contains("$rise")
                };
                named && line.ends_with(&at)
            });
            if !ok {
                failures.push(format!("{host} {file} at {at}: {log}"));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn typed_case_metadata_survives_a_wider_column_number() {
    use std::fmt::Write as _;
    let p = workspace("case-column", true);
    // The first 183 labels have one extra character. This puts the original
    // compact --cases array exactly at 256 KiB. Moving nine spaces across
    // the first test adds one digit to its column without moving later tests.
    let mut source = String::from(
        ";; @copyright 2026 Sendanor <info@sendanor.fi>\n;; @license MIT\n\
         (module (distinct $T i32)\n  (func $later (export \"later\") (param i32) (result i32)\n",
    );
    let start = source.len();
    for i in 0..1024 {
        let tag = if i < 183 { "n" } else { "" };
        let pad = if i == 0 { "         " } else { "" };
        writeln!(
            source,
            "(test $returns_zero_when_identity_receives_0_{tag}{i:04} (args 0) (expect 0)){pad}"
        )
        .unwrap();
    }
    source.push_str("    local.get 0))\n");
    let mut shifted = source.replacen("         \n", "\n", 1);
    shifted.insert_str(start, "         ");
    assert_eq!(source.len(), 73_060);
    assert_eq!(source.len(), shifted.len());

    let mut reference = None;
    for (column, text) in [(1, &source), (10, &shifted)] {
        p.put("case.watt", text);
        put(&p, "case.watt", text);
        shell(&p, &["build", "case.watt", "module.wasm"], 0);
        let emit = ["test", "--emit-wasm", "case.watt", "-o", "suite.wasm"];
        shell(&p, &emit, 0);
        let guest = (
            p.read("dev/files/module.wasm"),
            p.read("dev/files/suite.wasm"),
        );
        assert_eq!(&guest, reference.get_or_insert_with(|| guest.clone()));
        p.cli(&["build", "case.watt", "-o", "module.wasm"], 0);
        assert_eq!(p.read("module.wasm"), guest.0);
        p.cli(&["check", "case.watt"], 0);
        p.cli(&[&emit[..], &["--report", "cases.json"]].concat(), 0);
        let report: serde_json::Value = serde_json::from_slice(&p.read("cases.json")).unwrap();
        let cases = report["tests"].as_array().unwrap();
        assert_eq!(cases.len(), 1024);
        assert_eq!(cases[0]["span"]["column"], column);
        assert_eq!(cases[0]["span"]["start"], start + column - 1);
        assert_eq!(cases[1023]["span"]["start"], 72_971);
        assert_eq!(
            cases[1023]["id"],
            "test_later@returns_zero_when_identity_receives_0_1023"
        );
    }
    // With only the original compiler pages, the exact fit still works.
    // The wider report must fail before publication, without a Wasm trap.
    for (text, success) in [(&source, true), (&shifted, false)] {
        p.put("case.watt", text);
        let result = Command::new(env!("CARGO_BIN_EXE_watt"))
            .current_dir(&p.0)
            .env("WATT_MEMORY_BYTES", (210 * 65536).to_string())
            .args(["build", "case.watt", "-o", "module.wasm"])
            .output()
            .unwrap();
        let error = String::from_utf8(result.stderr).unwrap();
        assert_eq!(
            result.status.code(),
            Some(if success { 0 } else { 2 }),
            "{error}"
        );
        if !success {
            assert!(
                error.contains("test report exceeds available memory"),
                "{error}"
            );
            assert!(!error.contains("backtrace"), "{error}");
        }
        assert_eq!(p.read("module.wasm"), reference.as_ref().unwrap().0);
    }
    // A build must still reject duplicate labels even when it needs no report.
    p.put("case.watt", &shifted.replacen("_1023 ", "_1022 ", 1));
    let error = p.cli(&["build", "case.watt", "-o", "module.wasm"], 2);
    assert!(error.contains("duplicate case"), "{error}");
    assert_eq!(p.read("module.wasm"), reference.unwrap().0);
}

#[test]
fn shell_tests_compile_once_and_export_the_same_reusable_suite() {
    let p = workspace("paired", true);
    let files = p.0.join("dev/files");
    put(
        &p,
        "src/main.watt",
        include_str!("../examples/link/src/main.watt"),
    );
    let lib = include_str!("../examples/link/lib/math.watt");
    put(&p, "lib/math.watt", lib);
    let pass = "PASS test_main (1)\n";
    // The shell allows 32 launches. Sixteen tests fit only when each
    // command starts one compiler and one isolated test runner.
    assert_eq!(
        script(&p, &"test src/main.watt\n".repeat(16), 0),
        pass.repeat(16)
    );
    assert!(!files.join("out.wasm").exists() && !files.join("tests.wasm").exists());
    assert_eq!(
        script(&p,"cd src\ntest main.watt prod.wasm suite.wasm --report log.json\ntest --emit-wasm main.watt -o cases.wasm --report saved.json\ntest --target prod.wasm cases.wasm\n",0),
        pass.repeat(2)
    );
    for (a, b) in [("suite.wasm", "cases.wasm"), ("log.json", "saved.json")] {
        assert_eq!(
            p.read(&format!("dev/files/src/{a}")),
            p.read(&format!("dev/files/src/{b}"))
        );
    }
    let original = p.read("dev/files/src/prod.wasm");
    shell(&p, &["build", "src/main.watt", "reference.wasm"], 0);
    assert_eq!(original, p.read("dev/files/reference.wasm"));
    for args in [
        vec!["test", "src/main.watt", "lib/math.watt", "new.wasm"],
        vec![
            "test",
            "src/main.watt",
            "src/prod.wasm",
            "new.wasm",
            "/home/src/prod.wasm",
        ],
        vec!["test", "src/main.watt", "src/prod.wasm", "./src/prod.wasm"],
        vec![
            "test",
            "--emit-wasm",
            "src/main.watt",
            "-o",
            "new.wasm",
            "--report",
            "lib/math.watt",
        ],
        vec![
            "test",
            "src/main.watt",
            "--emit-wasm",
            "-o",
            "new.wasm",
            "-o",
            "again.wasm",
        ],
        vec![
            "test",
            "src/main.watt",
            "--target",
            "src/prod.wasm",
            "--emit-wasm",
        ],
        vec!["test", "--emit-wasm", "src/main.watt"],
        vec![
            "test",
            "--emit-wasm",
            "src/main.watt",
            "-o",
            "new.wasm",
            "--report",
            "a.json",
            "--report",
            "b.json",
        ],
        vec!["test", "src/suite.wasm", "--target", "missing.wasm"],
    ] {
        shell(&p, &args, 2);
        assert_eq!(p.read("dev/files/lib/math.watt"), lib.as_bytes());
        assert_eq!(p.read("dev/files/src/prod.wasm"), original);
        assert!(!files.join("new.wasm").exists());
    }
}

#[test]
fn try_a_modified_compiler_without_replacing_the_workspace_tools() {
    let p = workspace("private-compiler", true);
    let code = include_str!("../bootstrap/compiler.watt").replace(
        "invalid or unsupported source near byte",
        "custom compiler at byte",
    );
    put(&p, "next.watt", &code);
    put(
        &p,
        "main.watt",
        include_str!("../examples/square/square.watt"),
    );
    put(&p, "bad.watt", "(broken)");
    let before = std::fs::read(p.0.join("dev/files/compiler.wasm")).unwrap();
    let log=script(&p,"build next.watt next.wasm\n--compiler next.wasm build next.watt copy.wasm\n--compiler next.wasm test main.watt\n--compiler next.wasm run main.watt square 3\n--compiler next.wasm test main.watt prod.wasm suite.wasm report.json\n",0);
    assert!(log.contains("PASS test_square") && log.contains("9\n"));
    let files = p.0.join("dev/files");
    assert_eq!(
        std::fs::read(files.join("next.wasm")).unwrap(),
        std::fs::read(files.join("copy.wasm")).unwrap()
    );
    assert!(files.join("report.json").is_file());
    shell(
        &p,
        &[
            "--compiler",
            "next.wasm",
            "test",
            "--emit-wasm",
            "main.watt",
            "-o",
            "saved.wasm",
            "--report",
            "saved.json",
        ],
        0,
    );
    assert_eq!(
        p.read("dev/files/saved.wasm"),
        p.read("dev/files/suite.wasm")
    );
    for (target, suite, report) in [
        ("compiler.wasm", "cases.wasm", "a.json"),
        ("next.wasm", "cases.wasm", "a.json"),
        ("app.wasm", "compiler.wasm", "a.json"),
        ("app.wasm", "./app.wasm", "a.json"),
        ("app.wasm", "cases.wasm", "main.watt"),
    ] {
        shell(
            &p,
            &[
                "--compiler",
                "next.wasm",
                "test",
                "main.watt",
                target,
                suite,
                report,
            ],
            2,
        );
    }
    assert!(!files.join("cases.wasm").exists());
    assert!(!files.join("out.wasm").exists());
    assert!(
        shell(&p, &["--compiler", "next.wasm", "check", "bad.watt"], 2).contains("custom compiler")
    );
    assert!(!shell(&p, &["check", "bad.watt"], 2).contains("custom compiler"));
    for dest in ["next.wasm", "compiler.wasm", "main.watt", "../x.wasm"] {
        shell(
            &p,
            &["--compiler", "next.wasm", "build", "main.watt", dest],
            2,
        );
    }
    assert_eq!(std::fs::read(files.join("compiler.wasm")).unwrap(), before);
    command(
        &p,
        "noop",
        r#"(module (memory (export "memory") 1) (func (export "_start")))"#,
    );
    shell(
        &p,
        &["--compiler", "noop.wasm", "build", "main.watt", "prod.wasm"],
        2,
    );
    shell(&p, &["--compiler", "shell.wasm", "check", "main.watt"], 2);
}

#[test]
fn guest_library_matches_reference_and_rolls_back_a_late_conflict() {
    let p = workspace("catalog", true);
    for args in [
        vec!["library", "orgs"],
        vec!["library", "projects"],
        vec!["library", "projects", "watt"],
        vec!["library", "projects", "another"],
        vec!["library", "list"],
        vec!["library", "list", "BOOTSTRAP"],
        vec!["library", "search", "i32.MUL"],
        vec!["library", "search", "HÖYRY"],
        vec!["library", "search", "Λ"],
        vec!["library", "search", "a query with spaces"],
        vec!["library", "show", "watt/bootstrap/library.watt"],
        vec!["library", "show", "watt/bootstrap/compiler.watt"],
        vec!["library", "export"],
    ] {
        assert_eq!(shell(&p, &args, 0), p.cli(&args, 0), "{args:?}");
    }
    let file = "watt/examples/link/src/main.watt";
    let args = ["library", "install", file, "--disk", "/home"];
    assert_eq!(
        shell(&p, &args, 0),
        format!("Installed 1 file(s) under {file}\n")
    );
    assert_eq!(
        shell(&p, &["cat", file], 0),
        p.cli(&["library", "show", file], 0)
    );
    shell(&p, &["library", "install", "watt/examples/link/"], 2);
    assert!(!p
        .0
        .join("dev/files/watt/examples/link/lib/math.watt")
        .exists());
    for name in [
        "watt",
        "watt/",
        "watt/examples/lin",
        "../x",
        "watt/examples/link/src/main.watt/",
    ] {
        shell(&p, &["library", "install", name], 2);
    }
    assert_eq!(
        script(
            &p,
            "mkdir sub\ncd sub\nlibrary install watt/bootstrap\npwd\n",
            0
        ),
        "Installed 7 file(s) under watt/bootstrap\n/home/sub\n"
    );
    assert_eq!(
        shell(&p, &["cat", "/home/watt/bootstrap/source.watt"], 0),
        include_str!("../bootstrap/source.watt")
    );
    // Replacing a tool cannot grant it extra rights to the mounted disk.
    let original = include_str!("../bootstrap/library.watt");
    for (flags, rights) in [(0, 2), (9, 64), (5, 66)] {
        let changed = original.replace(
            "(i32.const 5) (i64.const 64)",
            &format!("(i32.const {flags}) (i64.const {rights})"),
        );
        command(&p, "library", &changed);
        let err = shell(&p, &["library", "install", file], 2);
        assert!(
            err.contains("destination exists or cannot be created"),
            "{err}"
        );
        assert_eq!(
            shell(&p, &["cat", file], 0),
            p.cli(&["library", "show", file], 0)
        );
    }
    let changed = original.replace(
        "(global.get $path) (local.get $length)\n        (i32.const 5)",
        "(i32.const 4096) (i32.const 4)\n        (i32.const 5)",
    );
    command(&p, "library", &changed);
    let err = shell(
        &p,
        &["library", "install", "watt/examples/link/lib/math.watt"],
        2,
    );
    assert!(
        err.contains("destination exists or cannot be created"),
        "{err}"
    );
    assert!(!p.0.join("dev/files/orgs").exists());
}

#[test]
fn guest_lint_matches_native_local_indices_columns_and_block_order() {
    let p = workspace("guest-lint", true);
    // $Aa and $B@ land in the same bucket. Clearing $Aa in the first
    // function must not mark the second declaration as used.
    let source = r#"(module
  (type $T (func (param i32 i32)))
  (func $a (type $T) (local i32 i32)
    (local $Aa i32) (local $B@ i32) (local $unused i32)
    block
      local.get 0x0_4 drop
      local.get (; comment ;) $B@ drop
    end)
  (func $b (local $Aa i32) (; λ🎵 ;) (local $B@ i32)
    (drop (local.tee $B@ (i32.const 1)))
    ;; local.get $Aa
    (block i32.const 2 i32.const 0 i32.add drop)
    (block i32.const 1 i32.const 0 i32.add drop)
    i32.const 6 i32.const 0 i32.add drop))
"#;
    let numbered = source
        .replace("(type $T)", "(type 0)")
        .replace('\n', "\r\n");
    let generic = "(module
      (generic $g (param $T scalar)
        (func $g (param $T $T) (local $T $T) (local $left i32) (local $right i32)
          local.get 4 drop))
      (specialize $a $g i32))";
    let typed = "(module (alias $A i32) (distinct $B i32)
      (func (param $A $A) (local $B) (local $A $B) (local $left i32) (local $right i32)
        local.get 5 drop))";
    for code in [
        source,
        &numbered,
        generic,
        typed,
        "(module (func (param $a i32) (param i32 i32) (local $a1 i32) (local $a2 i32) local.get 3 drop local.get $a drop))",
        "(module (func (local $z i32) (local $zz i32) (local.set $zz (i32.const 5))))",
        "(module (func (local $z i32) (local $zz i32) (local.set $z (i32.const 5))))",
    ] {
        p.put("main.watt", code);
        put(&p, "main.watt", code);
        let expected = p.cli(&["lint", "main.watt", "--strict"], 1);
        assert!(expected.contains("UNUSED_LOCAL"), "{expected}");
        if code == typed || code == generic {
            assert_eq!(expected.lines().count(), 1);
            assert!(expected.ends_with("Unused local $right\n"), "{expected}");
        }
        assert_eq!(shell(&p, &["lint", "--strict", "main.watt"], 1), expected, "{code}");
    }
    let expected = p.cli(&["lint", "main.watt", "--strict"], 1);
    assert_eq!(shell(&p, &["lint", "--strict"], 1), expected);
    assert_eq!(shell(&p, &["lint", "main.watt", "--strict"], 1), expected);
    assert_eq!(
        shell(&p, &["lint", "--style", "main.watt", "--strict"], 1),
        p.cli(&["lint", "--style", "--strict", "main.watt"], 1)
    );
    shell(&p, &["fmt", "--write", "main.watt"], 0);
    shell(&p, &["fmt", "--check"], 0);
    shell(&p, &["lint", "main.watt", "other.watt"], 2);
    shell(&p, &["lint", "--strict", "--style", "--strict"], 2);
    shell(&p, &["fmt", "--check", "--write", "main.watt"], 2);
}

#[test]
fn guest_help_resolves_before_running_a_command() {
    let p = workspace("guest-help", false);
    let version = p.cli(&["--version"], 0);
    assert_eq!(shell(&p, &["watt", "-V"], 0), version);
    assert_eq!(script(&p, "watt --version\n", 0), version);
    let build = shell(&p, &["help", "build"], 0);
    assert!(build.starts_with("Usage\n  watt build ") && build.contains("Example"));
    assert_eq!(
        script(&p, "build missing.watt -o out.wasm --help\n", 0),
        build
    );
    assert_eq!(
        shell(&p, &["--compiler", "absent.wasm", "build", "-h"], 0),
        build
    );
    assert_eq!(shell(&p, &["-h", "build"], 0), build);
    let disk = shell(&p, &["help", "disk", "cat"], 0);
    assert!(disk.contains("watt disk cat [DISK] FILE"));
    assert_eq!(script(&p, "disk cat --help\n", 0), disk);
    assert!(shell(&p, &["disk", "snapshot", "--help"], 0).contains("saved WAT"));
    assert!(shell(&p, &["disk", "lsit"], 2).contains("Did you mean 'watt disk list'?"));
    assert!(shell(&p, &["help", "buidl"], 2).contains("Did you mean 'watt build'?"));
    assert!(shell(&p, &["buiLd"], 2).contains("Did you mean 'watt build'?"));
    assert!(shell(&p, &["unknown", "-h"], 2).contains("Unknown command"));
    assert!(!shell(&p, &["exec", "absent.wasm", "--", "--help"], 2).contains("Usage"));
    assert!(!p.cli(&["disk", "list", "dev"], 0).contains("out.wasm"));
}

#[test]
fn guest_docs_check_signatures_and_match_native_output_without_edits() {
    let p = workspace("guest-doc", false);
    let source = include_str!("doc-comments.txt").replace('\n', "\r\n");
    p.put("main.watt", &source);
    put(&p, "main.watt", &source);
    for (args, status) in [
        (vec!["doc", "main.watt"], 0),
        (
            vec!["doc", "--strict", "main.watt", "--format", "markdown"],
            1,
        ),
        (vec!["doc", "--format", "tasks", "main.watt"], 0),
        (
            vec!["lint", "--format", "tasks", "main.watt", "--strict"],
            1,
        ),
        (vec!["lint", "main.watt", "--strict"], 1),
    ] {
        let expected = p.cli(&args, status);
        assert!(expected.contains("UNKNOWN_DOC_PARAM") && expected.contains("DOC_RETURN_TYPE"));
        assert_eq!(shell(&p, &args, status), expected, "{args:?}");
    }
    shell(&p, &["doc", "--format"], 2);
    shell(&p, &["doc", "--format", "tasks", "--format", "markdown"], 2);
    shell(&p, &["doc", "--write"], 2);
    assert_eq!(shell(&p, &["cat", "main.watt"], 0), source);
    let valid = include_str!("../examples/source/docs.watt");
    p.put("main.watt", valid);
    put(&p, "main.watt", valid);
    assert_eq!(
        shell(&p, &["doc", "--strict"], 0),
        p.cli(&["doc", "main.watt", "--strict"], 0)
    );
    put(&p, "broken.watt", "(module (func unknown.op))");
    shell(&p, &["doc", "broken.watt"], 2);
}

#[test]
fn standalone_suites_use_the_selected_implementation_without_changing_inputs() {
    let p = workspace("standalone", true);
    let suite = include_str!("../examples/agent/checks.watt");
    let source = include_str!("../examples/agent/math.watt");
    put(&p, "cases/checks.watt", suite);
    put(&p, "lib/math.watt", source);
    put(&p, "wrong.watt", &source.replace("i32.add", "i32.sub"));
    let pass = "PASS test_add (1)\nPASS test_add#2 (1)\n";
    assert_eq!(
        script(&p, "cd cases\ntest checks.watt --impl ../lib/math.watt\ntest --emit-wasm checks.watt -o out.wasm --report cases.json\nbuild ../lib/math.watt tests.wasm\n", 0),
        pass
    );
    let report: serde_json::Value =
        serde_json::from_slice(&p.read("dev/files/cases/cases.json")).unwrap();
    assert_eq!(
        report["tests"][0]["span"]["start"],
        suite.find("(test $add").unwrap()
    );
    assert_eq!(report["tests"][1]["args"], serde_json::json!([-1, 1]));
    assert_eq!(report["tests"][1]["id"], "test_add#2");
    let binaries = || {
        [
            p.read("dev/files/cases/out.wasm"),
            p.read("dev/files/cases/tests.wasm"),
        ]
    };
    let saved = binaries();
    assert_eq!(
        script(&p, "cd cases\ntest /home/cases/out.wasm --target ../lib/math.watt\ntest checks.watt --target ./tests.wasm\ntest out.wasm --target tests.wasm\n--compiler /home/compiler.wasm test checks.watt --target tests.wasm\n", 0),
        pass.repeat(4)
    );
    assert!(shell(
        &p,
        &["test", "cases/checks.watt", "--impl", "wrong.watt"],
        1
    )
    .contains("FAIL test_add"));
    assert!(script(
        &p,
        "check wrong.watt\ntest cases/checks.watt --target out.wasm\n",
        2
    )
    .contains("out.wasm"));
    for args in [
        vec![
            "test",
            "cases/checks.watt",
            "--impl",
            "wrong.watt",
            "--target",
            "lib/math.watt",
        ],
        vec!["test", "cases/checks.watt", "new.wasm", "cases/out.wasm"],
        vec!["test", "cases/checks.watt", "--impl", "cases/checks.watt"],
    ] {
        shell(&p, &args, 2);
    }
    assert_eq!(saved, binaries());
    assert!(!p.0.join("dev/files/new.wasm").exists());
    assert_eq!(p.read("dev/files/cases/checks.watt"), suite.as_bytes());
}

#[test]
fn interleaved_external_cases_keep_their_own_signature_ordinal_and_import_index() {
    let p = workspace("interleaved", true);
    let suite = "(interface $I (func $twice (param $v i64) (result i64)) (func $zero (result i32)) (func $unused))
        (test-suite $T (target $I)
          (test $twice (args 6) (expect 12))
          (test $zero (args) (expect 0))
          (test $twice (args -1) (expect -2)))";
    let source = r#"(module (func (export "zero") (result i32) i32.const 0)
      (func (export "twice") (param i64) (result i64) local.get 0 local.get 0 i64.add)
      (func (export "unused")))"#;
    put(&p, "checks.watt", suite);
    put(&p, "math.watt", source);
    let log = shell(&p, &["test", "checks.watt", "--target", "math.watt"], 0);
    for name in ["test_twice (1)", "test_zero (1)", "test_twice#2 (1)"] {
        assert!(log.contains(name), "{log}");
    }
    for bad in [
        source.replace("unused", "absent"),
        source.replace("i64", "i32"),
    ] {
        put(&p, "math.watt", &bad);
        shell(&p, &["test", "checks.watt", "--impl", "math.watt"], 2);
    }
}

#[test]
fn combined_suites_match_native_names_spans_and_replay_without_publishing_inputs() {
    let p = workspace("merged", true);
    let source = r#"(module
      (func (export "add") (param i32 i32) (result i32)
        (test (args 4 5) (expect 9))
        (test (args 0xffff_ffff 1) (expect 0))
        local.get 0 local.get 1 i32.add)
      (func (export "other") (result i64) i64.const -1))"#;
    let suite = include_str!("../examples/agent/checks.watt")
        .replace(
            "interface $Math",
            "interface $Math (func $other (result i64))",
        )
        .replace(
            "(target $Math)",
            "(target $Math) (test $other (args) (expect -1))",
        );
    for (name, text) in [("src/main.watt", source), ("spec/cases.watt", &suite)] {
        put(&p, name, text);
        p.put(name, text);
    }
    let reference = p.cli(
        &[
            "test",
            "src/main.watt",
            "--suite",
            "spec/cases.watt",
            "--report",
            "reference.json",
        ],
        0,
    );
    assert_eq!(reference.matches("PASS test_").count(), 4);
    assert!(reference.contains("test_case_"));
    let cmd = "test --suite ../spec/cases.watt main.watt";
    let log = script(
        &p,
        &format!("cd src\n{cmd}\n{cmd} app.wasm tests.wasm report.json\ntest main.watt\n"),
        0,
    );
    assert_eq!(
        log,
        format!(
            "{}PASS test_add (1)\nPASS test_add#2 (1)\n",
            reference.repeat(2)
        )
    );
    let report: serde_json::Value =
        serde_json::from_slice(&p.read("dev/files/src/report.json")).unwrap();
    let native: serde_json::Value = serde_json::from_slice(&p.read("reference.json")).unwrap();
    for (i, test) in report["tests"].as_array().unwrap().iter().enumerate() {
        let case = &native["tests"][i];
        assert_eq!(test["id"], case["export"]);
        // C0 omits the path for cases in the entry module.
        assert_eq!(
            test["file"],
            case["file"].as_str().unwrap_or("src/main.watt")
        );
        for key in ["span", "target", "args", "expect", "params", "result"] {
            assert_eq!(test[key], case[key], "case {i} {key}");
        }
    }
    let files = || {
        ["app.wasm", "tests.wasm", "report.json"]
            .map(|name| p.read(&format!("dev/files/src/{name}")))
    };
    let original = files();
    let replay = format!(
        "cd src\n\
         --compiler /home/compiler.wasm {cmd} app.wasm tests.wasm report.json\n\
         {cmd} --target app.wasm\n\
         {cmd} --emit-wasm -o saved.wasm --report saved.json\n\
         test saved.wasm --target app.wasm\n\
         build main.watt plain.wasm\n"
    );
    assert_eq!(script(&p, &replay, 0), reference.repeat(3));
    assert_eq!(original, files());
    assert_eq!(original[0], p.read("dev/files/src/plain.wasm"));
    assert_eq!(original[1], p.read("dev/files/src/saved.wasm"));
    assert_eq!(original[2], p.read("dev/files/src/saved.json"));
    for input in [
        "test main.watt --suite ../spec/cases.watt --suite ../spec/cases.watt",
        "test tests.wasm --target app.wasm --suite ../spec/cases.watt",
        "test main.watt --suite ../spec/cases.watt --emit-wasm -o ../spec/cases.watt",
        "test main.watt --suite ../spec/cases.watt --emit-wasm -o tests.wasm --report ../spec/cases.watt",
        "--compiler /home/compiler.wasm test main.watt --suite tests.wasm",
        "test main.watt --suite main.watt",
        "test main.watt --suite",
    ] {
        script(&p, &format!("cd src\n{input}\n"), 2);
        assert_eq!(files(), original);
        assert_eq!(p.read("dev/files/spec/cases.watt"), suite.as_bytes());
    }
    // A real export may itself be named after the fallback case ID.
    let collision = source.replace(
        "(func (export \"other\")",
        r#"(func (export "case_7ed5dc3e54b6db89b73426323b9e738768d4a8b906d9170e9bac435c54a4f8ad")
              (result i32) (test (args) (expect 0)) i32.const 0)
           (func (export "other")"#,
    );
    put(&p, "src/collision.watt", &collision);
    shell(
        &p,
        &["test", "src/collision.watt", "--suite", "spec/cases.watt"],
        2,
    );
    for (bad, expected) in [
        (suite.replace("expect 0", "expect 1"), "conflicting tests"),
        (
            suite.replace("param i32 i32", "param i64 i32"),
            "signature mismatch",
        ),
        (
            suite
                .replace("args 2 3", "args -1 1")
                .replace("expect 5", "expect 0"),
            "duplicate case",
        ),
    ] {
        put(&p, "spec/cases.watt", &bad);
        let message = script(
            &p,
            &format!("cd src\n{cmd} app.wasm tests.wasm report.json\n"),
            2,
        );
        assert!(
            message.contains(expected) && message.contains("spec/cases.watt"),
            "{message}"
        );
        if expected == "conflicting tests" {
            let at = source.find("(test (args 0xffff").unwrap();
            let other = bad.find("(test $add (args -1").unwrap();
            assert!(
                message.contains(&format!("src/main.watt: previous case at byte {at}")),
                "{message}"
            );
            assert!(
                message.contains(&format!(
                    "spec/cases.watt: conflicting tests at byte {other}"
                )),
                "{message}"
            );
        }
        assert_eq!(files(), original);
    }
}

#[test]
fn guest_coverage_matches_native_and_only_publishes_clean_artifacts() {
    let p = workspace("probe", true);
    let code = r#"(module
  ;; Ignore a string escape and nested comments when numbering lines.
  (memory 1) (data (i32.const 0) "\0a")
  (; a
    (; nested ;) ;)
  (global (export "\5f_watt_coverage_4") (mut i32) (i32.const 1))
  (func (export "__wattx_other"))
  (func (export "pick") (param i32) (result i32)
    (test (args 1) (expect 3))
    (if (result i32)
      (local.get 0)
      (then (i32.add
        (global.get 0) (i32.const 2)))
      (else (i32.const 9)))))"#;
    put(&p, "src/main.watt", code);
    p.put("src/main.watt", code);
    let reference = p.cli(&["test", "src/main.watt", "--coverage"], 0);
    assert!(
        reference.contains("PASS coverage 4/5 lines, missing [14]"),
        "{reference}"
    );
    let log=script(&p, "cd src\nbuild main.watt clean.wasm\ntest main.watt --coverage cov0.wasm cov1.wasm report.json\ntest --coverage cov1.wasm --target main.watt\ntest main.watt\n",0);
    assert_eq!(log, format!("{}PASS test_pick (1)\n", reference.repeat(2)));
    assert_eq!(
        p.read("dev/files/src/clean.wasm"),
        p.read("dev/files/src/cov0.wasm")
    );
    assert!(!p.0.join("dev/files/src/cov2.wasm").exists());
    for command in [
        "test main.watt --coverage --coverage",
        "test --coverage --emit-wasm main.watt -o app.wasm",
        "test --coverage cov1.wasm --target cov0.wasm",
    ] {
        script(&p, &format!("cd src\n{command}\n"), 2);
    }
    let math = include_str!("../examples/agent/math.watt");
    let checks = include_str!("../examples/agent/checks.watt");
    put(&p, "math.watt", math);
    put(&p, "checks.watt", checks);
    put(&p, "next.watt", include_str!("../bootstrap/compiler.watt"));
    let log=script(&p,"build next.watt cov0.wasm\n--compiler cov0.wasm test math.watt --coverage --suite checks.watt\n--compiler cov0.wasm test checks.watt --impl math.watt --coverage\n",0);
    assert_eq!(
        log.matches("PASS coverage 1/1 lines, missing []").count(),
        2,
        "{log}"
    );
    let malformed =
        include_str!("../bootstrap/compiler.watt").replace(r"\7f\01\41\00\0b", r"\7f\01\41\02\0b");
    command(&p, "malformed", &malformed);
    let error = shell(
        &p,
        &[
            "--compiler",
            "malformed.wasm",
            "test",
            "src/main.watt",
            "--coverage",
        ],
        2,
    );
    assert!(error.contains("invalid line probe"), "{error}");
    assert!(!p.0.join("dev/files/cov1.wasm").exists());
}

#[test]
fn guest_strip_custom_is_scoped_to_one_validated_build() {
    let p = workspace("strip-custom", true);
    let source = include_str!("strip-custom.wat.txt");
    put(&p, "src/app.watt", source);
    put(
        &p,
        "src/strict.watt",
        &format!("{source};; @coverage lines >= 1%\n"),
    );
    put(
        &p,
        "src/bad.watt",
        &source.replace(r#"_hint "\01""#, r#"_hint "\02""#),
    );
    command(&p, "bad-tool", include_str!("strip-compiler.wat.txt"));
    let log = script(
        &p,
        concat!(
            "build --strip-custom src/app.watt -o out.wasm\n",
            "run out.wasm\n",
            "build src/app.watt full.wasm\n",
            "--compiler compiler.wasm build src/app.watt scoped.wasm --root src --strip-custom\n",
            "test src/strict.watt app.wasm tests.wasm\n",
        ),
        0,
    );
    assert!(
        log.starts_with("42\nPASS coverage ") && log.ends_with("\nPASS test_main (1)\n"),
        "{log}"
    );
    let read = |file: &str| p.read(&format!("dev/files/{file}"));
    let names = |file: &str| {
        wasmparser::Parser::new(0)
            .parse_all(&read(file))
            .filter_map(|payload| match payload.unwrap() {
                wasmparser::Payload::CustomSection(c) => Some(c.name().to_owned()),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert!(names("out.wasm").is_empty());
    assert_eq!(read("out.wasm"), read("scoped.wasm"));
    assert_eq!(
        names("full.wasm"),
        [
            "tag",
            "metadata.code.branch_hint",
            "watt.tests.v1",
            "name",
            "tag"
        ]
    );
    assert_eq!(read("full.wasm"), read("app.wasm"));
    assert!(names("tests.wasm")
        .iter()
        .any(|name| name == "watt.tests.v1"));
    let before = read("out.wasm");
    let revision = p.read("dev/.watt-disk");
    for (raw, expected) in [
        (
            "build src/bad.watt out.wasm --strip-custom",
            "invalid branch hint",
        ),
        (
            "--compiler bad-tool.wasm build src/app.watt --strip-custom -o out.wasm",
            "offset 2 at byte 58 is not an instruction boundary",
        ),
        ("build src/app.watt --strip-custom --strip-custom", "usage"),
    ] {
        let error = script(&p, &format!("{raw}\n"), 2);
        assert!(error.contains(expected), "{error}");
        assert_eq!(read("out.wasm"), before);
        assert_eq!(p.read("dev/.watt-disk"), revision);
    }
}

#[test]
fn guest_source_pairs_keep_user_sections_out_of_coverage_policy() {
    let p = workspace("policy-origin", true);
    let source = r#"(module
  FIELD
  (func (export "main") (result i32)
    (test (args) (expect 42))
    i32.const 42)
  (func (export "unused") (result i32)
    i32.const 13))
"#;
    let json = r#"{"effects":{},"traps":{},"samples":{},"minimum":100}"#;
    let field = |bytes: &str| format!(r#"(@custom "watt.tests.v1" "{bytes}")"#);
    let named = source.replace("FIELD", &field(&json.replace('"', r"\22")));
    let opaque = source.replace("FIELD", &field(r"\ff"));
    put(&p, "plain.watt", &source.replace("FIELD", ""));
    put(&p, "named.watt", &named);
    put(&p, "opaque.watt", &opaque);
    put(
        &p,
        "strict.watt",
        &format!("{opaque};; @coverage lines >= 100%\n"),
    );
    let pass = "PASS test_main (1)\n";
    for path in ["plain.watt", "named.watt", "opaque.watt"] {
        assert_eq!(shell(&p, &["test", path], 0), pass);
    }

    // An explicit compiler and cover step move a published pair into
    // scratch. The real suite still owns the only applicable threshold.
    let log = script(
        &p,
        "--compiler /home/compiler.wasm test named.watt --coverage app.wasm cases.wasm\nrun app.wasm\n",
        0,
    );
    assert_eq!(
        log,
        format!("PASS coverage 1/2 lines, missing [7]\n{pass}42\n")
    );
    let app = p.read("dev/files/app.wasm");
    let cases = p.read("dev/files/cases.wasm");
    assert!(app
        .windows(json.len())
        .any(|bytes| bytes == json.as_bytes()));

    // Once saved, this exact binary no longer carries an origin proof.
    let replay = shell(&p, &["test", "cases.wasm", "--target", "app.wasm"], 2);
    assert!(
        replay.contains("ambiguous watt.tests.v1 in saved target"),
        "{replay}"
    );
    let strict = shell(&p, &["test", "strict.watt", "app.wasm", "cases.wasm"], 1);
    assert_eq!(
        strict,
        format!("FAIL coverage 1/2 lines, missing [7]\n{pass}")
    );
    assert_eq!(p.read("dev/files/app.wasm"), app);
    assert_eq!(p.read("dev/files/cases.wasm"), cases);
}

#[test]
fn guest_preserves_the_strictest_coverage_policy_through_replay() {
    let p = workspace("policy", true);
    let source = include_str!("../examples/contracts/clamp.watt");
    let extra = include_str!("../examples/contracts/clamp-tests.watt");
    for (name, code) in [
        ("src/clamp.watt", source.to_owned()),
        ("src/loose.watt", source.replace("100%", "66%")),
        ("src/zero.watt", source.replace("100%", "0%")),
        ("src/extra.watt", extra.to_owned()),
        (
            "src/strict.watt",
            format!("{extra}\n;; @coverage lines >= 67%"),
        ),
    ] {
        put(&p, name, &code);
    }
    let run = |cmd: &str, status| script(&p, &format!("cd src\n{cmd}\n"), status);
    let failed = run("test clamp.watt app.wasm tests.wasm", 1);
    assert!(
        failed.contains("FAIL coverage 2/3 lines, missing [7]"),
        "{failed}"
    );
    assert!(!p.0.join("dev/files/src/tests.wasm").exists());
    for name in ["loose", "zero"] {
        assert!(run(&format!("test {name}.watt"), 0).contains("PASS coverage 2/3"));
    }
    run(
        "test --emit-wasm clamp.watt -o cases.wasm --report policy.json",
        0,
    );
    let report: serde_json::Value =
        serde_json::from_slice(&p.read("dev/files/src/policy.json")).unwrap();
    assert_eq!(report["minimum"], 100);
    let mut invalid = p.read("dev/files/src/cases.wasm");
    *invalid.iter_mut().rev().nth(1).unwrap() = b'1';
    std::fs::write(p.0.join("dev/files/src/invalid.wasm"), invalid).unwrap();
    assert!(run("test invalid.wasm --target loose.watt", 2).contains("invalid coverage minimum"));
    assert_eq!(failed, run("test cases.wasm --target loose.watt", 1));
    assert_eq!(
        failed,
        run("test cases.wasm --impl loose.watt --coverage", 1)
    );
    assert!(run("test extra.watt --impl clamp.watt", 1).contains("FAIL coverage 2/3"));
    assert!(run("test strict.watt --impl loose.watt", 1).contains("FAIL coverage 2/3"));
    let ok = run(
        "test zero.watt --suite strict.watt app.wasm all.wasm ok.json",
        0,
    );
    assert!(ok.contains("PASS coverage 3/3"), "{ok}");
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&p.read("dev/files/src/ok.json")).unwrap()
            ["minimum"],
        67
    );
    assert!(run("test cases.wasm --target app.wasm", 2).contains("required coverage unavailable"));
    assert!(p
        .cli(
            &[
                "test",
                "dev/files/src/cases.wasm",
                "--target",
                "dev/files/src/loose.watt"
            ],
            1
        )
        .contains("FAIL coverage 2/3"));
    command(&p, "next", include_str!("../bootstrap/compiler.watt"));
    assert_eq!(failed, run("--compiler ../next.wasm test clamp.watt", 1));
    assert!(run(
        "--compiler ../next.wasm test extra.watt --impl clamp.watt",
        1
    )
    .contains("FAIL coverage 2/3"));
    for tag in [
        "@coverage",
        "@coverage lines >= 101%",
        "@coverage lines >= 1% trailing",
        "@coverage lines >= 2%\n;; @coverage lines >= 2%",
    ] {
        put(
            &p,
            "src/invalid.watt",
            &source.replace("@coverage lines >= 100%", tag),
        );
        assert!(run("test invalid.watt", 2).contains("coverage"));
    }
}

#[test]
fn guest_numeric_suites_match_native_traps_names_and_float_bits() {
    let p = workspace("numeric-cases", true);
    let source = include_str!("../examples/contracts/numbers.watt");
    p.put("numbers.watt", source);
    put(&p, "numbers.watt", source);
    let reference = p.cli(
        &[
            "test",
            "numbers.watt",
            "--coverage",
            "--report",
            "native.json",
        ],
        0,
    );
    let log=script(&p,"test numbers.watt --coverage app.wasm tests.wasm report.json\ntest tests.wasm --target numbers.watt --coverage\n",0);
    assert_eq!(log, reference.repeat(2));
    let native: serde_json::Value = serde_json::from_slice(&p.read("native.json")).unwrap();
    let guest: serde_json::Value =
        serde_json::from_slice(&p.read("dev/files/report.json")).unwrap();
    for (i, t) in guest["tests"].as_array().unwrap().iter().enumerate() {
        let c = &native["tests"][i];
        assert_eq!(t["id"], c["export"]);
        for k in ["span", "params", "result", "args", "expect", "trap"] {
            assert_eq!(t[k], c[k], "case {i} {k}");
        }
    }
    assert_eq!(
        p.cli(
            &[
                "test",
                "dev/files/tests.wasm",
                "--target",
                "numbers.watt",
                "--coverage"
            ],
            0
        ),
        reference
    );
    p.cli(
        &["test", "numbers.watt", "--emit-wasm", "-o", "native.wasm"],
        0,
    );
    p.cli(&["disk", "put", "dev", "from-c0.wasm", "native.wasm"], 0);
    assert_eq!(
        script(
            &p,
            "test from-c0.wasm --target numbers.watt --coverage\n",
            0
        ),
        reference
    );
    let labels = r#"(module (func (export "f@#%") (param f32) (result f32)
        (test $x@#% (args -0.0) (expect -0.0))
        (test $repeat (args -0.0) (expect -0.0))
        (test (args +0.0) (expect +0.0))
        local.get 0))"#;
    put(&p, "names.watt", labels);
    p.put("names.watt", labels);
    let reference = p.cli(&["test", "names.watt"], 0);
    assert!(reference.contains("test_f%40%23%25@x%40#%25"));
    assert!(reference.contains("test_f%40%23%25#3"));
    assert_eq!(shell(&p, &["test", "names.watt"], 0), reference);
    let external = r#"(interface $N (func $div (param i32 i32) (result i32)) (func $f (param f32) (result f32)))
        (test-suite $T (target $N)
          (test $div $zero (args 8 0) (expect (trap integer-divide-by-zero)))
          (test $div (args 6 2) (expect 3))
          (test $f $subnormal (args 0x1p-149) (expect 0x1p-149))
          (test $f (args -inf) (expect -inf)))"#;
    put(&p, "external.watt", external);
    p.put("external.watt", external);
    for cmd in [
        ["test", "numbers.watt", "--suite", "external.watt"],
        ["test", "external.watt", "--impl", "numbers.watt"],
    ] {
        assert_eq!(shell(&p, &cmd, 0), p.cli(&cmd, 0));
    }
    for bad in [
        external.replace("8 0", "9 0"),
        external.replace("integer-divide-by-zero", "integer-overflow"),
        external.replace("integer-divide-by-zero", "fuel"),
    ] {
        put(&p, "bad.watt", &bad);
        shell(&p, &["test", "numbers.watt", "--suite", "bad.watt"], 2);
    }
    for (wrong, expected, status) in [
        (
            source.replace("(expect -0.0)", "(expect 0.0)"),
            "FAIL test_f (0)",
            1,
        ),
        (
            source.replace("(args -nan)", "(args inf)"),
            "FAIL test_g#2 (0)",
            1,
        ),
        (
            source.replace("(args 8 0)", "(args 8 1)"),
            "FAIL test_div@zero (0)",
            1,
        ),
        (
            source.replace("integer-divide-by-zero", "unreachable"),
            "unexpected trap",
            2,
        ),
        (source.replace("$overflow", "$zero"), "duplicate case", 2),
    ] {
        put(&p, "bad.watt", &wrong);
        let log = shell(&p, &["test", "bad.watt", "wrong.wasm", "bad.wasm"], status);
        assert!(log.contains(expected), "{log}");
        assert!(!p.0.join("dev/files/bad.wasm").exists());
    }
    let typed = include_str!("../examples/types/branches.watt").replace(
        "test (args 42)",
        "test $one (args 42) (expect 42)) (test $two (args 42)",
    );
    p.put("typed.watt", &typed);
    put(&p, "typed.watt", &typed);
    let reference = p.cli(&["test", "typed.watt"], 0);
    assert!(reference.contains("test_choose@two"));
    assert_eq!(shell(&p, &["test", "typed.watt"], 0), reference);
}

#[test]
fn repl_preserves_quoted_names_and_comment_boundaries() {
    use serde_json::Value;
    let p = workspace("repl-lexing", true);
    let cases: Vec<(String, Value)> = serde_json::from_str(include_str!("repl.json")).unwrap();
    let lines = cases
        .iter()
        .map(|(line, _)| line.as_str())
        .collect::<Vec<_>>()
        .join("\r\n");
    let input = format!("{lines}\r\n:quit  \r\n");
    let before = p.cli(&["disk", "snapshot", "dev"], 0);
    for output in [
        with_input(&p, &["repl"], &input, 0),
        session(&p, &["repl"], &input, 0),
    ] {
        assert_eq!(output.lines().count(), cases.len(), "{output}");
        for ((expr, expected), line) in cases.iter().zip(output.lines()) {
            let row: Value = serde_json::from_str(line).unwrap();
            match expected {
                Value::Null => assert_eq!(row["kind"], "diagnostic", "{expr}: {row}"),
                Value::String(_) => assert_eq!(&row["type"], expected, "{expr}: {row}"),
                _ => assert_eq!(&row["value"], expected, "{expr}: {row}"),
            }
        }
    }
    let cli = |expr| shell(&p, &["repl", expr], 0);
    assert!(cli("i32.const 5 ;; ok\n) (func $other").contains("diagnostic"));
    assert!(cli("i32.const 3 ;; ok\r) (func $other").contains("diagnostic"));
    assert_eq!(
        script(&p, &format!("watt repl {}\n", cases[3].0), 0),
        cli(&cases[3].0)
    );
    assert_eq!(p.cli(&["disk", "snapshot", "dev"], 0), before);
}

#[test]
fn guest_repl_is_typed_bounded_and_disposable() {
    let p = workspace("repl", false);
    put(&p, "expr.watt", "do not replace");
    put(&p, "result.wasm", "do not load");
    let before = std::fs::read(p.0.join("dev")).unwrap();
    let input = "(i32.add (i32.const 5) (i32.const 3))
i64 i64.const -1
f32 f32.const 0.5
f64 f64.const 2
:check i64 unreachable
unreachable
(loop br 0) unreachable
i64.const 3
i32.const 0
i32.const 1) (func $hidden
:quit
mkdir forbidden
";
    let output = session(&p, &["repl"], input, 0);
    let rows = output
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(rows.len(), 10, "{output}");
    for (row, kind) in rows.iter().zip([
        "value",
        "value",
        "value",
        "value",
        "type",
        "trap",
        "budget",
        "diagnostic",
        "value",
        "diagnostic",
    ]) {
        assert_eq!(row["kind"], kind, "{output}");
    }
    assert_eq!(rows[0]["value"], 8);
    assert_eq!(rows[1]["value"], -1);
    assert_eq!(rows[2]["value"], 0.5);
    assert_eq!(rows[3]["value"], 2.0);
    assert_eq!(rows[4]["type"], "i64");
    assert_eq!(rows[8]["value"], 0);
    assert_eq!(
        shell(&p, &["repl", "i32.const", "0"], 0),
        format!("{}\n", rows[8])
    );
    assert_eq!(
        script(&p, "repl\n:check i64 unreachable\n:quit\npwd\n", 0),
        format!("{}\n/home\n", rows[4])
    );
    assert_eq!(std::fs::read(p.0.join("dev")).unwrap(), before);
}

#[test]
fn shared_source_snapshots_match_native_fields_revisions_and_diagnostics() {
    let p = workspace("snapshots", false);
    let json = |text: &str| serde_json::from_str::<serde_json::Value>(text).unwrap();
    let source = include_str!("doc-comments.txt").replace('\n', "\r\n");
    let rhs = r#"(select (export "again") (descendant (op i32.add)) (operand 1) (where (op i32.const) (value 0)))"#;
    let lhs = r#"(select (export "a") (descendant (op i32.add)) (operand 0) (where (op i32.const) (value 5)))"#;
    let sample = r#"(module $sample
  ;; Square "a" or add a constant.
  (func $f (export "a") (param $x i32) (result i32) (local $unused i32)
    (test (args 3) (expect 8))
    i32.const 5 i32.const 0 i32.add local.get $x i32.add)
  (export "again" (func 0x0)))"#;
    for (name, code) in [("comments.watt", source.as_str()), ("sample.watt", sample)] {
        put(&p, name, code);
        p.put(name, code);
    }
    let padded = rhs.replace("operand 1", "operand +001");
    let invalid = rhs.replace("operand 1", "operand 0x1");
    let before = p.read("dev");
    for (args, status) in [
        (vec!["doc", "--json", "comments.watt", "--strict"], 1),
        (
            vec!["lint", "--format", "json", "sample.watt", "--strict"],
            1,
        ),
        (vec!["query", "sample.watt"], 0),
        (vec!["query", "sample.watt", "--select", lhs], 0),
        (vec!["query", "sample.watt", "--select", &padded], 0),
        (
            vec![
                "query",
                "--format",
                "json",
                "sample.watt",
                "--symbol",
                "again",
                "--select",
                rhs,
            ],
            0,
        ),
        (
            vec![
                "query",
                "--format",
                "json",
                "sample.watt",
                "--symbol",
                "again",
            ],
            0,
        ),
        (vec!["query", "comments.watt", "--symbol", "$$foo"], 0),
        (vec!["query", "--symbol", "a🍕", "comments.watt"], 0),
    ] {
        assert_eq!(
            json(&shell(&p, &args, status)),
            json(&p.cli(&args, status)),
            "{args:?}"
        );
    }
    assert_eq!(
        shell(&p, &["query", "comments.watt", "--format", "source"], 0),
        source
    );
    for args in [
        vec!["query", "sample.watt", "--symbol", "none"],
        vec!["query", "sample.watt", "--select", "bad"],
        vec!["query", "sample.watt", "--select", &invalid],
        vec!["query", "sample.watt", "--select", lhs, "--select", rhs],
        vec!["query", "comments.watt", "--select", rhs],
        vec!["query", "sample.watt", "--symbol", "a", "--symbol", "f"],
        vec!["query", "sample.watt", "--format", "markdown"],
        vec!["doc", "sample.watt", "--json", "--format", "tasks"],
        vec!["lint", "sample.watt", "--style", "--json", "--json"],
    ] {
        shell(&p, &args, 2);
    }
    assert_eq!(p.read("dev"), before);
}

#[test]
fn repl_doc_reads_only_the_supplied_line_and_recovers_after_bad_input() {
    let p = workspace("repl-doc", true);
    let src = r#"(module $m  (func $go (export "read  me") (result i32) i32.const 17))"#;
    p.put("repl", src);
    put(&p, "repl", "unchanged");
    let expected: serde_json::Value = serde_json::from_str(&p.cli(&["query", "repl"], 0)).unwrap();
    let output = script(
        &p,
        &format!("watt repl :doc {src}\nrepl\n:doc (broken)\n:doc {src}\n:quit\n"),
        0,
    );
    let rows = output
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0], expected);
    assert_eq!(rows[1]["kind"], "diagnostic");
    assert_eq!(rows[2], expected);
    assert_eq!(shell(&p, &["cat", "repl"], 0), "unchanged");
    // A replacement inspector cannot read the next shell command from fd 0.
    command(
        &p,
        "source",
        r#"(module
          (import "wasi_snapshot_preview1" "fd_read" (func $read (param i32 i32 i32 i32) (result i32)))
          (memory (export "memory") 1)
          (func (export "_start")
            (i32.store (i32.const 0) (i32.const 16))
            (i32.store (i32.const 4) (i32.const 1))
            (if (i32.ne (call $read (i32.const 0) (i32.const 0) (i32.const 1) (i32.const 8)) (i32.const 8))
              (then unreachable))))"#,
    );
    assert_eq!(script(&p, "repl :doc (module)\npwd\n", 0), "/home\n");
    // A broken inspector must abort publication of the entire command batch.
    put(&p, "source.wasm", "not a module");
    let error = script(&p, "cp repl partial\nrepl :doc (module)\n", 2);
    assert!(error.contains("invalid WebAssembly"), "{error}");
    assert!(!p.0.join("dev/files/partial").exists());
}

#[test]
fn shared_review_matches_native_without_opening_imports_or_running_code() {
    let p = workspace("review-guest", false);
    let sample = r#";; @coverage lines >= 75%
(module $app
  (; (test (args)) (; hidden ;) ;)
  (import-source "missing\2f\u{1f355}.watt" "dep" (func $dep))
  (func $f (export "a") (export "b") (param i32) (result i32)
    (test (args 1) (expect 3))
    (benchmark "work" (args 1) (expect 3))
    (requires (local.get 0))
    (ensures (i32.const 1))
    (effects pure)
    (property $constant)
    unreachable)
  (generic $T (func $g (test (args) (expect 1)))))
"#;
    let mut reports = Vec::new();
    for code in [
        sample.to_owned(),
        sample
            .replace("expect 3", "expect 8")
            .replace("75%", "0%")
            .replace("effects pure", "effects read")
            .replace('\n', "\r\n"),
        sample.replace("unreachable", "i32.const 1"),
        include_str!("../examples/contracts/percentage-tests.watt").to_owned(),
        include_str!("../examples/measure/square-bench.watt").to_owned(),
    ] {
        put(&p, "main.watt", &code);
        p.put("main.watt", &code);
        let before = p.read("dev");
        let native: serde_json::Value =
            serde_json::from_str(&p.cli(&["review", "main.watt"], 0)).unwrap();
        let guest: serde_json::Value =
            serde_json::from_str(&shell(&p, &["review", "--root", "ignored", "main.watt"], 0))
                .unwrap();
        assert_eq!(guest, native);
        assert_eq!(p.read("dev"), before);
        reports.push(guest);
    }
    assert_eq!(reports[0]["implementation"], reports[1]["implementation"]);
    for key in ["coverage", "tests", "contracts", "workloads"] {
        assert_ne!(reports[0][key], reports[1][key]);
    }
    assert_ne!(reports[0]["implementation"], reports[2]["implementation"]);
    for bad in [
        "(module) ;; @coverage lines >= 9%",
        "(interface $A) (test-suite $B (target $C))",
        "(module (import-source))",
        r#"(module (import-source "\ff"))"#,
        r#"(module (data "\q"))"#,
    ] {
        put(&p, "main.watt", bad);
        p.put("main.watt", bad);
        p.cli(&["review", "main.watt"], 2);
        shell(&p, &["review"], 2);
    }
    shell(&p, &["review", "--root", "a", "--root", "b"], 2);
    shell(&p, &["review", "--json"], 2);
}

#[test]
fn scoped_index_matches_the_reference_and_never_partially_publishes() {
    let p = workspace("index", false);
    for (name, source) in [
        (
            "src/main.watt",
            include_str!("../examples/link/src/main.watt"),
        ),
        (
            "lib/math.watt",
            include_str!("../examples/link/lib/math.watt"),
        ),
        ("checks.watt", include_str!("../examples/agent/checks.watt")),
    ] {
        let path = format!("pkg/{name}");
        p.put(&path, source);
        put(&p, &path, source);
    }
    put(&p, "draft.wat", "(module");
    let before = p.read("dev");
    let list = shell(&p, &["index"], 0);
    assert_eq!(list.lines().count(), 4);
    assert!(list.starts_with("draft.wat  7 bytes  "));
    let args = [
        "index",
        "--root",
        "pkg",
        "src/main.watt",
        "--benchmark",
        "checks.watt",
        "--claims",
        "lib/math.watt",
    ];
    let text = shell(&p, &args, 0);
    assert_eq!(text, p.cli(&args, 0));
    // A caller cannot supply adapter code, Node options or a project script.
    // The real offline adapter must still reject traversal with its own status.
    p.put("agent.cjs", "process.exit(91)");
    p.put("ai.cjs", "process.exit(92)");
    let denied = Command::new(env!("CARGO_BIN_EXE_watt"))
        .current_dir(&p.0)
        .env("NODE_OPTIONS", "--invalid-option")
        .env("WATT_INTERNAL_AGENT", "process.exit(93)")
        .env("WATT_INTERNAL_AI", "process.exit(94)")
        .args(["index", "--root", "pkg", "../checks.watt"])
        .output()
        .unwrap();
    assert_eq!(denied.status.code(), Some(2), "{denied:?}");
    assert!(denied.stdout.is_empty());
    assert!(String::from_utf8(denied.stderr)
        .unwrap()
        .contains("WRITE_DENIED"));
    assert_eq!(
        shell(
            &p,
            &[
                "index",
                "--root=pkg",
                "src/main.watt",
                "--claims=lib/math.watt",
                "--benchmark=checks.watt"
            ],
            0
        ),
        text
    );
    let mut many = vec!["index", "--root=pkg"];
    many.extend(["checks.watt"; 64]);
    assert_eq!(shell(&p, &many, 0).lines().count(), 1);
    many.push("checks.watt");
    shell(&p, &many, 2);
    let spec = text.split_whitespace().next().unwrap();
    let json: serde_json::Value =
        serde_json::from_str(&p.cli(&[args.as_slice(), &["--json"]].concat(), 0)).unwrap();
    let lines = format!(
        "cd pkg\nindex --json src/main.watt {spec} lib/math.watt checks.watt checks.watt\n"
    );
    let actual: serde_json::Value = serde_json::from_str(&script(&p, &lines, 0)).unwrap();
    assert_eq!(actual, json);
    for name in [
        "checks.watt@",
        "checks.watt@bad",
        "../draft.wat",
        "/home/draft.wat",
        "missing.wat",
        "lib",
        "src/main.watt",
    ] {
        let err = shell(&p, &["index", "--root", "pkg", "checks.watt", name], 2);
        assert!(
            !err.contains("checks.watt@") && !err.contains("wasm2-scalar"),
            "{err}"
        );
    }
    assert!(shell(
        &p,
        &["index", "--root", "pkg", spec, "src/main.watt@bad"],
        2
    )
    .contains("PIN_MISMATCH"));
    shell(&p, &["index", "draft.wat"], 2);
    shell(&p, &["index", "--root", "missing"], 2);
    assert_eq!(p.read("dev"), before);
}

#[test]
fn index_discards_failed_record_and_join_snapshots() {
    let p = workspace("index-abort", true);
    put(&p, "a.watt", "(module)");
    put(&p, "big.watt", &" ".repeat(1 << 20));
    assert!(shell(&p, &["index", "big.watt", "a.watt"], 2).contains("exceeds 1 MiB"));
    // A user can replace either pass on a developer disk. Each trap must
    // abort the transaction, including an earlier edit in the same shell.
    for pass in ["index_entry", "index_join"] {
        let source = include_str!("../bootstrap/source.watt");
        let body = source.replacen(
            &format!("(call ${pass}"),
            &format!("unreachable (call ${pass}"),
            1,
        );
        assert_ne!(source, body);
        command(&p, "source", &body);
        let err = script(&p, "cp a.watt b.watt\nindex --json b.watt\n", 2);
        assert!(
            err.contains("command trapped") && !err.contains("wasm2-scalar"),
            "{err}"
        );
        assert!(!p.0.join("dev/b.watt").exists());
    }
}

#[test]
fn guest_benchmark_harness_roundtrips_with_the_native_runner() {
    let p = workspace("guest-bench", true);
    let square = include_str!("../examples/measure/square.watt");
    let suite = include_str!("../examples/measure/square-bench.watt");
    put(&p, "pkg/square.watt", square);
    put(&p, "pkg/suite.watt", suite);
    put(
        &p,
        "pkg/plain.watt",
        &square
            .lines()
            .filter(|line| !line.contains("benchmark"))
            .collect::<Vec<_>>()
            .join("\n"),
    );
    p.put("square.watt", square);
    p.cli(
        &[
            "bench",
            "square.watt",
            "--emit-wasm",
            "-o",
            "reference.wasm",
        ],
        0,
    );
    let reference = p.read("reference.wasm");
    script(&p,"cd pkg\nbench square.watt -o cases.wasm --emit-wasm\nbench --emit-wasm suite.watt -o standalone.wasm\nbench plain.watt --suite suite.watt --emit-wasm -o external.wasm\nbuild square.watt prod.wasm\nbuild plain.watt plain.wasm\ntest square.watt\n",0);
    assert_eq!(
        p.read("dev/files/pkg/prod.wasm"),
        p.read("dev/files/pkg/plain.wasm")
    );
    shell(
        &p,
        &[
            "--compiler",
            "compiler.wasm",
            "bench",
            "pkg/square.watt",
            "--emit-wasm",
            "-o",
            "candidate.wasm",
        ],
        0,
    );
    for path in ["pkg/cases", "pkg/standalone", "pkg/external", "candidate"] {
        assert_eq!(p.read(&format!("dev/files/{path}.wasm")), reference);
    }
    let report: serde_json::Value = serde_json::from_str(&p.cli(
        &[
            "bench",
            "dev/files/pkg/cases.wasm",
            "--target",
            "dev/files/pkg/prod.wasm",
            "--iterations",
            "5",
            "--samples",
            "2",
            "--json",
        ],
        0,
    ))
    .unwrap();
    assert_eq!(report["runtime"][1]["result"], 1849);
    assert_eq!(report["passed"], true);
    // A linked library has a case called "small" too. The entry owns
    // all 32 slots, and the alphabetically first export comes second.
    let mut wide = String::from(
        r#"(module
      (import-source "square.watt" "square" (func $s (param i32) (result i32)))
      (func (export "z") (export "a\09\0d\01\22") (param i32) (result i32)
        (benchmark "small" (args 0xffff_ffff) (range -2147483648 2147483647))
        (benchmark "é\22\\£" (expect -1) (args -1))
    "#,
    );
    for id in 0..30 {
        wide.push_str(&format!(r#"(benchmark "{id:0128}" (args 1))"#));
    }
    wide.push_str(" local.get 0 call $s))");
    p.put("wide.watt", &wide);
    p.cli(&["bench", "wide.watt", "--emit-wasm", "-o", "wide.wasm"], 0);
    put(&p, "pkg/wide.watt", &wide);
    shell(
        &p,
        &["bench", "pkg/wide.watt", "--emit-wasm", "-o", "wide.wasm"],
        0,
    );
    assert_eq!(p.read("wide.wasm"), p.read("dev/files/wide.wasm"));
    put(
        &p,
        "pkg/wide.watt",
        &wide.replace(" local.get", r#"(benchmark "33" (args 1)) local.get"#),
    );
    shell(
        &p,
        &["bench", "pkg/wide.watt", "--emit-wasm", "-o", "wide.wasm"],
        2,
    );
    assert_eq!(p.read("wide.wasm"), p.read("dev/files/wide.wasm"));
    // A non-i32 input is valid for a fixed fixture. Only the original
    // unary i32 case may also request a generated range.
    let fixed = suite.replace("param i32", "param i64");
    put(&p, "fixed.watt", &fixed);
    p.cli(
        &[
            "bench",
            "dev/files/fixed.watt",
            "--emit-wasm",
            "-o",
            "fixed.wasm",
        ],
        0,
    );
    shell(
        &p,
        &["bench", "fixed.watt", "--emit-wasm", "-o", "fixed.wasm"],
        0,
    );
    // A reference result is invalid even with no expect clause. Both
    // compilers must blame the benchmark opening and keep the last output.
    let prior = p.read("fixed.wasm");
    assert_eq!(p.read("dev/files/fixed.wasm"), prior);
    let source =
        r#"(module (func (export "ref") (result funcref) (benchmark "ref" (args)) ref.null func))"#;
    p.put("ref.watt", source);
    put(&p, "ref.watt", source);
    let args = ["bench", "ref.watt", "--emit-wasm", "-o", "fixed.wasm"];
    let at = source.find("(benchmark").unwrap();
    let native = p.cli(&args, 2);
    assert!(
        native.contains(&format!(
            "ref.watt: 1:{}: invalid inline benchmark: unsupported measurement value type funcref",
            at + 1
        )),
        "{native}"
    );
    let guest = shell(&p, &args, 2);
    assert_eq!(
        guest.trim(),
        format!("ref.watt: compiler: invalid or unsupported source near byte {at}")
    );
    assert_eq!(p.read("fixed.wasm"), prior);
    assert_eq!(p.read("dev/files/fixed.wasm"), prior);
    for bad in [
        square.replace("small", "other"),
        square.replace("small", ""),
        square.replace("small", r"bad\7f"),
        square.replace("small", r"bad\c2\80"),
        square.replace("small", &"a".repeat(129)),
        square.replace("args 42", "args 42) (range 1 -1"),
        square.replace("args 42", "args 42) (range 1 2 3"),
        square.replace("args 42", "args 42) (args 43"),
        square.replace("expect 1849", "expect 1) (expect 2"),
        square.replace("args 43", "range 0 1"),
        square.replace("args 43", "args nope"),
        square.replace("args 43", "other 1"),
        square.replace("(export \"square\")", ""),
        fixed.replace("(args 42)", "(args 42) (range 0 42)"),
        suite.replace("benchmark $square", "benchmark $missing"),
        suite.replace("benchmark $square", "test $square"),
    ] {
        put(&p, "bad.watt", &bad);
        shell(
            &p,
            &["bench", "bad.watt", "--emit-wasm", "-o", "pkg/cases.wasm"],
            2,
        );
    }
    for raw in [
        "bench pkg/square.watt --iterations 0",
        "bench pkg/cases.wasm --emit-wasm --suite pkg/suite.watt -o pkg/cases.wasm",
        "bench pkg/square.watt --emit-wasm --suite pkg/square.watt -o a.wasm",
        "bench --emit-wasm pkg/square.watt -o a.wasm -o b.wasm",
        "bench --emit-wasm pkg/square.watt --report x.json -o a.wasm",
        "bench --emit-wasm pkg/square.watt -o a.wasm --target b.wasm",
    ] {
        script(&p, raw, 2);
    }
    assert_eq!(p.read("dev/files/pkg/cases.wasm"), reference);
    assert!(!p.0.join("dev/files/a.wasm").exists());
}

// These tests need valid timings even for a single call. A bare multiply or
// identity can finish within one Windows clock tick. Average 1024 copies of
// the actual result in Wasm instead of changing the batch or the clock.
// The signed sum fits in i64 and divides exactly, even for i32::MIN.
fn timed_scalar_target(source: &str, expression: &str) -> String {
    let fields = source.strip_prefix("(module").unwrap();
    assert_eq!(fields.matches(expression).count(), 1);
    let fields = fields.replace(expression, &format!("(call $mean {expression})"));
    format!(
        r#"(module
  (func $mean (param $value i32) (result i32)
    (local $sum i64) (local $count i32)
    (loop $add
      (local.set $sum (i64.add (local.get $sum) (i64.extend_i32_s (local.get $value))))
      (local.set $count (i32.add (local.get $count) (i32.const 1)))
      (br_if $add (i32.lt_u (local.get $count) (i32.const 1024))))
    (i32.wrap_i64 (i64.shr_s (local.get $sum) (i64.const 10)))){fields}"#
    )
}

fn timed_square() -> String {
    timed_scalar_target(
        include_str!("../examples/measure/square.watt"),
        "(i32.mul (local.get $x) (local.get $x))",
    )
}

#[test]
fn watt_benchmark_driver_runs_in_both_disk_formats() {
    for directory in [true, false] {
        let p = workspace("measure", directory);
        let source = &timed_square();
        let suite = include_str!("../examples/measure/square-bench.watt");
        put(&p, "pkg/square.watt", source);
        put(&p, "pkg/spec.watt", suite);
        p.put("square.watt", source);
        // The selected compiler can occupy the default scratch path.
        p.cli(&["disk", "put", "dev", "work.wasm", "compiler.wasm"], 0);
        let opts = [
            "--iterations",
            "7",
            "--samples",
            "5",
            "--seed",
            "18446744073709551615",
            "--json",
        ];
        let run = |args: &[&str]| -> serde_json::Value {
            let text = shell(&p, &[args, &opts].concat(), 0);
            serde_json::from_str(&text).unwrap()
        };
        let reference: serde_json::Value =
            serde_json::from_str(&p.cli(&[&["bench", "square.watt"][..], &opts].concat(), 0))
                .unwrap();
        let log=script(&p,"cd pkg\nbuild square.watt app.wasm\nbench spec.watt --emit-wasm -o harness.wasm\nbench square.watt --report saved.json\n",0);
        assert!(log.contains("small result=1764"));
        let saved = p.cli(&["disk", "cat", "dev", "pkg/saved.json"], 0);
        let report: serde_json::Value = serde_json::from_str(&saved).unwrap();
        assert_eq!(report["runtime"][0]["checksum"], -2596626445422087832i64);
        p.put("replay.json", &saved);
        p.cli(
            &[
                "bench",
                "--recheck",
                "replay.json",
                "--max-ns",
                "18446744073709551615",
            ],
            0,
        );
        for guest in [
            run(&["bench", "pkg/square.watt"]),
            run(&["bench", "pkg/spec.watt", "--impl", "pkg/app.wasm"]),
            run(&[
                "--compiler",
                "work.wasm",
                "bench",
                "pkg/app.wasm",
                "--suite",
                "pkg/spec.watt",
            ]),
            run(&[
                "bench",
                "pkg/harness.wasm",
                "--target",
                "pkg/square.watt",
                "--max-ns",
                "18446744073709551615",
            ]),
        ] {
            for field in ["workload", "harness_sha256", "workload_sha256"] {
                assert_eq!(guest[field], reference[field]);
            }
            assert_eq!(guest["passed"], true);
            for i in 0..2 {
                let t = &guest["runtime"][i];
                assert_eq!(t["checksum"], reference["runtime"][i]["checksum"]);
                assert_eq!(t["samples_ns_per_op"].as_array().unwrap().len(), 5);
                assert!(t["median_ns_per_op"].as_f64().unwrap() > 0.0);
            }
        }
        if !directory {
            assert_benchmark_publication_conflict(&p, "pkg/harness.wasm", "pkg/app.wasm");
        }
        let failure = shell(
            &p,
            &[
                "bench",
                "pkg/harness.wasm",
                "--target",
                "pkg/app.wasm",
                "--max-ns",
                "0",
                "--report",
                "pkg/saved.json",
            ],
            1,
        );
        assert!(failure.contains("FAIL"));
        put(&p, "wrong.watt", &source.replace("1764", "1763"));
        // Accept the fixture but trap on the first warmup call.
        put(
            &p,
            "warmup.watt",
            r#"(module
            (func $f (export "f") (param i32) (result i32)
              (benchmark "warmup" (args 1) (expect 1) (range 0 0))
              (if (i32.eqz (local.get 0)) (then unreachable))
              local.get 0))"#,
        );
        let error = shell(
            &p,
            &["bench", "warmup.watt", "--report", "pkg/saved.json"],
            2,
        );
        assert!(error.contains("unreachable"), "{error}");
        for line in [
            "bench wrong.watt --report pkg/saved.json",
            "bench pkg/app.wasm --target pkg/app.wasm",
            "bench pkg/square.watt --iterations 1000000 --samples 6",
            "bench pkg/square.watt --suite pkg/harness.wasm",
            "bench pkg/saved.json",
            "bench pkg/square.watt --report pkg/square.watt",
        ] {
            script(&p, line, 2);
        }
        assert_eq!(p.cli(&["disk", "cat", "dev", "pkg/saved.json"], 0), saved);
    }
}

#[test]
fn watt_saved_measurements_recheck_and_replay_only_verified_inputs() {
    use serde_json::{json, Value};
    let p = workspace("policy", true);
    put(&p, "pkg/a.watt", &timed_square());
    put(
        &p,
        "pkg/b.watt",
        r#"(module (func $id (export "id") (param i32) (result i32)
      (benchmark "id" (args 1)) local.get 0))"#,
    );
    let read = |file: &str| p.cli(&["disk", "cat", "dev", file], 0);
    let run = |args: &[&str]| -> Value {
        let out = shell(&p, &[args, &["--json"]].concat(), 0);
        serde_json::from_str(&out).unwrap()
    };
    let args = [
        "bench",
        "pkg/a.watt",
        "--root",
        "pkg",
        "--iterations",
        "5",
        "--samples",
        "3",
    ];
    let mut report = run(&[&args[..], &["--report", "old.json"]].concat());
    let original = read("old.json");
    shell(
        &p,
        &[
            "bench",
            "pkg/a.watt",
            "--root",
            "pkg",
            "--emit-wasm",
            "-o",
            "suite.wasm",
        ],
        0,
    );
    shell(&p, &["build", "pkg/a.watt", "first.wasm"], 0);
    // Previous installations still send the eleven original arguments.
    command(
        &p,
        "legacy",
        r#"(module
      (import "watt_host_v1" "launch" (func $launch (param i32 i32 i32) (result i32)))
      (memory (export "memory") 1)
      (data (i32.const 0) "\40\00\00\00\45\00\00\00\50\00\00\00\60\00\00\00\45\00\00\00\70\00\00\00\70\00\00\00\70\00\00\00\45\00\00\00\72\00\00\00\45\00\00\00")
      (data (i32.const 64) "bench\00") (data (i32.const 80) "suite.wasm\00")
      (data (i32.const 96) "first.wasm\00") (data (i32.const 112) "1\00text\00")
      (func (export "_start") i32.const 3 i32.const 11 i32.const 0 call $launch drop))"#,
    );
    assert!(p
        .cli(&["run", "--shell", "--disk", "dev", "legacy.wasm"], 0)
        .contains("PASS"));

    report["max_ns"] = json!(90);
    report["passed"] = json!(true);
    report["comparisons"] = json!([{"status":"obsolete"}]);
    for row in report["runtime"].as_array_mut().unwrap() {
        row["samples_ns_per_op"] = json!([101, 99, 100]);
        row["median_ns_per_op"] = json!(8);
    }
    put(&p, "history.json", &report.to_string());
    let before = read("history.json");
    let checked = run(&[
        "bench",
        "--recheck",
        "history.json",
        "--max-ns",
        "110",
        "--report",
        "checked.json",
    ]);
    assert_eq!(checked["runtime"][0]["median_ns_per_op"], 100.0);
    assert_eq!(checked["runtime"][0]["mad_ns_per_op"], 1.0);
    assert_eq!(checked["comparisons"], json!([]));
    assert_eq!(
        checked["changes"],
        json!([{"kind":"THRESHOLD_CHANGED","old_max_ns":90,"new_max_ns":110,"old_passed":false,"new_passed":true}])
    );
    p.put("native.json", &before);
    let native: Value = serde_json::from_str(&p.cli(
        &[
            "bench",
            "--recheck",
            "native.json",
            "--max-ns",
            "110",
            "--json",
        ],
        0,
    ))
    .unwrap();
    assert_eq!(checked, native);
    let saved = read("checked.json");
    shell(
        &p,
        &[
            "bench",
            "--recheck",
            "history.json",
            "--max-ns",
            "101",
            "--report",
            "checked.json",
        ],
        1,
    );
    assert_eq!(read("checked.json"), saved);
    let same = run(&[&args[..], &["--baseline", "old.json"]].concat());
    assert_eq!(same["target_sha256"], report["target_sha256"]);
    assert_eq!(same["workload_sha256"], report["workload_sha256"]);
    assert_eq!(same["changes"], json!([]));
    if report["environment"]["cpu"].is_string() {
        assert_eq!(same["comparisons"][0]["cases"][0]["case"], "small");
    }
    report["environment"]["cpu"] = Value::Null;
    put(&p, "unknown.json", &report.to_string());
    let unknown = run(&[&args[..], &["--baseline", "unknown.json"]].concat());
    assert_eq!(unknown["target_sha256"], same["target_sha256"]);
    assert_eq!(unknown["workload_sha256"], same["workload_sha256"]);
    assert_eq!(
        unknown["comparisons"][0]["reason"],
        "ENVIRONMENT_CHANGED_OR_UNKNOWN"
    );
    // Supplying the old target with unchanged inputs needs just one
    // comparison, even if the original report came from an unknown CPU.
    let matched = run(&[
        &args[..],
        &[
            "--baseline",
            "unknown.json",
            "--baseline-target",
            "first.wasm",
        ],
    ]
    .concat());
    assert_eq!(matched["comparisons"].as_array().unwrap().len(), 1);
    if same["environment"]["cpu"].is_string() {
        assert_eq!(
            matched["comparisons"][0]["workload_sha256"],
            same["workload_sha256"]
        );
    }
    let diff = run(&["bench", "pkg/a.watt", "--baseline", "old.json"]);
    assert_eq!(diff["comparisons"][0]["reason"], "WORKLOAD_CHANGED");
    let replay = run(&[
        "bench",
        "pkg/a.watt",
        "--baseline",
        "old.json",
        "--baseline-target",
        "first.wasm",
    ]);
    assert_eq!(replay["comparisons"].as_array().unwrap().len(), 2);
    let failed = run(&[
        "bench",
        "pkg/b.watt",
        "--baseline",
        "old.json",
        "--baseline-target",
        "pkg/a.watt",
    ]);
    for row in failed["comparisons"].as_array().unwrap() {
        assert_eq!(row["reason"], "CROSS_RUN_FAILED");
    }
    for line in [
        "bench --recheck history.json --max-ns 110 --report ./history.json",
        "bench pkg/a.watt --baseline old.json --report pkg/../old.json",
        "bench pkg/a.watt --baseline old.json --baseline-target pkg/b.watt",
        "bench pkg/a.watt --root absent",
        "bench compiler.watt --root pkg",
        "bench pkg/a.watt --root pkg --emit-wasm -o compiler.wasm",
    ] {
        script(&p, line, 2);
    }
    for (pointer, value) in [
        ("/workload/seed", json!(43)),
        ("/runtime/0/result", json!(1)),
        ("/runtime/0/samples_ns_per_op", json!([0, 2, 3])),
        ("/harness_sha256", json!("invalid")),
    ] {
        let mut bad = report.clone();
        *bad.pointer_mut(pointer).unwrap() = value;
        put(&p, "bad.json", &bad.to_string());
        shell(&p, &["bench", "--recheck", "bad.json", "--max-ns", "1"], 2);
    }
    assert_eq!(read("history.json"), before);
    assert_eq!(read("old.json"), original);
}

#[test]
fn recheck_full_workload_without_a_compiler_or_target() {
    let p = Project::new("max-policy");
    p.cli(&["disk", "create", "dev"], 0);
    command(&p, "shell", include_str!("../bootstrap/shell.watt"));
    let cases = (0..32)
        .map(|i| format!(r#"(benchmark "a{i}" (args 1))"#))
        .collect::<String>();
    p.put(
        "full.watt",
        &format!(
            r#"(module (func $id (export "id") (param i32) (result i32) {cases} local.get 0))"#
        ),
    );
    let mut report: serde_json::Value = serde_json::from_str(&p.cli(
        &[
            "bench",
            "full.watt",
            "--iterations",
            "1",
            "--samples",
            "31",
            "--json",
        ],
        0,
    ))
    .unwrap();
    // Descending input forces the maximum number of insertion sort moves.
    for row in report["runtime"].as_array_mut().unwrap() {
        row["samples_ns_per_op"] = serde_json::json!((1..=31).rev().collect::<Vec<_>>());
    }
    put(&p, "full.json", &report.to_string());
    let result = shell(
        &p,
        &["bench", "--recheck", "full.json", "--max-ns", "32"],
        0,
    );
    assert_eq!(result.matches("median=16.00 ns/op MAD=8.00").count(), 32);
}

#[test]
fn profiles_attribute_generated_instructions_to_their_source() {
    let p = workspace("typed-profile", false);
    let records = include_str!("../examples/types/records.watt")
        .replace("(func (export \"age\")", "(func $age (export \"age\")")
        .replace(
            "  (memory",
            "  (func (export \"main\") (result i32) (call $age (i32.const 16)))\n  (memory",
        );
    for (source, entry, result, line, column, expected) in [
        (records.as_str(), "main", 42, 11, 33, 8),
        (
            include_str!("../examples/types/immutable.watt"),
            "main",
            42,
            4,
            27,
            2,
        ),
        (
            include_str!("../examples/types/points.watt"),
            "check",
            1,
            9,
            10,
            2,
        ),
    ] {
        put(&p, "typed.watt", source);
        let output = shell(
            &p,
            &["profile", "typed.watt", "--invoke", entry, "--json"],
            0,
        );
        let report: serde_json::Value = serde_json::from_str(&output).unwrap();
        assert_eq!(report["results"][0], result);
        let sites = report["sites"].as_array().unwrap();
        assert!(sites
            .iter()
            .all(|s| s["file"] == "typed.watt" && s["line"] != 0 && s["column"] != 0));
        let generated: Vec<_> = sites
            .iter()
            .filter(|s| s["line"] == line && s["column"] == column)
            .collect();
        assert_eq!(generated.len(), expected);
        if expected == 8 {
            // The trap inside the dynamic bounds check was never taken.
            assert_eq!(generated.iter().filter(|s| s["hits"] == 0).count(), 1);
        }
        shell(&p, &["build", "typed.watt", "typed.wasm"], 0);
        let binary = shell(
            &p,
            &["profile", "typed.wasm", "--invoke", entry, "--json"],
            0,
        );
        let raw: serde_json::Value = serde_json::from_str(&binary).unwrap();
        assert_eq!(report["wasm_sha256"], raw["wasm_sha256"]);
        assert_eq!(report["instructions"], raw["instructions"]);
    }
}

#[test]
fn indexed_revision_checks_include_earlier_writes_in_the_same_session() {
    let p = Project::new("indexed-staged-pin");
    p.cli(&["disk", "create", "--indexed", "dev"], 0);
    command(&p, "shell", include_str!("../bootstrap/shell.watt"));
    command(&p, "tools", include_str!("../bootstrap/tools.watt"));
    put(&p, "src.watt", "(module)");
    let revision = || {
        let report = p.cli(&["disk", "snapshot", "dev", "--paths"], 0);
        let snapshot: serde_json::Value = serde_json::from_str(&report).unwrap();
        snapshot["revision"].as_str().unwrap().to_owned()
    };
    let prior = p.read("dev");
    let saved = revision();
    let publish = format!("disk put final.watt src.watt --revision {saved}\n");
    let error = script(&p, &format!("cp src.watt draft.watt\n{publish}"), 2);
    assert!(error.contains("stale or invalid disk revision"), "{error}");
    assert_eq!(p.read("dev"), prior);
    script(&p, &publish, 0);
    assert_ne!(saved, revision());
    assert_eq!(p.cli(&["disk", "cat", "dev", "final.watt"], 0), "(module)");
}

#[test]
fn shared_disk_put_rechecks_the_revision_and_discards_previews() {
    for directory in [false, true] {
        let p = workspace("disk-put", directory);
        put(&p, "nested/from.watt", "λ\n");
        let snapshot = || p.cli(&["disk", "snapshot", "dev"], 0);
        let before = snapshot();
        let json: serde_json::Value = serde_json::from_str(&before).unwrap();
        let pin = json["revision"].as_str().unwrap();
        let preview = shell(
            &p,
            &[
                "disk",
                "put",
                "/home",
                "to.watt",
                "nested/from.watt",
                "--revision",
                pin,
                "--dry-run",
            ],
            0,
        );
        assert_eq!(
            preview,
            p.cli(&["disk", "put", "dev", "to.watt", "seed", "--dry-run"], 0)
        );
        assert_eq!(snapshot(), before);
        shell(
            &p,
            &[
                "disk",
                "put",
                "to.watt",
                "nested/from.watt",
                "--revision",
                pin,
            ],
            0,
        );
        let after = snapshot();
        assert_ne!(before, after);
        assert_eq!(p.cli(&["disk", "cat", "dev", "to.watt"], 0), "λ\n");
        assert!(shell(
            &p,
            &["disk", "put", "to.watt", "nested/from.watt", "--dry-run"],
            0
        )
        .starts_with("Unchanged "));
        assert!(shell(
            &p,
            &["disk", "put", "missing.watt", "to.watt", "--revision", pin],
            2
        )
        .contains("stale"));
        for bad in [
            "disk put x",
            "disk put x --dry-run",
            "disk put x to.watt --dry-run --dry-run",
            "disk put x to.watt --revision",
            "disk put x /tmp/file",
            "disk put x absent.watt",
            "exec tools.wasm put a",
        ] {
            script(&p, &format!("{bad}\n"), 2);
        }
        script(&p, "disk put later.watt to.watt\ncat absent.watt\n", 2);
        assert_eq!(snapshot(), after);
        put(&p, "nested/from.watt", "changed");
        assert!(script(
            &p,
            "cd nested\ndisk put ../to.watt from.watt --dry-run\n",
            0
        )
        .starts_with("Replace /home/to.watt  3 -> 7 bytes"));
        shell(&p, &["disk", "put", "to.watt", "nested/from.watt"], 0);
        assert_eq!(p.cli(&["disk", "cat", "dev", "to.watt"], 0), "changed");
        command(
            &p,
            "tools",
            r#"(module (memory (export "memory") 1) (func (export "_start")))"#,
        );
        assert!(shell(&p, &["disk", "put", "to.watt", "shell.wasm"], 2)
            .contains("changed the source bytes"));
        assert_eq!(p.cli(&["disk", "cat", "dev", "to.watt"], 0), "changed");
    }
}

#[test]
fn shared_disk_reads_match_the_mounted_files() {
    for directory in [false, true] {
        let p = workspace("disk-reads", directory);
        put(&p, "nested/demo.watt", "(module)\n");
        shell(&p, &["mkdir", "empty"], 0);
        let source = format!("{}λ\t\n\r\"\\\u{8}\u{c}\u{1f}", "a".repeat(8191));
        put(&p, "split.wat", &source);
        put(&p, "blank.watt", "");
        let before = p.cli(&["disk", "snapshot", "dev"], 0);
        assert_eq!(shell(&p, &["disk", "snapshot"], 0), before);
        assert_eq!(script(&p, "cd nested\ndisk snapshot /home\n", 0), before);
        let pending = script(&p, "cp split.wat copy.wat\ndisk snapshot\n", 0);
        assert_ne!(before, pending);
        assert_eq!(p.cli(&["disk", "snapshot", "dev"], 0), pending);
        let list = p.cli(&["disk", "list", "dev"], 0);
        assert_eq!(shell(&p, &["disk", "list"], 0), list);
        let json = p.cli(&["disk", "list", "dev", "--json"], 0);
        assert_eq!(shell(&p, &["disk", "list", "/home", "--json"], 0), json);
        assert_eq!(
            script(&p, "cd nested\ndisk list --json\ndisk cat demo.watt\n", 0),
            format!("{json}(module)\n")
        );
        assert_eq!(
            shell(&p, &["disk", "cat", "/home/nested/demo.watt"], 0),
            "(module)\n"
        );
        for bad in [
            "disk cat",
            "disk cat /etc/passwd",
            "disk snapshot /tmp",
            "disk snapshot --json",
            "disk list /tmp",
            "disk list --json --json",
            "disk cat nested/demo.watt extra",
        ] {
            script(&p, &format!("{bad}\n"), 2);
        }
        assert_eq!(p.cli(&["disk", "list", "dev"], 0), list);
        std::fs::write(p.0.join("bad-source"), [255]).unwrap();
        p.cli(&["disk", "put", "dev", "bad.wat", "bad-source"], 0);
        assert!(!shell(&p, &["disk", "snapshot"], 2).contains("{\"files\""));
    }
}

#[test]
fn profile_counts_on_the_virtual_disk() {
    let p = workspace("counter-shell", false);
    put(
        &p,
        "count.watt",
        r#"(module (memory 1 2) (func (export "main") (result i32) (memory.grow (i32.const 1))))"#,
    );
    let data = shell(
        &p,
        &[
            "profile",
            "count.watt",
            "--iterations",
            "2",
            "--no-sampling",
            "--json",
        ],
        0,
    );
    shell(&p, &["cp", "compiler.wasm", "work.wasm"], 0);
    // Durations vary across runs. Compare every deterministic field and
    // verify the ratios independently before discarding the timing object.
    let stable = |text: &str| {
        let mut report: serde_json::Value = serde_json::from_str(text).unwrap();
        let times = report["timing"].take();
        let plain = times["plain_ns"].as_f64().unwrap();
        let counted = times["instrumented_ns"].as_f64().unwrap();
        assert!(plain > 0. && counted > 0.);
        assert!((times["instrumented_ratio"].as_f64().unwrap() - counted / plain).abs() < 1e-8);
        assert!(times["sampled_ns"].is_null());
        assert!(times["sampled_ratio"].is_null());
        report
    };
    let mut r = stable(&data);
    let text = shell(&p, &["profile", "count.watt", "--no-sampling"], 0);
    assert_eq!(text.lines().nth(1), Some("CPU samples=0 unattributed=0"));
    assert!(text.contains(
        "count.watt:1:58 wasm-function[0] @66 hits=1 exclusive=0 inclusive=0 growth_pages=Some(1)"
    ));
    assert!(text.contains("unavailable: allocations, allocated_bytes, live_bytes, peak_live_bytes, host_memory, cpu_samples"));
    assert_eq!(
        stable(&shell(
            &p,
            &[
                "--compiler",
                "work.wasm",
                "profile",
                "count.watt",
                "--iterations",
                "2",
                "--no-sampling",
                "--json"
            ],
            0
        )),
        r
    );
    assert_eq!(r["results"], serde_json::json!([1, -1]));
    assert_eq!(r["cpu"]["enabled"], false);
    assert_eq!(r["cpu"]["samples"], 0);
    put(
        &p,
        "hot.watt",
        include_str!("../examples/measure/profile.watt"),
    );
    let hot: serde_json::Value = serde_json::from_str(&shell(
        &p,
        &[
            "profile",
            "hot.watt",
            "--iterations",
            "4",
            "--json",
            "--pprof",
            "hot.pb",
        ],
        0,
    ))
    .unwrap();
    assert!(hot["timing"]["sampled_ns"].as_u64().unwrap() > 0);
    assert!(hot["timing"]["sampled_ratio"].as_f64().unwrap() > 0.);
    let cpu = &hot["cpu"];
    assert_eq!(cpu["enabled"], true);
    let stacks = cpu["stacks"].as_array().unwrap();
    assert_eq!(cpu["samples"], stacks.len());
    assert!(stacks.len() <= 4096);
    let mut exclusive = vec![0; hot["sites"].as_array().unwrap().len()];
    let mut inclusive = exclusive.clone();
    for stack in stacks {
        let frames = stack.as_array().unwrap();
        assert!(frames.len() <= 64);
        if let Some(id) = frames.first().and_then(|v| v.as_u64()) {
            exclusive[id as usize] += 1;
        }
        for id in frames
            .iter()
            .filter_map(|v| v.as_u64())
            .collect::<std::collections::BTreeSet<_>>()
        {
            inclusive[id as usize] += 1;
        }
    }
    for (index, site) in hot["sites"].as_array().unwrap().iter().enumerate() {
        assert_eq!(site["exclusive"], exclusive[index]);
        assert_eq!(site["inclusive"], inclusive[index]);
    }
    put(
        &p,
        "segments.wat",
        include_str!("../examples/compat/segments.wat"),
    );
    let indirect: serde_json::Value =
        serde_json::from_str(&shell(&p, &["profile", "segments.wat", "--json"], 0)).unwrap();
    assert_eq!(indirect["results"], serde_json::json!([42]));
    assert_eq!(r["growth_bytes"], 65536);
    assert_eq!(
        r["wasm_sha256"],
        "0eb078690d02b1d1c14f50dcf91c390ed6ee8ac5c58869df0b357c9390528073"
    );
    assert_eq!(
        r["instrumented_sha256"],
        "5eb53731ae8c69d5f305afab18144fda3a102a9ec0ee324ba87f489a41b4c650"
    );
    assert_eq!(r["sites"][0]["name"], "wasm-function[0]");
    assert_eq!(
        r["sites"][0].get("growth_pages"),
        Some(&serde_json::Value::Null)
    );
    assert_eq!(r["sites"][1]["growth_pages"], 1);
    assert_eq!(r["instructions"], 4);
    shell(&p, &["build", "count.watt", "count.wasm"], 0);
    assert!(shell(
        &p,
        &[
            "--compiler",
            "compiler.wasm",
            "profile",
            "count.wasm",
            "--invoke",
            "main"
        ],
        0
    )
    .contains("instructions=2"));
    shell(&p, &["mkdir", "pkg"], 0);
    shell(&p, &["cp", "count.watt", "pkg/count.watt"], 0);
    shell(
        &p,
        &[
            "profile",
            "pkg/count.watt",
            "--no-sampling",
            "--root",
            "pkg",
            "--report",
            "log.json",
            "--pprof",
            "count.pb",
            "--iterations",
            "2",
        ],
        0,
    );
    for site in r["sites"].as_array_mut().unwrap() {
        assert_eq!(site["file"], "count.watt");
        assert_eq!(site["line"], 1);
        site["file"] = serde_json::json!("pkg/count.watt");
    }
    assert_eq!(r["sites"][0]["column"], 71);
    assert_eq!(r["sites"][1]["column"], 58);
    put(
        &p,
        "src/main.watt",
        include_str!("../examples/link/src/main.watt"),
    );
    put(
        &p,
        "lib/math.watt",
        include_str!("../examples/link/lib/math.watt"),
    );
    let linked: serde_json::Value =
        serde_json::from_str(&shell(&p, &["profile", "src/main.watt", "--json"], 0)).unwrap();
    assert_eq!(linked["sites"][0]["file"], "lib/math.watt");
    assert_eq!(linked["sites"][0]["line"], 3);
    assert_eq!(linked["sites"][5]["file"], "src/main.watt");
    assert_eq!(linked["sites"][5]["line"], 6);
    shell(&p, &["profile", "src/main.watt", "--root", "src"], 2);
    let encoded = || {
        Command::new(env!("CARGO_BIN_EXE_watt"))
            .current_dir(&p.0)
            .args(["disk", "cat", "dev", "count.pb"])
            .output()
            .unwrap()
            .stdout
    };
    let original = encoded();
    use sha2::Digest;
    assert_eq!(
        format!("{:x}", sha2::Sha256::digest(&original)),
        "2afda9c562accb811d28bd43937c7717db85fceb7cb60cd1d3671d48b0597dc8"
    );
    assert!(original.windows(14).any(|s| s == b"pkg/count.watt"));
    assert!(original.starts_with(&[112, 1]));
    assert!(original.windows(16).any(|s| s == b"wasm-function[0]"));
    shell(&p, &["mkdir", "blocked.json"], 0);
    shell(
        &p,
        &[
            "profile",
            "count.wasm",
            "--pprof",
            "count.pb",
            "--report",
            "blocked.json",
        ],
        2,
    );
    assert_eq!(encoded(), original);
    let read = || p.cli(&["disk", "cat", "dev", "log.json"], 0);
    assert_eq!(stable(&read()), r);
    shell(
        &p,
        &[
            "profile",
            "pkg/count.watt",
            "--invoke",
            "missing",
            "--report",
            "log.json",
        ],
        2,
    );
    assert_eq!(stable(&read()), r);
    for bad in [
        "--root pkg",
        "--root missing",
        "--report count.watt",
        "--pprof count.watt",
        "--pprof a.pb --pprof b.pb",
        "--report a.json --report b.json",
        "--root pkg --root pkg",
        "--iterations 101",
        "--iterations 0",
        "--invoke main --invoke main",
        "--json --json",
        "--no-sampling --no-sampling",
        "--iterations",
        "--foo 3",
        "other.watt",
    ] {
        let line = format!("profile count.watt {bad}");
        shell(&p, &line.split_whitespace().collect::<Vec<_>>(), 2);
    }
    shell(&p, &["profile", "count.watt", "--invoke", "absent"], 2);
    // Legacy headers default to counters only. All three invocations
    // get a fresh target and start with the same memory size.
    command(
        &p,
        "oldprofile",
        r#"(module
        (import "watt_host_v1" "launch" (func $launch (param i32 i32 i32) (result i32)))
        (memory (export "memory") 1)
        (data (i32.const 0) "\40\00\00\00\47\00\00\00\50\00\00\00\60\00\00\00\65\00\00\00")
        (data (i32.const 20) "\47\00\00\00\47\00\00\00\47\00\00\00\47")
        (data (i32.const 64) "profile") (data (i32.const 80) "count.wasm")
        (data (i32.const 96) "main\001")
        (func (export "_start")
          i32.const 3 i32.const 6 i32.const 0 call $launch drop
          i32.const 3 i32.const 8 i32.const 0 call $launch drop
          i32.const 3 i32.const 9 i32.const 0 call $launch drop))"#,
    );
    let old = p.cli(&["run", "--shell", "--disk", "dev", "oldprofile.wasm"], 0);
    assert_eq!(old.matches("instructions=2").count(), 3, "{old}");
    assert_eq!(old.matches("results=[1]").count(), 3, "{old}");
    command(
        &p,
        "shortprofile",
        r#"(module
        (import "watt_host_v1" "launch" (func $launch (param i32 i32 i32) (result i32)))
        (memory (export "memory") 1) (data (i32.const 0) "\40") (data (i32.const 64) "profile")
        (func (export "_start") i32.const 3 i32.const 1 i32.const 0 call $launch drop))"#,
    );
    assert!(p
        .cli(&["run", "--shell", "--disk", "dev", "shortprofile.wasm"], 2)
        .contains("invalid profile request"));
}

#[test]
fn shared_disk_create() {
    let cases: serde_json::Value = serde_json::from_str(include_str!("disk-create.json")).unwrap();
    for directory in [false, true] {
        let p = workspace("portable-image", directory);
        for (path, data) in cases["files"].as_object().unwrap() {
            std::fs::write(
                p.0.join("seed"),
                serde_json::from_value::<Vec<u8>>(data.clone()).unwrap(),
            )
            .unwrap();
            p.cli(&["disk", "put", "dev", path, "seed"], 0);
        }
        for (i, case) in cases["images"].as_array().unwrap().iter().enumerate() {
            let name = format!("disk-{i}.wdisk");
            let mut args = vec!["disk", "create", &name];
            args.extend(
                case["sources"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|s| s.as_str().unwrap()),
            );
            shell(&p, &args, 0);
            shell(&p, &args, 2);
            let result = Command::new(env!("CARGO_BIN_EXE_watt"))
                .current_dir(&p.0)
                .args(["disk", "cat", "dev", &name])
                .output()
                .unwrap();
            assert!(result.status.success());
            let hex: String = result.stdout.iter().map(|b| format!("{b:02x}")).collect();
            assert_eq!(hex, case["hex"]);
            let tree = format!("tree-{i}");
            args.splice(2..3, ["--dir", &tree]);
            shell(&p, &args, 0);
            shell(&p, &args, 2);
            assert_eq!(
                shell(&p, &["cat", &format!("{tree}/.watt-disk")], 0),
                "WATT files 1\n"
            );
            let list = shell(&p, &["ls", &format!("{tree}/files")], 0);
            if directory {
                let mount = format!("dev/files/{tree}");
                let native = p.cli(&["disk", "list", &mount], 0);
                assert_eq!(native.replace("/home/", ""), list);
            }
            for root in [&name, &tree] {
                assert_eq!(
                    shell(&p, &["disk", "list", root], 0).replace("/home/", ""),
                    list
                );
                let report = shell(&p, &["disk", "snapshot", root], 0);
                let saved: serde_json::Value = serde_json::from_str(&report).unwrap();
                assert_eq!(
                    saved["files"].as_array().unwrap().len(),
                    if i == 0 { 0 } else { 2 }
                );
                if i != 0 {
                    assert_eq!(
                        shell(&p, &["disk", "cat", root, "/home/a.watt"], 0),
                        "(module)\n"
                    );
                }
            }
            if i == 0 {
                assert!(list.is_empty());
            } else {
                assert_eq!(
                    shell(&p, &["cat", &format!("{tree}/files/a.watt")], 0),
                    "(module)\n"
                );
                let binary = Command::new(env!("CARGO_BIN_EXE_watt"))
                    .current_dir(&p.0)
                    .args(["disk", "cat", "dev", &format!("{tree}/files/a.wasm")])
                    .output()
                    .unwrap();
                assert_eq!(binary.stdout, b"\0asm\x01\0\0\0");
            }
        }
        put(&p, "tree-0/files/src/child.watt", "child");
        shell(&p, &["mkdir", "tree-0/files/empty"], 0);
        assert_eq!(
            script(&p, "cd tree-0\ndisk list ../tree-0 --json\n", 0),
            "[\"/home/src/child.watt\"]\n"
        );
        assert_eq!(
            shell(
                &p,
                &["disk", "cat", "/home", "tree-0/files/src/child.watt"],
                0
            ),
            "child"
        );
        shell(&p, &["disk", "cat", "tree-0", "../tools.wasm"], 2);
        std::fs::write(p.0.join("invalid-source"), [255]).unwrap();
        p.cli(
            &[
                "disk",
                "put",
                "dev",
                "tree-0/files/bad.watt",
                "invalid-source",
            ],
            0,
        );
        let failed = shell(&p, &["disk", "snapshot", "tree-0"], 2);
        assert!(
            failed.contains("utf-8") && !failed.contains("{\"files\""),
            "{failed}"
        );
        shell(&p, &["disk", "cat", "tree-0", "tools.wasm"], 2);
        shell(&p, &["disk", "list", "lib/a.watt"], 2);
        for rejected in cases["rejected"].as_array().unwrap() {
            let mut args = vec!["disk", "create", "failed"];
            args.extend(
                rejected
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|s| s.as_str().unwrap()),
            );
            shell(&p, &args, 2);
            p.cli(&["disk", "cat", "dev", "failed"], 2);
            args.insert(2, "--dir");
            shell(&p, &args, 2);
            shell(&p, &["ls", "failed"], 2);
        }
    }
}

#[test]
fn shared_named_put_is_atomic_and_pinned() {
    for directory in [false, true] {
        let p = workspace("named-put", directory);
        put(&p, "src/demo.watt", "λ\n");
        put(&p, "replacement.watt", "new");
        shell(&p, &["disk", "create", "demo.wdisk"], 0);
        shell(&p, &["disk", "create", "--dir", "tree"], 0);
        for root in ["demo.wdisk", "tree"] {
            let read = || shell(&p, &["disk", "snapshot", root], 0);
            let before = read();
            let saved: serde_json::Value = serde_json::from_str(&before).unwrap();
            let pin = saved["revision"].as_str().unwrap();
            let action = format!("disk put {root} /home/input/demo.watt src/demo.watt");
            let preview = script(&p, &format!("{action} --dry-run --revision {pin}\n"), 0);
            assert!(
                preview.starts_with("Create /home/input/demo.watt  0 -> 3 bytes"),
                "{preview}"
            );
            assert!(preview.contains(pin));
            assert_eq!(read(), before);
            script(&p, &format!("{action} --revision {pin}\n"), 0);
            let after = read();
            assert_ne!(before, after);
            assert!(script(&p, &format!("{action} --revision {pin}\n"), 2).contains("stale"));
            assert!(script(&p, &format!("{action} --dry-run\n"), 0).starts_with("Unchanged "));
            script(&p, &format!("{action}\n"), 0);
            let replace = format!("disk put {root} input/demo.watt replacement.watt");
            assert!(script(&p, &format!("{replace} --dry-run\n"), 0).starts_with("Replace "));
            script(&p, &format!("{replace}\ncat absent\n"), 2);
            for dest in ["../escape", "input", "input/demo.watt/child"] {
                script(&p, &format!("disk put {root} {dest} replacement.watt\n"), 2);
            }
            assert_eq!(read(), after);
            script(&p, &format!("{replace}\n"), 0);
            assert_eq!(
                shell(&p, &["disk", "cat", root, "input/demo.watt"], 0),
                "new"
            );
            script(
                &p,
                &format!("cd src\ndisk put ../{root} demo.watt demo.watt\n"),
                0,
            );
            assert_eq!(shell(&p, &["disk", "cat", root, "demo.watt"], 0), "λ\n");
        }
        assert_eq!(shell(&p, &["cat", "src/demo.watt"], 0), "λ\n");
    }
}

#[test]
fn named_put_discards_failed_private_tools() {
    let p = workspace("put-trap", false);
    put(&p, "src.watt", "sample");
    shell(&p, &["disk", "create", "demo"], 0);
    command(
        &p,
        "tools",
        r#"(module (memory (export "memory") 1) (func (export "_start") unreachable))"#,
    );
    let before = p.read("dev");
    assert!(shell(&p, &["disk", "put", "demo", "dst.watt", "src.watt"], 2).contains("trapped"));
    assert_eq!(p.read("dev"), before);
    command(
        &p,
        "tools",
        r#"(module
          (import "wasi_snapshot_preview1" "proc_exit" (func $exit (param i32)))
          (memory (export "memory") 1)
          (func (export "_start") (call $exit (i32.const 7))))"#,
    );
    let before = p.read("dev");
    shell(&p, &["disk", "put", "demo", "dst.watt", "src.watt"], 7);
    assert_eq!(p.read("dev"), before);
}

#[test]
fn shared_wasi_run_isolated_stdio_and_status() {
    let p = workspace("wasi-command", false);
    command(&p, "hello", include_str!("../examples/hello-wasi.wat"));
    command(&p, "probe", include_str!("wasi-command.wat"));
    let before = p.read("dev");
    let args = ["run", "--wasi", "probe.wasm", "--", "two arg", "--help"];
    let native = with_input(&p, &args, "stream", 7);
    assert_eq!(native, "two argstream--help");
    assert_eq!(session(&p, &args, "stream", 7), native);
    assert_eq!(
        script(&p, "run probe.wasm --wasi -- 'two arg' --help\nstream", 7),
        native
    );
    assert_eq!(
        shell(&p, &["run", "--wasi", "hello.wasm"], 0),
        "Hello world!\n"
    );
    for raw in [
        "run --wasi",
        "run --wasi hello.wat",
        "run --wasi hello.wasm --invoke main",
        "run --wasi --wasi hello.wasm",
        "run --wasi ../hello.wasm",
        "run --wasi shell.wasm",
        "run --wasi probe.wasm",
    ] {
        script(&p, &format!("{raw}\n"), 2);
    }
    assert_eq!(p.read("dev"), before);
}

#[test]
fn shared_wasi_disk_grants_only_the_selected_files() {
    let source = include_str!("wasi-disk.wat");
    let p = workspace("wasi-disk", true);
    command(&p, "copy", source);
    command(
        &p,
        "fail",
        &source.replace("(call $exit (i32.const 0))", "(call $exit (i32.const 7))"),
    );
    command(
        &p,
        "trap",
        &source.replace("(call $exit (i32.const 0))", "unreachable"),
    );
    put(&p, "input.watt", "selected\n");
    shell(
        &p,
        &[
            "disk",
            "create",
            "image",
            "copy.wasm",
            "fail.wasm",
            "trap.wasm",
            "input.watt",
        ],
        0,
    );
    shell(
        &p,
        &[
            "disk",
            "create",
            "--dir",
            "tree",
            "copy.wasm",
            "fail.wasm",
            "trap.wasm",
            "input.watt",
        ],
        0,
    );
    put(&p, "input.watt", "outer\n");
    assert_eq!(
        shell(&p, &["run", "--disk", "/home", "--wasi", "copy.wasm"], 0),
        "outer\n"
    );
    put(&p, "private.watt", "outside");
    for root in ["image", "tree"] {
        let run = |file: &str, status| shell(&p, &["run", "--wasi", "--disk", root, file], status);
        let before = shell(&p, &["disk", "snapshot", root], 0);
        assert_eq!(run("fail.wasm", 7), "selected\n");
        run("trap.wasm", 2);
        run("tools.wasm", 2);
        run("../copy.wasm", 2);
        assert_eq!(shell(&p, &["disk", "snapshot", root], 0), before);
        assert_eq!(run("copy.wasm", 0), "selected\n");
        assert_eq!(
            shell(&p, &["disk", "cat", root, "result.watt"], 0),
            "selected\n"
        );
        assert_eq!(
            script(&p, &format!("run copy.wasm --disk {root} --wasi\n"), 0),
            "selected\n"
        );
    }
    assert_eq!(shell(&p, &["cat", "result.watt"], 0), "outer\n");
    for raw in [
        "run --wasi --disk image --disk tree copy.wasm",
        "run --wasi --disk /tmp copy.wasm",
        "run --wasi --disk image",
        "run --disk image copy.wasm",
        "run --wasi --disk tree shell.wasm",
    ] {
        script(&p, &format!("{raw}\n"), 2);
    }
}

#[test]
fn shared_disk_binary_run_and_replay() {
    let p = workspace("disk-binary", false);
    let source = r#"(module
        (func (export "main") (result i32) (test (args) (expect 12)) i32.const 12)
        (func (export "twice") (param i32) (result i32) local.get 0 i32.const 2 i32.mul))"#;
    put(&p, "math.watt", source);
    shell(&p, &["test", "math.watt", "math.wasm", "suite.wasm"], 0);
    for input in ["math.watt", "math.wasm"] {
        assert_eq!(
            script(&p, &format!("run --invoke twice {input} -4\n"), 0),
            "-8\n"
        );
        assert_eq!(
            script(&p, &format!("run {input} --invoke twice -4\n"), 0),
            "-8\n"
        );
        for options in ["--invoke twice --invoke main", "--invoke", "--bogus"] {
            script(&p, &format!("run {input} {options}\n"), 2);
        }
    }
    command(
        &p,
        "bad",
        r#"(module (func (export "main") (result i32) i32.const 1))"#,
    );
    for root in ["image", "tree", "/home"] {
        if root != "/home" {
            let option = if root == "tree" { "--dir " } else { "" };
            script(
                &p,
                &format!("disk create {option}{root} math.wasm suite.wasm bad.wasm\n"),
                0,
            );
        }
        let before = p.read("dev");
        assert_eq!(
            shell(&p, &["run", "--disk", root, "math.wasm"], 0),
            p.cli(&["run", "--disk", "dev", "math.wasm"], 0)
        );
        assert_eq!(
            script(
                &p,
                &format!("run --invoke twice --disk {root} /home/math.wasm -3\n"),
                0
            ),
            "-6\n"
        );
        assert_eq!(
            script(&p, &format!("run math.wasm twice 8 --disk {root}\n"), 0),
            "16\n"
        );
        let replay = format!("test suite.wasm --disk {root} --target math.wasm\n");
        assert_eq!(
            script(&p, &replay, 0),
            p.cli(
                &[
                    "test",
                    "--disk",
                    "dev",
                    "suite.wasm",
                    "--target",
                    "math.wasm"
                ],
                0
            )
        );
        assert!(script(
            &p,
            &format!("test --impl bad.wasm --disk {root} suite.wasm\n"),
            1
        )
        .contains("FAIL"));
        for bad in [
            "run --disk DISK ../math.wasm",
            "run --disk DISK math.wasm --invoke missing",
            "test --disk DISK suite.wasm --target missing.wasm",
            "test --disk DISK suite.wasm --coverage --target math.wasm",
            "test --disk DISK suite.wasm --target math.wasm --report r.json",
        ] {
            script(&p, &format!("{}\n", bad.replace("DISK", root)), 2);
        }
        assert_eq!(p.read("dev"), before);
    }
    script(&p, "disk put math.wasm bad.wasm\n", 0);
    assert_eq!(script(&p, "run --disk image math.wasm\n", 0), "12\n");
}

#[test]
fn shared_wasi_root_only_publishes_successful_folder_writes() {
    let source = include_str!("wasi-disk.wat");
    for directory in [false, true] {
        let p = workspace("root-grant", directory);
        command(&p, "copy", source);
        command(
            &p,
            "fail",
            &source.replace("(call $exit (i32.const 0))", "(call $exit (i32.const 7))"),
        );
        command(
            &p,
            "trap",
            &source.replace("(call $exit (i32.const 0))", "unreachable"),
        );
        put(&p, "input.watt", "outer\n");
        assert_eq!(script(&p, "run --wasi --root . copy.wasm\n", 0), "outer\n");
        put(&p, "private.watt", "outside");
        shell(&p, &["mkdir", "project"], 0);
        put(&p, "project/input.watt", "inside\n");
        for raw in [
            "run --wasi --root project trap.wasm",
            "run --wasi --root input.watt copy.wasm",
            "run --wasi --root ../project copy.wasm",
            "run --wasi --root /tmp copy.wasm",
            "run --wasi --root project --disk /home copy.wasm",
            "run --wasi --root project --root . copy.wasm",
            "run --wasi --root project missing.wasm",
        ] {
            script(&p, &format!("{raw}\n"), 2);
        }
        script(&p, "run --wasi --root project fail.wasm\n", 7);
        assert!(!shell(&p, &["disk", "list"], 0).contains("project/result.watt"));
        assert_eq!(
            script(&p, "run --root project --wasi copy.wasm\n", 0),
            "inside\n"
        );
        assert_eq!(
            script(&p, "cd project\nrun /home/copy.wasm --root . --wasi\n", 0),
            "inside\n"
        );
        assert_eq!(shell(&p, &["cat", "project/result.watt"], 0), "inside\n");
        assert_eq!(shell(&p, &["cat", "result.watt"], 0), "outer\n");
    }
}

#[test]
fn shared_source_root_filters_imports_and_preserves_previous_builds() {
    let p = workspace("source-grant", false);
    let lib = r#"(module (func (export "value") (result i32) i32.const 42))"#;
    let app = r#"(module (import-source "lib.watt" "value" (func $v (result i32)))
        (func (export "main") (result i32) call $v))"#;
    put(&p, "src/lib.watt", lib);
    put(&p, "src/main.watt", app);
    put(&p, "src2/lib.watt", lib);
    put(
        &p,
        "src/escape.watt",
        &app.replace("lib.watt", "../src2/lib.watt"),
    );
    assert_eq!(script(&p, "check --root src src/main.watt\nbuild src/main.watt -o app.wasm --root src\nrun app.wasm\nrun --root src src/main.watt\n", 0), "42\n42\n");
    assert_eq!(script(&p, "cd src\nrun main.watt --root .\nwatt --compiler /home/compiler.wasm run --root . main.watt\n", 0), "42\n42\n");
    assert_eq!(script(&p, "run src/escape.watt --root /home\n", 0), "42\n");
    for (file, valid) in [("src/main.watt", true), ("src/escape.watt", false)] {
        let json = shell(&p, &["query", "--root", "src", file], 0);
        let view: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(
            view["diagnostics"].as_array().unwrap().is_empty(),
            valid,
            "{view}"
        );
    }
    let before = p.read("dev");
    for raw in [
        "query --root src src2/lib.watt",
        "query --root missing src/main.watt",
        "build --root src src/escape.watt -o app.wasm",
        "watt --compiler compiler.wasm check --root src src/escape.watt",
        "run --root src src2/lib.watt",
        "check --root missing src/main.watt",
        "build --root src --root src src/main.watt",
        "check src/main.watt --root",
        "check --root src",
        "check --root src a.wasm b.wasm",
        "run --root src --disk /home app.wasm",
    ] {
        script(&p, &format!("{raw}\n"), 2);
        assert_eq!(p.read("dev"), before);
    }
}

#[test]
fn shared_rooted_source_tools_validate_before_publication() {
    let p = workspace("source-tool-root", false);
    let lib = r#"(module (func (export "value") (result i32) i32.const 42))"#;
    let app = "(module\n(import-source \"lib.watt\" \"value\" (func $v (result i32)))\n(func (export \"main\") (result i32) call $v))\n";
    put(&p, "src/lib.watt", lib);
    put(&p, "src/main.watt", app);
    put(&p, "src2/lib.watt", lib);
    put(
        &p,
        "src/escape.watt",
        &app.replace("lib.watt", "../src2/lib.watt"),
    );
    for op in ["doc --json", "lint --format json", "lint --style", "fmt"] {
        let expected = script(&p, &format!("{op} src/main.watt\n"), 0);
        assert_eq!(
            script(&p, &format!("{op} --root src src/main.watt\n"), 0),
            expected
        );
    }
    let before = p.read("dev");
    for raw in [
        "doc src/escape.watt --root src",
        "lint --root src src/escape.watt",
        "fmt src/escape.watt --write --root src",
        "fmt --root src --root src src/main.watt",
        "doc src/main.watt --root",
        "lint --root --style src/main.watt",
    ] {
        script(&p, &format!("{raw}\n"), 2);
        assert_eq!(p.read("dev"), before);
    }
    script(&p, "fmt --root src src/main.watt --check\n", 1);
    assert_eq!(p.read("dev"), before);
    let preview = script(&p, "fmt --root src src/main.watt\n", 0);
    assert_ne!(preview, app);
    script(
        &p,
        "cd src\nfmt --write main.watt --root .\nfmt --root . main.watt --check\n",
        0,
    );
    assert_eq!(shell(&p, &["cat", "src/main.watt"], 0), preview);
    script(&p, "fmt --root /home src/escape.watt --write\n", 0);
}

#[test]
fn shared_reports_reject_entries_outside_an_explicit_root() {
    let p = workspace("report-root", false);
    for (file, text) in [
        ("src/inside.watt", "(module $inside)"),
        ("src/last.watt", "(module $last (func (export \"last\")))"),
        ("src-other/outside.watt", "(module $outside)"),
    ] {
        p.put(file, text);
        put(&p, file, text);
    }

    let before = p.read("dev");
    for command in ["doc", "lint"] {
        let valid = [command, "src/inside.watt", "--root", "src/.", "--json"];
        assert_eq!(p.cli(&valid, 0), shell(&p, &valid, 0));
        let valid_text = [command, "src/inside.watt", "--root", "src"];
        let unscoped_text = [command, "src/inside.watt"];
        assert_eq!(p.cli(&valid_text, 0), p.cli(&unscoped_text, 0));
        assert_eq!(shell(&p, &valid_text, 0), shell(&p, &unscoped_text, 0));
        for options in [&[][..], &["--json"][..]] {
            for (root, file, diagnostic) in [
                (
                    "src",
                    "src-other/outside.watt",
                    "source outside requested root",
                ),
                ("missing", "src/inside.watt", "source directory not found"),
                (
                    "src/inside.watt",
                    "src/inside.watt",
                    "source directory not found",
                ),
            ] {
                let args = [&[command, file, "--root", root][..], options].concat();
                let guest = ["run", "--shell", "--disk", "dev", "shell.wasm", "--"];
                for invocation in [args.clone(), [&guest, args.as_slice()].concat()] {
                    let output = Command::new(env!("CARGO_BIN_EXE_watt"))
                        .current_dir(&p.0)
                        .args(&invocation)
                        .output()
                        .unwrap();
                    let error = String::from_utf8_lossy(&output.stderr);
                    assert_eq!(output.status.code(), Some(2), "{invocation:?}: {error}");
                    assert!(output.stdout.is_empty(), "{invocation:?}");
                    assert!(error.contains(diagnostic), "{invocation:?}: {error}");
                    assert!(
                        !error.contains("command trapped"),
                        "{invocation:?}: {error}"
                    );
                }
            }
        }
    }
    for flags in ["--json", "--style --json"] {
        let log = session(
            &p,
            &["--lint-batch"],
            &format!(
                "lint {flags} --root src src/inside.watt\n\
                 lint {flags} --root missing src/inside.watt\n\
                 lint {flags} --root src src-other/outside.watt\n\
                 lint {flags} --root src src/last.watt\n"
            ),
            2,
        );
        let expected: Vec<_> = ["src/inside.watt", "src/last.watt"]
            .into_iter()
            .map(|file| {
                let mut args = vec!["lint", "--root", "src", file];
                args.extend(flags.split_ascii_whitespace());
                shell(&p, &args, 0)
            })
            .collect();
        let reports: Vec<_> = log.lines().filter(|line| line.starts_with('{')).collect();
        assert_eq!(reports, [expected[0].trim_end(), expected[1].trim_end()]);
        assert!(log.contains("source directory not found"), "{log}");
        assert!(log.contains("source outside requested root"), "{log}");
        assert!(!log.contains("command trapped"), "{log}");
    }
    let unscoped = ["check", "src/inside.watt"];
    let private = [&["watt", "--compiler", "compiler.wasm"][..], &unscoped].concat();
    assert_eq!(shell(&p, &private, 0), shell(&p, &unscoped, 0));
    assert_eq!(p.read("dev"), before);
}

#[test]
fn shared_doc_formats_reject_conflicts_before_file_access() {
    let p = workspace("doc-format-options", false);
    let source = "(module $sample\n ;; Read a sample.\n ;; @todo Review limits.\n (func $read))\n";
    p.put("main.watt", source);
    put(&p, "main.watt", source);
    let before = p.read("dev");

    for (flags, marker) in [
        (&["--json"][..], "\"revision\":"),
        (&["--format", "json"][..], "\"revision\":"),
        (&["--json", "--format", "json"][..], "\"revision\":"),
        (
            &["--format", "json", "--json", "--json"][..],
            "\"revision\":",
        ),
        (&["--format", "tasks"][..], "Review limits."),
        (
            &["--format", "tasks", "--format", "tasks"][..],
            "Review limits.",
        ),
        (&["--format", "markdown"][..], "Read a sample."),
        (&[][..], "Read a sample."),
    ] {
        let args = [&["doc", "main.watt"][..], flags].concat();
        let report = p.cli(&args, 0);
        assert!(report.contains(marker), "{args:?}: {report}");
        assert_eq!(shell(&p, &args, 0), report, "{args:?}");
        if marker == "\"revision\":" {
            assert_eq!(p.cli(&["doc", "main.watt", "--json"], 0), report);
        }
    }

    for flags in [
        &["--json", "--format", "tasks"][..],
        &["--format", "markdown", "--json"][..],
        &["--format", "tasks", "--format", "markdown"][..],
        &["--json", "--format", "unknown"][..],
        &["--format", "unknown"][..],
        &["--format"][..],
        &["--format", "--strict", "tasks"][..],
        &["--format", "--root", ".", "json"][..],
        &["--format", "--external", "stub.watt", "json"][..],
    ] {
        let args = [
            &["doc", "missing.watt", "--external", "missing-stub.watt"][..],
            flags,
        ]
        .concat();
        let guest = ["run", "--shell", "--disk", "dev", "shell.wasm", "--"];
        for invocation in [args.clone(), [&guest, args.as_slice()].concat()] {
            let result = Command::new(env!("CARGO_BIN_EXE_watt"))
                .current_dir(&p.0)
                .args(&invocation)
                .output()
                .unwrap();
            let error = String::from_utf8_lossy(&result.stderr);
            assert_eq!(result.status.code(), Some(2), "{invocation:?}: {error}");
            assert!(result.stdout.is_empty(), "{invocation:?}");
            assert!(
                !error.contains("missing.watt") && !error.contains("missing-stub.watt"),
                "{invocation:?}: {error}"
            );
        }
    }
    assert_eq!(p.read("dev"), before);
}

#[test]
fn shared_doc_json_keeps_the_snapshot_on_a_type_error() {
    let p = workspace("doc-json-type-error", false);
    let valid = "(module $sample\n (func $read (export \"read\") (result i32) (i32.const 1)))\n";
    let invalid = valid.replace("i32.const", "i64.const");
    for (file, text) in [("src/valid.watt", valid), ("src/invalid.watt", &invalid)] {
        p.put(file, text);
        put(&p, file, text);
    }

    let before = p.read("dev");
    let report = |text: &str| serde_json::from_str::<serde_json::Value>(text).unwrap();
    for format in [&["--json"][..], &["--format", "json"][..]] {
        let valid_args = [&["doc", "--root", "src", "src/valid.watt"][..], format].concat();
        let expected = report(&p.cli(&valid_args, 0));
        assert_eq!(report(&shell(&p, &valid_args, 0)), expected);
        assert_eq!(expected["diagnostics"], serde_json::json!([]));

        let invalid_args = [&["doc", "--root", "src", "src/invalid.watt"][..], format].concat();
        let native = report(&p.cli(&invalid_args, 1));
        let guest = report(&shell(&p, &invalid_args, 1));
        for field in ["file", "revision", "symbols", "tasks"] {
            assert_eq!(guest[field], native[field], "{field}");
        }
        assert_eq!(guest["symbols"][0]["name"], "read");
        for view in [native, guest] {
            let diagnostics = view["diagnostics"].as_array().unwrap();
            assert_eq!(diagnostics.len(), 1);
            assert_eq!(diagnostics[0]["code"], "INVALID_SOURCE");
            assert_eq!(diagnostics[0]["file"], "src/invalid.watt");
            assert_eq!(diagnostics[0]["span"]["line"], 2);
            assert!(diagnostics[0]["message"].is_string());
        }
    }
    for flags in [
        &["--stdin"][..],
        &["--style"][..],
        &["--symbol", "read"][..],
    ] {
        let invalid = [
            &["doc", "--root", "src", "--json", "src/missing.watt"][..],
            flags,
        ]
        .concat();
        assert!(p.cli(&invalid, 2).contains("invalid watt doc arguments"));
        let error = shell(&p, &invalid, 2);
        assert!(error.contains("usage:"), "{error}");
        assert!(!error.contains("missing.watt"), "{error}");
    }
    let missing = ["doc", "--root", "src", "--json", "src/missing.watt"];
    assert!(p.cli(&missing, 2).contains("src/missing.watt"));
    let error = shell(&p, &missing, 2);
    assert!(error.contains("src/missing.watt"), "{error}");
    assert!(!error.contains("command trapped"), "{error}");
    assert_eq!(p.read("dev"), before);
}

#[test]
fn guest_snapshots_preserve_external_alias_inputs() {
    let p = workspace("alias-inputs", false);
    let json = |text: &str| serde_json::from_str::<serde_json::Value>(text).unwrap();
    let fixture = json(include_str!("external-docs.json"));
    for file in ["main.watt", "docs.watt"] {
        put(&p, file, fixture[file].as_str().unwrap());
    }
    let before = p.read("dev");
    let bind = ["exec", "source.wasm", "doc-bind", "main.watt", "docs.watt"];
    assert_eq!(shell(&p, &bind, 0), r#"["f","f"]"#);
    let entry = json(&shell(&p, &["query", "main.watt", "--symbol", "alias"], 0));
    let docs = json(&shell(&p, &["query", "docs.watt"], 0));
    assert_eq!(entry["module"], docs["module"]);
    assert_eq!(entry["symbols"][0]["name"], "f");
    for (index, name) in ["f", "alias"].iter().enumerate() {
        let symbol = &docs["symbols"][index];
        assert_eq!(symbol["name"], *name);
        let field = &symbol["fields"][0];
        assert_eq!(field["id"], format!("{name}/doc/since"));
        let span = if index == 0 {
            &fixture["related"][1]
        } else {
            &fixture["conflict"]
        };
        assert_eq!(&field["span"], span);
    }
    assert_eq!(p.read("dev"), before);
}

#[test]
fn guest_external_signatures_reject_incompatible_declarations() {
    let p = workspace("external-signatures", false);
    let bind = ["exec", "source.wasm", "doc-bind", "main.watt", "docs.watt"];
    put(
        &p,
        "main.watt",
        r#"(module $m
      (type $T (func (param i32) (result i32)))
      (func $f (type $T) local.get 0)
      (func $g (param $x i32) (result i32) local.get 0)
      (export "local" (func 0x1)))"#,
    );
    put(
        &p,
        "docs.watt",
        "(module $m (func $local (param $x i32) (result i32)) (func $f (param i32) (result i32)))",
    );
    assert_eq!(shell(&p, &bind, 0), r#"["g","f"]"#);
    for stub in [
        "(module $m (func $local (param $y i32) (result i32)))",
        "(module $m (func $g (param $x i32) (result f32)))",
        "(module $m (func $f (param $x i32) (result i32)))",
        "(module $m (func $f (param i32) (result i32)) (func $missing))",
        "(module $other)",
        "(module)",
    ] {
        put(&p, "docs.watt", stub);
        let before = p.read("dev");
        shell(&p, &bind, 2);
        assert_eq!(p.read("dev"), before);
    }
}

#[test]
fn shared_external_reports_match_native_merges() {
    let p = workspace("external-json", false);
    let json = |text: &str| serde_json::from_str::<serde_json::Value>(text).unwrap();
    let fixture = json(include_str!("external-docs.json"));
    for (main, docs, strict) in [
        (fixture["main.watt"].as_str().unwrap(), fixture["docs.watt"].as_str().unwrap(), 1),
        (include_str!("../examples/source/docs.watt"), "(module $prices\n;; @param {i64} cents Wrong\n;; @return {f32} Also wrong\n;; @since 1.0\n;; @todo Check price\n(func $double (param $cents i32) (result i32)))", 1),
        ("(module $m\n;; @todo Local\n;; @since 1\n(func $f))", "(module $m\n;; @todo Other\n;; @since 1\n;; @example A < B\n(func $f))", 1),
        ("(module $m\n;; @since 1\n(func $f))", "(module $m\n;; @since 1\n(func $f))", 0),
    ] {
        for (file, source) in [("src/main.watt", main), ("src/docs.watt", docs)] {
            p.put(file, source);
            put(&p, file, source);
        }
        let before = p.read("dev");
        for op in ["doc", "lint"] {
            let args = [op, "src/main.watt", "--external", "src/docs.watt", "--json", "--strict"];
            let expected = json(&p.cli(&args, strict));
            assert_eq!(json(&shell(&p, &args, strict)), expected);
            for format in ["markdown", "tasks"] {
                let args = [op, "src/main.watt", "--external", "src/docs.watt", "--format", format, "--strict"];
                assert_eq!(shell(&p, &args, strict), p.cli(&args, strict), "{op} {format}");
            }
            let line = format!("cd src\n{op} --external docs.watt --format json main.watt\n");
            assert_eq!(json(&script(&p, &line, 0)), expected);
        }
        assert_eq!(p.read("dev"), before);
    }
    for raw in [
        "doc src/main.watt --external missing.watt --json",
        "doc src/main.watt --external src/docs.watt --external src/docs.watt --json",
        "lint --external src/docs.watt src/main.watt --style",
        "doc src/main.watt --external",
    ] {
        script(&p, &format!("{raw}\n"), 2);
    }
}

#[test]
fn shared_external_doc_json_keeps_merged_fields_on_a_type_error() {
    let p = workspace("external-doc-type-error", false);
    let entry = "(module $sample\n (func $read (export \"read\") (result i32) (i64.const 1)))\n";
    let stub = "(module $sample\n ;; Read a sample.\n ;; @todo Review limits.\n (func $read (result i32)))\n";
    for (file, text) in [("src/main.watt", entry), ("docs/stub.watt", stub)] {
        p.put(file, text);
        put(&p, file, text);
    }

    let before = p.read("dev");
    let report = |text: &str| serde_json::from_str::<serde_json::Value>(text).unwrap();
    let args = [
        "doc",
        "--root",
        "src",
        "src/main.watt",
        "--external",
        "docs/stub.watt",
        "--json",
    ];
    let native = report(&p.cli(&args, 1));
    let guest = report(&shell(&p, &args, 1));
    for field in ["file", "revision", "symbols", "tasks"] {
        assert_eq!(native[field], guest[field], "{field}");
    }
    assert_eq!(guest["symbols"][0]["fields"][1]["file"], "docs/stub.watt");
    assert_eq!(guest["tasks"][0][3], "docs/stub.watt");
    assert_eq!(guest["diagnostics"][0]["code"], "INVALID_SOURCE");
    assert_eq!(guest["diagnostics"][0]["file"], "src/main.watt");
    assert_eq!(guest["diagnostics"][0]["span"]["line"], 2);
    let aliases = [&args[..], &["--format", "json"]].concat();
    assert_eq!(report(&shell(&p, &aliases, 1)), guest);

    let mut missing = args;
    missing[5] = "docs/missing.watt";
    for error in [p.cli(&missing, 2), shell(&p, &missing, 2)] {
        assert!(error.contains("docs/missing.watt"), "{error}");
        assert!(!error.contains("INVALID_SOURCE"), "{error}");
    }
    assert_eq!(p.read("dev"), before);
}

#[test]
fn shared_external_doc_text_keeps_merged_reports_on_a_type_error() {
    let p = workspace("external-doc-text-error", false);
    let entry = "(module $sample\n (func $read (export \"read\") (result i32) (i64.const 1)))\n";
    let valid = entry.replace("i64.const", "i32.const");
    let stub = "(module $sample\n ;; Read a sample.\n ;; @todo Review limits.\n (func $read (result i32)))\n";
    for (file, text) in [
        ("src/bad.watt", entry),
        ("src/good.watt", &valid),
        ("docs/stub.watt", stub),
    ] {
        p.put(file, text);
        put(&p, file, text);
    }

    let before = p.read("dev");
    let streams = |prefix: &[&str], args: &[&str], status| {
        let output = Command::new(env!("CARGO_BIN_EXE_watt"))
            .current_dir(&p.0)
            .args(prefix.iter().chain(args))
            .output()
            .unwrap();
        let out = String::from_utf8(output.stdout).unwrap();
        let error = String::from_utf8(output.stderr).unwrap();
        assert_eq!(
            output.status.code(),
            Some(status),
            "{args:?}: {out} {error}"
        );
        (out, error)
    };
    let guest = ["run", "--shell", "--disk", "dev", "shell.wasm", "--"];
    for (flags, marker) in [
        (&[][..], "Read a sample."),
        (&["--format", "markdown"][..], "Read a sample."),
        (
            &["--format", "tasks"][..],
            "docs/stub.watt:3:5 TODO Review limits.",
        ),
    ] {
        let mut args = [
            &[
                "doc",
                "--root",
                "src",
                "src/good.watt",
                "--external",
                "docs/stub.watt",
            ][..],
            flags,
        ]
        .concat();
        let expected = streams(&[], &args, 0);
        assert_eq!(streams(&guest, &args, 0), expected);
        assert!(expected.0.contains(marker));
        args[3] = "src/bad.watt";
        for prefix in [&[][..], &guest[..]] {
            let (out, error) = streams(prefix, &args, 1);
            assert_eq!(out, expected.0);
            assert!(
                error.contains("src/bad.watt:2:") && error.contains("INVALID_SOURCE"),
                "{error}"
            );
        }
        args[5] = "docs/missing.watt";
        for prefix in [&[][..], &guest[..]] {
            let (out, error) = streams(prefix, &args, 2);
            assert!(
                out.is_empty() && error.contains("docs/missing.watt"),
                "{out} {error}"
            );
        }
    }
    assert_eq!(p.read("dev"), before);
}

#[test]
fn checked_query_rejects_an_invalid_explicit_root_before_reporting() {
    let p = workspace("checked-query-root", false);
    for (file, text) in [
        ("src/main.watt", "(module $inside)"),
        ("src/broken.watt", "(module (func $kept bad.op))"),
        (
            "src-extra/main.watt",
            "(module $outside (func $outside_symbol))",
        ),
    ] {
        p.put(file, text);
        put(&p, file, text);
    }

    let before = p.read("dev");
    let input = ["query", "src/main.watt", "--root", "src/."];
    assert_eq!(p.cli(&input, 0), shell(&p, &input, 0));
    let draft = ["query", "src/draft.watt", "--stdin", "--root", "src"];
    let text = "(module $draft)";
    assert_eq!(
        with_input(&p, &draft, text, 0),
        session(&p, &draft, text, 0)
    );
    assert!(!p.0.join("src/draft.watt").exists());
    let broken = ["query", "src/broken.watt", "--root", "src"];
    for report in [p.cli(&broken, 0), shell(&p, &broken, 0)] {
        let report: serde_json::Value = serde_json::from_str(&report).unwrap();
        assert_eq!(report["symbols"][0]["name"], "kept");
        assert_eq!(report["diagnostics"][0]["code"], "INVALID_SOURCE");
    }

    for (root, file, diagnostic) in [
        (
            "src",
            "src-extra/main.watt",
            "source outside requested root",
        ),
        ("missing", "src/main.watt", "source directory not found"),
        (
            "src/main.watt",
            "src/main.watt",
            "source directory not found",
        ),
    ] {
        let args = ["query", file, "--root", root];
        for error in [p.cli(&args, 2), shell(&p, &args, 2)] {
            assert!(error.contains(diagnostic), "{error}");
            assert!(!error.contains("outside_symbol"));
        }
    }
    for (root, file) in [
        ("missing", "draft.watt"),
        ("src", "src/nonexistent/draft.watt"),
        ("src/main.watt", "src/main.watt/draft.watt"),
    ] {
        let args = ["query", file, "--stdin", "--root", root];
        for error in [with_input(&p, &args, "", 2), session(&p, &args, "", 2)] {
            assert!(error.contains("directory not found"), "{error}");
        }
    }
    let missing_file = ["query", "src/missing.watt", "--root", "src"];
    assert!(p.cli(&missing_file, 2).contains("src/missing.watt"));
    assert!(shell(&p, &missing_file, 2).contains("src/missing.watt"));
    let raw = [
        "query",
        "src-extra/main.watt",
        "--root",
        "src",
        "--format",
        "source",
    ];
    assert_eq!(p.cli(&raw, 0), shell(&p, &raw, 0));
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("../src-extra/main.watt", p.0.join("src/alias.watt")).unwrap();
        let error = p.cli(&["query", "src/alias.watt", "--root", "src"], 2);
        assert!(error.contains("source outside requested root"), "{error}");
        assert!(!error.contains("outside_symbol"));
    }
    assert_eq!(p.read("dev"), before);
}

#[test]
fn failed_external_and_layout_requests_leave_the_workspace_usable() {
    use serde_json::json;

    let p = workspace("editor-record-limit", false);
    let text = "(module (record $Cell (field $value i32)))";
    put(&p, "a.watt", text);
    let before = p.read("dev");
    let absent = ["doc", "a.watt", "--external", "absent/stub.watt", "--json"];
    let error = shell(&p, &absent, 2);
    assert!(error.contains("directory not found"), "{error}");

    // Both names fit the shell. Only the first fits the separate compiler
    // request, including the four NUL terminators in its 3584-byte argv.
    let used = b"compiler.wasm\0record-layout\0input.watt\0\0".len();
    let fits = "x".repeat(3584 - used);
    let too_long = format!("{fits}x");
    let query = |name| shell(&p, &["query", "a.watt", "--type", name], 2);
    let unknown = query(&fits);
    assert!(unknown.contains("unknown record"), "{unknown}");
    let overflow = query(&too_long);
    assert!(overflow.contains("record layout failed"), "{overflow}");

    let document = json!({"uri":"untitled:a.watt","version":1,"text":text});
    let select = |id, name: &str| {
        json!({"jsonrpc":"2.0","id":id,"method":"watt/query",
            "params":{"textDocument":{"uri":"untitled:a.watt"},"select":format!("(type \"{name}\")")}})
    };
    let requests = [
        json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{}}),
        json!({"jsonrpc":"2.0","method":"textDocument/didOpen","params":{"textDocument":document}}),
        select(1, &too_long),
        select(2, "Cell"),
        json!({"jsonrpc":"2.0","id":3,"method":"shutdown"}),
        json!({"jsonrpc":"2.0","method":"exit"}),
    ];
    let input = requests
        .iter()
        .map(|request| {
            let body = request.to_string();
            format!("Content-Length: {}\r\n\r\n{body}", body.len())
        })
        .collect::<String>();
    let wire = session(&p, &["lsp"], &input, 0);
    assert_eq!(wire.matches("record layout failed").count(), 1, "{wire}");
    assert!(wire.contains(r#""offset":0"#), "{wire}");
    assert_eq!(p.read("dev"), before);
}

fn lsp_replies(wire: &str) -> Vec<serde_json::Value> {
    let mut bytes = wire.as_bytes();
    let mut replies = Vec::new();
    while !bytes.is_empty() {
        let at = bytes.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let header = std::str::from_utf8(&bytes[..at]).unwrap();
        let size: usize = header
            .strip_prefix("Content-Length: ")
            .unwrap()
            .parse()
            .unwrap();
        replies.push(serde_json::from_slice(&bytes[at + 4..at + 4 + size]).unwrap());
        bytes = &bytes[at + 4 + size..];
    }
    replies
}

#[test]
fn record_query_reports_layout_for_saved_and_open_sources() {
    use serde_json::{json, Value};

    let p = workspace("record-query", false);
    let record = "(record $Coast (size 512)\r\n    (field $bores (readonly i64) offset=472))";
    let source = format!(
        "(module\r\n  (generic $Box (param $T scalar) (record $Box (field $value $T)))\r\n  (; café 🛶 ;) {record}\r\n  (specialize $Wide $Box i64))"
    );

    p.put("coast.watt", &source);
    put(&p, "coast.watt", &source);
    let legacy = "(module (func $--type (export \"probe\") (result i32) i32.const 5))";
    p.put("symbol.watt", legacy);
    put(&p, "symbol.watt", legacy);
    let symbol = ["query", "symbol.watt", "--symbol", "--type"];
    let host: Value = serde_json::from_str(&p.cli(&symbol, 0)).unwrap();
    let guest: Value = serde_json::from_str(&shell(&p, &symbol, 0)).unwrap();
    assert_eq!(host, guest);
    assert_eq!(host["symbols"][0]["name"], "--type");
    let before = p.read("dev");
    let args = ["query", "coast.watt", "--type", "Coast"];
    let saved = p.cli(&args, 0);
    assert_eq!(shell(&p, &args, 0), saved);
    let report: Value = serde_json::from_str(&saved).unwrap();
    let layout = &report["type"];
    let field = &layout["fields"][0];
    assert_eq!(layout["size"], 512);
    assert_eq!(layout["alignment"], 8);
    assert_eq!(field["offset"], 472);
    assert_eq!(field["readonly"], true);
    let record_start = source.find(record).unwrap();
    assert_eq!(layout["span"]["start"], record_start);
    assert_eq!(layout["span"]["end"], record_start + record.len());
    let start = field["span"]["start"].as_u64().unwrap() as usize;
    let end = field["span"]["end"].as_u64().unwrap() as usize;
    assert_eq!(
        &source[start..end],
        "(field $bores (readonly i64) offset=472)"
    );

    let unknown = ["query", "coast.watt", "--type", "missing"];
    for error in [p.cli(&unknown, 2), shell(&p, &unknown, 2)] {
        assert!(error.contains("unknown record missing"), "{error}");
    }
    let conflict = [
        "query",
        "coast.watt",
        "--type",
        "Coast",
        "--format",
        "source",
    ];
    p.cli(&conflict, 2);
    shell(&p, &conflict, 2);
    p.cli(&["query", "coast.watt", "--type", "$"], 2);
    p.cli(
        &["query", "coast.watt", "--format", "--type", "Coast", "json"],
        2,
    );

    let draft = source.replace("472", "480");
    let bad = source.replace("472", "473");
    let uri = "untitled:coast.watt";
    let frame = |value: Value| {
        let body = value.to_string();
        format!("Content-Length: {}\r\n\r\n{body}", body.len())
    };
    let select = |name| {
        json!({"jsonrpc":"2.0","id":name,"method":"watt/query",
        "params":{"textDocument":{"uri":uri},"select":name}})
    };
    let input = [
        json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{}}),
        json!({"jsonrpc":"2.0","method":"textDocument/didOpen",
            "params":{"textDocument":{"uri":uri,"version":1,"text":draft}}}),
        select(r#"(type "Coast")"#),
        select(r#"(type "missing")"#),
        select("(type Coast)"),
        select(r#"(type "Coast""#),
        select(r#"(type "$")"#),
        json!({"jsonrpc":"2.0","method":"textDocument/didChange","params":{
            "textDocument":{"uri":uri,"version":2},"contentChanges":[{"text":bad}]}}),
        json!({"jsonrpc":"2.0","id":2,"method":"watt/query","params":{
            "textDocument":{"uri":uri},"select":r#"(type "Coast")"#}}),
        json!({"jsonrpc":"2.0","method":"textDocument/didChange","params":{
            "textDocument":{"uri":uri,"version":3},"contentChanges":[{"text":draft}]}}),
        json!({"jsonrpc":"2.0","id":3,"method":"watt/query","params":{
            "textDocument":{"uri":uri},"select":r#"(type "Coast")"#}}),
        json!({"jsonrpc":"2.0","id":1,"method":"shutdown"}),
        json!({"jsonrpc":"2.0","method":"exit"}),
    ]
    .into_iter()
    .map(frame)
    .collect::<String>();
    for wire in [
        with_input(&p, &["lsp"], &input, 0),
        session(&p, &["lsp"], &input, 0),
    ] {
        let replies = lsp_replies(&wire);
        let result = |id: u32| &replies.iter().find(|r| r["id"] == id).unwrap()["result"];
        assert_eq!(result(2).get("type"), Some(&Value::Null));
        assert_eq!(result(2)["diagnostics"][0]["code"], "INVALID_SOURCE");
        assert_eq!(result(3)["type"]["fields"][0]["offset"], 480);
        let initial = replies
            .iter()
            .find(|r| r["id"] == r#"(type "Coast")"#)
            .unwrap();
        assert_eq!(initial["result"]["type"]["fields"][0]["offset"], 480);
        assert!(wire.contains("unknown record missing"), "{wire}");
        assert_eq!(wire.matches(r#""code":-32602"#).count(), 4, "{wire}");
    }
    let input = ["query", "coast.watt", "--type", "Coast", "--stdin"];
    for report in [
        with_input(&p, &input, &bad, 0),
        session(&p, &input, &bad, 0),
    ] {
        let report: Value = serde_json::from_str(&report).unwrap();
        assert!(report["type"].is_null());
        assert_eq!(report["diagnostics"][0]["code"], "INVALID_SOURCE");
    }
    assert_eq!(p.read("dev"), before);
}

#[test]
fn assert_checks_editor_drafts_without_changing_production_wasm() {
    use serde_json::json;

    let p = workspace("static-assert", false);
    let bare = "(module (func (export \"probe\") (result i32) (i32.const 5)))";
    let good = "(module\r\n  (func (export \"probe\") (result i32)\r\n    (; café 🛶 ;) (assert (i32.const 1))\r\n    (i32.const 5)))";
    let bad = good.replace("(i32.const 1)", "(i32.const 0)");
    p.put("bare.wat", bare);
    p.put("asserted.wat", good);
    put(&p, "asserted.wat", good);
    put(&p, "bare.wat", bare);
    p.cli(&["build", "bare.wat", "-o", "bare.wasm"], 0);
    p.cli(&["build", "asserted.wat", "-o", "asserted.wasm"], 0);
    assert_eq!(p.read("bare.wasm"), p.read("asserted.wasm"));
    for file in ["bare", "asserted"] {
        shell(
            &p,
            &[
                "build",
                &format!("{file}.wat"),
                "-o",
                &format!("{file}.wasm"),
            ],
            0,
        );
    }
    let read = |file| {
        let out = Command::new(env!("CARGO_BIN_EXE_watt"))
            .current_dir(&p.0)
            .args(["disk", "cat", "dev", file])
            .output()
            .unwrap();
        assert!(out.status.success());
        out.stdout
    };
    assert_eq!(read("bare.wasm"), read("asserted.wasm"));
    let before = p.read("dev");
    let uri = "untitled:asserted.wat";
    let doc = json!({"uri":uri});
    let requests = [
        json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{}}),
        json!({"jsonrpc":"2.0","method":"textDocument/didOpen",
            "params":{"textDocument":{"uri":uri,"text":bad,"version":1}}}),
        json!({"jsonrpc":"2.0","id":1,"method":"watt/query","params":{"textDocument":doc}}),
        json!({"jsonrpc":"2.0","method":"textDocument/didChange",
            "params":{"textDocument":{"uri":uri,"version":2},"contentChanges":[{"text":good}]}}),
        json!({"jsonrpc":"2.0","id":2,"method":"watt/query","params":{"textDocument":doc}}),
        json!({"jsonrpc":"2.0","id":3,"method":"shutdown"}),
        json!({"jsonrpc":"2.0","method":"exit"}),
    ];
    let input = requests
        .iter()
        .map(|message| {
            let body = message.to_string();
            format!("Content-Length: {}\r\n\r\n{body}", body.len())
        })
        .collect::<String>();
    for wire in [
        with_input(&p, &["lsp"], &input, 0),
        session(&p, &["lsp"], &input, 0),
    ] {
        let replies = lsp_replies(&wire);
        let failure = &replies.iter().find(|r| r["id"] == 1).unwrap()["result"]["diagnostics"][0];
        assert_eq!(failure["code"], "INVALID_SOURCE");
        assert!(
            failure["message"]
                .as_str()
                .unwrap()
                .contains("ASSERT_FALSE"),
            "{failure}"
        );
        assert_eq!(failure["span"]["start"], bad.find("(assert").unwrap());
        assert_eq!(
            replies.iter().find(|r| r["id"] == 2).unwrap()["result"]["diagnostics"],
            json!([])
        );
    }
    assert_eq!(p.read("dev"), before);
}

#[test]
fn dynamic_assert_evaluates_once_and_has_the_same_bytes_as_a_wasm_trap() {
    let p = workspace("dynamic-assert", false);
    let source = r#"(module
      (global $n (mut i32) (i32.const 0))
      (func $predicate (param $v i32) (result i32)
        (global.set $n (i32.add (global.get $n) (i32.const 1)))
        (local.get $v))
      (func (export "probe") (param $v i32) (result i32)
        (assert (i32.const 1))
        (assert (call $predicate (local.get $v)))
        (global.get $n)))"#;
    let manual = source
        .replace("(module", "(module (distinct $Typed i32)")
        .replace("(assert (i32.const 1))", "")
        .replace(
            "(assert (call $predicate (local.get $v)))",
            "(if (i32.eqz (call $predicate (local.get $v))) (then unreachable))",
        );
    for (name, code) in [("asserted.watt", source), ("manual.watt", manual.as_str())] {
        p.put(name, code);
        put(&p, name, code);
    }
    for (file, output) in [
        ("asserted.watt", "asserted.wasm"),
        ("manual.watt", "manual.wasm"),
    ] {
        p.cli(&["check", file], 0);
        p.cli(&["build", file, "-o", output], 0);
        shell(&p, &["check", file], 0);
        shell(&p, &["build", file, "-o", output], 0);
    }
    let bytes = p.read("asserted.wasm");
    assert_eq!(bytes, p.read("manual.wasm"));
    for file in ["asserted.wasm", "manual.wasm"] {
        let guest = Command::new(env!("CARGO_BIN_EXE_watt"))
            .current_dir(&p.0)
            .args(["disk", "cat", "dev", file])
            .output()
            .unwrap();
        assert!(guest.status.success());
        assert_eq!(bytes, guest.stdout);
    }

    let engine = wasmtime::Engine::default();
    let module = wasmtime::Module::from_binary(&engine, &bytes).unwrap();
    let mut store = wasmtime::Store::new(&engine, ());
    let instance = wasmtime::Instance::new(&mut store, &module, &[]).unwrap();
    let probe = instance
        .get_typed_func::<i32, i32>(&mut store, "probe")
        .unwrap();
    assert_eq!(probe.call(&mut store, 2).unwrap(), 1);
    let trap = probe.call(&mut store, 0).unwrap_err();
    assert_eq!(
        trap.downcast_ref::<wasmtime::Trap>(),
        Some(&wasmtime::Trap::UnreachableCodeReached)
    );
    assert_eq!(probe.call(&mut store, -1).unwrap(), 3);

    for (operand, code) in [
        ("(i32.const 0)", "ASSERT_FALSE"),
        ("(local.get 0)", "TYPE_MISMATCH"),
        (
            "(i32.div_s (i32.const -2147483648) (i32.const -1))",
            "ASSERT_TRAP",
        ),
    ] {
        let bad = format!("(module (func (param i64) (assert {operand})))");
        p.put("bad.watt", &bad);
        put(&p, "bad.watt", &bad);
        for diagnostic in [
            p.cli(&["check", "bad.watt"], 2),
            shell(&p, &["check", "bad.watt"], 2),
        ] {
            assert!(diagnostic.contains(code), "{diagnostic}");
        }
    }
    p.put("old.watt", "(module (static_assert (i32.const 1)))");
    p.cli(&["check", "old.watt"], 2);
}

#[test]
fn shared_query_reads_unsaved_text_without_publishing() {
    let p = workspace("draft-query", false);
    let saved = "(module $saved)";
    let draft = ";; λ\r\n(module $draft (func $f (export \"a\") (result i32) i32.const 5))\r\n";
    put(&p, "main.watt", saved);
    p.put("main.watt", saved);
    let library = r#"(module (func (export "foo")))"#;
    put(&p, "lib.watt", library);
    p.put("lib.watt", library);
    let linked = r#"(module (import-source "lib.watt" "foo" (func $f)))"#;
    let before = p.read("dev");
    for name in ["main.watt", "new.watt"] {
        let inspect = ["query", "--stdin", name, "--root", "."];
        let report = session(&p, &inspect, linked, 0);
        assert_eq!(report, with_input(&p, &inspect, linked, 0));
        assert_eq!(
            report.contains("source imports require a workspace"),
            name == "new.watt"
        );
        let args = ["query", "--stdin", name, "--symbol", "a"];
        let expected = with_input(&p, &args, draft, 0);
        let actual = session(&p, &args, draft, 0);
        assert_eq!(actual, expected);
        let report: serde_json::Value = serde_json::from_str(&actual).unwrap();
        assert_eq!(report["module"], "$draft");
        assert_eq!(report["file"], name);
        assert_eq!(
            session(
                &p,
                &["query", name, "--format", "source", "--stdin"],
                draft,
                0
            ),
            draft
        );
    }
    let invalid = "(module $m\n ;; λ\n (func $f bad.op))";
    let view = session(
        &p,
        &["query", "--root", ".", "--stdin", "main.watt"],
        invalid,
        0,
    );
    let view: serde_json::Value = serde_json::from_str(&view).unwrap();
    assert_eq!(view["symbols"][0]["name"], "f");
    let error = &view["diagnostics"][0];
    assert_eq!(error["code"], "INVALID_SOURCE", "{view}");
    assert_eq!(
        error["span"],
        serde_json::json!({"line":3,"column":11,"start":28,"end":29}),
        "{view}"
    );
    for bad in ["", "(module"] {
        session(&p, &["query", "--stdin", "main.watt"], bad, 2);
        with_input(&p, &["query", "--stdin", "main.watt"], bad, 2);
    }
    shell(&p, &["query", "main.watt", "--stdin", "--stdin"], 2);
    p.cli(&["query", "main.watt", "--stdin", "--stdin"], 2);
    assert_eq!(p.read("main.watt"), saved.as_bytes());
    assert_eq!(p.read("dev"), before);
    command(
        &p,
        "compiler",
        r#"(module (import "wasi_snapshot_preview1" "proc_exit" (func $exit (param i32)))
        (memory (export "memory") 1) (func (export "_start") i32.const 1 call $exit))"#,
    );
    let json = shell(&p, &["query", "main.watt"], 0);
    assert!(json.contains("Compiler rejected source"), "{json}");
    let old_shell = include_str!("../bootstrap/shell.watt").replace("inspect2", "inspect");
    let old_source = include_str!("../bootstrap/source.watt").replace("query-input", "old-input");
    command(&p, "shell", &old_shell);
    command(&p, "source", &old_source);
    assert!(shell(&p, &["query", "main.watt"], 0).contains("$saved"));
    command(&p, "shell", include_str!("../bootstrap/shell.watt"));
    let source = include_str!("../bootstrap/source.watt");
    for (old, replacement) in [
        (
            "(func $snapshot (local $id i32)",
            "(func $snapshot (local $id i32) unreachable",
        ),
        ("(call $query_input)", "(call $literal (i32.const 60600))"),
    ] {
        assert_eq!(
            source.matches(old).count(),
            1,
            "expected one mutation site: {old}"
        );
        let custom = source.replacen(old, replacement, 1);
        command(&p, "source", &custom);
        let before = p.read("dev");
        shell(&p, &["query", "main.watt"], 2);
        assert_eq!(p.read("dev"), before);
    }
    command(&p, "source", source);
    let trap = r#"(module (memory (export "memory") 1) (func (export "_start") unreachable))"#;
    for tool in ["compiler", "source"] {
        command(&p, tool, trap);
        let before = p.read("dev");
        shell(&p, &["query", "main.watt"], 2);
        assert_eq!(p.read("dev"), before);
    }
}

#[test]
fn shared_expand_preserves_macro_maps_and_private_helpers() {
    let p = workspace("macro-map", false);
    let source = include_str!("expand-macro.wat.txt");
    put(&p, "src/main.watt", source);
    p.put("main.watt", source);
    let plain = p.cli(&["expand", "main.watt"], 0);
    let before = p.read("dev");
    assert_eq!(
        shell(&p, &["expand", "src/main.watt", "--root", "src"], 0),
        plain
    );
    let report = shell(&p, &["expand", "--json", "src/main.watt"], 0);
    let parse = |s: &str| serde_json::from_str::<serde_json::Value>(s).unwrap();
    assert_eq!(
        parse(&report),
        parse(&p.cli(&["expand", "main.watt", "--json"], 0))
    );
    assert_eq!(p.read("dev"), before);
    put(&p, "expanded.watt", &plain);
    assert_eq!(shell(&p, &["run", "expanded.watt"], 0), "42\n");
    for bad in [
        source.replace("0x0", "0x1"),
        source.replace("i32.add", "bad.op"),
        source.replace("macro $inc", "macro $twice"),
    ] {
        put(&p, "bad.watt", &bad);
        let before = p.read("dev");
        let error = shell(&p, &["expand", "bad.watt"], 2);
        if bad.contains("bad.op") {
            assert!(
                error.contains("bad.watt:7:37 (defined at bad.watt:5:3)"),
                "{error}"
            );
        }
        assert_eq!(p.read("dev"), before);
    }
    shell(&p, &["expand", "--json", "--json", "src/main.watt"], 2);
    let effect = include_str!("../examples/source/macro.watt");
    put(&p, "macro.watt", effect);
    let output = shell(&p, &["expand", "macro.watt"], 0);
    put(&p, "expanded.watt", &output);
    assert_eq!(shell(&p, &["run", "expanded.watt"], 0), "917\n");
    put(
        &p,
        "macro.watt",
        &source.replace("i32.const 39", "unreachable"),
    );
    let output = shell(&p, &["expand", "macro.watt"], 0);
    put(&p, "expanded.watt", &output);
    assert!(shell(&p, &["run", "expanded.watt"], 2).contains("unreachable"));
    let trap = r#"(module (memory (export "memory") 1) (func (export "_start") unreachable))"#;
    command(&p, "compiler", trap);
    let before = p.read("dev");
    shell(&p, &["expand", "src/main.watt"], 2);
    assert_eq!(p.read("dev"), before);
}

#[test]
fn shared_expand_pipeline_matches_native_order_results_and_traps() {
    let p = workspace("pipeline-map", false);
    let source = include_str!("../examples/source/pipeline.watt");
    let expression = "(pipeline (values -2 1 3) (filter $positive) (map $square) (reduce $add))";
    let pair = source
        .replace(expression, &format!("(i32.add {expression} {expression})"))
        .replace("expect 10", "expect 20");
    for (program, expected) in [(source, "10\n"), (pair.as_str(), "20\n")] {
        p.put("pipe.watt", program);
        put(&p, "pipe.watt", program);
        for staged in [false, true] {
            let mut args = vec!["expand", "pipe.watt", "--json"];
            if staged {
                args.push("--unfused");
            }
            let before = p.read("dev");
            let parse = |s: &str| serde_json::from_str::<serde_json::Value>(s).unwrap();
            let report = parse(&shell(&p, &args, 0));
            assert_eq!(report, parse(&p.cli(&args, 0)));
            assert_eq!(p.read("dev"), before);
            put(&p, "out.watt", report["text"].as_str().unwrap());
            assert_eq!(shell(&p, &["run", "out.watt"], 0), expected);
        }
    }
    let order = include_str!("pipeline-order.wat.txt");
    put(&p, "order.watt", order);
    p.put("order.watt", order);
    assert!(shell(&p, &["expand", "order.watt"], 2).contains("UNSAFE_FUSION"));
    let args = ["expand", "order.watt", "--unfused"];
    let result = shell(&p, &args, 0);
    assert_eq!(result, p.cli(&args, 0));
    put(&p, "order-out.watt", &result);
    assert_eq!(shell(&p, &["run", "order-out.watt"], 0), "112233\n");
    let trap = source.replace(
        "local.get 0 local.get 0 i32.mul",
        "local.get 0 i32.const 0 i32.div_s",
    );
    put(&p, "trap.watt", &trap);
    let failure = shell(&p, &["expand", "trap.watt"], 2);
    assert!(
        failure.contains("trap.watt:10:5 UNSAFE_FUSION"),
        "{failure}"
    );
    let out = shell(&p, &["expand", "--unfused", "trap.watt"], 0);
    put(&p, "trap-out.watt", &out);
    assert!(shell(&p, &["run", "trap-out.watt"], 2).contains("divide by zero"));
    for bad in [
        source.replace("(map $square)", ""),
        source.replace("values -2 1 3", "values 2147483648"),
        source.replace("(map $square)", "(map $add)"),
        source.replace(
            "(func (export \"main\")",
            "(export \"leak\" (func 0x4)) (func (export \"main\")",
        ),
    ] {
        put(&p, "bad.watt", &bad);
        shell(&p, &["expand", "bad.watt"], 2);
    }
    shell(&p, &["expand", "pipe.watt", "--unfused", "--unfused"], 2);
}

#[test]
fn shared_query_expands_without_replacing_editor_coordinates() {
    let p = workspace("lower-query", false);
    let macros = include_str!("expand-macro.wat.txt");
    let pipeline = include_str!("../examples/source/pipeline.watt");
    put(&p, "main.watt", macros);
    p.put("main.watt", macros);
    let before = p.read("dev");
    let parse = |s: &str| serde_json::from_str::<serde_json::Value>(s).unwrap();
    let saved = ["query", "main.watt"];
    assert_eq!(parse(&shell(&p, &saved, 0)), parse(&p.cli(&saved, 0)));
    for name in ["main.watt", "new.watt"] {
        let args = ["query", name, "--stdin"];
        assert_eq!(
            parse(&session(&p, &args, pipeline, 0)),
            parse(&with_input(&p, &args, pipeline, 0))
        );
        let broken = macros.replace("i32.add", "bad.op");
        let view = parse(&session(&p, &args, &broken, 0));
        let diagnostic = &view["diagnostics"][0];
        assert_eq!(
            diagnostic["span"]["start"],
            broken.find("$inc (i32.const 39)").unwrap(),
            "{view}"
        );
        assert_eq!(diagnostic["related"][0], name);
        assert_eq!(diagnostic["related"][1]["line"], 5);
        assert_eq!(view["symbols"].as_array().unwrap().len(), 1);
    }
    let args = ["query", "main.watt", "--stdin"];
    let broken = macros.replace("i32.const 39", "bad.op");
    let view = parse(&session(&p, &args, &broken, 0));
    assert_eq!(
        view["diagnostics"][0]["span"]["start"],
        broken.find("bad.op").unwrap(),
        "{view}"
    );
    assert!(view["diagnostics"][0].get("related").is_none());
    let unsafe_stage = pipeline.replace("i32.mul", "i32.div_s");
    let view = parse(&session(&p, &args, &unsafe_stage, 0));
    let diagnostic = &view["diagnostics"][0];
    assert_eq!(
        diagnostic["span"]["start"],
        unsafe_stage.find("(pipeline").unwrap()
    );
    assert!(diagnostic["message"]
        .as_str()
        .unwrap()
        .contains("UNSAFE_FUSION"));
    assert_eq!(p.read("dev"), before);
}

#[test]
fn shared_query_prepares_reachable_source_imports_only() {
    let p = workspace("query-imports", false);
    let mut files: std::collections::BTreeMap<String, String> =
        serde_json::from_str(include_str!("query-imports.json")).unwrap();
    let pipeline = include_str!("../examples/source/pipeline.watt");
    files.insert("src/pipeline.watt".into(), pipeline.into());
    for (name, text) in &files {
        put(&p, name, text);
        p.put(name, text);
    }
    let parse = |s: &str| serde_json::from_str::<serde_json::Value>(s).unwrap();
    let args = ["query", "src/main.watt", "--root", "src"];
    put(&p, "main.watt", "(module)");
    assert_eq!(shell(&p, &["expand", "--root", "."], 0), "(module)");
    shell(&p, &["run", "--root", "."], 2);
    let before = p.read("dev");
    let view = parse(&shell(&p, &args, 0));
    assert_eq!(view, parse(&p.cli(&args, 0)));
    assert_eq!(view["diagnostics"], serde_json::json!([]));
    let expand = ["expand", "src/main.watt", "--root", "src"];
    assert_eq!(shell(&p, &expand, 0), p.cli(&expand, 0));
    let staged = [
        "expand",
        "src/lib/bridge.watt",
        "--root",
        "src",
        "--json",
        "--unfused",
    ];
    assert_eq!(parse(&shell(&p, &staged, 0)), parse(&p.cli(&staged, 0)));
    shell(
        &p,
        &["expand", "src/lib/bridge.watt", "--root", "src/lib"],
        2,
    );
    let draft = files["src/main.watt"]
        .replace("call $get", "($id (call $get))")
        .replace(
            "(func (export",
            "(macro $id (param i32) (result i32) local.get 0) (func (export",
        );
    let input = ["query", "src/main.watt", "--stdin", "--root", "src"];
    assert_eq!(
        parse(&session(&p, &input, &draft, 0)),
        parse(&with_input(&p, &input, &draft, 0))
    );
    for bad in [
        "missing.watt",
        "/home/src/lib/bridge.watt",
        "../../unmounted.watt",
        "lib/bridge.wasm",
        "main.watt",
    ] {
        let source = files["src/main.watt"].replace("lib/bridge.watt", bad);
        let invalid = parse(&session(&p, &input, &source, 0));
        assert_eq!(
            invalid["diagnostics"][0]["code"], "INVALID_SOURCE",
            "{invalid}"
        );
    }
    assert_eq!(p.read("dev"), before);
    let invalid = "(module (func (export \"main\") (result i32) call $missing))";
    put(&p, "src/pipeline.watt", invalid);
    p.put("src/pipeline.watt", invalid);
    let native = parse(&p.cli(&args, 0));
    let linked = parse(&shell(&p, &args, 0));
    for result in [native, linked] {
        let diagnostic = &result["diagnostics"][0];
        assert_eq!(diagnostic["file"], "src/main.watt");
        assert_eq!(
            diagnostic["span"],
            serde_json::json!({"line":2,"column":3,"start":10,"end":11}),
            "{result}"
        );
    }
    let multiple = draft.replace(
        "(module\n",
        "(module\n  (macro $unused)\n  (import-source \"ok.watt\" \"ok\" (func $ok))\n",
    );
    put(&p, "src/ok.watt", "(module (func (export \"ok\")))");
    put(&p, "src/main.watt", &multiple);
    let at = multiple.rfind("(import-source").unwrap();
    for broken in [pipeline.replace("i32.mul", "i32.div_s"), "(module".into()] {
        put(&p, "src/pipeline.watt", &broken);
        let before = p.read("dev");
        let view = parse(&shell(&p, &args, 0));
        shell(&p, &expand, 2);
        let diagnostic = &view["diagnostics"][0];
        assert_eq!(diagnostic["span"]["start"], at, "{view}");
        assert_eq!(diagnostic["span"]["line"], 4);
        assert!(diagnostic.get("related").is_none());
        assert_eq!(diagnostic["code"], "INVALID_SOURCE");
        assert!(
            diagnostic["message"]
                .as_str()
                .unwrap()
                .contains("src/pipeline.watt"),
            "{view}"
        );
        assert_eq!(p.read("dev"), before);
    }
}

#[test]
fn shared_patch_previews_and_publishes_only_checked_revisions() {
    let p = workspace("field-patch", false);
    let source = include_str!("../examples/source/docs.watt");
    let patch = include_str!("fields.patch.json");
    for (name, text) in [("a.watt", source), ("edit.patch.json", patch)] {
        put(&p, name, text);
        p.put(name, text);
    }
    let before = p.read("dev");
    let args = ["patch", "a.watt", "edit.patch.json"];
    assert_eq!(shell(&p, &args, 0), p.cli(&args, 0));
    assert_eq!(before, p.read("dev"));
    let write = ["patch", "--json", "a.watt", "edit.patch.json", "--write"];
    let parse = |s: &str| serde_json::from_str::<serde_json::Value>(s).unwrap();
    assert_eq!(parse(&shell(&p, &write, 0)), parse(&p.cli(&write, 0)));
    assert_eq!(
        p.cli(&["disk", "cat", "dev", "a.watt"], 0).as_bytes(),
        p.read("a.watt")
    );
    let saved = p.read("dev");
    shell(&p, &write, 2);
    assert_eq!(saved, p.read("dev"));
    put(&p, "a.watt", source);
    for bad in [
        patch.replace("\"3\"", "\"1.5\""),
        patch.replace("\"3\"", "\"0 drop\""),
        patch.replace("\"2\"", "\"6\""),
    ] {
        put(&p, "edit.patch.json", &bad);
        let before = p.read("dev");
        shell(&p, &write, 2);
        assert_eq!(before, p.read("dev"));
    }
    // A stored patch from the same source revision must not retarget a later
    // equal description when a formerly editable lint marker becomes policy.
    let duplicate = "(module\r\n  ;; @lint-ignore SIMD_I64_PAIR: reason\r\n  ;; Same words.\r\n  ;; Same words.\r\n  (func $f))";
    let file = "duplicate-doc.wat";
    put(&p, file, duplicate);
    p.put(file, duplicate);
    let view = parse(&p.cli(&["query", file], 0));
    assert_eq!(view, parse(&shell(&p, &["query", file], 0)));
    let fields = view["symbols"][0]["fields"].as_array().unwrap();
    let offsets: Vec<_> = duplicate
        .match_indices("Same words.")
        .map(|(at, _)| at)
        .collect();
    assert_eq!(fields.len(), 2);
    for (i, field) in fields.iter().enumerate() {
        assert_eq!(field["id"], format!("f/doc/description/{}", i + 1));
        assert_eq!(field["span"]["start"], offsets[i]);
    }
    let revision = &view["revision"];
    let removed = serde_json::json!({"revision":revision,"edits":[{"id":"f/doc/description/0","old":"@lint-ignore SIMD_I64_PAIR: reason","value":"removed"}]});
    put(&p, "duplicate.json", &removed.to_string());
    p.put("duplicate.json", &removed.to_string());
    let before = p.read("dev");
    shell(&p, &["patch", file, "duplicate.json", "--write"], 2);
    p.cli(&["patch", file, "duplicate.json", "--write"], 2);
    assert_eq!(p.read("dev"), before);
    assert_eq!(p.read(file), duplicate.as_bytes());
    for (i, at) in offsets.into_iter().enumerate() {
        put(&p, file, duplicate);
        p.put(file, duplicate);
        let saved = serde_json::json!({"revision":revision,"edits":[{"id":format!("f/doc/description/{}",i+1),"old":"Same words.","value":"Edited."}]});
        put(&p, "duplicate.json", &saved.to_string());
        p.put("duplicate.json", &saved.to_string());
        let args = ["patch", file, "duplicate.json", "--write", "--json"];
        assert_eq!(parse(&shell(&p, &args, 0)), parse(&p.cli(&args, 0)));
        let mut expected = duplicate.to_owned();
        expected.replace_range(at..at + "Same words.".len(), "Edited.");
        assert_eq!(p.read(file), expected.as_bytes());
        assert_eq!(
            p.cli(&["disk", "cat", "dev", file], 0).as_bytes(),
            expected.as_bytes()
        );
    }
    put(&p, "a.watt", source);
    // A replacement guest can fail between proposing and checking a patch.
    // The failed second invocation must roll back even an explicit write.
    put(&p, "edit.patch.json", patch);
    let broken = include_str!("../bootstrap/source.watt")
        .replace("        (call $query_input)", "        unreachable");
    command(&p, "source", &broken);
    let before = p.read("dev");
    let failure = shell(&p, &write, 2);
    assert!(failure.contains("unreachable"), "{failure}");
    assert_eq!(before, p.read("dev"));
}

#[test]
fn shared_editor_isolated_proposals() {
    let p = workspace("field-editor", false);
    let source = include_str!("../examples/source/main.wat");
    let editor = include_str!("../examples/source/edit.watt");
    put(&p, "a.watt", source);
    p.put("a.watt", source);
    for bad in [
        editor.replace("(i32.const 50)", "(i32.const 51)"),
        editor.replace(
            "(call $release (local.get $field))",
            "(call $release (i32.const 0))",
        ),
        editor.replace("(call $release (local.get $field))", "(loop br 0)"),
        editor.replace("(i32.const 64)", "(i32.const 65536)"),
        editor.replace("watt_source_v1", "denied"),
    ] {
        command(&p, "bad", &bad);
        let before = p.read("dev");
        shell(&p, &["tool", "bad.wasm", "a.watt", "--write"], 2);
        assert_eq!(before, p.read("dev"));
    }
    command(&p, "edit", editor);
    let before = p.read("dev");
    let args = ["tool", "edit.wasm", "a.watt"];
    assert_eq!(shell(&p, &args, 0), p.cli(&args, 0));
    assert_eq!(before, p.read("dev"));
    let write = ["tool", "edit.wasm", "a.watt", "--json", "--write"];
    let parse = |s: &str| serde_json::from_str::<serde_json::Value>(s).unwrap();
    assert_eq!(parse(&shell(&p, &write, 0)), parse(&p.cli(&write, 0)));
    assert_eq!(
        shell(&p, &["cat", "a.watt"], 0).as_bytes(),
        p.read("a.watt")
    );
}

#[test]
fn shared_named_editor_keeps_program_and_source_on_one_disk() {
    let p = workspace("named-editor", false);
    command(&p, "edit", include_str!("../examples/source/edit.watt"));
    let source = include_str!("../examples/source/main.wat");
    put(&p, "main.wat", source);
    shell(
        &p,
        &["disk", "create", "demo.wdisk", "main.wat", "edit.wasm"],
        0,
    );
    shell(
        &p,
        &["disk", "create", "--dir", "tree", "main.wat", "edit.wasm"],
        0,
    );
    put(&p, "main.wat", "parent");
    put(&p, "edit.wasm", "invalid");
    for root in ["demo.wdisk", "tree"] {
        let before = p.read("dev");
        let preview = shell(&p, &["tool", "--disk", root, "edit.wasm", "main.wat"], 0);
        assert!(preview.contains("main/code/const/1"));
        assert_eq!(before, p.read("dev"));
        let write = ["tool", "edit.wasm", "main.wat", "--write", "--disk", root];
        shell(&p, &write, 0);
        assert_eq!(
            shell(&p, &["disk", "cat", root, "main.wat"], 0),
            source.replace("const 2", "const 3")
        );
        let saved = p.read("dev");
        shell(&p, &write, 2);
        shell(
            &p,
            &[
                "tool",
                "--disk",
                root,
                "edit.wasm",
                "../main.wat",
                "--write",
            ],
            2,
        );
        assert_eq!(saved, p.read("dev"));
    }
    assert_eq!(shell(&p, &["cat", "main.wat"], 0), "parent");
}

#[test]
fn shared_editor_selects_only_unique_operands() {
    let p = workspace("selector-editor", false);
    let source = include_str!("../examples/source/main.wat");
    let key = r#"(select (export "main") (descendant (op i32.add)) (operand 1) (where (op i32.const) (value 2)))"#;
    let editor = include_str!("../examples/source/edit.watt")
        // A second lookup must issue a fresh handle after release.
        .replace("(local.set $field (call $find (i32.const 0) (i32.const 17)))",
            "(call $release (call $find (i32.const 0) (i32.const 17))) (local.set $field (call $find (i32.const 0) (i32.const 17)))")
        .replace("main/code/const/1", &key.replace('"', "\\\""))
        .replace("const 17", &format!("const {}", key.len()))
        .replace("const 32", "const 128");
    command(&p, "select", &editor);
    let expr = "(i32.add (i32.const 1) (i32.const 2))";
    let args = ["tool", "select.wasm", "main.wat", "--write"];
    for invalid in [
        source.replace("i32.add", "i32.sub"),
        source.replace(expr, &format!("(i32.mul {expr} {expr})")),
    ] {
        put(&p, "main.wat", &invalid);
        let before = p.read("dev");
        shell(&p, &args, 2);
        assert_eq!(before, p.read("dev"));
    }
    for text in [
        source.to_owned(),
        source.replace(expr, "i32.const 1 i32.const 2 i32.add"),
    ] {
        put(&p, "main.wat", &text);
        p.put("main.wat", &text);
        assert_eq!(shell(&p, &args, 0), p.cli(&args, 0));
        assert_eq!(
            shell(&p, &["cat", "main.wat"], 0).as_bytes(),
            p.read("main.wat")
        );
    }

    // A selector response is valid JSON but lacks the symbols required
    // for a full snapshot. Replay the same response for both requests.
    use serde_json::{json, Value};
    p.put("main.wat", source);
    let narrow: Value =
        serde_json::from_str(&p.cli(&["query", "main.wat", "--select", key], 0)).unwrap();
    assert_eq!(narrow["node"]["value"], "2");
    assert!(narrow["diagnostics"].is_array() && narrow.get("symbols").is_none());
    let body = narrow.to_string();
    let quoted = body.replace('\\', "\\5c").replace('"', "\\22");
    command(
        &p,
        "source",
        &format!(
            r#"(module
              (import "wasi_snapshot_preview1" "args_sizes_get" (func $sizes (param i32 i32) (result i32)))
              (import "wasi_snapshot_preview1" "fd_write" (func $write (param i32 i32 i32 i32) (result i32)))
              ;; Bytes 0..8 hold argc and argv size, then the stdout iovec.
              ;; The response at 32 stays immutable for the entire call.
              (memory (export "memory") 1)
              (data (i32.const 32) "{quoted}")
              (func (export "_start")
                (if (call $sizes (i32.const 0) (i32.const 4)) (then unreachable))
                ;; Preparation receives only the program, verb and input path.
                (if (i32.eq (i32.load (i32.const 0)) (i32.const 3)) (then return))
                (i32.store (i32.const 8) (i32.const 32))
                (i32.store (i32.const 12) (i32.const {}))
                (if (call $write (i32.const 1) (i32.const 8) (i32.const 1) (i32.const 16))
                  (then unreachable))))"#,
            body.len()
        ),
    );
    let before = p.read("dev");
    let doc = json!({"uri":"untitled:main.wat"});
    let input = [
        json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{}}),
        json!({"jsonrpc":"2.0","method":"textDocument/didOpen","params":{"textDocument":{
            "uri":doc["uri"],"version":1,"text":source}}}),
        json!({"jsonrpc":"2.0","id":1,"method":"watt/query","params":{"textDocument":doc}}),
        json!({"jsonrpc":"2.0","id":2,"method":"watt/query","params":{"textDocument":doc,"select":key}}),
        json!({"jsonrpc":"2.0","id":3,"method":"shutdown"}),
        json!({"jsonrpc":"2.0","method":"exit"}),
    ]
    .into_iter()
    .map(|request| {
        let body = request.to_string();
        format!("Content-Length: {}\r\n\r\n{body}", body.len())
    })
    .collect::<String>();
    let replies = lsp_replies(&session(&p, &["lsp"], &input, 0));
    let reply = |id: u32| replies.iter().find(|r| r["id"] == id).unwrap();
    assert_eq!(reply(1)["error"]["code"], -32602);
    assert_eq!(reply(1)["error"]["message"], "invalid selector");
    assert!(reply(1).get("result").is_none());
    assert_eq!(reply(2)["result"], narrow);
    assert_eq!(p.read("dev"), before);
}

#[test]
fn shared_lsp_session_is_ephemeral() {
    use serde_json::Value;
    let p = workspace("lsp", false);
    let before = p.read("dev");
    let requests: Vec<Value> = serde_json::from_str(include_str!("lsp.json")).unwrap();
    let frame = |v: &Value| {
        let body = v.to_string();
        format!("Content-Length: {}\r\n\r\n{body}", body.len())
    };
    let input = format!(
        "Content-Type: application/vscode-jsonrpc; charset=utf-8\r\n{}",
        requests.iter().map(frame).collect::<String>()
    );
    let parse = |wire: String| lsp_replies(&wire);
    let wire = with_input(
        &p,
        &["run", "--shell", "--disk", "dev", "shell.wasm", "--", "lsp"],
        &input,
        0,
    );
    let out = lsp_replies(&wire);
    assert_eq!(wire, out.iter().map(frame).collect::<String>());
    // Give the native linker real workspace paths rather than unrelated
    // file:///home URIs. Reframe after rewriting to preserve byte lengths.
    let prefix = format!("file://{}/", file_uri::root(&p.0));
    let mut native_input = String::new();
    for mut request in requests.clone() {
        if let Some(doc) = request.pointer_mut("/params/textDocument") {
            if let Some(name) = doc["uri"]
                .as_str()
                .and_then(|u| u.strip_prefix("file:///home/"))
            {
                assert!(std::path::Path::new(name)
                    .components()
                    .all(|c| matches!(c, std::path::Component::Normal(_))));
                if let Some(text) = doc["text"].as_str() {
                    p.put(name, text);
                }
                doc["uri"] = serde_json::json!(format!("{prefix}{name}"));
            }
        }
        native_input.push_str(&frame(&request));
    }
    let native = parse(with_input(&p, &["lsp"], &native_input, 0))
        .into_iter()
        .map(|reply| {
            serde_json::from_str::<Value>(&reply.to_string().replace(&prefix, "file:///home/"))
                .unwrap()
        })
        .collect::<Vec<_>>();
    assert_eq!(out.len(), native.len(), "{out:?}");
    // The diskless overlay cannot reopen a closed dependency. Compare the
    // complete saved session below, including that response.
    for (i, (actual, expected)) in out.iter().zip(&native).enumerate() {
        if i != 38 {
            assert_eq!(actual, expected, "reply {i}");
        }
    }
    for (i, message, line, character) in [
        (
            27,
            "unknown operator or unexpected token near byte 43",
            0,
            43,
        ),
        (
            29,
            "unknown operator or unexpected token near byte 61",
            0,
            61,
        ),
        (42, "invalid workspace import path", 0, 8),
        (43, "import cycle: cycle.watt", 0, 8),
        (46, "source unavailable: missing.watt", 2, 2),
        (47, "import cycle: cycle.watt", 0, 8),
        (48, "invalid workspace import path", 0, 8),
        (49, "invalid workspace import path", 0, 8),
        (87, "TYPE_MISMATCH: buffer.watt: compiler: $axis argument 2 expected $Y, got $X near byte 124", 1, 50),
    ] {
        let diagnostic = &out[i]["params"]["diagnostics"][0];
        assert_eq!(diagnostic["message"], message, "reply {i}");
        assert_eq!(
            diagnostic["range"]["start"],
            serde_json::json!({ "line": line, "character": character })
        );
    }
    assert_eq!(out[88]["result"]["diagnostics"][0]["span"]["start"], 124);
    assert_eq!(out[89]["params"]["diagnostics"], serde_json::json!([]));
    for i in [55, 57] {
        assert_eq!(out[i]["error"]["message"], "stale document version");
    }
    assert_eq!(out[59]["error"]["message"], "expected a full document");
    assert_eq!(out[58]["result"][0]["name"], "two");
    assert_eq!(out[60]["result"], out[58]["result"]);
    assert_eq!(out[61]["params"]["diagnostics"], serde_json::json!([]));
    assert!(out[63]["result"]["text"]
        .as_str()
        .unwrap()
        .contains("(i32.const 3)"));
    assert_eq!(
        out[64]["result"]["revision"],
        out[63]["result"]["diff"]["revision"]
    );
    assert_eq!(out[67]["params"]["diagnostics"], serde_json::json!([]));
    assert_eq!(
        out[68]["params"]["diagnostics"][0]["message"],
        "peer/util.watt: duplicate macro near byte 26"
    );
    for (index, line, character) in [(72, 0, 15), (74, 1, 9)] {
        assert_eq!(
            out[index]["result"][0]["range"]["start"],
            serde_json::json!({"line":line,"character":character})
        );
    }
    assert_eq!(out[76]["result"]["contents"]["value"], "echo [(\"v\", \"i32\"), (\"\", \"f64\")] -> [\"i32\", \"i64\"]\nFirst \"quoted\" line.\nInput.\nOutput.\nNext λ.");
    assert_eq!(out[70]["id"], "λ\"\n\0");
    assert_eq!(out[70]["result"]["diagnostics"], serde_json::json!([]));
    let import = &out[36]["result"]["diagnostics"][0];
    assert_eq!(import["file"], "file:///home/src/main.watt");
    assert_eq!(
        import["message"],
        "lib/math.watt: duplicate macro near byte 35"
    );
    assert_eq!(import["span"]["start"], 10);
    for i in [32, 37, 39, 40] {
        assert_eq!(out[i]["params"]["diagnostics"], serde_json::json!([]));
    }
    assert_eq!(
        out[35]["params"]["diagnostics"][0]["code"],
        "INVALID_SOURCE"
    );
    assert_eq!(out[41]["params"]["diagnostics"], serde_json::json!([]));
    for i in [42, 43] {
        assert_eq!(out[i]["params"]["diagnostics"][0]["code"], "INVALID_SOURCE");
    }
    assert!(out[36]["result"]["diagnostics"][0]["message"]
        .as_str()
        .unwrap()
        .contains("lib/math.watt"));
    assert_eq!(
        native[36]["result"]["diagnostics"][0]["code"],
        "INVALID_SOURCE"
    );
    assert_eq!(out[33]["params"]["diagnostics"], serde_json::json!([]));
    assert_eq!(out[34]["result"]["diagnostics"], serde_json::json!([]));
    for i in [36, 38] {
        assert_eq!(out[i]["result"]["diagnostics"][0]["code"], "INVALID_SOURCE");
    }
    assert_eq!(out[25]["error"]["code"], -32602);
    assert_eq!(
        out[26]["result"]["revision"],
        out[24]["result"]["diff"]["revision"]
    );
    assert_eq!(
        out[27]["params"]["diagnostics"][0]["code"],
        "INVALID_SOURCE"
    );
    assert_eq!(out[28]["error"]["code"], -32602);
    assert_eq!(out[28]["error"]["message"], "invalid or unsupported WAT");
    assert_eq!(
        out[29]["params"]["diagnostics"][0]["code"],
        "INVALID_SOURCE"
    );
    assert_eq!(
        out[31]["params"]["diagnostics"][0]["code"],
        "INVALID_SOURCE"
    );
    for i in [31, 35] {
        let diagnostic = &out[i]["params"]["diagnostics"][0];
        assert_eq!(diagnostic["message"], "duplicate macro near byte 35");
        assert_eq!(
            diagnostic["range"],
            serde_json::json!({
                "start":{"line":0,"character":33},"end":{"line":0,"character":34}
            })
        );
    }
    assert_eq!(
        out[77]["params"]["diagnostics"][0]["relatedInformation"][0]["location"]["uri"],
        "untitled:related\u{1}\"λ"
    );
    for (reply, expected) in out[78..85].iter().zip([
        "missing method",
        "missing version",
        "missing text",
        "missing changes",
        "empty changes",
        "missing version",
        "expected a full document",
    ]) {
        assert_eq!(reply["error"]["message"], expected);
    }
    assert_eq!(out[86]["result"][0]["name"], "winner");
    let related = &out[29]["params"]["diagnostics"][0]["relatedInformation"][0]["location"];
    assert_eq!(related["uri"], "untitled:preview", "{:?}", out[29]);
    assert_eq!(related["range"]["start"]["character"], 8);
    assert_eq!(out[2]["params"]["diagnostics"][0]["code"], "INVALID_SOURCE");
    assert_eq!(out[9]["result"]["file"], "untitled:λ");
    assert_eq!(
        out[12]["params"]["diagnostics"][0]["code"],
        "UNKNOWN_DOC_PARAM"
    );
    assert_eq!(
        session(&p, &["lsp"], &frame(&requests[2]), 0),
        frame(&out[1])
    );
    session(&p, &["lsp"], &frame(requests.last().unwrap()), 1);
    for bad in [
        "Content-Length: 2\r\n\r\n{",
        "Content-Length: 2\r\nContent-Length: 2\r\n\r\n{}",
        "Content-Length: 99999999\r\n\r\n",
        "Content-Length: +2\n\n{}",
        "Ignored header\r\nContent-Length: 2\r\n\r\n{}",
        "Content-Length : 2\n\n{}",
        "Content-Length: 0\n\n",
        "Content-Length: 2\r\n",
        "X-Type: ignored\n\n{}",
        "Content-Length: 1 2\n\n",
        &format!("X: {}\nContent-Length: 2\n\n{{}}", "x".repeat(8192)),
    ] {
        session(&p, &["lsp"], bad, 2);
        with_input(&p, &["lsp"], bad, 2);
    }
    assert_eq!(before, p.read("dev"));

    let request = frame(&requests[2]).replace("Content-Length: ", "cONTENT-lENGTH:\t");
    let prefix = format!(
        "X:{}\n",
        "a".repeat(8192 - request.find("\r\n\r\n").unwrap() - 7)
    );
    let wire = format!("{prefix}{request}{request}");
    let expected = frame(&out[1]).repeat(2);
    assert_eq!(session(&p, &["lsp"], &wire, 0), expected);
    assert_eq!(with_input(&p, &["lsp"], &wire, 0), expected);

    // Exercise the original bytes. Serializing a JSON value first would
    // erase duplicate keys and escaped field names before the guest sees them.
    let raw = |body: &str| format!("Content-Length: {}\r\n\r\n{body}", body.len());
    let unusual = [
        r#"{"method":"exit","m\u0065thod":"textDocument/didOpen","params":{"textDocument":{"uri":"a","text":"(module (func $picked))","version":1}}}"#,
        r#"{"id":"\ud834\udd1e","method":"textDocument/documentSymbol","params":{"textDocument":{"uri":"b"}},"params":{"textDoc\u0075ment":{"uri":"a"}},"extra":[true,-1.2e+3,{"method":"exit"}]}"#,
        r#"{"id":2,"method":"textDocument/documentSymbol","params":{"textDocument":{"uri":"a"},"textDocument":{}}}"#,
        r#"{"method":"textDocument/did\u004fpen","params":{"textDocument":{"uri":"test:\ud834\udd1e\u0000","version":-9223372036854775808,"text":"(module\n (; \u03bb\u20ac ;) (func $first))"}}}"#,
        r#"{"id":3,"method":"textDocument/didChange","params":{"textDocument":{"uri":"test:𝄞\u0000","version":9223372036854775808},"contentChanges":[{"text":"("}]}}"#,
        r#"{"method":"textDocument/didChange","params":{"textDocument":{"uri":"test:𝄞\u0000","version":9223372036854775807},"contentChanges":[{"text":"(module (func $\u0061fter))"}]}}"#,
        r#"{"id":4,"method":"textDocument/documentSymbol","params":{"textDocument":{"uri":"test:\ud834\udd1e\u0000"}}}"#,
        r#"{"id":5,"method":"textDocument/hover","params":{"textDocument":{"uri":"test:𝄞\u0000"},"position":{"line":18446744073709551616,"character":0}}}"#,
    ].map(raw).concat();
    let replies = parse(session(&p, &["lsp"], &unusual, 0));
    assert_eq!(replies, parse(with_input(&p, &["lsp"], &unusual, 0)));
    assert_eq!(replies[1]["id"], "𝄞");
    assert_eq!(replies[1]["result"][0]["name"], "picked");
    assert_eq!(replies[2]["error"]["message"], "document not open");
    assert_eq!(replies[4]["error"]["message"], "missing version");
    assert_eq!(replies[6]["result"][0]["name"], "after");
    assert_eq!(replies[7]["error"]["message"], "missing line");
    for invalid in [
        r#"{"ignored":"\ud800"}"#,
        r#"{"ignored":[1,]}"#,
        r#"{"ignored":01}"#,
    ] {
        let wire = raw(invalid);
        session(&p, &["lsp"], &wire, 2);
        with_input(&p, &["lsp"], &wire, 2);
    }

    // A bad entry after the first page must not consume the version.
    // Retry the same version with a valid final replacement.
    let mut wire = frame(&serde_json::json!({"method":"textDocument/didOpen",
        "params":{"textDocument":{"uri":"untitled:pages","text":"(module)","version":1}}}));
    let page = r#"{"text":""},"#.repeat(65536);
    for last in [r#"{"text":false}"#, r#"{"text":"(module (func $last))"}"#] {
        let body = format!(
            r#"{{"id":1,"method":"textDocument/didChange","params":{{"textDocument":{{"uri":"untitled:pages","version":2}},"contentChanges":[{page}{last}]}}}}"#
        );
        wire.push_str(&format!("Content-Length: {}\r\n\r\n{body}", body.len()));
    }
    wire.push_str(&frame(
        &serde_json::json!({"id":2,"method":"textDocument/documentSymbol",
        "params":{"textDocument":{"uri":"untitled:pages"}}}),
    ));
    let pages = parse(session(&p, &["lsp"], &wire, 0));
    assert_eq!(pages, parse(with_input(&p, &["lsp"], &wire, 0)));
    assert_eq!(pages[1]["error"]["message"], "expected a full document");
    assert_eq!(pages[3]["result"][0]["name"], "last");

    // The UTF-8 sequence for λ crosses the transfer page. A different
    // suffix must not resolve to the handle that matched the first page.
    let key = format!("untitled:{}λ", "x".repeat(65535 - "untitled:".len()));
    let wire = [
        serde_json::json!({"method":"textDocument/didOpen","params":{"textDocument":{"uri":key,"version":1,"text":"(module (func $retained))"}}}),
        serde_json::json!({"id":1,"method":"textDocument/documentSymbol","params":{"textDocument":{"uri":key.replace('λ',"μ")}}}),
        serde_json::json!({"id":2,"method":"textDocument/documentSymbol","params":{"textDocument":{"uri":key}}}),
    ].iter().map(frame).collect::<String>();
    let replies = parse(session(&p, &["lsp"], &wire, 0));
    assert_eq!(replies, parse(with_input(&p, &["lsp"], &wire, 0)));
    assert_eq!(replies[1]["error"]["message"], "document not open");
    assert_eq!(replies[2]["result"][0]["name"], "retained");

    // A saved entry may fall back to its saved dependency after didClose.
    // The open entry still overrides its deliberately invalid disk copy.
    put(
        &p,
        "lib/math.watt",
        include_str!("../examples/link/lib/math.watt"),
    );
    let draft = parse(session(&p, &["lsp"], &input, 0));
    assert_eq!(
        draft[38]["result"]["diagnostics"][0]["code"],
        "INVALID_SOURCE"
    );
    put(&p, "src/main.watt", "invalid");
    let saved = p.read("dev");
    let linked = parse(session(&p, &["lsp"], &input, 0));
    assert_eq!(
        linked[36]["result"]["diagnostics"][0]["code"],
        "INVALID_SOURCE"
    );
    for (i, (actual, expected)) in linked.iter().zip(&native).enumerate() {
        assert_eq!(actual, expected, "saved reply {i}");
    }
    assert_eq!(linked.len(), native.len());
    assert_eq!(linked[38]["result"]["diagnostics"], serde_json::json!([]));
    assert_eq!(p.read("dev"), saved);

    // A planner rejection must not change the revision used by the next edit.
    let open = requests.iter().position(|v| v["id"] == 20).unwrap() - 1;
    let mut invalid = requests[open + 1].clone();
    invalid["params"]["patch"]["edits"][0]["id"] = "missing".into();
    let attempts = [&requests[0], &requests[open], &invalid, &requests[open + 1]]
        .into_iter()
        .map(frame)
        .collect::<String>();
    let replies = parse(session(&p, &["lsp"], &attempts, 0));
    assert_eq!(replies[2]["error"]["message"], "patch rejected");
    assert_eq!(replies[3], out[24]);
    assert_eq!(p.read("dev"), saved);

    // A compiler trap must never approve a valid-looking edit.
    command(
        &p,
        "compiler",
        r#"(module (memory (export "memory") 1) (func (export "_start") unreachable))"#,
    );
    let before = p.read("dev");
    let input = [&requests[0], &requests[open], &requests[open + 1]]
        .into_iter()
        .map(frame)
        .collect::<String>();
    let replies = parse(session(&p, &["lsp"], &input, 0));
    assert_eq!(
        replies[1]["params"]["diagnostics"][0]["code"],
        "INVALID_SOURCE"
    );
    assert_eq!(replies[2]["error"]["code"], -32602);
    assert_eq!(before, p.read("dev"));
}

#[test]
fn lsp_host_frame_budgets() {
    let p = workspace("lsp-budgets", false);
    for args in [
        &["lsp"][..],
        &["run", "--shell", "--disk", "dev", "shell.wasm", "--", "lsp"],
    ] {
        let run = |header: usize, body: usize, wire: &str, status: i32| {
            let mut child = Command::new(env!("CARGO_BIN_EXE_watt"))
                .current_dir(&p.0)
                .args(args)
                .env("WATT_LSP_HEADER_BYTES", header.to_string())
                .env("WATT_LSP_BODY_BYTES", body.to_string())
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            child
                .stdin
                .take()
                .unwrap()
                .write_all(wire.as_bytes())
                .unwrap();
            let out = child.wait_with_output().unwrap();
            assert_eq!(out.status.code(), Some(status), "{args:?} {out:?}");
            String::from_utf8(out.stderr).unwrap()
        };
        let request = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#;
        let head = format!(
            "X:{}\nContent-Length: {}\r\n\r\n",
            "x".repeat(8192),
            request.len()
        );
        let wire = format!("{head}{request}");
        run(head.len(), request.len(), &wire.repeat(2), 0);
        run(head.len() - 1, request.len(), &wire, 2);
        assert!(run(head.len(), request.len() - 1, &head, 2).contains("WATT_LSP_BODY_BYTES"));
        for (h, b) in [(0, 1), (65537, 1), (1, 8388609)] {
            assert!(run(h, b, "", 2).contains("WATT_LSP_"));
        }
    }
}

#[test]
fn lint_reports_omissions_and_respects_the_host_budget() {
    let p = workspace("lint-budget", false);
    let source = format!(
        "(module\n{})",
        (0..60)
            .map(|i| format!("  (func (export \"f{i}\") (result i32) i32.const 0)\n"))
            .collect::<String>()
    );
    p.put("many.watt", &source);
    put(&p, "many.watt", &source);
    let ordinary = format!("(module {})", "(func (local $a i32))".repeat(4));
    p.put("ordinary.watt", &ordinary);
    put(&p, "ordinary.watt", &ordinary);
    for guest in [false, true] {
        let run = |options: &[&str], limit: &str, status: i32| {
            let mut cmd = Command::new(env!("CARGO_BIN_EXE_watt"));
            cmd.current_dir(&p.0).env("WATT_LINT_DIAGNOSTICS", limit);
            if guest {
                cmd.args(["run", "--shell", "--disk", "dev", "shell.wasm", "--"]);
            }
            let out = cmd.arg("lint").args(options).output().unwrap();
            let log = String::from_utf8_lossy(&out.stderr);
            assert_eq!(
                out.status.code(),
                Some(status),
                "{guest} {options:?}: {log}"
            );
            format!("{}{log}", String::from_utf8(out.stdout).unwrap())
        };
        let text = run(&["many.watt", "--style", "--source-only"], "100", 0);
        assert_eq!(text.matches("MISSING_DOC").count(), 50);
        assert!(
            text.ends_with("Omitted 20 of 120 diagnostics (WATT_LINT_DIAGNOSTICS=100)\n"),
            "{text}"
        );
        for limit in [1, 100, 120, 121] {
            let json = run(
                &[
                    "many.watt",
                    "--style",
                    "--source-only",
                    "--json",
                    "--strict",
                ],
                &limit.to_string(),
                1,
            );
            let report: serde_json::Value = serde_json::from_str(&json).unwrap();
            let diagnostics = report["diagnostics"].as_array().unwrap();
            assert_eq!(diagnostics.len(), limit.min(120));
            assert_eq!(report["omitted"], 120 - limit.min(120));
            assert_eq!(diagnostics[0]["span"]["column"], 3);
            assert_eq!(diagnostics[0]["code"], "MISSING_DOC");
        }
        let ordinary = run(&["ordinary.watt", "--strict"], "2", 1);
        assert!(ordinary.contains("Omitted 2 of 4 diagnostics"));
        let json = run(&["ordinary.watt", "--json"], "2", 0);
        let report: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(report["diagnostics"].as_array().unwrap().len(), 2);
        assert_eq!(report["omitted"], 2);
        for bad in ["0", "-1", "4294967296"] {
            let log = run(&["many.watt", "--style", "--source-only"], bad, 2);
            assert!(log.contains("WATT_LINT_DIAGNOSTICS") && !log.contains("backtrace"));
        }
    }
}

#[test]
fn lint_budget_preserves_external_report_order() {
    let p = workspace("external-budget", false);
    for (file, description, bad, body) in [
        ("impl.watt", "First", "wrong1", "local.get $x"),
        ("stub.watt", "Second", "wrong2", ""),
    ] {
        let src = format!(
            "(module $sample\n  ;; {description}\n  ;; @param {bad} Unknown parameter.\n  (func $id (param $x i32) (result i32) {body}))"
        );
        p.put(file, &src);
        put(&p, file, &src);
    }
    let run = |guest: bool, limit: usize, json: bool| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_watt"));
        cmd.current_dir(&p.0)
            .env("WATT_LINT_DIAGNOSTICS", limit.to_string());
        if guest {
            cmd.args(["run", "--shell", "--disk", "dev", "shell.wasm", "--"]);
        }
        cmd.args(["lint", "impl.watt", "--external", "stub.watt", "--strict"]);
        if json {
            cmd.arg("--json");
        }
        let out = cmd.output().unwrap();
        let log = String::from_utf8([out.stdout, out.stderr].concat()).unwrap();
        assert_eq!(out.status.code(), Some(1), "{log}");
        log
    };
    let parse = |s: &str| serde_json::from_str::<serde_json::Value>(s).unwrap();
    let full = parse(&run(false, 3, true));
    let diagnostics = full["diagnostics"].as_array().unwrap();
    assert_eq!(diagnostics.len(), 3);
    assert_eq!(diagnostics[0]["file"], "impl.watt");
    assert_eq!(diagnostics[1]["code"], "DOC_CONFLICT");
    assert_eq!(diagnostics[2]["file"], "stub.watt");
    assert_eq!(parse(&run(true, 3, true)), full);
    for limit in [1, 2] {
        let expected = run(false, limit, false);
        assert!(expected.contains("wrong1") && !expected.contains("wrong2"));
        assert_eq!(expected.contains("DOC_CONFLICT"), limit == 2);
        for guest in [false, true] {
            let report = parse(&run(guest, limit, true));
            assert_eq!(report["omitted"], 3 - limit);
            assert_eq!(
                report["diagnostics"].as_array().unwrap(),
                &diagnostics[..limit]
            );
        }
        assert_eq!(run(true, limit, false), expected);
    }
}

#[test]
fn lint_grant_only_applies_to_a_mutable_i32_export() {
    let p = Project::new("lint-global");
    for (ty, initial, check) in [
        (
            "(mut i32)",
            "i32.const 5",
            "global.get $n i32.const 13 i32.ne",
        ),
        ("i32", "i32.const 5", "global.get $n i32.const 5 i32.ne"),
        (
            "(mut i64)",
            "i64.const 7",
            "global.get $n i64.const 7 i64.ne",
        ),
    ] {
        p.put(
            "cmd.wat",
            &format!(
                r#"(module
            (memory (export "memory") 1)
            (global $n (export "watt_lint_diagnostics") {ty} ({initial}))
            (func (export "_start") {check} if unreachable end))"#
            ),
        );
        p.cli(&["build", "cmd.wat", "-o", "cmd.wasm"], 0);
        let out = Command::new(env!("CARGO_BIN_EXE_watt"))
            .current_dir(&p.0)
            .env("WATT_LINT_DIAGNOSTICS", "13")
            .args(["run", "--wasi", "cmd.wasm", "--", "lint"])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{ty}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn lint_json_preserves_invalid_source_and_exit_status() {
    let p = workspace("lint-invalid-json", false);
    let source = "(module (func $broken (result i32) f32.const 0))";
    p.put("invalid.watt", source);
    put(&p, "invalid.watt", source);
    for guest in [false, true] {
        for options in [vec!["--json"], vec!["--format", "json", "--strict"]] {
            let mut cmd = Command::new(env!("CARGO_BIN_EXE_watt"));
            cmd.current_dir(&p.0);
            if guest {
                cmd.args(["run", "--shell", "--disk", "dev", "shell.wasm", "--"]);
            }
            let out = cmd
                .args(["lint", "invalid.watt"])
                .args(options)
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(1), "{guest} {out:?}");
            let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
            assert_eq!(report["file"], "invalid.watt");
            assert_eq!(report["symbols"][0]["name"], "broken");
            let error = &report["diagnostics"][0];
            assert_eq!(error["code"], "INVALID_SOURCE", "{report}");
            assert_eq!(error["span"]["line"], 1);
            assert!(!error["message"].as_str().unwrap().is_empty());
        }
    }
}

#[test]
fn lint_json_missing_input_is_not_a_command_trap() {
    let p = workspace("lint-missing-json", false);
    for options in [&["--json"][..], &["--format", "json"]] {
        let out = Command::new(env!("CARGO_BIN_EXE_watt"))
            .current_dir(&p.0)
            .args([
                "run",
                "--shell",
                "--disk",
                "dev",
                "shell.wasm",
                "--",
                "lint",
                "missing.watt",
            ])
            .args(options)
            .output()
            .unwrap();
        let log = String::from_utf8(out.stderr).unwrap();
        assert_eq!(out.status.code(), Some(2), "{log}");
        assert!(out.stdout.is_empty());
        assert!(log.contains("missing.watt"), "{log}");
        assert!(
            !log.contains("command trapped") && !log.contains("wasm backtrace"),
            "{log}"
        );
    }
}

#[test]
fn lint_json_keeps_the_same_warnings_on_compiler_rejection() {
    let p = workspace("lint-mixed-invalid", false);
    let source = "(module
  ;; @param bad Unknown parameter.
  (func $id (param $x i32) (result i32)
    (local $unused i32)
    local.get $x i32.const 0 i32.add)
  (func $bad (result i32) f32.const 0))";
    p.put("mixed.watt", source);
    put(&p, "mixed.watt", source);
    // Compare warnings independently of the compiler-specific failure span.
    let warnings = |guest: bool, limit: &str| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_watt"));
        cmd.current_dir(&p.0).env("WATT_LINT_DIAGNOSTICS", limit);
        if guest {
            cmd.args(["run", "--shell", "--disk", "dev", "shell.wasm", "--"]);
        }
        let out = cmd.args(["lint", "mixed.watt", "--json"]).output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        let mut items = report["diagnostics"].as_array().unwrap().clone();
        let count = items.len();
        items.retain(|d| d["code"] != "INVALID_SOURCE");
        assert_eq!(items.len() + 1, count);
        assert_eq!(items[0]["code"], "UNKNOWN_DOC_PARAM");
        (items, report["omitted"].as_u64().unwrap_or(0))
    };
    for limit in ["100", "1"] {
        assert_eq!(
            warnings(true, limit),
            warnings(false, limit),
            "limit {limit}"
        );
    }
}

#[test]
fn shared_duplicate_report_matches_native() {
    let p = workspace("duplicate-report", false);
    let source = "(module (func $double (param i32) (result i32) local.get 0 local.get 0 i32.add))";
    for file in ["a.watt", "b.watt"] {
        p.put(file, source);
        put(&p, file, source);
    }
    let before = p.read("dev");
    let args = ["lint", "--duplicates", "b.watt", "a.watt", "--json"];
    let parse = |text: String| serde_json::from_str::<serde_json::Value>(&text).unwrap();
    assert_eq!(parse(shell(&p, &args, 0)), parse(p.cli(&args, 0)));
    for file in ["a.watt", "b.watt@pin", "missing.watt"] {
        let log = shell(&p, &["lint", "--duplicates", "a.watt", file, "--json"], 2);
        assert!(
            log.contains("lint:") && !log.contains("command trapped"),
            "{log}"
        );
    }
    assert_eq!(p.read("dev"), before);

    // Keep both inputs valid so this failure comes from the inspector.
    command(
        &p,
        "source",
        r#"(module (memory (export "memory") 1) (func (export "_start") unreachable))"#,
    );
    let before = p.read("dev");
    let error = shell(&p, &args, 2);
    assert!(
        error.contains("command trapped") && error.contains("unreachable"),
        "{error}"
    );
    assert!(!error.contains(r#""groups""#), "{error}");
    assert_eq!(p.read("dev"), before);
}

#[test]
fn shared_duplicates_link_only_selected_dependencies() {
    let p = workspace("duplicate-links", false);
    let left = r#"(module (import-source "lib.watt" "price" (func $get (result i32)))
        (func $left (result i32) call $get i32.const 2 i32.add))"#;
    let right = left
        .replace("price", "alias")
        .replace("$left", "$right")
        .replace("call $get", "call 0");
    let lib = r#"(module (import-source "leaf.watt" "value" (func $read (result i32)))
        (func $f (export "price") (result i32) call $read)
        (export "alias" (func $f)))"#;
    let leaf = r#"(module (func (export "value") (result i32) i32.const 5))"#;
    for (file, source) in [
        ("a.watt", left),
        ("b.watt", &right),
        ("lib.watt", lib),
        ("leaf.watt", leaf),
    ] {
        p.put(file, source);
        put(&p, file, source);
    }
    let before = p.read("dev");
    let mut args = vec![
        "lint",
        "--duplicates",
        "--json",
        "a.watt",
        "b.watt",
        "lib.watt",
    ];
    for count in [0, 1] {
        let parse = |text: String| serde_json::from_str::<serde_json::Value>(&text).unwrap();
        let report = parse(shell(&p, &args, 0));
        assert_eq!(report, parse(p.cli(&args, 0)));
        assert_eq!(report["groups"].as_array().unwrap().len(), count);
        args.push("leaf.watt");
    }
    assert_eq!(p.read("dev"), before);
}

#[test]
fn shared_explain_limits_encoded_bytes_before_sending() {
    let p = workspace("explain-budget", false);
    put(&p, "long.watt", &"λ".repeat(4200));
    let before = p.read("dev");
    let run = |limit: &str, status| {
        let out = Command::new(env!("CARGO_BIN_EXE_watt"))
            .current_dir(&p.0)
            .env("WATT_EXPLAIN_BYTES", limit)
            .args([
                "run",
                "--shell",
                "--disk",
                "dev",
                "--allow-ai",
                "echo",
                "--ai-command",
                "explain",
                "shell.wasm",
                "--",
                "explain",
                "long.watt",
            ])
            .output()
            .unwrap();
        let error = String::from_utf8(out.stderr).unwrap();
        assert_eq!(out.status.code(), Some(status), "{error}");
        if status == 0 {
            return String::from_utf8(out.stdout).unwrap();
        }
        assert!(out.stdout.is_empty());
        assert!(
            !error.contains('λ') && !error.contains("backtrace"),
            "{error}"
        );
        assert!(error.contains("WATT_EXPLAIN_BYTES"), "{error}");
        error
    };
    let prompt = run("16384", 0);
    let bytes = prompt.strip_suffix('\n').unwrap().len();
    assert!(bytes > 8192);
    assert_eq!(run(&bytes.to_string(), 0), prompt);
    assert_eq!(run("4294967295", 0), prompt);
    let under = bytes - 1;
    let message = run(&under.to_string(), 2);
    assert!(
        message.contains(&format!(
            "need at least {bytes} bytes, allowed {under} bytes"
        )),
        "{message}"
    );
    for invalid in ["0", "+1", "4294967296"] {
        run(invalid, 2);
    }
    assert_eq!(p.read("dev"), before);
}

#[test]
fn explain_grows_within_the_host_memory_grant() {
    let p = Project::new("explain-growth");
    p.cli(&["disk", "create", "dev"], 0);
    command(&p, "source", include_str!("../bootstrap/source.watt"));
    p.put("question", "");
    let input = format!("x{}", "\t".repeat(2_400_000));
    p.put("input", &input);
    let select = |memory: &str| {
        Command::new(env!("CARGO_BIN_EXE_watt"))
            .current_dir(&p.0)
            .env("WATT_EXPLAIN_BYTES", "15000000")
            .env("WATT_MEMORY_BYTES", memory)
            .env("WATT_COMMAND_FUEL", "4000000000")
            .env("WATT_COMMAND_TIMEOUT_MS", "60000")
            .args([
                "run",
                "--wasi",
                "--root",
                ".",
                "source.wasm",
                "--",
                "explain",
                "input",
                "",
                "question",
            ])
            .output()
            .unwrap()
    };
    let denied = select("16777216");
    assert_eq!(denied.status.code(), Some(2));
    assert!(denied.stdout.is_empty());
    let error = String::from_utf8(denied.stderr).unwrap();
    assert!(error.contains("Explain needs more memory."), "{error}");
    let out = select("17039360");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let frame = String::from_utf8(out.stdout).unwrap();
    assert!(frame.starts_with("1-1\n"));
    let data: serde_json::Value = serde_json::from_str(&frame[frame.find('{').unwrap()..]).unwrap();
    assert!(data["snippet"] == input);
}

#[test]
fn explain_selects_across_pages_beyond_four_mib_on_disk() {
    let p = workspace("explain-window", false);
    // Split a UTF-8 scalar at the 65th page boundary. Neither adjacent
    // line belongs to the prompt, even though both share a read window.
    let prefix = "p".repeat(65 * 65536 - 3);
    p.put("seed", &format!("{prefix}\nxλ\r\nprivate"));
    let run = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_watt"))
            .current_dir(&p.0)
            .env("WATT_DISK_FILE_BYTES", "5000000")
            .env("WATT_COMMAND_TIMEOUT_MS", "60000")
            .env("WATT_EXPLAIN_BYTES", "512")
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    run(&["disk", "put", "dev", "large.watt", "seed"]);
    let before = p.read("dev");
    let prompt = run(&[
        "run",
        "--shell",
        "--disk",
        "dev",
        "--allow-ai",
        "echo",
        "--ai-command",
        "explain",
        "shell.wasm",
        "--",
        "explain",
        "large.watt",
        "--lines",
        "2",
    ]);
    let data: serde_json::Value =
        serde_json::from_str(&prompt[prompt.find('{').unwrap()..]).unwrap();
    assert_eq!(data["snippet"], "xλ\r");
    assert_eq!(data["first"], 2);
    assert!(!prompt.contains("private"));
    assert_eq!(p.read("dev"), before);
}

#[test]
fn shared_lsp_rejects_private_markup_and_continues() {
    let p = workspace("lsp-private-hover", false);
    let mut wire = String::new();
    for body in [
        r#"{"method":"textDocument/didOpen","params":{"textDocument":{"uri":"untitled:x","text":"(module)","version":1}}}"#,
        r#"{"id":1,"method":"textDocument/hover","params":{"textDocument":{"uri":"untitled:x"},"position":{"line":0,"character":0}}}"#,
        r#"{"id":2,"method":"shutdown"}"#,
        r#"{"method":"exit"}"#,
    ] {
        wire.push_str(&format!("Content-Length: {}\r\n\r\n{body}", body.len()));
    }
    for (reply, valid) in [
        // Substitute a single invalid UTF-8 byte in the WAT data segment.
        (r#"{"contents":{"value":"!","kind":"plaintext"}}"#, false),
        (r#"{"contents":{"value":"λ","kind":"plaintext"}}"#, true),
        (
            r#"{"contents":{"value":"private","kind":"markdown"}}"#,
            false,
        ),
        (
            r#"{"contents":{"kind":"markdown","kind":"plaintext","value":"private"}}"#,
            false,
        ),
    ] {
        let quoted = reply.replace('"', "\\22").replace('!', "\\ff");
        command(
            &p,
            "source",
            &format!(
                r#"(module
          (import "wasi_snapshot_preview1" "fd_write" (func $write (param i32 i32 i32 i32) (result i32)))
          (memory (export "memory") 1)
          (data (i32.const 16) "{quoted}")
          (func (export "_start")
            (i32.store (i32.const 0) (i32.const 16))
            (i32.store (i32.const 4) (i32.const {}))
            (drop (call $write (i32.const 1) (i32.const 0) (i32.const 1) (i32.const 8)))))"#,
                reply.len()
            ),
        );
        let before = p.read("dev");
        let out = session(&p, &["lsp"], &wire, 0);
        assert!(
            out.contains(r#"{"id":2,"jsonrpc":"2.0","result":null}"#),
            "{out}"
        );
        assert!(!out.contains("private"), "{out}");
        if valid {
            assert!(
                out.contains(r#""contents":{"kind":"plaintext","value":"λ"}"#),
                "{out}"
            );
        } else {
            assert!(
                out.contains(r#""error":{"code":-32602,"message":"invalid source"}"#),
                "{out}"
            );
        }
        assert_eq!(p.read("dev"), before);
    }
}

#[cfg(unix)]
#[test]
fn architecture_preview_selects_paths_and_only_approval_spends_the_grant() {
    use serde_json::{json, Value};
    use std::os::unix::fs::PermissionsExt;

    let p = Project::new("architecture-selection");
    p.cli(&["disk", "create", "dev"], 0);
    command(&p, "shell", include_str!("../bootstrap/shell.watt"));
    put(&p, "src/a.watt", "(module $a)");
    put(&p, "b.wat", "(module $b)");
    let before = p.read("dev");
    let snapshot: Value = serde_json::from_str(&p.cli(&["disk", "snapshot", "dev"], 0)).unwrap();

    // Only this stdin recorder is on PATH. It never evaluates the adapter,
    // contacts a server or inherits any host provider configuration.
    p.put(
        "node",
        "#!/bin/sh\nIFS= read -r body || :\nprintf '%s' \"$body\"\n",
    );
    std::fs::set_permissions(p.0.join("node"), std::fs::Permissions::from_mode(0o700)).unwrap();
    let review = "review --architecture b.wat /home/src/a.watt --json";
    let approve = format!("{review} --approve rev --mcp-port=1234");
    p.put("session", &format!("{review}\n{approve}\n{approve}\n"));
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_watt"));
    cmd.env_clear();
    if let Some(file) = std::env::var_os("LLVM_PROFILE_FILE") {
        cmd.env("LLVM_PROFILE_FILE", file);
    }
    let out = cmd
        .current_dir(&p.0)
        .env("PATH", p.0.canonicalize().unwrap())
        .env("WATT_MCP_PORT", "1234")
        .args([
            "run",
            "--shell",
            "--disk",
            "dev",
            "--allow-ai",
            "mcp",
            "--ai-command",
            "architecture",
            "shell.wasm",
        ])
        .stdin(std::fs::File::open(p.0.join("session")).unwrap())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    let error = String::from_utf8(out.stderr).unwrap();
    assert!(error.contains("AI request budget exhausted"), "{error}");
    let mut selection = json!({"paths":["b.wat","src/a.watt"],"diskRevision":snapshot["revision"]});
    let stdout = String::from_utf8(out.stdout).unwrap();
    let mut replies = stdout.lines();
    for approved in [false, true] {
        if approved {
            selection["approve"] = json!("rev");
        }
        let body: Value = serde_json::from_str(replies.next().unwrap()).unwrap();
        assert_eq!(body["method"], "architecture");
        assert_eq!(body["provider"], "mcp");
        assert_eq!(body["env"], json!({"WATT_MCP_PORT":"1234"}));
        let sent: Value = serde_json::from_str(body["prompt"].as_str().unwrap()).unwrap();
        assert_eq!(sent, selection);
    }
    assert!(replies.next().is_none());
    assert_eq!(p.read("dev"), before);
}

#[test]
fn architecture_requires_a_complete_selection_from_the_shell() {
    let p = Project::new("short-architecture");
    p.cli(&["disk", "create", "dev"], 0);
    command(
        &p,
        "short",
        r#"(module
          (import "watt_host_v1" "launch" (func $launch (param i32 i32 i32) (result i32)))
          (memory (export "memory") 1)
          (data (i32.const 0) "\40") (data (i32.const 64) "architecture")
          (func (export "_start") i32.const 3 i32.const 1 i32.const 0 call $launch drop))"#,
    );
    let error = p.cli(&["run", "--shell", "--disk", "dev", "short.wasm"], 2);
    assert!(error.contains("invalid architecture request"), "{error}");
}

#[test]
fn shared_patch_validates_the_expansion_and_preserves_the_original_syntax() {
    use serde_json::{json, Value};
    use sha2::{Digest, Sha256};

    let p = Project::new("expanded-patch");
    p.cli(&["disk", "create", "dev"], 0);
    command(&p, "shell", include_str!("../bootstrap/shell.watt"));
    command(&p, "compiler", include_str!("../bootstrap/compiler.watt"));
    command(&p, "source", include_str!("../bootstrap/source.watt"));
    put(
        &p,
        "coast.watt",
        "(module (record $Coast (field $depth i32)))",
    );
    let source = include_str!("expand-macro.wat.txt");
    let duplicate = source.replace("(macro $twice", "(macro $inc) (macro $twice");
    for (name, text) in [("good", source), ("bad", duplicate.as_str())] {
        let request = json!({
            "revision":format!("{:x}", Sha256::digest(text.as_bytes())),
            "edits":[{"id":"main/code/const/0","old":"39","value":"40"}]
        });
        put(&p, &format!("{name}.watt"), text);
        put(&p, &format!("{name}.json"), &request.to_string());
    }
    let output = script(
        &p,
        "query coast.watt --format json --type Coast\npatch good.watt good.json --write --json\n",
        0,
    );
    let (layout, diff) = output.split_once('\n').unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(layout).unwrap()["type"]["size"],
        4
    );
    assert!(diff.contains("main/code/const/0"), "{diff}");
    assert_eq!(
        p.cli(&["disk", "cat", "dev", "good.watt"], 0),
        source.replace("39", "40")
    );
    let before = p.read("dev");
    let error = shell(&p, &["patch", "bad.watt", "bad.json", "--write"], 2);
    assert!(
        error.contains("invalid patch: bad.watt: duplicate macro"),
        "{error}"
    );
    assert!(!error.contains("backtrace") && !error.contains("main/code/const/0"));
    assert_eq!(p.read("dev"), before);
}

#[test]
fn failed_source_passes_do_not_publish_partial_reports_or_edits() {
    let p = Project::new("partial-source-record");
    p.cli(&["disk", "create", "dev"], 0);
    command(&p, "shell", include_str!("../bootstrap/shell.watt"));
    // A pinned tool may plan a valid edit but fail or return a malformed
    // expansion on the second call. The private diff must stay private.
    command(
        &p,
        "source",
        r#"(module
          (import "wasi_snapshot_preview1" "args_get" (func $args (param i32 i32) (result i32)))
          (import "wasi_snapshot_preview1" "fd_write" (func $write (param i32 i32 i32 i32) (result i32)))
          (import "wasi_snapshot_preview1" "proc_exit" (func $exit (param i32)))
          (memory (export "memory") 1)
          (data (i32.const 128) "\22(module)\22\0aPRIVATE")
          (data (i32.const 160) "XE")
          (func $send (param $ptr i32) (param $len i32)
            (i32.store (i32.const 0) (local.get $ptr))
            (i32.store (i32.const 4) (local.get $len))
            (drop (call $write (i32.const 1) (i32.const 0) (i32.const 1) (i32.const 8))))
          (func (export "_start") (local $op i32) (local $file i32)
            (drop (call $args (i32.const 32) (i32.const 256)))
            (local.set $op (i32.load8_u (i32.load (i32.const 36))))
            (local.set $file (i32.load8_u (i32.load (i32.const 40))))
            ;; patch-plan always proposes a replacement and a private diff.
            (if (i32.eq (local.get $op) (i32.const 112))
              (then (call $send (i32.const 128) (i32.const 18)) (return)))
            ;; query-input returns X for malformed, E for rejected, or exits.
            (if (i32.eq (local.get $op) (i32.const 113))
              (then
                (if (i32.eq (local.get $file) (i32.const 109))
                  (then (call $send (i32.const 160) (i32.const 1)) (return)))
                (if (i32.eq (local.get $file) (i32.const 114))
                  (then (call $send (i32.const 161) (i32.const 1)) (return)))
                (call $exit (i32.const 7))))
            ;; rejected-query fails after starting its report.
            (call $send (i32.const 139) (i32.const 7))
            (call $exit (i32.const 8))))"#,
    );
    for name in ["stopped.wat", "malformed.wat", "rejected.wat"] {
        put(&p, name, "(module $original)");
    }
    put(&p, "edit.json", "{}");
    let before = p.read("dev");
    assert_eq!(
        shell(&p, &["patch", "stopped.wat", "edit.json", "--write"], 7),
        ""
    );
    let error = shell(&p, &["patch", "malformed.wat", "edit.json", "--write"], 2);
    assert!(error.contains("invalid patch expansion"), "{error}");
    assert!(!error.contains("PRIVATE"));
    assert_eq!(
        shell(&p, &["query", "rejected.wat", "--type", "Coast"], 8),
        ""
    );
    assert_eq!(p.read("dev"), before);
}

#[test]
fn rejected_profile_destinations_preserve_the_disk() {
    let p = Project::new("profile-paths");
    p.cli(&["disk", "create", "dev"], 0);
    command(&p, "shell", include_str!("../bootstrap/shell.watt"));
    command(
        &p,
        "count",
        r#"(module (func (export "main") (result i32) i32.const 83))"#,
    );
    let ok = shell(
        &p,
        &[
            "profile",
            "count.wasm",
            "--no-sampling",
            "--report",
            "log.json",
            "--pprof",
            "count.pb",
            "--json",
        ],
        0,
    );
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&ok).unwrap()["results"],
        serde_json::json!([83])
    );

    // The current shell checks suffixes itself. An eight-field request
    // from an older shell must also preserve the input and existing reports.
    command(
        &p,
        "badprofile",
        r#"(module
          (import "watt_host_v1" "launch" (func $launch (param i32 i32 i32) (result i32)))
          ;; Bytes 0..32 hold argv. Empty options point at the NUL after profile.
          ;; The report slot aliases count.wasm, which has the wrong suffix.
          (memory (export "memory") 1)
          (data (i32.const 0) "\40\00\00\00\47\00\00\00\50\00\00\00\60\00\00\00")
          (data (i32.const 16) "\65\00\00\00\47\00\00\00\47\00\00\00\50\00\00\00")
          (data (i32.const 64) "profile\00")
          (data (i32.const 80) "count.wasm\00")
          (data (i32.const 96) "main\001\00")
          (func (export "_start")
            (drop (call $launch (i32.const 3) (i32.const 8) (i32.const 0)))))"#,
    );
    let saved = p.read("dev");
    let error = p.cli(&["run", "--shell", "--disk", "dev", "badprofile.wasm"], 2);
    assert!(error.contains("expected JSON report"), "{error}");
    assert!(!error.contains("command trapped"), "{error}");
    assert_eq!(p.read("dev"), saved);
    for (root, output, reason) in [
        ("..", "count.pb", "path escapes /home"),
        (
            ".",
            "../count.pb",
            r#"write "../count.pb": path escapes /home"#,
        ),
    ] {
        let error = shell(
            &p,
            &[
                "profile",
                "count.wasm",
                "--no-sampling",
                "--root",
                root,
                "--report",
                "log.json",
                "--pprof",
                output,
            ],
            2,
        );
        assert!(error.contains(reason), "{error}");
        assert!(!error.contains("command trapped"), "{error}");
        assert_eq!(p.read("dev"), saved);
    }
}

#[test]
fn benchmark_output_cannot_replace_a_directory() {
    let p = workspace("bench-dir-output", true);
    put(
        &p,
        "pkg/square.watt",
        include_str!("../examples/measure/square.watt"),
    );
    shell(
        &p,
        &[
            "bench",
            "pkg/square.watt",
            "--root",
            "pkg",
            "--emit-wasm",
            "-o",
            "candidate.wasm",
        ],
        0,
    );

    put(&p, "used.wasm/keep", "preserve");
    let saved = p.read("dev/files/candidate.wasm");
    let error = shell(
        &p,
        &[
            "bench",
            "pkg/square.watt",
            "--root",
            "pkg",
            "--emit-wasm",
            "-o",
            "used.wasm",
        ],
        2,
    );
    assert!(error.contains(r#"write "used.wasm""#), "{error}");
    assert!(error.contains("conflicting disk path"), "{error}");
    assert!(!error.contains("command trapped"), "{error}");
    assert_eq!(p.read("dev/files/used.wasm/keep"), b"preserve");
    assert_eq!(p.read("dev/files/candidate.wasm"), saved);
}

#[test]
fn tail_transfers_keep_their_caller_labels_and_saved_disk() {
    let p = workspace("tail-transfers", true);
    let source = include_str!("tail-calls.watt.txt");
    put(&p, "tail.watt", source);
    put(
        &p,
        "wrong.watt",
        &source.replace(
            "return_call_indirect $routes (type $step)",
            "return_call_indirect (param i32) (result i64)",
        ),
    );
    let result = script(&p, "test tail.watt app.wasm tests.wasm\nrun app.wasm\n", 0);
    assert_eq!(
        result,
        "PASS test_direct@deep (1)\nPASS test_indirect@deep (1)\nPASS test_main@ordinary (1)\n42\n"
    );
    let snapshot = || [p.read("dev/files/app.wasm"), p.read("dev/.watt-disk")];
    let saved = snapshot();
    let error = shell(&p, &["build", "wrong.watt", "app.wasm"], 2);
    assert!(error.contains("TYPE_MISMATCH"), "{error}");
    assert_eq!(snapshot(), saved);
}

#[test]
fn vectors_keep_scalar_suite_bindings_and_disk_results() {
    let source = include_str!("simd.watt.txt");
    let checks = include_str!("simd-suite.watt.txt");
    for directory in [true, false] {
        let p = workspace("vector-bindings", directory);
        put(&p, "vectors.watt", source);
        put(&p, "checks.watt", checks);
        put(
            &p,
            "bad.watt",
            &source.replace("extract_lane 3", "extract_lane 4"),
        );
        let result = script(
            &p,
            "test vectors.watt --suite checks.watt app.wasm tests.wasm\nrun app.wasm\n",
            0,
        );
        assert_eq!(
            result,
            "PASS test_inc (1)\nPASS test_main (1)\nPASS test_inc@wrap (1)\n42\n"
        );
        let snapshot = || {
            if directory {
                [p.read("dev/files/app.wasm"), p.read("dev/.watt-disk")]
            } else {
                [p.read("dev"), Vec::new()]
            }
        };
        let saved = snapshot();
        let error = shell(&p, &["build", "bad.watt", "app.wasm"], 2);
        assert!(error.contains("near byte"), "{error}");
        assert_eq!(snapshot(), saved);
    }
}

#[test]
fn shared_lint_simd_advice_is_read_only_and_resets_after_each_command() {
    let p = workspace("simd-lint-session", false);
    let source = include_str!("simd-writes.wat.txt");
    put(&p, "fits.wat", source);
    put(&p, "tail.wat", &source.replace("65520", "65521"));
    p.put("fits.wat", source);
    let lanes = include_str!("simd-lanes.wat.txt");
    put(&p, "lane-groups.wat", lanes);
    put(
        &p,
        "dependent-lanes.wat",
        &lanes.replace("(local.get $two)", "(local.get $first)"),
    );
    let stores = |width| {
        let bits = width * 8;
        let body = (0..16)
            .step_by(width)
            .map(|i| format!("(i32.store{bits} offset={i} (i32.const 65520) (local.get $v))"))
            .collect::<Vec<_>>()
            .join("\n");
        format!("(func (param $v i32)\n{body})")
    };
    let narrow = format!("(module (memory 1)\n{}\n{})", stores(1), stores(2));
    put(&p, "narrow.wat", &narrow);
    put(&p, "overlap.wat", &narrow.replace("offset=14", "offset=12"));
    let array = "(module (memory 1)
  (func (result i32) (local $p i32)
    (local.set $p (i32.const 65504))
    (loop $more
      (i32.store (local.get $p) (i32.add (i32.load (local.get $p)) (i32.const 7)))
      (local.set $p (i32.add (local.get $p) (i32.const 4)))
      (br_if $more (i32.lt_u (local.get $p) (i32.const 65536))))
    (local.get $p)))";
    put(&p, "array.wat", array);
    // Each iteration after the first reads the preceding iteration's write.
    let dependent = array.replace(
        "i32.load (local.get $p)",
        "i32.load (i32.sub (local.get $p) (i32.const 4))",
    );
    put(&p, "dependent.wat", &dependent);
    let before = p.read("dev");
    let native: serde_json::Value = serde_json::from_str(&p.cli(
        &["lint", "fits.wat", "--simd-hints", "--json", "--strict"],
        0,
    ))
    .unwrap();
    let log = script(
        &p,
        "lint fits.wat --strict --simd-hints --json\n\
         lint fits.wat --strict --json\n\
         lint tail.wat --strict --simd-hints --json\n\
         lint lane-groups.wat --strict --simd-hints --json\n\
         lint lane-groups.wat --strict --json\n\
         lint dependent-lanes.wat --strict --simd-hints --json\n\
         lint narrow.wat --strict --simd-hints --json\n\
         lint narrow.wat --strict --json\n\
         lint overlap.wat --strict --simd-hints --json\n\
         lint array.wat --strict --simd-hints --json\n\
         lint array.wat --strict --json\n\
         lint dependent.wat --strict --simd-hints --json\n\
         lint lane-groups.wat --strict --simd-hints\n",
        0,
    );
    let mut lines = log.lines();
    let reports: Vec<serde_json::Value> = lines
        .by_ref()
        .take(12)
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(reports.len(), 12);
    assert_eq!(reports[0], native);
    let mut plain = native;
    let hints = plain.as_object_mut().unwrap().remove("hints").unwrap();
    assert_eq!(hints[0]["code"], "SIMD_I32_STORE_QUAD");
    assert_eq!(reports[1], plain);
    assert_eq!(reports[2]["hints"], serde_json::json!([]));
    let mut ordinary = reports[3].clone();
    let hints = ordinary.as_object_mut().unwrap().remove("hints").unwrap();
    assert_eq!(reports[4], ordinary);
    assert_eq!(reports[5]["hints"], serde_json::json!([]));
    assert_eq!(hints.as_array().unwrap().len(), 3);
    for (hint, (code, lanes)) in hints.as_array().unwrap().iter().zip([
        ("SIMD_I64_PAIR", 2),
        ("SIMD_F32_QUAD", 4),
        ("SIMD_F64_PAIR", 2),
    ]) {
        assert_eq!(hint["code"], code);
        assert_eq!(hint["lanes"], lanes);
        assert_eq!(
            lines.next().unwrap(),
            format!(
                "lane-groups.wat:{}:{} {code} {} [{},{})",
                hint["span"]["line"],
                hint["span"]["column"],
                hint["message"].as_str().unwrap(),
                hint["span"]["start"],
                hint["span"]["end"]
            )
        );
    }
    assert_eq!(lines.next(), None);
    let mut ordinary = reports[6].clone();
    let hints = ordinary.as_object_mut().unwrap().remove("hints").unwrap();
    assert_eq!(reports[7], ordinary);
    assert_eq!(reports[8]["hints"], serde_json::json!([]));
    assert_eq!(hints.as_array().unwrap().len(), 2);
    for (hint, (code, op, lanes)) in hints.as_array().unwrap().iter().zip([
        ("SIMD_I8_STORE_GROUP", "i32.store8", 16),
        ("SIMD_I16_STORE_GROUP", "i32.store16", 8),
    ]) {
        assert_eq!(hint["code"], code);
        assert_eq!(hint["op"], op);
        assert_eq!(hint["lanes"], lanes);
    }
    let mut ordinary = reports[9].clone();
    let hints = ordinary.as_object_mut().unwrap().remove("hints").unwrap();
    assert_eq!(reports[10], ordinary);
    assert_eq!(reports[11]["hints"], serde_json::json!([]));
    assert_eq!(hints.as_array().unwrap().len(), 1);
    assert_eq!(hints[0]["code"], "SIMD_I32_ARRAY_ADD");
    assert_eq!(hints[0]["op"], "i32.add");
    assert_eq!(hints[0]["lanes"], 4);
    assert_eq!(
        hints[0]["span"],
        serde_json::json!({
            "line": 4, "column": 5, "start": array.find("(loop").unwrap(),
            "end": array.find("\n    (local.get $p)").unwrap()
        })
    );
    assert_eq!(p.read("dev"), before);

    let annotated = source.replacen(
        "    (i32.store (",
        "    ;; @lint-ignore SIMD_I32_STORE_QUAD: mittaus, λ ja 🚀\n    (i32.store (",
        1,
    );
    put(&p, "annotated.wat", &annotated);
    p.put("annotated.wat", &annotated);
    let before = p.read("dev");
    let native: serde_json::Value = serde_json::from_str(&p.cli(
        &[
            "lint",
            "annotated.wat",
            "--simd-hints",
            "--json",
            "--strict",
        ],
        0,
    ))
    .unwrap();
    let guest: serde_json::Value = serde_json::from_str(&shell(
        &p,
        &[
            "lint",
            "annotated.wat",
            "--simd-hints",
            "--json",
            "--strict",
        ],
        0,
    ))
    .unwrap();
    assert_eq!(native, guest);
    assert_eq!(native["hints"], serde_json::json!([]));
    let audit = &native["lint_ignores"][0];
    assert_eq!(audit["status"], "suppressed");
    assert_eq!(audit["code"], "SIMD_I32_STORE_QUAD");
    assert_eq!(audit["reason"], "mittaus, λ ja 🚀");
    assert_eq!(
        audit["target"]["start"],
        annotated.find("(i32.store (").unwrap()
    );
    assert_eq!(
        p.cli(&["lint", "annotated.wat", "--simd-hints", "--strict"], 0),
        shell(
            &p,
            &["lint", "annotated.wat", "--simd-hints", "--strict"],
            0
        )
    );
    let ordinary: serde_json::Value = serde_json::from_str(&shell(
        &p,
        &["lint", "annotated.wat", "--json", "--strict"],
        0,
    ))
    .unwrap();
    assert!(ordinary.get("lint_ignores").is_none());
    assert_eq!(p.read("dev"), before);
}

#[test]
fn profiles_accept_instruction_free_exports() {
    use serde_json::{json, Value};

    let p = workspace("profile-empty-export", false);
    let source = r#"(module (func (export "main")))"#;
    p.put("empty.wat", source);
    put(&p, "empty.wat", source);
    std::fs::create_dir(p.0.join("allowed")).unwrap();
    shell(&p, &["mkdir", "allowed"], 0);

    let args = [
        "profile",
        "empty.wat",
        "--invoke",
        "main",
        "--iterations",
        "2",
        "--json",
        "--report",
        "empty.json",
        "--pprof",
        "empty.pb",
    ];
    for requested in [false, true] {
        let mut command = args.to_vec();
        if !requested {
            command.push("--no-sampling");
        }
        let native = p.cli(&command, 0);
        let guest = shell(&p, &command, 0);
        for (output, on_disk) in [(&native, false), (&guest, true)] {
            let report: Value = serde_json::from_str(output).unwrap();
            assert_eq!(report["format"], "watt.profile.v2");
            assert_eq!(report["signature"], json!({"params": [], "results": []}));
            assert_eq!(report["results"], json!([[], []]));
            assert_eq!(report["instructions"], 0);
            assert_eq!(report["sites"], json!([]));
            assert_eq!(report["growth_bytes"], 0);
            // The native epoch sampler reports only its enabled state.
            if on_disk {
                assert_eq!(report["cpu"]["requested"], requested);
            } else {
                assert!(report["cpu"].get("requested").is_none());
            }
            assert_eq!(report["cpu"]["enabled"], requested);
        }
        assert_eq!(
            serde_json::from_slice::<Value>(&p.read("empty.json")).unwrap(),
            serde_json::from_str::<Value>(&native).unwrap()
        );
        assert_eq!(
            serde_json::from_str::<Value>(&p.cli(&["disk", "cat", "dev", "empty.json"], 0))
                .unwrap(),
            serde_json::from_str::<Value>(&guest).unwrap()
        );
    }

    assert!(!p.read("empty.pb").is_empty());
    assert!(p.cli(&["disk", "list", "dev"], 0).contains("empty.pb"));
    let native_before = (p.read("empty.json"), p.read("empty.pb"));
    let disk_before = p.read("dev");
    let mut invalid = args.to_vec();
    invalid.extend(["--root", "allowed"]);
    let native_error = p.cli(&invalid, 2);
    assert!(native_error.contains("outside workspace"), "{native_error}");
    let guest_error = shell(&p, &invalid, 2);
    assert!(
        guest_error.contains("source outside profile root"),
        "{guest_error}"
    );
    assert_eq!((p.read("empty.json"), p.read("empty.pb")), native_before);
    assert_eq!(p.read("dev"), disk_before);
}

#[test]
fn disk_profiles_keep_ordered_arguments_and_preserve_reports_on_rejection() {
    use serde_json::{json, Value};

    let p = workspace("profile-arguments", false);
    put(&p, "values.wat", include_str!("measurement-args.wat.txt"));
    let output = script(
        &p,
        "build values.wat values.wasm\n\
         profile values.wat --arg 42 --invoke sum --arg -1 --iterations 2 --json --report result.json --pprof result.pb\n\
         profile values.wasm --invoke echo --no-sampling --json --arg 0x2a --arg 18446744073709551615 --arg -0.0 --arg -nan:0x8000000000001 --arg '(v128.const i32x4 1 2 -1 0x03020100)'\n\
         profile values.wasm --invoke pair --no-sampling --json\n\
         profile values.wasm --no-sampling --json\n",
        0,
    );
    let reports: Vec<Value> = output
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let [sum, echo, pair, legacy] = reports.as_slice() else {
        panic!("{output}")
    };
    let saved: Value =
        serde_json::from_str(&p.cli(&["disk", "cat", "dev", "result.json"], 0)).unwrap();
    assert_eq!(sum, &saved);
    assert_eq!(sum["format"], "watt.profile.v2");
    assert_eq!(
        sum["signature"],
        json!({"params":["i32","i32"],"results":["i64"]})
    );
    assert_eq!(sum["args"], json!(["0x0000002a", "0xffffffff"]));
    assert_eq!(
        sum["results"],
        json!([["0x0000000000000029"], ["0x0000000000000029"]])
    );
    assert_eq!(sum["sites"][0]["file"], "values.wat");
    assert_eq!(sum["cpu"]["enabled"], true);
    assert!(p.cli(&["disk", "list", "dev"], 0).contains("result.pb"));

    let values = json!([
        "0x0000002a",
        "0xffffffffffffffff",
        "0x80000000",
        "0xfff8000000000001",
        "0x03020100ffffffff0000000200000001"
    ]);
    assert_eq!(echo["args"], values);
    assert_eq!(echo["results"], json!([values]));
    assert_eq!(echo["cpu"]["enabled"], false);
    assert_eq!(echo["wasm_sha256"], sum["wasm_sha256"]);
    assert_eq!(pair["args"], json!([]));
    assert_eq!(
        pair["results"],
        json!([["0xffffffff", "0x8000000000000001"]])
    );
    assert!(legacy.get("format").is_none());
    assert_eq!(legacy["results"], json!([-1]));

    // A shell must never send the new operation without the operands.
    // These ten fields would otherwise make a valid call to main.
    command(
        &p,
        "empty-args",
        r#"(module
        (import "watt_host_v1" "launch" (func $launch (param i32 i32 i32) (result i32)))
        (memory (export "memory") 1)
        (data (i32.const 0) "\40\00\00\00\48\00\00\00\50\00\00\00\60\00\00\00\65\00\00\00")
        (data (i32.const 20) "\48\00\00\00\48\00\00\00\48\00\00\00\48\00\00\00\48")
        (data (i32.const 64) "profile2\00")
        (data (i32.const 80) "values.wasm\00")
        (data (i32.const 96) "main\001\00")
        (func (export "_start") i32.const 3 i32.const 10 i32.const 0 call $launch drop))"#,
    );
    command(
        &p,
        "bad-sampler",
        r#"(module
        (import "watt_host_v1" "launch" (func $launch (param i32 i32 i32) (result i32)))
        (memory (export "memory") 1)
        (data (i32.const 0) "\40\00\00\00\47\00\00\00\50\00\00\00\60\00\00\00\65\00\00\00")
        (data (i32.const 20) "\47\00\00\00\47\00\00\00\70\00\00\00\80\00\00\00\90")
        (data (i32.const 64) "profile") (data (i32.const 80) "values.wasm")
        (data (i32.const 96) "main\001")
        (data (i32.const 112) "result.json") (data (i32.const 128) "result.pb")
        (data (i32.const 144) "--no-samplin")
        (func (export "_start") i32.const 3 i32.const 10 i32.const 0 call $launch drop))"#,
    );
    let before = p.read("dev");
    let error = p.cli(&["run", "--shell", "--disk", "dev", "bad-sampler.wasm"], 2);
    assert!(error.contains("invalid profile sampling option"), "{error}");
    assert!(!error.contains("command trapped"), "{error}");
    assert_eq!(p.read("dev"), before);
    let error = p.cli(&["run", "--shell", "--disk", "dev", "empty-args.wasm"], 2);
    assert!(error.contains("invalid profile2 request"), "{error}");
    for (name, value, reason) in [
        ("sum", "42", "expected 2 --arg values, got 1"),
        ("main", "-1", "expected 0 --arg values, got 1"),
        ("discard", "4294967296", "invalid --arg"),
    ] {
        let error = shell(
            &p,
            &[
                "profile",
                "values.wasm",
                "--invoke",
                name,
                "--arg",
                value,
                "--report",
                "result.json",
                "--pprof",
                "result.pb",
            ],
            2,
        );
        assert!(error.contains(reason), "{error}");
        assert!(!error.contains("command trapped"), "{error}");
        assert_eq!(p.read("dev"), before);
    }
}

fn assert_benchmark_publication_conflict(p: &Project, suite: &str, target: &str) {
    // The benchmark itself succeeds. The destination is a directory, so
    // publishing the successful report must fail without printing a result.
    let output = "occupied.json";
    let child = "occupied.json/child";
    put(p, child, "preserve");
    let before = p.read("dev");
    let error = shell_benchmark_budget(
        p,
        "48",
        &[
            "bench",
            suite,
            "--target",
            target,
            "--iterations",
            "1",
            "--samples",
            "1",
            "--json",
            "--report",
            output,
        ],
        2,
    );
    assert!(error.contains("conflicting disk path"), "{error}");
    assert!(!error.contains("PASS"), "{error}");
    assert_eq!(p.read("dev"), before);
    assert_eq!(p.cli(&["disk", "cat", "dev", child], 0), "preserve");
}

fn shell_benchmark_budget(p: &Project, budget: &str, args: &[&str], code: i32) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_watt"))
        .current_dir(&p.0)
        .env("WATT_BENCH_RESULT_BYTES", budget)
        .args(["run", "--shell", "--disk", "dev", "shell.wasm", "--"])
        .args(args)
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(code), "{budget}: {err}");
    if code == 0 {
        return String::from_utf8(out.stdout).unwrap();
    }
    assert!(out.stdout.is_empty());
    assert!(
        !err.contains("command trapped") && !err.contains("unreachable"),
        "{err}"
    );
    err.into_owned()
}

#[test]
fn watt_benchmark_v2_runs_saved_modules_and_rolls_back_failed_reports() {
    use serde_json::{json, Value};
    for directory in [true, false] {
        let p = empty_workspace("measure-fixed", directory);
        // First run the harness emitted by the native CLI without a
        // compiler on the disk. Source emission and execution are independent.
        std::fs::write(p.0.join("shell.wasm"), &bootstrap_modules()[1]).unwrap();
        p.put("target.wat", include_str!("measurement-args.wat.txt"));
        p.put("suite.watt", include_str!("measurement-bench.wat.txt"));
        p.cli(&["build", "target.wat", "-o", "target.wasm"], 0);
        p.cli(
            &["bench", "suite.watt", "--emit-wasm", "-o", "suite.wasm"],
            0,
        );
        for file in ["shell.wasm", "target.wasm", "suite.wasm"] {
            p.cli(&["disk", "put", "dev", file, file], 0);
        }
        let args = [
            "bench",
            "suite.wasm",
            "--target",
            "target.wasm",
            "--iterations",
            "3",
            "--samples",
            "2",
        ];
        let native: Value =
            serde_json::from_str(&p.cli(&[&args[..], &["--json"]].concat(), 0)).unwrap();
        let log = shell(
            &p,
            &[&args[..], &["--json", "--report", "saved.json"]].concat(),
            0,
        );
        let saved = p.cli(&["disk", "cat", "dev", "saved.json"], 0);
        assert_eq!(log.strip_suffix('\n').unwrap(), saved);
        let run: Value = serde_json::from_str(&saved).unwrap();
        for field in [
            "format",
            "target_sha256",
            "harness_sha256",
            "workload_sha256",
            "workload",
        ] {
            assert_eq!(run[field], native[field], "{field}");
        }
        assert_eq!(run["environment"]["driver"], "watt.measure.v1");
        assert_eq!(run["environment"]["generator"], "fixed-v2");
        assert_eq!(
            run["runtime"][0]["results"],
            json!(vec![["0x0000000000000029"]; 6])
        );
        assert_eq!(
            run["runtime"][0]["checksum"],
            native["runtime"][0]["checksum"]
        );
        let failure = shell(
            &p,
            &[&args[..], &["--max-ns", "0", "--report", "saved.json"]].concat(),
            1,
        );
        assert!(failure.contains("FAIL"), "{failure}");
        assert_eq!(p.cli(&["disk", "cat", "dev", "saved.json"], 0), saved);

        // A report quota must reject these fixed rows before executing the target.
        let denied = Command::new(env!("CARGO_BIN_EXE_watt"))
            .current_dir(&p.0)
            .env("WATT_DISK_FILE_BYTES", "4194304")
            .args(["run", "--shell", "--disk", "dev", "shell.wasm", "--"])
            .args(&args[..4])
            .args(["--iterations", "1000000", "--report", "saved.json"])
            .output()
            .unwrap();
        let rejected = String::from_utf8_lossy(&denied.stderr);
        assert_eq!(denied.status.code(), Some(2), "{rejected}");
        assert!(denied.stdout.is_empty());
        assert!(
            rejected.contains("benchmark report exceeds disk quota"),
            "{rejected}"
        );
        assert!(!rejected.contains("command trapped"), "{rejected}");
        assert_eq!(p.cli(&["disk", "cat", "dev", "saved.json"], 0), saved);

        if !directory {
            assert_benchmark_publication_conflict(&p, "suite.wasm", "target.wasm");
            // Replay the same six saved i64 rows on both hosts. An operator
            // reducing the packed-result budget must also constrain rechecks.
            p.put("saved.json", &saved);
            let recheck = [
                "bench",
                "--recheck",
                "saved.json",
                "--max-ns",
                "18446744073709551615",
                "--json",
                "--report",
                "checked.json",
            ];
            let replay = |budget: &str| {
                Command::new(env!("CARGO_BIN_EXE_watt"))
                    .current_dir(&p.0)
                    .env("WATT_BENCH_RESULT_BYTES", budget)
                    .args(recheck)
                    .output()
                    .unwrap()
            };
            let ok = replay("48");
            assert!(ok.status.success(), "{ok:?}");
            let local: Value = serde_json::from_slice(&ok.stdout).unwrap();
            let text = shell_benchmark_budget(&p, "48", &recheck, 0);
            let disk: Value = serde_json::from_str(&text).unwrap();
            for checked in [local, disk] {
                assert_eq!(
                    checked["runtime"][0]["results"],
                    run["runtime"][0]["results"]
                );
                assert_eq!(
                    checked["runtime"][0]["checksum"],
                    run["runtime"][0]["checksum"]
                );
            }
            let prior = p.read("checked.json");
            let before = p.read("dev");
            let short = replay("47");
            assert_eq!(short.status.code(), Some(2));
            assert!(short.stdout.is_empty());
            let err = shell_benchmark_budget(&p, "47", &recheck, 2);
            let reason = "benchmark results need 48 bytes, exceeding WATT_BENCH_RESULT_BYTES=47";
            assert!(String::from_utf8_lossy(&short.stderr).contains(reason));
            assert!(err.contains(reason), "{err}");
            assert_eq!(p.read("checked.json"), prior);
            assert_eq!(p.read("dev"), before);

            // A well-formed module with the wrong digest is rejected input.
            // It must never be reported as a trap in the current workload.
            let wrong = [
                &args[..],
                &[
                    "--baseline",
                    "saved.json",
                    "--baseline-target",
                    "suite.wasm",
                    "--report",
                    "checked.json",
                ],
            ]
            .concat();
            let err = shell_benchmark_budget(&p, "48", &wrong, 2);
            assert_eq!(
                err.lines().next(),
                Some("error: baseline target digest mismatch")
            );
            assert!(!err.contains("wasm backtrace"), "{err}");
            assert_eq!(p.read("dev"), before);

            // Flip only the lowest checksum bit. At this magnitude both
            // integers round to the same f64, but replay compares exact i64s.
            let checksum = run["runtime"][0]["checksum"].as_i64().unwrap();
            let changed = saved.replacen(&checksum.to_string(), &(checksum ^ 1).to_string(), 1);
            assert_ne!(saved, changed);
            put(&p, "changed.json", &changed);
            let before = p.read("dev");
            let err = shell_benchmark_budget(
                &p,
                "48",
                &[
                    "bench",
                    "--recheck",
                    "changed.json",
                    "--max-ns",
                    "1",
                    "--json",
                    "--report",
                    "saved.json",
                ],
                2,
            );
            assert_eq!(
                err.lines().next(),
                Some("error: invalid benchmark checksum")
            );
            assert!(!err.contains("wasm backtrace"), "{err}");
            assert_eq!(p.read("dev"), before);

            // A v1 harness on the same host ignores the v2 result budget.
            command(
                &p,
                "square",
                include_str!("../examples/measure/square.watt"),
            );
            p.cli(
                &["bench", "square.watt", "--emit-wasm", "-o", "legacy.wasm"],
                0,
            );
            p.cli(&["disk", "put", "dev", "legacy.wasm", "legacy.wasm"], 0);
            let legacy = ["bench", "legacy.wasm", "--target", "square.wasm"];
            assert!(shell_benchmark_budget(&p, "0", &legacy, 0).contains("small result=1764"));

            // A saved mixed suite budgets fixed tuples only. The scalar
            // still uses the original generator and has no per-call rows.
            command(
                &p,
                "mixed",
                &timed_scalar_target(
                    r#"(module
  (func (export "id") (param $x i32) (result i32) (local.get $x))
  (func (export "sum") (param i32 i32) (result i64)
    (i64.add (i64.extend_i32_s (local.get 0)) (i64.extend_i32_s (local.get 1)))))"#,
                    "(local.get $x)",
                ),
            );
            p.put(
                "mixed-suite.watt",
                r#"(interface $Api
                (func $id (param i32) (result i32))
                (func $sum (param i32 i32) (result i64)))
              (benchmark-suite $Both (target $Api)
                (benchmark $id "scalar" (args 4) (expect 4) (range -1 -1))
                (benchmark $sum "signed" (args 42 -1) (expect 41)))"#,
            );
            p.cli(
                &[
                    "bench",
                    "mixed-suite.watt",
                    "--emit-wasm",
                    "-o",
                    "mixed-suite.wasm",
                ],
                0,
            );
            p.cli(
                &["disk", "put", "dev", "mixed-suite.wasm", "mixed-suite.wasm"],
                0,
            );
            let mixed = [
                "bench",
                "mixed-suite.wasm",
                "--target",
                "mixed.wasm",
                "--iterations",
                "2",
                "--samples",
                "2",
                "--json",
                "--report",
                "mixed.json",
            ];
            let displayed = shell_benchmark_budget(&p, "32", &mixed, 0);
            let stored = p.cli(&["disk", "cat", "dev", "mixed.json"], 0);
            assert_eq!(displayed.trim_end(), stored);
            let report: Value = serde_json::from_str(&stored).unwrap();
            let cases = report["runtime"].as_array().unwrap();
            assert_eq!(cases.len(), 2);
            assert!(cases[0].get("results").is_none());
            assert_eq!(cases[0]["checksum"], -30_784);
            assert_eq!(cases[0]["samples_ns_per_op"].as_array().unwrap().len(), 2);
            assert_eq!(cases[1]["results"], json!(vec![["0x0000000000000029"]; 4]));
            let before = p.read("dev");
            let err = shell_benchmark_budget(&p, "31", &mixed, 2);
            assert!(err.contains("benchmark results need 32 bytes"), "{err}");
            assert_eq!(p.read("dev"), before);

            // Each of the six timed calls returns one packed i64.
            let exact = shell_benchmark_budget(&p, "48", &[&args[..], &["--json"]].concat(), 0);
            let accepted: Value = serde_json::from_str(&exact).unwrap();
            assert_eq!(
                accepted["runtime"][0]["results"],
                run["runtime"][0]["results"]
            );
            assert!(shell_benchmark_budget(&p, "49", &args, 0).contains("PASS"));
            for budget in ["47", "0"] {
                let err = shell_benchmark_budget(&p, budget, &args, 2);
                assert!(err.contains("WATT_BENCH_RESULT_BYTES"), "{err}");
            }

            // Both checks must finish before the trapping initializer can run.
            for (file, first, budget, reason) in [
                ("short", "i32", "47", "WATT_BENCH_RESULT_BYTES"),
                ("wrong", "f32", "48", "incompatible benchmark signature"),
            ] {
                command(
                    &p,
                    file,
                    &format!(
                        r#"(module (func $bad unreachable) (start $bad)
                  (func (export "sum") (param {first} i32) (result i64) unreachable))"#
                    ),
                );
                let before = p.read("dev");
                let target = format!("{file}.wasm");
                let mut request = args;
                request[3] = &target;
                let flags = [&request[..], &["--json", "--report", "saved.json"]].concat();
                let err = shell_benchmark_budget(&p, budget, &flags, 2);
                assert!(err.contains(reason), "{err}");
                assert_eq!(p.read("dev"), before);
            }

            // Now build both modules on this same disk. The guest harness must
            // drive the same six calls and reject the wrong signature before start.
            std::fs::write(p.0.join("compiler.wasm"), &bootstrap_modules()[0]).unwrap();
            for file in ["compiler.wasm", "suite.watt", "target.wat"] {
                p.cli(&["disk", "put", "dev", file, file], 0);
            }
            script(
                &p,
                "build target.wat app.wasm\n\
                 bench suite.watt --emit-wasm -o guest.wasm\n\
                 bench guest.wasm --target app.wasm --iterations 3 --samples 2 --report guest.json\n",
                0,
            );
            let saved = p.cli(&["disk", "cat", "dev", "guest.json"], 0);
            let guest: Value = serde_json::from_str(&saved).unwrap();
            assert_eq!(guest["format"], "watt.bench.v2");
            assert_eq!(guest["harness_sha256"], native["harness_sha256"]);
            assert_eq!(
                guest["runtime"][0]["results"],
                json!(vec![["0x0000000000000029"]; 6])
            );
            let before = p.read("dev");
            let mut wrong = args;
            wrong[1] = "guest.wasm";
            wrong[3] = "wrong.wasm";
            let err = shell(&p, &[&wrong[..], &["--report", "guest.json"]].concat(), 2);
            assert!(err.contains("incompatible benchmark signature"), "{err}");
            assert!(
                !err.contains("command trapped") && !err.contains("unreachable"),
                "{err}"
            );
            assert_eq!(p.read("dev"), before);
        }
    }
}

fn install_bootstrap(p: &Project, directory: bool) {
    let put_modules = || {
        for (name, _) in BOOTSTRAP {
            let module = format!("{name}.wasm");
            p.cli(&["disk", "put", "dev", &module, &module], 0);
        }
    };
    // Directory revisions can depend on inode metadata. Publish all files
    // through the CLI on each new directory disk.
    if directory {
        put_modules();
        return;
    }

    // Only the self-contained initial image is portable. Capture it before
    // the first test can mutate its disk, under the same process-local
    // source and CLI identities as bootstrap_modules(). Each copy goes into
    // a separate CLI-created file, retaining its private permissions.
    static IMAGE: OnceLock<Vec<u8>> = OnceLock::new();
    let mut populated_here = false;
    let image = IMAGE.get_or_init(|| {
        put_modules();
        populated_here = true;
        p.read("dev")
    });
    if !populated_here {
        std::fs::write(p.0.join("dev"), image).unwrap();
    }
}

include!("threads/environment.rs");
