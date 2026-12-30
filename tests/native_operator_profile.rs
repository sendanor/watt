//! The optional native operator transport is separate from ordinary CLI
//! requests. These tests use its actual executable and never enable Studio.
mod common;
use common::Project;
use std::{fs, process::Command};

const OPERATOR: &str = env!("CARGO_BIN_EXE_watt-native-profile");
const SWIZZLE: &str = "(module (func (export \"main\") (result i32) v128.const i8x16 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 v128.const i8x16 16 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 i8x16.relaxed_swizzle i8x16.extract_lane_u 0))";
const Q15: &str = "(module (func (export \"main\") (result i32) v128.const i16x8 -32768 0 0 0 0 0 0 0 v128.const i16x8 -32768 0 0 0 0 0 0 0 i16x8.relaxed_q15mulr_s i16x8.extract_lane_s 0))";
const ARGS: &[&str] = &["run", "raw.wasm", "--wasm-profile", "relaxed-simd"];

fn put(p: &Project, source: &str) -> Vec<u8> {
    let bytes = wat::parse_str(source).unwrap();
    fs::write(p.0.join("raw.wasm"), &bytes).unwrap();
    bytes
}

fn operator(p: &Project, args: &[&str], code: i32, grants: &[(&str, &str)]) -> String {
    let mut command = Command::new(OPERATOR);
    command.current_dir(&p.0).args(args);
    // Deliberately plant unrelated cache directories; the operator path
    // must not open them even for a module containing only stable operations.
    for key in [
        "WATT_BUILD_CACHE_DIR",
        "WATT_TEST_CACHE_DIR",
        "WATT_TEST_JIT_CACHE_DIR",
    ] {
        command.env(key, p.0.join("cache"));
    }
    for key in [
        "WATT_RUN_FUEL",
        "WATT_MEMORY_BYTES",
        "WATT_TABLE_ELEMENTS",
        "WATT_PROFILE_FUEL",
        "WATT_PROFILE_DRIVER_FUEL",
        "WATT_PROFILE_TICKS",
        "WATT_PROFILE_PERIOD_US",
    ] {
        command.env_remove(key);
    }
    command.envs(grants.iter().copied());
    let output = command.output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(code),
        "{args:?}: {stdout}{stderr}"
    );
    if code == 0 {
        assert!(stderr.is_empty(), "{stderr}");
        stdout.into_owned()
    } else {
        assert!(stdout.is_empty(), "rejected operation published {stdout:?}");
        stderr.into_owned()
    }
}

#[test]
fn operator_runs_allowed_sets_without_widening_ordinary_authority_or_caches() {
    let p = Project::new("native-operator-sets");
    fs::create_dir(p.0.join("cache")).unwrap();
    p.put("cache/sentinel", "unchanged");
    for (source, allowed) in [(SWIZZLE, ["0\n", "1\n"]), (Q15, ["32767\n", "-32768\n"])] {
        let before = put(&p, source);
        assert!(p
            .cli(&["run", "raw.wasm"], 2)
            .contains("unsupported C0 feature"));
        assert!(p
            .cli(ARGS, 2)
            .contains("not authorized by the native host operator"));
        let result = operator(&p, ARGS, 0, &[]);
        assert!(allowed.contains(&result.as_str()), "{result}");
        assert_eq!(p.read("raw.wasm"), before);
        assert!(p
            .cli(&["run", "raw.wasm"], 2)
            .contains("unsupported C0 feature"));
    }
    for (source, expected) in [
        (SWIZZLE.replace("relaxed_swizzle", "swizzle"), "0\n"),
        (
            "(module (func (export \"main\") (result i32) i32.const 42))".into(),
            "42\n",
        ),
    ] {
        put(&p, &source);
        assert_eq!(p.cli(&["run", "raw.wasm"], 0), expected);
        assert_eq!(operator(&p, ARGS, 0, &[]), expected);
    }
    put(
        &p,
        "(module (func (export \"selected\") (result i32) i32.const 77))",
    );
    let mut selected = ARGS.to_vec();
    selected.extend(["--invoke", "selected"]);
    assert_eq!(operator(&p, &selected, 0, &[]), "77\n");
    assert_eq!(fs::read_dir(p.0.join("cache")).unwrap().count(), 1);
    assert_eq!(p.read("cache/sentinel"), b"unchanged");
}

#[test]
fn operator_refuses_bad_requests_invalid_modules_and_other_proposals() {
    let p = Project::new("native-operator-denials");
    for flag in ["--help", "help"] {
        let help = operator(&p, &[flag], 0, &[]);
        assert!(help.contains("watt-native-profile run FILE.wasm"));
    }
    let missing = operator(
        &p,
        &["run", "missing.wasm", "--wasm-profile", "exceptions"],
        2,
        &[],
    );
    assert!(missing.contains("read missing.wasm"), "{missing}");
    #[cfg(unix)]
    {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
        let output = Command::new(OPERATOR)
            .current_dir(&p.0)
            .arg(OsStr::from_bytes(b"\xff"))
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("expected UTF-8 command arguments")
        );
    }
    fs::create_dir(p.0.join("cache")).unwrap();
    for args in [
        vec!["run", "missing.wasm"],
        vec!["run", "missing.watt", "--wasm-profile", "relaxed-simd"],
        vec!["build", "missing.wasm", "--wasm-profile", "relaxed-simd"],
        vec!["profile", "missing.wasm", "--wasm-profile", "relaxed-simd"],
        vec!["run", "missing.wasm", "--wasm-profile", "deterministic"],
        vec!["run", "missing.wasm", "--wasm-profile", "unknown"],
        vec![
            "run",
            "missing.wasm",
            "--wasm-profile",
            "relaxed-simd",
            "--root",
            "missing",
        ],
        vec![
            "run",
            "missing.wasm",
            "--wasm-profile",
            "relaxed-simd",
            "--disk",
            "missing.disk",
        ],
        vec![
            "run",
            "missing.wasm",
            "--wasm-profile",
            "relaxed-simd",
            "--wasi",
        ],
        vec![
            "run",
            "missing.wasm",
            "--wasm-profile",
            "relaxed-simd",
            "--allow-git",
        ],
        vec![
            "run",
            "missing.wasm",
            "--wasm-profile",
            "relaxed-simd",
            "--allow-ai",
            "echo",
        ],
    ] {
        let error = operator(&p, &args, 2, &[]);
        assert!(!error.contains("read missing"), "{args:?}: {error}");
    }
    // Profile conflicts are rejected before input/authority lookup, in either
    // order and even when an invocation name separated the selections.
    for (first, second) in [
        ("relaxed-simd", "deterministic"),
        ("deterministic", "relaxed-simd"),
        ("relaxed-simd", "relaxed-simd"),
    ] {
        for tail in [vec![], vec!["--invoke", "selected"]] {
            let mut args = vec!["run", "missing.wasm", "--wasm-profile", first];
            args.extend(tail);
            args.extend(["--wasm-profile", second]);
            let error = operator(&p, &args, 2, &[]);
            assert!(
                error.contains("duplicate argument --wasm-profile"),
                "{args:?}: {error}"
            );
        }
    }
    // Exercise the same conflict in ordinary feature-unified watt without
    // building a second CLI integration-test executable just for this check.
    put(
        &p,
        "(module (func (export \"main\") (result i32) i32.const 42))",
    );
    assert!(p
        .cli(
            &[
                "run",
                "raw.wasm",
                "--wasm-profile",
                "relaxed-simd",
                "--wasm-profile",
                "deterministic"
            ],
            2
        )
        .contains("duplicate argument --wasm-profile"));
    assert!(p
        .cli(
            &[
                "run",
                "missing.wasm",
                "--wasm-profile",
                "relaxed-simd",
                "--wasm-profile",
                "relaxed-simd"
            ],
            2
        )
        .contains("duplicate argument --wasm-profile"));
    let mut invalid_lane = put(&p, SWIZZLE);
    let at = invalid_lane
        .windows(3)
        .position(|w| w == [0xfd, 0x16, 0])
        .unwrap();
    invalid_lane[at + 2] = 16;
    fs::write(p.0.join("raw.wasm"), &invalid_lane).unwrap();
    assert!(operator(&p, ARGS, 2, &[]).contains("unsupported C0 feature"));
    for source in [
        "(module (func (export \"main\") (result i32) i32.const 1 i32.const 2 i8x16.relaxed_swizzle i8x16.extract_lane_u 0))",
        "(module (memory i64 1))",
        "(module (memory 1 1 shared))",
        "(module (type $s (struct (field i32))))",
        "(module (tag $e))",
    ] {
        put(&p, source);
        let error = operator(&p, ARGS, 2, &[]);
        assert!(error.contains("unsupported C0 feature") || error.contains("exception handling is not supported"), "{source}: {error}");
    }
    put(&p, "(module (import \"host\" \"secret\" (func)) (func (export \"main\") (result i32) i32.const 42))");
    assert!(operator(&p, ARGS, 2, &[]).contains("imports"));
    put(
        &p,
        "(module (func (export \"main\") (result i32) (loop $again br $again) unreachable))",
    );
    assert!(operator(&p, ARGS, 2, &[("WATT_RUN_FUEL", "10")]).contains("fuel limit 10"));
    put(
        &p,
        "(module (memory 1 1) (func (export \"main\") (result i32) i32.const 42))",
    );
    assert_eq!(
        operator(&p, ARGS, 0, &[("WATT_MEMORY_BYTES", "65536")]),
        "42\n"
    );
    assert!(operator(&p, ARGS, 2, &[("WATT_MEMORY_BYTES", "65535")]).contains("memory"));
    assert!(!p.0.join("missing.disk").exists());
    assert_eq!(fs::read_dir(p.0.join("cache")).unwrap().count(), 0);
}

#[test]
fn operator_exceptions_runs_pure_source_and_saved_bytes_without_widening_authority() {
    let p = Project::new("native-operator-exceptions");
    fs::create_dir(p.0.join("cache")).unwrap();
    p.put("cache/sentinel", "unchanged");
    let handlers = include_str!("exceptions.wat.txt");
    let before = put(&p, handlers);
    p.put("source.wat", handlers);
    const EX: &[&str] = &["run", "raw.wasm", "--wasm-profile", "exceptions"];
    for (name, value) in [("caught", "42\n"), ("forward", "44\n")] {
        let mut args = EX.to_vec();
        args.extend(["--invoke", name]);
        assert_eq!(operator(&p, &args, 0, &[]), value);
        assert_eq!(
            operator(
                &p,
                &[
                    "run",
                    "source.wat",
                    "--wasm-profile",
                    "exceptions",
                    "--invoke",
                    name
                ],
                0,
                &[]
            ),
            value
        );
    }
    for name in ["uncaught", "forward_all"] {
        let mut args = EX.to_vec();
        args.extend(["--invoke", name]);
        let error = operator(&p, &args, 2, &[]);
        assert!(error.contains("uncaught WebAssembly exception"), "{error}");
        assert!(
            !error.contains("wasm trap") && !error.contains("command trapped"),
            "{error}"
        );
    }
    for (name, reason) in [("trap", "unreachable"), ("null", "null reference")] {
        let mut args = EX.to_vec();
        args.extend(["--invoke", name]);
        let error = operator(&p, &args, 2, &[]);
        assert!(
            error.contains(reason) && error.contains("backtrace"),
            "{error}"
        );
        assert!(!error.contains("uncaught WebAssembly exception"), "{error}");
    }
    assert!(p
        .cli(&["run", "raw.wasm", "--invoke", "caught"], 2)
        .contains("exception handling is not supported"));
    assert!(p.cli(EX, 2).contains("exceptions are not authorized"));
    assert!(p
        .cli(&["run", "source.wat", "--wasm-profile", "exceptions"], 2)
        .contains("exceptions are not authorized"));
    assert_eq!(p.read("raw.wasm"), before);
    assert_eq!(p.read("source.wat"), handlers.as_bytes());
    assert_eq!(p.read("cache/sentinel"), b"unchanged");
    assert_eq!(fs::read_dir(p.0.join("cache")).unwrap().count(), 1);
    // An exception profile never enables relaxed SIMD (or vice versa).
    put(&p, SWIZZLE);
    assert!(operator(&p, EX, 2, &[]).contains("unsupported C0 feature"));
    put(&p, handlers);
    assert!(operator(&p, ARGS, 2, &[]).contains("exception handling is not supported"));
}

#[test]
fn operator_exceptions_direct_wasi_preserves_exit_and_trap_and_refuses_other_grants() {
    let p = Project::new("native-operator-exception-wasi");
    fs::create_dir(p.0.join("cache")).unwrap();
    const EX: &[&str] = &["run", "raw.wasm", "--wasm-profile", "exceptions", "--wasi"];
    let command = |body: &str| {
        put(
            &p,
            &format!(
                r#"(module
          (import "wasi_snapshot_preview1" "proc_exit" (func $exit (param i32)))
          (memory (export "memory") 1) (tag $value (param i32))
          (func (export "_start") {body}))"#
            ),
        )
    };
    let grants = [
        ("WATT_COMMAND_FUEL", "1000000"),
        ("WATT_COMMAND_TIMEOUT_MS", "5000"),
    ];
    // A module initializer can exit before the command entry point. Calling
    // the export as well would turn both cases into a trap.
    // WASIp1 rejects status >= 126 before returning a typed I32Exit.
    for (status, expected) in [(42, 42), (125, 125), (126, 2), (256, 2)] {
        let image = put(
            &p,
            &format!(
                r#"(module
                  (import "wasi_snapshot_preview1" "proc_exit" (func $exit (param i32)))
                  (memory (export "memory") 1) (tag $value)
                  (func $init i32.const {status} call $exit) (start $init)
                  (func (export "_start") unreachable))"#
            ),
        );
        let diagnostic = operator(&p, EX, expected, &grants);
        if expected == 2 {
            assert!(
                diagnostic.contains("exit with invalid exit status outside of [0..126)"),
                "{diagnostic}"
            );
        } else {
            assert!(diagnostic.is_empty(), "{diagnostic}");
        }
        assert_eq!(p.read("raw.wasm"), image);
    }
    let before = command("(block $caught (result i32) (try_table (catch $value $caught) (throw $value (i32.const 42))) unreachable) call $exit");
    let mut args = EX.to_vec();
    args.extend(["--", "--wasm-profile", "guest-data"]);
    assert_eq!(operator(&p, &args, 42, &grants), "");
    assert_eq!(p.read("raw.wasm"), before);
    command("(throw $value (i32.const 43))");
    let error = operator(&p, EX, 2, &grants);
    assert!(
        error.contains("uncaught WebAssembly exception") && !error.contains("command trapped"),
        "{error}"
    );
    command("(block $out (try_table (catch_all $out) i32.const 65536 i32.load drop))");
    let error = operator(&p, EX, 2, &grants);
    assert!(
        error.contains("command trapped") && error.contains("out of bounds"),
        "{error}"
    );
    assert!(!error.contains("uncaught WebAssembly exception"), "{error}");
    command("(block $out (try_table (catch_all $out) (loop $forever br $forever)))");
    let error = operator(&p, EX, 2, &[("WATT_COMMAND_FUEL", "100")]);
    assert!(
        error.contains("WATT_COMMAND_FUEL") && error.contains("fuel limit 100"),
        "{error}"
    );
    assert!(!error.contains("uncaught WebAssembly exception"), "{error}");
    // All non-guest grants and profile conflicts are rejected before read.
    for tail in [
        vec!["--root", "missing"],
        vec!["--disk", "missing.disk"],
        vec!["--shell"],
        vec!["--allow-git"],
        vec!["--allow-ai", "echo"],
        vec!["--wasm-profile", "relaxed-simd"],
        vec!["--wasi", "--wasm-profile", "exceptions"],
    ] {
        let mut args = vec!["run", "missing.wasm", "--wasm-profile", "exceptions"];
        args.extend(tail);
        let error = operator(&p, &args, 2, &[]);
        assert!(!error.contains("read missing"), "{args:?} {error}");
    }
    let error = operator(
        &p,
        &[
            "run",
            "missing.wat",
            "--wasm-profile",
            "exceptions",
            "--wasi",
        ],
        2,
        &[],
    );
    assert!(!error.contains("read missing"), "{error}");
    assert!(p
        .cli(
            &["run", "--wasi", "raw.wasm", "--wasm-profile", "exceptions"],
            2
        )
        .contains("exceptions are not authorized"));
    assert!(!p.0.join("missing.disk").exists());
    assert_eq!(fs::read_dir(p.0.join("cache")).unwrap().count(), 0);
}

const MEMORY64_ARGS: &[&str] = &["run", "raw.wasm", "--wasm-profile", "memory64"];

#[test]
fn operator_memory64_runs_exact_saved_bytes_and_preserves_ordinary_authority() {
    let p = Project::new("native-operator-memory64");
    fs::create_dir(p.0.join("cache")).unwrap();
    p.put("cache/sentinel", "unchanged");
    // Build with the ordinary compiler; execute only the resulting immutable
    // raw module through the selected trusted profile.
    p.put("input.wat", include_str!("memory64/access.wat.txt"));
    p.cli(&["build", "input.wat", "-o", "raw.wasm", "--no-cache"], 0);
    let bytes = p.read("raw.wasm");
    assert!(p
        .cli(&["run", "raw.wasm"], 2)
        .contains("memory64 is not supported"));
    assert!(p
        .cli(MEMORY64_ARGS, 2)
        .contains("not authorized by the native host operator"));
    assert_eq!(
        operator(&p, MEMORY64_ARGS, 0, &[("WATT_MEMORY_BYTES", "65536")]),
        "42\n"
    );
    assert!(operator(&p, MEMORY64_ARGS, 2, &[("WATT_MEMORY_BYTES", "65535")]).contains("memory"));
    assert_eq!(p.read("raw.wasm"), bytes);
    assert!(p
        .cli(&["run", "raw.wasm"], 2)
        .contains("memory64 is not supported"));
    // Test an actual wide-offset trap with the public scalar result ABI.
    let far = wat::parse_str(r#"(module (memory i64 1) (func (export "main") (result i32) (i32.load8_u offset=4294967296 (i64.const 0))))"#).unwrap();
    fs::write(p.0.join("far.wasm"), &far).unwrap();
    assert!(operator(
        &p,
        &["run", "far.wasm", "--wasm-profile", "memory64"],
        2,
        &[("WATT_MEMORY_BYTES", "65536")]
    )
    .contains("out of bounds"));
    assert_eq!(p.read("far.wasm"), far);
    // A selected exception or relaxed-SIMD profile cannot inherit memory64.
    for profile in ["exceptions", "relaxed-simd"] {
        assert!(
            operator(&p, &["run", "raw.wasm", "--wasm-profile", profile], 2, &[])
                .contains("unsupported C0 feature")
        );
    }
    if usize::BITS > 32 {
        // A wide grant above 2^32 does not require the guest to allocate it.
        assert_eq!(
            operator(&p, MEMORY64_ARGS, 0, &[("WATT_MEMORY_BYTES", "4294967297")]),
            "42\n"
        );
        let scalar = wat::parse_str(include_str!("multi-memory/scalar.wat.txt")).unwrap();
        fs::write(p.0.join("scalar.wasm"), scalar).unwrap();
        let ordinary = Command::new(env!("CARGO_BIN_EXE_watt"))
            .current_dir(&p.0)
            .args(["run", "scalar.wasm"])
            .env("WATT_MEMORY_BYTES", "4294967297")
            .output()
            .unwrap();
        assert_eq!(ordinary.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&ordinary.stderr).contains("Wasm32 address space"));
    }
    let mixed = put(&p, include_str!("memory64/mixed.wat.txt"));
    assert_eq!(
        operator(&p, MEMORY64_ARGS, 0, &[("WATT_MEMORY_BYTES", "131072")]),
        "42\n"
    );
    assert!(operator(&p, MEMORY64_ARGS, 2, &[("WATT_MEMORY_BYTES", "131071")]).contains("memory"));
    assert_eq!(p.read("raw.wasm"), mixed);
    put(
        &p,
        r#"(module (memory $small 1 2) (memory $wide i64 1 2)
      (func (export "main") (result i32)
        i32.const 1 memory.grow $small drop
        i64.const 1 memory.grow $wide i64.const 1 i64.eq
        if (result i32) i32.const 42 else i32.const 17 end))"#,
    );
    assert_eq!(
        operator(&p, MEMORY64_ARGS, 0, &[("WATT_MEMORY_BYTES", "196608")]),
        "17\n"
    );
    assert_eq!(
        operator(&p, MEMORY64_ARGS, 0, &[("WATT_MEMORY_BYTES", "262144")]),
        "42\n"
    );
    put(&p, "(module (memory i64 1) (func (export \"main\") (result i32) (loop $again br $again) unreachable))");
    assert!(operator(&p, MEMORY64_ARGS, 2, &[("WATT_RUN_FUEL", "10")]).contains("fuel limit 10"));
    assert_eq!(fs::read_dir(p.0.join("cache")).unwrap().count(), 1);
    assert_eq!(p.read("cache/sentinel"), b"unchanged");
}

#[test]
fn operator_memory64_refuses_combined_proposals_and_ungranted_routes_before_execution() {
    let p = Project::new("native-operator-memory64-denials");
    fs::create_dir(p.0.join("cache")).unwrap();
    for args in [
        vec!["run", "missing.watt", "--wasm-profile", "memory64"],
        vec![
            "run",
            "missing.wasm",
            "--wasm-profile",
            "memory64",
            "--wasi",
        ],
        vec![
            "run",
            "missing.wasm",
            "--wasm-profile",
            "memory64",
            "--root",
            "missing",
        ],
        vec![
            "run",
            "missing.wasm",
            "--wasm-profile",
            "memory64",
            "--disk",
            "missing.disk",
        ],
        vec![
            "run",
            "missing.wasm",
            "--wasm-profile",
            "memory64",
            "--allow-git",
        ],
        vec![
            "run",
            "missing.wasm",
            "--wasm-profile",
            "memory64",
            "--allow-ai",
            "echo",
        ],
        vec![
            "run",
            "missing.wasm",
            "--wasm-profile",
            "memory64",
            "--wasm-profile",
            "exceptions",
        ],
        vec![
            "profile",
            "missing.wasm",
            "--wasm-profile",
            "memory64",
            "--report",
            "missing.json",
        ],
    ] {
        let err = operator(&p, &args, 2, &[]);
        assert!(!err.contains("read missing"), "{args:?}: {err}");
    }
    for source in [
        "(module (table i64 1 funcref))",
        "(module (memory i64 1) (table i64 1 funcref))",
        r#"(module (import "env" "wide" (table i64 1 funcref)) (memory i64 1))"#,
    ] {
        let before = put(&p, source);
        assert!(operator(&p, MEMORY64_ARGS, 2, &[]).contains("table64 remains unsupported"));
        assert_eq!(p.read("raw.wasm"), before);
    }
    // A wide entry retains the same canonical signatures when it links
    // an ordinary library. Neither execution grant admits the combination.
    p.put(
        "provider.wat",
        r#"(module
          (type $T (func (result i32)))
          (func $answer (export "answer") (type $T) i32.const 42)
          (func (export "get") (result (ref $T)) ref.func $answer))"#,
    );
    p.put(
        "wide.wat",
        r#"(module
          (type $unused (func))
          (type $Reply (func (result i32)))
          (import-source "provider.wat" "get" (func $get (result (ref $Reply))))
          (memory i64 1)
          (func (export "main") (result i32) call $get return_call_ref $Reply))"#,
    );
    let build = ["build", "wide.wat", "--no-cache", "-o", "raw.wasm"];
    p.cli(&build, 0);
    let linked = p.read("raw.wasm");
    assert!(p
        .cli(&["run", "raw.wasm"], 2)
        .contains("memory64 is not supported"));
    assert!(operator(&p, MEMORY64_ARGS, 2, &[]).contains("unsupported memory64 operator feature"));
    p.put("provider.wat", "(module (table i64 1 funcref))");
    assert!(p
        .cli(&build, 2)
        .contains("source libraries support functions only"));
    assert_eq!(p.read("raw.wasm"), linked);
    for source in [
        "(module (memory i64 1) (tag $e))",
        "(module (memory i64 1) (type $s (struct (field i32))))",
        "(module (memory i64 1) (func (result i32) i32.const 0 i32.load))",
        "(module (memory i64 1) (memory 1 1 shared))",
    ] {
        put(&p, source);
        assert!(
            operator(&p, MEMORY64_ARGS, 2, &[]).contains("unsupported memory64 operator feature")
        );
    }
    put(
        &p,
        &SWIZZLE.replacen("(module", "(module (memory i64 1)", 1),
    );
    assert!(operator(&p, MEMORY64_ARGS, 2, &[]).contains("unsupported memory64 operator feature"));
    for source in [
        r#"(module (import "env" "wide" (memory i64 1)))"#,
        r#"(module (import "host" "secret" (func)) (memory i64 1))"#,
    ] {
        put(&p, source);
        assert!(operator(&p, MEMORY64_ARGS, 2, &[]).contains("without imports"));
    }
    put(
        &p,
        "(module (memory 1) (func (export \"main\") (result i32) i32.const 42))",
    );
    assert!(operator(&p, MEMORY64_ARGS, 2, &[]).contains("requires a 64-bit memory"));
    assert_eq!(p.cli(&["run", "raw.wasm"], 0), "42\n");
    assert!(!p.0.join("missing.disk").exists());
    assert_eq!(fs::read_dir(p.0.join("cache")).unwrap().count(), 0);
}

#[cfg(target_os = "linux")]
#[test]
fn operator_memory64_profile_reports_exact_mixed_growth_and_numeric_results() {
    use serde_json::{json, Value};
    use sha2::{Digest, Sha256};
    let p = Project::new("native-operator-memory64-profile");
    fs::create_dir(p.0.join("cache")).unwrap();
    p.put("cache/sentinel", "unchanged");
    p.put("source.wat", include_str!("memory64/profile-grow.wat.txt"));
    p.cli(&["build", "source.wat", "-o", "raw.wasm", "--no-cache"], 0);
    let bytes = p.read("raw.wasm");
    let sha = format!("{:x}", Sha256::digest(&bytes));
    assert!(p
        .cli(&["profile", "raw.wasm", "--invoke", "grow64"], 2)
        .contains("memory64 is not supported"));
    let profile = |name: &str, grant: &str, sample: bool| -> Value {
        let mut args = vec![
            "profile",
            "raw.wasm",
            "--wasm-profile",
            "memory64",
            "--invoke",
            name,
            "--iterations",
            "2",
        ];
        if !sample {
            args.push("--no-sampling");
        }
        serde_json::from_str(&operator(
            &p,
            &args,
            0,
            &[("WATT_MEMORY_BYTES", grant), ("WATT_PROFILE_TICKS", "1")],
        ))
        .unwrap()
    };
    for (name, results) in [
        ("grow32", json!([1, -1])),
        (
            "grow64",
            json!([["0x0000000000000001"], ["0xffffffffffffffff"]]),
        ),
    ] {
        let report = profile(name, "196608", false);
        assert_eq!(report["wasm_profile"], "memory64");
        assert_eq!(report["wasm_sha256"], sha);
        let instrumented = report["instrumented_sha256"]
            .as_str()
            .expect("missing instrumented module SHA-256");
        assert!(
            instrumented.len() == 64
                && instrumented
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "invalid instrumented module SHA-256: {instrumented}"
        );
        assert_ne!(instrumented, sha);
        assert_eq!(report["results"], results);
        assert_eq!(report["growth_bytes"], 65536);
        let growth: Vec<_> = report["sites"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|site| site["growth_pages"].as_u64().unwrap_or_default() != 0)
            .collect();
        assert_eq!(growth.len(), 1);
        assert_eq!(growth[0]["growth_pages"], 1);
        assert_eq!(growth[0]["hits"], 2);
        assert_eq!(report["cpu"]["enabled"], false);
        assert!(report["unavailable"]
            .as_array()
            .unwrap()
            .contains(&json!("source_locations")));
        assert!(report["sites"]
            .as_array()
            .unwrap()
            .iter()
            .all(|site| site["line"] == 0 && site["column"] == 0));
        if name == "grow64" {
            assert_eq!(report["signature"]["results"], json!(["i64"]));
        }
    }
    let denied_growth = profile("grow64", "131072", false);
    assert_eq!(denied_growth["growth_bytes"], 0);
    assert_eq!(
        denied_growth["results"],
        json!([["0xffffffffffffffff"], ["0xffffffffffffffff"]])
    );
    let sampled = profile("grow64", "196608", true);
    assert_eq!(sampled["cpu"]["enabled"], true);
    assert_eq!(
        sampled["results"],
        json!([["0x0000000000000001"], ["0xffffffffffffffff"]])
    );
    if usize::BITS > 32 {
        let wide_grant = profile("grow64", "4294967297", false);
        assert_eq!(wide_grant["growth_bytes"], 65536);
    }
    assert_eq!(p.read("raw.wasm"), bytes);
    assert_eq!(fs::read_dir(p.0.join("cache")).unwrap().count(), 1);
    assert_eq!(p.read("cache/sentinel"), b"unchanged");
    // A genuinely empty raw invocation still has no source locations.
    put(&p, "(module (memory i64 1) (func (export \"main\")))");
    let empty: Value = serde_json::from_str(&operator(
        &p,
        &[
            "profile",
            "raw.wasm",
            "--wasm-profile",
            "memory64",
            "--iterations",
            "2",
            "--no-sampling",
        ],
        0,
        &[],
    ))
    .unwrap();
    assert_eq!(empty["results"], json!([[], []]));
    assert_eq!(empty["instructions"], 0);
    assert!(empty["unavailable"]
        .as_array()
        .unwrap()
        .contains(&json!("source_locations")));
}

#[cfg(target_os = "linux")]
#[test]
fn operator_memory64_profile_refuses_ungranted_routes_and_withholds_reports_on_traps() {
    let p = Project::new("native-operator-memory64-profile-denials");
    fs::create_dir(p.0.join("cache")).unwrap();
    let request = ["profile", "missing.wasm", "--wasm-profile", "memory64"];
    // The same missing path distinguishes option rejection from an
    // authorized request that actually reaches the descriptor pin.
    assert!(operator(&p, &request, 2, &[]).contains("read missing.wasm"));
    for (tail, reason) in [
        (vec!["--invoke"], "missing value for --invoke"),
        (vec!["--arg"], "missing value for --arg"),
        (vec!["--iterations"], "missing value for --iterations"),
        (vec!["--iterations", "x"], "invalid digit"),
        (
            vec!["--no-sampling", "--wasm-profile", "gc"],
            "duplicate argument --wasm-profile",
        ),
    ] {
        let mut args = request.to_vec();
        args.extend(tail);
        let error = operator(&p, &args, 2, &[]);
        assert!(
            error.contains(reason) && !error.contains("read missing"),
            "{args:?}: {error}"
        );
    }
    let error = operator(
        &p,
        &[
            "run",
            "missing.wasm",
            "--wasm-profile",
            "memory64",
            "--wasi",
            "--",
            "guest",
        ],
        2,
        &[],
    );
    assert!(
        error.contains("operator profile requires a pure native run")
            && !error.contains("read missing"),
        "{error}"
    );
    for extra in [
        vec!["--wasi"],
        vec!["--root", "missing"],
        vec!["--disk", "missing.disk"],
        vec!["--report", "missing.json"],
        vec!["--pprof", "missing.pb"],
        vec!["--iterations", "0"],
        vec!["--iterations", "101"],
        vec!["--invoke", "main", "--invoke", "other"],
        vec!["--wasm-profile", "exceptions"],
        vec!["--no-sampling", "--no-sampling"],
    ] {
        let mut args = vec!["profile", "missing.wasm", "--wasm-profile", "memory64"];
        args.extend(extra);
        assert!(
            !operator(&p, &args, 2, &[]).contains("read missing"),
            "{args:?}"
        );
    }
    fs::write(p.0.join("large.wasm"), vec![0; 1048577]).unwrap();
    assert!(operator(
        &p,
        &["profile", "large.wasm", "--wasm-profile", "memory64"],
        2,
        &[]
    )
    .contains("invalid profile size or iterations"));
    for denied in ["exceptions", "relaxed-simd", "deterministic"] {
        assert!(!operator(
            &p,
            &["profile", "missing.wasm", "--wasm-profile", denied],
            2,
            &[]
        )
        .contains("read missing"));
    }
    for source in [
        "(module (memory i64 1) (table i64 1 funcref))",
        r#"(module (import "env" "wide" (table i64 1 funcref)) (memory i64 1))"#,
    ] {
        let bytes = put(&p, source);
        assert!(operator(
            &p,
            &["profile", "raw.wasm", "--wasm-profile", "memory64"],
            2,
            &[]
        )
        .contains("table64 remains unsupported"));
        assert_eq!(p.read("raw.wasm"), bytes);
    }
    put(&p, "(module (memory i64 1) (func $start unreachable) (start $start) (func (export \"main\") (result i32) i32.const 42))");
    assert!(operator(
        &p,
        &["profile", "raw.wasm", "--wasm-profile", "memory64"],
        2,
        &[]
    )
    .contains("profile disallows start functions"));
    let bytes = put(
        &p,
        r#"(module (memory i64 1) (func (export "at") (param i64) (result i32) (i32.load8_u (local.get 0))))"#,
    );
    let mut args = vec![
        "profile",
        "raw.wasm",
        "--wasm-profile",
        "memory64",
        "--invoke",
        "at",
        "--no-sampling",
        "--arg",
        "0",
    ];
    let report: serde_json::Value = serde_json::from_str(&operator(&p, &args, 0, &[])).unwrap();
    assert_eq!(report["signature"]["params"], serde_json::json!(["i64"]));
    assert_eq!(report["results"], serde_json::json!([["0x00000000"]]));
    *args.last_mut().unwrap() = "4294967296";
    assert!(operator(&p, &args, 2, &[]).contains("out of bounds"));
    assert_eq!(p.read("raw.wasm"), bytes);
    assert!(!p.0.join("missing.json").exists());
    assert!(!p.0.join("missing.pb").exists());
    assert!(!p.0.join("missing.disk").exists());
    assert_eq!(fs::read_dir(p.0.join("cache")).unwrap().count(), 0);
}

#[cfg(not(target_os = "linux"))]
#[test]
fn operator_memory64_measurement_fails_closed_without_a_safe_file_input_adapter() {
    let p = Project::new("memory64-measurement-platform");
    put(
        &p,
        "(module (memory i64 1) (func (export \"main\") (result i32) i32.const 42))",
    );
    assert_eq!(
        operator(
            &p,
            &["run", "raw.wasm", "--wasm-profile", "memory64"],
            0,
            &[]
        ),
        "42\n"
    );
    let error = operator(
        &p,
        &["profile", "raw.wasm", "--wasm-profile", "memory64"],
        2,
        &[],
    );
    assert!(error.contains("currently Linux with procfs"), "{error}");
}

#[test]
fn operator_exceptions_keep_original_source_sites_before_dispatch() {
    let p = Project::new("native-operator-exception-sites");
    // A previous, valid use of the same tag must not attract the diagnostic.
    let prefix = concat!(
        "(module (tag $value (param i32))\r\n",
        "  (func (throw $value (i32.const 1)))\r\n",
        "  (func (export \"main\") (result i32) (; λ🌊 ;) (",
    );
    for (body, reason) in [
        ("throw $value (i64.const 2)", "type mismatch"),
        ("try_table (catch $value 2)", "unknown label"),
    ] {
        let source = format!("{prefix}{body})))");
        p.put("input.wat", &source);
        for error in [
            p.cli(&["run", "input.wat"], 2),
            operator(
                &p,
                &["run", "input.wat", "--wasm-profile", "exceptions"],
                2,
                &[],
            ),
        ] {
            assert!(error.contains(reason), "{error}");
            assert!(
                error.contains(&format!("near byte {}:", prefix.len())),
                "{error}"
            );
            for unexpected in ["not supported", "uncaught", "backtrace"] {
                assert!(!error.contains(unexpected), "{error}");
            }
        }
        let query: serde_json::Value =
            serde_json::from_str(&p.cli(&["query", "input.wat"], 0)).unwrap();
        let issue = &query["diagnostics"][0];
        let column = prefix.lines().last().unwrap().chars().count() + 1;
        assert_eq!(issue["code"], "INVALID_SOURCE");
        assert_eq!(
            issue["span"],
            serde_json::json!({
                "start":prefix.len(), "end":prefix.len()+1, "line":3, "column":column
            })
        );
        assert_eq!(p.read("input.wat"), source.as_bytes());
    }
}

#[test]
fn operator_exceptions_keep_throw_trap_and_caller_frames_on_pure_and_wasi_paths() {
    use wasmparser::{Operator, Parser, Payload};

    // Derive PCs from the input module, independently of Wasmtime's stack
    // formatter. A source launch uses C0's bytes, which may omit debug names.
    fn frames(error: &str, bytes: &[u8], thrown: bool, wasi: bool, named: bool) {
        let mut sites = Vec::new();
        for payload in Parser::new(0).parse_all(bytes) {
            if let Payload::CodeSectionEntry(body) = payload.unwrap() {
                for op in body
                    .get_operators_reader()
                    .unwrap()
                    .into_iter_with_offsets()
                {
                    let (op, offset) = op.unwrap();
                    match op {
                        Operator::Throw { .. } if thrown => sites.push(offset),
                        Operator::Unreachable if !thrown => sites.push(offset),
                        Operator::Call { .. } => sites.push(offset),
                        _ => {}
                    }
                }
            }
        }
        assert_eq!(sites.len(), 4);
        let stack: Vec<_> = error
            .lines()
            .filter_map(|line| {
                let (order, rest) = line.trim_start().split_once(':')?;
                let frame = order.parse::<usize>().ok()?;
                let (pc, symbol) = rest.trim_start().split_once(" - ")?;
                Some((frame, pc, symbol.split(':').next().unwrap()))
            })
            .collect();
        assert_eq!(error.matches("wasm backtrace:").count(), 1, "{error}");
        assert_eq!(stack.len(), 3, "{error}");
        let entry = if wasi {
            (sites[3], "trace!command")
        } else {
            (sites[2], "trace!entry")
        };
        let expected = [(sites[0], "trace!leaf"), (sites[1], "trace!bridge"), entry];
        for (i, (pc, symbol)) in expected.into_iter().enumerate() {
            assert_eq!(stack[i].0, i, "{error}");
            assert_eq!(stack[i].1, format!("{pc:#x}"), "{error}");
            if named {
                assert_eq!(stack[i].2, symbol, "{error}");
            }
        }
        assert_eq!(
            error.contains("uncaught WebAssembly exception"),
            thrown,
            "{error}"
        );
        assert_eq!(error.contains("unreachable"), !thrown, "{error}");
        assert_eq!(
            error.contains("command trapped"),
            wasi && !thrown,
            "{error}"
        );
        assert!(!error.contains("missing pending object"), "{error}");
        assert!(!thrown || !error.contains("wasm trap"), "{error}");
        assert!(!error.contains("123456789"), "{error}");
    }

    let p = Project::new("native-operator-exception-frames");
    for (tag, op) in [
        (
            "(tag $signal (param i32))",
            "i32.const 123456789 throw $signal",
        ),
        ("(tag $signal (param i32))", "unreachable"),
        ("", "unreachable"),
    ] {
        let source = format!(
            r#"(module $trace {tag}
            (memory (export "memory") 1)
            (func $leaf {op})
            (func $bridge call $leaf)
            (func $entry (export "main") (result i32) call $bridge i32.const 0)
            (func $command (export "_start") call $bridge))"#
        );
        let raw = put(&p, &source);
        let thrown = op != "unreachable";
        for wasi in [false, true] {
            let mut args = vec!["run", "raw.wasm"];
            if wasi {
                args.push("--wasi");
            }
            let ordinary = p.cli(&args, 2);
            if tag.is_empty() {
                frames(&ordinary, &raw, false, wasi, true);
            } else {
                assert!(
                    ordinary.contains("exception handling is not supported"),
                    "{ordinary}"
                );
                assert!(!ordinary.contains("backtrace"), "{ordinary}");
                args.insert(2, "exceptions");
                args.insert(2, "--wasm-profile");
                frames(&operator(&p, &args, 2, &[]), &raw, thrown, wasi, true);
            }
        }
        assert_eq!(p.read("raw.wasm"), raw);
        if !tag.is_empty() {
            p.put("input.wat", &source);
            p.cli(&["build", "input.wat", "-o", "emitted.wasm"], 0);
            let error = operator(
                &p,
                &["run", "input.wat", "--wasm-profile", "exceptions"],
                2,
                &[],
            );
            frames(&error, &p.read("emitted.wasm"), thrown, false, false);
        }
    }
}

#[test]
fn gc_requires_the_dedicated_pure_grant_and_is_never_inherited() {
    let p = Project::new("gc-operator-denials");
    let request = &["run", "missing.wasm", "--wasm-profile", "gc"];
    let denied = p.cli(request, 2);
    assert!(denied.contains("gc is not authorized"), "{denied}");
    assert!(!denied.contains("read missing.wasm"));
    for (args, reason) in [
        (
            vec!["run", "missing.txt", "--wasm-profile", "gc"],
            "gc requires a pure native .wasm",
        ),
        (
            vec!["run", "missing.wasm", "--wasm-profile", "gc", "--wasi"],
            "pure native run",
        ),
        (
            vec!["run", "missing.wasm", "--wasm-profile", "gc", "--disk", "a"],
            "pure native run",
        ),
        (
            vec!["profile", "missing.wasm", "--wasm-profile", "gc"],
            "only memory64",
        ),
        (
            vec![
                "run",
                "missing.wasm",
                "--wasm-profile",
                "gc",
                "--wasm-profile",
                "exceptions",
            ],
            "duplicate",
        ),
    ] {
        let error = operator(&p, &args, 2, &[]);
        assert!(
            error.contains(reason) && !error.contains("read missing"),
            "{args:?}: {error}"
        );
    }
    let bytes = put(&p, include_str!("gc/tree.wat.txt"));
    let invoke = |name, rc| {
        operator(
            &p,
            &["run", "raw.wasm", "--wasm-profile", "gc", "--invoke", name],
            rc,
            &[],
        )
    };
    assert_eq!(invoke("nullable", 0), "1\n");
    assert!(invoke("visit", 2).contains("() -> i32"));
    assert!(invoke("wrong_type", 2).contains("execution failed"));
    assert!(p
        .cli(&["run", "raw.wasm", "--invoke", "nullable"], 2)
        .contains("GC is not supported"));
    for (profile, reason) in [
        ("relaxed-simd", "unsupported C0 feature"),
        ("exceptions", "unsupported C0 feature"),
        ("memory64", "requires a 64-bit memory"),
    ] {
        let error = operator(
            &p,
            &[
                "run",
                "raw.wasm",
                "--wasm-profile",
                profile,
                "--invoke",
                "nullable",
            ],
            2,
            &[],
        );
        assert!(error.contains(reason), "{profile}: {error}");
    }
    assert_eq!(p.read("raw.wasm"), bytes);
    assert!(!p.0.join("cache").exists());
}

#[test]
fn gc_operator_enforces_combined_heap_capacity_fuel_and_fresh_stores() {
    let p = Project::new("gc-mixed-stores");
    let args = ["run", "raw.wasm", "--wasm-profile", "gc"];
    let raw = put(
        &p,
        r#"(module
        (type $A (array (mut i32)))
        (memory 1)
        (func (export "main") (result i32) (local $v (ref $A))
          i32.const 32 array.new_default $A local.set $v
          local.get $v i32.const 0 i32.const 42 array.set $A
          local.get $v i32.const 0 array.get $A))"#,
    );
    let at = [("WATT_MEMORY_BYTES", "131072")];
    assert_eq!(operator(&p, &args, 0, &[]), "42\n");
    assert_eq!(operator(&p, &args, 0, &at), "42\n");
    // A linear page leaves less than the first GC heap page available.
    let denied = operator(&p, &args, 2, &[("WATT_MEMORY_BYTES", "131071")]);
    assert!(denied.contains("execution failed"), "{denied}");
    assert!(operator(&p, &args, 2, &[("WATT_RUN_FUEL", "1")]).contains("fuel limit 1"));
    assert_eq!(operator(&p, &args, 0, &at), "42\n");
    assert_eq!(p.read("raw.wasm"), raw);
    put(
        &p,
        r#"(module (import "env" "x" (func))
        (func (export "main") (result i32) i32.const 42))"#,
    );
    assert!(operator(&p, &args, 2, &[]).contains("import-free raw module"));
    put(
        &p,
        r#"(module (func (export "main") (result (ref i31)) i32.const 42 ref.i31)
        (func $bad unreachable) (start $bad))"#,
    );
    let error = operator(&p, &args, 2, &[]);
    assert!(
        error.contains("() -> i32") && !error.contains("unreachable"),
        "{error}"
    );
    assert!(!p.0.join("cache").exists());
}

// The operator may compile a closed graph in memory for one pure run.
// Persisting the module confers no such execution grant.
#[cfg(target_os = "linux")]
#[test]
fn gc_operator_compiles_explicit_local_sources_with_checked_recursive_types() {
    let p = Project::new("gc-source-operator");
    let tree = include_str!("gc/tree.wat.txt");
    let tree = tree.replace(
        "(func (export \"visit\")",
        "(func $visit (export \"visit\")",
    );
    let source = format!(
        "{}\n  (func (export \"main\") (result i32) i32.const 0 call $visit)
        (func (export \"null\") (result i32) i32.const 1 call $visit)
        (func (export \"bounds\") (result i32) i32.const 2 call $visit)
        (func (export \"i31\") (result i32) i32.const -1 ref.i31 i31.get_u))",
        tree.trim_end().strip_suffix(')').unwrap()
    );
    p.put("tree.watt", &source);
    p.put("prior.wasm", "existing product");
    let invoke = |name, status| {
        operator(
            &p,
            &["run", "tree.watt", "--wasm-profile", "gc", "--invoke", name],
            status,
            &[],
        )
    };
    for (name, value) in [
        ("main", "42\n"),
        ("nullable", "1\n"),
        ("i31", "2147483647\n"),
    ] {
        assert_eq!(invoke(name, 0), value);
    }
    for name in ["wrong_type", "null", "bounds"] {
        let diagnostic = invoke(name, 2);
        assert!(
            diagnostic.contains("execution failed"),
            "{name}: {diagnostic}"
        );
    }
    let run = ["run", "tree.watt", "--wasm-profile", "gc"];
    let fuel = operator(&p, &run, 2, &[("WATT_RUN_FUEL", "1")]);
    assert!(fuel.contains("fuel"), "{fuel}");
    let memory = operator(&p, &run, 2, &[("WATT_MEMORY_BYTES", "1")]);
    assert!(!memory.is_empty());
    assert_eq!(operator(&p, &run, 0, &[]), "42\n");
    p.put(
        "library.watt",
        r#"(module (rec (type $A (struct)) (type $F (func (result i32))))
      (func (export "value") (type $F) i32.const 42))"#,
    );
    let linked = r#"(module (rec (type $A (struct)) (type $F (func (result i32))))
      (import-source "library.watt" "value" (func $x (type $F)))
      (global $g (ref $F) (ref.func $x))
      (func (export "main") (result i32) global.get $g call_ref $F))"#;
    p.put("entry.watt", linked);
    let linked_args = ["run", "entry.watt", "--wasm-profile", "gc"];
    assert_eq!(operator(&p, &linked_args, 0, &[]), "42\n");
    p.put(
        "entry.watt",
        &linked.replace("(struct)", "(struct (field i32))"),
    );
    let error = operator(&p, &linked_args, 2, &[]);
    assert!(
        error.contains("type") && !error.contains("execution failed"),
        "{error}"
    );

    let scalar = include_str!("../examples/hello.wat");
    p.put("ordinary.wat", scalar);
    assert_eq!(p.cli(&["run", "ordinary.wat"], 0), "42\n");
    assert!(p.cli(&run, 2).contains("gc is not authorized"));
    assert_eq!(p.read("prior.wasm"), b"existing product");
    p.cli(&["build", "tree.watt", "-o", "prior.wasm"], 0);
    p.cli(&["check", "prior.wasm"], 0);
    assert!(p
        .cli(&["run", "prior.wasm"], 2)
        .contains("GC is not supported"));
    assert_eq!(p.read("tree.watt"), source.as_bytes());
    assert!(!p.0.join("cache").exists());
}

#[cfg(target_os = "linux")]
#[test]
fn gc_operator_rejects_bad_sources_before_execution_and_keeps_authority_local() {
    let p = Project::new("gc-source-denials");
    let run = ["run", "case.wat", "--wasm-profile", "gc"];
    for (text, reason) in [
        ("(module (type $S (struct (field i32))) (func i64.const 42 struct.new $S drop))","type mismatch"),
        ("(module (type $S (struct (field i32))) (func (param (ref $S)) local.get 0 i32.const 1 struct.set $S 0))","immutable"),
        ("(module (type $A (array i32)) (func (param (ref $A)) local.get 0 i32.const 0 i32.const 1 array.set $A))","immutable"),
        ("(module (type $A (array (ref i31))) (func ref.null i31 array.new_fixed $A 1 drop))","type mismatch"),
    ] {
        p.put("case.wat",text);
        let diagnostic = operator(&p,&run,2,&[]);
        assert!(diagnostic.contains(reason) && !diagnostic.contains("execution failed"),"{diagnostic}");
        assert_eq!(p.read("case.wat"),text.as_bytes());
    }
    for option in ["--wasi", "--root", "--disk", "--allow-git", "-o"] {
        let denied = operator(
            &p,
            &["run", "missing.wat", "--wasm-profile", "gc", option],
            2,
            &[],
        );
        assert!(denied.contains("pure native run"), "{denied}");
    }
    assert!(p
        .cli(&["run", "missing.wat", "--wasm-profile", "gc"], 2)
        .contains("gc is not authorized"));
    p.put(
        "case.wat",
        r#"(module (func (export "main") (result i32) i32.const 42 ref.i31 i31.get_s))"#,
    );
    assert_eq!(operator(&p, &run, 0, &[]), "42\n");
    assert!(!p.0.join("cache").exists());
}
