mod common;
use common::Project;
use std::fs;
use std::process::{Command, Output};

const SUITE: &str = r#"(module
  (import "target" "probe" (func $probe (param i32) (result i32)))
  (func (export "test_zulu") (result i32)
    (i32.eq (call $probe (i32.const 3)) (i32.const 4)))
  (func (export "test_alpha") (result i32)
    (i32.eq (call $probe (i32.const 5)) (i32.const 6))))"#;
const TARGET: &str = r#"(module
  (func (export "probe") (param i32) (result i32)
    (i32.add (local.get 0) (i32.const 1))))"#;

fn wasm(project: &Project, name: &str, text: &str) {
    fs::write(project.0.join(name), wat::parse_str(text).unwrap()).unwrap();
}

fn test(project: &Project, store: &Project) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_watt"));
    command
        .current_dir(&project.0)
        .env("WATT_TEST_CACHE_DIR", &store.0)
        .env_remove("WATT_TEST_CACHE_BYTES")
        .args(["test", "suite.wasm", "--target", "target.wasm"]);
    command
}

fn expect(output: Output, status: i32, reason: &str) -> Vec<u8> {
    let err = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(status), "{err}");
    assert!(err.contains(reason), "expected {reason:?}, got {err:?}");
    output.stdout
}

fn entries(store: &Project) -> Vec<std::path::PathBuf> {
    fs::read_dir(store.0.join("watt-test-v1"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|p| p.extension().is_some_and(|ext| ext == "entry"))
        .collect()
}

#[cfg(target_os = "linux")]
#[test]
fn a_cache_path_that_cannot_open_an_entry_runs_the_suite_fresh() {
    const BASE_BYTES: usize = 4041;
    let project = Project::new("long-cache-path-suite");
    let store = Project::new("long-cache-path-store");
    wasm(&project, "suite.wasm", SUITE);
    wasm(&project, "target.wasm", TARGET);

    // On Linux the namespace and lock still fit in PATH_MAX, but the
    // 64-digit entry name makes the full path exceed it.
    let mut base = store.0.canonicalize().unwrap();
    while base.as_os_str().len() < BASE_BYTES - 1 {
        let remaining = BASE_BYTES - base.as_os_str().len() - 1;
        base.push("x".repeat(remaining.min(128)));
        fs::create_dir(&base).unwrap();
    }
    let output = expect(
        test(&project, &store)
            .env("WATT_TEST_CACHE_DIR", &base)
            .env_remove("WATT_TEST_FUEL")
            .output()
            .unwrap(),
        0,
        "test cache: bypass",
    );
    assert_eq!(output, b"PASS test_zulu (1)\nPASS test_alpha (1)\n");
    let files: Vec<_> = fs::read_dir(base.join("watt-test-v1"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(files, ["lock"]);
}

#[test]
fn reused_addition_suite_tracks_only_the_replaced_target() {
    let project = Project::new("reuse-addition-suite");
    let store = Project::new("reuse-addition-store");
    let math = include_str!("../examples/agent/math.watt");
    project.put("checks.watt", include_str!("../examples/agent/checks.watt"));
    project.put("math.watt", math);
    project.put("wrong.watt", &math.replacen("i32.add", "i32.sub", 1));
    project.cli(
        &["test", "--emit-wasm", "checks.watt", "-o", "suite.wasm"],
        0,
    );
    project.cli(&["build", "math.watt", "-o", "target.wasm"], 0);
    project.cli(&["build", "wrong.watt", "-o", "wrong.wasm"], 0);
    let suite = project.read("suite.wasm");
    let add = project.read("target.wasm");
    let sub = project.read("wrong.wasm");
    assert_eq!(add.len(), sub.len());
    assert_ne!(add, sub);

    // Keep the path, length and modification time fixed across the README example.
    let target = project.0.join("target.wasm");
    let modified = target.metadata().unwrap().modified().unwrap();
    let replace = |bytes: &[u8]| {
        fs::write(&target, bytes).unwrap();
        fs::File::options()
            .write(true)
            .open(&target)
            .unwrap()
            .set_modified(modified)
            .unwrap();
    };
    let run = |status, reason: &str| {
        let output = test(&project, &store).output().unwrap();
        assert_eq!(project.read("suite.wasm"), suite);
        assert_eq!(entries(&store).len(), 1);
        expect(output, status, reason)
    };
    let pass = b"PASS test_add (1)\nPASS test_add#2 (1)\n";
    assert_eq!(run(0, "test cache: miss"), pass);
    assert_eq!(run(0, "test cache: hit"), pass);
    replace(&sub);
    assert_eq!(
        run(1, "test cache: miss"),
        b"FAIL test_add (0)\nFAIL test_add#2 (0)\n"
    );
    replace(&add);
    assert_eq!(run(0, "test cache: hit"), pass);
}

#[test]
fn caches_only_passing_results_for_exact_suite_target_and_grants() {
    let project = Project::new("cached-tests");
    let store = Project::new("cached-tests-storage");
    wasm(&project, "suite.wasm", SUITE);
    wasm(&project, "target.wasm", TARGET);
    let invoke = || test(&project, &store);

    let passed = expect(invoke().output().unwrap(), 0, "test cache: miss");
    assert_eq!(passed, b"PASS test_zulu (1)\nPASS test_alpha (1)\n");
    for expected in [
        ("hit", ""),
        ("verified", "--verify-cache"),
        ("bypass", "--no-cache"),
    ] {
        let mut cmd = invoke();
        if !expected.1.is_empty() {
            cmd.arg(expected.1);
        }
        assert_eq!(
            expect(
                cmd.output().unwrap(),
                0,
                &format!("test cache: {}", expected.0)
            ),
            passed
        );
    }
    assert_eq!(
        expect(
            invoke()
                .env("WATT_TEST_CACHE_DIR", store.0.join("missing"))
                .output()
                .unwrap(),
            0,
            "open configured cache directory",
        ),
        passed
    );
    expect(
        invoke()
            .env_remove("WATT_TEST_CACHE_DIR")
            .arg("--verify-cache")
            .output()
            .unwrap(),
        2,
        "requires WATT_TEST_CACHE_DIR",
    );
    let record_path = entries(&store).remove(0);
    let namespace = record_path.parent().unwrap();
    let pending = namespace.join("pending");
    fs::remove_file(&record_path).unwrap();
    fs::create_dir(&pending).unwrap();
    let out = invoke().output().unwrap();
    assert!(String::from_utf8_lossy(&out.stderr).contains("test cache: bypass"));
    assert_eq!(expect(out, 0, "test cache: miss"), passed);
    assert!(!record_path.exists());
    fs::remove_dir(&pending).unwrap();
    assert_eq!(
        expect(invoke().output().unwrap(), 0, "test cache: miss"),
        passed
    );
    assert_eq!(entries(&store).len(), 1);
    let entry = entries(&store).remove(0);
    let record = fs::read(&entry).unwrap();
    // A changed result record is a miss even though its action key is intact.
    let mut corrupt = record.clone();
    *corrupt.last_mut().unwrap() ^= 1;
    fs::write(&entry, corrupt).unwrap();
    assert_eq!(
        expect(invoke().output().unwrap(), 0, "test cache: miss"),
        passed
    );
    assert_eq!(fs::read(&entry).unwrap(), record);

    let out = invoke().env("WATT_TEST_FUEL", "1").output().unwrap();
    assert!(!String::from_utf8_lossy(&out.stderr).contains("test cache: hit"));
    expect(out, 2, "all fuel consumed");
    assert_eq!(entries(&store).len(), 1);

    let target_path = project.0.join("target.wasm");
    let before = target_path.metadata().unwrap();
    wasm(
        &project,
        "target.wasm",
        &TARGET.replace("const 1", "const 2"),
    );
    fs::File::options()
        .write(true)
        .open(&target_path)
        .unwrap()
        .set_modified(before.modified().unwrap())
        .unwrap();
    let after = target_path.metadata().unwrap();
    assert_eq!(
        (after.len(), after.modified().unwrap()),
        (before.len(), before.modified().unwrap())
    );
    for _ in 0..2 {
        assert!(expect(invoke().output().unwrap(), 1, "test cache: miss").starts_with(b"FAIL"));
    }
    wasm(&project, "target.wasm", TARGET);
    assert_eq!(
        expect(invoke().output().unwrap(), 0, "test cache: hit"),
        passed
    );

    wasm(&project, "suite.wasm", &SUITE.replace("const 4", "const 5"));
    for _ in 0..2 {
        assert!(expect(invoke().output().unwrap(), 1, "test cache: miss").starts_with(b"FAIL"));
    }
    assert_eq!(entries(&store), [entry]);
}

#[test]
fn test_cache_distinguishes_unset_and_explicit_resource_grants() {
    let project = Project::new("test-cache-resource-grants");
    let store = Project::new("test-cache-resource-grants-storage");
    wasm(&project, "suite.wasm", SUITE);
    wasm(
        &project,
        "target.wasm",
        &TARGET.replacen("(module", "(module (memory 257) (table 10001 funcref)", 1),
    );
    let invoke = || {
        let mut cmd = test(&project, &store);
        cmd.env_remove("WATT_MEMORY_BYTES")
            .env_remove("WATT_TABLE_ELEMENTS");
        cmd
    };
    let pass = expect(invoke().output().unwrap(), 0, "test cache: miss");
    assert_eq!(pass, b"PASS test_zulu (1)\nPASS test_alpha (1)\n");
    for (key, value, reason) in [
        ("WATT_MEMORY_BYTES", "16777216", "memory"),
        ("WATT_TABLE_ELEMENTS", "10000", "table"),
    ] {
        let denied = invoke().env(key, value).output().unwrap();
        assert!(!String::from_utf8_lossy(&denied.stderr).contains("test cache: hit"));
        expect(denied, 2, reason);
    }
    assert_eq!(
        expect(invoke().output().unwrap(), 0, "test cache: hit"),
        pass
    );
    assert_eq!(entries(&store).len(), 1);
}

#[test]
fn runs_coverage_reports_open_modules_floats_and_growth_fresh() {
    let project = Project::new("cached-tests-exclusions");
    let store = Project::new("cached-tests-exclusions-storage");
    wasm(&project, "suite.wasm", SUITE);
    wasm(&project, "target.wasm", TARGET);
    let invoke = || test(&project, &store);
    let pass = expect(invoke().output().unwrap(), 0, "test cache: miss");

    let out = invoke().arg("--coverage").output().unwrap();
    assert!(!String::from_utf8_lossy(&out.stderr).contains("test cache: hit"));
    expect(out, 2, "required coverage unavailable");
    assert_eq!(
        expect(
            invoke().args(["--report", "tests.json"]).output().unwrap(),
            0,
            "test cache: bypass"
        ),
        pass
    );
    assert!(serde_json::from_slice::<serde_json::Value>(&project.read("tests.json")).is_ok());
    project.put(
        "inline.watt",
        include_str!("../examples/square/square.watt"),
    );
    let fresh = project.cli(&["test", "inline.watt"], 0);
    let mut source_test = Command::new(env!("CARGO_BIN_EXE_watt"));
    source_test
        .current_dir(&project.0)
        .env("WATT_TEST_CACHE_DIR", &store.0)
        .args(["test", "inline.watt"]);
    assert_eq!(
        expect(source_test.output().unwrap(), 0, "test cache: bypass"),
        fresh.as_bytes()
    );

    wasm(
        &project,
        "target.wasm",
        &TARGET.replace("(i32.add", "(drop (f32.const nan)) (i32.add"),
    );
    assert_eq!(
        expect(
            invoke().output().unwrap(),
            0,
            "outside the deterministic profile"
        ),
        pass
    );
    wasm(
        &project,
        "target.wasm",
        &TARGET
            .replace("(module", "(module (memory 1 2)")
            .replace("(i32.add", "(drop (memory.grow (i32.const 1))) (i32.add"),
    );
    assert_eq!(
        expect(
            invoke().output().unwrap(),
            0,
            "outside the deterministic profile"
        ),
        pass
    );
    wasm(
        &project,
        "target.wasm",
        &TARGET.replace("(module", "(module (import \"host\" \"io\" (func))"),
    );
    expect(
        invoke().output().unwrap(),
        2,
        "outside the deterministic profile",
    );

    wasm(&project, "target.wasm", TARGET);
    wasm(
        &project,
        "suite.wasm",
        &SUITE.replace("\"target\" \"probe\"", "\"host\" \"probe\""),
    );
    expect(
        invoke().output().unwrap(),
        2,
        "unsupported suite import module",
    );
    wasm(
        &project,
        "suite.wasm",
        &SUITE.replace("test_zulu", "unexpected"),
    );
    expect(invoke().output().unwrap(), 2, "unexpected suite export");
    assert_eq!(entries(&store).len(), 1);
}

#[test]
fn ambiguous_suite_metadata_cannot_reuse_or_record_a_pass() {
    use wasm_encoder::{CustomSection, Section};

    let p = Project::new("suite-map-keys");
    let store = Project::new("suite-map-keys-store");
    wasm(
        &p,
        "target.wasm",
        r#"(module (memory 1)
        (func (export "read") (result i32) i32.const 0 i32.load))"#,
    );
    let code = wat::parse_str(
        r#"(module
        (import "target" "read" (func $read (result i32)))
        (func (export "test_probe") (result i32) call $read drop unreachable))"#,
    )
    .unwrap();
    // Build the map as text. A JSON object builder would remove duplicate keys.
    let set = |traps: &str, effects: &str| {
        let data = format!(
            r#"{{"traps":{{{traps}}},"effects":{{{effects}}},"samples":{{}},"minimum":null}}"#
        );
        let mut suite = code.clone();
        CustomSection {
            name: "watt.tests.v1".into(),
            data: data.as_bytes().into(),
        }
        .append_to(&mut suite);
        fs::write(p.0.join("suite.wasm"), suite).unwrap();
    };
    let valid = r#""test_probe":"unreachable""#;
    let wrong = r#""test_probe":"out-of-bounds""#;
    let allowed = r#""read":["memory.read"]"#;
    let denied = r#""read":[]"#;
    let pass = b"PASS test_probe (1)\n";
    set(valid, allowed);
    let run = || test(&p, &store).output().unwrap();
    assert_eq!(expect(run(), 0, "test cache: miss"), pass);
    assert_eq!(expect(run(), 0, "test cache: hit"), pass);
    let saved = entries(&store);
    assert_eq!(saved.len(), 1);
    let reject = |reason: &str| {
        let out = run();
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{err}");
        assert!(
            out.stdout.is_empty() && !err.contains("test cache: hit"),
            "{err}"
        );
        assert!(err.contains(reason), "{err}");
        assert_eq!(entries(&store), saved);
    };
    for extra in [valid, wrong, r#""test_pr\u006fbe":"out-of-bounds""#] {
        set(&format!("{extra},{valid}"), allowed);
        reject("duplicate suite metadata key");
    }
    set(&format!("{valid},{wrong}"), allowed);
    reject("duplicate suite metadata key");
    for extra in [denied, r#""re\u0061d":[]"#] {
        set(valid, &format!("{extra},{allowed}"));
        reject("duplicate suite metadata key");
    }
    set(valid, &format!("{allowed},{denied}"));
    reject("duplicate suite metadata key");
    for (value, reason) in [
        ("unreachable", "unknown trap test test_other"),
        ("unsupported", "unsupported expected trap unsupported"),
    ] {
        set(&format!(r#"{valid},"test_other":"{value}""#), allowed);
        reject(reason);
    }
    set(valid, allowed);
    assert_eq!(expect(run(), 0, "test cache: hit"), pass);
    assert_eq!(
        expect(
            test(&p, &store).arg("--verify-cache").output().unwrap(),
            0,
            "test cache: verified"
        ),
        pass
    );
}

#[test]
fn target_only_coverage_minimum_precedes_saved_verdicts() {
    use wasm_encoder::{CustomSection, Section};

    let p = Project::new("target-policy");
    let store = Project::new("target-policy-store");
    wasm(&p, "suite.wasm", SUITE);
    wasm(&p, "target.wasm", TARGET);
    let production = p.read("target.wasm");
    let pass = b"PASS test_zulu (1)\nPASS test_alpha (1)\n";
    let run = |args: &[&str]| test(&p, &store).args(args).output().unwrap();
    assert_eq!(expect(run(&[]), 0, "test cache: miss"), pass);
    let saved = entries(&store);
    assert_eq!(saved.len(), 1);
    let reason = "required coverage unavailable: provide source";
    for minimum in [0, 100] {
        // The guest's target command keeps this policy, ordinary build does not.
        let mut target = production.clone();
        let data = serde_json::to_vec(&serde_json::json!({
            "effects": {}, "traps": {}, "samples": {}, "minimum": minimum,
        }))
        .unwrap();
        CustomSection {
            name: "watt.tests.v1".into(),
            data: data.into(),
        }
        .append_to(&mut target);
        fs::write(p.0.join("target.wasm"), &target).unwrap();
        let disk = format!("case-{minimum}.disk");
        p.cli(&["disk", "create", &disk, "suite.wasm", "target.wasm"], 0);
        let before = p.read(&disk);
        p.put("report.json", "prior report");
        for args in [
            &[][..],
            &["--verify-cache"],
            &["--no-cache"],
            &["--report", "report.json"],
            &["--disk", &disk],
        ] {
            let out = run(args);
            let err = String::from_utf8_lossy(&out.stderr);
            assert!(
                !err.contains("test cache: hit") && !err.contains("test cache: verified"),
                "{err}"
            );
            assert!(expect(out, 2, reason).is_empty());
            assert_eq!(entries(&store), saved);
            assert_eq!(p.read("report.json"), b"prior report");
            assert_eq!(p.read(&disk), before);
            assert_eq!(p.read("target.wasm"), target);
        }
        p.put(
            "probe.wat",
            &format!(";; @coverage lines >= {minimum}%\n{TARGET}"),
        );
        let log = p.cli(
            &[
                "test",
                "suite.wasm",
                "--target",
                "probe.wat",
                "--report",
                "source.json",
            ],
            0,
        );
        assert!(log.contains("PASS coverage"), "{log}");
        let report: serde_json::Value = serde_json::from_slice(&p.read("source.json")).unwrap();
        assert_eq!(report["run"]["coverage"]["minimum"], minimum);
    }
    fs::write(p.0.join("target.wasm"), production).unwrap();
    assert_eq!(expect(run(&[]), 0, "test cache: hit"), pass);
}

#[test]
fn duplicate_samples_cannot_replace_the_reported_counterexample() {
    use wasm_encoder::{CustomSection, Section};

    let p = Project::new("reported-sample");
    let store = Project::new("reported-sample-store");
    let suite = wat::parse_str(
        r#"(module
        (import "target" "inverse" (func $inverse (param i32) (result i32)))
        (func (export "test_inverse@inverse_value-0") (result i32)
            (i32.eq (call $inverse (i32.const 0)) (i32.const 100))))"#,
    )
    .unwrap();
    // Only the custom section changes. The executable passes 0 every time.
    let set = |samples: &str| {
        let data =
            format!(r#"{{"effects":{{}},"traps":{{}},"samples":{{{samples}}},"minimum":null}}"#);
        let mut bytes = suite.clone();
        CustomSection {
            name: "watt.tests.v1".into(),
            data: data.as_bytes().into(),
        }
        .append_to(&mut bytes);
        fs::write(p.0.join("suite.wasm"), bytes).unwrap();
    };
    let valid = r#""test_inverse@inverse_value-0":[{"seed":42,"index":0,"version":1,"property":"inverse_value"},[0]]"#;
    let other = valid.replace("42", "123").replace("[0]", "[67]");
    let report = || {
        test(&p, &store)
            .args(["--report", "out.json"])
            .output()
            .unwrap()
    };
    wasm(
        &p,
        "target.wasm",
        include_str!("../examples/contracts/faulty.watt"),
    );
    set(valid);
    let fail = report();
    assert_eq!(fail.status.code(), Some(1));
    let saved = p.read("out.json");
    let value: serde_json::Value = serde_json::from_slice(&saved).unwrap();
    let first = &value["run"]["counterexamples"][0];
    assert_eq!(first["sample"]["seed"], 42);
    assert_eq!(first["args"], serde_json::json!([0]));
    for samples in [
        format!("{other},{valid}"),
        format!("{valid},{other}"),
        format!("{valid},{}", other.replace("test_", r"t\u0065st_")),
    ] {
        set(&samples);
        assert!(expect(report(), 2, "duplicate suite metadata key").is_empty());
        assert_eq!(p.read("out.json"), saved);
    }
    wasm(
        &p,
        "target.wasm",
        include_str!("../examples/contracts/percentage.watt"),
    );
    let run = || test(&p, &store).output().unwrap();
    assert!(expect(run(), 2, "duplicate suite metadata key").is_empty());
    set(valid);
    assert_eq!(
        expect(run(), 0, "test cache: miss"),
        b"PASS test_inverse@inverse_value-0 (1)\n"
    );
}
