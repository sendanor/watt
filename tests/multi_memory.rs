//! WATT-063. Exercise the C0 text and precompiled paths on the shared fixtures.
mod common;
use common::Project;
use serde_json::{json, Value};
use std::process::Command;

const PAGE: usize = 65536;
const PAIR: &str = include_str!("multi-memory/pair.wat.txt");
const BUILD: &[&str] = &["build", "entry.wat", "-o", "entry.wasm"];

fn granted(p: &Project, args: &[&str], bytes: usize, code: i32) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_watt"))
        .current_dir(&p.0)
        .env_remove("WATT_BUILD_CACHE_DIR")
        .env_remove("WATT_TEST_CACHE_DIR")
        .env("WATT_MEMORY_BYTES", bytes.to_string())
        .args(args)
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(code), "{args:?}: {error}");
    if code != 0 {
        assert!(output.stdout.is_empty());
        return error.into_owned();
    }
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn memory_zero_stays_canonical_and_selected_indices_survive_reencoding() {
    let p = Project::new("memory-selection");
    let mut modules = vec![];
    for source in [
        include_str!("multi-memory/scalar.wat.txt"),
        include_str!("multi-memory/zero.wat.txt"),
        include_str!("multi-memory/vectors.wat.txt"),
        PAIR,
    ] {
        p.put("entry.wat", source);
        p.cli(BUILD, 0);
        modules.push(p.read("entry.wasm"));
        assert_eq!(p.cli(&["run", "entry.wasm"], 0), "42\n");
    }
    assert_eq!(modules[0], modules[1]);
    let trap = p.cli(&["run", "entry.wasm", "--invoke", "badSource"], 2);
    assert!(trap.contains("out of bounds"), "{trap}");

    let entry = r#"(func (export "main") (result i32)"#;
    p.put(
        "entry.wat",
        &PAIR.replace(entry, &format!("{entry} (test (args) (expect 42))")),
    );
    assert!(p
        .cli(&["test", "entry.wat", "--coverage"], 0)
        .contains("PASS test_main"));
    p.cli(BUILD, 0);
    assert_eq!(p.read("entry.wasm"), modules[3]);
}

#[test]
fn imported_and_defined_memories_do_not_create_bindings_in_the_pure_host() {
    let p = Project::new("memory-imports");
    for source in [
        r#"(module (import "state" "m" (memory 1)) (memory 1))"#,
        include_str!("multi-memory/imported.wat.txt"),
        include_str!("multi-memory/accounting/aliases.wat.txt"),
    ] {
        p.put("entry.wat", source);
        p.cli(BUILD, 0);
        p.cli(&["check", "entry.wasm"], 0);
        let error = p.cli(&["run", "entry.wasm"], 2);
        assert!(error.contains("import"), "{error}");
    }

    // Only the explicit byte grant constrains these small allocations.
    p.put(
        "entry.wat",
        r#"(module (memory 0) (memory 0) (memory 1)
      (func (export "main") (result i32) memory.size 2))"#,
    );
    assert_eq!(granted(&p, &["run", "entry.wat"], PAGE, 0), "1\n");

    // Include a native import in the validator's 100-memory boundary.
    let prefix = format!(
        r#"(module (import "env" "first" (memory 0)){}"#,
        "(memory 0)".repeat(99)
    );
    p.put("entry.wat", &format!("{prefix})"));
    p.cli(&["check", "entry.wat"], 0);
    p.put("entry.wat", &format!("{prefix}(memory 0))"));
    let error = p.cli(BUILD, 2);
    assert!(
        error.contains(&format!("near byte {}:", prefix.len())),
        "{error}"
    );
}

#[test]
fn selected_memory_errors_locate_the_operand_or_operation_before_writing() {
    let p = Project::new("memory-errors");
    p.put("entry.wat", PAIR);
    p.cli(BUILD, 0);
    let prior = p.read("entry.wasm");
    for (source, token) in [
        (include_str!("multi-memory/bad-zero.wat.txt"), "memory.size"),
        (include_str!("multi-memory/bad-index.wat.txt"), "i32.load"),
        (
            include_str!("multi-memory/bad-source.wat.txt"),
            "memory.copy",
        ),
        (
            include_str!("multi-memory/bad-destination.wat.txt"),
            "memory.copy",
        ),
        (include_str!("multi-memory/bad-segment.wat.txt"), "(data"),
        (
            include_str!("multi-memory/bad-import.wat.txt"),
            "1))\n  (memory",
        ),
        (
            include_str!("multi-memory/bad-align.wat.txt"),
            "i32.store16",
        ),
        (
            include_str!("multi-memory/bad-lane.wat.txt"),
            "v128.store8_lane",
        ),
    ] {
        let start = source.find(token).unwrap();
        p.put("entry.wat", source);
        let error = p.cli(BUILD, 2);
        assert!(error.contains(&format!("near byte {start}:")), "{error}");
        let query: Value = serde_json::from_str(&p.cli(&["query", "entry.wat"], 0)).unwrap();
        assert_eq!(query["diagnostics"][0]["span"]["start"], start, "{query}");
        assert_eq!(p.read("entry.wasm"), prior);
    }
}

#[test]
fn program_and_submitted_suite_share_the_grant_but_exports_are_free() {
    let p = Project::new("memory-budget");
    p.put(
        "entry.wat",
        r#"(module
      (memory $left (export "one") (export "again") 1 1)
      (memory $right 1 3)
      (func (export "main") (result i32)
        i32.const 1 memory.grow $left drop
        i32.const 2 memory.grow $right drop
        i32.const 1 memory.grow $right))"#,
    );
    p.cli(BUILD, 0);
    let run = ["run", "entry.wasm"];
    assert!(granted(&p, &run, 2 * PAGE - 1, 2).contains("memory"));
    assert_eq!(granted(&p, &run, 3 * PAGE - 1, 0), "-1\n");
    // Neither the failed maximum check nor the failed two-page request
    // consumes the last page needed by the final grow.
    assert_eq!(granted(&p, &run, 3 * PAGE, 0), "1\n");

    p.put(
        "suite.wat",
        r#"(module
      (import "target" "main" (func $main (result i32)))
      (memory 1)
      (func (export "test_shared") (result i32) call $main i32.const -1 i32.eq))"#,
    );
    p.cli(&["build", "suite.wat", "-o", "suite.wasm"], 0);
    let pair = ["test", "suite.wasm", "--target", "entry.wasm"];
    assert!(granted(&p, &pair, 3 * PAGE - 1, 2).contains("memory"));
    assert!(granted(&p, &pair, 3 * PAGE, 0).contains("PASS test_shared"));
}

#[test]
fn source_and_binary_profiles_charge_the_selected_memory_only() {
    let p = Project::new("memory-growth");
    p.put(
        "entry.wat",
        include_str!("multi-memory/accounting/profile-grow.wat.txt"),
    );
    p.cli(BUILD, 0);
    for input in ["entry.wat", "entry.wasm"] {
        let args = [
            "profile",
            input,
            "--no-sampling",
            "--iterations",
            "2",
            "--json",
        ];
        for (limit, results, pages) in [
            (3 * PAGE, json!([1, -1]), 1),
            (3 * PAGE - 1, json!([-1, -1]), 0),
        ] {
            let report: Value = serde_json::from_str(&granted(&p, &args, limit, 0)).unwrap();
            assert_eq!(report["results"], results);
            assert_eq!(report["growth_bytes"], pages * PAGE);
            assert_eq!(report["instructions"], 4);
            assert_eq!(report["sites"][1]["growth_pages"], pages);
        }
    }
    p.put(
        "entry.wat",
        include_str!("multi-memory/accounting/profile-access.wat.txt"),
    );
    p.cli(BUILD, 0);
    for input in ["entry.wat", "entry.wasm"] {
        let args = [
            "profile",
            input,
            "--invoke",
            "lane",
            "--no-sampling",
            "--json",
        ];
        let report: Value = serde_json::from_str(&granted(&p, &args, 2 * PAGE, 0)).unwrap();
        assert_eq!(report["results"], json!([42]));
        assert_eq!(report["instructions"], 5);
        assert_eq!(report["sites"].as_array().unwrap().len(), 10);
    }
}

#[test]
fn cross_memory_copies_require_both_effects() {
    let p = Project::new("memory-effects");
    let source = r#"(module (memory 1) (memory $other 1)
      (func $copy i32.const 0 i32.const 0 i32.const 1 memory.copy $other 0)
      (func (export "probe") (effects memory.read memory.write) call $copy))"#;
    p.put("entry.wat", source);
    p.cli(BUILD, 0);
    let saved = p.read("entry.wasm");
    for effect in ["memory.read", "memory.write"] {
        p.put("entry.wat", &source.replace(effect, ""));
        let error = p.cli(BUILD, 2);
        assert!(
            error.contains(&format!("UNDECLARED_EFFECT probe: {effect}")),
            "{error}"
        );
        assert_eq!(p.read("entry.wasm"), saved);
    }
}
