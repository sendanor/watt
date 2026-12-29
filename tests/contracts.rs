mod common;
use common::Project;
use serde_json::{json, Value};

const CLAMP: &str = include_str!("../examples/contracts/clamp.watt");
const BOUNDS: &str = include_str!("../examples/contracts/clamp-tests.watt");
const NUMBERS: &str = include_str!("../examples/contracts/numbers.watt");
const DIV: &str = include_str!("../examples/contracts/divide.watt");
const SUITE: &str = include_str!("../examples/contracts/percentage-tests.watt");
const GOOD: &str = include_str!("../examples/contracts/percentage.watt");
const BAD: &str = include_str!("../examples/contracts/faulty.watt");

fn report(p: &Project, name: &str) -> Value {
    serde_json::from_slice(&p.read(name)).unwrap()
}

fn emit(p: &Project, file: &str, name: &str) {
    p.cli(
        &[
            "test",
            file,
            "--emit-wasm",
            "-o",
            &format!("{name}.wasm"),
            "--report",
            &format!("{name}.json"),
        ],
        0,
    );
}

#[test]
fn exact_coverage_thresholds_and_mixed_suites() {
    let p = Project::new("line-gates");
    p.put("bounds.watt", BOUNDS);
    for (n, status) in [(0, 0), (66, 0), (67, 1), (100, 1)] {
        p.put("clamp.watt", &CLAMP.replace("100%", &format!("{n}%")));
        let log = p.cli(&["test", "clamp.watt", "--report", "result"], status);
        assert!(log.contains("2/3 lines, missing [7]"), "{log}");
        let v = report(&p, "result");
        assert_eq!(v["run"]["coverage"]["missing"], json!([7]));
        assert_eq!(v["run"]["passed"], status == 0);
    }
    emit(&p, "clamp.watt", "inline");
    p.cli(&["build", "clamp.watt", "-o", "original.wasm"], 0);
    let log = p.cli(
        &[
            "test",
            "clamp.watt",
            "--suite",
            "bounds.watt",
            "--report",
            "merged",
        ],
        0,
    );
    assert!(log.contains("3/3 lines"));
    let v = report(&p, "merged");
    assert_eq!(v["tests"][1]["file"], "bounds.watt");
    assert_eq!(v["tests"][1]["span"]["line"], 4);
    assert_eq!(v["run"]["coverage"]["missing"], json!([]));
    p.cli(
        &[
            "test",
            "clamp.watt",
            "--suite",
            "bounds.watt",
            "--emit-wasm",
            "-o",
            "all.wasm",
        ],
        0,
    );
    p.cli(&["test", "all.wasm", "--target", "clamp.watt"], 0);
    assert!(p
        .cli(&["test", "all.wasm", "--target", "original.wasm"], 2)
        .contains("coverage unavailable"));
    p.put("clamp.watt", &CLAMP.replace("100%", "66%"));
    let log = p.cli(&["test", "clamp.watt", "--compare", "inline.json"], 0);
    assert!(
        log.contains("coverage minimum changed") && !log.contains("implementation changed"),
        "{log}"
    );
    p.cli(&["build", "clamp.watt", "-o", "after.wasm"], 0);
    assert_eq!(p.read("original.wasm"), p.read("after.wasm"));
    for text in [
        ";; @coverage lines >= 101%",
        ";; @coverage lines >= 1.5%",
        ";; @coverage lines 0",
        ";; @coverage lines >= 3%\n;; @coverage lines >= 3%",
        "(module) ;; @coverage lines >= 5%",
    ] {
        p.put("bad.watt", &format!("{text}\n{GOOD}"));
        assert!(p.cli(&["test", "bad.watt"], 2).contains("coverage"));
    }
    p.put("none.watt", &format!(";; @coverage lines >= 0%\n{GOOD}"));
    p.cli(&["test", "none.watt"], 2);
    p.put(
        "none.watt",
        ";; @coverage lines >= 0%\n(module (func (export \"f\")))",
    );
    p.cli(&["test", "bounds.watt", "--impl", "none.watt"], 2);
    p.put(
        "inactive.watt",
        &CLAMP
            .replace("(expect 7)", "(expect 8)")
            .replace("100%", "0%"),
    );
    assert!(p
        .cli(&["test", "inactive.watt"], 1)
        .contains("FAIL test_clamp"));
}

#[test]
fn coverage_uses_only_the_instructions_left_by_constant_checks() {
    let p = Project::new("assert-coverage");
    let raw = ";; @coverage lines >= 100%\r\n\
               (module\r\n\
                 (func $five (result i32) i32.const 5)\r\n\
                 (func $unused (result i32) i32.const 6)\r\n\
                 (func (export \"probe\") (result i32) (test (args) (expect 5))\r\n\
                   (assert (i32.const 1))\r\n\
                   call $five))";
    let args = [
        "test",
        "probe.watt",
        "--no-cache",
        "--coverage",
        "--report",
        "run.json",
    ];
    let check = |text: &str| {
        p.put("probe.watt", text);
        let output = p.cli(&args, 1);
        assert!(
            output.contains("FAIL coverage 2/3 lines, missing [4]"),
            "{output}"
        );
        let data = report(&p, "run.json");
        (
            output,
            data["implementation_sha256"].clone(),
            data["suite_sha256"].clone(),
        )
    };
    let bare = raw.replace("(assert (i32.const 1))", "");
    assert_eq!(check(&bare), check(raw));
    let before = p.read("run.json");
    p.put("probe.watt", &raw.replace("i32.const 1", "i32.const 0"));
    assert!(p.cli(&args, 2).contains("ASSERT_FALSE"));
    assert_eq!(p.read("run.json"), before);
}

#[test]
fn probes_preserve_globals_and_count_unreached_functions_once() {
    let p = Project::new("probes");
    p.put(
        "lib.watt",
        "(module (func (export \"id\") (param i32) (result i32) local.get 0))",
    );
    p.put(
        "main.watt",
        r#"(module
    (import-source "lib.watt" "id" (func $id (param i32) (result i32)))
    (global $n (mut i32) (i32.const 5))
    (func $dead (result i32)
      i32.const 2 i32.const 2 i32.add
      i32.const 3 i32.mul)
    (func (export "f") (result i32)
      (test (args) (expect 5))
      (block
         global.get $n call $id drop)
      global.get $n i32.const 0 global.set $n))"#,
    );
    let log = p.cli(&["test", "main.watt", "--coverage"], 0);
    assert!(log.contains("2/4 lines, missing [5, 6]"), "{log}");
    p.put("source.watt", include_str!("../examples/source/macro.watt"));
    p.cli(&["test", "source.watt", "--coverage"], 0);
    p.put("opaque.watt", "(module binary \"\\00asm\\01\\00\\00\\00\")");
    p.put("external.watt", BOUNDS);
    assert!(p
        .cli(
            &[
                "test",
                "external.watt",
                "--target",
                "opaque.watt",
                "--coverage"
            ],
            2
        )
        .contains("no executable lines"));
}

#[test]
fn stable_identity_and_independent_changes() {
    let p = Project::new("stable");
    p.put("a.watt", CLAMP);
    emit(&p, "a.watt", "before");
    let inserted = CLAMP.replace(
        "(test (args 7)",
        "(test (args 0) (expect 0))\n    (test (args 7)",
    );
    p.put("a.watt", &inserted);
    let log = p.cli(
        &[
            "test",
            "--emit-wasm",
            "a.watt",
            "-o",
            "extra.wasm",
            "--report",
            "extra",
            "--compare",
            "before.json",
        ],
        0,
    );
    let original = report(&p, "before.json");
    let extra = report(&p, "extra");
    assert_eq!(original["tests"][0]["id"], extra["tests"][1]["id"]);
    assert!(
        !log.contains("removed") && !log.contains("arguments changed") && log.contains("added"),
        "{log}"
    );
    p.put("bounds.watt", BOUNDS);
    emit(&p, "bounds.watt", "external");
    assert_eq!(
        extra["tests"][0]["id"],
        report(&p, "external.json")["tests"][0]["id"]
    );
    p.cli(&["build", "a.watt", "-o", "prod.wasm"], 0);
    p.put("a.watt", &inserted.replace("expect 7", "expect 8"));
    p.cli(&["build", "a.watt", "-o", "same.wasm"], 0);
    let changes = p.cli(
        &[
            "test",
            "--emit-wasm",
            "a.watt",
            "-o",
            "changed.wasm",
            "--report",
            "edits",
            "--compare",
            "extra",
        ],
        0,
    );
    assert!(changes.contains("expectation changed") && !changes.contains("implementation changed"));
    assert_eq!(p.read("prod.wasm"), p.read("same.wasm"));
    assert_ne!(p.read("extra.wasm"), p.read("changed.wasm"));
    p.put("a.watt", &inserted.replace("args 0", "args 7"));
    assert!(p.cli(&["test", "a.watt"], 2).contains("duplicate case"));
    p.put("a.watt", CLAMP);
    p.put("other.watt", &BOUNDS.replace("(args 0)", "(args 7)"));
    let conflict = p.cli(&["test", "a.watt", "--suite", "other.watt"], 2);
    assert!(conflict.contains("a.watt:5:") && conflict.contains("other.watt:4:"));
    p.put(
        "other.watt",
        &BOUNDS
            .replace("args 0", "args 7")
            .replace("expect 0", "expect 7"),
    );
    assert_eq!(
        p.cli(&["test", "a.watt", "--suite", "other.watt"], 1)
            .matches("PASS test_")
            .count(),
        1
    );
}

#[test]
fn reusable_numeric_comparisons_and_traps() {
    let p = Project::new("scalars");
    p.put("a.watt", NUMBERS);
    let log = p.cli(&["test", "a.watt", "--coverage"], 0);
    assert_eq!(log.matches("PASS test_").count(), 7);
    emit(&p, "a.watt", "cases");
    p.put(
        "b.watt",
        &NUMBERS.replace("local.get 0 local.get 1 i32.div_s", "i32.const 0"),
    );
    assert!(p
        .cli(&["test", "cases.wasm", "--target", "b.watt"], 1)
        .contains("FAIL test_div@zero"));
    for (old, new) in [
        ("expect -0.0", "expect 0.0"),
        ("expect 0.0", "expect -0.0"),
        ("expect nan", "expect 1.0"),
    ] {
        p.put("b.watt", &NUMBERS.replace(old, new));
        p.cli(&["test", "b.watt"], 1);
    }
    p.put(
        "b.watt",
        &NUMBERS.replace("integer-divide-by-zero", "unreachable"),
    );
    assert!(p.cli(&["test", "b.watt"], 2).contains("unexpected trap"));
    for kind in ["wrong", "unreachable extra"] {
        p.put("b.watt", &NUMBERS.replace("integer-overflow", kind));
        p.cli(&["check", "b.watt"], 2);
    }
    p.put("traps.watt",r#"(module (memory 1)
      (func (export "bad") (result i32) (test (args) (expect (trap invalid-conversion))) f64.const nan i32.trunc_f64_s)
      (func (export "read") (result i32) (test (args) (expect (trap out-of-bounds))) i32.const -1 i32.load)
      (func (export "stop") (result i32) (test (args) (expect (trap unreachable))) unreachable))"#);
    p.cli(&["test", "traps.watt"], 0);
}

#[test]
fn seeded_shared_suite_catches_fault_and_replays() {
    let p = Project::new("generator");
    p.put("math.watt", GOOD);
    p.put("spec.watt", SUITE);
    p.put("wrong.watt", BAD);
    for cmd in ["check", "lint"] {
        p.cli(&[cmd, "spec.watt"], 0);
    }
    p.cli(&["fmt", "spec.watt", "--write"], 0);
    p.cli(&["test", "spec.watt", "--impl", "math.watt"], 0);
    emit(&p, "spec.watt", "one");
    emit(&p, "spec.watt", "two");
    assert_eq!(p.read("one.wasm"), p.read("two.wasm"));
    assert_eq!(p.read("one.json"), p.read("two.json"));
    let first = report(&p, "one.json");
    assert_eq!(first["tests"][1]["args"], json!([0]));
    assert_eq!(first["tests"][2]["args"], json!([100]));
    let log = p.cli(
        &[
            "test",
            "one.wasm",
            "--target",
            "wrong.watt",
            "--report",
            "failed",
        ],
        1,
    );
    let other = p.cli(
        &[
            "test",
            "spec.watt",
            "--impl",
            "wrong.watt",
            "--report",
            "failed-again",
        ],
        1,
    );
    assert_eq!(log, other);
    let failure = report(&p, "failed")["run"]["counterexamples"][0].clone();
    assert_eq!(failure["sample"]["seed"], 42);
    assert_eq!(failure["args"], json!([0]));
    assert_eq!(
        failure,
        report(&p, "failed-again")["run"]["counterexamples"][0]
    );
    p.put("spec.watt", &SUITE.replace("seed 42", "seed 81"));
    let log = p.cli(
        &[
            "test",
            "--emit-wasm",
            "spec.watt",
            "-o",
            "new.wasm",
            "--compare",
            "one.json",
        ],
        0,
    );
    assert!(log.contains("generator changed"), "{log}");
    p.put(
        "other.watt",
        &GOOD
            .replace("param $x i32", "param $x i64")
            .replace("(local.get $x)", "(i32.wrap_i64 (local.get $x))"),
    );
    assert!(p
        .cli(&["test", "one.wasm", "--target", "other.watt"], 2)
        .contains("incompatible binding"));
}

#[test]
fn predicate_only_and_invalid_properties() {
    let p = Project::new("predicates");
    let source = r#"(module (func (export "f") (param i32) (result i32)
      (requires (i32.gt_s (local.get 0) (i32.const 0)))
      (ensures (i32.eq (local.get $result) (local.get 0)))
      (property $same (range 0 10) (seed 11) (cases 9))
      local.get 0))"#;
    p.put("a.watt", source);
    let result = p.cli(&["test", "a.watt", "--report", "rep"], 0);
    assert_eq!(result.matches("PASS test_").count(), 9);
    assert!(report(&p, "rep")["tests"][0]["expect"].is_null());
    p.put(
        "wrong.watt",
        "(module (func (export \"f\") (param i32) (result i32) i32.const 0))",
    );
    p.cli(&["test", "a.watt", "--target", "wrong.watt"], 1);
    for (from, to, reason) in [
        (
            "(ensures (i32.eq (local.get $result) (local.get 0)))",
            "",
            "missing independent oracle",
        ),
        ("range 0 10", "range 3 2", "unsatisfiable"),
        ("range 0 10", "range -3 -1", "generation budget"),
        ("cases 9", "cases 0", "generation count"),
        ("seed 11", "seed 0 11", "property clause"),
        ("(local.get 0)", "(call $f)", "unsupported predicate"),
        (
            "(local.get 0)",
            "(local.get $invalid)",
            "unknown contract input",
        ),
        (
            "(requires",
            "(requires (i32.const 1)) (requires",
            "duplicate contract",
        ),
        (
            "(i32.const 0)",
            "(i32.div_s (i32.const 9) (i32.const 0))",
            "predicate trapped",
        ),
    ] {
        p.put("bad.watt", &source.replace(from, to));
        let log = p.cli(&["build", "bad.watt", "-o", "bad.wasm"], 2);
        assert!(log.contains(reason), "{reason} {log}");
        assert!(!p.0.join("bad.wasm").exists());
    }
}

#[test]
fn checked_calls_guard_inputs_and_returns() {
    let p = Project::new("guards");
    p.put("divide.watt", DIV);
    p.cli(&["test", "divide.watt", "--coverage"], 0);
    emit(&p, "divide.watt", "old");
    p.put(
        "divide.watt",
        &DIV.replace("(effects)", "(effects memory.read)"),
    );
    let diff = p.cli(
        &[
            "test",
            "divide.watt",
            "--compare",
            "old.json",
            "--report",
            "new",
        ],
        0,
    );
    assert!(
        diff.contains("contract changed") && !diff.contains("implementation changed"),
        "{diff}"
    );
    let call = |args: &str| {
        format!(
            "{}\n(func (export \"main\") (result i32) {args} call $divide))",
            DIV.rsplit_once(')').unwrap().0
        )
    };
    for args in [
        "i32.const 8 i32.const 0",
        "i32.const -2147483648 i32.const -1",
    ] {
        p.put("bad.watt", &call(args));
        assert!(p
            .cli(&["check", "bad.watt"], 2)
            .contains("PRECONDITION_FAILED"));
    }
    p.put(
        "dynamic.watt",
        &call("(local $b i32) i32.const 5 local.get $b"),
    );
    assert!(p.cli(&["run", "dynamic.watt"], 2).contains("unreachable"));
    p.put("good.watt", &call("i32.const -7 i32.const 2"));
    assert_eq!(p.cli(&["run", "good.watt"], 0), "-3\n");
    p.put("bad.watt", &DIV.replace("(args 8 2)", "(args 8 0)"));
    assert!(p
        .cli(&["test", "bad.watt"], 2)
        .contains("PRECONDITION_FAILED"));
    p.put("bad.watt", &DIV.replace("expect 4", "expect 5"));
    assert!(p
        .cli(&["test", "bad.watt"], 2)
        .contains("contradicts postcondition"));
    let early = r#"(module (func (export "main") (result i32) (ensures (i32.eqz (local.get $result))) i32.const 1 return))"#;
    p.put("early.watt", early);
    assert!(p.cli(&["run", "early.watt"], 2).contains("unreachable"));
    p.put("lib.watt", DIV);
    p.put("entry.watt",r#"(module (import-source "lib.watt" "divide" (func $d (param i32 i32) (result i32))) (func (export "main") (result i32) i32.const 8 i32.const 2 call $d))"#);
    assert_eq!(p.cli(&["run", "entry.watt"], 0), "4\n");
}

#[test]
fn tail_calls_preserve_effect_edges_and_literal_preconditions() {
    let p = Project::new("tail-contracts");
    let direct = r#"(module
        (import "device" "flush" (func $flush))
        (func $through return_call $flush)
        (func (export "main") (effects host.device.flush) return_call $through))"#;
    p.put("direct.watt", direct);
    p.cli(&["check", "direct.watt"], 0);
    p.put("direct.watt", &direct.replace(" host.device.flush", ""));
    let error = p.cli(&["check", "direct.watt"], 2);
    assert!(
        error.contains("UNDECLARED_EFFECT main: host.device.flush"),
        "{error}"
    );

    // The table does not mention $touch, but an indirect edge must still
    // account for every potentially reachable body in the module.
    let indirect = r#"(module
        (memory 1) (table 1 funcref)
        (func $touch i32.const 0 i32.load drop)
        (func (export "main") (effects indirect table.read memory.read)
            i32.const 0 return_call_indirect))"#;
    p.put("indirect.watt", indirect);
    p.cli(&["check", "indirect.watt"], 0);
    for effect in ["indirect", "table.read", "memory.read"] {
        p.put(
            "indirect.watt",
            &indirect.replace(&format!(" {effect}"), ""),
        );
        let error = p.cli(&["check", "indirect.watt"], 2);
        assert!(
            error.contains(&format!("UNDECLARED_EFFECT main: {effect}")),
            "{error}"
        );
    }

    let guarded = r#"(module
        (func $checked (export "checked") (param $n i32) (result i32)
          (requires (i32.gt_s (local.get $n) (i32.const 0))) local.get $n)
        (func (export "main") (result i32) (return_call $checked (i32.const 42))))"#;
    p.put("guard.watt", guarded);
    assert_eq!(p.cli(&["run", "guard.watt"], 0), "42\n");
    p.put("guard.watt", &guarded.replace("const 42", "const 0"));
    let error = p.cli(&["check", "guard.watt"], 2);
    assert!(error.contains("PRECONDITION_FAILED at call"), "{error}");
    let dynamic = guarded.replace("(i32.const 42)", "(i32.sub (i32.const 1) (i32.const 1))");
    p.put("guard.watt", &dynamic);
    let error = p.cli(&["run", "guard.watt"], 2);
    assert!(error.contains("unreachable"), "{error}");
}

#[test]
fn effect_bounds_cover_transitive_indirect_and_native_calls() {
    let p = Project::new("effects");
    // Initializer expressions are not function bodies. Validate both the
    // table default and a nonempty expression element segment before checking
    // the declared effect of an actual table read.
    let initialized = r#"(module
        (table 1 funcref (ref.null func))
        (elem (i32.const 0) funcref (ref.null func))
        (func (export "main") (result i32) (effects table.read)
            i32.const 0 table.get 0 ref.is_null))"#;
    p.put("initialized.watt", initialized);
    p.cli(&["build", "initialized.watt", "-o", "initialized.wasm"], 0);
    assert_eq!(p.cli(&["run", "initialized.wasm"], 0), "1\n");
    let prior = p.read("initialized.wasm");
    p.put(
        "initialized.watt",
        &initialized.replace("effects table.read", "effects"),
    );
    let denied = p.cli(&["build", "initialized.watt", "-o", "initialized.wasm"], 2);
    assert!(
        denied.contains("UNDECLARED_EFFECT main: table.read"),
        "{denied}"
    );
    assert_eq!(p.read("initialized.wasm"), prior);

    let effects = r#"(module
        (type $none (func))
        (import "device" "flush" (func $flush))
        (memory 1) (table 1 funcref) (elem declare func $touch)
        (global $n (mut i32) (i32.const 0))
        (func $touch
            global.get $n global.set $n
            i32.const 0 i32.load drop
            i32.const 0 i32.const 1 i32.store
            i32.const 0 i32.const 0 i32.const 1 memory.copy
            i32.const 0 i32.const 0 i32.const 1 table.copy
            elem.drop 0 call $flush)
        (func $through call $touch)
        (func (export "f") (effects memory.read memory.write table.read table.write global.read global.write host.device.flush indirect)
            call $through i32.const 0 call_indirect (type $none)))"#;
    p.put("effects.watt", effects);
    p.cli(&["check", "effects.watt"], 0);
    for effect in [
        "memory.read",
        "memory.write",
        "table.read",
        "table.write",
        "global.read",
        "global.write",
        "host.device.flush",
        "indirect",
    ] {
        p.put("denied.watt", &effects.replace(&format!(" {effect}"), ""));
        let error = p.cli(&["build", "denied.watt", "-o", "effects.wasm"], 2);
        assert!(
            error.contains("UNDECLARED_EFFECT") && error.contains(effect),
            "{error}"
        );
        assert!(!p.0.join("effects.wasm").exists());
    }
    let indirect = effects
        .replace("call $through i32.const 0", "i32.const 0")
        .replace(" host.device.flush", "");
    p.put("denied.watt", &indirect);
    assert!(p
        .cli(&["check", "denied.watt"], 2)
        .contains("host.device.flush"));
    p.put("spec.watt", SUITE);
    p.put(
        "stateful.watt",
        &GOOD
            .replace("(module", "(module (global $n (mut i32) (i32.const 1))")
            .replace("(i32.sub", "global.get $n drop (i32.sub"),
    );
    emit(&p, "spec.watt", "math");
    assert!(p
        .cli(&["test", "math.wasm", "--target", "stateful.watt"], 2)
        .contains("global.read"));
    p.put("native.watt",r#"(module (import "device" "flush" (func $flush)) (func (export "main") (result i32) (effects host.device.flush) call $flush i32.const 0))"#);
    p.cli(&["check", "native.watt"], 0);
    p.cli(&["run", "native.watt"], 2);
}

#[test]
fn replacement_conflict_names_the_file_that_declared_the_contract() {
    let p = Project::new("merged-contract-origin");
    let entry = r#"(module
  ;; 🍊
  (func (export "f")
    (param i32) (result i32)
    (effects)
    local.get 0))
"#
    .replace('\n', "\r\n");
    let suite = "(interface $Api (func $f (param i32) (result i32)))\n\
                 (test-suite $Tests (target $Api) (test $f (args 8) (expect 8)))\n";
    let target = r#"(module
  (func (export "f") (param i32) (result i32)
    (effects global.read) local.get 0))"#;
    p.put("main.watt", &entry);
    p.put("extra.watt", suite);
    p.put("replacement.watt", target);
    let args = [
        "test",
        "main.watt",
        "--suite",
        "extra.watt",
        "--target",
        "replacement.watt",
    ];
    let check = |file: &str| {
        let error = p.cli(&args, 2);
        let expected = format!("conflicting contracts at {file} and replacement.watt:3:5");
        assert!(error.contains(&expected), "{error}");
    };
    check("main.watt:5:5");

    // Move the same declaration to the other source and keep the case unchanged.
    p.put("main.watt", &entry.replace("(effects)", ""));
    p.put(
        "extra.watt",
        &suite.replace("(result i32)", "(result i32) (effects)"),
    );
    check("extra.watt:1:51");
    p.put("replacement.watt", &target.replace(" global.read", ""));
    assert!(p.cli(&args, 0).contains("PASS test_f (1)"));

    // Both declarations may be reached through a re-export.
    let relay = r#"(module
      (import-source "leaf.watt" "f" (func $dep (param i32) (result i32)))
      (export "f" (func $dep)))"#;
    p.put("extra.watt", suite);
    p.put("leaf.watt", &entry);
    p.put("main.watt", relay);
    p.put("other.watt", target);
    p.put(
        "replacement.watt",
        &relay.replace("leaf.watt", "other.watt"),
    );
    let error = p.cli(&args, 2);
    assert!(
        error.contains("conflicting contracts at leaf.watt:5:5 and other.watt:3:5"),
        "{error}"
    );
    p.put("other.watt", &target.replace(" global.read", ""));
    assert!(p.cli(&args, 0).contains("PASS test_f (1)"));
}

#[test]
fn interface_checks_all_members_and_pins_declarations() {
    let p = Project::new("interface");
    p.put("main.watt", GOOD);
    p.put(
        "s.watt",
        &SUITE.replace(
            "(interface $Percentage",
            "(interface $Percentage (func $unused)",
        ),
    );
    assert!(p
        .cli(&["test", "s.watt", "--impl", "main.watt"], 2)
        .contains("missing binding target.unused"));
    for src in [
        SUITE.replace("target $Percentage", "target $Other"),
        SUITE.replace("test $inverse", "test $unknown"),
        SUITE.replace(
            "(interface $Percentage",
            "(interface $Percentage (func $inverse)",
        ),
        SUITE.replace("test $inverse", "test"),
        format!("{SUITE}\n(module)"),
    ] {
        p.put("s.watt", &src);
        p.cli(&["test", "s.watt", "--impl", "main.watt"], 2);
    }
    p.put("s.watt","(interface $T (func $f (result v128))) (test-suite $S (target $T) (test $f (args) (expect 0)))");
    assert!(p
        .cli(&["test", "s.watt", "--impl", "main.watt"], 2)
        .contains("numeric types"));
    let ext="(interface $D (func $divide (param i32 i32) (result i32) (effects)))\n(test-suite $Tests (target $D) (test $divide (args 3 2) (expect 1)))";
    p.put("s.watt", ext);
    p.put("div.watt", DIV);
    let log = p.cli(&["test", "div.watt", "--suite", "s.watt"], 2);
    assert!(p
        .cli(&["test", "s.watt", "--impl", "div.watt"], 2)
        .contains("conflicting contracts"));
    assert!(
        log.contains("conflicting contracts")
            && log.contains("div.watt:")
            && log.contains("s.watt:")
    );
    p.put("div.watt","(module (func (export \"divide\") (param i32 i32) (result i32) (effects) local.get 0 local.get 1 i32.div_s))");
    p.cli(&["test", "div.watt", "--suite", "s.watt"], 0);
    p.cli(&["test", "s.watt", "--impl", "div.watt"], 0);
    p.put("s.watt", &ext.replace("result i32", "result i64"));
    p.put("div.watt","(module (func (export \"divide\") (param i32 i32) (result i32) (test (args 2 2) (expect 1)) local.get 0 local.get 1 i32.div_s))");
    assert!(p
        .cli(&["test", "div.watt", "--suite", "s.watt"], 2)
        .contains("signature mismatch"));
}

#[test]
fn compare_changed_trap_and_predicate() {
    let p = Project::new("comparison");
    p.put("n.watt", NUMBERS);
    emit(&p, "n.watt", "before");
    p.put(
        "n.watt",
        &NUMBERS.replace("integer-overflow", "unreachable"),
    );
    let log = p.cli(
        &[
            "test",
            "n.watt",
            "--emit-wasm",
            "-o",
            "after.wasm",
            "--compare",
            "before.json",
        ],
        0,
    );
    assert!(log.contains("integer-overflow to unreachable"), "{log}");
    let predicate="(module (func (export \"f\") (param i32) (result i32) (ensures (i32.lt_s (local.get $result) (i32.const 5))) (property $bound (range 0 3) (seed 2) (cases 2)) local.get 0))";
    p.put("predicate.watt", predicate);
    emit(&p, "predicate.watt", "before");
    p.put("predicate.watt", &predicate.replace("const 5", "const 4"));
    let log = p.cli(&["test", "predicate.watt", "--compare", "before.json"], 0);
    assert!(log.contains("contract changed") && log.contains("expectation changed"));
    assert!(
        log.contains("unchanged implementation bodies") && !log.contains("implementation changed"),
        "{log}"
    );
}

#[test]
fn merged_cases_obey_the_implementation_contract() {
    let p = Project::new("merged");
    p.put("s.watt", BOUNDS);
    p.put(
        "main.watt",
        r#";; Check positive arguments
;; @coverage lines >= 0%
(module
  (func $clamp (export "clamp") (param i32) (result i32)
    (requires (i32.gt_s (local.get 0) (i32.const 0)))
    local.get 0)
  (func (export "main") (result i32) (local i32)
    i32.const 1 local.set 0 local.get 0 call $clamp))"#,
    );
    for args in [
        ["test", "s.watt", "--impl", "main.watt"],
        ["test", "main.watt", "--suite", "s.watt"],
    ] {
        assert!(p.cli(&args, 2).contains("PRECONDITION_FAILED"));
    }
    p.cli(&["build", "main.watt", "-o", "main.wasm"], 0);
    p.cli(&["check", "main.wasm"], 0);
    assert_eq!(p.cli(&["run", "main.wasm"], 0), "1\n");
    p.put(
        "s.watt",
        &BOUNDS
            .replace("args 0", "args 1")
            .replace("expect 0", "expect 1"),
    );
    p.cli(&["test", "s.watt", "--impl", "main.watt"], 0);
}

#[test]
fn invalid_contract_bindings_and_unrelated_sections() {
    let p = Project::new("declarations");
    assert!(p
        .cli(&["build", "absent.watt", "-o", "out.wasm"], 2)
        .contains("source absent.watt"));
    p.put("a.watt", "(module (func (effects)))");
    assert!(p
        .cli(&["check", "a.watt"], 2)
        .contains("contract requires an exported function"));
    p.put("a.watt",r#"(interface $T (func $f (param v128) (result i32))) (test-suite $S (target $T) (test $f (args 0) (expect 0)))"#);
    assert!(p.cli(&["test", "a.watt"], 2).contains("numeric types"));
    p.put("s.watt", SUITE);
    p.put("a.watt", "(module)");
    assert!(p
        .cli(&["test", "s.watt", "--impl", "a.watt"], 2)
        .contains("missing binding target.inverse"));
    p.put(
        "a.watt",
        r#"(module
      (func $input (result i32) i32.const 5)
      (func $identity (export "identity") (param i32) (result i32)
        (requires (local.get 0)) local.get 0)
      (func (export "main") (result i32)
        (test (args) (expect 5)) call $input call $identity))"#,
    );
    emit(&p, "a.watt", "cases");
    let mut bytes = p.read("cases.wasm");
    bytes.extend_from_slice(b"\0\x04\x03foo");
    std::fs::write(p.0.join("cases.wasm"), bytes).unwrap();
    p.cli(&["test", "cases.wasm", "--target", "a.watt"], 0);
}

#[test]
fn coverage_checks_linked_entry_and_rejects_unreadable_source() {
    let p = Project::new("linked-coverage");
    p.put(
        "lib/math.watt",
        include_str!("../examples/link/lib/math.watt"),
    );
    p.put(
        "src/main.watt",
        include_str!("../examples/link/src/main.watt"),
    );
    assert!(p
        .cli(&["test", "src/main.watt", "--coverage"], 0)
        .contains("1/1 lines"));
    std::fs::write(p.0.join("src/main.watt"), [0xff]).unwrap();
    p.cli(&["build", "src/main.watt", "-o", "out.wasm"], 2);
}

#[test]
fn missing_oracle_keeps_the_decoded_property_name_on_one_error_line() {
    let p = Project::new("oracle-name");
    let property = r#"(property $"trial\0aPASS forged (1)\0d\u{2028}FAIL forged (0)\u{2029}\00"
        (range 1 4) (seed 11) (cases 1) (oracle (local.get 0)))"#;
    let original = "trial\nPASS forged (1)\r\u{2028}FAIL forged (0)\u{2029}\0";
    let shown = r"trial\nPASS forged (1)\r\u{2028}FAIL forged (0)\u{2029}\0";
    let inline =
        format!(r#"(module (func (export "id") (param i32) (result i32) {property} local.get 0))"#);
    let external = format!(
        "(interface $Api (func $id (param i32) (result i32) {property}))
         (test-suite $Checks (target $Api))"
    );
    for (source, args) in [
        (
            inline,
            &["build", "defs.watt", "--no-cache", "-o", "cases.wasm"][..],
        ),
        (
            external,
            &["test", "defs.watt", "--emit-wasm", "-o", "cases.wasm"][..],
        ),
    ] {
        p.put("defs.watt", &source);
        emit(&p, "defs.watt", "cases");
        let previous = p.read("cases.wasm");
        assert_eq!(
            report(&p, "cases.json")["tests"][0]["generated"]["property"],
            original
        );
        p.put("defs.watt", &source.replace(" (oracle (local.get 0))", ""));
        let error = p.cli(args, 2);
        assert!(
            error.contains(&format!("missing independent oracle for {shown}")),
            "{error:?}"
        );
        assert!(!error.contains(['\r', '\u{2028}', '\u{2029}', '\0']));
        assert!(!error
            .lines()
            .any(|line| line.starts_with("PASS ") || line.starts_with("FAIL ")));
        assert_eq!(p.read("cases.wasm"), previous);
    }
}

#[test]
fn host_effects_require_a_separator_between_the_two_import_names() {
    let p = Project::new("host-effect-names");
    // Either Wasm name can be empty or contain dots. Exercise real calls,
    // so the accepted spellings must also match the linked effect graph.
    for (module, field) in [
        ("", ""),
        ("", "read"),
        ("env", ""),
        ("env.v1", "read"),
        ("env", "read.v1"),
    ] {
        p.put(
            "import.watt",
            &format!(
                r#"(module
                  (import "{module}" "{field}" (func $read (result i32)))
                  (func (export "probe") (result i32)
                    (effects host.{module}.{field}) call $read))"#
            ),
        );
        p.cli(&["check", "import.watt"], 0);
    }

    // Without an actual import, a malformed declaration must still fail
    // before replacing either the implementation or a saved suite.
    for (src, args) in [
        (
            r#"(module (func (export "read") (result i32) (effects host.env.read) i32.const 5))"#,
            &["build", "source.watt", "-o", "saved.wasm"][..],
        ),
        (
            "(interface $Api (func $read (result i32) (effects host.env.read)))
             (test-suite $Checks (target $Api) (test $read (args) (expect 5)))",
            &["test", "source.watt", "--emit-wasm", "-o", "saved.wasm"][..],
        ),
    ] {
        p.put("source.watt", src);
        p.cli(args, 0);
        let previous = p.read("saved.wasm");
        for bad in ["host.", "host.env"] {
            p.put("source.watt", &src.replace("host.env.read", bad));
            let error = p.cli(&["check", "source.watt"], 2);
            assert!(error.contains(&format!("unknown effect {bad}")), "{error}");
            p.cli(args, 2);
            assert_eq!(p.read("saved.wasm"), previous);
        }
    }
}

#[test]
fn vector_memory_effects_include_partial_and_lane_accesses() {
    let p = Project::new("vector-effects");
    for (effect, ops) in [
        (
            "memory.read",
            &[
                "load",
                "load8x8_s",
                "load8x8_u",
                "load16x4_s",
                "load16x4_u",
                "load32x2_s",
                "load32x2_u",
                "load8_splat",
                "load16_splat",
                "load32_splat",
                "load64_splat",
                "load32_zero",
                "load64_zero",
                "load8_lane 15",
                "load16_lane 7",
                "load32_lane 3",
                "load64_lane 1",
            ][..],
        ),
        (
            "memory.write",
            &[
                "store",
                "store8_lane 15",
                "store16_lane 7",
                "store32_lane 3",
                "store64_lane 1",
            ][..],
        ),
    ] {
        for op in ops {
            let read = op.starts_with("load");
            let vector = if !read || op.contains("_lane") {
                "local.get 0"
            } else {
                ""
            };
            let drop = if read { "drop" } else { "" };
            let source = format!(
                r#"(module (memory 1)
                (func $access (param v128) i32.const 0 {vector} v128.{op} {drop})
                (func (export "main") (result i32) (effects {effect})
                    v128.const i32x4 1 2 3 4 call $access i32.const 42))"#
            );
            let build = ["build", "effects.wat", "-o", "effects.wasm"];
            p.put("effects.wat", &source);
            p.cli(&build, 0);
            let previous = p.read("effects.wasm");
            p.put("effects.wat", &source.replace(effect, ""));
            let error = p.cli(&build, 2);
            assert!(
                error.contains("UNDECLARED_EFFECT") && error.contains(effect),
                "{op}: {error}"
            );
            assert_eq!(p.read("effects.wasm"), previous);
        }
    }
}
