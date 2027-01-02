mod common;
use common::Project;
use serde_json::{json, Value};

const ID: &str = include_str!("../examples/proof/identity.wat");
const SPEC: &str = include_str!("../examples/proof/identity-spec.watt");
const BAD: &str = include_str!("../examples/proof/increment.wat");
const INLINE: &str = include_str!("../examples/proof/inline.watt");

fn read(p: &Project, name: &str) -> Value {
    serde_json::from_slice(&p.read(name)).unwrap()
}
fn save(p: &Project, v: &Value) {
    p.put("cert", &v.to_string());
}
fn setup(name: &str) -> Project {
    let p = Project::new(name);
    p.put("id.wat", ID);
    p.put("spec.watt", SPEC);
    p
}
fn prove(p: &Project, code: i32) -> String {
    p.cli(
        &[
            "prove",
            "id.wat",
            "--claims",
            "spec.watt",
            "-o",
            "cert",
            "--report",
            "result",
        ],
        code,
    )
}
fn verify(p: &Project, code: i32) -> String {
    p.cli(
        &[
            "verify",
            "id.wat",
            "--claims",
            "spec.watt",
            "--certificate",
            "cert",
        ],
        code,
    )
}
fn build(p: &Project, code: i32) -> String {
    p.cli(
        &[
            "build",
            "id.wat",
            "--claims",
            "spec.watt",
            "--require-verified",
            "--certificate",
            "cert",
            "-o",
            "id.wasm",
        ],
        code,
    )
}

#[test]
fn check_identity_and_replay_stale_counterexample() {
    let p = setup("proof");
    let status = prove(&p, 0);
    assert!(status.contains("wasm identity proved") && status.contains("ir identity unknown"));
    let first = p.read("cert");
    let cert = read(&p, "cert");
    assert_eq!(
        cert["entries"][0]["evidence"]["steps"],
        json!([{"at":3,"operand":"arg0","rule":"add-zero-right"}])
    );
    prove(&p, 0);
    assert_eq!(first, p.read("cert"));
    verify(&p, 0);
    build(&p, 0);
    let bytes = p.read("id.wasm");
    p.cli(&["build", "id.wat", "-o", "ordinary.wasm"], 0);
    assert_eq!(bytes, p.read("ordinary.wasm"));
    let raw: Value = serde_json::from_str(&p.cli(
        &[
            "verify",
            "id.wasm",
            "--claims",
            "spec.watt",
            "--certificate",
            "cert",
            "--json",
        ],
        0,
    ))
    .unwrap();
    assert_eq!(raw["accepted"], true);
    assert_eq!(raw["claims"][0]["status"], "proved");
    assert_eq!(raw["claims"][0]["scope"], "wasm");
    assert_eq!(raw["claims"][0]["dependencies"], json!([]));
    assert_eq!(
        raw["claims"][0]["artifact_sha256"].as_str().unwrap().len(),
        64
    );
    p.put("id.wat", BAD);
    assert!(verify(&p, 1).contains("stale certificate"));
    assert!(build(&p, 1).contains("unknown"));
    assert_eq!(p.read("id.wasm"), bytes);
    assert!(prove(&p, 1).contains("disproved"));
    let witness = read(&p, "cert");
    assert_eq!(
        witness["entries"][0]["evidence"],
        json!({"kind":"counterexample","inputs":[0]})
    );
    assert_eq!(
        read(&p, "result")["claims"][1]["evidence"],
        json!({"actual":1,"inputs":[0]})
    );
    assert!(verify(&p, 1).contains("replayed counterexample"));
    let refused = build(&p, 1);
    assert!(refused.contains("wasm identity unknown: verified builds reject counterexample"));
    assert!(!refused.contains("replayed") && !refused.contains("disproved"));
    assert_eq!(p.read("id.wasm"), bytes);
    // Rebinding a real proof to the mutated module cannot repair the invalid step.
    let mut forged = witness;
    forged["entries"][0]["evidence"] = cert["entries"][0]["evidence"].clone();
    save(&p, &forged);
    assert!(verify(&p, 1).contains("invalid rule"));
    assert!(build(&p, 1).contains("invalid rule"));
    assert_eq!(p.read("id.wasm"), bytes);
}

#[test]
fn verified_build_rechecks_proofs_independently_of_the_build_cache() {
    let p = setup("proof-cache");
    let cache = Project::new("proof-store");
    let cli = |output: &str, args: &[&str], code| {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_watt"))
            .current_dir(&p.0)
            .env("WATT_BUILD_CACHE_DIR", &cache.0)
            .env_remove("WATT_BUILD_CACHE_BYTES")
            .args(["build", "id.wat", "-o", output])
            .args(args)
            .output()
            .unwrap();
        let err = String::from_utf8(out.stderr).unwrap();
        assert_eq!(out.status.code(), Some(code), "{err}");
        (String::from_utf8(out.stdout).unwrap(), err)
    };
    let verified = [
        "--claims",
        "spec.watt",
        "--require-verified",
        "--certificate",
        "cert",
    ];
    let mut previous = Vec::new();
    for (source, code) in [(ID, 0), (BAD, 1)] {
        // Force typed compilation. A raw seed build bypasses the cache.
        p.put(
            "id.wat",
            &source.replacen("(module", "(module (distinct $Count i32)", 1),
        );
        prove(&p, code);
        for state in ["miss", "hit"] {
            // The first verified build sees a cold key, the second a populated one.
            let (log, err) = cli("verified.wasm", &verified, code);
            assert!(!err.contains("build cache:"), "{err}");
            let (_, err) = cli("ordinary.wasm", &[], 0);
            assert!(err.contains(&format!("build cache: {state}")), "{err}");
            if code == 0 {
                assert!(log.contains("wasm identity proved"));
                previous = p.read("ordinary.wasm");
            } else {
                assert!(log.contains("verified builds reject counterexample"));
                assert!(!log.contains("replayed") && !log.contains("disproved"));
                assert_ne!(p.read("ordinary.wasm"), previous);
            }
            assert_eq!(p.read("verified.wasm"), previous);
        }
    }
    let (_, err) = cli(
        "verified.wasm",
        &["--require-verified", "--verify-cache"],
        2,
    );
    assert!(err.contains("--verify-cache is for ordinary builds"));
    assert_eq!(p.read("verified.wasm"), previous);
}

#[test]
fn verified_build_needs_binary_proof_even_if_tests_and_ir_pass() {
    let p = setup("proof-scope");
    p.put("id.wat", INLINE);
    p.cli(&["test", "id.wat"], 0);
    assert!(p.cli(&["verify", "id.wat"], 1).contains("missing evidence"));
    p.cli(
        &["build", "id.wat", "--require-verified", "-o", "id.wasm"],
        1,
    );
    p.cli(&["prove", "id.wat", "--scope", "ir", "-o", "cert"], 0);
    p.cli(
        &["verify", "id.wat", "--scope", "ir", "--certificate", "cert"],
        0,
    );
    let log = build(&p, 1);
    assert!(
        log.contains("ir identity proved") && log.contains("wasm identity unknown"),
        "{log}"
    );
    assert!(!p.0.join("id.wasm").exists());
    p.cli(
        &[
            "build",
            "id.wat",
            "--require-verified",
            "--scope",
            "ir",
            "-o",
            "id.wasm",
        ],
        2,
    );
    p.cli(&["verify", "id.wat", "--scope", "execution"], 2);
    p.cli(&["verify", "id.wat", "--certificate", "missing"], 1);
    p.cli(&["prove", "id.wat", "--scope", "wasm", "-o", "cert"], 0);
    build(&p, 0);
    p.cli(&["verify", "id.wasm", "--scope", "ir"], 2);
    p.cli(
        &["build", "id.wat", "--certificate", "cert", "-o", "id.wasm"],
        2,
    );
    p.cli(&["prove", "id.wat", "-o", "id.wat"], 2);
    p.cli(
        &[
            "prove",
            "id.wat",
            "--claims",
            "spec.watt",
            "-o",
            "spec.watt",
        ],
        2,
    );
    p.cli(
        &[
            "verify",
            "id.wat",
            "--report",
            "cert",
            "--certificate",
            "cert",
        ],
        2,
    );
    p.put("id.wat", ID);
    assert!(p
        .cli(&["verify", "id.wat"], 1)
        .contains("no contract claims"));
    p.cli(
        &[
            "build",
            "id.wat",
            "--require-verified",
            "--certificate",
            "cert",
            "-o",
            "other",
        ],
        1,
    );
    assert!(!p.0.join("other").exists());
}

#[test]
fn forged_evidence_never_becomes_a_proof() {
    let p = setup("forgery");
    let reject_build = || {
        let log = build(&p, 1);
        assert!(log.contains("wasm identity unknown"), "{log}");
        assert!(!log.contains("replayed") && !log.contains("disproved"));
        assert!(!p.0.join("id.wasm").exists());
    };
    reject_build(); // missing certificate
    prove(&p, 0);
    let valid = read(&p, "cert");
    for (field, change, reason) in [
        (
            "/entries/0/evidence/steps/0/rule",
            json!("admit"),
            "invalid rule",
        ),
        (
            "/entries/0/evidence/steps/0/operand",
            json!("arg1"),
            "invalid rule",
        ),
        (
            "/entries/0/evidence/steps",
            json!([]),
            "postcondition remains open",
        ),
        (
            "/entries/0/evidence",
            json!({"kind":"proof","steps":[],"axioms":["trust me"]}),
            "invalid certificate",
        ),
        (
            "/entries/0/evidence",
            json!({"kind":"counterexample","inputs":[2]}),
            "does not refute",
        ),
        (
            "/entries/0/evidence",
            json!({"kind":"counterexample","inputs":[]}),
            "arity mismatch",
        ),
        ("/entries/0/id", json!("other"), "unexpected obligation"),
        ("/entries", json!([]), "missing claim"),
        ("/entries/0/digest", json!("old"), "stale certificate"),
        ("/scope", json!("ir"), "missing evidence for this scope"),
    ] {
        let mut tampered = valid.clone();
        *tampered.pointer_mut(field).unwrap() = change;
        save(&p, &tampered);
        let log = verify(&p, 1);
        assert!(
            log.contains(reason) && !log.contains("disproved"),
            "{field} {log}"
        );
        reject_build();
    }
    let mut extra = valid.clone();
    let steps = extra["entries"][0]["evidence"]["steps"]
        .as_array_mut()
        .unwrap();
    steps.push(steps[0].clone());
    save(&p, &extra);
    assert!(verify(&p, 1).contains("unused or unordered"));
    reject_build();
    let mut duplicate = valid;
    let entries = duplicate["entries"].as_array_mut().unwrap();
    entries.push(entries[0].clone());
    save(&p, &duplicate);
    assert!(verify(&p, 1).contains("duplicate"));
    reject_build();
    for data in ["{".into(), " ".repeat(1_048_577)] {
        p.put("cert", &data);
        assert!(verify(&p, 1).contains("invalid certificate"));
        reject_build();
    }
}

#[test]
fn checked_arithmetic_rules_and_guarded_preconditions() {
    let p = setup("rewrites");
    for body in [
        "(i32.add (i32.const 0) (local.get $x))",
        "(i32.mul (local.get $x) (i32.const 1))",
        "(i32.sub (local.get $x) (i32.const 0))",
    ] {
        p.put(
            "id.wat",
            &ID.replace("(i32.add (local.get $x) (i32.const 0))", body),
        );
        prove(&p, 0);
        verify(&p, 0);
    }
    let original = INLINE.replace(
        "(effects)",
        "(effects) (requires (i32.ne (local.get $x) (i32.const 0)))",
    );
    p.put("id.wat", &original);
    p.cli(&["prove", "id.wat", "-o", "cert"], 0);
    p.cli(&["verify", "id.wat", "--certificate", "cert"], 0);
    p.put(
        "spec.watt",
        &SPEC
            .replace(
                "(effects)",
                "(effects) (requires (i32.ne (local.get $x) (i32.const 0)))",
            )
            .replace("(args 0) (expect 0)", "(args 1) (expect 1)"),
    );
    p.put("id.wat", BAD);
    prove(&p, 1);
    let mut witness = read(&p, "cert");
    assert_eq!(witness["entries"][0]["evidence"]["inputs"], json!([1]));
    witness["entries"][0]["evidence"]["inputs"] = json!([0]);
    save(&p, &witness);
    assert!(verify(&p, 1).contains("does not refute"));
    p.put(
        "id.wat",
        &original
            .replace("(i32.const 0))))", "(i32.const 1))))")
            .replace("(test (args -1) (expect -1))", ""),
    );
    let log = p.cli(&["prove", "id.wat", "-o", "cert"], 1);
    assert!(log.contains("unreachable"), "{log}");
}

#[test]
fn check_linked_dependencies_and_multiple_obligations() {
    let p = setup("obligations");
    p.put("lib.wat", ID);
    p.put(
        "id.wat",
        r#"(module
        (import-source "lib.wat" "identity" (func $id (param i32) (result i32)))
        (func (export "identity") (param i32) (result i32) local.get 0 call $id)
        (func (export "other") (param i32) (result i32) (effects) local.get 0))"#,
    );
    let log = prove(&p, 0);
    assert!(log.contains("ir identity unknown") && log.contains("wasm other proved"));
    build(&p, 0);
    let result = read(&p, "result");
    assert_eq!(result["claims"][2]["dependencies"], json!([0]));
    let original = read(&p, "cert");
    let mut partial = original.clone();
    partial["entries"].as_array_mut().unwrap().pop();
    save(&p, &partial);
    let log = build(&p, 1);
    assert!(log.contains("wasm identity proved") && log.contains("wasm other unknown"));
    save(&p, &original);
    p.put("lib.wat", BAD);
    assert!(build(&p, 1).contains("stale certificate"));
    p.put("id.wat", INLINE);
    p.put(
        "spec.watt",
        &SPEC.replace("(effects)", "(effects memory.read)"),
    );
    assert!(p
        .cli(
            &["prove", "id.wat", "--claims", "spec.watt", "-o", "cert"],
            2
        )
        .contains("conflicting contracts"));
}

#[test]
fn compare_guarantees_separately_from_policy_and_implementation() {
    let p = setup("changes");
    let run = |spec: &str, old: &str| {
        p.put("spec.watt", spec);
        let mut args = vec![
            "prove",
            "id.wat",
            "--claims",
            "spec.watt",
            "--report",
            "result",
            "-o",
            "cert",
        ];
        if !old.is_empty() {
            args.extend(["--compare", old]);
        }
        p.cli(&args, 0)
    };
    let baseline = SPEC.replace("(effects)", "(effects memory.read)");
    run(&baseline, "");
    p.put("old", &read(&p, "result").to_string());
    for (effects, expected) in [
        ("(effects)", "stronger"),
        ("(effects global.read memory.read)", "weaker"),
        ("(effects global.read)", "incomparable"),
        ("", "weaker"),
    ] {
        let log = run(&SPEC.replace("(effects)", effects), "old");
        assert!(
            log.contains(expected) && !log.contains("implementation"),
            "{log}"
        );
        assert!(log.contains("\"old\"") && log.contains("\"new\""));
    }
    p.put("without", &read(&p, "result").to_string());
    assert!(run(SPEC, "without").contains("stronger"));
    let other = baseline.replace(
        "(i32.eq (local.get $result) (local.get $x))",
        "(i32.const 1)",
    );
    assert!(run(&other, "old").contains("\"relation\":\"unknown\""));
    p.put("id.wat", &format!(";; @coverage lines >= 66%\n{ID}"));
    let log = run(&baseline, "old");
    assert!(log.contains("coverage") && !log.contains("implementation"));
    p.put(
        "id.wat",
        &ID.replace("(i32.add (local.get $x) (i32.const 0))", "(local.get $x)"),
    );
    let log = run(&baseline, "old");
    assert!(log.contains("implementation") && log.contains("equivalent"));
    p.put(
        "id.wat",
        &ID.replace(
            "(module",
            r#"(module (func (export "extra") (result i32) (effects) i32.const 5)"#,
        ),
    );
    assert!(run(&baseline, "old").contains("\"added\""));
    p.put("extra", &read(&p, "result").to_string());
    p.put("id.wat", ID);
    assert!(run(&baseline, "extra").contains("\"removed\""));
}

#[test]
fn unsupported_instructions_budgets_and_incomplete_search_stay_open() {
    let p = setup("unknown");
    let body = "(i32.add (local.get $x) (i32.const 0))";
    let long = format!("local.get $x {}", "i32.const 0 i32.add ".repeat(260));
    let large_term = format!("local.get $x {}", "i32.const 3 i32.xor ".repeat(180));
    for (text, reason) in [
        (
            ID.replace(body, "local.get $x i32.clz"),
            "unsupported instruction",
        ),
        (
            ID.replace(body, "local.get $x i32.const 0 i32.xor"),
            "postcondition remains open",
        ),
        (
            ID.replace(body, "local.get $x if nop end local.get $x"),
            "unsupported conditional",
        ),
        (
            ID.replace("(module", "(module (memory 1)"),
            "unsupported module section",
        ),
        (
            ID.replace(body, "(local f32) local.get $x"),
            "unsupported locals",
        ),
        (ID.replace(body, &long), "instruction budget"),
        (ID.replace(body, &large_term), "term budget"),
        (
            ID.replace(body, "local.get $x call 0"),
            "replay resource limit",
        ),
        (ID.replace("identity", "other"), "missing function export"),
        (
            ID.replace("(param $x i32)", "(param $x i32) (param i32)"),
            "arity mismatch",
        ),
        (
            ID.replace(body, "f32.const 0")
                .replace("result i32", "result f32"),
            "one i32 result",
        ),
    ] {
        p.put("id.wat", &text);
        let log = prove(&p, 1);
        assert!(
            log.contains(reason) && !log.contains("disproved"),
            "{reason} {log}"
        );
    }
    p.put("large.wasm", &"a".repeat(262145));
    assert!(p
        .cli(&["verify", "large.wasm", "--claims", "spec.watt"], 1)
        .contains("module exceeds"));
    p.put("id.wat", ID);
    p.put(
        "spec.watt",
        include_str!("../examples/contracts/clamp-tests.watt"),
    );
    assert!(p
        .cli(
            &["prove", "id.wat", "--claims", "spec.watt", "-o", "cert"],
            2
        )
        .contains("needs a contract"));
}

#[test]
fn distinguish_signed_unsigned_and_wrapping_terms() {
    let p = setup("operations");
    for op in [
        "eq", "ne", "lt_s", "lt_u", "le_s", "le_u", "gt_s", "gt_u", "ge_s", "ge_u", "and", "or",
        "xor", "add", "sub", "mul",
    ] {
        let term = format!("(i32.{op} (local.get $x) (i32.const -1))");
        let text = format!(
            r#"(module (func (export "value") (param $x i32) (result i32)
             (ensures (i32.eq (local.get $result) {term})) {term}))"#
        );
        p.put("a.watt", &text);
        p.cli(&["prove", "a.watt", "-o", "cert"], 0);
        p.cli(&["verify", "a.watt", "--certificate", "cert"], 0);
    }
    p.put(
        "id.wat",
        &BAD.replace("i32.const 1", "i32.const 2147483647"),
    );
    prove(&p, 1);
    let mut counter = read(&p, "cert");
    counter["entries"][0]["evidence"]["inputs"] = json!([1]);
    save(&p, &counter);
    assert!(verify(&p, 1).contains("-2147483648"));
}

#[test]
fn effect_only_contract_still_requires_total_return() {
    let p = Project::new("total");
    let source = r#"(module (func (export "value") (result i32) (effects) i32.const 5))"#;
    p.put("f.watt", source);
    p.cli(&["prove", "f.watt", "-o", "cert"], 0);
    let mut invalid = read(&p, "cert");
    invalid["entries"][0]["evidence"] = json!({"kind":"counterexample","inputs":[]});
    save(&p, &invalid);
    assert!(p
        .cli(&["verify", "f.watt", "--certificate", "cert"], 1)
        .contains("does not refute"));
    p.put(
        "f.watt",
        &source.replace("i32.const 5", "i32.const 1 if unreachable end i32.const 5"),
    );
    assert!(p
        .cli(&["prove", "f.watt", "-o", "cert"], 1)
        .contains("unreachable"));
}

#[test]
fn verification_scopes_sources_before_decoding_them() {
    let p = setup("proof-source-root");
    p.put("src/id.wat", ID);
    p.put("src-copy/bad.wat", "");
    std::fs::write(p.0.join("src-copy/bad.wat"), [0xff]).unwrap();
    let run = |op: &str, file: &str, options: &[&str], code| {
        let mut args = vec![op, file, "--root", "src", "--claims", "spec.watt"];
        args.extend_from_slice(options);
        p.cli(&args, code)
    };
    let prove = ["-o", "cert"];
    let verify = ["--certificate", "cert"];
    let build = [
        "--require-verified",
        "--certificate",
        "cert",
        "-o",
        "id.wasm",
    ];

    // With no previous output the overwrite guard does not inspect the input.
    // The source boundary must still take precedence over a decoding error.
    for (op, options) in [("prove", &prove[..]), ("verify", &[]), ("build", &build)] {
        let err = run(op, "src-copy/bad.wat", options, 2);
        assert!(err.contains("outside workspace"), "{err}");
    }
    for file in ["cert", "id.wasm"] {
        assert!(!p.0.join(file).exists());
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("../src-copy/bad.wat", p.0.join("src/link.wat")).unwrap();
        let err = run("verify", "src/link.wat", &[], 2);
        assert!(err.contains("outside workspace"), "{err}");
    }

    // Explicit claims, certificates and binary artifacts can live outside src.
    run("prove", "src/id.wat", &prove, 0);
    run("verify", "src/id.wat", &verify, 0);
    run("build", "src/id.wat", &build, 0);
    run("verify", "id.wasm", &verify, 0);
    let before = (p.read("cert"), p.read("id.wasm"));
    run("prove", "id.wat", &prove, 2);
    run("build", "id.wat", &build, 2);
    assert_eq!(before, (p.read("cert"), p.read("id.wasm")));
}

#[test]
fn external_claims_validate_coverage_before_publishing_evidence() {
    let p = setup("claims-coverage");
    prove(&p, 0);
    let cert = p.read("cert");
    build(&p, 0);
    let wasm = p.read("id.wasm");

    // Coverage policy validates the source without changing the claim.
    p.put(
        "spec.watt",
        &format!(";; @coverage lines >= 100%\r\n{SPEC}"),
    );
    prove(&p, 0);
    assert_eq!(p.read("cert"), cert);
    verify(&p, 0);
    build(&p, 0);
    assert_eq!(p.read("id.wasm"), wasm);

    for (policy, reason) in [
        (";; @coverage lines >= 101%", "invalid coverage minimum"),
        (
            ";; @coverage lines >= 0%\r\n;; @coverage lines >= 0%",
            "duplicate coverage minimum",
        ),
    ] {
        p.put("spec.watt", &format!("{policy}\r\n{SPEC}"));
        p.put("id.wasm", "previous build");
        assert!(verify(&p, 2).contains(reason));
        assert!(build(&p, 2).contains(reason));
        assert_eq!(p.read("id.wasm"), b"previous build");

        p.put("cert", "previous certificate");
        p.put("result", "previous report");
        assert!(prove(&p, 2).contains(reason));
        assert_eq!(p.read("cert"), b"previous certificate");
        assert_eq!(p.read("result"), b"previous report");
        std::fs::write(p.0.join("cert"), &cert).unwrap();
    }
}
