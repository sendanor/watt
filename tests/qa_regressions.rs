mod common;
use common::Project;
use std::fs;

#[test]
fn contract_parameter_names_must_not_decode_to_an_empty_string() {
    let p = Project::new("empty-contract-name");
    let source = r#"(module (func (export "f") (param $"x" i32) (effects)))"#;
    p.put("input.watt", source);
    let args = ["build", "input.watt", "-o", "out.wasm", "--no-cache"];
    p.cli(&args, 0);
    let prior = p.read("out.wasm");
    p.put("input.watt", &source.replace(r#"$"x""#, r#"$"""#));
    let error = p.cli(&args, 2);
    assert!(error.contains("invalid contract parameter"), "{error}");
    assert_eq!(p.read("out.wasm"), prior);
}

#[test]
fn module_assertions_keep_their_source_sites_and_emit_no_instructions() {
    let p = Project::new("module-assert-sites");
    let build = ["build", "guard.watt", "--no-cache", "-o", "guard.wasm"];
    let body = r#"(func (export "main") (result i32) i32.const 42)"#;
    p.put("guard.watt", &format!("(module {body})"));
    p.cli(&build, 0);
    let bare = p.read("guard.wasm");
    let prefix = format!("(module (assert (i32.const 1))\r\n  {body}\r\n  (; Δ 🍒 ;) ");
    let guard = |condition: &str| format!("{prefix}(assert {condition}))");
    p.put("guard.watt", &guard("(i32.const 1)"));
    p.cli(&build, 0);
    assert_eq!(p.read("guard.wasm"), bare);

    // A failure in the checker itself has no synthetic source coordinate.
    let limited = std::process::Command::new(env!("CARGO_BIN_EXE_watt"))
        .current_dir(&p.0)
        .env("WATT_COMPILER_FUEL", "1")
        .args(build)
        .output()
        .unwrap();
    assert_eq!(limited.status.code(), Some(2));
    let error = String::from_utf8_lossy(&limited.stderr);
    assert!(
        error.contains("fuel limit 1, set WATT_COMPILER_FUEL"),
        "{error}"
    );
    assert_eq!(p.read("guard.wasm"), bare);

    p.put("guard.watt", &guard("(i32.const 0)"));
    let error = p.cli(&build, 2);
    assert!(error.contains("ASSERT_FALSE"), "{error}");
    assert!(
        error.contains(&format!("near byte {}", prefix.len())),
        "{error}"
    );
    assert_eq!(p.read("guard.wasm"), bare);

    // Between the guest's 128-level scanner limit and the seed's 256.
    // An unlocated capacity error belongs to the last assertion here.
    let deep = format!(
        "{}(i32.const 1){}",
        "(i32.eqz ".repeat(130),
        ")".repeat(130)
    );
    p.put("guard.watt", &guard(&deep));
    let report: serde_json::Value =
        serde_json::from_str(&p.cli(&["query", "guard.watt"], 0)).unwrap();
    let issue = &report["diagnostics"][0];
    assert_eq!(issue["code"], "INVALID_SOURCE");
    assert!(
        issue["message"]
            .as_str()
            .unwrap()
            .contains("capacity exceeded"),
        "{issue}"
    );
    assert_eq!(issue["span"]["start"], prefix.len());
}

#[test]
fn memory_immediates_do_not_rewrite_test_literals_or_diagnostics() {
    let p = Project::new("memarg-literals");
    let build = ["build", "load.watt", "--no-cache", "-o", "load.wasm"];
    let source = r#"(module (memory 1)
      (data (i32.const 16) "\2a\00\00\00")
      (func (export "main") (result i32)
        (test (args) (expect 42))
        i32.const 0 i32.load offset=16 align=2))"#;
    p.put("load.watt", source);
    p.cli(&build, 0);
    let saved = p.read("load.wasm");
    for operands in ["offset=1_6 align=0x0_2", "offset=0x1_0 align=0_2"] {
        p.put("load.watt", &source.replace("offset=16 align=2", operands));
        p.cli(&build, 0);
        assert_eq!(p.read("load.wasm"), saved);
    }
    assert_eq!(p.cli(&["run", "load.wasm"], 0), "42\n");
    for operand in ["offset=+16", "offset=0x+10", "offset=1__6", "offset=0x1_g"] {
        p.put("load.watt", &source.replace("offset=16", operand));
        let error = p.cli(&build, 2);
        assert!(error.contains(&format!("i32.load {operand}")), "{error}");
        assert_eq!(p.read("load.wasm"), saved);
    }
    // The test annotation is erased before the seed normalizes memargs.
    p.put(
        "load.watt",
        &source.replace("expect 42", "expect offset=4_2"),
    );
    assert!(p.cli(&build, 2).contains("invalid expectation"));
    assert_eq!(p.read("load.wasm"), saved);
}

#[test]
fn erased_macro_and_test_names_must_be_valid_identifiers() {
    let p = Project::new("erased-name-errors");
    let source = r#"(module ;; 🌊
      (macro $answer (result i32) i32.const 42)
      (func (export "main") (result i32)
        (test $"o\6b" (args) (expect 42)) ($answer)))"#;
    p.put("main.watt", source);
    assert!(p
        .cli(&["test", "main.watt"], 0)
        .contains("PASS test_main@ok"));
    for (name, kind) in [("$answer", "macro"), (r#"$"o\6b""#, "test")] {
        for bad in ["$", r#"$"""#, r#"$"\ff""#] {
            let text = source.replace(name, bad);
            p.put("main.watt", &text);
            let error = p.cli(&["check", "main.watt"], 2);
            let at = source.find(name).unwrap();
            assert!(
                error.contains(&format!("invalid {kind} name near byte {at}")),
                "{error}"
            );
        }
    }
}

#[test]
fn start_and_element_indices_cannot_capture_private_helpers() {
    let p = Project::new("private-index-uses");
    // The table offset 2 is legal even though function index 2 is private.
    let source = r#"(module ;; λ
      (macro $init nop)
      (func ($init))
      (func (export "main") (result i32) i32.const 7)
      (start 0)
      (table 4 funcref)
      (elem (i32.const 2) func 0 1))"#;
    let build = ["build", "table.watt", "-o", "table.wasm"];
    p.put("table.watt", source);
    p.cli(&build, 0);
    let saved = p.read("table.wasm");
    assert_eq!(p.cli(&["run", "table.wasm"], 0), "7\n");
    for (from, to) in [
        ("start 0", "start 2"),
        ("func 0 1", "func 0 2"),
        ("($init)", "call 0x0_2"),
    ] {
        let text = source.replace(from, to);
        let at = text.find(to).unwrap() + to.rfind(' ').unwrap() + 1;
        p.put("table.watt", &text);
        let error = p.cli(&build, 2);
        assert!(
            error.contains(&format!("cannot select a generated helper near byte {at}")),
            "{error}"
        );
        assert_eq!(p.read("table.wasm"), saved);
    }
}

#[test]
fn benchmark_extraction_reports_an_unreadable_source_import_at_the_declaration() {
    let p = Project::new("bench-import-token");
    p.put(
        "suite.watt",
        include_str!("../examples/measure/square-bench.watt"),
    );
    let emit = [
        "bench",
        "square.watt",
        "--suite",
        "suite.watt",
        "--emit-wasm",
        "-o",
        "h.wasm",
    ];
    p.put(
        "square.watt",
        include_str!("../examples/measure/square.watt"),
    );
    p.cli(&emit, 0);
    let saved = p.read("h.wasm");
    // Before overwriting an existing harness, inspect the target's dependencies.
    p.put(
        "square.watt",
        "(module ;; π\r\n  (import-source \"\\ff\" \"square\" (func)))",
    );
    let error = p.cli(&emit, 2);
    assert!(error.contains("2:3: invalid import-source path"), "{error}");
    assert_eq!(p.read("h.wasm"), saved);
}

#[test]
fn implicit_indirect_call_types_skip_earlier_index_only_uses() {
    let p = Project::new("indirect-type-operand");
    let source = "(module (type $main (func)) (table 1 funcref)
      (func (type $main) unreachable call_indirect (type 1)
        call_indirect (param i32)))";
    p.put("calls.wat", source);
    p.cli(&["check", "calls.wat"], 0);
    p.put("calls.wat", &source.replace("param i32", "param v128"));
    p.cli(&["check", "calls.wat"], 0);
    p.put("calls.wat", &source.replace("param i32", "param externref"));
    p.cli(&["check", "calls.wat"], 0);
    let bad = source.replace("param i32", "param (ref null (shared any))");
    p.put("calls.wat", &bad);
    let error = p.cli(&["check", "calls.wat"], 2);
    assert!(
        error.contains(&format!(
            "near byte {}:",
            bad.find("(ref null (shared any))").unwrap()
        )),
        "{error}"
    );
}

#[test]
fn unsupported_or_opaque_bodies_remain_validation_errors() {
    let p = Project::new("opaque-validation");
    // A binary () -> () function containing nop has no text instruction
    // sites. Replacing nop with drop underflows its initially empty stack.
    let binary = r#"(module binary "\00asm\01\00\00\00" "\01\04\01\60\00\00"
      "\03\02\01\00" "\0a\05\01\03\00\01\0b")"#;
    p.put("input.wat", binary);
    p.cli(&["check", "input.wat"], 0);
    // Tags introduce an implicit type without a corresponding function
    // signature or block, whether or not a function section exists.
    for valid in [
        "(module (tag (param v128)))",
        "(module (func) (tag (param v128)))",
    ] {
        p.put("input.wat", valid);
        p.cli(&["check", "input.wat"], 0);
    }
    for bad in [
        binary.replace(r"\01\0b", r"\1a\0b"),
        "(module (tag (param v128) (result i32)))".to_owned(),
        "(module (func) (tag (param v128) (result i32)))".to_owned(),
    ] {
        p.put("input.wat", &bad);
        let error = p.cli(&["check", "input.wat"], 2);
        assert!(
            error.contains("invalid WebAssembly or unsupported C0 feature"),
            "{error}"
        );
    }
}

#[test]
fn profile_from_a_sibling_directory_resolves_sites_and_preserves_saved_reports() {
    let workspace = Project::new("profile-sibling-root");
    let source = include_str!("../examples/hello.wat");
    workspace.put("src/hello.wat", source);
    let p = Project(workspace.0.join("reports"));
    fs::create_dir_all(&p.0).unwrap();
    let profile = |input: &str, output: &str, status| {
        p.cli(
            &[
                "profile",
                input,
                "--root",
                "../src",
                "--no-sampling",
                "--report",
                "stats.json",
                "--pprof",
                output,
                "--json",
            ],
            status,
        )
    };
    let log = profile("../src/hello.wat", "counts.pb", 0);
    let saved = p.read("stats.json");
    let report: serde_json::Value = serde_json::from_slice(&saved).unwrap();
    assert_eq!(
        report,
        serde_json::from_str::<serde_json::Value>(&log).unwrap()
    );
    assert_eq!(report["results"], serde_json::json!([42]));
    let file = report["sites"][0]["file"].as_str().unwrap();
    assert_eq!(file.replace('\\', "/"), "../src/hello.wat");
    assert_eq!(p.read(file), source.as_bytes());
    let counts = p.read("counts.pb");
    assert!(counts
        .windows(file.len())
        .any(|part| part == file.as_bytes()));

    // A start trap would fire during instantiation if the profiler ran it.
    let binary = wat::parse_str(
        r#"(module (func $init unreachable) (start $init)
          (func (export "main") (result i32) i32.const 42))"#,
    )
    .unwrap();
    fs::write(workspace.0.join("src/start.wasm"), binary).unwrap();
    let error = profile("../src/start.wasm", "counts.pb", 2);
    assert!(
        error.contains("profile disallows start functions"),
        "{error}"
    );
    assert_eq!(p.read("stats.json"), saved);
    assert_eq!(p.read("counts.pb"), counts);

    // A full destination passes preflight and fails on the actual pprof write.
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::{symlink, FileTypeExt};
        assert!(fs::metadata("/dev/full")
            .unwrap()
            .file_type()
            .is_char_device());
        symlink("/dev/full", p.0.join("full.pb")).unwrap();
        p.put("stats.json", "previous report");
        let error = profile("../src/hello.wat", "full.pb", 2);
        assert!(error.contains("write full.pb"), "{error}");
        assert_eq!(p.read("stats.json"), b"previous report");
    }
}

#[test]
fn suite_extraction_requires_an_export_even_when_the_private_signature_matches() {
    let p = Project::new("merged-no-exports");
    p.put("math.watt", include_str!("../examples/agent/math.watt"));
    p.put("checks.watt", include_str!("../examples/agent/checks.watt"));
    let emit = [
        "test",
        "math.watt",
        "--suite",
        "checks.watt",
        "--emit-wasm",
        "-o",
        "suite.wasm",
        "--report",
        "cases.json",
    ];
    p.cli(&emit, 0);
    let suite = p.read("suite.wasm");
    let report = p.read("cases.json");
    let log = p.cli(&["test", "suite.wasm", "--target", "math.watt"], 0);
    assert_eq!(log.matches("PASS test_add").count(), 2, "{log}");

    for source in [
        "(module (func $add (param i32 i32) (result i32) local.get 0 local.get 1 i32.add))",
        "(module)",
    ] {
        p.put("math.watt", source);
        let error = p.cli(&emit, 2);
        assert!(error.contains("missing binding target.add"), "{error}");
        assert_eq!(p.read("suite.wasm"), suite);
        assert_eq!(p.read("cases.json"), report);
    }
}

#[test]
fn saved_suite_rejects_non_object_policies_before_reporting_a_pass() {
    use wasm_encoder::{CustomSection, Section};

    let p = Project::new("suite-policy-shape");
    let code =
        wat::parse_str(r#"(module (func (export "test_ok") (result i32) i32.const 1))"#).unwrap();
    fs::write(p.0.join("target.wasm"), wat::parse_str("(module)").unwrap()).unwrap();
    let run = |policy: &serde_json::Value, status| {
        let mut suite = code.clone();
        let data = serde_json::to_vec(policy).unwrap();
        CustomSection {
            name: "watt.tests.v1".into(),
            data: data.as_slice().into(),
        }
        .append_to(&mut suite);
        fs::write(p.0.join("suite.wasm"), suite).unwrap();
        p.cli(
            &[
                "test",
                "suite.wasm",
                "--target",
                "target.wasm",
                "--report",
                "result.json",
            ],
            status,
        )
    };
    let valid = serde_json::json!({"traps": {}, "samples": {}, "effects": {}, "minimum": null});
    assert!(run(&valid, 0).contains("PASS test_ok (1)"));
    let report = p.read("result.json");
    for key in ["effects", "traps", "samples"] {
        let mut policy = valid.clone();
        policy[key] = serde_json::json!([]);
        let error = run(&policy, 2);
        assert!(
            error.contains("a suite policy map with unique names"),
            "{key}: {error}"
        );
        assert!(!error.contains("PASS test_ok"), "{error}");
        assert_eq!(p.read("result.json"), report);
    }
}

#[test]
fn contract_parameter_names_must_be_unique_after_decoding() {
    let p = Project::new("unique-contract-inputs");
    let suite = |params: &str| {
        format!(
            ";; π\r\n(interface $Api (func $diff {params} (result i32)
          (requires (i32.eq (local.get 0) (i32.const 5)))))
         (test-suite $Checks (target $Api) (test $diff (args 5 4) (expect 1)))"
        )
    };
    let emit = ["test", "diff.watt", "--emit-wasm", "-o", "suite.wasm"];
    for params in ["(param i32 i32)", "(param $a i32) (param $A i32)"] {
        p.put("diff.watt", &suite(params));
        p.cli(&emit, 0);
    }
    let previous = p.read("suite.wasm");
    for second in ["$a", r#"$"\61""#] {
        let text = suite(&format!("(param $a i32) (param {second} i32)"));
        let byte = text.rfind(second).unwrap();
        p.put("diff.watt", &text);
        for args in [&["check", "diff.watt"][..], &emit[..]] {
            let err = p.cli(args, 2);
            assert!(err.contains("duplicate contract parameter"), "{err}");
            assert!(err.contains(&format!("near byte {byte}")), "{err}");
        }
        assert_eq!(p.read("suite.wasm"), previous);
    }
}

#[test]
fn property_diagnostics_mark_the_rejected_generator() {
    let p = Project::new("property-diagnostic");
    let run = |args: &[&str], code| {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_watt"))
            .current_dir(&p.0)
            .env("WATT_TEST_CASES", "8")
            .env_remove("WATT_TEST_CACHE_DIR")
            .env_remove("WATT_BUILD_CACHE_DIR")
            .args(args)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(code), "{args:?}: {out:?}");
        if code == 0 {
            out.stdout
        } else {
            out.stderr
        }
    };
    let emit = ["test", "sample.watt", "--emit-wasm", "-o", "suite.wasm"];
    for (open, close) in [
        ("(module (func $id (export \"id\")", "local.get $v))"),
        (
            "(interface $Api (func $id",
            ")) (test-suite $Checks (target $Api))",
        ),
    ] {
        let source = format!(
            "{open} (param $v i32) (result i32)\r\n\
             (requires (i32.ge_s (local.get $v) (i32.const 0)))\r\n\
             (property $first (seed 11) (cases 1) (range 1 1) (oracle (local.get $v)))\r\n\
             (; 🌊 ;) (property $next (seed 7) (cases 2) (range 0 0) (oracle (local.get $v)))\r\n\
             {close}"
        );
        p.put("sample.watt", &source);
        let original = run(&emit, 0);
        assert!(original.is_empty());
        let suite = p.read("suite.wasm");
        for (from, to, reason) in [
            ("cases 2", "cases 9", "test limit exceeded"),
            // Each property fits separately, but the second exceeds the total.
            ("cases 2", "cases 8", "test limit exceeded"),
            ("i32.ge_s", "i32.gt_s", "unsatisfiable constraints"),
            (
                "(range 0 0) (oracle (local.get $v))",
                "(range 0 0) (oracle (i32.div_s (i32.const 1) (local.get $v)))",
                "predicate trapped",
            ),
        ] {
            let bad = source.replace(from, to);
            let start = bad.find("(property $next").unwrap();
            p.put("sample.watt", &bad);
            let json = run(&["query", "sample.watt"], 0);
            let report: serde_json::Value = serde_json::from_slice(&json).unwrap();
            let issue = &report["diagnostics"][0];
            assert_eq!(issue["code"], "INVALID_SOURCE");
            assert!(
                issue["message"].as_str().unwrap().contains(reason),
                "{issue}"
            );
            assert_eq!(
                issue["span"],
                serde_json::json!({
                    "line": 4, "column": 9, "start": start, "end": start + 1
                }),
                "{issue}"
            );
            let err = run(&emit, 2);
            assert!(String::from_utf8_lossy(&err).contains(reason));
            assert_eq!(p.read("suite.wasm"), suite);
        }
    }
}

#[test]
fn generated_cases_use_decoded_property_names() {
    let p = Project::new("property-names");
    let property = "(property NAME (seed 42) (cases 2) (range 0 10) (oracle (local.get $x)))";
    let source = |properties: &str| {
        format!(
            "(interface $Math (func $id (param $x i32) (result i32) {properties}))
             (test-suite $Checks (target $Math))"
        )
    };
    let args = [
        "test",
        "suite.watt",
        "--emit-wasm",
        "-o",
        "suite.wasm",
        "--report",
        "cases.json",
    ];
    let mut baseline = None;
    for spelling in ["$identity", r#"$"identity""#, r#"$"i\64entity""#] {
        p.put("suite.watt", &source(&property.replace("NAME", spelling)));
        p.cli(&args, 0);
        let report: serde_json::Value = serde_json::from_slice(&p.read("cases.json")).unwrap();
        let cases = report["tests"].as_array().unwrap();
        assert_eq!(cases.len(), 2);
        for (index, case) in cases.iter().enumerate() {
            assert_eq!(case["id"], format!("test_id@identity-{index}"));
            assert_eq!(case["generated"]["property"], "identity");
        }
        let suite = p.read("suite.wasm");
        assert_eq!(baseline.get_or_insert_with(|| suite.clone()), &suite);
    }

    let duplicate = format!(
        "{} {}",
        property.replace("NAME", "$identity"),
        property.replace("NAME", r#"$"i\64entity""#),
    );
    p.put("suite.watt", &source(&duplicate));
    let old_report = p.read("cases.json");
    assert!(p.cli(&args, 2).contains("duplicate case identity"));
    assert_eq!(p.read("suite.wasm"), baseline.unwrap());
    assert_eq!(p.read("cases.json"), old_report);
}

#[test]
fn contract_inputs_use_wat_names_and_keep_result_reserved() {
    let p = Project::new("contract-bindings");
    let plain = r#"(module
      (func (export "diff") (param $a i32) (param $b i32) (result i32)
        (requires (i32.gt_s (local.get $a) (local.get $b)))
        (ensures (i32.eq (local.get $result) (i32.sub (local.get $a) (local.get $b))))
        (test $known (args 31 7) (expect 24))
        (i32.sub (local.get 0) (local.get 1))))"#;
    let build = ["build", "diff.watt", "-o", "diff.wasm"];
    p.put("diff.watt", plain);
    p.cli(&build, 0);
    let original = p.read("diff.wasm");
    for text in [
        plain.replace("param $b", r#"param $"\62""#),
        plain.replace("get $a", r#"get $"\61""#),
        plain.replace("$result", r#"$"res\75lt""#),
        plain
            .replace("get $a", "get 0x0")
            .replace("get $b", "get 0_1"),
    ] {
        p.put("diff.watt", &text);
        p.cli(&build, 0);
        assert_eq!(p.read("diff.wasm"), original);
        assert!(p
            .cli(&["test", "diff.watt"], 0)
            .contains("PASS test_diff@known"));
    }
    for name in ["$result", r#"$"result""#, r#"$"resu\6ct""#] {
        p.put("diff.watt", &plain.replace("$a", name));
        assert!(p.cli(&build, 2).contains("reserved contract name $result"));
        assert_eq!(p.read("diff.wasm"), original);
    }
    // The result binding is visible only to the postcondition.
    p.put(
        "diff.watt",
        &plain.replacen("get $a", r#"get $"\72esult""#, 1),
    );
    assert!(p.cli(&build, 2).contains("unknown contract input"));
    assert_eq!(p.read("diff.wasm"), original);
}

#[test]
fn missing_output_paths_never_consume_the_next_flag() {
    let p = Project::new("output-flag-operands");
    let cli =
        |line: &str, status| p.cli(&line.split_ascii_whitespace().collect::<Vec<_>>(), status);
    p.put(
        "square.watt",
        include_str!("../examples/measure/square.watt"),
    );
    p.put(
        "identity.watt",
        include_str!("../examples/proof/inline.watt"),
    );
    p.put(
        "probe.wat",
        r#"(module (func (export "main") (result i32) i32.const 45)
                   (func (export "--json") (result i32) i32.const 83))"#,
    );
    let files = [
        "--json",
        "--coverage",
        "--no-cache",
        "kept.wasm",
        "kept.json",
    ];
    for name in files {
        p.put(name, "prior");
    }
    cli("build square.watt -o impl.wasm", 0);
    cli("test square.watt --emit-wasm -o checks.wasm", 0);
    // Losing --coverage would turn this rejection into a passing test.
    let saved = cli("test checks.wasm --target impl.wasm --coverage", 2);
    assert!(saved.contains("coverage unavailable"), "{saved}");

    for line in [
        "build square.watt -o --no-cache",
        "build square.watt -o --json",
        "prove identity.watt -o --json --report kept.json",
        "verify identity.watt --report --json",
        "build identity.watt --require-verified -o kept.wasm --report --json",
        "test square.watt --emit-wasm -o --coverage",
        "test square.watt --report --coverage",
        "test square.watt --emit-wasm -o kept.wasm --report --no-cache",
        "test checks.wasm --target impl.wasm --report --coverage",
        "bench square.watt --emit-wasm -o --json",
        "bench square.watt --report --json",
        "profile probe.wat --report --json",
        "profile probe.wat --report kept.json --pprof --json",
    ] {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_watt"))
            .current_dir(&p.0)
            .env_remove("WATT_TEST_CACHE_DIR")
            .env_remove("WATT_BUILD_CACHE_DIR")
            .args(line.split_ascii_whitespace())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{line}: {out:?}");
        assert!(
            out.stdout.is_empty() && !out.stderr.is_empty(),
            "{line}: {out:?}"
        );
        for name in files {
            assert_eq!(p.read(name), b"prior", "{line}: {name}");
        }
    }

    // An explicit relative path selects the file. --invoke takes the literal export name.
    cli("build square.watt -o ./--no-cache", 0);
    assert_eq!(p.read("--no-cache"), p.read("impl.wasm"));
    cli("prove identity.watt -o ./--json", 0);
    cli("verify identity.watt --certificate ./--json", 0);
    cli("bench square.watt --emit-wasm -o expected.wasm", 0);
    cli("bench square.watt --emit-wasm -o ./--json", 0);
    assert_eq!(p.read("--json"), p.read("expected.wasm"));
    let json = cli("profile probe.wat --no-sampling --invoke --json --json", 0);
    let doc: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(doc["export"], "--json");
    assert_eq!(doc["results"], serde_json::json!([83]));
    cli("test square.watt --report ./--coverage --coverage", 0);
    let report: serde_json::Value = serde_json::from_slice(&p.read("--coverage")).unwrap();
    assert_eq!(report["run"]["coverage"]["passed"], true);
}

#[cfg(unix)]
#[test]
fn suite_and_report_reject_aliases_before_the_destination_exists() {
    let args = [
        "test",
        "--emit-wasm",
        "square.watt",
        "-o",
        "suite.wasm",
        "--report",
        "report.json",
    ];
    let source = include_str!("../examples/square/square.watt");
    let control = Project::new("separate-outputs");
    control.put("square.watt", source);
    control.cli(&args, 0);
    control.cli(&["check", "suite.wasm"], 0);
    let report: serde_json::Value = serde_json::from_slice(&control.read("report.json")).unwrap();
    assert!(report["suite_sha256"].is_string());

    // Both paths initially look absent. The suite write would make the
    // second path resolve to the same file and the JSON would replace it.
    for (target, aliases) in [
        ("suite.wasm", &["report.json"][..]),
        ("report.json", &["suite.wasm"]),
        ("shared", &["suite.wasm", "report.json"]),
    ] {
        let p = Project::new("aliased-outputs");
        p.put("square.watt", source);
        for alias in aliases {
            std::os::unix::fs::symlink(target, p.0.join(alias)).unwrap();
        }
        p.cli(&args, 2);
        assert!(!p.0.join(target).try_exists().unwrap());
        for alias in aliases {
            assert_eq!(
                fs::read_link(p.0.join(alias)).unwrap(),
                std::path::Path::new(target)
            );
        }
    }
}

#[test]
fn protect_every_source_and_reject_duplicate_values() {
    let p = Project::new("source-outputs");
    let source = include_str!("../examples/link/src/main.watt");
    p.put("src/main.watt", source);
    let lib = include_str!("../examples/link/lib/math.watt");
    p.put("lib/math.watt", lib);
    p.put(
        "entry.watt",
        r#"(module (import-source "src/main.watt" "main" (func $f (result i32))))"#,
    );
    p.put(
        "types.watt",
        r#"(module (import-source "src/main.watt" "main" (type $T (func (result i32)))))"#,
    );
    p.cli(&["check", "types.watt"], 0);
    for args in [
        &["build", "entry.watt", "-o", "lib/math.watt"][..],
        &["build", "types.watt", "-o", "lib/math.watt"],
        &["prove", "src/main.watt", "-o", "lib/math.watt"],
        &["test", "src/main.watt", "--report", "lib/math.watt"],
        &["profile", "src/main.watt", "--report", "lib/math.watt"],
    ] {
        assert!(p.cli(args, 2).contains("refusing to overwrite input"));
        assert_eq!(p.read("lib/math.watt"), lib.as_bytes());
    }
    #[cfg(unix)]
    {
        fs::hard_link(p.0.join("src/main.watt"), p.0.join("alias.wasm")).unwrap();
        assert!(p
            .cli(&["build", "src/main.watt", "-o", "alias.wasm"], 2)
            .contains("hard link"));
        assert_eq!(p.read("src/main.watt"), source.as_bytes());
    }
    for args in [
        &["build", "entry.watt", "-o", "x", "-o", "y"][..],
        &[
            "run",
            "src/main.watt",
            "--invoke",
            "broken",
            "--invoke",
            "main",
        ],
        &["check", "src/main.watt", "--root", ".", "--root", "."],
        &[
            "test",
            "src/main.watt",
            "--report",
            "first",
            "--report",
            "second",
        ],
    ] {
        assert!(p.cli(args, 2).contains("duplicate argument"));
    }
    p.put("out.wasm", "old");
    p.cli(&["build", "src/main.watt", "-o", "out.wasm"], 0);
    assert_eq!(p.cli(&["run", "out.wasm"], 0), "8\n");
}

#[test]
fn helpers_are_private_and_nested_calls_resolve() {
    let p = Project::new("generated-helpers");
    let nested = r#"(module
      (macro $two (result i32) ($id ($id ($one))))
      (macro $id (param $x i32) (result i32) local.get $x)
      (macro $one (result i32) i32.const 1)
      (func (export "main") (result i32) ($two)))"#;
    p.put("nested.watt", nested);
    assert_eq!(p.cli(&["run", "nested.watt"], 0), "1\n");
    for (source, index) in [
        (nested, "0x1"),
        (include_str!("../examples/source/pipeline.watt"), "4"),
    ] {
        let text = source.rsplit_once(')').unwrap().0;
        p.put(
            "bad.watt",
            &format!(r#"{text} (export "hidden" (func {index})))"#),
        );
        assert!(p
            .cli(&["check", "bad.watt"], 2)
            .contains("generated helper"));
    }
}

#[test]
fn check_scopes_standalone_sources_before_reading_them() {
    let p = Project::new("check-suite-root");
    let cases = "(interface $Api (func $id (param i32) (result i32)))
        (test-suite $Checks (target $Api) (test $id (args 5) (expect 5)))";
    for (name, text) in [
        ("cases.watt", cases),
        (
            "bench.watt",
            include_str!("../examples/measure/square-bench.watt"),
        ),
        ("entry.watt", "(module)"),
    ] {
        let local = format!("src/{name}");
        let other = format!("src-copy/{name}");
        p.put(&local, text);
        p.put(&other, text);
        p.cli(&["check", "--root", "src", &local], 0);
        p.cli(&["check", &other, "--root", "src"], 2);
    }
    for root in ["missing", "src/entry.watt", "src/cases.watt"] {
        p.cli(&["check", "src/cases.watt", "--root", root], 2);
    }
    // A decoding failure here would mean that check opened the file before
    // deciding whether it was allowed to inspect the source.
    fs::write(p.0.join("src-copy/bad.watt"), [0xff]).unwrap();
    let err = p.cli(&["check", "--root", "src", "src-copy/bad.watt"], 2);
    assert!(
        !err.contains("UTF-8") && (err.contains("workspace") || err.contains("root")),
        "{err}"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        symlink("cases.watt", p.0.join("src/inside.watt")).unwrap();
        symlink("../src-copy/cases.watt", p.0.join("src/outside.watt")).unwrap();
        p.cli(&["check", "--root", "src", "src/inside.watt"], 0);
        p.cli(&["check", "--root", "src", "src/outside.watt"], 2);
    }
}

#[test]
fn test_scopes_source_inputs_even_without_an_existing_output() {
    let p = Project::new("test-entry-scope");
    let cases = "(interface $Api (func $id (param i32) (result i32)))
        (test-suite $Checks (target $Api) (test $id (args 5) (expect 5)))";
    p.put(
        "src/id.watt",
        r#"(module (func (export "id") (param i32) (result i32) local.get 0))"#,
    );
    p.put("src/cases.watt", cases);
    p.put("src-copy/cases.watt", cases);
    fs::write(p.0.join("src-copy/bad.watt"), [0xff]).unwrap();
    let emit = |file: &str, status| {
        p.cli(
            &[
                "test",
                file,
                "--root",
                "src",
                "--emit-wasm",
                "-o",
                "suite.wasm",
            ],
            status,
        )
    };
    let run = |file: &str, target: &str, status| {
        p.cli(&["test", file, "--root", "src", "--target", target], status)
    };

    emit("src-copy/cases.watt", 2);
    assert!(!p.0.join("suite.wasm").exists());
    p.put("suite.wasm", "original");
    emit("src-copy/cases.watt", 2);
    assert_eq!(p.read("suite.wasm"), b"original");
    for err in [
        run("src-copy/cases.watt", "src/id.watt", 2),
        run("src-copy/bad.watt", "src/id.watt", 2),
        run("src/cases.watt", "src-copy/bad.watt", 2),
    ] {
        assert!(!err.contains("UTF-8") && err.contains("workspace"), "{err}");
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("../src-copy/cases.watt", p.0.join("src/alias.watt")).unwrap();
        run("src/alias.watt", "src/id.watt", 2);
    }

    // Only the source paths are scoped. Reuse the two binaries from outside src.
    run("src/cases.watt", "src/id.watt", 0);
    emit("src/cases.watt", 0);
    p.cli(
        &["build", "src/id.watt", "--root", "src", "-o", "id.wasm"],
        0,
    );
    assert!(run("suite.wasm", "id.wasm", 0).contains("PASS test_id"));
}

#[test]
fn suite_limits_and_names_are_checked_before_writing() {
    let p = Project::new("runner-limits");
    let tests = (0..1025)
        .map(|i| format!("(test $t{i} (args) (expect 1))"))
        .collect::<String>();
    for (name, cases) in [
        ("x".to_string(), tests),
        ("x".repeat(510), "(test (args) (expect 1))".into()),
    ] {
        p.put(
            "bad.watt",
            &format!(r#"(module (func (export "{name}") (result i32) {cases} i32.const 1))"#),
        );
        p.cli(&["check", "bad.watt"], 2);
        p.cli(&["test", "bad.watt", "--emit-wasm", "-o", "bad.wasm"], 2);
        assert!(!p.0.join("bad.wasm").exists());
    }
    p.put("good.watt",r#"(module (func (export "a@b") (result i32) (test (args) (expect 1)) i32.const 1) (func (export "a") (result i32) (test $b (args) (expect 1)) i32.const 1))"#);
    let log = p.cli(&["test", "good.watt"], 0);
    assert!(log.contains("test_a%40b") && log.contains("test_a@b"));
    for test in ["(test (args))", "(test (args) (expect))"] {
        p.put("bad.watt", &format!("(module (func {test}))"));
        let err = p.cli(&["check", "bad.watt"], 2);
        assert!(err.contains("number") && err.contains("trap"));
    }
}

#[test]
fn test_labels_use_decoded_identifiers_and_original_spans() {
    let p = Project::new("case-labels");
    let emit = [
        "test",
        "cases.watt",
        "--emit-wasm",
        "-o",
        "suite.wasm",
        "--report",
        "cases.json",
    ];
    for (header, target, tail) in [
        (
            r#"(module (func (export "unit") (param i32) (result i32)"#,
            "",
            "local.get 0))",
        ),
        (
            "(interface $M (func $unit (param i32) (result i32)))\r\n(test-suite $T (target $M)",
            "$unit ",
            ")",
        ),
    ] {
        let mut baseline = None;
        for label in ["$check", r#"$"check""#, r#"$"ch\65ck""#] {
            let case = format!("(test {target}{label} (args 5) (expect 5))");
            let prefix = format!("{header} ;; 🌍\r\n  ");
            p.put("cases.watt", &format!("{prefix}{case} {tail}"));
            p.cli(&emit, 0);
            let report: serde_json::Value = serde_json::from_slice(&p.read("cases.json")).unwrap();
            let test = &report["tests"][0];
            assert_eq!(test["id"], "test_unit@check");
            assert_eq!(test["export"], test["id"]);
            assert_eq!(test["span"]["start"], prefix.len());
            assert_eq!(test["span"]["end"], prefix.len() + case.len());
            let suite = p.read("suite.wasm");
            assert_eq!(baseline.get_or_insert_with(|| suite.clone()), &suite);
        }
        // Different inputs cannot make two spellings of one label distinct.
        let old_report = p.read("cases.json");
        let cases = format!(
            r#"{header} (test {target}$check (args 5) (expect 5)) (test {target}$"ch\65ck" (args 8) (expect 8)) {tail}"#
        );
        p.put("cases.watt", &cases);
        p.cli(&["check", "cases.watt"], 2);
        p.cli(&emit, 2);
        assert_eq!(p.read("suite.wasm"), baseline.unwrap());
        assert_eq!(p.read("cases.json"), old_report);
    }
}

#[test]
fn standalone_members_bind_by_decoded_name_to_the_saved_target() {
    let p = Project::new("suite-identifiers");
    p.put(
        "plain.watt",
        r#"(module (func (export "unit") (param i32) (result i32) local.get 0))"#,
    );
    p.cli(&["build", "plain.watt", "-o", "target.wasm"], 0);
    let plain = "(interface $Meter (func $unit (param i32) (result i32)))\n\
        (test-suite $T (target $Meter) (test $unit $check (args 5) (expect 5)))";
    let emit = ["test", "suite.watt", "--emit-wasm", "-o", "suite.wasm"];
    p.put("suite.watt", plain);
    p.cli(&emit, 0);
    let suite = p.read("suite.wasm");
    for text in [
        plain.replace("target $Meter", r#"target $"M\65ter""#),
        plain.replace("func $unit", r#"func $"un\69t""#),
        plain.replace("test $unit", r#"test $"un\69t""#),
        plain.replace("$unit", r#"$"un\69t""#),
    ] {
        p.put("suite.watt", &text);
        p.cli(&["check", "suite.watt"], 0);
        p.cli(&emit, 0);
        assert_eq!(p.read("suite.wasm"), suite);
    }
    let log = p.cli(&["test", "suite.wasm", "--target", "target.wasm"], 0);
    assert!(log.contains("PASS test_unit@check"));
    for text in [
        plain.replace("test $unit", r#"test $"Un\69t""#),
        plain.replace("target $Meter", r#"target $"m\65ter""#),
        plain.replace(
            "(func $unit",
            r#"(func $"un\69t" (param i32) (result i32)) (func $unit"#,
        ),
    ] {
        p.put("suite.watt", &text);
        p.cli(&emit, 2);
        assert_eq!(p.read("suite.wasm"), suite);
    }
}

#[test]
fn benchmark_members_keep_the_same_target_across_wat_spellings() {
    let p = Project::new("bench-identifiers");
    let plain = include_str!("../examples/measure/square-bench.watt");
    let emit = ["bench", "suite.watt", "--emit-wasm", "-o", "bench.wasm"];
    p.put("suite.watt", plain);
    p.cli(&emit, 0);
    let harness = p.read("bench.wasm");
    for text in [
        plain.replace("interface $Math", r#"interface $"M\61th""#),
        plain.replace("target $Math", r#"target $"Ma\74h""#),
        plain.replace("func $square", r#"func $"s\71uare""#),
        plain.replace("benchmark $square", r#"benchmark $"squ\61re""#),
        plain.replace("$square", r#"$"squ\61re""#),
    ] {
        p.put("suite.watt", &text);
        p.cli(&["check", "suite.watt"], 0);
        p.cli(&emit, 0);
        assert_eq!(p.read("bench.wasm"), harness);
    }
    // Both sides using the same escape used to emit an unbindable harness.
    p.put(
        "square.watt",
        include_str!("../examples/measure/square.watt"),
    );
    p.cli(&["build", "square.watt", "-o", "square.wasm"], 0);
    let log = p.cli(
        &[
            "bench",
            "bench.wasm",
            "--target",
            "square.wasm",
            "--samples",
            "1",
            "--json",
        ],
        0,
    );
    let report: serde_json::Value = serde_json::from_str(&log).unwrap();
    assert_eq!(report["runtime"][0]["result"], 1764);
    assert_eq!(report["runtime"][1]["result"], 1849);
    for text in [
        plain.replace("target $Math", r#"target $"ma\74h""#),
        plain.replace("benchmark $square", r#"benchmark $"Squ\61re""#),
        plain.replace(
            "(func $square",
            r#"(func $"squ\61re" (param i32) (result i32)) (func $square"#,
        ),
    ] {
        p.put("suite.watt", &text);
        p.cli(&emit, 2);
        assert_eq!(p.read("bench.wasm"), harness);
    }
}

#[test]
fn directive_boundaries_and_instrumentation_namespaces() {
    let p = Project::new("probe-names");
    p.put("profile.wat",r#"(module (func $f (export "main") (export "__watt_hits_51") (result i32) (i32.const 5)))"#);
    p.cli(&["profile", "profile.wat", "--no-sampling"], 0);
    p.put("lines.watt",r#"(module (global (export "__watt_coverage_1") i32 (i32.const 0)) (func (export "main") (result i32) (test (args) (expect 1)) i32.const 1))"#);
    assert!(p
        .cli(&["test", "lines.watt", "--coverage"], 0)
        .contains("coverage 1/1"));
    p.put("ordinary.watt", ";; @coveragelines >= 101%\n(module)");
    p.cli(&["check", "ordinary.watt"], 0);
    let suite = include_str!("../examples/contracts/percentage-tests.watt");
    p.put(
        "suite.watt",
        &format!(";; @coverage lines >= 101%\n{suite}"),
    );
    p.cli(&["check", "suite.watt"], 2);
    p.cli(&["lint", "suite.watt"], 1);
}

#[test]
fn suite_and_imports_preserve_user_exports() {
    let p = Project::new("macro-source-edges");
    p.put("macro.watt",r#"(module (import "env" "host" (func $host)) (macro $foo (result i32) i32.const 5) (func $main (result i32) ($foo)) (export "public" (func 0x1)))"#);
    for alias in [
        "(export \"x\" (func 0))",
        "(export \"x\")",
        "(export \"x\" (func))",
    ] {
        p.put(
            "alias.watt",
            &format!("(module (macro $foo) (func $f ($foo)) {alias})"),
        );
        p.cli(
            &["check", "alias.watt"],
            if alias.contains("func 0") { 0 } else { 2 },
        );
    }
    p.put("plain.watt", "(module ;; macro is only a comment\n(func))");
    p.cli(&["check", "plain.watt"], 0);
    p.cli(&["check", "macro.watt"], 0);
    p.put(
        "suite.watt",
        include_str!("../examples/contracts/percentage-tests.watt"),
    );
    p.put("saved.wasm", "old");
    p.cli(
        &["test", "suite.watt", "--emit-wasm", "-o", "saved.wasm"],
        0,
    );
}

#[test]
fn library_is_offline_and_never_clobbers_files() {
    let p = Project::new("library");
    assert_eq!(p.cli(&["library", "orgs"], 0), "watt  Sendanor\n");
    assert_eq!(
        p.cli(&["library", "projects", "watt"], 0),
        "watt/bootstrap\nwatt/examples\n"
    );
    assert_eq!(p.cli(&["library", "projects", "other"], 0), "");
    assert_eq!(
        p.cli(&["library", "projects"], 0),
        p.cli(&["library", "projects", "watt"], 0)
    );
    let list = p.cli(&["library", "list"], 0);
    assert!(list.contains("watt/bootstrap/compiler.watt"));
    assert!(p
        .cli(&["library", "search", "i32.mul"], 0)
        .contains("watt/examples/square/square.watt"));
    let data: serde_json::Value = serde_json::from_str(&p.cli(&["library", "export"], 0)).unwrap();
    let mut paths = std::collections::BTreeSet::new();
    let mut orgs = std::collections::BTreeSet::new();
    for org in data.as_array().unwrap() {
        let id = org["id"].as_str().unwrap();
        assert!(orgs.insert(id.to_ascii_lowercase()));
        assert!(!org["owner"].as_str().unwrap().is_empty());
        let mut projects = std::collections::BTreeSet::new();
        for project in org["projects"].as_array().unwrap() {
            let name = project["id"].as_str().unwrap();
            assert!(projects.insert(name.to_ascii_lowercase()));
            for file in project["files"].as_array().unwrap() {
                let path = file[0].as_str().unwrap();
                let source = file[1].as_str().unwrap();
                assert!(
                    source.contains("@license MIT") && source.contains("@copyright 2026 Sendanor"),
                    "{path}"
                );
                assert!(paths.insert(format!("{id}/{name}/{path}")));
            }
        }
    }
    assert_eq!(
        list.lines().collect::<Vec<_>>(),
        paths.iter().collect::<Vec<_>>()
    );
    for name in [
        "watt",
        "watt/",
        "watt/examples/lin",
        "other/examples",
        "../x",
    ] {
        p.cli(&["library", "install", name], 2);
    }
    p.put("watt/examples/link/src/main.watt", "keep");
    p.cli(&["library", "install", "watt/examples/link"], 2);
    assert_eq!(p.read("watt/examples/link/src/main.watt"), b"keep");
    assert!(!p.0.join("watt/examples/link/lib").exists());
    fs::remove_file(p.0.join("watt/examples/link/src/main.watt")).unwrap();
    p.cli(&["library", "install", "watt/examples/link/"], 0);
    assert_eq!(
        p.cli(&["run", "watt/examples/link/src/main.watt"], 0),
        "8\n"
    );
    p.cli(
        &["library", "install", "watt/examples/square/square.watt"],
        0,
    );
    p.cli(&["library", "show", "bad"], 2);
    p.cli(&["library", "install", "watt/examples/link", "-x"], 2);
    p.cli(&["library", "wrong"], 2);
    p.cli(&["disk", "create", "local"], 0);
    let args = ["library", "install", "watt/bootstrap", "--disk", "local"];
    p.cli(&args, 0);
    p.cli(&args, 2);
    assert_eq!(
        p.cli(&["disk", "cat", "local", "watt/bootstrap/shell.watt"], 0),
        p.cli(&["library", "show", "watt/bootstrap/shell.watt"], 0)
    );
}

#[test]
fn linked_error_names_the_right_source_and_utf8_byte() {
    let p = Project::new("linked-diagnostic");
    let main = r#"(module
  (distinct $Years i32)
  (import-source "a/math.watt" "delay" (func $a (param i32) (result i32)))
  (import-source "b/math.watt" "delay" (func $b (param i32) (result i32)))
  (func (export "probe") (result i32) (i32.add (call $a (i32.const 5)) (call $b (i32.const 6)))))"#;
    p.put("main.watt", main);
    p.put("plain.watt", &main.replace("  (distinct $Years i32)\n", ""));
    let prefix = ";; i64.sub $delay 🌍\n";
    let body = r#"(module
  (func $delay (export "delay") (param $year i32) (result i32)
    (; α ;)(i32.sub (local.get $year) (i32.const 1))))"#;
    let a = format!("{prefix}{body}");
    let b = format!("{prefix}{a}").replace('\n', "\r\n");
    p.put("a/math.watt", &a);
    p.put("b/math.watt", &b);
    let args = ["build", "main.watt", "-o", "result.wasm"];
    p.cli(&args, 0);
    p.cli(&["check", "plain.watt"], 0);
    let previous = p.read("result.wasm");
    for (path, text) in [("a/math.watt", &a), ("b/math.watt", &b)] {
        let start = text.find("i32.sub").unwrap();
        p.put(path, &text.replace("i32.sub", "i64.sub"));
        let err = p.cli(&args, 2).replace('\\', "/");
        assert!(err.contains("TYPE_MISMATCH"), "{err}");
        assert!(
            err.lines()
                .any(|line| line.contains(path) && line.ends_with(&format!("byte {start}"))),
            "{err}"
        );
        assert_eq!(p.read("result.wasm"), previous);
        p.put(path, text);
    }
    let malformed = b.strip_suffix(')').unwrap();
    p.put("b/math.watt", malformed);
    assert_eq!(b.find("(module"), Some(48));
    let mut failures = Vec::new();
    for command in [
        &args[..],
        &["build", "main.watt", "-o", "new.wasm"],
        &["check", "main.watt"],
        &["check", "plain.watt"],
    ] {
        let err = p.cli(command, 2).replace('\\', "/");
        assert_eq!(p.read("result.wasm"), previous);
        assert!(!p.0.join("new.wasm").exists());
        if !err.contains("b/math.watt: 3:1: unclosed parenthesis (bytes [48,49))") {
            failures.push(format!("{command:?}: {err}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));

    // The expansion scanner also parses a file whose comments mention macros.
    p.put("b/math.watt", &malformed.replace("i64.sub", "macro  "));
    let err = p.cli(&["check", "main.watt"], 2).replace('\\', "/");
    assert!(
        err.contains("b/math.watt: 3:1: unclosed parenthesis (bytes [48,49))"),
        "{err}"
    );
}

#[test]
fn shared_cargo_target_refreshes_embedded_tools_on_worktree_switch() {
    use std::fs::{File, FileTimes};
    use std::process::Command;
    use std::time::{Duration, UNIX_EPOCH};

    let p = Project::new("cargo-shared-target");
    let timestamp = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    for (checkout, marker) in [("older", "A"), ("newer", "B")] {
        p.put(
            &format!("{checkout}/Cargo.toml"),
            "[package]\nname = \"watt-fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[build-dependencies]\nwat = { path = \"wat\" }\n",
        );
        p.put(
            &format!("{checkout}/wat/Cargo.toml"),
            "[package]\nname = \"wat\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        );
        // Run the real WATT build script without compiling registry dependencies.
        p.put(
            &format!("{checkout}/wat/src/lib.rs"),
            "pub fn parse_str(source: impl AsRef<str>) -> std::io::Result<Vec<u8>> { Ok(source.as_ref().as_bytes().to_vec()) }",
        );
        p.put(
            &format!("{checkout}/.cargo/config.toml"),
            include_str!("../.cargo/config.toml"),
        );
        p.put(&format!("{checkout}/build.rs"), include_str!("../build.rs"));
        p.put(
            &format!("{checkout}/src/main.rs"),
            "fn main() { print!(\"{}{}\", include_str!(concat!(env!(\"OUT_DIR\"), \"/compiler.wasm\")), include_str!(concat!(env!(\"OUT_DIR\"), \"/source.wasm\"))); }",
        );
        for name in ["bootstrap/compiler.watt", "bootstrap/source.watt"] {
            let path = format!("{checkout}/{name}");
            p.put(&path, marker);
            File::open(p.0.join(path))
                .unwrap()
                .set_times(FileTimes::new().set_modified(timestamp))
                .unwrap();
        }
    }

    let target = p.0.join("target");
    for (checkout, expected) in [("newer", b"BB"), ("older", b"AA"), ("newer", b"BB")] {
        let result = Command::new(env!("CARGO"))
            .current_dir(p.0.join(checkout))
            .args(["build", "--offline", "--quiet", "--target-dir"])
            .arg(&target)
            .env_remove("CARGO_BUILD_BUILD_DIR")
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{checkout}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        let result = Command::new(
            target
                .join("debug")
                .join(format!("watt-fixture{}", std::env::consts::EXE_SUFFIX)),
        )
        .output()
        .unwrap();
        assert!(result.status.success());
        assert_eq!(result.stdout, expected, "{checkout}");
    }
}

#[test]
fn test_result_lines_escape_controls_without_changing_report_identity() {
    let p = Project::new("one-line-per-result");
    let text = r#"(module
      (func (export "id") (param i32) (result i32)
        (test $plain (args 5) (expect 5))
        (test $"a\0ab\0d\09\00\7f\c2\85\e2\80\a8\e2\80\a9§@%" (args 6) (expect 6))
        (local.get 0)))"#;
    for (expected, status, verdict) in [(6, 0, "PASS"), (7, 1, "FAIL")] {
        p.put(
            "id.watt",
            &text.replace("expect 6", &format!("expect {expected}")),
        );
        let output = p.cli(&["test", "id.watt", "--report", "cases.json"], status);
        let report: serde_json::Value = serde_json::from_slice(&p.read("cases.json")).unwrap();
        let identity = "test_id@a\nb\r\t\0\u{7f}\u{85}\u{2028}\u{2029}§%40%25";
        assert_eq!(report["tests"][1]["id"], identity);
        assert_eq!(report["tests"][1]["export"], identity);
        let printed = r"test_id@a\nb\r\t\0\u{7f}\u{85}\u{2028}\u{2029}§%40%25";
        assert_eq!(
            output,
            format!(
                "PASS test_id@plain (1)\n{verdict} {printed} ({})\n",
                1 - status
            )
        );
    }
}

#[test]
fn secondary_exports_preserve_the_implementation_contract() {
    let p = Project::new("secondary-contract");
    p.put(
        "id.watt",
        r#"(module
          (func $id (export "z") (param $v i32) (result i32)
            (requires (i32.gt_s (local.get $v) (i32.const 0)))
            (ensures (i32.eq (local.get $result) (local.get $v)))
            (property $same (seed 11) (cases 1) (range 7 9) (oracle (local.get $v)))
            (local.get $v))
          (export "a" (func $id)))"#,
    );
    let suite = |name: &str, arg: i32, expected: &str| {
        format!(
            "(interface $Api (func ${name} (param i32) (result i32)))
         (test-suite $Checks (target $Api) (test ${name} $probe (args {arg}) (expect {expected})))"
        )
    };
    let merged = [
        "test",
        "id.watt",
        "--suite",
        "tests.watt",
        "--report",
        "cases.json",
    ];
    let external = ["test", "tests.watt", "--impl", "id.watt"];
    let emit = [
        "test",
        "id.watt",
        "--suite",
        "tests.watt",
        "--emit-wasm",
        "-o",
        "suite.wasm",
    ];
    p.put("tests.watt", &suite("z", 5, "5"));
    p.cli(&merged, 0);
    p.cli(&external, 0);
    p.cli(&emit, 0);
    let bytes = p.read("suite.wasm");
    let report = p.read("cases.json");
    let data: serde_json::Value = serde_json::from_slice(&report).unwrap();
    // Only the first export generates the property. The external test keeps its own binding.
    let tests = data["tests"].as_array().unwrap();
    assert_eq!(tests.len(), 2);
    assert_eq!(tests[0]["id"], "test_a@same-0");
    assert_eq!(tests[1]["id"], "test_z@probe");
    p.cli(&["build", "id.watt", "-o", "id.wasm"], 0);
    let replay = p.cli(&["test", "suite.wasm", "--target", "id.wasm"], 0);
    assert!(replay.contains("PASS test_a@same-0 (1)"));
    assert!(replay.contains("PASS test_z@probe (1)"));
    for name in ["a", "z"] {
        for (arg, expected, message) in [
            (0, "(trap unreachable)", "PRECONDITION_FAILED"),
            (5, "6", "contradicts postcondition"),
        ] {
            // An expected trap must not turn a rejected input into a passing test.
            p.put("tests.watt", &suite(name, arg, expected));
            for args in [&merged[..], &external[..], &emit[..]] {
                let err = p.cli(args, 2);
                assert!(err.contains(message), "{err}");
                assert!(err.contains(&format!("test_{name}@probe")), "{err}");
            }
            assert_eq!(p.read("suite.wasm"), bytes);
            assert_eq!(p.read("cases.json"), report);
        }
    }
}

#[test]
fn inline_tests_bind_the_replacement_source_contract_by_export() {
    let p = Project::new("inline-target-alias");
    p.put(
        "target.watt",
        r#"(module
          (func (export "a") (export "z") (param $v i32) (result i32)
            (requires (i32.gt_s (local.get $v) (i32.const 0)))
            (ensures (i32.eq (local.get $result) (local.get $v)))
            local.get $v))"#,
    );
    p.put(
        "relay.watt",
        r#"(module
          (import-source "target.watt" "z" (func $id (param i32) (result i32)))
          (export "a" (func $id)) (export "z" (func $id)))"#,
    );
    let run = |target: &str, name: &str, input: i32, expected: &str, code| {
        p.put(
            "original.watt",
            &format!(
                r#"(module
                  (func (export "{name}") (param i32) (result i32)
                    (test $sample (args {input}) (expect {expected}))
                    (if (i32.eqz (local.get 0)) (then unreachable))
                    local.get 0))"#
            ),
        );
        p.cli(
            &[
                "test",
                "original.watt",
                "--target",
                target,
                "--report",
                "report.json",
            ],
            code,
        )
    };
    for target in ["target.watt", "relay.watt"] {
        for name in ["a", "z"] {
            let id = format!("test_{name}@sample");
            assert!(run(target, name, 5, "5", 0).contains(&format!("PASS {id}")));
            let prior = p.read("report.json");
            for (input, expected, reason) in [
                (0, "(trap unreachable)", "PRECONDITION_FAILED"),
                (5, "6", "contradicts postcondition"),
            ] {
                let err = run(target, name, input, expected, 2);
                assert!(err.contains(reason) && err.contains(&id), "{target}: {err}");
                assert_eq!(p.read("report.json"), prior);
            }
        }
    }
    // A separate function may intentionally trap on zero without a precondition.
    p.put(
        "separate.watt",
        r#"(module
          (func (export "a") (param i32) (result i32)
            (requires (local.get 0)) local.get 0)
          (func (export "z") (param i32) (result i32)
            (if (i32.eqz (local.get 0)) (then unreachable))
            local.get 0))"#,
    );
    assert!(run("separate.watt", "z", 0, "(trap unreachable)", 0).contains("PASS test_z@sample"));
}

#[test]
fn saved_suite_checks_effects_only_for_bound_aliases() {
    let p = Project::new("suite-alias-effects");
    let source = r#"(module
      (func (export "a") (export "z") (param i32) (result i32)
        (effects)
        (test $ok (args 5) (expect 5))
        local.get 0))"#;
    p.put("both.watt", source);
    p.put("one.watt", &source.replace(r#" (export "z")"#, ""));
    p.put(
        "other.watt",
        r#"(module (memory 1)
          (func (export "a") (param i32) (result i32) local.get 0)
          (func (export "z") (param i32) (result i32) i32.const 0 i32.load))"#,
    );
    for name in ["one", "both", "other"] {
        p.cli(
            &[
                "build",
                &format!("{name}.watt"),
                "-o",
                &format!("{name}.wasm"),
            ],
            0,
        );
    }
    // With no external case for z the suite imports only a.
    p.cli(
        &["test", "one.watt", "--emit-wasm", "-o", "one-tests.wasm"],
        0,
    );
    p.cli(&["test", "both.watt", "--emit-wasm", "-o", "tests.wasm"], 0);
    p.cli(&["test", "tests.wasm", "--target", "one.wasm"], 0);
    p.cli(&["test", "tests.wasm", "--target", "other.wasm"], 0);
    assert_eq!(p.read("tests.wasm"), p.read("one-tests.wasm"));
    // Once z is bound, the original effect restriction must follow it.
    p.put(
        "z.watt",
        "(interface $Api (func $z (param i32) (result i32)))
        (test-suite $Checks (target $Api) (test $z (args 0) (expect 0)))",
    );
    p.cli(
        &[
            "test",
            "both.watt",
            "--suite",
            "z.watt",
            "--emit-wasm",
            "-o",
            "tests.wasm",
        ],
        0,
    );
    p.cli(&["test", "tests.wasm", "--target", "both.wasm"], 0);
    let error = p.cli(&["test", "tests.wasm", "--target", "other.wasm"], 2);
    assert!(
        error.contains("UNDECLARED_EFFECT z: memory.read"),
        "{error}"
    );
}

#[test]
fn contracts_follow_source_reexports_without_crossing_slots() {
    let p = Project::new("linked-contract");
    p.put(
        "leaf.watt",
        r#"(module
        (func $id (export "z") (param $v i32) (result i32)
          (requires (i32.gt_s (local.get $v) (i32.const 0)))
          (ensures (i32.eq (local.get $result) (local.get $v)))
          (local.get $v))
        (export "a" (func $id)))"#,
    );
    p.put(
        "mid.watt",
        r#"(module
        (import-source "leaf.watt" "a" (func $imported (param i32) (result i32)))
        (export "mid" (func $imported)))"#,
    );
    p.put(
        "entry.watt",
        r#"(module
        (import-source "mid.watt" "mid" (func $x (param i32) (result i32)))
        (export "via" (func 0))
        (func (export "z") (param i32) (result i32) (local.get 0)))"#,
    );
    let suite = |args: &str| {
        format!(
            "(interface $Api
          (func $via (param i32) (result i32))
          (func $z (param i32) (result i32)))
        (test-suite $Checks (target $Api)
          (test $via $guarded {args})
          (test $z $unrelated (args 0) (expect 0)))"
        )
    };
    let emit = [
        "test",
        "entry.watt",
        "--suite",
        "suite.watt",
        "--emit-wasm",
        "-o",
        "suite.wasm",
    ];
    let run = [
        "test",
        "entry.watt",
        "--suite",
        "suite.watt",
        "--report",
        "cases.json",
    ];
    let external = ["test", "suite.watt", "--impl", "entry.watt"];
    // The local z is independent of the leaf's z, despite the identical spelling.
    p.put("suite.watt", &suite("(args 5) (expect 5)"));
    p.cli(&["build", "entry.watt", "-o", "entry.wasm"], 0);
    p.cli(&run, 0);
    p.cli(&external, 0);
    p.cli(&emit, 0);
    let cases = p.read("cases.json");
    let bytes = p.read("suite.wasm");
    let pass = p.cli(&["test", "suite.wasm", "--target", "entry.wasm"], 0);
    assert!(
        pass.contains("PASS test_via@guarded") && pass.contains("PASS test_z@unrelated"),
        "{pass}"
    );
    for (args, message) in [
        (
            "(args 0) (expect (trap unreachable))",
            "PRECONDITION_FAILED",
        ),
        ("(args 5) (expect 6)", "contradicts postcondition"),
    ] {
        p.put("suite.watt", &suite(args));
        for cmd in [&run[..], &external[..], &emit[..]] {
            let error = p.cli(cmd, 2);
            assert!(
                error.contains(message) && error.contains("test_via@guarded"),
                "{error}"
            );
        }
        assert_eq!(p.read("cases.json"), cases);
        assert_eq!(p.read("suite.wasm"), bytes);
    }
    for (file, export, call) in [
        ("leaf.watt", "a", "(call $x (i32.const 5))"),
        ("mid.watt", "mid", "i32.const 5 call 0"),
    ] {
        let caller = format!(
            r#"(module
          (import-source "{file}" "{export}" (func $x (param i32) (result i32)))
          (func (export "probe") (result i32) {call}))"#
        );
        let build = ["build", "caller.watt", "-o", "probe.wasm"];
        p.put("caller.watt", &caller);
        p.cli(&build, 0);
        let prior = p.read("probe.wasm");
        p.put("caller.watt", &caller.replace("const 5", "const 0"));
        for cmd in [&["check", "caller.watt"][..], &build[..]] {
            let error = p.cli(cmd, 2);
            assert!(error.contains("PRECONDITION_FAILED"), "{error}");
        }
        assert_eq!(p.read("probe.wasm"), prior);
    }
}

#[test]
fn literal_precondition_diagnostic_identifies_the_call_instruction() {
    let p = Project::new("literal-contract-location");
    for instructions in ["(call $id (i32.const VALUE))", "i32.const VALUE call $id"] {
        let template = [
            "(module",
            "  (func $id (export \"id\") (param $v i32) (result i32)",
            "    (requires (i32.gt_s (local.get $v) (i32.const 0)))",
            "    local.get $v)",
            "  (func (export \"probe\") (result i32)",
            &format!("    (; 🌍 ;) {instructions}))"),
        ]
        .join("\r\n");
        let build = ["build", "entry.watt", "-o", "value.wasm"];
        p.put("entry.watt", &template.replace("VALUE", "5"));
        p.cli(&build, 0);
        // A trapping predicate and a false result both identify the call,
        // but only the former should mention the arithmetic failure.
        let division = template.replace(
            "(i32.gt_s (local.get $v) (i32.const 0))",
            "(i32.div_s (i32.const 5) (local.get $v))",
        );
        p.put("entry.watt", &division.replace("VALUE", "5"));
        p.cli(&build, 0);
        let previous = p.read("value.wasm");
        for (src, value, reason) in [
            (&template, "0", "PRECONDITION_FAILED"),
            (&division, "6", "PRECONDITION_FAILED"),
            (&division, "0", "predicate trapped"),
        ] {
            let bad = src.replace("VALUE", value);
            let byte = bad.find("call ").unwrap();
            let column = bad[..byte].rsplit('\n').next().unwrap().chars().count() + 1;
            p.put("entry.watt", &bad);
            let stderr = p.cli(&build, 2);
            assert!(stderr.contains(&format!("6:{column}:")), "{stderr}");
            if reason == "PRECONDITION_FAILED" {
                assert!(
                    stderr.contains(&format!("6:{column}: {reason}")),
                    "{stderr}"
                );
            }
            assert_eq!(p.read("value.wasm"), previous);
            let json = p.cli(&["query", "entry.watt", "--format", "json"], 0);
            let report: serde_json::Value = serde_json::from_str(&json).unwrap();
            let error = &report["diagnostics"][0];
            assert_eq!(
                error["span"],
                serde_json::json!({"line": 6, "column": column, "start": byte, "end": byte + 1})
            );
            for text in [stderr.as_str(), error["message"].as_str().unwrap()] {
                assert!(text.contains(reason), "{text}");
                assert_eq!(
                    text.contains("divide by zero"),
                    reason == "predicate trapped",
                    "{text}"
                );
            }
        }
    }
}

#[test]
fn literal_precondition_message_uses_original_columns_after_a_macro() {
    let p = Project::new("literal-contract-macro-location");
    let source = [
        "(module",
        "  (macro $one (result i32) (i32.const 1))",
        "  (func $id (export \"id\") (param $v i32) (result i32)",
        "    (requires (i32.gt_s (local.get $v) (i32.const 0)))",
        "    local.get $v)",
        "  (func (export \"probe\") (result i32) (; 🌍 ;) (i32.add ($one) (call $id (i32.const 0)))))",
    ]
    .join("\r\n");
    let byte = source.find("call ").unwrap();
    let column = source[..byte].rsplit('\n').next().unwrap().chars().count() + 1;
    let message = format!("6:{column}: PRECONDITION_FAILED");
    p.put("entry.watt", &source);
    let error = p.cli(&["check", "entry.watt"], 2);
    assert!(error.contains(&message), "{error}");
    let out = p.cli(&["query", "entry.watt", "--format", "json"], 0);
    let report: serde_json::Value = serde_json::from_str(&out).unwrap();
    let diagnostic = &report["diagnostics"][0];
    assert!(
        diagnostic["message"].as_str().unwrap().contains(&message),
        "{diagnostic}"
    );
    assert_eq!(
        diagnostic["span"],
        serde_json::json!({"line": 6, "column": column, "start": byte, "end": byte + 1})
    );
    p.put(
        "root.watt",
        "(module (import-source \"entry.watt\" \"probe\" (func (result i32))))",
    );
    let error = p.cli(&["check", "root.watt"], 2);
    assert!(error.contains("import-source \"entry.watt\""), "{error}");
    assert!(error.contains(&message), "{error}");
}

#[test]
fn saved_suite_does_not_require_the_unbound_primary_export() {
    let p = Project::new("suite-unbound-primary");
    p.put(
        "id.watt",
        "(module (func (export \"a\") (export \"z\") (param i32) (result i32)
           (effects) local.get 0))",
    );
    p.put(
        "check.watt",
        "(interface $Api (func $z (param i32) (result i32)))
         (test-suite $Checks (target $Api) (test $z (args 5) (expect 5)))",
    );
    p.put(
        "z.wat",
        "(module (func (export \"z\") (param i32) (result i32) local.get 0))",
    );
    p.put(
        "other.wat",
        "(module (memory 1)
          (func (export \"z\") (param i32) (result i32) local.get 0)
          (func (export \"a\") (param i32) (result i32) i32.const 0 i32.load))",
    );
    p.cli(
        &[
            "test",
            "id.watt",
            "--suite",
            "check.watt",
            "--emit-wasm",
            "-o",
            "suite.wasm",
        ],
        0,
    );
    for name in ["z", "other"] {
        p.cli(&["build", &format!("{name}.wat"), "-o", "target.wasm"], 0);
        let stdout = p.cli(&["test", "suite.wasm", "--target", "target.wasm"], 0);
        assert!(stdout.contains("PASS test_z"), "{stdout}");
    }
}

#[test]
fn pure_library_calls_follow_source_links_without_granting_host_effects() {
    let p = Project::new("source-effects");
    p.put(
        "leaf.watt",
        r#"(module (func (export "id") (param i32) (result i32) local.get 0))"#,
    );
    let library = r#"(module
        (import-source "leaf.watt" "id" (func $id (param i32) (result i32)))
        (func (export "mid") (param $v i32) (result i32)
          (effects)
          (call $id (local.get $v))))"#;
    let entry = r#"(module
        (import-source "mid.watt" "mid" (func $mid (param i32) (result i32)))
        (func (export "probe") (result i32)
          (effects)
          (test $ok (args) (expect 42))
          (call $mid (i32.const 42))))"#;
    p.put("entry.watt", entry);
    p.put("mid.watt", &library.replace("(effects)", ""));
    let build = ["build", "entry.watt", "-o", "entry.wasm"];
    p.cli(&build, 0);
    let production = p.read("entry.wasm");

    // Only the middle function's annotation changes. Its call stays internal.
    p.put("mid.watt", library);
    p.cli(&["check", "mid.watt"], 0);
    p.cli(&["check", "entry.watt"], 0);
    p.cli(&build, 0);
    assert_eq!(p.read("entry.wasm"), production);
    let log = p.cli(&["test", "entry.watt"], 0);
    assert!(log.contains("PASS test_probe@ok (1)"), "{log}");

    // Identical module and function strings on an ordinary import denote a host call.
    p.put("host.watt", &library.replace("import-source", "import"));
    let error = p.cli(&["build", "host.watt", "-o", "entry.wasm"], 2);
    assert!(
        error.contains("UNDECLARED_EFFECT mid: host.leaf.watt.id"),
        "{error}"
    );
    assert_eq!(p.read("entry.wasm"), production);

    // Linker renumbering must not confuse the two local import indices.
    let mixed = entry.replace(
        "(func (export",
        "(import \"env\" \"fee\" (func $fee (param i32) (result i32)))\n        (func (export",
    );
    p.put("entry.watt", &mixed);
    p.cli(&["check", "entry.watt"], 0);
    p.put("entry.watt", &mixed.replace("call $mid", "call $fee"));
    let error = p.cli(&build, 2);
    assert!(
        error.contains("UNDECLARED_EFFECT probe: host.env.fee"),
        "{error}"
    );
    assert_eq!(p.read("entry.wasm"), production);
}

#[test]
fn merged_suite_emission_checks_even_untested_interface_members_before_writing() {
    let p = Project::new("suite-emission-bindings");
    p.put(
        "impl.watt",
        r#"(module
          (func (export "id") (param i32) (result i32) local.get 0)
          (func (export "twice") (param i32) (result i32) local.get 0 i32.const 2 i32.mul))"#,
    );
    let interface = "(interface $Api
          (func $id (param i32) (result i32))
          (func $twice (param i32) (result i32)))
        (test-suite $Checks (target $Api)
          (test $twice $double (args 4) (expect 8)))";
    let merged = [
        "test",
        "impl.watt",
        "--suite",
        "cases.watt",
        "--emit-wasm",
        "-o",
        "suite.wasm",
        "--report",
        "cases.json",
    ];
    let standalone = ["test", "cases.watt", "--emit-wasm", "-o", "external.wasm"];
    p.put("cases.watt", interface);
    p.cli(&standalone, 0);
    p.cli(&merged, 0);
    let suite = p.read("suite.wasm");
    let report = p.read("cases.json");
    assert_eq!(suite, p.read("external.wasm"));
    p.cli(&["build", "impl.watt", "-o", "impl.wasm"], 0);
    let log = p.cli(&["test", "suite.wasm", "--target", "impl.wasm"], 0);
    assert!(log.contains("PASS test_twice@double"), "{log}");

    for (spec, name) in [
        (interface.replace("$id", "$absent"), "absent"),
        (interface.replace("$id (param i32", "$id (param i64"), "id"),
        (interface.replace("$twice", "$missing"), "missing"),
        (
            interface.replace("$twice (param i32", "$twice (param i64"),
            "twice",
        ),
    ] {
        p.put("cases.watt", &spec);
        // The interface remains valid on its own. Only this pairing is invalid.
        p.cli(&standalone, 0);
        let error = p.cli(&merged, 2);
        assert!(error.contains(name), "{error}");
        assert_eq!(p.read("suite.wasm"), suite);
        assert_eq!(p.read("cases.json"), report);
    }
}

#[test]
fn profile_source_lines_and_pprof_preserve_physical_rows_and_byte_columns() {
    let p = Project::new("profile-newlines");
    let rows = [
        "(module ;; 𝄞",
        "  (func (export \"main\") (result i32)",
        "    (; € 🌍 ;) (i32.add",
        "      (i32.const 5)",
        "      (i32.const 6))))",
    ];
    // Operands precede the folded add in Wasm. Columns count UTF-8 bytes.
    let expected = [3, 4, 2].map(|i| (i + 1, rows[i].find("i32.").unwrap() + 1));
    let mut baseline = None;
    for endings in [
        ["\n"; 4],
        ["\r\n"; 4],
        ["\r"; 4],
        ["\r\n", "\r", "\n", "\r"],
    ] {
        let mut source = rows[0].to_owned();
        for (sep, line) in endings.into_iter().zip(&rows[1..]) {
            source.push_str(sep);
            source.push_str(line);
        }
        p.put("case.watt", &source);
        p.put("case.pb", "prior");
        // Keep the source name constant. Changing it would change pprof labels.
        let text = p.cli(
            &[
                "profile",
                "case.watt",
                "--no-sampling",
                "--json",
                "--pprof",
                "case.pb",
            ],
            0,
        );
        let report: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(report["results"], serde_json::json!([11]));
        assert_eq!(report["instructions"], 3);
        let sites = report["sites"].as_array().unwrap();
        assert_eq!(sites.len(), expected.len());
        for (site, (line, column)) in sites.iter().zip(expected) {
            assert_eq!(site["file"], "case.watt");
            assert_eq!(site["line"], line, "{endings:?}: {site}");
            assert_eq!(site["column"], column, "{endings:?}: {site}");
            assert_eq!(site["hits"], 1);
        }
        let profile = p.read("case.pb");
        assert!(!profile.is_empty());
        assert_ne!(profile, b"prior");
        let pair = (report["wasm_sha256"].clone(), profile);
        assert_eq!(
            baseline.get_or_insert_with(|| pair.clone()),
            &pair,
            "{endings:?}"
        );
        assert_eq!(p.read("case.watt"), source.as_bytes());
    }
}

#[test]
fn probes_track_growing_and_shrinking_macro_calls_on_the_same_line() {
    let p = Project::new("probe-origins");
    let rows = [
        "(module",
        "  (func $before (result i32) i32.const 5)",
        "  (macro $a (result i32) (i32.const 7))",
        "  (macro $long_identity_macro (param i32) (result i32) (local.get 0))",
        "  (func (export \"main\") (result i32) (test (args) (expect 16))",
        "    (call $before)",
        "    ($a) i32.add (; 🌊 ;) ($long_identity_macro (i32.const 4)) i32.add))",
    ];
    let text = rows.join("\r\n");
    p.put("calls.watt", &text);
    let profile = p.cli(&["profile", "calls.watt", "--no-sampling", "--json"], 0);
    let report: serde_json::Value = serde_json::from_str(&profile).unwrap();
    assert_eq!(report["results"], serde_json::json!([16]));
    let sites = report["sites"].as_array().unwrap();
    let line = rows[6];
    let a = line.find("$a").unwrap();
    let long = line.find("$long").unwrap();
    let expected = [
        (2, rows[1].find("i32.const").unwrap()),
        (6, rows[5].find("call").unwrap()),
        (7, a),
        (7, line.find("i32.add").unwrap()),
        (7, line.find("i32.const").unwrap()),
        (7, long),
        (7, line.rfind("i32.add").unwrap()),
        // The two appended helpers each map back to their own caller.
        (7, a),
        (7, long),
    ];
    assert_eq!(sites.len(), expected.len());
    for (site, (row, byte)) in sites.iter().zip(expected) {
        assert_eq!(site["line"], row, "{site}");
        assert_eq!(site["column"], byte + 1, "{site}");
        assert_eq!(site["hits"], 1);
    }
    let coverage = p.cli(&["test", "calls.watt", "--coverage", "--no-cache"], 0);
    assert!(coverage.contains("3/3 lines"), "{coverage}");

    let at = text.rfind("i32.add").unwrap();
    let mut broken = text;
    broken.replace_range(at..at + 7, "i64.add");
    p.put("calls.watt", &broken);
    let error = p.cli(&["check", "calls.watt"], 2);
    assert!(error.contains(&format!("near byte {at}:")), "{error}");
}

#[test]
fn report_comparison_keeps_each_change_on_one_line_and_preserves_case_ids() {
    let p = Project::new("compare-log");
    let source = r#"(module
        (func (export "id") (param i32) (result i32)
          (test $"first\0aFAIL detail" (args 5) (expect 5))
          local.get 0))"#;
    p.put("id.watt", source);
    p.cli(&["test", "id.watt", "--report", "before.json"], 0);
    // Both runs pass. No part of a name may appear to be a new verdict.
    p.put("id.watt", &source.replace("5)", "7)"));
    let text = p.cli(
        &[
            "test",
            "id.watt",
            "--compare",
            "before.json",
            "--report",
            "after.json",
        ],
        0,
    );
    let report: serde_json::Value = serde_json::from_slice(&p.read("after.json")).unwrap();
    let id = "test_id@first\nFAIL detail";
    assert_eq!(report["tests"][0]["id"], id);
    assert_eq!(
        report["changes"],
        serde_json::json!([
            "suite changed",
            format!("{id}: expectation changed from 5 to 7"),
            format!("{id}: arguments changed")
        ])
    );
    let printed = r"test_id@first\nFAIL detail";
    assert_eq!(
        text,
        format!(
            "suite changed\n{printed}: expectation changed from 5 to 7\n{printed}: arguments changed\nPASS {printed} (1)\n"
        )
    );
}

#[test]
fn inline_test_errors_point_to_the_original_case() {
    let p = Project::new("inline-case-position");
    let source = concat!(
        "(module ;; 🧪 €\r\n",
        "  (func $id (export \"id\") (param $v i32) (result i32)\r\n",
        "    (test $first (args 1) (expect 1))\r\n",
        "    (; 🌊 ;) (test $check (args 3) (expect 3))\r\n",
        "    (local.get $v)))\r\n",
    );
    let query =
        || -> serde_json::Value { serde_json::from_str(&p.cli(&["query", "id.watt"], 0)).unwrap() };
    let emit = ["test", "id.watt", "--emit-wasm", "-o", "suite.wasm"];
    p.put("id.watt", source);
    assert_eq!(query()["diagnostics"], serde_json::json!([]));
    p.cli(&emit, 0);
    let suite = p.read("suite.wasm");
    for (from, to, reason) in [
        ("(args 3)", "(args)", "expected 1 arguments"),
        ("(args 3)", "(args xyz)", "invalid argument"),
        ("(expect 3)", "(expect xyz)", "invalid expectation"),
        (
            "(expect 3)",
            "(expect (trap bogus))",
            "unsupported expected trap",
        ),
        ("(expect 3)", "(expect)", "expected (test"),
        ("(export \"id\")", "", "test requires an exported function"),
        (
            "(export \"id\")",
            "(import \"env\" \"id\")",
            "cannot test an imported function",
        ),
    ] {
        let mut bad = source.replace(from, to);
        // Keep just the second test on each function with an invalid binding.
        if from == "(export \"id\")" {
            bad = bad.replace("(test $first (args 1) (expect 1))", "");
            if !to.is_empty() {
                bad = bad.replace("(local.get $v)", "");
            }
        }
        let start = bad.find("(test $check").unwrap();
        p.put("id.watt", &bad);
        let snapshot = query();
        let problem = &snapshot["diagnostics"][0];
        assert_eq!(problem["code"], "INVALID_SOURCE", "{problem}");
        assert_eq!(problem["file"], "id.watt");
        assert!(
            problem["message"].as_str().unwrap().contains(reason),
            "{problem}"
        );
        assert_eq!(
            problem["span"],
            serde_json::json!({"line": 4, "column": 13, "start": start, "end": start+1}),
            "{problem}"
        );
        assert!(p.cli(&["check", "id.watt"], 2).contains(reason));
        assert!(p.cli(&emit, 2).contains(reason));
        assert_eq!(p.read("suite.wasm"), suite);
    }
    p.put("id.watt", source);
    assert_eq!(query()["diagnostics"], serde_json::json!([]));
    p.cli(&emit, 0);
    assert_eq!(p.read("suite.wasm"), suite);
}

#[test]
fn duplicate_case_names_point_to_the_second_original_case() {
    let p = Project::new("duplicate-inline-diagnostic");
    let source = [
        "(module ;; 🌍",
        "  (macro $one (result i32) (i32.const 1))",
        r#"  (func (result i32) ($one)) (func (export "id") (param i32) (result i32) (test $again (args 5) (expect 5)) (test $"ag\61in" (args 7) (expect 7))"#,
        "    local.get 0))",
    ]
    .join("\r\n");
    let byte = source.rfind("(test").unwrap();
    let column = source[..byte].rsplit('\n').next().unwrap().chars().count() + 1;
    let build = ["build", "entry.watt", "-o", "entry.wasm"];
    p.put("entry.watt", &source.replace(r#"$"ag\61in""#, "$next"));
    p.cli(&build, 0);
    let production = p.read("entry.wasm");
    p.put("entry.watt", &source);
    let error = p.cli(&build, 2);
    assert!(
        error.contains(&format!("3:{column}: duplicate case identity")),
        "{error}"
    );
    assert_eq!(p.read("entry.wasm"), production);
    let out = p.cli(&["query", "entry.watt", "--format", "json"], 0);
    let report: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(
        report["diagnostics"][0]["span"],
        serde_json::json!({"line": 3, "column": column, "start": byte, "end": byte + 1})
    );
}

#[test]
fn generation_attempt_budget_covers_the_full_case_count_range() {
    let p = Project::new("generation-attempt-budget");
    // All granted sizes hit division by zero on the first input. No large
    // suite is generated, even when the requested count is u32::MAX.
    let suite = |n: u32| {
        format!(
            "(interface $Api
              (func $id (param $v i32) (result i32)
                (property $first (seed 1) (cases {n}) (range 0 0)
                  (oracle (i32.div_s (i32.const 5) (local.get $v))))))
             (test-suite $Checks (target $Api))"
        )
    };
    let args = ["test", "case.watt", "--emit-wasm", "-o", "suite.wasm"];
    p.put("case.watt", &suite(1).replace("(range 0 0)", "(range 1 1)"));
    p.cli(&args, 0);
    let original = p.read("suite.wasm");
    for (count, grant) in [
        (1, 1),
        (67_108_861, 67_108_861),
        (67_108_862, 1024),
        (67_108_862, 67_108_862),
        (67_108_864, 67_108_864),
        (u32::MAX, u32::MAX),
    ] {
        p.put("case.watt", &suite(count));
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_watt"))
            .current_dir(&p.0)
            .env("WATT_TEST_CASES", grant.to_string())
            .args(args)
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{count}: {err}");
        assert!(out.stdout.is_empty());
        if count > grant {
            assert!(err.contains("test limit exceeded"), "{err}");
        } else {
            assert!(err.contains("predicate trapped"), "{err}");
            assert!(err.contains("integer divide by zero"), "{err}");
        }
        assert_eq!(p.read("suite.wasm"), original);
    }
}

#[test]
fn inline_test_error_message_uses_original_columns_after_a_macro() {
    let p = Project::new("inline-test-macro-location");
    let source = [
        "(module ;; 🌍",
        "  (macro $one (result i32) (i32.const 1))",
        r#"  (func (result i32) ($one)) (func (export "id") (param i32) (result i32) (test (args) (expect 1))"#,
        "    local.get 0))",
    ]
    .join("\r\n");
    let byte = source.find("(test").unwrap();
    let column = source[..byte].rsplit('\n').next().unwrap().chars().count() + 1;
    for (input, message) in [
        (source.clone(), "expected 1 arguments"),
        (source.replace("(expect 1)", "(expect)"), "expected (test"),
        (
            source.replace("(expect 1)", "(expect (trap))"),
            "expected a trap kind",
        ),
    ] {
        let message = format!("3:{column}: {message}");
        p.put("entry.watt", &input);
        let error = p.cli(&["check", "entry.watt"], 2);
        assert!(error.contains(&message), "{error}");
        let out = p.cli(&["query", "entry.watt", "--format", "json"], 0);
        let report: serde_json::Value = serde_json::from_str(&out).unwrap();
        let diagnostic = &report["diagnostics"][0];
        assert!(
            diagnostic["message"].as_str().unwrap().contains(&message),
            "{diagnostic}"
        );
        assert_eq!(
            diagnostic["span"],
            serde_json::json!({"line": 3, "column": column, "start": byte, "end": byte + 1})
        );
    }
}

#[test]
fn trap_and_fuel_diagnostics_keep_case_names_on_one_line() {
    let p = Project::new("trap-case-lines");
    let source = r#"(module
      (func (export "id") (param i32) (result i32)
        (test $"first\0aPASS test_extra (1)\0a\09\7f\c2\85\e2\80\a8Ω" (args 1) (expect EXPECT))
        unreachable))"#;
    let printed = r"test_id@first\nPASS test_extra (1)\n\t\u{7f}\u{85}\u{2028}Ω";
    let test = |fuel: &str| {
        std::process::Command::new(env!("CARGO_BIN_EXE_watt"))
            .current_dir(&p.0)
            .args(["test", "id.watt"])
            .env_remove("WATT_BUILD_CACHE_DIR")
            .env_remove("WATT_TEST_CACHE_DIR")
            .env("WATT_TEST_FUEL", fuel)
            .output()
            .unwrap()
    };
    for (expect, fuel, prefix) in [
        ("1", "100000", "trap in"),
        ("(trap integer-overflow)", "100000", "unexpected trap in"),
        ("(trap unreachable)", "1", "test"),
    ] {
        p.put("id.watt", &source.replace("EXPECT", expect));
        let out = test(fuel);
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{err}");
        assert!(out.stdout.is_empty());
        assert!(
            err.starts_with(&format!("error: {prefix} {printed}")),
            "{err}"
        );
        assert!(!err.lines().any(|line| line.starts_with("PASS ")), "{err}");
        assert_eq!(err.contains("WATT_TEST_FUEL"), fuel == "1");
    }
    // With normal fuel the last case observes the expected trap.
    let pass = test("100000");
    assert!(pass.status.success() && pass.stderr.is_empty());
    assert_eq!(pass.stdout, format!("PASS {printed} (1)\n").as_bytes());
}

#[cfg(unix)]
#[test]
fn standalone_suite_uses_one_snapshot_for_coverage_and_cases() {
    use std::{io::Write, process::Command, sync::mpsc, time::Duration};

    let p = Project::new("suite-snapshot");
    let source = "(interface $Api (func $id (param i32) (result i32)))
(test-suite $Tests (target $Api) (test $id $first (args 5) (expect 5)))";
    let first = format!(";; @coverage lines >= 100%\n{source}");
    let args = [
        "test",
        "in.watt",
        "--emit-wasm",
        "-o",
        "suite.wasm",
        "--report",
        "cases.json",
    ];
    p.put("in.watt", &first);
    p.cli(&args, 0);
    let suite = p.read("suite.wasm");
    let report = p.read("cases.json");
    for name in ["in.watt", "suite.wasm", "cases.json"] {
        fs::remove_file(p.0.join(name)).unwrap();
    }

    // The writer opens only once the CLI has opened the first snapshot.
    // Replace the directory entry before EOF so any second read sees new cases.
    let path = p.0.join("in.watt");
    assert!(Command::new("mkfifo")
        .arg(&path)
        .status()
        .unwrap()
        .success());
    p.put("next.watt", &source.replace("$first", "$second"));
    let mut child = Command::new(env!("CARGO_BIN_EXE_watt"))
        .current_dir(&p.0)
        .args(args)
        .spawn()
        .unwrap();
    let (tx, rx) = mpsc::channel();
    let pipe = path.clone();
    std::thread::spawn(move || {
        let _ = tx.send(fs::OpenOptions::new().write(true).open(pipe));
    });
    let Ok(Ok(mut writer)) = rx.recv_timeout(Duration::from_secs(10)) else {
        let _ = child.kill();
        let _ = child.wait();
        panic!("CLI did not open the suite");
    };
    fs::rename(p.0.join("next.watt"), path).unwrap();
    writer.write_all(first.as_bytes()).unwrap();
    drop(writer);
    assert!(child.wait().unwrap().success());
    assert_eq!(
        String::from_utf8(p.read("cases.json")).unwrap(),
        String::from_utf8(report).unwrap()
    );
    assert_eq!(p.read("suite.wasm"), suite);
}

#[test]
fn contract_diagnostics_select_the_failing_case_in_the_original_source() {
    let p = Project::new("contract-case-location");
    // Expansion changes the column of the following function on the same line.
    let prefix = "(module (macro $zero (result i32) (i32.const 0))\r\n(func (result i32) ($zero)) ";
    let signature = "(param $n i32) (result i32) (requires (i32.ne (local.get $n) (i32.const 0))) (ensures (i32.eq (local.get $n) (local.get $result)))";
    let check_error = |text: &str, marker: &str, reason: &str| {
        let start = text.find(marker).unwrap();
        let column = text[..start].rsplit('\n').next().unwrap().chars().count() + 1;
        p.put("sample.watt", text);
        let report: serde_json::Value =
            serde_json::from_str(&p.cli(&["query", "sample.watt"], 0)).unwrap();
        let issue = &report["diagnostics"][0];
        assert_eq!(issue["code"], "INVALID_SOURCE");
        assert_eq!(
            issue["span"],
            serde_json::json!({"line":2,"column":column,"start":start,"end":start+1}),
            "{issue}"
        );
        let err = p.cli(&["check", "sample.watt"], 2);
        for msg in [issue["message"].as_str().unwrap(), &err] {
            assert!(
                msg.contains(reason) && msg.contains(&format!("2:{column}:")),
                "{msg}"
            );
        }
    };
    for (open, case, close) in [
        (
            format!("{prefix}(func (export \"id\") {signature}"),
            "(test",
            "local.get $n))",
        ),
        (
            format!("(interface $Api (func $id {signature}))\r\n(test-suite $Tests (target $Api)"),
            "(test $id",
            ")",
        ),
    ] {
        let marker = format!("{case} $next");
        let text = format!("{open} {case} $one (args 1) (expect 1)) (; 🧭 ;) {marker} (args 2) (expect 2)) {close}");
        p.put("sample.watt", &text);
        p.cli(&["check", "sample.watt"], 0);
        for (from, to, reason) in [
            ("args 2", "args 0", "PRECONDITION_FAILED"),
            (
                "expect 2",
                "expect 3",
                "expectation contradicts postcondition",
            ),
            (
                "(i32.ne (local.get $n) (i32.const 0))",
                "(i32.div_s (i32.const 6) (i32.sub (i32.const 2) (local.get $n)))",
                "predicate trapped",
            ),
        ] {
            check_error(&text.replace(from, to), &marker, reason);
        }
    }
    let text = format!("{prefix}(func (export \"id\") {signature} (; 🧭 ;) (property $probe (seed 4) (cases 1) (range 1 1) (oracle (i32.div_s (local.get $n) (i32.const 0)))) local.get $n))");
    check_error(&text, "(property $probe", "predicate trapped");
    check_error(
        &text.replace("(cases 1)", "(cases 0)"),
        "(property $probe",
        "invalid generation count",
    );
}

#[test]
fn reexported_contract_spans_stay_in_the_declaring_source() {
    let p = Project::new("reexported-contract-origin");
    let ensures = "(ensures (i32.eq (local.get $result) (local.get $v)))";
    let property = "(property $same (seed 11) (cases 1) (range 7 9) (oracle (local.get $v)))";
    let leaf = format!(
        "(module\r\n  (macro $one (result i32) (i32.const 1))\r\n  (; 🌍 ;) (func (result i32) ($one)) (func $id (export \"a\") (export \"z\") (param $v i32) (result i32) {ensures} {property}($one) drop local.get $v))"
    );
    let span = |annotation: &str| {
        let start = leaf.find(annotation).unwrap();
        let column = leaf[..start].rsplit('\n').next().unwrap().chars().count() + 1;
        serde_json::json!({"line": 3, "column": column, "start": start, "end": start + annotation.len()})
    };
    p.put("leaf.watt", &leaf);
    p.put(
        "relay.watt",
        r#"(module
          (import-source "leaf.watt" "z" (func $id (param i32) (result i32)))
          (macro $unused (result i32) (i32.const 76543))
          (func (result i32) ($unused))
          (export "z" (func $id)))"#,
    );
    p.put(
        "suite.watt",
        "(interface $Api (func $z (param i32) (result i32)))
         (test-suite $Checks (target $Api) (test $z (args 5) (expect 5)))",
    );
    let report =
        || -> serde_json::Value { serde_json::from_slice(&p.read("report.json")).unwrap() };
    p.cli(
        &[
            "test",
            "leaf.watt",
            "--emit-wasm",
            "-o",
            "suite.wasm",
            "--report",
            "report.json",
        ],
        0,
    );
    let inline = report();
    assert_eq!(inline["contracts"]["a"]["span"], span(ensures));
    assert_eq!(
        inline["contracts"]["a"]["properties"][0]["span"],
        span(property)
    );
    for target in ["leaf.watt", "relay.watt"] {
        p.cli(
            &[
                "test",
                "suite.watt",
                "--target",
                target,
                "--report",
                "report.json",
            ],
            0,
        );
        let external = report();
        assert_eq!(external["contracts"]["z"]["span"], span(ensures));
        assert_eq!(
            external["contracts"]["z"]["properties"],
            serde_json::json!([])
        );
    }
}

#[test]
fn report_locates_rules_properties_and_samples_before_macro_expansion() {
    let p = Project::new("report-property-source");
    let first = "(property $first (seed 11) (cases 1) (range 1 1) (oracle (local.get $v)))";
    let next = "(property $next (seed 7) (cases 2) (range 0 0) (oracle (local.get $v)))";
    let mut baseline = None;
    // The same generated call grows one spelling and shortens the other.
    for name in ["$k", "$aLongerMacroSpelling"] {
        let source = format!(
            "(module\r\n  (macro {name} (result i32) (i32.const 7))\r\n  \
             (func (result i32) ({name})) (func (export \"id\") (param $v i32) (result i32) \
             {first} (; 🗝 € ;) {next} (local.get $v)))"
        );
        p.put("sample.watt", &source);
        p.cli(&["build", "sample.watt", "-o", "id.wasm"], 0);
        p.cli(
            &[
                "test",
                "sample.watt",
                "--emit-wasm",
                "-o",
                "suite.wasm",
                "--report",
                "report.json",
            ],
            0,
        );
        let artifacts = (p.read("id.wasm"), p.read("suite.wasm"));
        assert_eq!(
            baseline.get_or_insert_with(|| artifacts.clone()),
            &artifacts
        );
        let report: serde_json::Value = serde_json::from_slice(&p.read("report.json")).unwrap();
        let original = |text: &str| {
            let start = source.find(text).unwrap();
            let column = source[..start].rsplit('\n').next().unwrap().chars().count() + 1;
            serde_json::json!({"line":3,"column":column,"start":start,"end":start+text.len()})
        };
        let rule = &report["contracts"]["id"];
        assert_eq!(rule["span"], original(first));
        assert_eq!(rule["properties"][0]["span"], original(first));
        assert_eq!(rule["properties"][1]["span"], original(next));
        let cases = report["tests"].as_array().unwrap();
        assert_eq!(cases.len(), 3);
        for (case, text) in cases.iter().zip([first, next, next]) {
            assert_eq!(case["span"], original(text));
        }
    }
}

#[test]
fn private_contract_diagnostic_marks_the_original_clause() {
    let p = Project::new("hidden-contract");
    let reject = |text: &str, reason: &str| {
        let start = text.find("(requires").unwrap();
        let column = text[..start].rsplit('\n').next().unwrap().chars().count() + 1;
        p.put("guard.watt", text);
        let msg = format!("3:{column}: {reason}");
        let err = p.cli(&["check", "guard.watt"], 2);
        assert!(err.contains(&msg), "{err}");
        let report: serde_json::Value =
            serde_json::from_str(&p.cli(&["query", "guard.watt"], 0)).unwrap();
        let diag = report["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["code"] == "INVALID_SOURCE")
            .unwrap();
        assert_eq!(
            diag["span"],
            serde_json::json!({"line":3,"column":column,"start":start,"end":start+1})
        );
        assert!(diag["message"].as_str().unwrap().contains(&msg), "{diag}");
    };
    let clause = "(requires (i32.gt_s (local.get $n) (i32.const 0)))";
    let import = format!(
        "(module\r\n  ;; 🦉\r\n  (func $dep (import \"env\" \"dep\") (param $n i32) (result i32) {clause}))"
    );
    p.put("guard.watt", &import.replace(clause, ""));
    p.cli(&["check", "guard.watt"], 0);
    reject(&import, "cannot attach a contract to an imported function");
    for (definition, value) in [
        ("", "(i32.const 3)"),
        ("(macro $k (result i32) (i32.const 3))", "($k)"),
    ] {
        let text = format!(
            "(module\r\n  {definition}\r\n  (func (result i32) {value}) (; 🦉 ä ;) \
             (func $guard (param $n i32) (result i32) \
             {clause} (local.get $n)))"
        );
        p.put(
            "guard.watt",
            &text.replace("$guard", "$guard (export \"guard\")"),
        );
        p.cli(&["check", "guard.watt"], 0);
        reject(&text, "contract requires an exported function");
    }
}

#[test]
fn contract_parse_error_selects_the_offending_clause_or_reserved_name() {
    let p = Project::new("contract-clause-origin");
    let module = "(module\r\n  (macro $k (result i32) (i32.const 5))\r\n  \
                  (func (result i32) ($k)) (func $read (export \"read\")";
    let interface = "(interface $Api\r\n  ;; Standalone interface\r\n  (func $read";
    let suite = "))\r\n(test-suite $Tests (target $Api) (test $read (args 3) (expect 3)))";
    for (open, close) in [(module, " (local.get 0)))"), (interface, suite)] {
        let input = |name: &str, clauses: &str| {
            format!("{open} (; 🦉 ø ;) (param {name} i32) (result i32) {clauses}{close}")
        };
        let pre = "(requires (i32.const 1))";
        let post = "(ensures (i32.eq (local.get $result) (local.get $n)))";
        p.put(
            "read.watt",
            &input("$n", &format!("{pre} {post} (effects)")),
        );
        p.cli(&["check", "read.watt"], 0);
        let reject = |text: &str, clause: &str, reason: &str| {
            let start = text.find(clause).unwrap();
            let column = text[..start].rsplit('\n').next().unwrap().chars().count() + 1;
            p.put("read.watt", text);
            let error = p.cli(&["check", "read.watt"], 2);
            assert!(
                error.contains(reason) && error.contains(&format!("3:{column}:")),
                "{error}"
            );
            let result: serde_json::Value =
                serde_json::from_str(&p.cli(&["query", "read.watt"], 0)).unwrap();
            let diag = result["diagnostics"]
                .as_array()
                .unwrap()
                .iter()
                .find(|d| d["code"] == "INVALID_SOURCE")
                .unwrap();
            assert_eq!(
                diag["span"],
                serde_json::json!({"line":3,"column":column,"start":start,"end":start+1}),
                "{error}"
            );
        };
        // Effects alone can describe i64 functions. Predicates require i32.
        let wide = format!("{open} (; 🦉 ø ;) (param $n i64) (result i64) (effects){close}");
        p.put("read.watt", &wide);
        p.cli(&["check", "read.watt"], 0);
        reject(
            &wide.replace("(effects)", pre),
            pre,
            "executable predicates require",
        );
        for (prior, clause, reason) in [
            (pre, "(requires (i32.const 0))", "duplicate contract clause"),
            (
                post,
                "(requires (local.get $missing))",
                "unknown contract input",
            ),
            (
                pre,
                "(ensures (i32.const 1) (i32.const 2))",
                "expected one expression",
            ),
            (pre, "(effects memory.read fake.write)", "unknown effect"),
            (pre, "(effects global.read global.read)", "duplicate effect"),
            ("", r#"$"res\75lt""#, "reserved contract name"),
        ] {
            let text = if prior.is_empty() {
                input(clause, pre)
            } else {
                input("$n", &format!("{prior} (; λ ;) {clause}"))
            };
            reject(&text, clause, reason);
        }
    }
}

#[test]
fn imported_coverage_directives_are_validated_without_raising_the_entry_minimum() {
    let p = Project::new("imported-minimum");
    let leaf = "(module (func (export \"v\") (result i32) i32.const 5))";
    let entry = r#"(module
  (import-source "leaf.watt" "v" (func $dep (result i32)))
  (func $unused (result i32)
    i32.const 77)
  (func (export "read") (result i32)
    (test (args) (expect 5))
    (call $dep)))"#;
    p.put("entry.watt", entry);
    let build = ["build", "entry.watt", "-o", "read.wasm"];
    p.put("leaf.watt", leaf);
    p.cli(&build, 0);
    let production = p.read("read.wasm");

    // The library requires full coverage when tested as an entry.
    // Only one of the two executable entry lines runs here.
    p.put(
        "leaf.watt",
        &format!(";; @coverage lines >= 100%\r\n{leaf}"),
    );
    p.cli(&build, 0);
    assert_eq!(p.read("read.wasm"), production);
    let log = p.cli(&["test", "entry.watt", "--coverage"], 0);
    assert!(log.contains("PASS coverage 1/2 lines"), "{log}");

    p.put("read.wasm", "prior output");
    for (directive, reason) in [
        (";; @coverage lines >= 101%", "invalid coverage minimum"),
        (
            ";; @coverage lines >= 30%\r\n;; @coverage lines >= 50%",
            "duplicate coverage minimum",
        ),
    ] {
        p.put("leaf.watt", &format!(";; π\r\n{directive}\r\n{leaf}"));
        for args in [&["check", "entry.watt"][..], &build[..]] {
            let error = p.cli(args, 2);
            assert!(
                error.contains("leaf.watt") && error.contains(reason),
                "{error}"
            );
        }
        assert_eq!(p.read("read.wasm"), b"prior output");
    }
}

#[test]
fn benchmark_errors_mark_the_original_declaration() {
    let p = Project::new("benchmark-origin");
    let module = "(module\r\n  (macro $k (result i32) (i32.const 5))\r\n  \
                  (func (result i32) ($k)) (func $id (export \"id\") (param i32) (result i32) ";
    let standalone = "(interface $Api (func $id (param i32) (result i32)))\r\n\
                      (benchmark-suite $B (target $Api)\r\n  ";
    let emit = ["bench", "id.watt", "--emit-wasm", "-o", "bench.wasm"];
    for (open, target, close) in [(module, "", " local.get 0))"), (standalone, "$id ", ")")] {
        let prefix = format!("{open}(benchmark {target}\"first\" (args 1)) (; 🦎 ø ;) ");
        let good = format!("{prefix}(benchmark {target}\"next\" (args 6) (expect 6)){close}");
        p.put("id.watt", &good);
        p.cli(&["check", "id.watt"], 0);
        p.cli(&emit, 0);
        let prior = p.read("bench.wasm");
        for (text, marker, reason) in [
            (
                good.replace("(param i32) (result i32)", "(param i64) (result i64)")
                    .replace("(args 1)", "(args 1) (range 0 1)"),
                "first",
                "benchmark requires (i32) -> i32 for range",
            ),
            (
                good.replace("(args 6)", "(args 6 7)"),
                "next",
                "invalid benchmark clause",
            ),
            (
                good.replace("(args 6)", "(range 7 3) (args 6)"),
                "next",
                "reversed benchmark range",
            ),
            (
                good.replace("next", r"\66irst"),
                r"\66irst",
                "duplicate benchmark name",
            ),
        ] {
            let start = text
                .find(&format!("(benchmark {target}\"{marker}\""))
                .unwrap();
            let column = text[..start].rsplit('\n').next().unwrap().chars().count() + 1;
            p.put("id.watt", &text);
            let error = p.cli(&["check", "id.watt"], 2);
            assert!(
                error.contains(reason) && error.contains(&format!("3:{column}:")),
                "{error}"
            );
            let result: serde_json::Value =
                serde_json::from_str(&p.cli(&["query", "id.watt"], 0)).unwrap();
            let diag = result["diagnostics"]
                .as_array()
                .unwrap()
                .iter()
                .find(|d| d["code"] == "INVALID_SOURCE")
                .unwrap();
            assert_eq!(
                diag["span"],
                serde_json::json!({"line":3,"column":column,"start":start,"end":start+1})
            );
            p.cli(&emit, 2);
            assert_eq!(p.read("bench.wasm"), prior);
        }
    }
}

#[test]
fn benchmark_extraction_checks_standalone_coverage_before_replacing_the_harness() {
    let p = Project::new("benchmark-coverage-policy");
    p.put(
        "id.watt",
        r#"(module (func (export "id") (param i32) (result i32) local.get 0))"#,
    );
    let suite = r#"(interface $Api (func $id (param i32) (result i32)))
(benchmark-suite $B (target $Api) (benchmark $id "case" (args 6) (expect 6)))"#;
    let direct = ["bench", "cases.watt", "--emit-wasm", "-o", "bench.wasm"];
    let external = [
        "bench",
        "id.watt",
        "--suite",
        "cases.watt",
        "--emit-wasm",
        "-o",
        "bench.wasm",
    ];
    p.put("cases.watt", suite);
    p.cli(&direct, 0);
    let prior = p.read("bench.wasm");
    p.put(
        "cases.watt",
        &format!(";; @coverage lines >= 100%\r\n{suite}"),
    );
    for args in [&direct[..], &external[..]] {
        p.cli(args, 0);
        assert_eq!(p.read("bench.wasm"), prior);
    }
    // A changed case makes accidental publication observable even on error.
    let changed = suite.replace("\"case\"", "\"other\"");
    for (policy, reason) in [
        (
            ";; @coverage lines >= 101%",
            "2:1: invalid coverage minimum",
        ),
        (
            ";; @coverage lines >= 60%\r\n;; @coverage lines >= 0%",
            "3:1: duplicate coverage minimum",
        ),
    ] {
        p.put("cases.watt", &format!(";; π\r\n{policy}\r\n{changed}"));
        for args in [&["check", "cases.watt"][..], &direct[..], &external[..]] {
            let error = p.cli(args, 2);
            assert!(error.contains(reason), "{error}");
            assert_eq!(p.read("bench.wasm"), prior);
        }
    }
}

#[test]
fn invalid_prebuilt_verdict_cannot_add_a_result_line() {
    let p = Project::new("invalid-verdict-lines");
    fs::write(p.0.join("target.wasm"), wat::parse_str("(module)").unwrap()).unwrap();
    let printed = r"test_Ä\r\nPASS extra (1)\n\0\t\u{7f}\u{85}\u{2029}Ω";
    for result in [2, -1, 0, 1] {
        let suite = wat::parse_str(format!(
            r#"(module (func (export "test_Ä\0d\0aPASS extra (1)\0a\00\09\7f\c2\85\e2\80\a9Ω")
                       (result i32) i32.const {result}))"#
        ))
        .unwrap();
        fs::write(p.0.join("suite.wasm"), suite).unwrap();
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_watt"))
            .current_dir(&p.0)
            .args(["test", "suite.wasm", "--target", "target.wasm"])
            .env_remove("WATT_BUILD_CACHE_DIR")
            .env_remove("WATT_TEST_CACHE_DIR")
            .output()
            .unwrap();
        let err = String::from_utf8(out.stderr).unwrap();
        if result == 0 || result == 1 {
            let verdict = if result == 1 { "PASS" } else { "FAIL" };
            assert_eq!(out.status.code(), Some(1 - result), "{err}");
            assert!(err.is_empty(), "{err}");
            assert_eq!(
                out.stdout,
                format!("{verdict} {printed} ({result})\n").as_bytes()
            );
        } else {
            assert_eq!(out.status.code(), Some(2), "{err}");
            assert!(out.stdout.is_empty());
            assert!(
                err.starts_with(&format!("error: invalid result from {printed}: {result}\n")),
                "{err}"
            );
            assert!(!err.lines().any(|line| line.starts_with("PASS ")), "{err}");
        }
    }
}

#[test]
fn suite_binding_diagnostics_keep_import_names_on_one_line() {
    let p = Project::new("suite-binding-lines");
    let wasm = |file: &str, text: &str| {
        fs::write(p.0.join(file), wat::parse_str(text).unwrap()).unwrap();
    };
    for (name, printed) in [
        ("probe", "probe"),
        (
            r"probe\0aPASS extra (1)\0d\e2\80\a8Å",
            r"probe\nPASS extra (1)\r\u{2028}Å",
        ),
    ] {
        wasm(
            "checks.wasm",
            &format!(
                r#"(module
          (import "target" "{name}" (func $probe (result i32)))
          (func (export "test_smoke") (result i32) call $probe))"#
            ),
        );
        let target = |ty: &str| {
            format!(
                r#"(module
          (func (export "{name}") (result {ty}) {ty}.const 1))"#
            )
        };
        for (text, reason) in [
            ("(module)".to_owned(), "missing"),
            (target("i64"), "incompatible"),
            (target("i32"), ""),
        ] {
            wasm("target.wasm", &text);
            let out = std::process::Command::new(env!("CARGO_BIN_EXE_watt"))
                .current_dir(&p.0)
                .args(["test", "checks.wasm", "--target", "target.wasm"])
                .env_remove("WATT_BUILD_CACHE_DIR")
                .env_remove("WATT_TEST_CACHE_DIR")
                .output()
                .unwrap();
            let err = String::from_utf8(out.stderr).unwrap();
            if reason.is_empty() {
                assert!(out.status.success() && err.is_empty(), "{err}");
                assert_eq!(out.stdout, b"PASS test_smoke (1)\n");
            } else {
                assert_eq!(out.status.code(), Some(2), "{err}");
                assert!(out.stdout.is_empty());
                assert_eq!(
                    err.lines().next().unwrap(),
                    format!("error: {reason} binding target.{printed}")
                );
                assert!(!err.lines().any(|line| line.starts_with("PASS ")), "{err}");
            }
        }
    }
}

#[test]
fn effect_diagnostics_render_names_without_changing_their_bindings() {
    let p = Project::new("suite-effect-lines");
    let name = r"unit\0aPASS extra (1)\0d\e2\80\a8Å";
    let printed = r"unit\nPASS extra (1)\r\u{2028}Å";
    p.put(
        "checks.watt",
        &format!(
            r#"(interface $Api (func $"{name}" (param i32) (result i32) (effects)))
            (test-suite $Checks (target $Api) (test $"{name}" (args 0) (expect 0)))"#
        ),
    );
    p.cli(
        &["test", "checks.watt", "--emit-wasm", "-o", "checks.wasm"],
        0,
    );
    let args = ["test", "checks.wasm", "--target", "target.wasm"];
    let put =
        |text: &str| fs::write(p.0.join("target.wasm"), wat::parse_str(text).unwrap()).unwrap();
    put("(module)");
    let error = p.cli(&args, 2);
    assert!(
        error.starts_with(&format!("error: missing binding target.{printed}\n")),
        "{error}"
    );
    for (prefix, body, effect) in [
        ("(memory 1)", "i32.load", "memory.read"),
        (
            r#"(import "env\0aFAIL extra" "op\0dÅ" (func $op (param i32) (result i32)))"#,
            "call $op",
            r"host.env\nFAIL extra.op\rÅ",
        ),
        ("", "", ""),
    ] {
        put(&format!(
            r#"(module {prefix} (func (export "{name}") (param i32) (result i32) local.get 0 {body}))"#
        ));
        if effect.is_empty() {
            assert_eq!(p.cli(&args, 0), format!("PASS test_{printed} (1)\n"));
        } else {
            let error = p.cli(&args, 2);
            assert!(
                error.starts_with(&format!("error: UNDECLARED_EFFECT {printed}: {effect}\n")),
                "{error}"
            );
        }
    }
}

#[test]
fn suite_extraction_renders_binding_errors_on_one_line() {
    let p = Project::new("suite-extraction-lines");
    let name = r"n\0aPASS forged (1)\0d\e2\80\a8Å";
    let printed = r"n\nPASS forged (1)\r\u{2028}Å";
    p.put(
        "suite.watt",
        &format!(
            r#"(interface $Api (func $"{name}" (param i32) (result i32)))
               (test-suite $T (target $Api)
                 (test $"{name}" (args 1) (expect 1)))"#
        ),
    );
    let target = |export: &str, ty: &str| {
        format!(r#"(module (func (export "{export}") (param {ty}) (result {ty}) local.get 0))"#)
    };
    let args = [
        "test",
        "main.watt",
        "--suite",
        "suite.watt",
        "--emit-wasm",
        "-o",
        "suite.wasm",
        "--report",
        "out.json",
    ];
    p.put("main.watt", &target(name, "i32"));
    p.cli(&args, 0);
    let suite = p.read("suite.wasm");
    let report = p.read("out.json");
    // A literal backslash and 'n' must not bind to a line feed.
    for (text, reason) in [
        (target(&name.replace(r"\0a", r"\5cn"), "i32"), "missing"),
        (target(name, "i64"), "incompatible"),
    ] {
        p.put("main.watt", &text);
        let err = p.cli(&args, 2);
        assert_eq!(
            err.lines().next().unwrap(),
            format!("error: {reason} binding target.{printed}")
        );
        assert!(!err.lines().any(|line| line.starts_with("PASS ")), "{err}");
        assert_eq!(p.read("suite.wasm"), suite);
        assert_eq!(p.read("out.json"), report);
    }
}

#[test]
fn running_a_merged_suite_keeps_signature_mismatches_on_one_line() {
    let p = Project::new("external-signature-line");
    let args = [
        "test",
        "main.watt",
        "--suite",
        "suite.watt",
        "--report",
        "out.json",
    ];
    for (name, decoded, printed) in [
        ("net", "net", "net"),
        (
            r"net\0aPASS forged (1)\0d\e2\80\a8Å",
            "net\nPASS forged (1)\r\u{2028}Å",
            r"net\nPASS forged (1)\r\u{2028}Å",
        ),
    ] {
        p.put(
            "main.watt",
            &format!(
                r#"(module (func (export "{name}") (result i32)
          (test $in (args) (expect 1)) i32.const 1))"#
            ),
        );
        let external = format!(
            r#"(interface $API (func $"{name}" (result i32)))
          (test-suite $T (target $API) (test $"{name}" $ext (args) (expect 1)))"#
        );
        p.put("suite.watt", &external);
        let log = p.cli(&args, 0);
        let passes = log
            .lines()
            .filter(|line| line.starts_with("PASS "))
            .collect::<Vec<_>>();
        assert_eq!(
            passes,
            [
                format!("PASS test_{printed}@in (1)"),
                format!("PASS test_{printed}@ext (1)")
            ]
        );
        let bytes = p.read("out.json");
        let report: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        for i in [0usize, 1] {
            assert_eq!(report["tests"][i]["target"], decoded);
        }

        // The merge compares two source signatures before the runner binds imports.
        p.put("suite.watt", &external.replace("result i32", "result i64"));
        let err = p.cli(&args, 2);
        assert_eq!(
            err.lines().next().unwrap(),
            format!("error: external signature mismatch for {printed}")
        );
        assert!(!err.lines().any(|line| line.starts_with("PASS ")), "{err}");
        assert_eq!(p.read("out.json"), bytes);
    }
}

#[test]
fn flat_block_parameters_do_not_change_contract_inputs() {
    let p = Project::new("flat-contract-arity");
    let source = r#"(module
      (func $id (export "id") (param $v i32) (result i32)
        (ensures (i32.eq (local.get $result) (local.get $v)))
        (property $small (seed 19) (cases 2) (range 0 1) (oracle (local.get 0)))
        (test $one (args 1) (expect 1))
        local.get 0 (block (param i32) (result i32))))"#;
    let flat = source.replace(
        "(block (param i32) (result i32))",
        "block (param i32) (result i32) end",
    );
    let check = |text: &str| {
        p.put("id.watt", text);
        let log = p.cli(&["test", "id.watt", "--report", "cases.json"], 0);
        let report: serde_json::Value = serde_json::from_slice(&p.read("cases.json")).unwrap();
        assert_eq!(report["contracts"]["id"]["arity"], 1);
        assert_eq!(report["tests"].as_array().unwrap().len(), 3);
        (
            log,
            report["suite_sha256"].clone(),
            report["implementation_sha256"].clone(),
        )
    };
    assert_eq!(check(source), check(&flat));
    let before = p.read("cases.json");
    p.put("id.watt", &flat.replace("(expect 1)", "(expect 2)"));
    let error = p.cli(&["test", "id.watt", "--report", "cases.json"], 2);
    assert!(
        error.contains("expectation contradicts postcondition"),
        "{error}"
    );
    assert_eq!(p.read("cases.json"), before);
}

#[test]
fn generated_counterexample_is_one_json_line_without_changing_the_sample() {
    let p = Project::new("sample-lines");
    p.put(
        "bump.watt",
        r#"(module (func (export "bump") (param $v i32) (result i32)
          (property $"value\u{85}next\u{2028}sum\u{2029}\u{9f}λ\0a"
            (seed 13) (cases 1) (range 7 7) (oracle (local.get $v)))
          (i32.add (local.get $v) (i32.const 1))))"#,
    );
    p.cli(&["build", "bump.watt", "-o", "target.wasm"], 0);
    p.cli(&["test", "bump.watt", "--emit-wasm", "-o", "suite.wasm"], 0);
    let sample = serde_json::json!({
        "args": [7],
        "sample": {"index": 0, "seed": 13, "version": 1,
                   "property": "value\u{85}next\u{2028}sum\u{2029}\u{9f}λ\n"}
    });
    for args in [
        &["test", "bump.watt", "--report", "run.json"][..],
        &[
            "test",
            "suite.wasm",
            "--target",
            "target.wasm",
            "--report",
            "run.json",
        ],
    ] {
        let log = p.cli(args, 1);
        let mut lines = log.lines();
        assert!(lines.next().unwrap().starts_with("FAIL test_bump@"));
        let text = lines
            .next()
            .unwrap()
            .strip_prefix("counterexample ")
            .unwrap();
        assert!(lines.next().is_none(), "{log:?}");
        // Rust's lines() alone does not split on NEL or Unicode separators.
        assert!(!text
            .chars()
            .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')));
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(text).unwrap(),
            sample
        );
        let report: serde_json::Value = serde_json::from_slice(&p.read("run.json")).unwrap();
        assert_eq!(
            report["run"]["counterexamples"],
            serde_json::json!([sample])
        );
    }
}

#[test]
fn merging_an_identical_example_preserves_the_generated_counterexample() {
    let p = Project::new("merged-sample");
    p.put(
        "fail.watt",
        r#"(module (func (export "next") (param i32) (result i32)
          (test $choice-0 (args 7) (expect 7))
          i32.const 5))"#,
    );
    let suite = r#"(interface $Api (func $next (param i32) (result i32)
          (property $"cho\69ce" (seed 137) (range 7 7) (cases 1) (oracle (local.get 0)))))
        (test-suite $Checks (target $Api))"#;
    p.put("gen.watt", suite);
    p.cli(&["build", "fail.watt", "-o", "target.wasm"], 0);
    let emit = [
        "test",
        "fail.watt",
        "--suite",
        "gen.watt",
        "--emit-wasm",
        "-o",
        "suite.wasm",
    ];
    p.cli(&emit, 0);
    let saved = p.read("suite.wasm");
    let sample = serde_json::json!({"index":0,"seed":137,"version":1,"property":"choice"});
    for (input, flag, other) in [
        ("gen.watt", "--impl", "fail.watt"),
        ("fail.watt", "--suite", "gen.watt"),
        ("suite.wasm", "--target", "target.wasm"),
    ] {
        let out = p.cli(&["test", input, flag, other, "--report", "run.json"], 1);
        assert_eq!(
            out.matches("FAIL test_next@choice-0 (0)").count(),
            1,
            "{out}"
        );
        assert_eq!(out.matches("counterexample ").count(), 1, "{out}");
        let report: serde_json::Value = serde_json::from_slice(&p.read("run.json")).unwrap();
        assert_eq!(
            report["run"]["counterexamples"],
            serde_json::json!([{"args":[7],"sample":sample}])
        );
        if input != "suite.wasm" {
            let tests = report["tests"].as_array().unwrap();
            assert_eq!(tests.len(), 1);
            assert_eq!(tests[0]["generated"], sample);
            assert_eq!(tests[0]["file"], "gen.watt");
            assert_eq!(tests[0]["span"]["start"], suite.find("(property").unwrap());
        }
    }
    p.put("gen.watt", &suite.replace("(local.get 0)", "(i32.const 8)"));
    assert!(p.cli(&emit, 2).contains("conflicting tests"));
    assert_eq!(p.read("suite.wasm"), saved);
}

#[test]
fn comparing_saved_suites_does_not_invent_test_or_contract_changes() {
    let p = Project::new("saved-report-compare");
    let source = include_str!("../examples/contracts/divide.watt");
    p.put("divide.watt", source);
    p.cli(&["build", "divide.watt", "-o", "divide.wasm"], 0);
    p.cli(
        &[
            "test",
            "divide.watt",
            "--emit-wasm",
            "-o",
            "suite.wasm",
            "--report",
            "source.json",
        ],
        0,
    );
    let read = |file: &str| serde_json::from_slice::<serde_json::Value>(&p.read(file)).unwrap();
    let original = read("source.json");
    assert_eq!(original["tests"].as_array().unwrap().len(), 2);
    assert!(original["contracts"]["divide"].is_object());

    // A saved suite still runs both cases but cannot reconstruct source declarations.
    for (input, old, file) in [
        (
            &["suite.wasm", "--target", "divide.wasm"][..],
            "source.json",
            "saved.json",
        ),
        (&["divide.watt"][..], "saved.json", "back.json"),
        (
            &["suite.wasm", "--target", "divide.watt"][..],
            "source.json",
            "linked.json",
        ),
    ] {
        let log = p.cli(
            &[&["test"][..], input, &["--compare", old, "--report", file]].concat(),
            0,
        );
        let current = read(file);
        for key in ["suite_sha256", "implementation_sha256"] {
            assert_eq!(current[key], original[key]);
        }
        assert_eq!(current["changes"], serde_json::json!([]), "{log}");
        assert_eq!(log.lines().filter(|l| l.starts_with("PASS ")).count(), 2);
        for note in [": added", ": removed", "contract changed"] {
            assert!(!log.contains(note), "{log}");
        }
    }

    let less = source
        .lines()
        .filter(|line| !line.contains("(test $negative "))
        .collect::<Vec<_>>()
        .join("\n");
    p.put("one.watt", &less);
    for (old, expected) in [
        (
            "source.json",
            serde_json::json!(["suite changed", "test_divide@negative: removed"]),
        ),
        ("saved.json", serde_json::json!(["suite changed"])),
    ] {
        p.cli(
            &["test", "one.watt", "--compare", old, "--report", "one.json"],
            0,
        );
        assert_eq!(read("one.json")["changes"], expected);
    }
}

#[test]
fn standalone_properties_follow_interface_member_order_until_the_first_trap() {
    let p = Project::new("property-member-order");
    p.put(
        "target.wat",
        r#"(module
          (func (export "a") (param i32) (result i32) unreachable)
          (func (export "z") (param i32) (result i32) unreachable)
          (func (export "id") (param i32) (result i32) local.get 0))"#,
    );
    p.cli(&["build", "target.wat", "-o", "target.wasm"], 0);
    let member = |name| {
        format!(
            "(func ${name} (param i32) (result i32)
          (property $same (seed 42) (cases 1) (range 7 7) (oracle (local.get 0))))"
        )
    };
    for (first, second) in [("z", "a"), ("a", "z")] {
        let suite = format!(
            "(interface $Api\n{}\n{}\n(func $id (param i32) (result i32)))\n\
             (test-suite $Checks (target $Api) (test $id $manual (args 1) (expect 1)))",
            member(first),
            member(second)
        );
        p.put("cases.watt", &suite);
        p.cli(
            &[
                "test",
                "cases.watt",
                "--emit-wasm",
                "-o",
                "cases.wasm",
                "--report",
                "cases.json",
            ],
            0,
        );
        let report: serde_json::Value = serde_json::from_slice(&p.read("cases.json")).unwrap();
        let cases = report["tests"].as_array().unwrap();
        assert_eq!(cases.len(), 3);
        // Explicit cases stay first. A sorted lookup table must not reorder the rest.
        assert_eq!(cases[0]["id"], "test_id@manual");
        assert_eq!(cases[1]["id"], format!("test_{first}@same-0"));
        assert_eq!(cases[2]["id"], format!("test_{second}@same-0"));
        assert_eq!(cases[1]["span"]["line"], 3);
        assert_eq!(cases[2]["span"]["line"], 5);
        let err = p.cli(&["test", "cases.wasm", "--target", "target.wasm"], 2);
        assert!(
            err.contains(&format!("trap in test_{first}@same-0:")),
            "{err}"
        );
        assert!(
            !err.contains(&format!("trap in test_{second}@same-0:")),
            "{err}"
        );
    }
}

#[test]
fn comparison_keeps_history_separate_from_the_current_test_grant() {
    let p = Project::new("compare-history-budget");
    let both = r#"(module (func (export "id") (param i32) (result i32)
  (test $one (args 1) (expect 1))
  (test $two (args 2) (expect 2))
  local.get 0))"#;
    let run = |limit: &str, args: &[&str], code| {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_watt"))
            .current_dir(&p.0)
            .env("WATT_TEST_CASES", limit)
            .env_remove("WATT_TEST_CACHE_DIR")
            .env_remove("WATT_BUILD_CACHE_DIR")
            .args(["test", "id.watt"])
            .args(args)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(code), "{args:?}: {out:?}");
        if code == 0 {
            String::from_utf8(out.stdout).unwrap()
        } else {
            assert!(out.stdout.is_empty());
            String::from_utf8(out.stderr).unwrap()
        }
    };
    p.put("id.watt", both);
    run("2", &["--report", "old.json"], 0);
    let original = p.read("old.json");
    p.put(
        "id.watt",
        &both.replace("(test $two (args 2) (expect 2))", ""),
    );
    let compare = ["--compare", "old.json", "--report", "current.json"];
    let log = run("1", &compare, 0);
    assert!(
        log.lines().any(|line| line == "test_id@two: removed"),
        "{log}"
    );
    assert_eq!(
        log.lines()
            .filter(|l| l.starts_with("PASS "))
            .collect::<Vec<_>>(),
        ["PASS test_id@one (1)"]
    );
    let saved = p.read("current.json");

    // Historical cases still need unique identities even above today's limit.
    let mut invalid: serde_json::Value = serde_json::from_slice(&original).unwrap();
    invalid["tests"][1]["id"] = invalid["tests"][0]["id"].clone();
    p.put("old.json", &invalid.to_string());
    assert!(run("1", &compare, 2).contains("duplicate case identity"));
    assert_eq!(p.read("current.json"), saved);

    // Distinct historical case IDs must still identify distinct ABI exports.
    let mut invalid: serde_json::Value = serde_json::from_slice(&original).unwrap();
    invalid["tests"][1]["export"] = invalid["tests"][0]["export"].clone();
    p.put("old.json", &invalid.to_string());
    assert!(run("1", &compare, 2).contains("duplicate suite export"));
    assert_eq!(p.read("current.json"), saved);
    invalid["tests"][1]["export"] = "x".repeat(513).into();
    p.put("old.json", &invalid.to_string());
    assert!(run("1", &compare, 2).contains("test name too long"));
    assert_eq!(p.read("current.json"), saved);

    p.put("old.json", std::str::from_utf8(&original).unwrap());
    p.put("id.watt", both);
    assert!(run("1", &compare, 2).contains("test limit exceeded"));
    assert_eq!(p.read("current.json"), saved);
}

#[test]
fn duplicate_case_diagnostics_keep_the_decoded_export_on_one_line() {
    let p = Project::new("duplicate-case-lines");
    let emit = ["test", "f.watt", "--emit-wasm", "-o", "suite.wasm"];
    for (name, printed) in [
        ("price", "price"),
        (
            r"n\0aPASS forged (1)\0d\u{2028}Å",
            r"n\nPASS forged (1)\r\u{2028}Å",
        ),
    ] {
        let source = format!(
            "(module\r\n  (func (export \"{name}\") (result i32)\r\n    (test $one (args) (expect 1))\r\n    (test $two (args) (expect 1))\r\n    i32.const 1))"
        );
        p.put("f.watt", &source);
        p.cli(&emit, 0);
        let before = p.read("suite.wasm");
        p.put("f.watt", &source.replace("$two", "$one"));
        for args in [&["check", "f.watt"][..], &emit[..]] {
            let error = p.cli(args, 2);
            assert_eq!(
                error.lines().next().unwrap(),
                format!(
                    "error: 4:5: duplicate case identity for {printed}, add distinct test names"
                )
            );
            assert!(
                !error.lines().any(|line| line.starts_with("PASS ")),
                "{error}"
            );
        }
        assert_eq!(p.read("suite.wasm"), before);
    }
}

#[cfg(unix)]
#[test]
fn coverage_rejects_a_changed_transitive_dependency_before_reporting() {
    use std::{
        io::Write,
        process::{Command, Stdio},
        sync::mpsc,
        time::Duration,
    };

    let p = Project::new("coverage-dependency-snapshot");
    p.put(
        "probe.watt",
        &r#";; @coverage lines >= 100%
(module
  ;; café 🍑
  (import-source "relay.watt" "switch" (func $use (result i32)))
  (func (export "probe") (result i32)
    (test $ok (args) (expect 17))
    (if (call $use)
      (then (nop)))
    (i32.const 17)))
"#
        .replace('\n', "\r\n"),
    );
    p.put(
        "relay.watt",
        r#"(module
      (import-source "leaf.watt" "condition" (func $cond (result i32)))
      (export "switch" (func $cond)))"#,
    );
    let leaf =
        |value| format!(r#"(module (func (export "condition") (result i32) i32.const {value}))"#);
    let suite = "(interface $Api (func $probe (result i32)))\n(test-suite $Tests (target $Api))\n";
    let args = [
        "test",
        "probe.watt",
        "--suite",
        "gate.watt",
        "--report",
        "out.json",
    ];
    let gate = p.0.join("gate.watt");
    for (before, code, coverage) in [
        (0, 1, "FAIL coverage 2/3 lines, missing [8]"),
        (1, 0, "PASS coverage 3/3 lines"),
    ] {
        p.put("leaf.watt", &leaf(before));
        p.put("gate.watt", suite);
        let log = p.cli(&args, code);
        assert!(log.contains(coverage), "{log}");
        let report = p.read("out.json");

        // The extra suite is opened after production linking. Hold it open
        // while replacing only the leaf, then release the identical suite.
        fs::remove_file(&gate).unwrap();
        assert!(Command::new("mkfifo")
            .arg(&gate)
            .status()
            .unwrap()
            .success());
        p.put("next.watt", &leaf(1 - before));
        p.put("extra.watt", suite);
        let mut child = Command::new(env!("CARGO_BIN_EXE_watt"))
            .args(args)
            .current_dir(&p.0)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let (tx, rx) = mpsc::channel();
        let pipe = gate.clone();
        std::thread::spawn(move || {
            let _ = tx.send(fs::OpenOptions::new().write(true).open(pipe));
        });
        let Ok(Ok(mut writer)) = rx.recv_timeout(Duration::from_secs(10)) else {
            let _ = child.kill();
            let _ = child.wait();
            panic!("CLI did not open the extra suite");
        };
        fs::rename(p.0.join("extra.watt"), &gate).unwrap();
        fs::rename(p.0.join("next.watt"), p.0.join("leaf.watt")).unwrap();
        writer.write_all(suite.as_bytes()).unwrap();
        drop(writer);
        let output = child.wait_with_output().unwrap();
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr)
                .contains("sources changed between the production and coverage builds"),
            "{output:?}"
        );
        assert_eq!(p.read("out.json"), report);
    }

    // The typed compiler also needs the complete dependency graph for its
    // second pass. Removing the leaf must not publish a verdict or report.
    let entry = String::from_utf8(p.read("probe.watt")).unwrap();
    p.put(
        "probe.watt",
        &entry.replace("(module", "(module (distinct $Flag i32)"),
    );
    p.put("leaf.watt", &leaf(1));
    let report = p.read("out.json");
    p.put("extra.watt", suite);
    let out = cli_with_open_input(&p, &args, "gate.watt", suite, || {
        fs::rename(p.0.join("extra.watt"), &gate).unwrap();
        fs::remove_file(p.0.join("leaf.watt")).unwrap();
    });
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
    let log = String::from_utf8_lossy(&out.stderr);
    assert!(
        log.contains("coverage unavailable") && log.contains("leaf.watt"),
        "{log}"
    );
    assert_eq!(p.read("out.json"), report);
}

#[test]
fn saved_suite_alone_can_require_coverage_of_a_source_target() {
    let p = Project::new("saved-suite-coverage");
    let probe = r#"(module
  (func (export "probe") (result i32)
    (test $ok (args) (expect 17))
    (if (i32.const 0)
      (then (nop)))
    (i32.const 17)))"#;
    p.put(
        "source.watt",
        &format!(";; @coverage lines >= 100%\n{probe}"),
    );
    p.cli(
        &["test", "source.watt", "--emit-wasm", "-o", "suite.wasm"],
        0,
    );
    for (flag, code, coverage) in [
        ("0", 1, "FAIL coverage 2/3 lines, missing [5]"),
        ("1", 0, "PASS coverage 3/3 lines"),
    ] {
        p.put(
            "target.watt",
            &probe.replace("const 0", &format!("const {flag}")),
        );
        let mut args = vec!["test", "suite.wasm", "--target", "target.watt"];
        let implicit = p.cli(&args, code);
        assert!(implicit.contains(coverage), "{implicit}");
        args.push("--coverage");
        assert_eq!(p.cli(&args, code), implicit);
    }
}

#[test]
fn comparing_a_source_suite_with_a_saved_target_keeps_case_changes() {
    use serde_json::{json, Value};

    let p = Project::new("compare-saved-target");
    let requires = "(requires (i32.gt_s (local.get $x) (i32.const 0)))";
    let interface = format!("(interface $Api (func $id (param $x i32) (result i32) {requires}))");
    let checks = "(test-suite $Tests (target $Api) (test $id $small (args 3) (expect 3)))";
    let api = format!("{}\n{checks}", interface.replace(requires, ""));
    p.put("api.watt", &api);
    p.put("guarded.watt", &format!("{interface}\n{checks}"));
    p.put("wrong.watt", &api.replace("expect 3", "expect 8"));
    p.put(
        "id.watt",
        &format!(
            r#"(module
      (func $id (export "id") (param $x i32) (result i32)
        {requires}
        (property $positive (seed 19) (cases 1) (range 1 4) (oracle (local.get $x)))
        local.get $x))"#
        ),
    );
    p.cli(&["build", "id.watt", "-o", "id.wasm"], 0);
    let read = |file: &str| serde_json::from_slice::<Value>(&p.read(file)).unwrap();
    p.cli(
        &[
            "test", "api.watt", "--impl", "id.watt", "--report", "src.json",
        ],
        0,
    );
    let original = read("src.json");
    assert_eq!(
        original["contracts"]["id"]["properties"][0]["name"],
        "positive"
    );

    let compare = |suite: &str, target: &str, old: &str, file: &str, code| {
        let args = [
            "test",
            suite,
            "--impl",
            target,
            "--compare",
            old,
            "--report",
            file,
        ];
        let log = p.cli(&args, code);
        (read(file), log)
    };
    for (target, old, file) in [
        ("id.wasm", "src.json", "saved.json"),
        ("id.watt", "saved.json", "again.json"),
    ] {
        let (current, log) = compare("api.watt", target, old, file, 0);
        for key in ["suite_sha256", "implementation_sha256", "tests", "run"] {
            assert_eq!(current[key], original[key], "{key}");
        }
        assert_eq!(current["changes"], json!([]), "{log}");
        assert!(
            !log.contains("contract changed") && !log.contains("generator changed"),
            "{log}"
        );
    }

    // Both suite sources remain available, even across a target format change.
    let (bad, _) = compare("wrong.watt", "id.wasm", "src.json", "bad.json", 1);
    assert_eq!(
        bad["changes"],
        json!([
            "suite changed",
            "test_id@small: expectation changed from 3 to 8"
        ])
    );

    // With the same binary target on both sides, an added interface rule is real.
    let (_, log) = compare("guarded.watt", "id.wasm", "saved.json", "added.json", 0);
    assert!(log.contains("id: contract changed from null to "), "{log}");
}

#[test]
fn repeating_a_target_contract_does_not_hide_its_generator() {
    use serde_json::{json, Value};

    let p = Project::new("standalone-target-property");
    let implementation = r#"(module
      (func (export "id") (param $x i32) (result i32)
        (effects)
        (property $identity (seed 42) (cases 1) (range 0 1) (oracle (local.get $x)))
        local.get $x))"#;
    let suite = "(interface $Api (func $id (param $x i32) (result i32)))
      (test-suite $Checks (target $Api) (test $id $one (args 1) (expect 1)))";
    let repeated = suite.replace("(result i32)", "(result i32) (effects)");
    let run = |source: &str, file: &str, old: Option<&str>| {
        p.put("suite.watt", source);
        let mut args = vec![
            "test",
            "suite.watt",
            "--target",
            "id.watt",
            "--report",
            file,
        ];
        if let Some(old) = old {
            args.extend(["--compare", old]);
        }
        let log = p.cli(&args, 0);
        let report: Value = serde_json::from_slice(&p.read(file)).unwrap();
        // The implementation contributes declarations. Only suite cases run.
        assert_eq!(report["tests"].as_array().unwrap().len(), 1);
        assert_eq!(report["tests"][0]["id"], "test_id@one");
        assert_eq!(log.lines().filter(|l| l.starts_with("PASS ")).count(), 1);
        report
    };
    p.put("id.watt", implementation);
    let first = run(suite, "before.json", None);
    let properties = &first["contracts"]["id"]["properties"];
    assert_eq!(properties[0]["name"], "identity");
    assert_eq!(properties[0]["seed"], 42);
    for current in [
        run(&repeated, "copy.json", Some("before.json")),
        run(suite, "removed.json", Some("copy.json")),
    ] {
        assert_eq!(&current["contracts"]["id"]["properties"], properties);
        assert_eq!(current["changes"], json!([]));
        for key in ["suite_sha256", "implementation_sha256", "code_sha256"] {
            assert_eq!(current[key], first[key]);
        }
    }

    p.put("id.watt", &implementation.replace("seed 42", "seed 43"));
    let changed = run(&repeated, "changed.json", Some("copy.json"));
    assert_eq!(changed["contracts"]["id"]["properties"][0]["seed"], 43);
    assert_eq!(changed["changes"], json!(["id: generator changed"]));
}

#[test]
fn matching_generators_keep_the_first_span_and_distinct_seeds() {
    use serde_json::{json, Value};
    let p = Project::new("matching-generators");
    let generator = "(property $same (seed 42) (cases 1) (range 7 7) (oracle (local.get $x)))";
    let suite = format!(
        "(interface $Api (func $id (param $x i32) (result i32) (effects) {generator}))
         (test-suite $Checks (target $Api))"
    );
    let implementation = format!(
        r#"(module (func (export "id") (param $x i32) (result i32)
               (effects)
               {generator}
               local.get $x))"#
    );
    p.put("id.watt", &implementation);
    p.put("suite.watt", &suite);
    let report = || -> Value { serde_json::from_slice(&p.read("result.json")).unwrap() };
    for (first, option, other, text) in [
        ("id.watt", "--suite", "suite.watt", &implementation),
        ("suite.watt", "--impl", "id.watt", &suite),
    ] {
        p.cli(
            &["test", first, option, other, "--report", "result.json"],
            0,
        );
        let current = report();
        let properties = &current["contracts"]["id"]["properties"];
        assert_eq!(properties.as_array().unwrap().len(), 1);
        assert_eq!(
            properties[0]["span"]["start"],
            text.find(generator).unwrap()
        );
        assert_eq!(current["tests"].as_array().unwrap().len(), 1);
    }

    // Earlier combined reports retained both copies at their own offsets.
    let mut previous = report();
    let mut duplicate = previous["contracts"]["id"]["properties"][0].clone();
    duplicate["span"]["start"] = json!(implementation.find(generator).unwrap());
    previous["contracts"]["id"]["properties"]
        .as_array_mut()
        .unwrap()
        .push(duplicate);
    p.put("old.json", &previous.to_string());
    let args = [
        "test",
        "suite.watt",
        "--impl",
        "id.watt",
        "--compare",
        "old.json",
        "--report",
        "result.json",
    ];
    p.cli(&args, 0);
    assert_eq!(report()["changes"], json!([]));
    p.put("id.watt", &implementation.replace("seed 42", "seed 43"));
    p.cli(&args, 0);
    let current = report();
    let properties = &current["contracts"]["id"]["properties"];
    assert_eq!(properties.as_array().unwrap().len(), 2);
    assert_eq!(properties[0]["seed"], 42);
    assert_eq!(properties[1]["seed"], 43);
    assert_eq!(current["changes"], json!(["id: generator changed"]));
    assert_eq!(current["tests"], previous["tests"]);

    let saved = p.read("result.json");
    p.put(
        "id.watt",
        &implementation.replace("(effects)", "(effects global.read)"),
    );
    assert!(p.cli(&args, 2).contains("conflicting contracts"));
    assert_eq!(p.read("result.json"), saved);
}

#[test]
fn explicit_source_root_precedes_standalone_suite_reads_and_writes() {
    let p = Project::new("suite-edit-root");
    let source = "(interface $Api\n  ;; @returns {i32} Value.\n  (func $id (param i32) (result i32)))   \n\
                  (test-suite $Tests (target $Api)\n    (test $id $small (args 5) (expect 5)))   \n";
    let inside = "src/cases.watt";
    let outside = "src-extra/cases.watt";
    p.put(inside, source);
    p.put(outside, source);
    let query: serde_json::Value = serde_json::from_str(&p.cli(&["query", inside], 0)).unwrap();
    let edit = serde_json::json!({
        "revision": query["revision"],
        "edits": [{"id":"id/doc/returns", "old":"Value.", "value":"Copy."}]
    });
    p.put("edit.json", &edit.to_string());

    // A standalone suite has no entry module to compile after parsing.
    // Even preview and --check must honor the explicit source boundary.
    for cmd in [
        &["fmt", outside][..],
        &["fmt", outside, "--check"],
        &["fmt", outside, "--write"],
        &["expand", outside],
        &["patch", outside, "edit.json", "--write"],
        &["tool", "missing.wasm", outside, "--write"],
    ] {
        let err = p.cli(&[cmd, &["--root", "src"]].concat(), 2);
        assert!(err.contains("outside"), "{cmd:?}: {err}");
        assert_eq!(p.read(outside), source.as_bytes());
    }
    for root in ["missing", inside] {
        p.cli(&["fmt", "--root", root, inside, "--write"], 2);
        assert_eq!(p.read(inside), source.as_bytes());
    }
    let bench = source
        .replace("test-suite", "benchmark-suite")
        .replace("test $id $small", r#"benchmark $id "small""#);
    p.put("src-extra/bench.watt", &bench);
    p.cli(
        &["fmt", "--root", "src", "src-extra/bench.watt", "--write"],
        2,
    );
    assert_eq!(p.read("src-extra/bench.watt"), bench.as_bytes());
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        symlink("../src-extra", p.0.join("src/sub")).unwrap();
        symlink("cases.watt", p.0.join("src/alias.watt")).unwrap();
        for path in ["src/sub/cases.watt", "src/alias.watt"] {
            p.cli(&["fmt", "--root", "src", path, "--write"], 2);
        }
        assert!(p.0.join("src/alias.watt").is_symlink());
        assert_eq!(p.read(outside), source.as_bytes());
        assert_eq!(p.read(inside), source.as_bytes());
    }

    p.cli(
        &["patch", inside, "edit.json", "--root", "src", "--write"],
        0,
    );
    assert_eq!(p.read(inside), source.replace("Value.", "Copy.").as_bytes());
    let preview = p.cli(&["fmt", "--root", "src", inside], 0);
    assert_ne!(p.read(inside), preview.as_bytes());
    p.cli(&["fmt", "--root", "src", inside, "--write"], 0);
    assert_eq!(p.read(inside), preview.as_bytes());
    p.cli(&["fmt", "--check", inside, "--root", "src"], 0);
}

#[test]
fn shared_macro_body_does_not_cover_an_uncalled_call_site() {
    let p = Project::new("macro-call-site-coverage");
    let source = r#";; @coverage lines >= 100%
(module
  (macro $seven (result i32) (i32.const 7))
  (func $left (export "left") (result i32)
    ($seven))
  (func $right (export "right") (result i32)
    ($seven)))
"#;
    // The helper has one body but the two original call sites are independent.
    // In particular, running only the second must not mark the first as hit.
    for (left, right, missing) in [
        (false, true, vec![5]),
        (true, false, vec![7]),
        (true, true, vec![]),
    ] {
        let mut text = source.to_owned();
        for (tested, name) in [(left, "left"), (right, "right")] {
            if tested {
                let signature = format!("(export \"{name}\") (result i32)");
                text = text.replace(&signature, &format!("{signature} (test (args) (expect 7))"));
            }
        }
        p.put("calls.watt", &text);
        let passed = missing.is_empty();
        let log = p.cli(
            &["test", "calls.watt", "--report", "run.json", "--no-cache"],
            if passed { 0 } else { 1 },
        );
        let report: serde_json::Value = serde_json::from_slice(&p.read("run.json")).unwrap();
        assert_eq!(report["run"]["passed"], passed, "{log}");
        assert_eq!(
            report["run"]["coverage"],
            serde_json::json!({
                "minimum": 100, "total": 2, "covered": 2 - missing.len(),
                "missing": missing, "passed": passed
            }),
            "{log}"
        );
    }
}

#[test]
fn nested_macro_calls_keep_their_own_coverage_lines() {
    let p = Project::new("nested-macro-call-sites");
    let source = r#";; @coverage lines >= 100%
(module
  (macro $branch (param $which i32) (result i32)
    (if (result i32) (local.get $which)
      (then ($"se\76en"))
      (else ($seven))))
  (macro $seven (result i32) (i32.const 7))
  (func (export "pick") (param i32) (result i32)
    (test (args 0) (expect 7))
    ($branch (local.get 0))))
"#;
    for (argument, missing) in [(0, 5), (1, 6)] {
        let text = source.replace("args 0", &format!("args {argument}"));
        p.put("pick.watt", &text.replace('\n', "\r\n"));
        let log = p.cli(&["test", "pick.watt", "--no-cache"], 1);
        assert!(
            log.contains(&format!("2/3 lines, missing [{missing}]")),
            "{log}"
        );
    }
    p.put(
        "pick.watt",
        &source.replace(
            "(test (args 0)",
            "(test (args 1) (expect 7)) (test (args 0)",
        ),
    );
    let log = p.cli(&["test", "pick.watt", "--no-cache"], 0);
    assert!(log.contains("3/3 lines"), "{log}");
}

#[cfg(unix)]
#[test]
fn profile_keeps_the_entry_read_before_typed_compilation() {
    let p = Project::new("profile-first-read");
    let entry = "pkg/input.watt";
    for (first, old, new) in [
        (
            include_str!("../examples/hello.wat"),
            "i32.const 42",
            "i32.const 43",
        ),
        (
            include_str!("../examples/types/generics.watt"),
            "i64.const 10",
            "i64.const 11",
        ),
    ] {
        assert_eq!(first.matches(old).count(), 1);
        let next = first.replace(old, new);
        p.put(entry, first);
        p.put("save.watt", &next);
        let out = cli_with_replaced_input(
            &p,
            &["profile", entry, "--root", "pkg", "--no-sampling", "--json"],
            entry,
            first,
            "save.watt",
        );
        assert!(out.status.success(), "{out:?}");
        let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        // A second read would run the saved program, which returns 43.
        assert_eq!(report["results"], serde_json::json!([42]));
        assert_eq!(p.read(entry), next.as_bytes());
    }
}

#[cfg(unix)]
fn cli_with_replaced_input(
    p: &Project,
    args: &[&str],
    path: &str,
    first: &str,
    replacement: &str,
) -> std::process::Output {
    cli_with_open_input(p, args, path, first, || {
        fs::rename(p.0.join(replacement), p.0.join(path)).unwrap();
    })
}

#[cfg(unix)]
fn cli_with_open_input(
    p: &Project,
    args: &[&str],
    path: &str,
    first: &str,
    after_open: impl FnOnce(),
) -> std::process::Output {
    use std::{
        io::Write,
        process::{Command, Stdio},
        sync::mpsc,
        time::Duration,
    };

    let entry = p.0.join(path);
    fs::remove_file(&entry).unwrap();
    assert!(Command::new("mkfifo")
        .arg(&entry)
        .status()
        .unwrap()
        .success());
    let mut child = Command::new(env!("CARGO_BIN_EXE_watt"))
        .args(args)
        .env_remove("WATT_BUILD_CACHE_DIR")
        .env_remove("WATT_TEST_CACHE_DIR")
        .current_dir(&p.0)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let (tx, rx) = mpsc::channel();
    let pipe = entry.clone();
    std::thread::spawn(move || {
        let _ = tx.send(fs::OpenOptions::new().write(true).open(pipe));
    });
    let Ok(Ok(mut writer)) = rx.recv_timeout(Duration::from_secs(10)) else {
        let _ = child.kill();
        let _ = child.wait();
        panic!("CLI did not open the entry");
    };
    // Any reopen sees the second revision before the first read finishes.
    after_open();
    writer.write_all(first.as_bytes()).unwrap();
    drop(writer);
    child.wait_with_output().unwrap()
}

#[cfg(unix)]
#[test]
fn saving_a_link_during_the_read_does_not_hide_a_separate_target() {
    let p = Project::new("inline-target-alias");
    let first = r#"(module (func (export "id") (param i32) (result i32)
        (test (args 5) (expect 1))
        (benchmark "fixture" (args 5) (expect 1)) i32.const 0))"#;
    p.put("other.watt", &first.replace("i32.const 0", "i32.const 1"));
    for verb in ["bench", "test"] {
        p.put("input.watt", first);
        std::os::unix::fs::symlink("other.watt", p.0.join("save.watt")).unwrap();
        let out = cli_with_replaced_input(
            &p,
            &[verb, "input.watt", "--target", "other.watt"],
            "input.watt",
            first,
            "save.watt",
        );
        assert!(out.status.success(), "{out:?}");
        fs::remove_file(p.0.join("input.watt")).unwrap();
    }
}

#[cfg(unix)]
#[test]
fn benchmarking_a_source_against_itself_keeps_the_first_snapshot() {
    let p = Project::new("bench-self-target");
    let revision = |value| {
        format!(
            r#"(module (func (export "id") (param i32) (result i32)
              (benchmark "fixture" (args 5) (expect {})) i32.const {value}))"#,
            1 - value
        )
    };
    for (value, target) in [(0, "input.watt"), (1, "./input.watt")] {
        let first = revision(value);
        let second = revision(1 - value);
        p.put("input.watt", &first);
        p.put("other.watt", &second);
        let mut args = [
            "bench",
            "input.watt",
            "--iterations",
            "1",
            "--samples",
            "1",
            "--json",
            "--report",
            "out.json",
            "--target",
            "other.watt",
        ];
        // Only a deliberately different implementation satisfies the fixture.
        p.cli(&args, 0);
        let prior = p.read("out.json");
        let report: serde_json::Value = serde_json::from_slice(&prior).unwrap();
        assert_eq!(report["runtime"][0]["result"], 1 - value);
        *args.last_mut().unwrap() = target;
        let error = p.cli(&args, 2);
        assert!(error.contains("fixture: expected"), "{error}");
        let out = cli_with_replaced_input(&p, &args, "input.watt", &first, "other.watt");
        assert_eq!(out.status.code(), Some(2), "{out:?}");
        assert!(out.stdout.is_empty());
        assert_eq!(out.stderr, error.as_bytes());
        assert_eq!(p.read("out.json"), prior);
        assert_eq!(p.read("input.watt"), second.as_bytes());
    }
}

#[cfg(unix)]
#[test]
fn testing_a_source_against_itself_keeps_the_first_snapshot() {
    let p = Project::new("source-self-target");
    let revision = |value| {
        format!(
        "(module (func (export \"f\") (result i32)\n  (test $one (args) (expect {}))\n  i32.const {value}))\n",
        1 - value
    )
    };
    for (value, target, coverage) in [(0, "in.watt", false), (1, "./in.watt", true)] {
        let first = revision(value);
        let second = revision(1 - value);
        p.put("in.watt", &first);
        p.put("other.watt", &second);
        let mut args = vec![
            "test",
            "in.watt",
            "--target",
            target,
            "--report",
            "cases.json",
        ];
        if coverage {
            args.push("--coverage");
        }
        let log = p.cli(&args, 1);
        assert!(log.contains("FAIL test_f@one"), "{log}");
        let report = p.read("cases.json");
        for invalid in ["in.watt/", "in.watt/."] {
            p.cli(
                &[
                    "test",
                    "in.watt",
                    "--target",
                    invalid,
                    "--report",
                    "cases.json",
                ],
                2,
            );
            assert_eq!(p.read("cases.json"), report);
        }
        // Both revisions fail on their own. Pairing the first test with the
        // second implementation is valid only for a separate target file.
        let other = p.cli(&["test", "in.watt", "--target", "other.watt"], 0);
        assert!(other.contains("PASS test_f@one"), "{other}");

        fs::remove_file(p.0.join("cases.json")).unwrap();
        let output = cli_with_replaced_input(&p, &args, "in.watt", &first, "other.watt");
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert_eq!([output.stdout, output.stderr].concat(), log.as_bytes());
        assert_eq!(p.read("cases.json"), report);
        assert_eq!(p.read("in.watt"), second.as_bytes());
    }
}

#[cfg(unix)]
#[test]
fn piped_source_cannot_overwrite_its_imports() {
    let p = Project::new("piped-source-outputs");
    let source = include_str!("../examples/link/src/main.watt");
    let library = include_str!("../examples/link/lib/math.watt");
    let entry = "src/main.watt";
    let leaf = "lib/math.watt";
    p.put(entry, source);
    p.put(leaf, library);
    p.put(
        "tests.watt",
        r#"(interface $I (func $main (result i32)))
        (test-suite $T (target $I) (test $main (args) (expect 8)))"#,
    );
    p.cli(&["build", entry, "-o", "reference.wasm"], 0);
    let from_pipe = |args: &[&str]| {
        // Reopening the path would miss the import seen by the compiler.
        p.put("next.watt", "(module)");
        cli_with_replaced_input(&p, args, entry, source, "next.watt")
    };

    for args in [
        &["build", entry, "-o", leaf][..],
        &["test", entry, "--report", leaf],
        &["test", "tests.watt", "--target", entry, "--report", leaf],
        &["profile", entry, "--pprof", leaf, "--no-sampling"],
        &["profile", entry, "--report", leaf, "--no-sampling"],
        &[
            "test",
            entry,
            "--emit-wasm",
            "-o",
            "suite.wasm",
            "--report",
            leaf,
        ],
    ] {
        let out = from_pipe(args);
        assert_eq!(p.read(leaf), library.as_bytes(), "{args:?}");
        assert!(!p.0.join("suite.wasm").try_exists().unwrap());
        assert_eq!(out.status.code(), Some(2), "{out:?}");
        assert!(out.stdout.is_empty(), "{out:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("refusing to overwrite input"),
            "{out:?}"
        );
    }
    for existing in [false, true] {
        if existing {
            p.put("other.wasm", "previous");
        }
        let out = from_pipe(&["build", entry, "-o", "other.wasm"]);
        assert!(out.status.success(), "{out:?}");
        assert_eq!(p.read("other.wasm"), p.read("reference.wasm"));
        assert_eq!(p.read(leaf), library.as_bytes());
    }
}

#[cfg(unix)]
#[test]
fn profile_keeps_the_root_used_to_open_the_source() {
    use std::os::unix::fs::symlink;
    let p = Project::new("profile-root-swap");
    let first = include_str!("../examples/hello.wat");
    p.put("one/entry.wat", first);
    p.put("two/entry.wat", &first.replace("42", "17"));
    symlink("one", p.0.join("current")).unwrap();
    let args = [
        "profile",
        "current/entry.wat",
        "--root",
        "current",
        "--no-sampling",
        "--json",
        "--pprof",
        "trace.pb",
    ];
    let report: serde_json::Value = serde_json::from_str(&p.cli(&args, 0)).unwrap();
    assert_eq!(report["sites"][0]["file"], "one/entry.wat");
    let profile = p.read("trace.pb");
    let out = cli_with_open_input(&p, &args, "one/entry.wat", first, || {
        symlink("two", p.0.join("next")).unwrap();
        fs::rename(p.0.join("next"), p.0.join("current")).unwrap();
    });
    assert!(out.status.success(), "{out:?}");
    let observed: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    for key in ["results", "sites", "wasm_sha256", "instrumented_sha256"] {
        assert_eq!(observed[key], report[key], "{key}");
    }
    assert_eq!(p.read("trace.pb"), profile);
}

#[test]
fn constant_assertions_must_occupy_instruction_positions() {
    let p = Project::new("assert-instruction-positions");
    // All these bodies become valid WAT if the assertion is erased first.
    // In particular, a folded operand sequence can include a void instruction,
    // but an immediate and the instruction expecting it cannot be separated.
    let valid = [
        ("raw.wat", "(result i32) i32.const 17"),
        ("body.watt", "(result i32) @ i32.const 17"),
        (
            "block.watt",
            "(result i32) (block (result i32) @ (i32.const 17))",
        ),
        (
            "folded.watt",
            "(result i32) (i32.add (i32.const 8) @ (i32.const 9))",
        ),
        (
            "stack.watt",
            "(result i32) i32.const 8 @ i32.const 9 i32.add",
        ),
    ];
    let invalid = [
        ("result.watt", "(result @ i32) i32.const 17"),
        ("param.watt", "(param i32 @ i32) (result i32) i32.const 17"),
        ("local.watt", "(result i32) (local i32 @ i32) i32.const 17"),
        // A mistaken write must be distinguishable from the valid result 17.
        ("literal.watt", "(result i32) i32.const @ 23"),
        ("list.watt", "(result i32) (i32.const @ 17)"),
        (
            "name.watt",
            "(param $amount i32) (result i32) local.get @ $amount",
        ),
        ("call.watt", "(result i32) call @ $helper"),
        ("late.watt", "(result i32) @ (local $v i32) i32.const 17"),
    ];
    let mut args = vec!["lint", "--batch", "--strict", "--json", "--"];
    for (name, body) in valid.into_iter().chain(invalid) {
        let body = body.replace('@', "(assert (i32.const 1))");
        let text = format!(
            "(module\r\n  ;; café 🍀\r\n  (func $helper (result i32) i32.const 17)\r\n\
             (func $probe (export \"probe\") {body}))\r\n"
        );
        p.put(name, &text);
        args.push(name);
    }
    let report = p.cli(&args, 1);
    let mut rows = report.lines();
    for (name, _) in valid.into_iter().chain(invalid) {
        let row: serde_json::Value = serde_json::from_str(rows.next().unwrap()).unwrap();
        assert_eq!(row["file"], name);
        let diagnostics = row["diagnostics"].as_array().unwrap();
        if valid.iter().any(|(file, _)| *file == name) {
            assert!(diagnostics.is_empty(), "{row}");
        } else {
            assert_eq!(diagnostics.len(), 1, "{row}");
            assert_eq!(diagnostics[0]["code"], "INVALID_SOURCE", "{row}");
            assert_eq!(diagnostics[0]["span"]["line"], 4, "{row}");
        }
    }
    assert!(rows.next().is_none());

    let build = |file, code| p.cli(&["build", file, "--no-cache", "-o", "out.wasm"], code);
    build("raw.wat", 0);
    let reference = p.read("out.wasm");
    build("body.watt", 0);
    assert_eq!(p.read("out.wasm"), reference);
    build("literal.watt", 2);
    assert_eq!(p.read("out.wasm"), reference);
}

#[test]
fn contract_annotations_cannot_split_a_flat_instruction() {
    let p = Project::new("contract-declaration-prefix");
    let write = |body: &str| {
        p.put(
            "id.watt",
            &format!(
                "(module (func (export \"id\") (param $v i32) (result i32)\r\n\
                 (test (args 5) (expect 5))\r\n(; π ;) {body}))"
            ),
        );
    };
    let emit = ["test", "id.watt", "--emit-wasm", "-o", "tests.wasm"];
    for clause in [
        "(effects)",
        "(requires (i32.gt_s (local.get $v) (i32.const 0)))",
        "(ensures (i32.eq (local.get $result) (local.get $v)))",
        "(property $id (seed 11) (cases 1) (range 1 1) (oracle (local.get $v)))",
    ] {
        write(&format!("{clause} local.get $v"));
        p.cli(&emit, 0);
        let suite = p.read("tests.wasm");
        for invalid in [
            format!("local.get {clause} $v"),
            format!("(local.get $v) {clause}"),
        ] {
            write(&invalid);
            p.cli(&emit, 2);
            assert_eq!(p.read("tests.wasm"), suite);
            let view: serde_json::Value =
                serde_json::from_str(&p.cli(&["query", "id.watt"], 0)).unwrap();
            let diagnostic = &view["diagnostics"][0];
            assert_eq!(diagnostic["code"], "INVALID_SOURCE", "{view}");
            assert_eq!(diagnostic["span"]["line"], 3, "{view}");
        }
    }
}

#[test]
fn inline_tests_and_benchmarks_must_precede_instructions() {
    let p = Project::new("declaration-prefix");
    let example = include_str!("../examples/measure/square.watt");
    let folded = "(i32.mul (local.get $x) (local.get $x))";
    let flat = "local.get $x local.get $x i32.mul";
    let file = "square.watt";
    let output = "cases.wasm";
    for (command, prefix) in [("test", "(test "), ("bench", "(benchmark \"small\"")] {
        let emit = [command, file, "--emit-wasm", "-o", output];
        p.put(file, example);
        p.cli(&emit, 0);
        let reference = p.read(output);
        let (header, end) = example.split_once(folded).unwrap();
        p.put(file, &format!("{header}{flat}{end}"));
        p.cli(&emit, 0);
        assert_eq!(p.read(output), reference);

        // Move only the declaration. Blind erasure used to recover the
        // working multiplication and even produce a passing test result.
        let case = header
            .lines()
            .map(str::trim)
            .find(|s| s.starts_with(prefix))
            .unwrap();
        let header = header.replacen(case, "", 1);
        for body in [
            format!("{folded} {case}"),
            format!("local.get {case} $x local.get $x i32.mul"),
            format!("local.get $x {case} local.get $x i32.mul"),
        ] {
            p.put(file, &format!("{header}{body}{end}"));
            p.put(output, "previous");
            p.cli(&emit, 2);
            assert_eq!(p.read(output), b"previous", "{body}");
            if command == "test" {
                p.cli(&["test", file, "--no-cache"], 2);
            }
        }
    }
}

#[test]
fn suite_identifiers_locate_the_invalid_name_or_target() {
    let p = Project::new("suite-name-location");
    let good = ";; 🌍\r\n(interface $Api)\r\n(test-suite $Run (target $\"A\\70i\"))";
    p.put("api.watt", good);
    p.cli(&["check", "api.watt"], 0);
    for (from, to, at) in [
        ("$Api", "$", "$"),
        ("$Run", "$\"\"", "$\"\""),
        ("$Run", "$\"\\ff\"", "$\"\\ff\""),
        ("$\"A\\70i\"", "$api", "(target"),
        ("$\"A\\70i\"", "$", "(target"),
    ] {
        let text = good.replace(from, to);
        let before = &text[..text.find(at).unwrap()];
        let line = before.matches('\n').count() + 1;
        let column = before.rsplit('\n').next().unwrap().chars().count() + 1;
        p.put("api.watt", &text);
        for command in ["check", "query", "review"] {
            let error = p.cli(&[command, "api.watt"], 2);
            assert!(error.contains(&format!("{line}:{column}:")), "{error}");
        }
    }
}

#[test]
fn unknown_suite_members_cannot_add_a_verdict_line() {
    let p = Project::new("suite-member-lines");
    let source = "(interface $Api (func $read (result i32)))\r\n\
                  (test-suite $Checks (target $Api)\r\n  (test $read (args) (expect 7)))";
    let emit = ["test", "checks.watt", "--emit-wasm", "-o", "suite.wasm"];
    p.put("checks.watt", source);
    p.cli(&emit, 0);
    let saved = p.read("suite.wasm");
    for (name, shown) in [
        ("$other", "other"),
        (
            r#"$"other\0aPASS forged (1)\0d\u{2028}Å""#,
            r"other\nPASS forged (1)\r\u{2028}Å",
        ),
    ] {
        p.put(
            "checks.watt",
            &source.replace("test $read", &format!("test {name}")),
        );
        for args in [&["check", "checks.watt"][..], &emit[..]] {
            let error = p.cli(args, 2);
            assert_eq!(
                error.lines().next().unwrap(),
                format!("error: 3:3: unknown interface member {shown}")
            );
            assert!(
                !error.lines().any(|line| line.starts_with("PASS ")),
                "{error}"
            );
        }
        assert_eq!(p.read("suite.wasm"), saved);

        // A successful binding followed by an invalid expectation
        // includes the decoded name in a different error context.
        let bound = source.replace("$read", name);
        p.put("checks.watt", &bound);
        p.cli(&["check", "checks.watt"], 0);
        p.put("checks.watt", &bound.replace("expect 7", "expect 7.5"));
        let error = p.cli(&emit, 2);
        assert!(
            error.contains(&format!("invalid standalone test for ${shown}:")),
            "{error}"
        );
        assert!(error.contains("invalid expectation"), "{error}");
        assert!(
            !error.lines().any(|line| line.starts_with("PASS ")),
            "{error}"
        );
        assert_eq!(p.read("suite.wasm"), saved);
    }
}

#[test]
fn an_external_declaration_cannot_retype_an_inline_trap_case() {
    let p = Project::new("trap-result-abi");
    p.put(
        "entry.watt",
        r#"(module (func (export "div") (param i32 i32) (result i32)
          (test $zero (args 8 0) (expect (trap integer-divide-by-zero)))
          local.get 0 local.get 1 i32.div_s))"#,
    );
    let api = "(interface $Api (func $div (param i32 i32) (result i32)))
               (test-suite $Checks (target $Api))";
    p.put("same.watt", api);
    p.put("wide.watt", &api.replace("result i32", "result i64"));
    let wide = r#"(module (func (export "div") (param i32 i32) (result i64)
          local.get 0 local.get 1 i32.div_s i64.extend_i32_s))"#;
    p.put("replacement.watt", wide);
    p.put(
        "exact.watt",
        &wide
            .replace("result i64", "result i32")
            .replace(" i64.extend_i32_s", ""),
    );
    p.cli(
        &[
            "build",
            "replacement.watt",
            "--no-cache",
            "-o",
            "replacement.wasm",
        ],
        0,
    );
    let merged = |suite: &str, target: &str, status| {
        p.cli(
            &[
                "test",
                "entry.watt",
                "--suite",
                suite,
                "--target",
                target,
                "--report",
                "cases.json",
            ],
            status,
        )
    };
    assert!(merged("same.watt", "exact.watt", 0).contains("PASS test_div@zero"));
    let previous = p.read("cases.json");
    let report: serde_json::Value = serde_json::from_slice(&previous).unwrap();
    assert_eq!(report["tests"][0]["result"], "i32");

    // A trap wrapper drops the return value. The module can validate with
    // either result type, but the case still requires its original ABI.
    for target in ["replacement.watt", "replacement.wasm"] {
        let direct = p.cli(&["test", "entry.watt", "--target", target], 2);
        assert!(
            direct.contains("incompatible binding target.div"),
            "{direct}"
        );
        let err = merged("wide.watt", target, 2);
        assert!(
            err.contains("signature") || err.contains("incompatible"),
            "{err}"
        );
        assert!(err.contains("div") && !err.contains("PASS "), "{err}");
        assert_eq!(p.read("cases.json"), previous);
    }
    p.put(
        "returns.watt",
        r#"(module (func (export "div") (param i32 i32) (result i32) i32.const 0))"#,
    );
    assert!(merged("same.watt", "returns.watt", 1).contains("FAIL test_div@zero"));
}

#[test]
fn standalone_suites_check_unused_interface_types_before_emission() {
    let p = Project::new("unused-interface-types");
    for (command, example) in [
        ("test", include_str!("../examples/agent/checks.watt")),
        (
            "bench",
            include_str!("../examples/measure/square-bench.watt"),
        ),
    ] {
        let suite = |signature: &str| {
            let text = example.replacen(
                "(interface $Math",
                &format!("(interface $Math\r\n  (func $extra {signature})"),
                1,
            );
            assert_ne!(text, example);
            p.put("cases.watt", &text);
        };
        let emit = [command, "cases.watt", "--emit-wasm", "-o", "saved.wasm"];
        // No case calls $extra. Its numeric signature need not have the
        // scalar result shape of the functions the harness actually calls.
        suite("(param f64) (result i32 i64)");
        p.cli(&["check", "cases.watt"], 0);
        p.cli(&emit, 0);
        let saved = p.read("saved.wasm");
        assert!(saved.starts_with(b"\0asm"));

        for (signature, operand) in [
            ("(param i32 v128) (result i32)", "v128"),
            ("(param funcref) (result i32)", "funcref"),
            ("(param $x i32) (result i32 externref)", "externref"),
        ] {
            suite(signature);
            let message = p.cli(&["check", "cases.watt"], 2);
            assert!(message.contains("require numeric types"), "{message}");
            if operand == "v128" {
                assert!(message.contains("found v128"), "{message}");
            }
            let text = String::from_utf8(p.read("cases.watt")).unwrap();
            let start = text.find(operand).unwrap();
            let view: serde_json::Value =
                serde_json::from_str(&p.cli(&["query", "cases.watt"], 0)).unwrap();
            let error = &view["diagnostics"][0];
            assert_eq!(error["code"], "INVALID_SOURCE");
            assert_eq!(error["span"]["start"], start);
            assert_eq!(error["span"]["end"], start + 1);
            p.cli(&emit, 2);
            assert_eq!(p.read("saved.wasm"), saved, "{command} {signature}");
        }
    }
}

#[test]
fn suite_extraction_rejects_malformed_unused_members_at_the_declaration() {
    let p = Project::new("unused-member-declaration");
    for (command, suite) in [
        (
            "test",
            "(test-suite $Checks (target $Api) (test $id (args 7) (expect 7)))",
        ),
        (
            "bench",
            r#"(benchmark-suite $Checks (target $Api) (benchmark $id "id" (args 7) (expect 7)))"#,
        ),
    ] {
        let emit = [command, "cases.watt", "--emit-wasm", "-o", "saved.wasm"];
        let put = |member: &str| {
            let text = format!(
                "(interface $Api\r\n  (func $id (param i32) (result i32))\r\n  {member})\r\n{suite}"
            );
            p.put("cases.watt", &text);
        };
        put("(func $extra (param i32))");
        p.cli(&emit, 0);
        let saved = p.read("saved.wasm");
        for (member, reason) in [
            ("(func (param i32))", "expected named function"),
            ("(func $extra (param i33))", "invalid interface signature"),
        ] {
            put(member);
            let error = p.cli(&emit, 2);
            assert!(error.contains(&format!("3:3: {reason}")), "{error}");
            assert_eq!(p.read("saved.wasm"), saved);
        }
    }
}

#[test]
fn a_trapping_postcondition_identifies_the_case_that_supplied_the_result() {
    let p = Project::new("postcondition-case-trap");
    let signature =
        "(param i32) (result i32) (ensures (i32.div_s (i32.const 6) (local.get $result)))";
    let emit = ["test", "cases.watt", "--emit-wasm", "-o", "saved.wasm"];
    for (header, case, end) in [
        (
            format!(r#"(module (func (export "id") {signature}"#),
            "(test",
            "local.get 0))",
        ),
        (
            format!("(interface $Api (func $id {signature})) (test-suite $Checks (target $Api)"),
            "(test $id",
            ")",
        ),
    ] {
        let good = format!(
            "{header}\r\n  {case} $first (args 1) (expect 1)) ;; π\r\n  {case} $last (args 2) (expect 2))\r\n{end}"
        );
        p.put("cases.watt", &good);
        p.cli(&emit, 0);
        let saved = p.read("saved.wasm");
        let bad = good.replace("(expect 2)", "(expect 0)");
        let start = bad.rfind(case).unwrap();
        p.put("cases.watt", &bad);
        let error = p.cli(&emit, 2);
        let reason = "3:3: postcondition evaluation failed for test_id@last";
        assert!(
            error.contains(reason) && error.contains("predicate trapped"),
            "{error}"
        );
        assert_eq!(p.read("saved.wasm"), saved);
        let view: serde_json::Value =
            serde_json::from_str(&p.cli(&["query", "cases.watt"], 0)).unwrap();
        let issue = &view["diagnostics"][0];
        assert_eq!(issue["code"], "INVALID_SOURCE");
        assert_eq!(
            issue["span"],
            serde_json::json!({"line":3,"column":3,"start":start,"end":start+1}),
            "{issue}"
        );
        if case == "(test $id" {
            for (from, to, reason) in [
                ("(args 2)", "(args 2.5)", "3:3: invalid argument"),
                (
                    "(expect 2)",
                    "(expect (trap other))",
                    "3:3: unsupported expected trap other",
                ),
            ] {
                p.put("cases.watt", &good.replace(from, to));
                let error = p.cli(&emit, 2);
                assert!(error.contains(reason), "{error}");
                assert_eq!(p.read("saved.wasm"), saved);
            }
        }
    }
}

#[test]
fn command_limits_only_replace_compatible_exported_globals() {
    let p = Project::new("limit-globals");
    for (ty, op, cases, explain) in [
        ("(mut i32)", "i32", 17, 512),
        ("i32", "i32", 4, 9),
        ("(mut i64)", "i64", 4, 9),
    ] {
        p.put(
            "cmd.wat",
            &format!(
                r#"(module
          (memory (export "memory") 1)
          (global $cases (export "watt_test_cases") {ty} ({op}.const 4))
          (global $bytes (export "watt_explain_bytes") {ty} ({op}.const 9))
          (func (export "_start")
            global.get $cases {op}.const {cases} {op}.ne if unreachable end
            global.get $bytes {op}.const {explain} {op}.ne if unreachable end))"#
            ),
        );
        p.cli(&["build", "cmd.wat", "-o", "cmd.wasm"], 0);
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_watt"))
            .current_dir(&p.0)
            .env("WATT_TEST_CASES", "17")
            .env("WATT_EXPLAIN_BYTES", "512")
            .args(["run", "--wasi", "cmd.wasm", "--", "explain"])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{ty}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.stdout.is_empty());
    }
}
