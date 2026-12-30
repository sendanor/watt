//! Exercise ordinary reference types through the public compiler and pure host.
mod common;
use common::Project;
use std::process::Command;

const DISPATCH: &str = include_str!("references/dispatch.wat");

#[test]
fn reference_tables_work_from_text_and_binary_and_keep_scalar_boundaries() {
    let p = Project::new("reference-types");
    let build = ["build", "entry.wat", "-o", "entry.wasm"];
    for source in [
        include_str!("references/inline.wat"),
        include_str!("references/transfer.wat"),
        include_str!("references/extern.wat"),
        include_str!("../examples/compat/segments.wat"),
        DISPATCH,
    ] {
        p.put("entry.wat", source);
        p.cli(&["check", "entry.wat"], 0);
        p.cli(&build, 0);
        let clean = p.read("entry.wasm");
        assert_eq!(p.cli(&["run", "entry.wasm"], 0), "42\n");
        let signature = r#"(func (export "main") (result i32)"#;
        let with_test =
            source.replace(signature, &format!("{signature} (test (args) (expect 42))"));
        p.put("entry.wat", &with_test);
        assert!(p.cli(&["test", "entry.wat"], 0).contains("PASS test_main"));
        p.cli(&build, 0);
        assert_eq!(p.read("entry.wasm"), clean);
    }
    for name in ["null_call", "wrong_type", "outside"] {
        let log = p.cli(&["run", "entry.wasm", "--invoke", name], 2);
        assert!(log.contains("execution failed"), "{name} {log}");
    }

    // Neither reference type grants the pure host any imports.
    for source in [
        include_str!("references/imports.wat"),
        r#"(module (import "state" "dispatch" (table 1 funcref))
      (func (export "main") (result i32) table.size 0))"#,
    ] {
        p.put("entry.wat", source);
        p.cli(&["check", "entry.wat"], 0);
        p.cli(&build, 0);
        let error = p.cli(&["run", "entry.wasm"], 2);
        assert!(error.contains("import"), "{error}");
    }

    for ty in ["funcref", "externref"] {
        p.put(
            "invalid.wat",
            &format!(
                r#"(module (func (export "id") (param {ty}) (result {ty})
          (test (args 0) (expect 0)) local.get 0))"#
            ),
        );
        let error = p.cli(
            &["test", "invalid.wat", "--emit-wasm", "-o", "suite.wasm"],
            2,
        );
        assert!(error.contains("tests require numeric types"), "{error}");
        assert!(!p.0.join("suite.wasm").exists());
    }
}

#[test]
fn invalid_references_preserve_outputs_and_point_to_the_operation() {
    let p = Project::new("reference-errors");
    let build = ["build", "case.wat", "-o", "saved.wasm"];
    p.put("case.wat", DISPATCH);
    p.cli(&build, 0);
    let prior = p.read("saved.wasm");
    for invalid in include_str!("references/invalid.txt").lines() {
        p.put("case.wat", invalid);
        assert!(!p.cli(&build, 2).is_empty(), "{invalid}");
        assert_eq!(p.read("saved.wasm"), prior, "{invalid}");
    }
    let prefix = "(module\r\n  (table 1 externref)\r\n  (func (; λ🚀 ;) i32.const 0 ";
    let bad = format!("{prefix}table.get 1 drop))");
    p.put("case.wat", &bad);
    let query: serde_json::Value = serde_json::from_str(&p.cli(&["query", "case.wat"], 0)).unwrap();
    let issue = &query["diagnostics"][0];
    assert_eq!(issue["code"], "INVALID_SOURCE");
    assert_eq!(issue["span"]["start"], prefix.len(), "{issue}");
    assert_eq!(issue["span"]["line"], 3);
    assert_eq!(
        issue["span"]["column"],
        prefix.lines().last().unwrap().chars().count() + 1
    );
    p.put("case.wat", &bad.replace("table.get 1", "table.get 0"));
    p.cli(&["check", "case.wat"], 0);

    // Keep the validator's count limit distinct from the host store limit.
    let prefix = format!(
        r#"(module (import "state" "first" (table 0 funcref)){}"#,
        "(table 0 funcref)".repeat(99)
    );
    p.put("case.wat", &format!("{prefix})"));
    p.cli(&["check", "case.wat"], 0);
    p.put("case.wat", &format!("{prefix}(table 0 externref))"));
    let error = p.cli(&build, 2);
    assert!(
        error.contains(&format!("near byte {}:", prefix.len())),
        "{error}"
    );
    assert_eq!(p.read("saved.wasm"), prior);
}

#[test]
fn imported_table_limit_marks_the_inner_descriptor_and_preserves_output() {
    let p = Project::new("reference-import-count");
    let build = ["build", "tables.wat", "-o", "saved.wasm"];
    // The pinned validator counts tables across individual imports. Include
    // a different import kind so the table index is not the import ordinal.
    let mut prefix = String::from("(module\r\n  (import \"env\" \"f\" (func))\r\n");
    for i in 0..100 {
        prefix.push_str(&format!(
            "  (import \"env\" \"t{i}\" (table 0 funcref))\r\n"
        ));
    }
    p.put("tables.wat", &format!("{prefix})"));
    p.cli(&build, 0);
    let saved = p.read("saved.wasm");

    prefix.push_str("  (import \"env\" \"λ\" ");
    p.put("tables.wat", &format!("{prefix}(table 0 externref)))"));
    let error = p.cli(&build, 2);
    assert!(
        error.contains("tables count exceeds limit of 100"),
        "{error}"
    );
    assert!(
        error.contains(&format!("near byte {}:", prefix.len())),
        "{error}"
    );
    assert_eq!(p.read("saved.wasm"), saved);
}

#[test]
fn reference_storage_keeps_other_proposals_disabled() {
    let p = Project::new("reference-profile");
    p.put("input.wat", include_str!("references/extern.wat"));
    let build = ["build", "input.wat", "-o", "saved.wasm"];
    p.cli(&build, 0);
    let prior = p.read("saved.wasm");
    let profile = |path, status| {
        p.cli(
            &[
                "profile",
                path,
                "--no-sampling",
                "--json",
                "--report",
                "saved.json",
            ],
            status,
        )
    };
    let report: serde_json::Value = serde_json::from_str(&profile("saved.wasm", 0)).unwrap();
    assert_eq!(report["results"], serde_json::json!([42]));
    let saved = p.read("saved.json");

    // Each control is valid with the full decoder. Test both input paths
    // and the independent engine used to profile precompiled binaries.
    for source in include_str!("references/disabled.txt").lines() {
        let bytes = wat::parse_str(source).unwrap();
        wasmparser::validate(&bytes).unwrap();
        p.put("input.wat", source);
        std::fs::write(p.0.join("denied.wasm"), bytes).unwrap();
        p.cli(&build, 0);
        assert_ne!(p.read("saved.wasm"), prior);
        p.cli(&["check", "saved.wasm"], 0);
        for path in ["denied.wasm", "saved.wasm", "input.wat"] {
            let err = p.cli(&["run", path], 2);
            assert!(
                err.contains("is not supported by the Wasmtime runtime"),
                "{err}"
            );
        }
        profile("denied.wasm", 2);
        assert_eq!(p.read("saved.json"), saved);
    }
}

#[test]
fn linked_references_keep_private_declarations_and_contract_guards() {
    let p = Project::new("linked-references");
    // The export is the only declaration of the referenced function.
    // Linking removes it. A reference must still invoke the guard, while
    // element zero must still initialize the entry's own first slot.
    p.put(
        "provider.watt",
        r#"(module
      (func $double (export "double") (param $n i32) (result i32)
        (requires (i32.gt_s (local.get $n) (i32.const 0))) local.get $n i32.const 2 i32.mul)
      (func (export "get") (result funcref) ref.func $double))"#,
    );
    let source = r#"(module
      (import-source "provider.watt" "get" (func $get (result funcref)))
      (table 2 funcref)
      (elem $seed func $two)
      (func $two (result i32) i32.const 2)
      (func (export "main") (result i32) (test (args) (expect 42))
        i32.const 0 i32.const 0 i32.const 1 table.init $seed
        elem.drop $seed
        i32.const 1 call $get table.set 0
        i32.const 0 call_indirect (result i32)
        i32.const 20 i32.const 1 call_indirect (param i32) (result i32)
        i32.add))"#;
    let build = ["build", "entry.watt", "-o", "entry.wasm"];
    p.put("entry.watt", source);
    p.cli(&build, 0);
    let original = p.read("entry.wasm");
    assert_eq!(p.cli(&["run", "entry.wasm"], 0), "42\n");
    assert!(p
        .cli(&["test", "entry.watt", "--coverage"], 0)
        .contains("PASS test_main"));
    let hidden = p.cli(&["run", "entry.wasm", "--invoke", "double"], 2);
    assert!(
        hidden.contains("failed to find function export"),
        "{hidden}"
    );
    // The consumer must itself type-check, so check the mismatch with a
    // second use which accepts either kind of nullable reference.
    p.put(
        "entry.watt",
        r#"(module
      (import-source "provider.watt" "get" (func $get (result externref)))
      (func (export "main") (result i32) call $get ref.is_null))"#,
    );
    assert!(p.cli(&build, 2).contains("import-source"));
    assert_eq!(p.read("entry.wasm"), original);
    p.put("entry.watt", &source.replace("i32.const 20", "i32.const 0"));
    assert!(p.cli(&["run", "entry.watt"], 2).contains("unreachable"));
}

#[test]
fn table_effects_cover_reads_writes_and_all_indirect_targets() {
    let p = Project::new("reference-effects");
    let build = ["build", "effects.watt", "-o", "target.wasm"];
    for (op, effect) in [
        ("i32.const 0 table.get 1 drop", "table.read"),
        ("table.size 1 drop", "table.read"),
        ("i32.const 0 ref.null func table.set 1", "table.write"),
        ("ref.null func i32.const 1 table.grow 1 drop", "table.write"),
        (
            "i32.const 0 ref.null func i32.const 1 table.fill 1",
            "table.write",
        ),
    ] {
        let source = format!(
            r#"(module (table 1 funcref) (table 1 funcref)
          (func $inner {op})
          (func (export "probe") (effects {effect}) call $inner))"#
        );
        p.put("effects.watt", &source);
        p.cli(&build, 0);
        let original = p.read("target.wasm");
        p.put("effects.watt", &source.replace(effect, ""));
        let error = p.cli(&build, 2);
        assert!(
            error.contains(&format!("UNDECLARED_EFFECT probe: {effect}")),
            "{error}"
        );
        assert_eq!(p.read("target.wasm"), original);
    }
    let indirect = r#"(module (import "device" "flush" (func))
      (table 1 funcref) (table 1 funcref)
      (func (export "probe") (effects table.read indirect host.device.flush)
        i32.const 0 call_indirect 1))"#;
    p.put("effects.watt", indirect);
    p.cli(&build, 0);
    p.put("effects.watt", &indirect.replace(" host.device.flush", ""));
    assert!(p
        .cli(&build, 2)
        .contains("UNDECLARED_EFFECT probe: host.device.flush"));
}

#[test]
fn table_immediates_do_not_add_profile_sites_or_memory_growth() {
    let p = Project::new("reference-profile-counts");
    p.put(
        "counts.wat",
        r#"(module (table 1 funcref) (table 1 42 funcref)
      (func (export "main") (result i32)
        ref.null func i32.const 41 table.grow 1 drop
        i32.const 0 ref.null func i32.const 42 table.fill 1
        table.size 1))"#,
    );
    p.cli(&["build", "counts.wat", "-o", "counts.wasm"], 0);
    let bytes = p.read("counts.wasm");
    let output = p.cli(&["profile", "counts.wasm", "--no-sampling", "--json"], 0);
    let report: serde_json::Value = serde_json::from_str(&output).unwrap();
    assert_eq!(report["results"], serde_json::json!([42]));
    assert_eq!(report["instructions"], 9);
    assert_eq!(report["sites"].as_array().unwrap().len(), 9);
    assert_eq!(report["growth_bytes"], 0);
    assert_eq!(p.read("counts.wasm"), bytes);
}

#[test]
fn table_grants_apply_at_initialization_and_growth() {
    let p = Project::new("reference-grant");
    p.put("entry.wat", DISPATCH);
    p.cli(&["build", "entry.wat", "-o", "entry.wasm"], 0);
    for (limit, code, stdout) in [("2", 2, ""), ("3", 0, "-1\n"), ("4", 0, "3\n")] {
        let result = Command::new(env!("CARGO_BIN_EXE_watt"))
            .current_dir(&p.0)
            .args(["run", "entry.wasm", "--invoke", "grow"])
            .env("WATT_TABLE_ELEMENTS", limit)
            .output()
            .unwrap();
        let log = String::from_utf8_lossy(&result.stderr);
        assert_eq!(result.status.code(), Some(code), "{log}");
        assert_eq!(result.stdout, stdout.as_bytes());
        if code == 2 {
            assert!(log.contains("table"), "{log}");
        }
    }
    // A module may validate even if instantiation would exceed the store's
    // existing two-table limit. The element grant does not change this cap.
    p.put(
        "three.wat",
        r#"(module (table 1 funcref) (table 1 funcref) (table 1 funcref)
      (func (export "main") (result i32) table.size 2))"#,
    );
    p.cli(&["check", "three.wat"], 0);
    let error = p.cli(&["run", "three.wat"], 2);
    assert!(error.contains("table"), "{error}");
}

#[test]
fn gc_build_preserves_recursive_import_identity_and_effect_denials() {
    let p = Project::new("gc-recursive-target");
    let build = ["build", "main.wat", "--no-cache", "-o", "saved.wasm"];
    let library = r#"(module
        (rec (type $S (struct (field (mut i32)))) (type $F (func (result (ref $S)))))
        (func (export "new") (type $F) i32.const 42 struct.new $S))"#;
    let entry = r#"(module
        (type $Other (array i32))
        (rec (type $S (struct (field (mut i32)))) (type $F (func (result (ref $S)))))
        (import-source "lib.wat" "new" (func $new (type $F)))
        (import "device" "read" (func (param (ref null $S))))
        (func $boot unreachable) (start $boot)
        (func (export "main") (result i32) call $new struct.get $S 0))"#;
    p.put("lib.wat", library);
    p.put("main.wat", entry);
    p.cli(&build, 0);
    let bytes = p.read("saved.wasm");
    wasmparser::validate(&bytes).unwrap();
    let mut imports = Vec::new();
    for item in wasmparser::Parser::new(0).parse_all(&bytes) {
        if let wasmparser::Payload::ImportSection(section) = item.unwrap() {
            for item in section {
                let import = item.unwrap();
                imports.push((import.module, import.name));
            }
        }
    }
    assert_eq!(imports, [("device", "read")]);
    let denied = p.cli(&["run", "saved.wasm"], 2);
    assert!(denied.contains("GC is not supported"), "{denied}");
    p.put("main.wat", &entry.replace("(mut i32)", "i32"));
    let error = p.cli(&build, 2);
    assert!(
        error.contains(r#"import-source "lib.wat" "new": incompatible signature for "new""#),
        "{error}"
    );
    assert_eq!(p.read("saved.wasm"), bytes);

    // Every declared effect bound must account for the whole linked graph.
    p.put(
        "lib.wat",
        r#"(module (func (export "f") i32.const 1 ref.i31 drop))"#,
    );
    for source in [
        r#"(module (import-source "lib.wat" "f" (func $f))
            (func (export "main") (effects) call $f))"#,
        r#"(module (global i31ref (ref.i31 (i32.const 1)))
            (func (export "main") (effects)))"#,
    ] {
        p.put("main.wat", source);
        let error = p.cli(&build, 2);
        assert!(error.contains("GC_EFFECTS_UNSUPPORTED"), "{error}");
        assert_eq!(p.read("saved.wasm"), bytes);
    }
}

#[test]
fn table64_build_keeps_memory32_atomic_bounds_and_checks_each_address() {
    let p = Project::new("table64-addresses");
    let source = r#"(module
        (import "host" "table" (table $wide i64 1 4294967296 funcref))
        (table $small 1 funcref) (memory 1)
        (func i32.const 0 i32.atomic.load offset=4294967295 drop
            i32.const 0 i64.const 0 i32.const 1 table.copy $small $wide))"#;
    let build = ["build", "main.wat", "-o", "tables.wasm"];
    p.put("main.wat", source);
    p.cli(&build, 0);
    let saved = p.read("tables.wasm");
    p.cli(&["check", "tables.wasm"], 0);
    for (from, to, reason) in [
        (
            "4294967295",
            "4294967296",
            "atomic offset out of range for memory32",
        ),
        ("i64.const 0", "i32.const 0", "type mismatch"),
        ("i32.const 1", "i64.const 1", "type mismatch"),
        ("i64 1 4294967296", "i64 2 1", "maximum"),
    ] {
        let invalid = source.replace(from, to);
        p.put("main.wat", &invalid);
        std::fs::write(p.0.join("raw.wasm"), wat::parse_str(&invalid).unwrap()).unwrap();
        for args in [&build[..], &["check", "raw.wasm"]] {
            let error = p.cli(args, 2);
            assert!(error.contains(reason), "{invalid}: {error}");
        }
        assert_eq!(p.read("tables.wasm"), saved);
    }
}
