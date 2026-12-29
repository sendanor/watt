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
