//! Exercise the same CLI and file formats that a successor compiler can implement.
mod common;
use common::Project;
use std::fs;

const SQUARE: &str = include_str!("../examples/square/square.watt");

#[test]
fn suite_keywords_in_comments_do_not_change_module_validation() {
    let p = Project::new("suite-keyword");
    for kind in ["test-suite", "benchmark-suite"] {
        let valid = format!(";; {kind}\n(module (func (result i32) i32.const 5))");
        p.put("entry.watt", &valid);
        p.cli(&["check", "entry.watt"], 0);
        p.put("entry.watt", &valid.replace("i32.const 5", "nop"));
        let error = p.cli(&["check", "entry.watt"], 2);
        assert!(error.contains("type mismatch"), "{error}");
    }
}

#[test]
fn hello_and_byte_buffers() {
    let p = Project::new("bytes");
    p.put("hello.wat", include_str!("../examples/hello.wat"));
    p.cli(&["build", "hello.wat", "-o", "hello.wasm"], 0);
    assert_eq!(p.cli(&["run", "hello.wasm"], 0), "42\n");
    p.put("bytes.watt", include_str!("../examples/bytes.watt"));
    assert_eq!(p.cli(&["test", "bytes.watt"], 0).matches("PASS").count(), 5);
}

#[test]
fn explicit_wasm_profile_is_a_request_not_host_authority() {
    let p = Project::new("wasm-profile-request");
    p.put("hello.wat", include_str!("../examples/hello.wat"));
    assert_eq!(
        p.cli(&["run", "hello.wat", "--wasm-profile", "deterministic"], 0),
        "42\n"
    );
    let raw =
        wat::parse_str("(module (func (export \"main\") (result i32) i32.const 42))").unwrap();
    fs::write(p.0.join("plain.wasm"), &raw).unwrap();
    assert_eq!(p.cli(&["run", "plain.wasm"], 0), "42\n");
    assert_eq!(
        p.cli(&["run", "--wasm-profile", "deterministic", "plain.wasm"], 0),
        "42\n"
    );
    for source in ["plain.wasm", "missing.wasm"] {
        let log = p.cli(&["run", source, "--wasm-profile", "gc"], 2);
        assert!(
            log.contains("gc is not authorized by the native host operator"),
            "{log}"
        );
    }
    // Even stable input needs a separate operator grant when explicitly
    // selecting the relaxed profile. Missing input must not be read first.
    for source in ["plain.wasm", "missing.wasm"] {
        let log = p.cli(&["run", source, "--wasm-profile", "relaxed-simd"], 2);
        assert!(
            log.contains("not authorized by the native host operator"),
            "{log}"
        );
    }
    for args in [
        vec!["run", "missing.watt", "--wasm-profile", "relaxed-simd"],
        vec![
            "run",
            "missing.wasm",
            "--disk",
            "missing.disk",
            "--wasm-profile",
            "relaxed-simd",
        ],
        vec![
            "run",
            "missing.wasm",
            "--wasi",
            "--wasm-profile",
            "relaxed-simd",
        ],
        vec![
            "run",
            "missing.wasm",
            "--root",
            "missing",
            "--wasm-profile",
            "relaxed-simd",
        ],
        vec![
            "run",
            "missing.wasm",
            "--allow-git",
            "--wasm-profile",
            "relaxed-simd",
        ],
        vec![
            "run",
            "missing.wasm",
            "--allow-ai",
            "echo",
            "--wasm-profile",
            "relaxed-simd",
        ],
    ] {
        let log = p.cli(&args, 2);
        assert!(
            log.contains("requires a pure native .wasm run"),
            "{args:?}: {log}"
        );
    }
    for (args, expected) in [
        (
            vec!["run", "missing.wasm", "--wasm-profile"],
            "missing value for --wasm-profile",
        ),
        (
            vec!["run", "missing.wasm", "--wasm-profile", "RELAXED-SIMD"],
            "expected --wasm-profile",
        ),
        (
            vec![
                "run",
                "missing.wasm",
                "--wasm-profile",
                "deterministic",
                "--wasm-profile",
                "relaxed-simd",
            ],
            "duplicate argument --wasm-profile",
        ),
        (
            vec!["test", "missing.wasm", "--wasm-profile", "relaxed-simd"],
            "unexpected argument",
        ),
        (
            vec![
                "build",
                "missing.wasm",
                "--wasm-profile",
                "relaxed-simd",
                "-o",
                "untouched.wasm",
            ],
            "unexpected argument",
        ),
        (
            vec!["prove", "missing.wasm", "--wasm-profile", "relaxed-simd"],
            "unexpected argument",
        ),
    ] {
        let log = p.cli(&args, 2);
        assert!(log.contains(expected), "{args:?}: {log}");
    }
    // Reversing the conflict must not silently fall back to deterministic
    // execution, even when the real saved module would otherwise run.
    for source in ["plain.wasm", "missing.wasm"] {
        let log = p.cli(
            &[
                "run",
                source,
                "--wasm-profile",
                "relaxed-simd",
                "--wasm-profile",
                "deterministic",
            ],
            2,
        );
        assert!(log.contains("duplicate argument --wasm-profile"), "{log}");
    }
    let log = p.cli(
        &[
            "run",
            "missing.wasm",
            "--wasm-profile",
            "relaxed-simd",
            "--wasm-profile",
            "relaxed-simd",
        ],
        2,
    );
    assert!(log.contains("duplicate argument --wasm-profile"), "{log}");
    assert_eq!(p.read("plain.wasm"), raw);
    assert!(!p.0.join("untouched.wasm").exists());
    assert!(!p.0.join("missing.disk").exists());
    assert_eq!(p.cli(&["run", "plain.wasm"], 0), "42\n");
}

#[test]
fn reusable_suite_and_independent_changes() {
    let p = Project::new("suite");
    p.put("square.watt", SQUARE);
    p.cli(&["build", "square.watt", "-o", "release.wasm"], 0);
    p.cli(
        &[
            "test",
            "--emit-wasm",
            "square.watt",
            "-o",
            "suite.wasm",
            "--report",
            "old.json",
        ],
        0,
    );
    p.cli(
        &["test", "--emit-wasm", "square.watt", "-o", "repeat.wasm"],
        0,
    );
    assert_eq!(p.read("suite.wasm"), p.read("repeat.wasm"));
    for (name, src, code) in [
        ("a.wat", include_str!("../examples/square/a.wat"), 0),
        ("b.wat", include_str!("../examples/square/b.wat"), 0),
        ("bad.wat", include_str!("../examples/square/bad.wat"), 1),
    ] {
        p.put(name, src);
        let result = p.cli(&["test", "suite.wasm", "--target", name], code);
        assert!(result.contains(if code == 0 {
            "PASS test_square (1)"
        } else {
            "FAIL test_square (0)"
        }));
    }
    p.cli(&["build", "a.wat", "-o", "plain.wasm"], 0);
    assert_eq!(p.read("release.wasm"), p.read("plain.wasm"));
    p.put("square.watt", &SQUARE.replace("expect 25", "expect 26"));
    p.cli(&["build", "square.watt", "-o", "new.wasm"], 0);
    assert_eq!(p.read("new.wasm"), p.read("release.wasm"));
    let changes = p.cli(
        &[
            "test",
            "--emit-wasm",
            "square.watt",
            "-o",
            "changed.wasm",
            "--compare",
            "old.json",
            "--report",
            "new.json",
        ],
        0,
    );
    assert!(changes.contains("test_square: expectation changed from 25 to 26"));
    assert!(!changes.contains("implementation changed"));
    assert_ne!(p.read("suite.wasm"), p.read("changed.wasm"));
    p.cli(&["test", "changed.wasm", "--target", "release.wasm"], 1);
    let json: serde_json::Value = serde_json::from_slice(&p.read("new.json")).unwrap();
    assert_eq!(json["tests"][0]["span"]["line"], 3);
    assert_eq!(json["tests"][0]["expect"], 26);
}

#[test]
fn missing_incompatible_trapping_and_unbounded_targets() {
    let p = Project::new("errors");
    p.put("square.watt", SQUARE);
    for (function, message) in [
        ("", "missing binding"),
        (
            "(func (export \"square\") (result i32) i32.const 25)",
            "incompatible binding",
        ),
        (
            "(func (export \"square\") (param i32) (result i32) unreachable)",
            "trap in test_square",
        ),
        (
            "(func (export \"square\") (param i32) (result i32) (loop br 0) unreachable)",
            "fuel",
        ),
    ] {
        p.put("target.wat", &format!("(module {function})"));
        let log = p.cli(&["test", "square.watt", "--target", "target.wat"], 2);
        assert!(log.contains(message), "{log}");
    }
}

#[test]
fn comments_i64_and_fresh_state_per_case() {
    let p = Project::new("state");
    p.put(
        "state.watt",
        r#"(module
      (; (test (; nested ;) (args 1)) ;)
      (memory 1) (data (i32.const 0) "(test (args 7))")
      (global $n (mut i64) (i64.const 0))
      (func $f (param i32 i64) (result i64)
        ;; (test)
        (test (args 0 0xffff_ffff_ffff_ffff) (expect -1))
        (test (args 0 9223372036854775807) (expect 9223372036854775807))
        global.get $n local.get 1 i64.add
        i64.const 7 global.set $n)
      (export "f" (func $f)))"#,
    );
    let log = p.cli(&["test", "state.watt"], 0);
    assert_eq!(log, "PASS test_f (1)\nPASS test_f#2 (1)\n");
}

#[test]
fn invalid_features_and_cases_do_not_produce_output() {
    let p = Project::new("negative");
    // Ordinary requests cannot mint operator capabilities. Distinguish an
    // incompatible route from a compatible one that lacks authorization.
    for (profile, file, wasi, reason) in [
        (
            "memory64",
            "missing.wasm",
            false,
            "memory64 is not authorized by the native host operator",
        ),
        (
            "memory64",
            "missing.wasm",
            true,
            "memory64 requires a pure native .wasm run",
        ),
        (
            "exceptions",
            "missing.wasm",
            false,
            "exceptions are not authorized by the native host operator",
        ),
        (
            "exceptions",
            "missing.wasm",
            true,
            "exceptions are not authorized by the native host operator",
        ),
        (
            "exceptions",
            "missing.wat",
            true,
            "exceptions require a native pure run or direct WASI command",
        ),
    ] {
        let mut args = vec!["run", file, "--wasm-profile", profile];
        if wasi {
            args.push("--wasi");
        }
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_watt"))
            .args(&args)
            .current_dir(&p.0)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(output.stdout.is_empty(), "{args:?}");
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(error.contains(reason), "{args:?}: {error}");
        assert!(!error.contains(file), "{args:?}: {error}");
    }
    for (body, reason) in [
        ("(func (test (args) (expect 0)))", "exported function"),
        (
            "(func (export \"f\") (result f32) (test (args) (expect 1e99)) f32.const 1)",
            "invalid expectation",
        ),
        (
            "(func (export \"f\") (result i32) (test (args 1) (expect 1)) i32.const 1)",
            "expected 0 arguments",
        ),
        (
            "(func (export \"f\") (result i32) (test (args) (expect 4294967296)) i32.const 0)",
            "invalid expectation",
        ),
        ("(func (test (args)))", "expected (test"),
        ("(func (result i32))", "invalid WebAssembly"),
        (
            "(func (param v128 i32) (result v128) local.get 0 local.get 1 i8x16.relaxed_swizzle)",
            "type mismatch",
        ),
        (
            "(func (export \"f\")) (func (export \"f\"))",
            "duplicate export",
        ),
    ] {
        p.put("bad.watt", &format!("(module {body})"));
        let log = p.cli(&["build", "bad.watt", "-o", "bad.wasm"], 2);
        assert!(log.contains(reason), "{log}");
        assert!(!p.0.join("bad.wasm").exists());
    }
}

#[test]
fn nested_links_share_definitions_and_remap_start_and_call_indices() {
    let p = Project::new("links");
    p.put(
        "lib/math.watt",
        include_str!("../examples/link/lib/math.watt"),
    );
    p.put(
        "lib/more.watt",
        r#"(module
        (import-source "math.watt" "add" (func $add (param i32 i32) (result i32)))
        (func (export "twice") (param i32) (result i32) local.get 0 local.get 0 call $add))"#,
    );
    p.put(
        "src/app.watt",
        r#"(module
        (import-source "../lib/more.watt" "twice" (func $twice (param i32) (result i32)))
        (import-source "../lib/math.watt" "add" (func $add (param i32 i32) (result i32)))
        (global $n (mut i32) (i32.const 0))
        (func $init i32.const 4 call $twice global.set $n)
        (start $init)
        (func (export "main") (result i32) global.get $n i32.const 1 call $add))"#,
    );
    p.cli(&["build", "src/app.watt", "-o", "app.wasm"], 0);
    assert_eq!(p.cli(&["run", "app.wasm"], 0), "9\n");
    let wasm = p.read("app.wasm");
    for section in wasmparser::Parser::new(0).parse_all(&wasm) {
        if let wasmparser::Payload::FunctionSection(r) = section.unwrap() {
            assert_eq!(r.count(), 4);
        }
    }
    let sub = Project(p.0.join("src"));
    sub.cli(&["build", "app.watt", "--root", "..", "-o", "same.wasm"], 0);
    assert_eq!(wasm, sub.read("same.wasm"));
}

#[test]
fn source_boundaries_and_signature_errors_include_location() {
    let p = Project::new("bounds");
    p.put("outside.watt", "(module)");
    p.put("lib.watt", r#"(module (func (export "f") (param i32)))"#);
    p.put("state.watt", "(module (memory 1))");
    for (path, item, reason) in [
        ("missing.watt", "f", "missing.watt"),
        ("lib.watt", "g", "missing function export"),
        ("lib.watt", "f", "incompatible signature"),
        ("state.watt", "f", "functions only"),
        ("app.watt", "f", "import cycle"),
        ("https://example.invalid", "f", "relative local source"),
    ] {
        p.put(
            "app.watt",
            &format!("(module\n  (import-source \"{path}\" \"{item}\" (func)))"),
        );
        let log = p.cli(&["check", "app.watt"], 2);
        assert!(
            log.contains("2:3: import-source") && log.contains(reason),
            "{log}"
        );
    }
    p.put(
        "app.watt",
        r#"(module (import-source "lib.watt" "t" (type $t)))"#,
    );
    assert!(p
        .cli(&["check", "app.watt"], 2)
        .contains("supports only functions"));
    p.put(
        "src/app.watt",
        r#"(module (import-source "../outside.watt" "f" (func)))"#,
    );
    assert!(p
        .cli(&["check", "src/app.watt", "--root", "src"], 2)
        .contains("escapes workspace"));
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("../outside.watt", p.0.join("src/link.watt")).unwrap();
        p.put(
            "src/app.watt",
            r#"(module (import-source "link.watt" "f" (func)))"#,
        );
        assert!(p
            .cli(&["check", "src/app.watt", "--root", "src"], 2)
            .contains("escapes workspace"));
    }
}

#[test]
fn output_aliases_do_not_overwrite_source_or_suite() {
    let p = Project::new("aliases");
    p.put("square.watt", SQUARE);
    p.cli(&["build", "square.watt", "-o", "./square.watt"], 2);
    assert_eq!(p.read("square.watt"), SQUARE.as_bytes());
    p.cli(
        &[
            "test",
            "--emit-wasm",
            "square.watt",
            "-o",
            "./out",
            "--report",
            "out",
        ],
        2,
    );
    assert!(!p.0.join("out").exists());
}

#[test]
fn imported_function_in_a_table_retains_its_type_and_binding() {
    let p = Project::new("table");
    p.put("math.watt", include_str!("../examples/link/lib/math.watt"));
    p.put(
        "table.watt",
        r#"(module
      (import-source "math.watt" "add" (func $add (param i32 i32) (result i32)))
      (type $t (func (param i32 i32) (result i32)))
      (table 1 funcref)
      (elem (i32.const 0) $add)
      (func (export "main") (result i32)
        i32.const 5 i32.const 3 i32.const 0 call_indirect (type $t)))"#,
    );
    assert_eq!(p.cli(&["run", "table.watt"], 0), "8\n");
}

#[test]
fn tail_calls_keep_the_suite_and_report_failed_dispatch_or_fuel() {
    let p = Project::new("tail-calls");
    let source = include_str!("tail-calls.watt.txt");
    p.put("tail.watt", source);
    p.cli(&["check", "tail.watt"], 0);
    p.cli(&["lint", "tail.watt", "--strict"], 0);
    let build = ["build", "tail.watt", "-o", "tail.wasm"];
    p.cli(&build, 0);
    let saved = p.read("tail.wasm");
    assert_eq!(p.cli(&["run", "tail.wasm"], 0), "42\n");
    assert_eq!(
        p.cli(&["test", "tail.watt"], 0),
        "PASS test_direct@deep (1)\nPASS test_indirect@deep (1)\nPASS test_main@ordinary (1)\n"
    );
    for (index, reason) in [
        (1, "indirect call type mismatch"),
        (2, "uninitialized element"),
        (3, "out of bounds table access"),
    ] {
        let text = source.replace("(i32.const 2)", &format!("(i32.const {index})"));
        p.put("tail.watt", &text);
        let error = p.cli(&["run", "tail.watt", "--invoke", "bad"], 2);
        assert!(error.contains(reason), "{error}");
    }

    // Infinite transfers exhaust the existing fuel grant without growing
    // the stack or turning a budget error into a successful test.
    for body in [
        "return_call $again",
        "i32.const 0 return_call_indirect (result i32)",
    ] {
        p.put(
            "spin.wat",
            &format!(
                r#"(module (table 1 funcref) (elem (i32.const 0) func $again)
                  (func $again (export "main") (result i32) {body}))"#
            ),
        );
        let result = std::process::Command::new(env!("CARGO_BIN_EXE_watt"))
            .current_dir(&p.0)
            .args(["run", "spin.wat"])
            .env("WATT_RUN_FUEL", "50000")
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(2));
        assert!(result.stdout.is_empty());
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(
            error.contains("fuel limit 50000, set WATT_RUN_FUEL"),
            "{error}"
        );
    }
    for transfer in [
        "return_call $f",
        "i32.const 0 return_call_indirect (result i64)",
    ] {
        let text = format!("(module (table 1 funcref) (func $f (result i64) unreachable) (func (result i32) {transfer}))");
        p.put("tail.watt", &text);
        let error = p.cli(&build, 2);
        assert!(error.contains("near byte"), "{error}");
        assert_eq!(p.read("tail.wasm"), saved);
        fs::write(p.0.join("bad.wasm"), wat::parse_str(text).unwrap()).unwrap();
        let error = p.cli(&["run", "bad.wasm"], 2);
        assert!(error.contains("invalid WebAssembly"), "{error}");
    }
}

const COMPILER: &str = include_str!("../bootstrap/compiler.watt");

impl Project {
    fn seed(&self) {
        self.put("compiler.watt", COMPILER);
        self.cli(&["build", "compiler.watt", "-o", "c1.wasm"], 0);
    }

    fn guest(&self, compiler: &str, args: &[&str], code: i32) -> String {
        let mut command = vec!["run", "--wasi", "--root", ".", compiler, "--"];
        command.extend_from_slice(args);
        self.cli(&command, code)
    }
}

#[test]
fn bootstrap_fixed_point_and_independent_source_changes() {
    let p = Project::new("bootstrap");
    p.seed();
    p.guest("c1.wasm", &["build", "compiler.watt", "-o", "c2.wasm"], 0);
    p.guest("c2.wasm", &["build", "compiler.watt", "-o", "c3.wasm"], 0);
    assert_eq!(p.read("c2.wasm"), p.read("c3.wasm"));
    p.cli(&["check", "c3.wasm"], 0);
    table64_targets(&p, Some("c3.wasm"));

    // Check that the successor reads its source, including data segments.
    let edited = COMPILER.replacen("usage: ", "edited usage: ", 1);
    assert_ne!(edited, COMPILER, "missing compiler usage message");
    p.put("edited.watt", &edited);
    p.guest("c3.wasm", &["build", "edited.watt", "-o", "edited.wasm"], 0);
    assert_ne!(p.read("edited.wasm"), p.read("c3.wasm"));
    assert!(p.guest("edited.wasm", &[], 2).contains("edited usage: "));
    p.put("hello world.wat", include_str!("../examples/hello.wat"));
    p.guest(
        "c3.wasm",
        &["build", "/home/hello world.wat", "-o", "hello world.wasm"],
        0,
    );
    assert_eq!(p.cli(&["run", "hello world.wasm"], 0), "42\n");
}

#[test]
fn guest_extracts_integer_tests_without_changing_production() {
    let p = Project::new("guest-suite");
    p.seed();
    p.put("square.watt", SQUARE);
    p.put("changed.watt", &SQUARE.replace("expect 25", "expect 26"));
    for name in ["square", "changed"] {
        let input = format!("{name}.watt");
        p.guest(
            "c1.wasm",
            &["build", &input, "-o", &format!("{name}.wasm")],
            0,
        );
        p.guest(
            "c1.wasm",
            &[
                "test",
                "--emit-wasm",
                &input,
                "-o",
                &format!("{name}-suite.wasm"),
            ],
            0,
        );
    }
    assert_eq!(p.read("square.wasm"), p.read("changed.wasm"));
    assert_ne!(p.read("square-suite.wasm"), p.read("changed-suite.wasm"));
    p.cli(&["test", "square-suite.wasm", "--target", "square.wasm"], 0);
    p.cli(
        &["test", "changed-suite.wasm", "--target", "square.wasm"],
        1,
    );
    p.put(
        "wide.watt",
        r#"(module (; (; nested ;) ;)
        (func (export "wide") (param i64) (result i64)
          (test (args -9223372036854775808) (expect -9223372036854775808))
          (test (args 0xffff_ffff_ffff_ffff) (expect -1))
          local.get 0))"#,
    );
    p.guest(
        "c1.wasm",
        &["test", "--emit-wasm", "wide.watt", "-o", "wide.wasm"],
        0,
    );
    assert_eq!(
        p.cli(&["test", "wide.wasm", "--target", "wide.watt"], 0)
            .matches("PASS")
            .count(),
        2
    );
}

#[test]
fn decoded_identifiers_cannot_insert_diagnostic_lines() {
    let p = Project::new("one-line-name");
    p.seed();
    p.put("keep.wasm", "sentinel");
    let name = r#"$"Ä\0a\7f\c2\85PASS bad (1)\e2\80\a8FAIL bad (0)\e2\80\a9Ω""#;
    for (op, kind) in [("call", "function"), ("global.get", "global")] {
        p.put("bad.wat", &format!("(module (func ({op} {name})))"));
        let args = ["build", "bad.wat", "-o", "keep.wasm"];
        let native = p.cli(&args, 2);
        let guest = p.guest("c1.wasm", &args, 2);
        for log in [&native, &guest] {
            assert!(log.contains("Ä") && log.contains("Ω"), "{log}");
            assert!(!log.contains(['\r', '\u{7f}', '\u{85}', '\u{2028}', '\u{2029}']));
            assert!(!log
                .lines()
                .any(|line| line.starts_with("PASS") || line.starts_with("FAIL")));
        }
        let at = "(module (func (".len() + op.len() + 1;
        assert!(
            guest.contains(&format!(
                "unknown {kind} $Ä????PASS bad (1)???FAIL bad (0)???Ω near byte {at}"
            )),
            "{guest}"
        );
        assert_eq!(p.read("keep.wasm"), b"sentinel");
    }

    // The matched identity and nearby printable Unicode stay intact.
    p.put(
        "good.wat",
        &format!(
            r#"(module (func {name} (result i32) i32.const 5)
        (func (export "main") (result i32) (call {name})))"#
        ),
    );
    for guest in [false, true] {
        let build = ["build", "good.wat", "-o", "good.wasm"];
        if guest {
            p.guest("c1.wasm", &build, 0);
        } else {
            p.cli(&build, 0);
        }
        assert_eq!(p.cli(&["run", "good.wasm"], 0), "5\n");
    }
}

#[test]
fn rejected_guest_builds_preserve_existing_output() {
    let p = Project::new("guest-errors");
    p.seed();
    p.put("keep.wasm", "sentinel");
    let build = ["build", "invalid.watt", "-o", "keep.wasm"];
    for (source, reason) in [
        (
            "(module (func (call $missing)))",
            "unknown function $missing near byte 20",
        ),
        (
            "(module (func (test (args) (expect 1))))",
            "test requires an exported function near byte 14",
        ),
    ] {
        p.put("invalid.watt", source);
        let log = p.guest("c1.wasm", &build, 2);
        let expected = format!("invalid.watt: compiler: {reason}");
        assert!(log.lines().any(|line| line == expected), "{log}");
        assert_eq!(p.read("keep.wasm"), b"sentinel");
    }
    for src in [
        "(module (func (result i32) i64.const 1))",
        "(module (func i32.add))",
        "(module (func (result i32) i32.const 4294967296))",
        "(module (func $a) (func $a))",
        "(module (func (export \"f\")) (func (export \"f\")))",
        "(module (memory 1) (data (i32.const 0) \"unterminated))",
        "(module (func (export \"f\") (result i32) (test (args 1) (expect 1)) i32.const 1))",
        "(module (func (result i32) (i32.const 1))",
        "(module (func (result f32) f64.const 1))",
    ] {
        p.put("invalid.watt", src);
        let log = p.guest("c1.wasm", &build, 2);
        assert!(log.contains("unsupported source near byte"), "{src}: {log}");
        assert_eq!(p.read("keep.wasm"), b"sentinel");
    }
}

#[test]
fn commands_require_explicit_directory_authority() {
    let p = Project::new("guest-access");
    p.seed();
    p.put("input.wat", "(module)");
    let log = p.cli(
        &[
            "run",
            "--wasi",
            "c1.wasm",
            "--",
            "build",
            "input.wat",
            "-o",
            "out.wasm",
        ],
        2,
    );
    assert!(log.contains("preopen"), "{log}");
    for name in [
        "../input.wat",
        "/input.wat",
        "/home/../input.wat",
        "missing.wat",
    ] {
        p.guest("c1.wasm", &["build", name, "-o", "out.wasm"], 2);
    }
    assert!(!p.0.join("out.wasm").exists());
    p.guest(
        "c1.wasm",
        &["build", "input.wat", "-o", "/home/input.wat"],
        2,
    );
    assert_eq!(p.read("input.wat"), b"(module)");
    #[cfg(unix)]
    {
        fs::create_dir(p.0.join("workspace")).unwrap();
        std::os::unix::fs::symlink("..", p.0.join("workspace/escape")).unwrap();
        p.cli(
            &[
                "run",
                "--wasi",
                "--root",
                "workspace",
                "c1.wasm",
                "--",
                "build",
                "escape/input.wat",
                "-o",
                "out.wasm",
            ],
            2,
        );
        assert!(!p.0.join("workspace/out.wasm").exists());
    }
}

#[test]
fn wasi_status_streams_and_limits() {
    let p = Project::new("wasi");
    p.put("hello.wat", include_str!("../examples/hello-wasi.wat"));
    p.cli(&["build", "hello.wat", "-o", "hello.wasm"], 0);
    assert_eq!(p.cli(&["run", "--wasi", "hello.wasm"], 0), "Hello world!\n");
    p.cli(&["run", "hello.wasm"], 2);
    p.put("invalid.wasm", "not wasm");
    p.cli(&["run", "--wasi", "invalid.wasm"], 2);
    for (body, code, reason) in [
        (
            r#"(import "wasi_snapshot_preview1" "proc_exit" (func $exit (param i32)))
          (memory (export "memory") 1) (func (export "_start") i32.const 17 call $exit)"#,
            17,
            "",
        ),
        (
            r#"(import "wasi_snapshot_preview1" "random_get" (func (param i32 i32) (result i32)))
          (memory (export "memory") 1) (func (export "_start"))"#,
            2,
            "unsupported command import",
        ),
        (
            r#"(memory (export "memory") 1) (func (export "_start") (loop br 0))"#,
            2,
            "fuel",
        ),
        (
            r#"(memory (export "memory") 1) (func (export "_start") (param i32))"#,
            2,
            "_start",
        ),
    ] {
        p.put("command.wat", &format!("(module {body})"));
        p.cli(&["build", "command.wat", "-o", "command.wasm"], 0);
        let log = p.cli(&["run", "--wasi", "command.wasm"], code);
        assert!(log.contains(reason), "{log}");
    }

    // The local host applies the historical 16 MiB ceiling only on request.
    // Run the same command with no ceiling and just below and at its minimum.
    p.put(
        "command.wat",
        r#"(module (memory (export "memory") 257) (func (export "_start")))"#,
    );
    p.cli(&["build", "command.wat", "-o", "command.wasm"], 0);
    let minimum = 257 * 65536;
    for (bytes, code) in [
        (None, 0),
        (Some(16 << 20), 2),
        (Some(minimum - 1), 2),
        (Some(minimum), 0),
    ] {
        let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_watt"));
        cmd.current_dir(&p.0)
            .args(["run", "--wasi", "command.wasm"])
            .env_remove("WATT_MEMORY_BYTES");
        if let Some(cap) = bytes {
            cmd.env("WATT_MEMORY_BYTES", cap.to_string());
        }
        let result = cmd.output().unwrap();
        let error = String::from_utf8(result.stderr).unwrap();
        assert_eq!(result.status.code(), Some(code), "{bytes:?}: {error}");
        assert!(result.stdout.is_empty());
        if code == 2 {
            assert!(error.contains("memory"), "{error}");
        } else {
            assert!(error.is_empty(), "{error}");
        }
    }
}

#[test]
fn usage_and_file_errors_explain_what_failed() {
    let p = Project::new("usage");
    p.put("ok.wat", "(module)");
    assert!(p.cli(&["--help"], 0).contains("watt disk create"));
    for (args, reason) in [
        (&["check", "--wrong"][..], "unexpected argument"),
        (&["unknown", "ok.wat"], "unknown command"),
        (&["disk", "wrong"], "expected disk create"),
        (&["run", "--invoke"], "missing value"),
        (
            &["build", "ok.wat", "-o", "missing/out.wasm"],
            "output missing",
        ),
        (&["build", "ok.wat", "-o", "."], "write ."),
        (&["run", "missing.wasm"], "read missing"),
        (&["check", "missing.wat"], "source missing"),
        (
            &["check", "ok.wat", "--root", "missing"],
            "workspace missing",
        ),
        (&["disk", "list", "missing"], "open missing"),
    ] {
        let log = p.cli(args, 2);
        assert!(log.contains(reason), "{args:?}: {log}");
    }
}

#[test]
fn unsupported_tokens_and_test_operands_are_diagnosed() {
    let p = Project::new("operands");
    for (source,reason) in [
        (r#"(module (func (export "f") (param f32) (result i32) (test (args nan:0x800000) (expect 0)) i32.const 0))"#, "invalid argument"),
        (")","unexpected closing parenthesis"),
        ("(module ( @unsupported \"x\"))","annotation ID must immediately follow '('"),
        ("(module (func (export \"f\") (param i32) (result f32) (test (args 1) (expect bad)) f32.const 0))","invalid expectation"),
        ("(module (func (export \"f\") (param i32) (result i32) (test (args 0x100000000) (expect 0)) i32.const 0))","invalid argument"),
    ] {
        p.put("bad.watt",source);
        assert!(p.cli(&["check","bad.watt"],2).contains(reason));
    }
}

#[test]
fn preserve_native_memory_import_and_passive_data_count() {
    let p = Project::new("passive");
    p.put(
        "import.wat",
        r#"(module (import "host" "memory" (memory 1)))"#,
    );
    p.cli(&["build", "import.wat", "-o", "import.wasm"], 0);
    assert_eq!(
        p.read("import.wasm"),
        wat::parse_str("(module (import \"host\" \"memory\" (memory 1)))").unwrap()
    );
    p.put(
        "init.wat",
        r#"(module (memory 1) (data "*")
        (func (export "value") (result i32)
          i32.const 0 i32.const 0 i32.const 1 memory.init 0 data.drop 0
          i32.const 0 i32.load8_u))"#,
    );
    assert_eq!(p.cli(&["run", "init.wat", "--invoke", "value"], 0), "42\n");
}

#[test]
fn dense_case_locations_follow_the_original_text_across_checkpoints() {
    let p = Project::new("case-locations");
    let mut previous = None;
    let function = r#"(func (export "id") (param i32) (result i32)"#;
    let helper = "(macro $k (result i32) (i32.const 5)) (func (drop ($k)))";
    let interface = "(interface $Api (func $id (param i32) (result i32)))";
    let inputs = [
        (format!("(module {function}"), "", "local.get 0))"),
        (format!("(module {helper} {function}"), "", "local.get 0))"),
        (
            format!("{interface} (test-suite $Checks (target $Api)"),
            " $id",
            ")",
        ),
    ];
    for (header, target, tail) in inputs {
        // Split a CRLF and a multibyte scalar across consecutive index blocks.
        let mut src = format!("{header};;");
        src.push_str(&" ".repeat(255 - src.len()));
        src.push_str("\r\n(;");
        src.push_str(&" ".repeat(511 - src.len()));
        src.push_str("🌊;) ");
        let mut expected = Vec::new();
        let mut column = src.rsplit_once('\n').unwrap().1.chars().count() + 1;
        for i in 0..48 {
            let case = format!("(test{target} (args {i}) (expect {i}))");
            let start = src.len();
            src.push_str(&case);
            expected.push(serde_json::json!({
                "start": start, "end": src.len(), "line": 2, "column": column
            }));
            src.push(' ');
            column += case.len() + 1;
        }
        src.push_str("\r(; π ;) ");
        let start = src.len();
        src.push_str(&format!("(test{target} (args 48) (expect 48))"));
        expected.push(serde_json::json!({
            "start": start, "end": src.len(), "line": 3, "column": 9
        }));
        src.push_str(tail);
        p.put("cases.watt", &src);
        let emit = [
            "test",
            "cases.watt",
            "--emit-wasm",
            "-o",
            "suite.wasm",
            "--report",
            "cases.json",
        ];
        p.cli(&emit, 0);
        let json = p.read("cases.json");
        let report: serde_json::Value = serde_json::from_slice(&json).unwrap();
        let spans = report["tests"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["span"].clone())
            .collect::<Vec<_>>();
        assert_eq!(spans, expected);
        let bytes = p.read("suite.wasm");
        if let Some(first) = &previous {
            assert_eq!(first, &bytes);
        }
        p.put("cases.watt", &src.replace("(expect 48)", "(expect 1.5)"));
        let error = p.cli(&emit, 2);
        assert!(
            error.contains("3:9") && error.contains("invalid expectation"),
            "{error}"
        );
        assert_eq!(p.read("suite.wasm"), bytes);
        assert_eq!(p.read("cases.json"), json);
        previous = Some(bytes);
    }
}

#[test]
fn comparison_reserves_moved_identities_before_matching_positional_exports() {
    let p = Project::new("compare-order");
    let module = |cases: &str| {
        format!(r#"(module (func (export "id") (param i32) (result i32) {cases} local.get 0))"#)
    };
    p.put(
        "old.watt",
        &module(
            "
        (test (args 10) (expect 10))
        (test (args 20) (expect 20))
        (test (args 30) (expect 30))
        (test $z (args 50) (expect 50))
        (test $a (args 40) (expect 40))
        (test $stable (args 60) (expect 60))",
        ),
    );
    p.put(
        "new.watt",
        &module(
            "
        (test (args 99) (expect 99))
        (test (args 10) (expect 11))
        (test (args 40) (expect 40))
        (test $stable (args 61) (expect 60))",
        ),
    );
    p.cli(
        &[
            "test",
            "old.watt",
            "--emit-wasm",
            "-o",
            "old.wasm",
            "--report",
            "old.json",
        ],
        0,
    );
    let compare = [
        "test",
        "new.watt",
        "--emit-wasm",
        "-o",
        "new.wasm",
        "--report",
        "new.json",
        "--compare",
        "old.json",
    ];
    let changes = |expected: &[&str]| {
        assert_eq!(p.cli(&compare, 0).lines().collect::<Vec<_>>(), expected);
        let report: serde_json::Value = serde_json::from_slice(&p.read("new.json")).unwrap();
        assert_eq!(report["changes"], serde_json::json!(expected));
    };
    changes(&[
        "suite changed",
        "test_id: added",
        "test_id#2: expectation changed from 10 to 11",
        "test_id#3: expectation changed from 30 to 40",
        "test_id#3: arguments changed",
        "test_id@stable: arguments changed",
        "test_id#2: removed",
        "test_id@a: removed",
        "test_id@z: removed",
    ]);

    // Older reports store the export in id. The migrated identity for
    // argument 40 matches even though the old test had a label.
    let mut old: serde_json::Value = serde_json::from_slice(&p.read("old.json")).unwrap();
    let mut legacy = old.clone();
    for case in legacy["tests"].as_array_mut().unwrap() {
        case["id"] = case.as_object_mut().unwrap().remove("export").unwrap();
    }
    p.put("old.json", &legacy.to_string());
    changes(&[
        "suite changed",
        "test_id: added",
        "test_id#2: expectation changed from 10 to 11",
        "test_id@stable: arguments changed",
        "test_id@z: removed",
        "test_id#2: removed",
        "test_id#3: removed",
    ]);
    old["tests"][5]["export"] = old["tests"][1]["export"].clone();
    p.put("old.json", &old.to_string());
    p.put("new.wasm", "previous suite");
    p.put("new.json", "previous report");
    assert!(p
        .cli(&compare, 2)
        .contains("duplicate suite export test_id#2"));
    assert_eq!(p.read("new.wasm"), b"previous suite");
    assert_eq!(p.read("new.json"), b"previous report");
}

#[test]
fn compare_reports_changed_inputs_abi_and_test_membership() {
    let p = Project::new("compare");
    p.put(
        "old.watt",
        SQUARE
            .replace(
                "    local.get",
                "    (test (args 2) (expect 4))\n    local.get",
            )
            .as_str(),
    );
    p.cli(
        &[
            "test",
            "--emit-wasm",
            "old.watt",
            "-o",
            "suite.wasm",
            "--report",
            "old.json",
        ],
        0,
    );
    p.put(
        "new.watt",
        r#"(module
        (func (export "square") (param i64) (result i64)
          (test (args -5) (expect 25)) local.get 0 local.get 0 i64.mul)
        (func (export "added") (result i32)
          (test (args) (expect 1)) i32.const 1))"#,
    );
    let log = p.cli(
        &[
            "test",
            "--emit-wasm",
            "new.watt",
            "-o",
            "suite.wasm",
            "--compare",
            "old.json",
        ],
        0,
    );
    for phrase in [
        "implementation changed",
        "arguments changed",
        "target ABI changed",
        "test_added: added",
        "test_square#2: removed",
    ] {
        assert!(log.contains(phrase), "{log}");
    }
}

// Every group receives the same dependency inputs in a private workspace.
// Keep the positive matrix in one workspace so its outputs are overwritten
// in the original sequence. Rejection groups need none of those outputs.
fn shared_type_workspace(name: &str, cold: bool) -> Project {
    let p = Project::new(name);
    if cold {
        p.seed();
        // The real cold CLI build must match the immutable compiler fixture
        // used by the independent rejection groups.
        assert_eq!(p.read("c1.wasm").as_slice(), semantic_compiler());
    } else {
        p.put("compiler.watt", COMPILER);
        fs::write(p.0.join("c1.wasm"), semantic_compiler()).unwrap();
    }
    p.put(
        "library.watt",
        include_str!("../examples/compat/library.watt"),
    );
    p.put(
        "reexport.watt",
        include_str!("../examples/compat/reexport.watt"),
    );
    p.put(
        "bad-test.watt",
        r#"(module (func (export "f") (result i32) (test (args 2) (expect 1)) i32.const 1))"#,
    );
    p.put(
        "bad-state.watt",
        r#"(module (func (export "f") (result i32) memory.size))"#,
    );
    p.put("pairs.watt", include_str!("../examples/compat/pairs.watt"));
    p
}

#[test]
fn shared_type_imports_positive() {
    let p = shared_type_workspace("compat-positive", true);
    for (name, source, functions, imports) in [
        (
            "linked-pair",
            include_str!("../examples/compat/linked-pair.watt"),
            2,
            0,
        ),
        (
            "type-only",
            include_str!("../examples/compat/type-only.watt"),
            2,
            0,
        ),
        (
            "bindings",
            include_str!("../examples/compat/bindings.watt"),
            2,
            1,
        ),
        (
            "aliases",
            include_str!("../examples/compat/aliases.watt"),
            1,
            0,
        ),
        (
            "report",
            include_str!("../examples/compat/report.watt"),
            2,
            0,
        ),
    ] {
        p.put("entry.watt", source);
        p.cli(&["build", "entry.watt", "-o", "c0.wasm"], 0);
        p.guest("c1.wasm", &["build", "entry.watt", "-o", "guest.wasm"], 0);
        for file in ["c0.wasm", "guest.wasm"] {
            let bytes = p.read(file);
            let mut function_count = 0;
            let mut import_count = 0;
            for section in wasmparser::Parser::new(0).parse_all(&bytes) {
                match section.unwrap() {
                    wasmparser::Payload::FunctionSection(r) => function_count = r.count(),
                    wasmparser::Payload::ImportSection(r) => import_count = r.count(),
                    _ => {}
                }
            }
            assert_eq!(
                (function_count, import_count),
                (functions, imports),
                "{name} {file}"
            );
        }
        p.cli(
            &[
                "test",
                "--emit-wasm",
                "entry.watt",
                "-o",
                "c0-suite.wasm",
                "--report",
                "c0.json",
            ],
            0,
        );
        let args = [
            "test",
            "--emit-wasm",
            "entry.watt",
            "-o",
            "guest-suite.wasm",
            "--report",
            "guest.json",
        ];
        p.guest("c1.wasm", &args, 0);
        let report = p.read("guest.json");
        let guest: serde_json::Value = serde_json::from_slice(&report).unwrap();
        let mut seed: serde_json::Value = serde_json::from_slice(&p.read("c0.json")).unwrap();
        for case in seed["tests"].as_array_mut().unwrap() {
            assert!(case["id"].as_str().unwrap().starts_with("case_"));
            case["id"] = case.as_object_mut().unwrap().remove("export").unwrap();
        }
        assert_eq!(guest["tests"], seed["tests"], "{name}");
        p.guest("c1.wasm", &args, 0);
        assert_eq!(p.read("guest.json"), report);
        if name != "bindings" {
            p.cli(&["test", "guest-suite.wasm", "--target", "c0.wasm"], 0);
            p.cli(&["test", "c0-suite.wasm", "--target", "guest.wasm"], 0);
        }
    }
}

const SHARED_TYPE_INVALID: [&str; 31] = [
    r#"(module (import-source "library.watt" "inc" (type $T (func (param i64) (result i32)))))"#,
    r#"(module (import-source "library.watt" "inc" (type $T (func)) extra))"#,
    r#"(module (import-source "library.watt" "missing" (type $T (func))))"#,
    r#"(module (import-source "entry.watt" "inc" (type $T (func))))"#,
    r#"(module (type $T (func (param i32))) (func (type $T) (param i64)))"#,
    r#"(module (export "x" (func $missing)))"#,
    r#"(module (func $f (export "x")) (export "x" (func $f)))"#,
    "(module (func $f (param i32)) (start $f))",
    "(module (memory 2 1))",
    r#"(module (import-source "bad-test.watt" "f" (func $f (result i32))))"#,
    r#"(module (import "state" "ram" (memory 1)) (import-source "bad-state.watt" "f" (func $f (result i32))))"#,
    r#"(module (import-source "pairs.watt" "pair" (func $pair (param i32) (result i32 i32))))"#,
    r#"(module (func (export "f") (result i32 i32) (test (args) (expect 1)) i32.const 1 i32.const 2))"#,
    "(module (func data.drop 0))",
    "(module (func (result i32) (result i32) i32.const 1))",
    "(module (func (block (block (result i32) i32.const 0 i32.const 1 br_table 0 1) drop)))",
    "(module (export \"x\" (memory 0)))",
    "(module (func (result i32) i32.const 1 i32.trunc_sat_f32_u))",
    "(module (func (result f32) f32.const 1e39))",
    "(module (func (result f32) f32.const nan:0x800000))",
    "(module (func (result f64) f64.const 1.2e+))",
    "(module (func (result f64) f64.const 1_.0))",
    "(module (func (result f64) f64.const 0x1p1024))",
    "(module (table 2 1 funcref))",
    "(module (func (result i32) (if (result i32) (i32.const 0) (then (i32.const 0)))))",
    "(module (func (result i32) (block (result i32) br 0)))",
    "(module (memory 1) (func (result i32) i32.const 0 i32.load align=8))",
    "(module (memory 1) (func (result i32) i32.const 0 i32.load align=3))",
    "(module (func (memory.fill (i32.const 0) (i32.const 0) (i32.const 0))))",
    "(module (func (result i32) i32.const 1 i64.const 2 i32.const 0 select))",
    "(module (global $n i32 (i32.const 1)) (func i32.const 2 global.set $n))",
];

fn reject_shared_type_modules(name: &str, invalid: &[&str]) {
    let p = shared_type_workspace(name, false);
    p.put("keep.wasm", "original");
    for &source in invalid {
        p.put("entry.watt", source);
        let args = ["build", "entry.watt", "-o", "keep.wasm"];
        p.cli(&args, 2);
        assert_eq!(p.read("keep.wasm"), b"original", "native: {source}");
        p.guest("c1.wasm", &args, 2);
        assert_eq!(p.read("keep.wasm"), b"original", "guest: {source}");
    }
}

#[test]
fn shared_type_imports_invalid_01_to_06() {
    reject_shared_type_modules("compat-invalid-01-06", &SHARED_TYPE_INVALID[..6]);
}

#[test]
fn shared_type_imports_invalid_07_to_12() {
    reject_shared_type_modules("compat-invalid-07-12", &SHARED_TYPE_INVALID[6..12]);
}

#[test]
fn shared_type_imports_invalid_13_to_18() {
    reject_shared_type_modules("compat-invalid-13-18", &SHARED_TYPE_INVALID[12..18]);
}

#[test]
fn shared_type_imports_invalid_19_to_24() {
    reject_shared_type_modules("compat-invalid-19-24", &SHARED_TYPE_INVALID[18..24]);
}

#[test]
fn shared_type_imports_invalid_25_to_31() {
    reject_shared_type_modules("compat-invalid-25-31", &SHARED_TYPE_INVALID[24..]);
}

#[test]
fn guest_reports_protect_inputs_and_track_expectation_changes() {
    let p = Project::new("guest-reports");
    p.seed();
    p.put("square.watt", SQUARE);
    p.put("suite.wasm", "unchanged");
    for path in ["suite.wasm", "/home/square.watt"] {
        p.guest(
            "c1.wasm",
            &[
                "test",
                "--emit-wasm",
                "square.watt",
                "-o",
                "suite.wasm",
                "--report",
                path,
            ],
            2,
        );
    }
    assert_eq!(p.read("square.watt"), SQUARE.as_bytes());
    assert_eq!(p.read("suite.wasm"), b"unchanged");
    let args = [
        "test",
        "--emit-wasm",
        "square.watt",
        "-o",
        "suite.wasm",
        "--report",
        "report.json",
    ];
    p.guest("c1.wasm", &args, 0);
    let initial: serde_json::Value = serde_json::from_slice(&p.read("report.json")).unwrap();
    p.put("square.watt", &SQUARE.replace("expect 25", "expect 26"));
    p.guest("c1.wasm", &args, 0);
    let changed: serde_json::Value = serde_json::from_slice(&p.read("report.json")).unwrap();
    assert_eq!(
        initial["implementation_sha256"],
        changed["implementation_sha256"]
    );
    assert_ne!(initial["suite_sha256"], changed["suite_sha256"]);
    assert_eq!(changed["tests"][0]["expect"], 26);
}

#[test]
fn shared_core_profile_accepts_wat_and_rejects_invalid_input() {
    let p = Project::new("core-profile");
    p.seed();
    for (name, source, expected) in [
        (
            "multivalue",
            include_str!("../examples/compat/multivalue.wat"),
            Some("42\n"),
        ),
        (
            "native",
            include_str!("../examples/compat/native.wat"),
            None,
        ),
        (
            "segments",
            include_str!("../examples/compat/segments.wat"),
            Some("42\n"),
        ),
        (
            "extended constants",
            include_str!("extended-const-closed.wat.txt"),
            Some("42\n"),
        ),
        (
            "imported constants",
            include_str!("extended-const.wat.txt"),
            None,
        ),
        (
            "text",
            include_str!("../examples/compat/text.wat"),
            Some("164\n"),
        ),
    ] {
        p.put("input.wat", source);
        p.cli(&["build", "input.wat", "-o", "seed.wasm"], 0);
        p.guest("c1.wasm", &["build", "input.wat", "-o", "guest.wasm"], 0);
        for binary in ["seed.wasm", "guest.wasm"] {
            if let Some(result) = expected {
                assert_eq!(p.cli(&["run", binary], 0), result, "{name}");
            } else {
                let bytes = p.read(binary);
                wasmparser::Validator::new().validate_all(&bytes).unwrap();
            }
        }
    }
    p.put("keep.wasm", "original");
    for invalid in include_str!("compat-invalid.txt")
        .lines()
        .chain(include_str!("extended-const-invalid.txt").lines())
    {
        p.put("input.wat", invalid);
        p.cli(&["build", "input.wat", "-o", "keep.wasm"], 2);
        assert_eq!(p.read("keep.wasm"), b"original", "{invalid}");
    }
}

// WATT-065 staged C0 proof. C1/C3, execution and profiling remain gated.
#[test]
fn memory64_c0_build_retains_wide_declarations_and_rejects_runtime_execution() {
    use wasmparser::{Operator, Parser, Payload, Validator, WasmFeatures};
    let p = Project::new("memory64-c0-build");
    p.put(
        "value.watt",
        r#"(module (func (export "value") (result i32) i32.const 42))"#,
    );
    let profile = WasmFeatures::WASM2 | WasmFeatures::MULTI_MEMORY | WasmFeatures::MEMORY64;
    for (name, source, widths) in [
        (
            "access",
            include_str!("memory64/access.wat.txt"),
            &[true][..],
        ),
        (
            "mixed",
            include_str!("memory64/mixed.wat.txt"),
            &[false, true][..],
        ),
        (
            "imported",
            r#"(module (import "env" "mem" (memory i64 1 2)) (func (export "size") (result i64) memory.size))"#,
            &[true][..],
        ),
        (
            "linked",
            r#"(module (import-source "value.watt" "value" (func $value (result i32)))
                (memory i64 1) (func (export "main") (result i32) call $value))"#,
            &[true][..],
        ),
        (
            "ceiling",
            "(module (memory i64 0 281474976710656))",
            &[true][..],
        ),
    ] {
        p.put("input.wat", source);
        p.cli(&["build", "input.wat", "-o", "out.wasm"], 0);
        p.cli(&["check", "out.wasm"], 0);
        let bytes = p.read("out.wasm");
        Validator::new_with_features(profile)
            .validate_all(&bytes)
            .unwrap();
        let mut actual = Vec::new();
        let mut far = false;
        for item in Parser::new(0).parse_all(&bytes) {
            match item.unwrap() {
                Payload::ImportSection(imports) => {
                    if name == "linked" {
                        assert_eq!(imports.count(), 0, "source import must be resolved");
                    }
                    for item in imports {
                        if let wasmparser::TypeRef::Memory(memory) = item.unwrap().ty {
                            actual.push(memory.memory64);
                        }
                    }
                }
                Payload::MemorySection(memories) => {
                    actual.extend(memories.into_iter().map(|m| m.unwrap().memory64));
                }
                Payload::CodeSectionEntry(body) => {
                    for op in body.get_operators_reader().unwrap() {
                        if let Operator::I32Store8 { memarg } = op.unwrap() {
                            far |= memarg.offset == 4294967296;
                        }
                    }
                }
                _ => {}
            }
        }
        assert_eq!(actual.as_slice(), widths, "{name}");
        assert_eq!(far, name == "access");
        if name == "linked" {
            // A valid wide table still belongs only in the entry module.
            p.put(
                "value.watt",
                r#"(module (table i64 1 funcref)
                (func (export "value") (result i32) i32.const 42))"#,
            );
            let error = p.cli(&["build", "input.wat", "-o", "out.wasm"], 2);
            assert!(
                error.contains("source libraries support functions only"),
                "{error}"
            );
            assert_eq!(p.read("out.wasm"), bytes);
        }
        if name != "ceiling" {
            let error = p.cli(&["run", "out.wasm"], 2);
            assert!(error.contains("memory64 is not supported"), "{error}");
        }
    }
}

#[test]
fn memory64_c0_rejects_width_mismatches_and_builds_wide_tables() {
    let p = Project::new("memory64-c0-rejections");
    p.put("keep.wasm", "original");
    let invalid = include_str!("memory64/invalid.txt");
    let mut cases = 0;
    for source in invalid
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with(";;"))
    {
        cases += 1;
        p.put("input.wat", source);
        p.cli(&["build", "input.wat", "-o", "keep.wasm"], 2);
        assert_eq!(p.read("keep.wasm"), b"original", "{source}");
    }
    assert_eq!(cases, 13);
    for source in [
        "(module (table i64 1 funcref))",
        "(module (import \"env\" \"t\" (table i64 1 funcref)))",
        "(module (memory i64 1) (table i64 1 funcref))",
    ] {
        p.put("input.wat", source);
        p.cli(&["build", "input.wat", "-o", "wide.wasm"], 0);
        p.cli(&["check", "wide.wasm"], 0);
        let error = p.cli(&["run", "wide.wasm"], 2);
        assert!(
            error.contains("table64 is not supported"),
            "{source}: {error}"
        );
    }
}

// WATT-065 staged guest build proof; executing a generated wide module is
// deliberately outside the unchanged ordinary host feature profile.
#[test]
fn memory64_c1_build_preserves_selected_widths_and_unsigned_offsets() {
    use wasmparser::{Operator, Parser, Payload, Validator, WasmFeatures};
    let p = semantic_workspace("memory64-c1-build");
    let profile = WasmFeatures::WASM2 | WasmFeatures::MULTI_MEMORY | WasmFeatures::MEMORY64;
    for (name, source, expected_offset) in [
        ("previously-gated", "(module (memory i64 1))", None),
        (
            "access",
            include_str!("memory64/access.wat.txt"),
            Some(4294967296u64),
        ),
        ("mixed", include_str!("memory64/mixed.wat.txt"), None),
        (
            "imported",
            r#"(module (import "env" "mem" (memory $wide i64 1 2)) (memory 1) (func (result i64 i32) memory.size $wide memory.size 1))"#,
            None,
        ),
        ("ceiling", "(module (memory i64 0 281474976710656))", None),
        (
            "simd",
            "(module (memory 1) (memory $wide i64 1) (func (result v128) (v128.load $wide offset=18446744073709551615 (i64.const 0))))",
            Some(u64::MAX),
        ),
    ] {
        p.put("input.wat", source);
        p.guest("c1.wasm", &["build", "input.wat", "-o", "wide.wasm"], 0);
        let bytes = p.read("wide.wasm");
        Validator::new_with_features(profile)
            .validate_all(&bytes)
            .unwrap();
        if let Some(expected) = expected_offset {
            let mut offsets = Vec::new();
            for item in Parser::new(0).parse_all(&bytes) {
                if let Payload::CodeSectionEntry(body) = item.unwrap() {
                    for op in body.get_operators_reader().unwrap() {
                        match op.unwrap() {
                            Operator::I32Store8 { memarg } | Operator::V128Load { memarg } => {
                                offsets.push(memarg.offset)
                            }
                            _ => {}
                        }
                    }
                }
            }
            assert!(offsets.contains(&expected), "{name}: {offsets:?}");
        }
        if name != "ceiling" {
            let error = p.cli(&["run", "wide.wasm"], 2);
            assert!(
                error.contains("memory64 is not supported"),
                "{name}: {error}"
            );
        }
    }
}

#[test]
fn memory64_c1_rejects_width_mismatches_and_limits() {
    let p = semantic_workspace("memory64-c1-invalid");
    p.put("keep.wasm", "original");
    let inputs = include_str!("memory64/invalid.txt");
    let mut count = 0;
    for source in inputs
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with(";;"))
    {
        count += 1;
        p.put("input.wat", source);
        p.guest("c1.wasm", &["build", "input.wat", "-o", "keep.wasm"], 2);
        assert_eq!(p.read("keep.wasm"), b"original", "{source}");
    }
    assert_eq!(count, 13);
    for source in [
        "(module (memory i64 1) (func (result v128) (v128.load (i32.const 0))))",
        "(module (memory i64 1) (func (result i32) (i32.load offset=18446744073709551616 (i64.const 0))))",
    ] {
        p.put("input.wat", source);
        p.guest("c1.wasm", &["build", "input.wat", "-o", "keep.wasm"], 2);
        assert_eq!(p.read("keep.wasm"), b"original", "{source}");
    }
}

/// Use the same source through the seed, its guest and the fixed point.
/// The target is validated as data. No table import or start function runs.
fn table64_targets(p: &Project, guest: Option<&str>) {
    use wasmparser::{Parser, Payload, TypeRef, Validator, WasmFeatures};

    let compile = |source: &str, code| {
        p.put("index.watt", source);
        let args = ["build", "index.watt", "-o", "table.wasm"];
        match guest {
            Some(compiler) => p.guest(compiler, &args, code),
            None => p.cli(&args, code),
        }
    };
    let profile = WasmFeatures::WASM2
        | WasmFeatures::MEMORY64
        | WasmFeatures::TAIL_CALL
        | WasmFeatures::FUNCTION_REFERENCES;
    p.put(
        "leaf.watt",
        r#"(module (func (export "answer") (result i32) i32.const 42))"#,
    );
    let mixed = include_str!("memory64/table64-mixed.wat.txt");
    let linked = include_str!("memory64/table64-linked.watt.txt");
    for (source, expected) in [
        // Core memory64/table64.wast:1,10. See tests/memory64/README.md for the pin.
        ("(module (table i64 0 funcref))", &[(true, 0, None)][..]),
        (
            "(module (table i64 0 0xffff_ffff_ffff_ffff funcref))",
            &[(true, 0, Some(u64::MAX))][..],
        ),
        (
            mixed,
            &[
                (true, 1, None),
                (false, 1, Some(4)),
                (true, 2, Some(4)),
                (true, 1, Some(1)),
            ][..],
        ),
        (
            include_str!("memory64/table64-overflow.wat.txt"),
            &[(true, 0, Some(4294967296))][..],
        ),
        (linked, &[(true, 1, None)][..]),
    ] {
        compile(source, 0);
        let bytes = p.read("table.wasm");
        Validator::new_with_features(profile)
            .validate_all(&bytes)
            .unwrap();
        let mut imports = Vec::new();
        let mut exports = Vec::new();
        let mut tables = Vec::new();
        let descriptor = |t: wasmparser::TableType| (t.table64, t.initial, t.maximum);
        for item in Parser::new(0).parse_all(&bytes) {
            match item.unwrap() {
                Payload::ImportSection(section) => {
                    for import in section {
                        let import = import.unwrap();
                        imports.push((import.module, import.name));
                        let TypeRef::Table(t) = import.ty else {
                            panic!("unexpected unresolved import {import:?}");
                        };
                        tables.push(descriptor(t));
                    }
                }
                Payload::TableSection(section) => {
                    tables.extend(section.into_iter().map(|t| descriptor(t.unwrap().ty)));
                }
                Payload::ExportSection(section) => {
                    for export in section {
                        let export = export.unwrap();
                        if export.kind == wasmparser::ExternalKind::Table {
                            exports.push((export.name, export.index));
                        }
                    }
                }
                _ => {}
            }
        }
        assert_eq!(tables, expected, "{guest:?} {source}");
        if source == mixed {
            assert_eq!(imports, [("state", "wide"), ("state", "plain")]);
            exports.sort_unstable();
            assert_eq!(exports, [("external", 0), ("wide", 2)]);
        } else {
            assert!(imports.is_empty());
            if source == linked {
                assert_eq!(exports, [("calls", 0)]);
            } else {
                assert!(exports.is_empty());
            }
        }
    }
    p.cli(&["check", "table.wasm"], 0);
    let error = p.cli(&["run", "table.wasm"], 2);
    assert!(error.contains("table64 is not supported"), "{error}");
    let kept = p.read("table.wasm");
    let wrong_index = linked.replace("(alias $Index i64)", "(alias $Index i32)");
    for source in [
        "(module (table i64 1 0 funcref))",
        "(module (import \"env\" \"t\" (table i64 1 funcref)) (func i32.const 0 table.get 0 drop))",
        &wrong_index,
    ] {
        compile(source, 2);
        assert_eq!(p.read("table.wasm"), kept, "{guest:?} {source}");
    }
}

#[test]
fn table64_build_preserves_wide_limits_and_checks_selected_indices() {
    let p = semantic_workspace("table64-build");
    table64_targets(&p, None);
    table64_targets(&p, Some("c1.wasm"));
}

// Keep the compiler fixture private to this process, like the immutable
// environment bootstrap fixtures. All examples still use fresh CLI processes
// and fresh mutable files; a different test binary/process builds its own C1.
fn semantic_compiler() -> &'static [u8] {
    static C1: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    C1.get_or_init(|| {
        let p = Project::new("semantic-compiler-fixture");
        p.put("compiler.watt", COMPILER);
        p.cli(
            &["build", "compiler.watt", "-o", "c1.wasm", "--no-cache"],
            0,
        );
        p.read("c1.wasm")
    })
}

fn semantic_workspace(name: &str) -> Project {
    let p = Project::new(name);
    p.put("compiler.watt", COMPILER);
    fs::write(p.0.join("c1.wasm"), semantic_compiler()).unwrap();
    p.put(
        "interfaces.watt",
        include_str!("../examples/types/interfaces.watt"),
    );
    p
}

#[test]
fn semantic_types_are_checked_before_erasure_cold_compiler() {
    let cold = Project::new("semantic-compiler-cold");
    cold.put("compiler.watt", COMPILER);
    cold.cli(
        &["build", "compiler.watt", "-o", "c1.wasm", "--no-cache"],
        0,
    );
    let first = semantic_workspace("semantic-compiler-first");
    assert_eq!(cold.read("compiler.watt"), first.read("compiler.watt"));
    assert_eq!(cold.read("c1.wasm"), first.read("c1.wasm"));
    // Reusing code bytes must not couple mutable workspaces or later tests.
    first.put("c1.wasm", "changed workspace only");
    let second = semantic_workspace("semantic-compiler-second");
    assert_eq!(cold.read("c1.wasm"), second.read("c1.wasm"));
    assert_ne!(first.read("c1.wasm"), second.read("c1.wasm"));
}

fn check_semantic_example(name: &str, source: &str) {
    let p = semantic_workspace(&format!("semantic-{name}"));
    p.put("example.watt", source);
    p.cli(&["build", "example.watt", "-o", "seed.wasm"], 0);
    p.guest("c1.wasm", &["build", "example.watt", "-o", "guest.wasm"], 0);
    assert_eq!(p.read("seed.wasm"), p.read("guest.wasm"), "{name}");
    p.cli(
        &["test", "--emit-wasm", "example.watt", "-o", "tests.wasm"],
        0,
    );
    p.cli(&["test", "tests.wasm", "--target", "guest.wasm"], 0);
    let covered = p.cli(
        &[
            "test",
            "example.watt",
            "--coverage",
            "--report",
            "lines.json",
        ],
        0,
    );
    assert!(covered.contains("lines, missing []"), "{name}: {covered}");
    if name == "generics" {
        assert!(covered.contains("coverage 8/8"), "{covered}");
    }
}

#[test]
fn semantic_types_are_checked_before_erasure_identity() {
    check_semantic_example("identity", include_str!("../examples/types/identity.watt"));
}

#[test]
fn semantic_types_are_checked_before_erasure_branches() {
    check_semantic_example("branches", include_str!("../examples/types/branches.watt"));
}

#[test]
fn semantic_types_are_checked_before_erasure_records() {
    check_semantic_example("records", include_str!("../examples/types/records.watt"));
}

#[test]
fn semantic_types_are_checked_before_erasure_generics() {
    check_semantic_example("generics", include_str!("../examples/types/generics.watt"));
}

#[test]
fn semantic_types_are_checked_before_erasure_immutable() {
    check_semantic_example(
        "immutable",
        include_str!("../examples/types/immutable.watt"),
    );
}

#[test]
fn semantic_types_are_checked_before_erasure_link() {
    check_semantic_example("link", include_str!("../examples/types/link.watt"));
}

#[test]
fn semantic_types_are_checked_before_erasure_artifact_name() {
    let p = semantic_workspace("semantic-artifact-name");
    // A module may have the same name as a private build artifact.
    p.put(
        "compiler.wasm",
        include_str!("../examples/types/points.watt"),
    );
    p.cli(&["build", "compiler.wasm", "-o", "out.wasm"], 0);
}

fn check_semantic_invalid_range(first: usize, last: usize) {
    let p = Project::new(&format!("semantic-invalid-{first}-{last}"));
    let cases: Vec<_> = include_str!("types-invalid.txt").lines().collect();
    // Fail rather than silently omit a new fixture line when the inventory
    // changes. The six named disjoint ranges cover all 43 original cases.
    assert_eq!(cases.len(), 43, "update the named invalid test ranges");
    p.put("out.wasm", "original");
    for line in &cases[first - 1..last] {
        let (diagnostic, source) = line.split_once(' ').unwrap();
        p.put("invalid.watt", source);
        let log = p.cli(&["build", "invalid.watt", "-o", "out.wasm"], 2);
        assert!(log.contains(diagnostic), "{line}: {log}");
        assert_eq!(p.read("out.wasm"), b"original");
    }
}

#[test]
fn semantic_types_are_checked_before_erasure_invalid_01_to_08() {
    check_semantic_invalid_range(1, 8);
}

#[test]
fn semantic_types_are_checked_before_erasure_invalid_09_to_16() {
    check_semantic_invalid_range(9, 16);
}

#[test]
fn semantic_types_are_checked_before_erasure_invalid_17_to_24() {
    check_semantic_invalid_range(17, 24);
}

#[test]
fn semantic_types_are_checked_before_erasure_invalid_25_to_32() {
    check_semantic_invalid_range(25, 32);
}

#[test]
fn semantic_types_are_checked_before_erasure_invalid_33_to_40() {
    check_semantic_invalid_range(33, 40);
}

#[test]
fn semantic_types_are_checked_before_erasure_invalid_41_to_43() {
    check_semantic_invalid_range(41, 43);
}

#[test]
fn typed_dependencies_share_the_workspace_boundary() {
    let p = Project::new("types-import");
    p.put(
        "lib.watt",
        r#"(module (distinct $Id i32)
            (func (export "accept") (param $Id))
            (func (export "answer") (result i32) i32.const 42))"#,
    );
    // Both paths resolve to the same module. The isolated type-only
    // dependency must not leave the distinct type in the runtime namespace.
    p.put(
        "src/main.watt",
        r#"(module
        (import-source "../lib.watt" "answer" (type $T (func (result i32))))
        (import-source "../lib.watt" "answer" (func $answer (type $T)))
        (func (export "main") (result i32) call $answer))"#,
    );
    assert_eq!(p.cli(&["run", "src/main.watt"], 0), "42\n");
    // Both the entry and the imported module need slash-separated guest
    // names even when the host constructed them with a drive prefix.
    p.put(
        "pkg/lib.watt",
        &String::from_utf8(p.read("lib.watt")).unwrap(),
    );
    let nested = String::from_utf8(p.read("src/main.watt"))
        .unwrap()
        .replace("../lib.watt", "../pkg/lib.watt");
    p.put("src/nested.watt", &nested);
    assert_eq!(p.cli(&["run", "src/nested.watt"], 0), "42\n");
    for path in [
        "../lib.watt",
        "/lib.watt",
        "missing.watt",
        "C:lib.watt",
        "C:/lib.watt",
        r"pkg\\lib.watt",
        r"\\lib.watt",
    ] {
        p.put(
            "bad.watt",
            &format!(
                r#"(module (alias $I i32)
            (import-source "{path}" "answer" (func $answer (result $I))))"#
            ),
        );
        p.cli(&["check", "bad.watt"], 2);
    }
    p.put(
        "bad.watt",
        r#"(module (distinct $Id i32)
        (import-source "lib.watt" "accept" (func $accept (param $Id))))"#,
    );
    p.cli(&["check", "bad.watt"], 2);
}

#[test]
fn nominal_identity_erases_to_a_plain_integer() {
    let p = Project::new("types-abi");
    p.put(
        "typed.watt",
        r#"(module (distinct $Id i32)
        (func (export "id") (param $Id) (result $Id) local.get 0))"#,
    );
    p.put(
        "plain.wat",
        r#"(module (func (export "id") (param i32) (result i32) local.get 0))"#,
    );
    p.seed();
    p.cli(&["build", "typed.watt", "-o", "typed.wasm"], 0);
    p.guest("c1.wasm", &["build", "plain.wat", "-o", "plain.wasm"], 0);
    assert_eq!(p.read("typed.wasm"), p.read("plain.wasm"));

    p.put(
        "specialized.watt",
        r#"(module
        (generic $id (param $T scalar)
          (func $id (param $T) (result $T)
            (test (args 1) (expect 1))
            (test (args 2) (expect 2))
            local.get 0))
        (specialize $a $id i32)
        (specialize $b $id i64)
        (export "left" (func $a))
        (export "right" (func $b)))"#,
    );
    p.cli(
        &[
            "test",
            "--emit-wasm",
            "specialized.watt",
            "-o",
            "suite.wasm",
            "--report",
            "tests.json",
        ],
        0,
    );
    let report: serde_json::Value = serde_json::from_slice(&p.read("tests.json")).unwrap();
    let cases = report["tests"].as_array().unwrap();
    assert_eq!(cases.len(), 4);
    assert_eq!(cases[0]["span"], cases[2]["span"]);
    assert_eq!(cases[1]["span"], cases[3]["span"]);
    assert_eq!(cases[0]["result"], "i32");
    assert_eq!(cases[2]["result"], "i64");
}

#[test]
fn specialized_names_do_not_capture_labels_fields_or_case_names() {
    let p = Project::new("specialization-namespaces");
    let source = r#"(module
      (generic $pair (param $T scalar)
        (record $pair (field $pair $T) (field $other i32)))
      (specialize $Row $pair i32)
      (generic $x (param $T scalar)
        (func $x (param $n i32) (result i32)
          (test $x (args 1) (expect 7))
          (if (local.get $n) (then i32.const 0 call $x return))
          (block $x
            (block $y (br $"\78"))
            (return (i32.const 5)))
          (i32.add (i32.const 7) (offsetof $Row $pair))))
      (specialize $y $x i32)
      (specialize $again $x i32)
      (export "visit" (func $y))
      (export "visit2" (func $again)))"#;
    p.put("visit.watt", source);
    let log = p.cli(&["test", "visit.watt", "--report", "cases.json"], 0);
    assert_eq!(log, "PASS test_visit@x (1)\n");
    let report: serde_json::Value = serde_json::from_slice(&p.read("cases.json")).unwrap();
    assert_eq!(report["tests"][0]["id"], "test_visit@x");

    // The specialization name must not create another field in the record.
    p.put(
        "visit.watt",
        &source.replace("offsetof $Row $pair", "offsetof $Row $Row"),
    );
    let saved = p.read("cases.json");
    let error = p.cli(&["test", "visit.watt", "--report", "cases.json"], 2);
    assert!(error.contains("UNKNOWN_FIELD"), "{error}");
    assert_eq!(p.read("cases.json"), saved);
}

#[test]
fn type_alias_order_cannot_choose_a_specialized_field() {
    let p = Project::new("specialization-field-type");
    let body = r#"(module
      (alias $A i32) (alias $B i32)
      (record $R (field $T i32) (field $A i32) (field $B i32))
      (generic $off (param $T scalar)
        (func $off (param i32 $T) (result $T)
          (test $T (args 0 0) (expect 0))
          (block $T (block $A (br $T)) (return (i32.const 5)))
          offsetof $R $"\54"))
      (specialize $a $off $A)
      (specialize $b $off $B)
      (export "a" (func $a))
      (export "b" (func $b))
      (func (export "main") (result i32)
        (i32.or (call $a (i32.const 1) (i32.const 2))
                (call $b (i32.const 3) (i32.const 4)))))"#;
    for (first, second) in [("$A", "$B"), ("$B", "$A"), ("i32", "$A")] {
        let text = body
            .replace("$off $A)", &format!("$off {first})"))
            .replace("$b $off $B)", &format!("$b $off {second})"));
        p.put("app.watt", &text);
        assert_eq!(p.cli(&["test", "app.watt"], 0), "PASS test_a@T (1)\n");
        assert_eq!(p.cli(&["run", "app.watt"], 0), "0\n");
    }
    // An alias spelling cannot supply a missing field by accident.
    p.put("app.watt", &body.replace("(field $T i32)", ""));
    let error = p.cli(&["check", "app.watt"], 2);
    assert!(error.contains("UNKNOWN_FIELD"), "{error}");
}

#[test]
fn specialized_tests_survive_equivalent_template_spellings() {
    let p = Project::new("specialized-tests-by-name");
    p.put(
        "checks.watt",
        r#"(interface $Api (func $id32 (param i32) (result i32)))
        (test-suite $Checks (target $Api)
          (test $id32 $external (args 4) (expect 4)))"#,
    );
    let source = r#"(module
      (generic $id (param $T scalar)
        (func $id (param $x $T) (result $T)
          (test $local (args 6) (expect 9))
          local.get $x))
      (specialize $id32 $id i32)
      (export "id32" (func $id32)))"#;
    let run = [
        "test",
        "main.watt",
        "--suite",
        "checks.watt",
        "--report",
        "cases.json",
    ];
    let mut previous = None;
    for text in [
        source.to_owned(),
        source.replace("$id32 $id ", r#"$id32 $"i\64" "#),
        source.replace("generic $id ", r#"generic $"id" "#),
    ] {
        p.put("main.watt", &text);
        let output = p.cli(&run, 1);
        assert!(output.contains("FAIL test_id32@local"), "{output}");
        assert!(output.contains("PASS test_id32@external"), "{output}");
        let report: serde_json::Value = serde_json::from_slice(&p.read("cases.json")).unwrap();
        assert_eq!(report["tests"].as_array().unwrap().len(), 2);
        let hashes = (
            report["suite_sha256"].clone(),
            report["implementation_sha256"].clone(),
        );
        if let Some(first) = &previous {
            assert_eq!(&hashes, first);
        } else {
            previous = Some(hashes);
        }
    }
    p.put(
        "main.watt",
        &source
            .replace("$id32 $id ", r#"$id32 $"i\64" "#)
            .replace("expect 9", "expect 6"),
    );
    assert_eq!(p.cli(&run, 0).matches("PASS test_id32@").count(), 2);
}

#[test]
fn typed_production_build_still_checks_case_identity() {
    let p = Project::new("typed-case-identity");
    let case = "(test (args 7) (expect 7))";
    let source = |cases: &str| {
        format!(
            r#"(module (distinct $T i32) (func (export "id") (param i32) (result i32) {cases} local.get 0))"#
        )
    };
    let build = &["build", "id.watt", "-o", "id.wasm"];
    p.put("id.watt", &source(case));
    p.cli(build, 0);
    let bytes = p.read("id.wasm");
    p.put("id.watt", &source(&case.repeat(2)));
    let error = p.cli(build, 2);
    assert!(
        error.contains("duplicate case at byte") && error.contains("previous case at byte"),
        "{error}"
    );
    assert_eq!(p.read("id.wasm"), bytes);
}

#[test]
fn typed_build_propagates_resource_limits_without_truncating_output() {
    let p = Project::new("types-limits");
    // The full namespace fits after the lookup optimization. Exercise a
    // real fuel failure explicitly instead of depending on a slow compiler.
    let mut source = String::from("(module (alias $I i32)");
    for i in 0..4096 {
        source.push_str(&format!("(func $function{i:04})"));
    }
    source.push(')');
    p.put("large.watt", &source);
    p.put("keep.wasm", "original");
    let build = |fuel: &str| {
        std::process::Command::new(env!("CARGO_BIN_EXE_watt"))
            .current_dir(&p.0)
            .args(["build", "large.watt", "-o", "keep.wasm"])
            .env("WATT_COMPILER_FUEL", fuel)
            .output()
            .unwrap()
    };
    let failed = build("1000000");
    let log = String::from_utf8_lossy(&failed.stderr);
    assert_eq!(failed.status.code(), Some(2), "{log}");
    assert!(log.contains("fuel"), "{log}");
    assert_eq!(p.read("keep.wasm"), b"original");
    let accepted = build("500000000");
    assert!(
        accepted.status.success(),
        "{}",
        String::from_utf8_lossy(&accepted.stderr)
    );
    assert!(p.read("keep.wasm").starts_with(b"\0asm"));
}

#[test]
fn typed_project_leaves_room_for_the_compiler_or_fails_before_linking() {
    // The entry and its dependencies fill the RAM disk's 1,024 slots.
    // The CLI must report the quota error without overwriting any input.
    let p = Project::new("types-full");
    let mut entry = String::from("(module (alias $I i32)");
    for i in 0..1023 {
        p.put(&format!("{i}.watt"), r#"(module (func (export "f")))"#);
        entry.push_str(&format!(r#"(import-source "{i}.watt" "f" (func $f{i}))"#));
    }
    entry.push(')');
    p.put("main.watt", &entry);
    let log = p.cli(&["build", "main.watt", "-o", "out.wasm"], 2);
    assert!(log.contains("disk entry limit"), "{log}");
    assert!(!p.0.join("out.wasm").exists());
    assert_eq!(p.read("main.watt"), entry.as_bytes());
}

#[cfg(unix)]
#[test]
fn invalid_os_arguments_are_usage_errors() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt, process::Command};
    for prefix in [vec![], vec!["check"]] {
        let out = Command::new(env!("CARGO_BIN_EXE_watt"))
            .args(&prefix)
            .arg(OsStr::from_bytes(&[0xff]))
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2));
        let error = String::from_utf8(out.stderr).unwrap();
        assert!(error.contains("UTF-8 command arguments"), "{error}");
        assert_eq!(error.contains("watt check --help"), !prefix.is_empty());
    }
}

#[test]
fn validate_library_case_identities_without_exporting_its_tests() {
    let p = Project::new("library-case-identity");
    p.put(
        "app.watt",
        r#"(module
  (import-source "leaf.watt" "echo" (func $echo (param i32) (result i32)))
  (func (export "main") (result i32)
    (test $entry (args) (expect 41))
    (call $echo (i32.const 41))))"#,
    );
    let library = |first: &str, second: &str| {
        p.put(
            "leaf.watt",
            &format!(
                r#"(module
  (func (export "echo") (param i32) (result i32)
    (test {first} (expect -1))
    (test {second} (expect -1))
    local.get 0))"#
            ),
        );
    };
    let emit = [
        "test",
        "app.watt",
        "--emit-wasm",
        "-o",
        "cases.wasm",
        "--report",
        "cases.json",
    ];
    // Different names may cover the same input. Only the entry case travels.
    library("$left (args -1)", "$Left (args 0xffff_ffff)");
    p.cli(&["check", "app.watt"], 0);
    p.cli(&emit, 0);
    let suite = p.read("cases.wasm");
    let report = p.read("cases.json");
    let json: serde_json::Value = serde_json::from_slice(&report).unwrap();
    let cases = json["tests"].as_array().unwrap();
    assert_eq!(cases.len(), 1);
    assert_eq!(cases[0]["id"], "test_main@entry");

    for (first, second) in [
        ("$left (args -1)", r#"$"l\65ft" (args 0)"#),
        ("(args -1)", "(args 0xffff_ffff)"),
    ] {
        library(first, second);
        for file in ["leaf.watt", "app.watt"] {
            let error = p.cli(&["check", file], 2);
            assert!(error.contains("duplicate case identity"), "{error}");
        }
        let error = p.cli(&emit, 2);
        assert!(error.contains("duplicate case identity"), "{error}");
        assert_eq!(p.read("cases.wasm"), suite);
        assert_eq!(p.read("cases.json"), report);
    }
    library("$left (args -1)", "$right (args -1)");
    p.cli(&emit, 0);
    assert_eq!(p.read("cases.wasm"), suite);
    assert_eq!(p.read("cases.json"), report);

    // The full name includes test_echo@ and each percent becomes %25.
    for label in ["x".repeat(502), format!("{}x", "%".repeat(167))] {
        library(&format!("${label} (args -1)"), "$right (args -1)");
        p.cli(&emit, 0);
        library(&format!("${label}x (args -1)"), "$right (args -1)");
        for file in ["leaf.watt", "app.watt"] {
            let error = p.cli(&["check", file], 2);
            assert!(error.contains("test name too long"), "{error}");
        }
        assert!(p.cli(&emit, 2).contains("test name too long"));
        assert_eq!(p.read("cases.wasm"), suite);
        assert_eq!(p.read("cases.json"), report);
    }
}

#[test]
fn standalone_suites_require_valid_interface_and_suite_identifiers() {
    let p = Project::new("suite-declaration-ids");
    for (command, declaration, case) in [
        ("test", "test-suite", "(test $square (args 3) (expect 9))"),
        (
            "bench",
            "benchmark-suite",
            r#"(benchmark $square "small" (args 3) (expect 9))"#,
        ),
    ] {
        let suite = |api: &str, name: &str, target: &str| {
            format!(
                "(interface {api} (func $square (param i32) (result i32)))\n\
                 ({declaration} {name} (target {target}) {case})"
            )
        };
        let emit = [command, "suite.watt", "--emit-wasm", "-o", "cases.wasm"];
        p.put("suite.watt", &suite("$Math", "$Checks", "$Math"));
        p.cli(&emit, 0);
        let saved = p.read("cases.wasm");

        // A decoded NUL is a character. An empty identifier has none.
        for valid in [
            suite("$Math", r#"$"Ch\65cks""#, r#"$"\4dath""#),
            suite(r#"$"\00""#, r#"$"Jäät""#, r#"$"\00""#),
        ] {
            p.put("suite.watt", &valid);
            p.cli(&["check", "suite.watt"], 0);
            p.cli(&emit, 0);
            assert_eq!(p.read("cases.wasm"), saved);
        }
        for bad in ["$", r#"$"""#, r#"$"\ff""#] {
            for source in [suite("$Math", bad, "$Math"), suite(bad, "$Checks", bad)] {
                p.put("suite.watt", &source);
                p.cli(&["check", "suite.watt"], 2);
                p.cli(&emit, 2);
                assert_eq!(p.read("cases.wasm"), saved, "{source}");
            }
        }
    }
}

#[test]
fn fixed_width_vectors_round_trip_through_scalar_entries() {
    let p = Project::new("stable-vectors");
    let source = r#"(module
        (type $id (func (param v128) (result v128)))
        (memory 1)
        (global $n v128 (v128.const i32x4 0 1 2 40))
        (func $id (type $id) local.get 0)
        (func (export "main") (result i32)
            (test (args) (expect 42))
            (local $v v128)
            (local.set $v (block (result v128)
                (call $id (i32x4.add (global.get $n) (i32x4.splat (i32.const 2))))))
            i32.const 0 local.get $v v128.store offset=1 align=1
            (i32x4.extract_lane 3 (v128.load offset=1 align=1 (i32.const 0)))))"#;
    p.put("vectors.wat", source);
    let build = ["build", "vectors.wat", "-o", "vectors.wasm"];
    p.cli(&build, 0);
    let saved = p.read("vectors.wasm");
    assert_eq!(p.cli(&["run", "vectors.wasm"], 0), "42\n");
    assert_eq!(p.cli(&["test", "vectors.wat"], 0), "PASS test_main (1)\n");
    let plain = source.replace("(test (args) (expect 42))", "");
    p.put("vectors.wat", &plain);
    p.cli(&build, 0);
    assert_eq!(p.read("vectors.wasm"), saved);

    for (from, to) in [
        ("extract_lane 3", "extract_lane 4"),
        ("i32x4.splat", "i64x2.splat"),
        ("align=1", "align=32"),
        ("i32x4 0 1 2 40", "i32x4 0 1 2"),
        ("i32x4.add", "i8x16.relaxed_laneselect"),
    ] {
        p.put("vectors.wat", &plain.replace(from, to));
        p.cli(&build, 2);
        assert_eq!(p.read("vectors.wasm"), saved, "{to}");
    }
    let relaxed = wat::parse_str(plain.replace("i32x4.add", "i8x16.relaxed_swizzle")).unwrap();
    fs::write(p.0.join("relaxed.wasm"), relaxed).unwrap();
    let error = p.cli(&["run", "relaxed.wasm"], 2);
    assert!(error.contains("relaxed SIMD"), "{error}");
    p.put("saved.json", "preserve");
    let error = p.cli(&["profile", "relaxed.wasm", "--report", "saved.json"], 2);
    assert!(error.contains("relaxed SIMD"), "{error}");
    assert_eq!(p.read("saved.json"), b"preserve");
}

#[test]
fn relaxed_vectors_compile_without_an_execution_grant() {
    let p = Project::new("relaxed-build");
    let core = include_str!("relaxed-simd/core.wat.txt");
    let linked = include_str!("relaxed-simd/linked.watt.txt");
    let all = include_str!("relaxed-simd/operators.wat.txt");
    p.put("vectors.wat", core);
    let build = ["build", "entry.watt", "-o", "out.wasm", "--no-cache"];
    for source in [all, core, linked] {
        p.put("entry.watt", source);
        p.cli(&build, 0);
        let bytes = p.read("out.wasm");
        wasmparser::validate(&bytes).unwrap();
        if source == all {
            // In opcode order. The last instruction in each body has no
            // immediates, including the low-byte aliases of const/shuffle.
            let mut count = 0;
            for payload in wasmparser::Parser::new(0).parse_all(&bytes) {
                if let wasmparser::Payload::CodeSectionEntry(body) = payload.unwrap() {
                    assert!(bytes[body.range()].ends_with(&[0xfd, 0x80 + count, 2, 0x0b]));
                    count += 1;
                }
            }
            assert_eq!(count, 20);
        }
    }
    let linked_bytes = p.read("out.wasm");
    for file in ["entry.watt", "out.wasm"] {
        p.cli(&["check", file], 0);
        let error = p.cli(&["run", file], 2);
        assert!(error.contains("relaxed SIMD"), "{error}");
    }
    // A bad typed dependency must fail before replacing the product.
    p.put(
        "vectors.wat",
        &core.replacen("(local.get 1)", "(i32.const 0)", 1),
    );
    let error = p.cli(&build, 2);
    assert!(error.contains("TYPE_MISMATCH"), "{error}");
    assert_eq!(p.read("out.wasm"), linked_bytes);
    for invalid in include_str!("relaxed-simd/invalid.txt").lines() {
        p.put("entry.watt", invalid);
        let error = p.cli(&build, 2);
        assert!(error.contains("type mismatch"), "{error}");
        assert_eq!(p.read("out.wasm"), linked_bytes);
    }
}

#[test]
fn precompiled_vector_immediates_are_validated_before_execution() {
    let p = Project::new("vector-validation");
    let source = r#"(module (func (export "main") (result i32)
        (i32x4.extract_lane 1 (v128.const i32x4 0 42 0 0))))"#;
    let good = wat::parse_str(source).unwrap();
    let path = p.0.join("entry.wasm");
    fs::write(&path, &good).unwrap();
    let run = ["run", "entry.wasm"];
    assert_eq!(p.cli(&run, 0), "42\n");
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_watt"))
        .current_dir(&p.0)
        .args(run)
        .env("WATT_RUN_FUEL", "1")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("fuel limit 1, set WATT_RUN_FUEL"));

    // Keep section and body lengths intact. Replace only the final
    // extract_lane with a reserved subopcode, short constant or bad lane.
    let at = good.len() - 4;
    assert_eq!(&good[at..], [0xfd, 0x1b, 1, 0x0b]);
    for (tail, reason) in [
        ([0x9a, 1], "unknown 0xfd subopcode"),
        ([0x0c, 1], "unexpected end-of-file"),
        ([0x1b, 4], "invalid lane index"),
    ] {
        let mut bad = good.clone();
        bad[at + 1..at + 3].copy_from_slice(&tail);
        fs::write(&path, &bad).unwrap();
        let error = p.cli(&run, 2);
        assert!(error.contains(reason), "{error}");
        assert_eq!(p.read("entry.wasm"), bad);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn generation_gate_needs_its_own_manager_and_cannot_accept_a_command() {
    let p = Project::new("generation-gate");
    let run = |arg: Option<&str>, unit: Option<&str>, message: &str| {
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_watt"));
        command.current_dir(&p.0).env_remove("WATT_GENERATION_UNIT");
        if let Some(unit) = unit {
            command.env("WATT_GENERATION_UNIT", unit);
        }
        let out = command
            .arg("--watt-generation-gate")
            .args(arg)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2));
        assert!(out.stdout.is_empty());
        let err = String::from_utf8(out.stderr).unwrap();
        assert!(err.contains(message), "{err}");
    };
    run(None, None, "missing operator gate environment");
    run(Some("build"), None, "operator gate takes no arguments");
    run(
        None,
        Some("watt-generation-1-unowned.service"),
        "gate outside worker generation",
    );
    assert_eq!(fs::read_dir(&p.0).unwrap().count(), 0);
}

#[path = "interleave/cli.rs"]
mod interleave;

#[path = "threads/suite.rs"]
mod threads_suite;

#[path = "threads/targets.rs"]
mod threads_targets;
