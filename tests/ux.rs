mod common;
use common::Project;
use std::process::Command;

fn streams(p: &Project, args: &[&str], code: i32) -> (String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_watt"))
        .current_dir(&p.0)
        .env("NO_COLOR", "1")
        .args(args)
        .output()
        .unwrap();
    let out = String::from_utf8(output.stdout).unwrap();
    let err = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(code), "{args:?}: {out} {err}");
    assert!(!out.contains('\x1b') && !err.contains('\x1b'));
    (out, err)
}

#[test]
fn output_preflight_preserves_artifacts_and_suppresses_success_reports() {
    let p = Project::new("ux-output-preflight");
    std::fs::create_dir(p.0.join("reports")).unwrap();
    let hello = include_str!("../examples/hello.wat");
    let square = include_str!("../examples/square/square.watt");
    p.put("hello.wat", hello);
    p.put("square.watt", square);
    let profile = [
        "profile",
        "hello.wat",
        "--no-sampling",
        "--pprof",
        "counts.pb",
    ];
    let suite = ["test", "--emit-wasm", "square.watt", "-o", "suite.wasm"];
    p.cli(&profile, 0);
    p.cli(&suite, 0);
    // Make a partial replacement distinguishable from the previous good file.
    p.put("hello.wat", &hello.replace("42", "43"));
    p.put("square.watt", &square.replace("expect 25", "expect 26"));
    for (args, file) in [(profile, "counts.pb"), (suite, "suite.wasm")] {
        let previous = p.read(file);
        for path in ["reports", "novel.json/"] {
            let mut args = args.to_vec();
            args.extend(["--report", path]);
            let (out, err) = streams(&p, &args, 2);
            assert!(out.is_empty() && !err.is_empty(), "{args:?}");
            assert!(p.read(file) == previous, "replaced {file} on error");
        }
    }
    assert!(!p.0.join("novel.json").exists());

    p.put("id.watt", include_str!("../examples/proof/inline.watt"));
    let prove = &["prove", "id.watt"][..];
    let build = &[
        "build",
        "id.watt",
        "--require-verified",
        "--certificate",
        "id.cert",
    ][..];
    for (command, output) in [(prove, "id.cert"), (build, "id.wasm")] {
        let mut args = command.to_vec();
        args.extend(["--report", "result.json", "--json"]);
        let mut valid = args.clone();
        valid.extend(["-o", output]);
        let (out, _) = streams(&p, &valid, 0);
        let report: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(report["accepted"], true);
        p.put("result.json", "{}");
        for extra in [&[][..], &["-o", "reports"]] {
            let mut invalid = args.clone();
            invalid.extend_from_slice(extra);
            let (out, err) = streams(&p, &invalid, 2);
            assert!(out.is_empty() && !err.is_empty(), "{invalid:?}");
            assert_eq!(p.read("result.json"), b"{}");
        }
    }
    // Verification reads an existing certificate and needs no output path.
    let verify = ["verify", "id.watt", "--certificate", "id.cert", "--json"];
    let (out, _) = streams(&p, &verify, 0);
    let report: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(report["accepted"], true);
}

#[test]
fn discovery_and_recovery_without_a_workspace() {
    let p = Project::new("ux-help");
    let (overview, err) = streams(&p, &[], 0);
    assert!(err.is_empty() && overview.contains("watt run examples/hello.wat"));
    assert_eq!(overview, p.cli(&["help"], 0));
    assert!(p.cli(&["--version"], 0).contains(env!("CARGO_PKG_VERSION")));
    for cmd in [
        "check", "build", "run", "test", "doc", "fmt", "query", "lint", "patch", "tool", "expand",
        "review", "bench", "profile", "prove", "verify", "repl", "lsp", "index", "generate",
        "optimize", "explain", "disk",
    ] {
        let help = p.cli(&[cmd, "--help"], 0);
        assert!(help.contains("Usage") && help.contains("Example"), "{cmd}");
        assert_eq!(help, p.cli(&["help", cmd], 0));
    }
    assert_eq!(
        p.cli(&["disk", "put", "-h"], 0),
        p.cli(&["help", "disk", "put"], 0)
    );
    for (typo, correct) in [
        ("buidl", "build"),
        ("tst", "test"),
        ("checkk", "check"),
        ("checx", "check"),
    ] {
        let (out, err) = streams(&p, &[typo], 2);
        assert!(out.is_empty() && err.contains(&format!("Did you mean 'watt {correct}'")));
    }
    assert!(p
        .cli(&["disk", "craete", "unused"], 2)
        .contains("watt disk create"));
    assert!(!p.0.join("unused").exists());
    let (out, err) = streams(&p, &["build"], 2);
    assert!(out.is_empty() && err.contains("watt build --help"));
    let (out, err) = streams(&p, &["disk", "put"], 2);
    assert!(out.is_empty() && err.contains("watt disk --help"));
    let (out, err) = streams(&p, &["fmt", "missing.watt"], 2);
    assert!(out.is_empty() && err.contains("read missing.watt"));
    p.put("a.watt", "(module   (func))");
    let (out, err) = streams(&p, &["fmt", "a.watt", "--check"], 1);
    assert!(out.is_empty() && err.contains("--write"));
    assert_eq!(p.read("a.watt"), b"(module   (func))");
    p.cli(&["fmt", "a.watt", "--write"], 0);
    assert_eq!(
        streams(&p, &["fmt", "a.watt", "--check"], 0),
        (String::new(), String::new())
    );
}

#[test]
fn bundled_tools_keep_their_own_fuel_grants() {
    let p = Project::new("ux-bundled-tools");
    p.put(
        "input.watt",
        r#"(module (distinct $T i32) (func (export "value") (result i32) i32.const 5))"#,
    );
    let build = ["build", "input.watt", "-o", "result.wasm", "--no-cache"];
    let lint = ["lint", "input.watt", "--style", "--source-only", "--json"];
    let run = |args: &[&str], compiler_fuel: &str, command_fuel: &str| {
        Command::new(env!("CARGO_BIN_EXE_watt"))
            .current_dir(&p.0)
            .env("WATT_COMPILER_FUEL", compiler_fuel)
            .env("WATT_COMMAND_FUEL", command_fuel)
            .args(args)
            .output()
            .unwrap()
    };

    // Both tools enforce the grant assigned to their own store.
    let enough = "500000000";
    let compiled = run(&build, enough, "1");
    assert_eq!(compiled.status.code(), Some(0), "{compiled:?}");
    let wasm = p.read("result.wasm");
    let report = run(&lint, "1", enough);
    assert_eq!(report.status.code(), Some(0), "{report:?}");
    assert!(String::from_utf8_lossy(&report.stdout).contains("MISSING_DOC"));
    for (result, setting) in [
        (run(&build, "1", enough), "WATT_COMPILER_FUEL"),
        (run(&lint, enough, "1"), "WATT_COMMAND_FUEL"),
    ] {
        let error = String::from_utf8_lossy(&result.stderr);
        assert_eq!(result.status.code(), Some(2), "{error}");
        assert!(result.stdout.is_empty(), "{result:?}");
        assert!(
            error.contains(&format!("fuel limit 1, set {setting}")),
            "{error}"
        );
    }
    assert_eq!(p.read("result.wasm"), wasm);
}

#[test]
fn disk_preview_revision_and_machine_output() {
    let p = Project::new("ux-disk");
    p.cli(&["disk", "create", "image"], 0);
    let list = || {
        let (out, err) = streams(&p, &["disk", "list", "image", "--json"], 0);
        assert!(err.is_empty());
        serde_json::from_str::<Vec<String>>(&out).unwrap()
    };
    assert!(list().is_empty());
    let initial = p.read("image");
    let name = format!("é-{}.watt", "a".repeat(150));
    p.put("source", "(module)");
    let preview = p.cli(&["disk", "put", "image", &name, "source", "--dry-run"], 0);
    assert!(preview.contains("Create") && preview.contains("No changes saved"));
    assert_eq!(p.read("image"), initial);
    let rev = preview.split_whitespace().last().unwrap();
    p.cli(
        &["disk", "put", "image", &name, "source", "--revision", rev],
        0,
    );
    assert!(p
        .cli(&["disk", "put", "image", &name, "source", "--dry-run"], 0)
        .contains("Unchanged"));
    p.put("source", "new");
    let changed = p.read("image");
    assert!(p
        .cli(&["disk", "put", "image", &name, "source", "--dry-run"], 0)
        .contains("Replace"));
    for flags in [
        &["--dry-run", "--revision", rev][..],
        &["--revision", rev],
        &["--dry-run", "--dry-run"],
    ] {
        let mut args = vec!["disk", "put", "image", &name, "source"];
        args.extend_from_slice(flags);
        assert!(streams(&p, &args, 2).0.is_empty());
    }
    assert_eq!(p.read("image"), changed);
    p.cli(&["disk", "put", "image", "abc.watt", "source"], 0);
    assert_eq!(
        list(),
        ["/home/abc.watt".to_string(), format!("/home/{name}")]
    );
    assert_eq!(p.cli(&["disk", "cat", "image", &list()[1]], 0), "(module)");
    assert!(streams(&p, &["disk", "list", "missing", "--json"], 2)
        .0
        .is_empty());
}

// Close the only reader before spawn. Unlike piping to head, this does not
// depend on the platform's pipe capacity or the order the processes run in.
fn closed_pipe() -> std::io::PipeWriter {
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    writer
}

#[test]
fn cli_output_query_allows_an_early_reader_exit() {
    let p = Project::new("ux-query-pipe");
    let mut source = String::from("(module\n");
    for i in 0..600 {
        source.push_str(&format!(
            ";; Return counter {i}\n(func $counter{i} (result i32) (i32.const {i}))\n"
        ));
    }
    source.push_str(")\n");
    p.put("large.watt", &source);
    let args = ["query", "large.watt", "--format", "json"];
    let (out, err) = streams(&p, &args, 0);
    assert!(err.is_empty());
    let json: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(json["symbols"].as_array().unwrap().len(), 600);
    check_closed_stdout(&p, &args);
}

fn check_closed_stdout(p: &Project, args: &[&str]) {
    let output = Command::new(env!("CARGO_BIN_EXE_watt"))
        .current_dir(&p.0)
        .args(args)
        .stdout(closed_pipe())
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{args:?}: {err}");
    assert!(err.is_empty(), "{args:?}: {err}");
}

#[test]
fn cli_output_disk_writers_allow_an_early_reader_exit() {
    let p = Project::new("ux-disk-pipe");
    p.put("source.watt", "(module)\n");
    p.cli(&["disk", "create", "image", "source.watt"], 0);
    for args in [
        &["disk", "cat", "image", "source.watt"][..],
        &["disk", "snapshot", "image"],
    ] {
        check_closed_stdout(&p, args);
    }
}

#[test]
fn cli_output_closed_streams_preserve_input_errors() {
    let p = Project::new("ux-input-error");
    for close_stderr in [false, true] {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_watt"));
        cmd.current_dir(&p.0)
            .args(["query", "missing.watt"])
            .stdout(closed_pipe());
        if close_stderr {
            cmd.stderr(closed_pipe());
        }
        let output = cmd.output().unwrap();
        assert_eq!(output.status.code(), Some(2));
        if !close_stderr {
            assert!(String::from_utf8_lossy(&output.stderr).contains("missing.watt"));
        }
    }
}

#[cfg(target_os = "linux")]
fn check_full_stdout(format: &str) {
    let p = Project::new(&format!("ux-full-{format}"));
    let args = ["query", "tiny.watt", "--format", format];
    p.put("tiny.watt", "(module)");
    let full = std::fs::OpenOptions::new()
        .write(true)
        .open("/dev/full")
        .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_watt"))
        .current_dir(&p.0)
        .args(args)
        .stdout(full)
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{args:?}: {err}");
    assert!(err.contains("error:") && !err.contains("panicked"), "{err}");
}

#[cfg(target_os = "linux")]
#[test]
fn cli_output_reports_immediate_write_errors() {
    check_full_stdout("json");
}

#[cfg(target_os = "linux")]
#[test]
fn cli_output_reports_buffered_write_errors() {
    // No trailing newline. An unchecked final flush silently loses all eight bytes.
    check_full_stdout("source");
}

#[test]
fn cli_output_closed_reader_preserves_negative_results() {
    let p = Project::new("ux-closed-result");
    p.put(
        "failed.watt",
        r#"(module (func (export "f") (result i32) (test (args) (expect 2)) i32.const 1))"#,
    );
    p.put("invalid.watt", "(module (func (result i32) f32.const 1))");
    for args in [
        &["test", "failed.watt"][..],
        &["lint", "invalid.watt", "--json"],
    ] {
        let (report, errors) = streams(&p, args, 1);
        assert!(!report.is_empty() && errors.is_empty());
        let output = Command::new(env!("CARGO_BIN_EXE_watt"))
            .current_dir(&p.0)
            .args(args)
            .stdout(closed_pipe())
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert!(output.stderr.is_empty());
    }
}

#[test]
fn lint_batch_preserves_single_file_reports_and_status() {
    let p = Project::new("lint-batch");
    p.put("first.watt", "(module (func $first (export \"first\")))");
    p.put("clean.watt", "(module)");
    p.put(
        "invalid.watt",
        "(module (func $invalid (export \"invalid\") (result i32) (f64.const 1)))",
    );
    p.put("last file.watt", "(module (func $last (export \"last\")))");
    for flags in [
        &["--style", "--source-only", "--strict"][..],
        &["--style", "--source-only", "--strict", "--json"],
        &["--style", "--source-only", "--json"],
        &["--json"],
    ] {
        let warnings_fail = flags.contains(&"--strict");
        let style = flags.contains(&"--style");
        let cases = [
            ("first.watt", i32::from(warnings_fail)),
            ("clean.watt", 0),
            ("invalid.watt", i32::from(!style || warnings_fail)),
            ("missing.watt", 2),
            ("last file.watt", i32::from(warnings_fail)),
        ];
        let mut expected = (String::new(), String::new());
        let mut status = 0;
        let mut args = vec!["lint", "--batch"];
        args.extend_from_slice(flags);
        args.push("--");
        for (index, (file, code)) in cases.into_iter().enumerate() {
            let mut single = vec!["lint", file];
            single.extend_from_slice(flags);
            let (out, err) = streams(&p, &single, code);
            expected.0.push_str(&out);
            expected.1.push_str(&err);
            status = status.max(code);
            args.push(file);
            if matches!(index, 1 | 2 | 4) {
                assert_eq!(streams(&p, &args, status), expected);
            }
        }
    }

    for args in [
        &["lint", "--batch", "--"][..],
        &["lint", "--batch", "clean.watt"],
        &["lint", "--batch", "--duplicates", "--", "clean.watt"],
        &[
            "lint",
            "--batch",
            "--strict",
            "--strict",
            "--",
            "clean.watt",
        ],
    ] {
        assert!(streams(&p, args, 2).0.is_empty());
    }
}

#[test]
fn rooted_lint_batch_reports_later_files_after_scope_rejection() {
    let p = Project::new("rooted-lint-batch");
    p.put("src/clean.watt", "(module $clean)");
    p.put("src/warn.watt", "(module (func $warn (local $unused i32)))");
    p.put("src/last.watt", "(module $last)");
    p.put("src-other/outside.watt", "(module $outside)");

    let flags = ["--root", "src", "--json", "--strict"];
    let mut batch = vec!["lint", "--batch"];
    batch.extend(flags);
    batch.extend(["--", "src/clean.watt", "src/warn.watt"]);
    let (clean, warn) = {
        let (clean, error) = streams(&p, &[&["lint", "src/clean.watt"][..], &flags].concat(), 0);
        assert!(error.is_empty());
        let (warn, error) = streams(&p, &[&["lint", "src/warn.watt"][..], &flags].concat(), 1);
        assert!(error.is_empty());
        assert!(warn.contains("UNUSED_LOCAL"));
        (clean, warn)
    };
    assert_eq!(
        streams(&p, &batch, 1),
        (format!("{clean}{warn}"), String::new())
    );

    let invalid = [&["lint", "src-other/outside.watt"][..], &flags].concat();
    let (out, denied) = streams(&p, &invalid, 2);
    assert!(out.is_empty() && denied.contains("source outside requested root"));
    let (last, error) = streams(&p, &[&["lint", "src/last.watt"][..], &flags].concat(), 0);
    assert!(error.is_empty());
    batch.extend(["src-other/outside.watt", "src/last.watt"]);
    assert_eq!(
        streams(&p, &batch, 2),
        (format!("{clean}{warn}{last}"), denied)
    );
}

#[test]
fn lint_batch_checks_saved_suites_and_continues_after_style_validation() {
    let p = Project::new("lint-batch-inputs");
    p.put(
        "cases.watt",
        include_str!("../examples/contracts/percentage-tests.watt"),
    );
    p.put("clean.watt", "(module)");
    p.put("wrong.watt", "(module (func (result i32) (f64.const 1)))");
    let (reports, err) = streams(
        &p,
        &[
            "lint",
            "--batch",
            "--json",
            "--",
            "cases.watt",
            "clean.watt",
        ],
        0,
    );
    assert!(err.is_empty());
    let files: Vec<_> = reports
        .lines()
        .map(|report| serde_json::from_str::<serde_json::Value>(report).unwrap()["file"].clone())
        .collect();
    assert_eq!(files, ["cases.watt", "clean.watt"]);

    let (out, err) = streams(
        &p,
        &[
            "lint",
            "--batch",
            "--style",
            "--json",
            "--",
            "wrong.watt",
            "clean.watt",
        ],
        2,
    );
    assert_eq!(
        err,
        streams(&p, &["lint", "--style", "--json", "wrong.watt"], 2).1
    );
    assert_eq!(
        out,
        streams(&p, &["lint", "--style", "--json", "clean.watt"], 0).0
    );
}

#[test]
fn report_source_modes_keep_independent_inputs() {
    use std::io::Write;
    use std::process::Stdio;

    let p = Project::new("report-source-modes");
    p.put(
        "tasks.watt",
        "(module\n  ;; TODO verify boundary values\n  (func $f))",
    );
    let (tasks, err) = streams(
        &p,
        &["doc", "--format", "tasks", "--source-only", "tasks.watt"],
        0,
    );
    assert!(err.is_empty() && tasks.contains("verify boundary values"));

    let mut query = Command::new(env!("CARGO_BIN_EXE_watt"))
        .current_dir(&p.0)
        .args(["query", "unsaved.watt", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    query.stdin.take().unwrap().write_all(b"(module)").unwrap();
    let output = query.wait_with_output().unwrap();
    assert!(output.status.success());
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["file"], "unsaved.watt");
    assert_eq!(report["diagnostics"], serde_json::json!([]));
    assert!(!p.0.join("unsaved.watt").exists());
}

#[cfg(target_os = "linux")]
#[test]
fn build_job_help_version_and_usage_work_without_a_service() {
    let p = Project::new("ux-build-job-help");
    let (version, err) = streams(&p, &["--version"], 0);
    assert_eq!(version, concat!("watt ", env!("CARGO_PKG_VERSION"), "\n"));
    assert!(err.is_empty());
    assert_eq!(
        streams(&p, &["build", "--version"], 0),
        (version.clone(), String::new())
    );

    let (help, err) = streams(&p, &["build", "--help"], 0);
    assert!(err.is_empty());
    for text in [
        "SOURCE -o MODULE.wasm [--root DIR]",
        "Proof options",
        "--json",
        "watt build examples/hello.wat -o target/hello.wasm",
        "Build jobs",
    ] {
        assert!(help.contains(text), "{text}");
    }

    for (topic, usage) in [
        (&["serve"][..], "--config FILE"),
        (&["mcp"][..], "--socket PATH"),
        (&["submit"][..], "--source FILE --recipe build|test"),
        (&["status"][..], "--job ID"),
        (&["cancel"][..], "--job ID"),
        (&["result"][..], "--job ID"),
        (&["artifact"][..], "list|get|pull"),
        (&["artifact", "list"][..], "An empty JSON list is []"),
        (&["artifact", "get"][..], "JSON includes the exact bytes"),
        (&["artifact", "pull"][..], "--destination NAME"),
    ] {
        let mut args = vec!["build"];
        args.extend_from_slice(topic);
        args.push("--help");
        let (help, err) = streams(&p, &args, 0);
        assert!(err.is_empty(), "{args:?}");
        assert!(
            help.contains("Usage") && help.contains("Example") && help.contains(usage),
            "{args:?}: {help}"
        );
        *args.last_mut().unwrap() = "--version";
        assert_eq!(streams(&p, &args, 0), (version.clone(), String::new()));
    }

    for (args, topic, problem) in [
        (
            &["build", "serve", "--config"][..],
            "serve",
            "expected --config",
        ),
        (
            &["build", "mcp", "--socket"][..],
            "mcp",
            "expected --socket",
        ),
        (
            &["build", "submit", "--source", "app.watt"][..],
            "submit",
            "recipe",
        ),
        (
            &["build", "status", "--job", "one", "--job", "two"][..],
            "status",
            "duplicate argument --job",
        ),
        (
            &[
                "build", "artifact", "list", "--job", "one", "--json", "--format", "json",
            ][..],
            "artifact list",
            "output format was specified more than once",
        ),
    ] {
        let (out, err) = streams(&p, args, 2);
        assert!(
            out.is_empty() && err.contains(problem),
            "{args:?}: {out} {err}"
        );
        assert!(err.contains(&format!("watt build {topic} --help")), "{err}");
    }

    // A valid request whose transport is unavailable is also a usage error.
    // Keep the environment clean for this control and capture both streams.
    let output = Command::new(env!("CARGO_BIN_EXE_watt"))
        .current_dir(&p.0)
        .env_remove("WATT_BUILD_SOCKET")
        .env_remove("NO_COLOR")
        .args(["build", "status", "--job", "one", "--json"])
        .output()
        .unwrap();
    let err = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(2), "{err}");
    assert!(output.stdout.is_empty());
    assert!(
        err.contains("set WATT_BUILD_SOCKET") && !err.contains('\x1b'),
        "{err}"
    );
    assert_eq!(std::fs::read_dir(&p.0).unwrap().count(), 0);
}

#[test]
fn compiled_extensionless_sources_keep_legacy_build_verb_names() {
    let p = Project::new("ux-build-job-file-names");
    let source = include_str!("../examples/hello.wat");
    p.put("control.wat", source);
    assert_eq!(
        streams(&p, &["build", "control.wat", "-o", "control.wasm"], 0),
        (String::new(), String::new())
    );
    let control = p.read("control.wasm");
    assert!(control.starts_with(b"\0asm"));

    for name in [
        "serve", "mcp", "submit", "status", "cancel", "result", "artifact",
    ] {
        p.put(name, source);
        let output = format!("{name}.wasm");
        let (out, err) = streams(&p, &["build", name, "--root", ".", "-o", &output], 0);
        assert!(out.is_empty() && err.is_empty(), "{name}: {out} {err}");
        assert_eq!(p.read(&output), control, "{name}");
        assert_eq!(p.read(name), source.as_bytes());
    }
}
