//! Shared WATT-061 text fixtures, compiled by C0 and run by the native host.
mod common;
use common::Project;
use serde_json::{json, Value};

const CALLS: &str = include_str!("typed-references/calls.wat.txt");
const BUILD: &[&str] = &["build", "calls.wat", "--no-cache", "-o", "calls.wasm"];

#[test]
fn linked_guest_gc_preserves_recursive_identity_and_denies_execution() {
    let p = Project::new("gc-recursive-guest");
    p.put(
        "gc-library.watt",
        include_str!("gc/linked-library.watt.txt"),
    );
    let entry = include_str!("gc/linked-entry.watt.txt");
    p.put("entry.watt", entry);
    let build = ["build", "entry.watt", "--no-cache", "-o", "entry.wasm"];
    p.cli(&build, 0);
    let saved = p.read("entry.wasm");
    wasmparser::Validator::new().validate_all(&saved).unwrap();
    p.cli(&["check", "entry.wasm"], 0);
    let error = p.cli(&["run", "entry.wasm", "--invoke", "main"], 2);
    assert!(error.contains("GC"), "{error}");
    p.put("entry.watt", &entry.replace("(mut $Num)", "$Num"));
    p.cli(&build, 2);
    assert_eq!(p.read("entry.wasm"), saved);
}

#[test]
fn typed_dispatch_matches_direct_and_indirect_calls_and_traps_on_null() {
    let p = Project::new("typed-dispatch");
    p.put("calls.wat", CALLS);
    p.cli(&["check", "calls.wat"], 0);
    p.cli(BUILD, 0);
    let bytes = p.read("calls.wasm");
    for file in ["calls.wat", "calls.wasm"] {
        for name in ["direct", "indirect", "main", "tail"] {
            assert_eq!(p.cli(&["run", file, "--invoke", name], 0), "42\n");
        }
        for name in ["null_call", "null_tail"] {
            let error = p.cli(&["run", file, "--invoke", name], 2);
            assert!(
                error.contains("execution failed") && error.contains("null reference"),
                "{error}"
            );
        }
    }
    p.cli(BUILD, 0);
    assert_eq!(p.read("calls.wasm"), bytes);

    let simple = include_str!("typed-references/ordinary.txt").lines();
    assert_eq!(simple.clone().count(), 3);
    for (source, expected) in simple.zip(["42\n", "42\n", "1\n"]) {
        p.put("calls.wat", source);
        p.cli(BUILD, 0);
        assert_eq!(p.cli(&["run", "calls.wasm"], 0), expected);
    }
}

#[test]
fn tail_reference_calls_reuse_the_frame_and_obey_the_program_budget() {
    let p = Project::new("typed-recursion");
    p.put(
        "calls.wat",
        r#"(module
          (type $Step (func (param i32) (result i32)))
          (func $step (type $Step) (param $n i32) (result i32)
            local.get $n i32.eqz if i32.const 41 return end
            local.get $n i32.const 1 i32.sub ref.func $step return_call_ref $Step)
          (elem declare func $step)
          (func (export "main") (result i32)
            i32.const 20000 call $step i32.const 1 i32.add))"#,
    );
    p.cli(BUILD, 0);
    assert_eq!(p.cli(&["run", "calls.wasm"], 0), "42\n");
    let result = std::process::Command::new(env!("CARGO_BIN_EXE_watt"))
        .current_dir(&p.0)
        .env("WATT_RUN_FUEL", "100")
        .args(["run", "calls.wasm"])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(2));
    assert!(result.stdout.is_empty());
    let error = String::from_utf8(result.stderr).unwrap();
    assert!(
        error.contains("fuel limit 100, set WATT_RUN_FUEL"),
        "{error}"
    );
}

#[test]
fn typed_call_errors_locate_the_operator_and_preserve_the_previous_module() {
    let p = Project::new("typed-call-errors");
    p.put("calls.wat", CALLS);
    p.cli(BUILD, 0);
    let prior = p.read("calls.wasm");
    let cases = include_str!("typed-references/invalid.txt").lines();
    assert_eq!(cases.clone().count(), 4);
    for (source, (token, reason)) in cases.zip([
        ("ref.func", "undeclared function reference"),
        ("call $take", "type mismatch"),
        ("call_ref", "type mismatch"),
        ("return_call_ref", "current function requires result type"),
    ]) {
        p.put("calls.wat", source);
        let query: Value = serde_json::from_str(&p.cli(&["query", "calls.wat"], 0)).unwrap();
        let issue = &query["diagnostics"][0];
        let byte = source.find(token).unwrap();
        assert_eq!(issue["code"], "INVALID_SOURCE", "{issue}");
        assert_eq!(
            issue["span"],
            json!({"start":byte, "end":byte+1, "line":1, "column":byte+1}),
            "{issue}"
        );
        let bytes = wat::parse_str(source).unwrap();
        std::fs::write(p.0.join("invalid.wasm"), bytes).unwrap();
        for error in [
            p.cli(BUILD, 2),
            p.cli(&["check", "calls.wat"], 2),
            p.cli(&["run", "invalid.wasm"], 2),
        ] {
            assert!(error.contains(reason), "{source}: {error}");
        }
        assert_eq!(p.read("calls.wasm"), prior);
    }
    assert_eq!(p.cli(&["run", "calls.wasm"], 0), "42\n");
}

#[test]
fn reference_calls_share_indirect_effects_without_an_implicit_table_read() {
    let p = Project::new("typed-effects");
    for op in ["call_ref", "return_call_ref"] {
        let source = format!(
            r#"(module
          (type $T (func (result i32)))
          (import "device" "flush" (func))
          (global $n i32 (i32.const 42))
          (func $read (type $T) global.get $n)
          (elem declare func $read)
          (func (export "main") (result i32) (effects indirect global.read host.device.flush)
            ref.func $read {op} $T))"#
        );
        p.put("calls.wat", &source);
        p.cli(&["check", "calls.wat"], 0);
        // Even an import absent from the element segment remains in the
        // conservative effect closure. No host capabilities are granted.
        for effect in ["indirect", "global.read", "host.device.flush"] {
            p.put("calls.wat", &source.replace(&format!(" {effect}"), ""));
            let error = p.cli(BUILD, 2);
            assert!(
                error.contains(&format!("UNDECLARED_EFFECT main: {effect}")),
                "{error}"
            );
        }
    }
}

#[test]
fn imported_references_match_by_type_not_local_index() {
    let p = Project::new("typed-imports");
    // The exported target is declared only by its export in the provider.
    // Linking removes that export. The call in the importer uses type 1,
    // which must relocate past both of the provider's original types.
    p.put(
        "lib.watt",
        r#"(module
      (type $reply (func (result i32)))
      (func $answer (export "answer") (type $reply) i32.const 42)
      (func (export "get") (result (ref $reply)) ref.func $answer))"#,
    );
    let source = r#"(module
      (type $unused (func))
      (type $entry (func (result i32)))
      (import-source "lib.watt" "get" (func $get (result (ref $entry))))
      (func (export "main") (result i32) call $get return_call_ref $entry))"#;
    p.put("calls.wat", source);
    p.cli(BUILD, 0);
    let bytes = p.read("calls.wasm");
    assert_eq!(p.cli(&["run", "calls.wasm"], 0), "42\n");
    // The first module-local index is zero on both sides. The unused
    // import still has to fail because its concrete result type differs.
    p.put(
        "calls.wat",
        r#"(module
      (type $different (func (result i64)))
      (import-source "lib.watt" "get" (func (result (ref $different)))))"#,
    );
    let error = p.cli(BUILD, 2);
    assert!(error.contains("incompatible signature"), "{error}");
    assert_eq!(p.read("calls.wasm"), bytes);
}

#[test]
fn type_only_imports_resolve_the_callers_named_and_numbered_reference_types() {
    let p = Project::new("typed-signature-imports");
    p.put(
        "lib.watt",
        r#"(module
          (type $answer (func (result i32)))
          (func $value (export "value") (type $answer) i32.const 42)
          (func (export "get") (result (ref $answer)) ref.func $value))"#,
    );
    // The local module uses index 0 for an incompatible type, then
    // introduces index 1 via the first type-only import.
    let plain = r#"(module
      (type $wrong (func (result i64)))
      (type $entry (func (result i32)))
      (type $Getter (func (result (ref $entry))))
      (func (export "main") (result i32) i32.const 11))"#;
    p.put("calls.wat", plain);
    p.cli(BUILD, 0);
    let original = p.read("calls.wasm");
    let imports = r#"(module
      (type $wrong (func (result i64)))
      (import-source "lib.watt" "value" (type $entry (func (result i32))))
      (import-source "lib.watt" "get" (type $Getter (func (result (ref $entry)))))
      (func (export "main") (result i32) i32.const 11))"#;
    for ty in ["$entry", "1"] {
        p.put(
            "calls.wat",
            &imports.replace("ref $entry", &format!("ref {ty}")),
        );
        p.cli(BUILD, 0);
        assert_eq!(p.read("calls.wasm"), original, "{ty}");
        assert_eq!(p.cli(&["run", "calls.wasm"], 0), "11\n");
    }
    for ty in ["$wrong", "0", "null $entry"] {
        let bad = imports.replace("ref $entry", &format!("ref {ty}"));
        p.put("calls.wat", &bad);
        let error = p.cli(BUILD, 2);
        assert!(error.contains("incompatible signature"), "{error}");
        let query: Value = serde_json::from_str(&p.cli(&["query", "calls.wat"], 0)).unwrap();
        let issue = &query["diagnostics"][0];
        assert_eq!(
            issue["span"]["start"],
            bad.rfind("(import-source").unwrap(),
            "{issue}"
        );
        assert_eq!(p.read("calls.wasm"), original);
    }
}

#[test]
fn typed_profiles_match_source_offsets_and_preserve_reports_on_failure() {
    let p = Project::new("typed-profiles");
    let profile = |path, name, status| {
        p.cli(
            &[
                "profile",
                path,
                "--invoke",
                name,
                "--no-sampling",
                "--json",
                "--report",
                "saved.json",
                "--pprof",
                "saved.pb",
            ],
            status,
        )
    };
    for (source, name, hits) in [
        (CALLS, "tail", 8),
        (include_str!("typed-references/profile.wat.txt"), "main", 22),
    ] {
        p.put("calls.wat", source);
        p.cli(BUILD, 0);
        let original = p.read("calls.wasm");
        let text: Value = serde_json::from_str(&profile("calls.wat", name, 0)).unwrap();
        let binary: Value = serde_json::from_str(&profile("calls.wasm", name, 0)).unwrap();
        assert_eq!(text["wasm_sha256"], binary["wasm_sha256"]);
        let counts = |report: &Value| {
            assert_eq!(report["results"], json!([42]));
            assert_eq!(report["instructions"], hits);
            report["sites"]
                .as_array()
                .unwrap()
                .iter()
                .map(|site| {
                    (
                        site["offset"].as_u64().unwrap(),
                        site["hits"].as_u64().unwrap(),
                    )
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(counts(&text), counts(&binary));
        assert_eq!(p.read("calls.wasm"), original);
    }
    let saved = p.read("saved.json");
    let pprof = p.read("saved.pb");
    p.put("calls.wat", CALLS);
    p.cli(BUILD, 0);
    for name in ["null_call", "null_tail"] {
        let error = profile("calls.wasm", name, 2);
        assert!(error.contains("null reference"), "{error}");
        assert_eq!(p.read("saved.json"), saved);
        assert_eq!(p.read("saved.pb"), pprof);
    }
}

#[test]
fn gc_source_entries_and_libraries_build_without_granting_execution() {
    let p = Project::new("gc-source-build");
    let recursive = include_str!("gc/tree.wat.txt");
    p.put("lib.watt", recursive);
    for source in [
        recursive,
        r#"(module (import-source "lib.watt" "nullable" (func $f (result i32)))
          (func (export "nullable") (result i32) call $f))"#,
    ] {
        p.put("calls.wat", source);
        p.cli(BUILD, 0);
        p.cli(&["check", "calls.wasm"], 0);
        let error = p.cli(&["run", "calls.wasm", "--invoke", "nullable"], 2);
        assert!(error.contains("GC"), "{error}");
    }

    // A type-only dependency is checked in isolation. Its GC definitions
    // must not leak into a target that needs only the scalar signature.
    let entry = r#"(module
        (import-source "lib.watt" "nullable" (type $F (func (result i32))))
        (func (export "main") (type $F) i32.const 42))"#;
    p.put("calls.wat", entry);
    p.cli(BUILD, 0);
    let previous = p.read("calls.wasm");
    assert_eq!(p.cli(&["run", "calls.wasm"], 0), "42\n");
    p.put("lib.watt", &recursive.replace("(mut i32)", "i32"));
    p.cli(BUILD, 2);
    assert_eq!(p.read("calls.wasm"), previous);
}
