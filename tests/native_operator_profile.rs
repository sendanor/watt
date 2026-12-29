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
    for key in ["WATT_RUN_FUEL", "WATT_MEMORY_BYTES", "WATT_TABLE_ELEMENTS"] {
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
