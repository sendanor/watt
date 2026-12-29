mod common;
use common::Project;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const SQUARE: &str = include_str!("../examples/measure/square.watt");
const SUITE: &str = include_str!("../examples/measure/square-bench.watt");
const PROFILE: &str = include_str!("../examples/measure/profile.watt");

fn project(name: &str) -> Project {
    let p = Project::new(name);
    p.put("square.watt", SQUARE);
    p.put("suite.watt", SUITE);
    p.put("profile.watt", PROFILE);
    p
}

fn json_run(p: &Project, args: &[&str]) -> Value {
    let mut args = args.to_vec();
    args.push("--json");
    serde_json::from_str(&p.cli(&args, 0)).unwrap()
}

#[test]
fn separate_harness_roundtrips_and_runs_two_implementations() {
    let p = project("harness");
    for src in ["square.watt", "suite.watt", "profile.watt"] {
        p.cli(&["check", src], 0);
        p.cli(&["lint", src, "--strict"], 0);
        p.cli(&["fmt", src, "--check"], 0);
    }
    p.cli(&["test", "square.watt"], 0);
    p.cli(&["build", "square.watt", "-o", "a.wasm"], 0);
    p.put(
        "plain.watt",
        &SQUARE
            .lines()
            .filter(|l| !l.contains("benchmark"))
            .collect::<Vec<_>>()
            .join("\n"),
    );
    p.cli(&["build", "plain.watt", "-o", "b.wasm"], 0);
    assert_eq!(p.read("a.wasm"), p.read("b.wasm"));
    for (src, out) in [("square.watt", "inline.wasm"), ("suite.watt", "suite.wasm")] {
        p.cli(&["bench", src, "--emit-wasm", "-o", out], 0);
    }
    assert_eq!(p.read("inline.wasm"), p.read("suite.wasm"));
    let a = json_run(
        &p,
        &[
            "bench",
            "inline.wasm",
            "--target",
            "a.wasm",
            "--report",
            "out.json",
        ],
    );
    assert_eq!(a["runtime"][0]["result"], 1764);
    assert_eq!(a["runtime"][1]["result"], 1849);
    assert_eq!(a["workload"]["iterations"], 1000);
    assert_eq!(
        a["runtime"][0]["samples_ns_per_op"]
            .as_array()
            .unwrap()
            .len(),
        7
    );
    assert!(a["build"]["source_build_ns"].is_null());
    assert!(a["build"]["cold_compile_ns"].is_number() && a["build"]["instantiate_ns"].is_number());
    assert!(a["unavailable"]
        .as_array()
        .unwrap()
        .contains(&json!("allocations_per_op")));
    p.put("b.wat", include_str!("../examples/square/b.wat"));
    let b = json_run(
        &p,
        &[
            "bench",
            "b.wat",
            "--suite",
            "suite.watt",
            "--baseline",
            "out.json",
            "--baseline-target",
            "a.wasm",
        ],
    );
    assert_eq!(a["runtime"][0]["checksum"], b["runtime"][0]["checksum"]);
    assert_eq!(a["workload_sha256"], b["workload_sha256"]);
    assert_eq!(b["changes"][0]["kind"], "IMPLEMENTATION_CHANGED");
    assert!(b["build"]["source_build_ns"].is_number());
    p.cli(
        &[
            "bench",
            "suite.watt",
            "--target",
            "square.watt",
            "--baseline",
            "out.json",
            "--baseline-target",
            "b.wat",
        ],
        2,
    );
    let mut bytes = p.read("inline.wasm");
    bytes.push(0);
    std::fs::write(p.0.join("modified.wasm"), bytes).unwrap();
    assert!(p
        .cli(&["bench", "modified.wasm", "--target", "a.wasm"], 2)
        .contains("does not match"));
    p.cli(&["bench", "a.wasm"], 2);
    let mut other = p.read("a.wasm");
    other.extend_from_slice(b"\x00\x04\x03xyz");
    std::fs::write(p.0.join("other.wasm"), other).unwrap();
    p.cli(&["bench", "other.wasm"], 2);
    p.put("renamed.watt", &SQUARE.replace("square", "square2"));
    let c = json_run(
        &p,
        &[
            "bench",
            "renamed.watt",
            "--baseline",
            "out.json",
            "--baseline-target",
            "a.wasm",
        ],
    );
    for row in c["comparisons"].as_array().unwrap() {
        assert_eq!(row["reason"], "CROSS_RUN_FAILED");
    }
}

#[test]
fn extracting_a_separate_harness_protects_the_unbuilt_target_sources() {
    let p = project("bench-source-outputs");
    let entry = include_str!("../examples/link/src/main.watt");
    let leaf = include_str!("../examples/link/lib/math.watt");
    p.put("src/main.watt", entry);
    p.put("lib/math.watt", leaf);
    p.put(
        "app.watt",
        r#"(module (import-source "src/main.watt" "main" (func $main (result i32))))"#,
    );
    let emit = |out: &str, status| {
        p.cli(
            &[
                "bench",
                "app.watt",
                "--suite",
                "suite.watt",
                "--emit-wasm",
                "-o",
                out,
            ],
            status,
        )
    };
    assert!(emit("lib/math.watt", 2).contains("refusing to overwrite input"));
    assert_eq!(p.read("lib/math.watt"), leaf.as_bytes());
    p.put("other.wasm", "old");
    emit("other.wasm", 0);
    p.cli(
        &["bench", "suite.watt", "--emit-wasm", "-o", "suite.wasm"],
        0,
    );
    assert_eq!(p.read("other.wasm"), p.read("suite.wasm"));
}

#[test]
fn standalone_benchmark_root_must_be_a_directory() {
    let p = project("bench-directory-root");
    let emit = |root, status| {
        p.cli(
            &[
                "bench",
                "suite.watt",
                "--root",
                root,
                "--emit-wasm",
                "-o",
                "harness.wasm",
            ],
            status,
        )
    };
    emit(".", 0);
    let harness = p.read("harness.wasm");
    // A regular file starts with its own path but cannot be a source root.
    p.put("harness.wasm", "prior");
    emit("suite.watt", 2);
    assert_eq!(p.read("harness.wasm"), b"prior");
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("suite.watt", p.0.join("alias")).unwrap();
        emit("alias", 2);
        assert_eq!(p.read("harness.wasm"), b"prior");
    }
    emit(".", 0);
    assert_eq!(p.read("harness.wasm"), harness);
}

#[test]
fn benchmark_interfaces_cannot_silently_discard_contracts() {
    let p = project("benchmark-signatures");
    let check = ["check", "suite.watt"];
    let emit = ["bench", "suite.watt", "--emit-wasm", "-o", "out.wasm"];
    let with_suite = [
        "bench",
        "square.watt",
        "--suite",
        "suite.watt",
        "--emit-wasm",
        "-o",
        "out.wasm",
    ];
    p.cli(&check, 0);
    p.cli(&emit, 0);
    let harness = p.read("out.wasm");
    p.cli(&with_suite, 0);
    assert_eq!(p.read("out.wasm"), harness);

    // Extraction must protect sources even when the target is still a declaration
    // or two bindings resolve to the same file.
    p.put(
        "links.watt",
        r#"(module
          (import-source "square.watt" "square" (type $T (func (param i32) (result i32))))
          (import-source "./square.watt" "square" (func $f (type $T)))
          (export "square" (func $f)))"#,
    );
    p.put("declarations.watt", SUITE);
    let extract = |entry, output, status| {
        let mut args = with_suite;
        args[1] = entry;
        args[6] = output;
        p.cli(&args, status)
    };
    for entry in ["links.watt", "declarations.watt"] {
        p.put("out.wasm", "previous");
        extract(entry, "out.wasm", 0);
        assert_eq!(p.read("out.wasm"), harness);
    }
    let log = extract("links.watt", "square.watt", 2);
    assert!(log.contains("refusing to overwrite input"), "{log}");
    assert_eq!(p.read("square.watt"), SQUARE.as_bytes());

    // Even a well-formed promise cannot be enforced by this harness.
    // In particular, a false precondition must not become an ordinary run.
    for clause in [
        "(effects)",
        "(requires (i32.const 0))",
        "(effects missing.permission)",
        "(requires)",
        "(ensures (i32.const 5) (i32.const 6))",
        "(property $wrong)",
    ] {
        let suite = SUITE.replacen("(result i32)", &format!("(result i32) {clause}"), 1);
        p.put("suite.watt", &suite);
        p.cli(&check, 2);
        p.put("out.wasm", "previous");
        for args in [&emit[..], &with_suite[..]] {
            p.cli(args, 2);
            assert_eq!(p.read("out.wasm"), b"previous", "{clause}");
        }
    }
}

#[test]
fn benchmark_root_confines_source_suites() {
    let p = Project::new("bench-source-root");
    p.put("src/square.watt", SQUARE);
    p.put("src/suite.watt", SUITE);
    p.put("src-extra/suite.watt", SUITE);
    p.cli(&["build", "src/square.watt", "-o", "app.wasm"], 0);

    let emit = |suite, status| {
        p.cli(
            &[
                "bench",
                "src/square.watt",
                "--root",
                "src",
                "--suite",
                suite,
                "--emit-wasm",
                "-o",
                "harness.wasm",
            ],
            status,
        )
    };
    emit("src/suite.watt", 0);
    let original = p.read("harness.wasm");
    assert!(emit("src-extra/suite.watt", 2).contains("source outside benchmark root"));
    assert_eq!(p.read("harness.wasm"), original);
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("../src-extra/suite.watt", p.0.join("src/alias.watt")).unwrap();
        assert!(emit("src/alias.watt", 2).contains("source outside benchmark root"));
        assert_eq!(p.read("harness.wasm"), original);
    }

    // The source root contains the workload. Its compiled implementation
    // may reside elsewhere in the workspace.
    let run = |suite, status| {
        p.cli(
            &[
                "bench",
                suite,
                "--root",
                "src",
                "--target",
                "app.wasm",
                "--iterations",
                "1",
                "--samples",
                "1",
                "--json",
            ],
            status,
        )
    };
    let report: Value = serde_json::from_str(&run("src/suite.watt", 0)).unwrap();
    assert_eq!(report["runtime"][0]["result"], 1764);
    assert!(run("src-extra/suite.watt", 2).contains("source outside benchmark root"));
}

#[test]
fn workload_and_criteria_have_independent_history() {
    let p = project("compare");
    let log = p.cli(
        &[
            "bench",
            "square.watt",
            "--samples",
            "3",
            "--report",
            "old",
            "--max-ns",
            "0",
        ],
        1,
    );
    assert!(log.contains("FAIL") && log.contains("result=1849"));
    p.put("candidate.wat", include_str!("../examples/square/b.wat"));
    let args = [
        "bench",
        "candidate.wat",
        "--suite",
        "suite.watt",
        "--iterations",
        "100",
        "--samples",
        "3",
        "--baseline",
        "old",
    ];
    let result = json_run(&p, &args);
    assert_eq!(result["comparisons"][0]["status"], "incomparable");
    let diff = &result["changes"][2];
    assert_eq!(diff["kind"], "WORKLOAD_CHANGED");
    assert_eq!(diff["old"]["iterations"], 1000);
    assert_eq!(diff["new"]["iterations"], 100);
    let mut both = args.to_vec();
    both.extend(["--baseline-target", "square.watt"]);
    let result = json_run(&p, &both);
    assert_eq!(result["comparisons"].as_array().unwrap().len(), 2);
    if !result["environment"]["cpu"].is_null() {
        for (i, h) in ["old_sha256", "new_sha256"].iter().enumerate() {
            assert_eq!(result["comparisons"][i]["workload_sha256"], diff[h]);
        }
    }
    assert!(p
        .cli(
            &[
                "bench",
                "square.watt",
                "--seed",
                "77",
                "--samples",
                "3",
                "--baseline",
                "old"
            ],
            0
        )
        .contains("WORKLOAD_CHANGED"));
    let mut old: Value = serde_json::from_slice(&p.read("old")).unwrap();
    old["max_ns"] = json!(90);
    for case in old["runtime"].as_array_mut().unwrap() {
        case["samples_ns_per_op"] = json!([99.0, 100.0, 101.0]);
    }
    p.put("history", &old.to_string());
    let rechecked = json_run(&p, &["bench", "--recheck", "history", "--max-ns", "110"]);
    assert_eq!(
        rechecked["changes"],
        json!([{"kind":"THRESHOLD_CHANGED","old_max_ns":90,"new_max_ns":110,"old_passed":false,"new_passed":true}])
    );
    assert_eq!(rechecked["comparisons"], json!([]));
    assert_eq!(rechecked["runtime"][0]["median_ns_per_op"], 100.0);
    assert_eq!(rechecked["runtime"][0]["mad_ns_per_op"], 1.0);
    p.cli(&["bench", "--recheck", "history", "--max-ns", "101"], 1);
    // Batches of seven calls exposed a one-ULP drift on JSON replay.
    let samples = json!([1344.5714285714287, 1345.5714285714287, 1247.142857142857]);
    old["runtime"][0]["samples_ns_per_op"] = samples.clone();
    p.put("fractional", &old.to_string());
    let replay = json_run(
        &p,
        &["bench", "--recheck", "fractional", "--max-ns", "2000"],
    );
    assert_eq!(replay["runtime"][0]["samples_ns_per_op"], samples);
    old["runtime"][0]["samples_ns_per_op"] = json!([]);
    p.put("bad", &old.to_string());
    p.cli(&["bench", "--recheck", "bad", "--max-ns", "101"], 2);
    old["workload"]["iterations"] = json!(99);
    p.put("bad", &old.to_string());
    p.cli(&["bench", "--recheck", "bad", "--max-ns", "101"], 2);
}

#[test]
fn benchmark_labels_cannot_add_result_lines_to_text_or_errors() {
    let p = Project::new("bench-label");
    let fixture = r#"(module (func (export "echo") (param i32) (result i32)
        (benchmark "latency\e2\80\a8FAIL forged (0)\e2\80\a9next" (args 5) (expect 5))
        local.get 0))"#;
    let bench = [
        "bench",
        "echo.watt",
        "--iterations",
        "1",
        "--samples",
        "1",
        "--report",
        "bench.json",
    ];
    p.put("echo.watt", fixture);
    let text = p.cli(&bench, 0);
    let saved = p.read("bench.json");
    let report: Value = serde_json::from_slice(&saved).unwrap();
    assert_eq!(
        report["runtime"][0]["name"],
        "latency\u{2028}FAIL forged (0)\u{2029}next"
    );
    assert_eq!(report["runtime"][0]["result"], 5);
    let replay = p.cli(
        &[
            "bench",
            "--recheck",
            "bench.json",
            "--max-ns",
            "18446744073709551615",
        ],
        0,
    );
    p.put("echo.watt", &fixture.replace("expect 5", "expect 6"));
    let error = p.cli(&bench, 2);
    assert!(error.contains("expected Some(6), got 5"), "{error:?}");
    for output in [text, replay, error] {
        assert!(
            output.contains(r"latency\u{2028}FAIL forged (0)\u{2029}next"),
            "{output:?}"
        );
        assert!(!output.contains(['\u{2028}', '\u{2029}']));
    }
    assert_eq!(p.read("bench.json"), saved);
}

#[test]
fn recheck_keeps_saved_metadata_on_its_line_and_in_the_json() {
    let p = project("bench-saved-text");
    let mut report = json_run(
        &p,
        &[
            "bench",
            "square.watt",
            "--iterations",
            "1",
            "--samples",
            "3",
        ],
    );
    // Keep the threshold verdict independent of the machine running the test.
    for case in report["runtime"].as_array_mut().unwrap() {
        case["samples_ns_per_op"] = json!([99.0, 100.0, 101.0]);
    }
    report["environment"] = json!({"runtime": "local\u{85}unit", "cpu": "test\u{2028}CPU"});
    report["build"] = json!({"unit": "test\u{2029}build"});
    report["unavailable"] = json!(["allocations\ncopied line\rend", "size\u{85}bytes"]);
    let saved = report.to_string();
    p.put("saved.json", &saved);

    let log = p.cli(&["bench", "--recheck", "saved.json", "--max-ns", "101"], 1);
    assert!(
        !log.contains(['\r', '\u{85}', '\u{2028}', '\u{2029}']),
        "{log:?}"
    );
    let lines: Vec<_> = log.lines().collect();
    assert!(lines[0].ends_with(r#"runtime="local\u0085unit" cpu="test\u2028CPU""#));
    assert_eq!(lines[1], r#"build {"unit":"test\u2029build"}"#);
    assert_eq!(
        lines[4],
        r"unavailable: allocations\ncopied line\rend, size\u{85}bytes"
    );
    assert_eq!(lines.last(), Some(&"FAIL max_ns=Some(101)"));

    let replay = json_run(&p, &["bench", "--recheck", "saved.json", "--max-ns", "102"]);
    assert_eq!(replay["passed"], true);
    for key in ["environment", "build", "unavailable"] {
        assert_eq!(replay[key], report[key]);
    }
    assert_eq!(p.read("saved.json"), saved.as_bytes());
}

#[test]
fn recheck_preserves_integer_nanosecond_limits_above_f64_precision() {
    let p = project("bench-precise-limit");
    let mut history = json_run(
        &p,
        &[
            "bench",
            "square.watt",
            "--iterations",
            "1",
            "--samples",
            "1",
        ],
    );
    p.put("shell.watt", include_str!("../bootstrap/shell.watt"));
    p.cli(&["build", "shell.watt", "-o", "watt.wasm"], 0);
    p.cli(&["disk", "create", "dev", "watt.wasm"], 0);
    let shell = ["run", "--shell", "--disk", "dev", "watt.wasm", "--"];
    let base = 1u64 << 53;
    for (sample, limit, passed) in [
        (base as f64, base + 1, true),
        (base as f64, base, false),
        (0.999, 1, true),
        (1.001, 1, false),
        (u64::MAX as f64, u64::MAX, false),
    ] {
        for case in history["runtime"].as_array_mut().unwrap() {
            case["samples_ns_per_op"] = json!([sample]);
        }
        p.put("old.json", &history.to_string());
        p.cli(&["disk", "put", "dev", "old.json", "old.json"], 0);
        for prefix in [&[][..], shell.as_slice()] {
            let value = limit.to_string();
            let mut args = prefix.to_vec();
            args.extend([
                "bench",
                "--recheck",
                "old.json",
                "--max-ns",
                &value,
                "--json",
            ]);
            let output = p.cli(&args, i32::from(!passed));
            let report: Value = serde_json::from_str(&output).unwrap();
            assert_eq!(report["passed"], passed);
            assert_eq!(report["max_ns"], limit);
            assert_eq!(report["runtime"][0]["samples_ns_per_op"], json!([sample]));
        }
    }
}

#[test]
fn recheck_never_publishes_an_unreadable_throughput() {
    let p = Project::new("bench-finite-recheck");
    p.put(
        "id.watt",
        r#"(module (func (export "id") (param i32) (result i32)
          (benchmark "time" (args 4) (expect 4)) local.get 0))"#,
    );
    let mut history = json_run(
        &p,
        &["bench", "id.watt", "--iterations", "1", "--samples", "1"],
    );
    let recheck = |file: &str, flags: &[&str], code| {
        let mut args = vec!["bench", "--recheck", file, "--max-ns", "1"];
        args.extend_from_slice(flags);
        p.cli(&args, code);
    };
    // A finite sample can still overflow when converted to operations per second.
    for (sample, code) in [(1e-305, 2), (1e-298, 0), (1.125, 1)] {
        history["runtime"][0]["samples_ns_per_op"] = json!([sample]);
        p.put("history.json", &history.to_string());
        p.put("current.json", "prior");
        recheck("history.json", &["--report", "current.json"], code);
        let bytes = p.read("current.json");
        if code == 2 {
            assert_eq!(bytes, b"prior");
            continue;
        }
        let report: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(report["passed"], code == 0);
        assert_eq!(report["runtime"][0]["samples_ns_per_op"], json!([sample]));
        assert!(report["runtime"][0]["ops_per_second"]
            .as_f64()
            .unwrap()
            .is_finite());
        recheck("current.json", &["--json"], code);
    }
}

#[test]
fn compare_only_matching_results_and_environments() {
    let p = project("comparison");
    let args = [
        "bench",
        "square.watt",
        "--samples",
        "3",
        "--iterations",
        "10",
    ];
    let mut old = json_run(&p, &args);
    let runtime = old["environment"]["runtime"].as_str().unwrap();
    let version = runtime.strip_prefix("wasmtime-").unwrap();
    let mut lock = include_str!("../Cargo.lock").lines();
    assert!(lock.any(|line| line == r#"name = "wasmtime""#));
    assert_eq!(lock.next().unwrap(), format!(r#"version = "{version}""#));
    let compare = |v: &Value| {
        p.put("old", &v.to_string());
        let mut cli = args.to_vec();
        cli.extend(["--baseline", "old"]);
        json_run(&p, &cli)["comparisons"][0].clone()
    };
    old["runtime"][0]["samples_ns_per_op"] = json!([1e16, 1e16, 1e16]);
    old["runtime"][1]["samples_ns_per_op"] = json!([0.001, 0.001, 0.001]);
    if !old["environment"]["cpu"].is_null() {
        let result = compare(&old);
        assert_eq!(result["cases"][0]["status"], "faster");
        assert_eq!(result["cases"][1]["status"], "slower");
        old["runtime"][0]["samples_ns_per_op"] = json!([0.001, 5.0, 1e16]);
        old["runtime"][1]["checksum"] = json!(1);
        let result = compare(&old);
        assert_eq!(result["cases"][0]["status"], "inconclusive");
        assert_eq!(result["cases"][1]["status"], "result_changed");
    }
    // A prior engine's observations remain readable but cannot be timed
    // against this engine as if the two had the same runtime.
    old["environment"]["runtime"] = json!("wasmtime-25.0.3");
    let older = compare(&old);
    assert_eq!(older["status"], "incomparable");
    assert_eq!(older["reason"], "ENVIRONMENT_CHANGED_OR_UNKNOWN");
    p.cli(
        &["bench", "square.watt", "--samples", "1", "--report", "one"],
        0,
    );
    p.cli(
        &[
            "bench",
            "square.watt",
            "--samples",
            "1",
            "--baseline",
            "one",
        ],
        0,
    );
}

#[test]
fn rejects_bad_declarations_and_conflicting_options() {
    let p = project("badbench");
    for (before, after) in [
        ("small", "other"),
        ("small", ""),
        ("args 42", "args"),
        ("args 42", "args 2147483648xyz"),
        ("args 42", "range 0 4"),
        ("args 42", "args 42) (range 3 2"),
        ("(export \"square\")", ""),
        ("1764", "1763"),
    ] {
        p.put("bad.watt", &SQUARE.replace(before, after));
        p.cli(&["bench", "bad.watt"], 2);
    }
    for (before, after) in [
        ("param i32", "param i64"),
        ("benchmark $square", "benchmark $no"),
        ("benchmark $square", "test $square"),
    ] {
        p.put("case.watt", &SUITE.replace(before, after));
        p.cli(&["bench", "case.watt", "--impl", "square.watt"], 2);
    }
    p.put(
        "case.watt",
        &SUITE.replace("(args 42)", "(args 42) (range -2 2)"),
    );
    p.cli(&["bench", "case.watt", "--impl", "square.watt"], 0);
    for args in [
        &["--what"][..],
        &["--json", "--json"],
        &["--samples"],
        &["--samples", "0"],
        &["--iterations", "1000001"],
        &["--emit-wasm"],
        &["--emit-wasm", "-o", "square.watt"],
        &["--report", "same", "-o", "same"],
        &["--emit-wasm", "-o", "x", "--json"],
        &["--baseline-target", "square.watt"],
        &["--recheck", "old"],
        &["--target", "square.watt", "--suite", "suite.watt"],
    ] {
        let mut v = vec!["bench", "square.watt"];
        v.extend(args);
        p.cli(&v, 2);
    }
    p.cli(&["bench", "suite.watt"], 2);
    p.cli(&["bench", "suite.watt", "--target", "profile.watt"], 2);
    p.cli(&["bench", "profile.watt"], 2);
    p.cli(&["profile", "profile.watt", "--iterations", "101"], 2);
    // A report must not imply that export succeeded if the destination
    // cannot be written. A directory is invalid even for a privileged user.
    let log = p.cli(
        &[
            "profile",
            "profile.watt",
            "--no-sampling",
            "--pprof",
            ".",
            "--report",
            "missing.json",
        ],
        2,
    );
    assert!(log.contains("write ."));
    assert!(!p.0.join("missing.json").exists());
    p.cli(&["profile", "square.watt", "--invoke", "square"], 2);
    p.put(
        "trap.wat",
        r#"(module (func (export "main") (result i32) unreachable))"#,
    );
    p.cli(&["profile", "trap.wat", "--report", "trap.json"], 2);
    assert!(!p.0.join("trap.json").exists());
}

// Read the subset of profile.proto emitted by the CLI. This decoder only
// needs single-byte tags, unsigned varints and length-delimited fields.
#[derive(Default)]
struct Fields<'a> {
    numbers: std::collections::BTreeMap<u8, Vec<u64>>,
    data: std::collections::BTreeMap<u8, Vec<&'a [u8]>>,
}

fn fields(bytes: &[u8]) -> Fields<'_> {
    let mut out = Fields::default();
    let mut input = wasmparser::BinaryReader::new(bytes, 0);
    while !input.eof() {
        let key = input.read_u8().unwrap();
        let tag = key >> 3;
        match key & 7 {
            0 => out
                .numbers
                .entry(tag)
                .or_default()
                .push(input.read_var_u64().unwrap()),
            2 => {
                let len = input.read_var_u32().unwrap();
                out.data
                    .entry(tag)
                    .or_default()
                    .push(input.read_bytes(len as usize).unwrap());
            }
            _ => panic!("unsupported pprof wire type"),
        }
    }
    out
}

// Feed the exact observations from a native run to a fresh WATT encoder.
// The two encoders must agree on every byte before independent decoding.
fn guest_profile(p: &Project, report: &Value) -> Vec<u8> {
    use wasmtime::{Engine, Instance, Module, Store};
    let mut input = Vec::new();
    let mut names = std::collections::BTreeMap::new();
    let sites = report["sites"].as_array().unwrap();
    let stacks = report["cpu"]["stacks"].as_array().unwrap();
    for site in sites {
        for field in ["function", "offset", "line", "column"] {
            input.extend(
                u32::try_from(site[field].as_u64().unwrap())
                    .unwrap()
                    .to_le_bytes(),
            );
        }
        input.extend(site["hits"].as_u64().unwrap().to_le_bytes());
        input.extend(
            site["growth_pages"]
                .as_u64()
                .unwrap_or_default()
                .to_le_bytes(),
        );
        names
            .entry(site["function"].as_u64().unwrap() as u32)
            .or_insert(site);
    }
    for id in names.keys() {
        input.extend(id.to_le_bytes());
    }
    for stack in stacks {
        let frames = stack.as_array().unwrap();
        input.extend((frames.len() as u32).to_le_bytes());
        for frame in frames {
            input.extend((frame.as_i64().unwrap_or(-1) as i32).to_le_bytes());
        }
    }
    let mut label = |text: &str| {
        input.extend((text.len() as u32).to_le_bytes());
        input.extend(text.as_bytes());
    };
    label(&format!(
        "Wasm SHA-256 {}",
        report["wasm_sha256"].as_str().unwrap()
    ));
    let missing = report["unavailable"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n.as_str().unwrap())
        .collect::<Vec<_>>()
        .join(", ");
    label(&format!("Unavailable measurements: {missing}"));
    for site in names.values() {
        label(site["name"].as_str().unwrap());
        label(site["file"].as_str().unwrap());
    }
    p.put("measure.watt", include_str!("../bootstrap/measure.watt"));
    p.cli(&["build", "measure.watt", "-o", "meter.wasm"], 0);
    let engine = Engine::default();
    let module = Module::new(&engine, p.read("meter.wasm")).unwrap();
    let mut store = Store::new(&engine, ());
    let driver = Instance::new(&mut store, &module, &[]).unwrap();
    let memory = driver.get_memory(&mut store, "memory").unwrap();
    memory.write(&mut store, 0, &input).unwrap();
    let encode = driver
        .get_typed_func::<(u32, u32, u32, u32), u32>(&mut store, "pprof")
        .unwrap();
    let size = encode
        .call(
            &mut store,
            (
                input.len() as u32,
                sites.len() as u32,
                names.len() as u32,
                stacks.len() as u32,
            ),
        )
        .unwrap();
    memory.data(&store)[2097152..2097152 + size as usize].to_vec()
}

// Compare each original byte offset, including instructions with zero hits.
// The copy runs on a private store with no imports and a finite fuel grant.
fn compare_counters(p: &Project, original: &[u8], report: &Value) {
    use wasmtime::{Config, Engine, Instance, Module, Store};
    let engine = Engine::new(Config::new().consume_fuel(true)).unwrap();
    let mut store = Store::new(&engine, ());
    store.set_fuel(500_000_000).unwrap();
    let driver = Instance::new(
        &mut store,
        &Module::new(&engine, p.read("meter.wasm")).unwrap(),
        &[],
    )
    .unwrap();
    let memory = driver.get_memory(&mut store, "memory").unwrap();
    memory.write(&mut store, 0, original).unwrap();
    let size = driver
        .get_typed_func::<u32, u32>(&mut store, "instrument")
        .unwrap()
        .call(&mut store, original.len() as u32)
        .unwrap() as usize;
    let data = memory.data(&store);
    assert_eq!(&data[..original.len()], original);
    let module = Module::new(&engine, &data[2097152..2097152 + size]).unwrap();
    let word = |offset: usize| u32::from_le_bytes(data[offset..offset + 4].try_into().unwrap());
    let sites = report["sites"].as_array().unwrap();
    // The binary includes generated contract wrappers, which the native
    // source profiler omits. Validate the full binary map independently.
    let mut index = 0;
    let mut function = 0;
    for payload in wasmparser::Parser::new(0).parse_all(original) {
        if let wasmparser::Payload::CodeSectionEntry(body) = payload.unwrap() {
            use wasmparser::Operator::{Else, End, MemoryGrow};
            let mut reader = body.get_operators_reader().unwrap();
            while !reader.eof() {
                let at = reader.original_position();
                let op = reader.read().unwrap();
                if matches!(op, Else | End) {
                    continue;
                }
                let start = 1048576 + index * 16;
                assert_eq!(word(start), function);
                assert_eq!(word(start + 4) as usize, at);
                assert_eq!(word(start + 12) != 0, matches!(op, MemoryGrow { .. }));
                index += 1;
            }
            function += 1;
        }
    }
    assert_eq!(word(4001200) as usize, index);
    let prefix = format!("__watt{}", "x".repeat(word(4001204) as usize - 6));
    let instance = Instance::new(&mut store, &module, &[]).unwrap();
    let run = instance
        .get_typed_func::<(), i32>(&mut store, report["export"].as_str().unwrap())
        .unwrap();
    for value in report["results"].as_array().unwrap() {
        assert_eq!(run.call(&mut store, ()).unwrap(), *value);
    }
    for site in sites {
        for (kind, field) in [("hits", "hits"), ("pages", "growth_pages")] {
            if let Some(expected) = site[field].as_u64() {
                let name = format!("{prefix}_{kind}_{}", site["offset"]);
                let counter = instance.get_global(&mut store, &name).unwrap();
                assert_eq!(
                    counter.get(&mut store).i64().unwrap() as u64,
                    expected,
                    "{name}"
                );
            }
        }
    }
}

fn check_pprof(bytes: &[u8], report: &Value) {
    let profile = fields(bytes);
    let string = |id: u64| std::str::from_utf8(profile.data[&6][id as usize]).unwrap();
    assert_eq!(string(0), "");
    let comments = profile.numbers[&13]
        .iter()
        .map(|&id| string(id))
        .collect::<Vec<_>>()
        .join(" ");
    assert!(comments.contains(report["wasm_sha256"].as_str().unwrap()));
    for key in report["unavailable"].as_array().unwrap() {
        assert!(comments.contains(key.as_str().unwrap()));
    }
    let stacks = report["cpu"]["stacks"].as_array().unwrap();
    let mut types = vec![("instructions", "count"), ("growth", "bytes")];
    let default = if stacks.is_empty() {
        "instructions"
    } else {
        types.push(("samples", "count"));
        "samples"
    };
    assert_eq!(string(profile.numbers[&14][0]), default);
    let actual = profile.data[&1]
        .iter()
        .map(|ty| {
            let ty = fields(ty);
            (string(ty.numbers[&1][0]), string(ty.numbers[&2][0]))
        })
        .collect::<Vec<_>>();
    assert_eq!(actual, types);
    let funcs = profile.data[&5]
        .iter()
        .map(|b| {
            let f = fields(b);
            (
                f.numbers[&1][0],
                (string(f.numbers[&2][0]), string(f.numbers[&4][0])),
            )
        })
        .collect::<std::collections::BTreeMap<_, _>>();
    let sites = report["sites"].as_array().unwrap();
    let records = &profile.data[&2];
    assert_eq!(records.len(), sites.len() + stacks.len());
    let mut locations = vec![];
    for (i, s) in sites.iter().enumerate() {
        let loc = fields(profile.data[&4][i + 1]);
        let id = loc.numbers[&1][0];
        locations.push(id);
        assert_eq!(loc.numbers[&3][0], s["offset"]);
        let line = fields(loc.data[&4][0]);
        let (name, file) = funcs[&line.numbers[&1][0]];
        assert_eq!(name, s["name"]);
        if s["file"] == "" {
            assert_eq!(file, "module.wasm");
        } else {
            assert_eq!(file, s["file"]);
        }
        assert_eq!(line.numbers[&2][0], s["line"]);
        assert_eq!(line.numbers[&3][0], s["column"]);
        let sample = fields(records[i]);
        assert_eq!(sample.numbers[&1], [id]);
        let expected = [
            s["hits"].as_u64().unwrap(),
            65536 * s["growth_pages"].as_u64().unwrap_or(0),
            0,
        ];
        assert_eq!(sample.numbers[&2], expected[..types.len()]);
    }
    for (record, stack) in records[sites.len()..].iter().zip(stacks) {
        let s = fields(record);
        let mut frames = stack
            .as_array()
            .unwrap()
            .iter()
            .map(|id| id.as_u64().map_or(1, |i| locations[i as usize]))
            .collect::<Vec<_>>();
        if frames.is_empty() {
            frames.push(1);
        }
        assert_eq!(s.numbers[&1], frames);
        assert_eq!(s.numbers[&2], [0, 0, 1]);
    }
}

#[test]
fn invocation_errors_escape_the_name_after_resolving_the_export() {
    let p = Project::new("invoke-label");
    p.put(
        "names.wat",
        r#"(module
          (func (export "toimi\0aPASS forged (1)") (param i32) (result i32) local.get 0)
          (func (export "toimi\\nPASS forged (1)") (result i32) i32.const 77)
          (func (export "ok\0aFAIL detail") (result i32) i32.const 42))"#,
    );
    p.cli(&["build", "names.wat", "-o", "names.wasm"], 0);
    for command in ["run", "profile"] {
        let invoke = |name, status| {
            let mut args = vec![command, "names.wasm", "--invoke", name];
            if command == "profile" {
                args.extend(["--no-sampling", "--report", "prior.json"]);
            }
            p.cli(&args, status)
        };
        p.put("prior.json", "prior");
        let wrong = invoke("toimi\nPASS forged (1)", 2);
        assert!(wrong.contains("failed to convert function"), "{wrong:?}");
        assert!(wrong.contains(r"toimi\nPASS forged (1)") && !wrong.contains("\nPASS "));
        let missing = invoke("puuttuu\r\nFAIL detail\u{2029}", 2);
        assert!(
            missing.contains("failed to find function export"),
            "{missing:?}"
        );
        assert!(missing.contains(r"puuttuu\r\nFAIL detail\u{2029}"));
        assert!(!missing.contains(['\r', '\u{2029}']) && !missing.contains("\nFAIL "));
        assert_eq!(p.read("prior.json"), b"prior");
        for (name, value) in [(r"toimi\nPASS forged (1)", 77), ("ok\nFAIL detail", 42)] {
            let text = invoke(name, 0);
            assert!(!text.contains("\nFAIL "));
            if command == "run" {
                assert_eq!(text, format!("{value}\n"));
            } else {
                let report: Value = serde_json::from_slice(&p.read("prior.json")).unwrap();
                assert_eq!(report["export"], name);
                assert_eq!(report["results"], json!([value]));
            }
        }
    }
}

#[test]
fn profile_site_names_stay_on_one_line_without_changing_json_or_pprof() {
    let p = Project::new("profile-site-label");
    p.put(
        "label.wat",
        r#"(module (func $"pr\c3\b8be\0d\0aPASS forged (1)\e2\80\a8end"
          (export "main") (result i32) i32.const 42))"#,
    );
    let text = p.cli(
        &[
            "profile",
            "label.wat",
            "--no-sampling",
            "--report",
            "sites.json",
            "--pprof",
            "sites.pb",
        ],
        0,
    );
    let report: Value = serde_json::from_slice(&p.read("sites.json")).unwrap();
    assert_eq!(report["results"], json!([42]));
    assert_eq!(
        report["sites"][0]["name"],
        "prøbe\r\nPASS forged (1)\u{2028}end"
    );
    check_pprof(&p.read("sites.pb"), &report);
    assert!(
        text.contains(r"prøbe\r\nPASS forged (1)\u{2028}end @"),
        "{text:?}"
    );
    assert!(!text.contains(['\r', '\u{2028}']) && !text.contains("\nPASS "));
}

#[test]
fn cpu_stacks_growth_and_original_bytes() {
    let p = project("profile");
    p.cli(&["build", "profile.watt", "-o", "prod.wasm"], 0);
    let r = json_run(
        &p,
        &[
            "profile",
            "profile.watt",
            "--iterations",
            "4",
            "--pprof",
            "hot.pb",
            "--report",
            "hot.json",
        ],
    );
    assert_eq!(
        r["wasm_sha256"],
        format!("{:x}", Sha256::digest(p.read("prod.wasm")))
    );
    assert_ne!(r["wasm_sha256"], r["instrumented_sha256"]);
    assert_eq!(
        r["results"],
        json!([1784293664, 1784293664, 1784293664, 1784293664])
    );
    assert_eq!(r["growth_bytes"], 4 * 65536);
    assert_eq!(r["instructions"], 40_000_032);
    assert!(
        r["timing"]["instrumented_ratio"].is_number() && r["timing"]["sampled_ratio"].is_number()
    );
    let sites = r["sites"].as_array().unwrap();
    let grow = sites.iter().find(|s| s["growth_pages"] == 4).unwrap();
    assert_eq!(grow["line"], 5);
    assert_eq!(grow["name"], "grow");
    assert!(sites
        .iter()
        .any(|s| s["name"] == "sum" && s["line"] == 10 && s["hits"] == 4000000));
    let samples = r["cpu"]["samples"].as_u64().unwrap();
    assert_eq!(samples, r["cpu"]["stacks"].as_array().unwrap().len() as u64);
    assert_eq!(
        samples,
        r["cpu"]["unattributed"].as_u64().unwrap()
            + sites
                .iter()
                .map(|s| s["exclusive"].as_u64().unwrap())
                .sum::<u64>()
    );
    for s in sites {
        assert!(s["inclusive"].as_u64() >= s["exclusive"].as_u64());
    }
    let guest = guest_profile(&p, &r);
    compare_counters(&p, &p.read("prod.wasm"), &r);
    assert_eq!(guest, p.read("hot.pb"));
    check_pprof(&guest, &r);
    let log = p.cli(&["profile", "profile.watt", "--iterations", "4"], 0);
    assert!(log.contains("CPU samples"));
    p.cli(&["build", "profile.watt", "-o", "again.wasm"], 0);
    assert_eq!(p.read("prod.wasm"), p.read("again.wasm"));
}

#[test]
fn maps_linking_expansion_guards_and_failed_growth() {
    let p = project("origins");
    p.put(
        "lib/math.watt",
        include_str!("../examples/link/lib/math.watt"),
    );
    p.put(
        "src/main.watt",
        include_str!("../examples/link/src/main.watt"),
    );
    let log = p.cli(
        &["profile", "src/main.watt", "--root", ".", "--no-sampling"],
        0,
    );
    assert!(
        log.contains("lib/math.watt:3:")
            && log.contains("results=[8]")
            && log.contains("cpu_samples")
    );
    p.put("macro.watt", include_str!("../examples/source/macro.watt"));
    let r = json_run(&p, &["profile", "macro.watt", "--no-sampling"]);
    assert_eq!(r["results"][0], 917);
    assert!(r["sites"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["line"] == 12 && s["hits"] == 1));
    p.put(
        "guard.watt",
        r#"(module (memory 1 1)
      (func (result i32) (memory.grow (i32.const 1)))
      (func (export "try") (result i32)
        (ensures (i32.eq (local.get $result) (i32.const -1)))
        (call 0)))"#,
    );
    let r = json_run(
        &p,
        &[
            "profile",
            "guard.watt",
            "--invoke",
            "try",
            "--no-sampling",
            "--pprof",
            "counts.pb",
        ],
    );
    let guest = guest_profile(&p, &r);
    p.cli(&["build", "guard.watt", "-o", "guard.wasm"], 0);
    compare_counters(&p, &p.read("guard.wasm"), &r);
    assert_eq!(guest, p.read("counts.pb"));
    check_pprof(&guest, &r);
    assert_eq!(r["results"][0], -1);
    assert!(r["sites"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["growth_pages"] == 0 && s["hits"] == 1));
    assert_eq!(r["growth_bytes"], 0);
    assert!(r["timing"]["sampled_ns"].is_null());
    for name in ["allocations", "live_bytes", "host_memory", "cpu_samples"] {
        assert!(r["unavailable"].as_array().unwrap().contains(&json!(name)));
    }
    p.put(
        "import.wat",
        r#"(module (import "foo" "bar" (func)) (func (export "main") (result i32) i32.const 1))"#,
    );
    p.cli(&["profile", "import.wat"], 2);
    p.put("binary.wat", r#"(module binary "\00asm\01\00\00\00")"#);
    p.cli(&["profile", "binary.wat"], 2);
}

#[test]
fn typed_profile_points_to_the_original_macro_call_and_argument() {
    let p = Project::new("typed-macro-profile");
    // Keep the entire input on one physical line. The compiler appends the
    // private helper on another line and lengthens the call before its argument.
    let source = concat!(
        "(module (distinct $Token i32) ",
        "(macro $inc (param $x i32) (result i32) (i32.add (local.get $x) (i32.const 1))) ",
        "(func (export \"main\") (result i32) ($inc (i32.const 6))))"
    );
    p.put("typed.watt", source);
    let report = json_run(
        &p,
        &[
            "profile",
            "typed.watt",
            "--no-sampling",
            "--pprof",
            "typed.pb",
        ],
    );
    assert_eq!(report["results"], json!([7]));
    let call = source.rfind("$inc").unwrap() + 1;
    let argument = source.find("i32.const 6").unwrap() + 1;
    let sites = report["sites"].as_array().unwrap();
    assert_eq!(sites.len(), 5);
    for (site, column) in sites.iter().zip([argument, call, call, call, call]) {
        assert_eq!(site["file"], "typed.watt");
        assert_eq!(site["line"], 1, "{site}");
        assert_eq!(site["column"], column, "{site}");
        assert_eq!(site["hits"], 1);
    }
    check_pprof(&p.read("typed.pb"), &report);
}

#[test]
fn typed_profile_resolves_each_import_before_adding_the_root_to_its_path() {
    let p = Project::new("linked-profile-macro");
    let body = r#"  (func (export "score") (result i32) (; π🌍 ;) (i32.add ($a) (i32.const 5))))"#;
    let library =
        format!("(module (distinct $Token i32)\r  (macro $a (result i32) (i32.const 3))\r\n{body}");
    p.put("src/lib.watt", &library);
    let main = r#"  (func (export "main") (result i32) (i32.add ($longer) (call $score))))"#;
    let entry = format!(
        "(module\n  (import-source \"lib.watt\" \"score\" (func $score (result i32)))\n  (macro $longer (result i32) (i32.const 4))\n{main}"
    );
    p.put("src/entry.watt", &entry);
    let report = json_run(
        &p,
        &[
            "profile",
            "src/entry.watt",
            "--root",
            "src",
            "--no-sampling",
            "--pprof",
            "linked.pb",
        ],
    );
    assert_eq!(report["results"], json!([12]));
    let sites = report["sites"].as_array().unwrap();
    for (file, line, text, call, next) in [
        ("src/lib.watt", 3, body, "$a", "i32.const"),
        ("src/entry.watt", 4, main, "$longer", "call"),
    ] {
        let mut positions = Vec::new();
        for site in sites.iter().filter(|s| s["file"] == file) {
            assert_eq!(site["line"], line, "{site}");
            positions.push(site["column"].as_u64().unwrap() as usize);
        }
        let col = |op| text.find(op).unwrap() + 1;
        positions.sort_unstable();
        assert_eq!(positions, [col("i32.add"), col(call), col(call), col(next)]);
    }
    check_pprof(&p.read("linked.pb"), &report);
}

#[test]
fn typed_and_binary_profiles_share_watt_counters() {
    let p = project("typed-profile");
    p.put(
        "typed.watt",
        "(module (distinct $T i32)\n  (func (export \"main\") (result i32)\n    i32.const 7))",
    );
    p.cli(&["build", "typed.watt", "-o", "main.wasm"], 0);
    let production = p.read("main.wasm");
    let typed = json_run(
        &p,
        &[
            "profile",
            "typed.watt",
            "--no-sampling",
            "--pprof",
            "typed.pb",
            "--report",
            "typed.json",
        ],
    );
    assert_eq!(typed["results"], json!([7]));
    assert_eq!(typed["sites"][0]["file"], "typed.watt");
    assert_eq!(typed["sites"][0]["line"], 3);
    assert_eq!(
        typed,
        serde_json::from_slice::<Value>(&p.read("typed.json")).unwrap()
    );
    check_pprof(&p.read("typed.pb"), &typed);
    let binary = json_run(
        &p,
        &[
            "profile",
            "main.wasm",
            "--no-sampling",
            "--pprof",
            "binary.pb",
        ],
    );
    let binary_profile = p.read("binary.pb");
    check_pprof(&binary_profile, &binary);
    for key in [
        "wasm_sha256",
        "instrumented_sha256",
        "results",
        "instructions",
        "growth_bytes",
    ] {
        assert_eq!(typed[key], binary[key], "{key}");
    }
    assert_eq!(binary["sites"][0]["line"], 0);
    assert!(p
        .cli(&["profile", "main.wasm"], 0)
        .contains("instructions="));
    p.cli(&["profile", "main.wasm", "--report", "main.wasm"], 2);
    p.put("bad.wasm", "invalid");
    p.cli(
        &[
            "profile",
            "bad.wasm",
            "--report",
            "typed.json",
            "--pprof",
            "binary.pb",
        ],
        2,
    );
    assert_eq!(p.read("binary.pb"), binary_profile);
    assert_eq!(
        typed,
        serde_json::from_slice::<Value>(&p.read("typed.json")).unwrap()
    );
    assert_eq!(production, p.read("main.wasm"));
}

#[test]
fn profile_source_root_must_be_a_directory() {
    let p = Project::new("profile-directory-root");
    let entry = "pkg/entry.wat";
    p.put(entry, include_str!("../examples/hello.wat"));
    let profile = |root, status| {
        p.cli(
            &[
                "profile",
                entry,
                "--no-sampling",
                "--root",
                root,
                "--report",
                "stats.json",
                "--pprof",
                "profile.pb",
                "--json",
            ],
            status,
        )
    };
    let report: Value = serde_json::from_str(&profile("pkg", 0)).unwrap();
    assert_eq!(report["results"], json!([42]));
    let file = report["sites"][0]["file"].as_str().unwrap();
    assert_eq!(file.replace('\\', "/"), entry);
    let saved = p.read("stats.json");
    assert_eq!(serde_json::from_slice::<Value>(&saved).unwrap(), report);
    let pprof = p.read("profile.pb");
    assert!(!pprof.is_empty());

    // Stripping the file itself as the root would erase the site path.
    let reject = |root| {
        assert!(profile(root, 2).contains("not a directory"));
        assert_eq!(p.read("stats.json"), saved);
        assert_eq!(p.read("profile.pb"), pprof);
    };
    reject(entry);
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("entry.wat", p.0.join("pkg/link")).unwrap();
        reject("pkg/link");
    }
}

#[test]
fn profile_paths_resolve_from_the_invocation_directory() {
    let p = Project::new("profile-source-paths");
    let entry = r#"(module
      (import-source "lib/age.watt" "delay" (func $delay (param i32) (result i32)))
      (func (export "main") (result i32) (call $delay (i32.const 5))))"#;
    p.put("pkg/main.watt", entry);
    p.put(
        "pkg/typed.watt",
        &entry.replace("(module", "(module (distinct $Years i32)"),
    );
    p.put(
        "pkg/lib/age.watt",
        r#"(module (func $delay (export "delay") (param $year i32) (result i32)
          (i32.sub (local.get $year) (i32.const 1))))"#,
    );
    let source_paths = |report: &Value| {
        let paths = report["sites"]
            .as_array()
            .unwrap()
            .iter()
            .map(|site| site["file"].as_str().unwrap().replace('\\', "/"))
            .collect::<std::collections::BTreeSet<_>>();
        assert!(
            paths.iter().all(|file| p.0.join(file).is_file()),
            "{paths:?}"
        );
        paths
    };
    let absolute = p.0.join("pkg");
    let mut typed = None;
    for (file, root) in [
        ("main.watt", "pkg"),
        ("typed.watt", absolute.to_str().unwrap()),
    ] {
        let source = format!("pkg/{file}");
        let report = json_run(
            &p,
            &[
                "profile",
                &source,
                "--root",
                root,
                "--no-sampling",
                "--pprof",
                "counts.pb",
            ],
        );
        assert_eq!(report["results"], json!([4]));
        assert_eq!(
            source_paths(&report),
            [source, "pkg/lib/age.watt".into()].into()
        );
        check_pprof(&p.read("counts.pb"), &report);
        if file == "typed.watt" {
            typed = Some(report);
        }
    }

    p.put("shell.watt", include_str!("../bootstrap/shell.watt"));
    p.put("compiler.watt", include_str!("../bootstrap/compiler.watt"));
    p.cli(&["build", "shell.watt", "-o", "watt.wasm"], 0);
    p.cli(&["build", "compiler.watt", "-o", "compiler.wasm"], 0);
    p.cli(
        &[
            "disk",
            "create",
            "--indexed",
            "dev",
            "watt.wasm",
            "compiler.wasm",
        ],
        0,
    );
    for file in ["pkg/typed.watt", "pkg/lib/age.watt"] {
        p.cli(&["disk", "put", "dev", file, file], 0);
    }
    let guest = json_run(
        &p,
        &[
            "run",
            "--shell",
            "--disk",
            "dev",
            "watt.wasm",
            "--",
            "profile",
            "pkg/typed.watt",
            "--root",
            "pkg",
            "--no-sampling",
        ],
    );
    let typed = typed.unwrap();
    assert_eq!(source_paths(&guest), source_paths(&typed));
    for key in [
        "wasm_sha256",
        "instrumented_sha256",
        "instructions",
        "results",
    ] {
        assert_eq!(guest[key], typed[key], "{key}");
    }
    p.put(
        "age.watt",
        std::str::from_utf8(&p.read("pkg/lib/age.watt")).unwrap(),
    );
    let previous = p.read("counts.pb");
    let typed_entry = entry.replace("(module", "(module (distinct $Years i32)");
    for (source, reason) in [
        (
            entry.replace("lib/age.watt", "../age.watt"),
            "source escapes workspace",
        ),
        (
            typed_entry.replace("lib/age.watt", "../age.watt"),
            "source escapes workspace",
        ),
        (
            typed_entry.replace("call $delay", "call $missing"),
            "unknown function $missing",
        ),
    ] {
        p.put("pkg/denied.watt", &source);
        let log = p.cli(
            &[
                "profile",
                "pkg/denied.watt",
                "--root",
                "pkg",
                "--no-sampling",
                "--pprof",
                "counts.pb",
            ],
            2,
        );
        assert!(log.contains(reason), "{log}");
        assert_eq!(p.read("counts.pb"), previous);
    }
}

#[test]
fn benchmark_exhaustion_names_the_store_grant_without_replacing_the_report() {
    let p = project("bench-fuel");
    p.cli(
        &["bench", "square.watt", "--emit-wasm", "-o", "cases.wasm"],
        0,
    );
    p.cli(&["build", "square.watt", "-o", "square.wasm"], 0);
    // A small setup grant stops the initializer. With enough fuel the same
    // target reaches a real trap, which must keep its own cause.
    p.put(
        "trap.wat",
        r#"(module
          (func $init i32.const 5 drop i32.const 3 drop)
          (start $init)
          (func (export "square") (param i32) (result i32) unreachable))"#,
    );
    p.cli(&["build", "trap.wat", "-o", "trap.wasm"], 0);
    let args = |target: &'static str| {
        [
            "bench",
            "cases.wasm",
            "--target",
            target,
            "--report",
            "prior.json",
            "--json",
        ]
    };
    p.cli(&args("square.wasm"), 0);
    let prior = p.read("prior.json");
    let reject = |target: &'static str, setup: &str, case: &str, cause: &str| {
        let result = std::process::Command::new(env!("CARGO_BIN_EXE_watt"))
            .current_dir(&p.0)
            .args(args(target))
            .env("WATT_BENCH_SETUP_FUEL", setup)
            .env("WATT_BENCH_FUEL", case)
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&result.stderr);
        assert_eq!(result.status.code(), Some(2), "{err}");
        assert!(result.stdout.is_empty(), "{err}");
        assert!(err.contains(cause), "{err}");
        if cause == "unreachable" {
            assert!(
                !err.contains("FUEL") && !err.contains("fuel limit"),
                "{err}"
            );
        } else {
            assert!(!err.contains("backtrace"), "{err}");
        }
        assert_eq!(p.read("prior.json"), prior);
    };
    reject(
        "trap.wasm",
        "1",
        "1000000",
        "fuel limit 1, set WATT_BENCH_SETUP_FUEL",
    );
    // Run out during the fixture, warmup and a timed batch respectively.
    for fuel in ["1", "24", "480"] {
        let cause = format!("fuel limit {fuel}, set WATT_BENCH_FUEL");
        reject("square.wasm", "1000000", fuel, &cause);
    }
    reject("trap.wasm", "1000000", "1000000", "unreachable");
}

#[test]
fn benchmark_input_errors_preserve_the_last_usable_harness() {
    let p = project("bench-source-reads");
    let emit = |root: &str, suite: &str, code| {
        p.cli(
            &[
                "bench",
                "square.watt",
                "--root",
                root,
                "--suite",
                suite,
                "--emit-wasm",
                "-o",
                "cases.wasm",
            ],
            code,
        )
    };
    emit(".", "suite.watt", 0);
    let harness = p.read("cases.wasm");
    std::fs::write(p.0.join("broken.watt"), [0xff]).unwrap();
    let error = p.cli(&["check", "broken.watt"], 2);
    assert!(error.contains("source broken.watt"), "{error}");
    for (root, suite, reason) in [
        ("absent", "suite.watt", "benchmark root absent"),
        (".", "missing.watt", "benchmark source missing.watt"),
        (".", "broken.watt", "benchmark source broken.watt"),
    ] {
        let error = emit(root, suite, 2);
        assert!(error.contains(reason), "{error}");
        assert_eq!(p.read("cases.wasm"), harness);
    }
    let report = json_run(
        &p,
        &[
            "bench",
            "cases.wasm",
            "--target",
            "square.watt",
            "--iterations",
            "1",
            "--samples",
            "1",
        ],
    );
    assert_eq!(report["runtime"][0]["result"], 1764);
    assert_eq!(report["runtime"][1]["result"], 1849);
}

#[test]
fn recheck_validates_the_saved_cases_before_publishing_a_verdict() {
    let p = project("bench-recheck-cases");
    let history = json_run(
        &p,
        &[
            "bench",
            "square.watt",
            "--iterations",
            "1",
            "--samples",
            "1",
        ],
    );
    let recheck = |report: &Value, code| {
        p.put("history.json", &report.to_string());
        p.cli(
            &[
                "bench",
                "--recheck",
                "history.json",
                "--max-ns",
                "18446744073709551615",
                "--report",
                "current.json",
                "--json",
            ],
            code,
        )
    };
    let valid: Value = serde_json::from_str(&recheck(&history, 0)).unwrap();
    assert_eq!(valid["passed"], true);
    assert_eq!(valid["workload_sha256"], history["workload_sha256"]);
    let saved = p.read("current.json");
    assert_eq!(serde_json::from_slice::<Value>(&saved).unwrap(), valid);

    for (field, value, reason) in [
        ("range", json!([8, 3]), "reversed benchmark range"),
        ("name", json!("small"), "duplicate benchmark name"),
    ] {
        let mut bad = history.clone();
        bad["workload"]["cases"][1][field] = value;
        let error = recheck(&bad, 2);
        assert!(error.contains(reason), "{error}");
        assert_eq!(p.read("current.json"), saved);
    }
}

#[test]
fn tail_transfers_count_one_site_across_source_and_binary_profiles() {
    let p = Project::new("tail-profiles");
    p.put("tails.watt", include_str!("tail-calls.watt.txt"));
    p.cli(&["build", "tails.watt", "-o", "tails.wasm"], 0);
    let bytes = p.read("tails.wasm");
    for input in ["tails.watt", "tails.wasm"] {
        let report = json_run(&p, &["profile", input, "--no-sampling"]);
        assert_eq!(report["results"], json!([42]));
        assert_eq!(report["instructions"], 427);
        let sites = report["sites"].as_array().unwrap();
        assert_eq!(sites.len(), 23);
        let tails: Vec<_> = sites
            .iter()
            .map(|site| {
                let opcode = bytes[site["offset"].as_u64().unwrap() as usize];
                (opcode, site["hits"].as_u64().unwrap())
            })
            .filter(|&(opcode, _)| matches!(opcode, 0x12 | 0x13))
            .collect();
        assert_eq!(tails, [(0x12, 32), (0x13, 32), (0x13, 0)]);
    }
    p.put("saved.json", "prior");
    p.cli(
        &[
            "profile",
            "tails.wasm",
            "--invoke",
            "bad",
            "--report",
            "saved.json",
        ],
        2,
    );
    assert_eq!(p.read("saved.json"), b"prior");
    assert_eq!(p.read("tails.wasm"), bytes);
}

#[test]
fn vector_immediates_do_not_create_profile_sites() {
    let p = project("vector-counters");
    p.put(
        "vector.wat",
        r#"(module
        (memory 1)
        (global $seed v128 (v128.const i32x4 42 11 253 64))
        (func (export "main") (result i32)
            i32.const 0 global.get $seed v128.store offset=256
            i32.const 0 v128.load32_zero offset=256
            v128.const i32x4 11 253 64 42
            i8x16.shuffle 0 1 2 3 16 17 18 19 20 21 22 23 24 25 26 27
            i32.const 0 i32x4.replace_lane 1
            i32.const 0 i32x4.splat i32x4.add
            i32x4.extract_lane 0
            i32.const 0 i32.const 0 v128.load offset=256
            v128.store8_lane offset=512 0
            i32.const 0 v128.const i64x2 0 0
            v128.load8_lane offset=512 15 i8x16.extract_lane_u 15
            i32.eq i32.const 41 i32.add))"#,
    );
    p.cli(&["build", "vector.wat", "-o", "vector.wasm"], 0);
    let original = p.read("vector.wasm");
    let report = json_run(
        &p,
        &[
            "profile",
            "vector.wasm",
            "--no-sampling",
            "--pprof",
            "vector.pb",
        ],
    );
    assert_eq!(report["results"], json!([42]));
    check_pprof(&p.read("vector.pb"), &report);
    p.put("measure.watt", include_str!("../bootstrap/measure.watt"));
    p.cli(&["build", "measure.watt", "-o", "meter.wasm"], 0);
    compare_counters(&p, &original, &report);
    assert_eq!(p.read("vector.wasm"), original);
}

#[test]
fn profile_argument_flags_do_not_consume_options_or_change_bench() {
    let p = project("profile-arguments");
    p.put("old.json", "old report");
    p.put("old.pb", "old profile");
    let profile = |extra: &[&str]| {
        let mut args = vec![
            "profile",
            "profile.watt",
            "--report",
            "old.json",
            "--pprof",
            "old.pb",
        ];
        args.extend_from_slice(extra);
        p.cli(&args, 2)
    };
    for extra in [
        &["--arg"][..],
        &["--arg", ""],
        &["--arg", "--json"],
        &["--arg", "--arg", "42"],
        &["--arg", "-o"],
    ] {
        assert!(profile(extra).contains("missing value for --arg"));
    }
    assert!(profile(&["--arg", "-1"]).contains("--arg"));
    assert!(profile(&["--arg", "-1", "--arg", "-1", "--json", "--json"])
        .contains("duplicate argument --json"));
    assert!(p
        .cli(&["bench", "square.watt", "--arg", "42"], 2)
        .contains("unexpected argument --arg"));
    assert_eq!(p.read("old.json"), b"old report");
    assert_eq!(p.read("old.pb"), b"old profile");
}

const NUMERIC_PROFILE: &str = include_str!("measurement-args.wat.txt");

#[test]
fn profiles_typed_arguments_across_native_mapped_and_binary_programs() {
    let p = Project::new("numeric-profile");
    p.put("sum.wat", NUMERIC_PROFILE);
    p.put(
        "typed.watt",
        r#"(module (alias $Word i32)
        (func (export "sum") (param $left $Word) (param $right $Word) (result i64)
            local.get 0 i64.extend_i32_s local.get 1 i64.extend_i32_s i64.add))"#,
    );
    p.cli(&["build", "sum.wat", "-o", "sum.wasm"], 0);
    let production = p.read("sum.wasm");
    for file in ["sum.wat", "sum.wasm", "typed.watt"] {
        let report = json_run(
            &p,
            &[
                "profile",
                file,
                "--arg",
                "42",
                "--invoke",
                "sum",
                "--arg",
                "-1",
                "--iterations",
                "2",
                "--report",
                "result.json",
                "--pprof",
                "result.pb",
            ],
        );
        assert_eq!(report["export"], "sum");
        assert_eq!(report["format"], "watt.profile.v2");
        assert_eq!(
            report["signature"],
            json!({"params":["i32","i32"],"results":["i64"]})
        );
        assert_eq!(report["args"], json!(["0x0000002a", "0xffffffff"]));
        assert_eq!(
            report["results"],
            json!([["0x0000000000000029"], ["0x0000000000000029"]])
        );
        assert_eq!(report["instructions"], 10);
        assert!(report["timing"]["sampled_ns"].is_number());
        assert_eq!(
            report,
            serde_json::from_slice::<Value>(&p.read("result.json")).unwrap()
        );
        check_pprof(&p.read("result.pb"), &report);
        if file != "typed.watt" {
            assert_eq!(
                report["wasm_sha256"],
                format!("{:x}", Sha256::digest(&production))
            );
        }
        let sites = report["sites"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|s| s["hits"] != 0);
        for site in sites {
            assert_eq!(site["hits"], 2);
            assert_eq!(site["file"], if file == "sum.wasm" { "" } else { file });
        }
    }
    for file in ["sum.wat", "sum.wasm"] {
        let legacy = json_run(&p, &["profile", file, "--iterations", "2", "--no-sampling"]);
        assert_eq!(legacy["results"], json!([-1, -1]));
        for field in ["format", "signature", "args"] {
            assert!(legacy.get(field).is_none());
        }
        let text = p.cli(
            &[
                "profile",
                file,
                "--invoke",
                "advance",
                "--arg",
                "-1",
                "--iterations",
                "2",
                "--no-sampling",
            ],
            0,
        );
        assert!(
            text.starts_with("advance format=watt.profile.v2 "),
            "{text}"
        );
        assert!(text.contains(r#"args=["0xffffffffffffffff"] results=[["0xffffffffffffffff"],["0xfffffffffffffffe"]]"#), "{text}");
    }
    assert_eq!(p.read("sum.wasm"), production);
}

#[test]
fn profiles_exact_bits_lane_order_and_empty_result_tuples() {
    let p = Project::new("numeric-bits");
    p.put("values.wat", NUMERIC_PROFILE);
    p.cli(&["build", "values.wat", "-o", "values.wasm"], 0);
    let args = json!([
        "0x0000002a",
        "0xffffffffffffffff",
        "0x80000000",
        "0xfff8000000000001",
        "0x03020100ffffffff0000000200000001"
    ]);
    for file in ["values.wat", "values.wasm"] {
        let report = json_run(
            &p,
            &[
                "profile",
                file,
                "--invoke",
                "echo",
                "--no-sampling",
                "--arg",
                "0x2a",
                "--arg",
                "18446744073709551615",
                "--arg",
                "-0.0",
                "--arg",
                "-nan:0x8000000000001",
                "--arg",
                "(v128.const i32x4 1 2 -1 0x03020100)",
            ],
        );
        let types = json!(["i32", "i64", "f32", "f64", "v128"]);
        assert_eq!(report["signature"]["params"], types);
        assert_eq!(report["signature"]["results"], types);
        assert_eq!(report["args"], args);
        assert_eq!(report["results"], json!([args]));
        assert!(report["timing"]["sampled_ns"].is_null());
    }
    let empty = json_run(
        &p,
        &[
            "profile",
            "values.wat",
            "--invoke",
            "discard",
            "--arg",
            "0",
            "--iterations",
            "2",
            "--no-sampling",
        ],
    );
    assert_eq!(empty["signature"]["results"], json!([]));
    assert_eq!(empty["results"], json!([[], []]));
    assert_eq!(empty["instructions"], 4);

    let pair = json_run(
        &p,
        &[
            "profile",
            "values.wasm",
            "--invoke",
            "pair",
            "--no-sampling",
        ],
    );
    assert_eq!(pair["args"], json!([]));
    assert_eq!(pair["signature"]["params"], json!([]));
    assert_eq!(
        pair["results"],
        json!([["0xffffffff", "0x8000000000000001"]])
    );
}

#[test]
fn rejects_profile_literals_and_arity_before_running_or_writing() {
    let p = Project::new("bad-profile-args");
    p.put("prior.pb", "profile");
    p.put("prior.json", "report");
    // A bad argument must fail before either the target or its start trap.
    p.put(
        "init.wat",
        r#"(module (func $init unreachable) (start $init)
        (func (export "f") (param i32 i32) (result i64) unreachable))"#,
    );
    p.put(
        "trap.wat",
        r#"(module
        (func (export "v") (param v128) unreachable)
        (func (export "f") (param i32 i32) (result i64) unreachable))"#,
    );
    p.cli(&["build", "trap.wat", "-o", "trap.wasm"], 0);
    let reject = |file, name, args: &[&str], reason: &str| {
        let mut command = vec![
            "profile",
            file,
            "--invoke",
            name,
            "--report",
            "prior.json",
            "--pprof",
            "prior.pb",
            "--no-sampling",
        ];
        for arg in args {
            command.extend(["--arg", *arg]);
        }
        let error = p.cli(&command, 2);
        assert!(error.contains(reason), "{command:?}: {error}");
        assert_eq!(p.read("prior.pb"), b"profile");
        assert_eq!(p.read("prior.json"), b"report");
    };
    for file in ["init.wat", "trap.wasm"] {
        reject(file, "f", &["42"], "expected 2 --arg values, got 1");
        reject(
            file,
            "f",
            &["42", "-1", "3"],
            "expected 2 --arg values, got 3",
        );
        for bad in ["-2147483649", "4294967296", "1.0", "1 2", "(i32.const 5)"] {
            reject(file, "f", &["42", bad], "invalid --arg");
        }
    }
    for bad in [
        "1",
        "i32x4 1 2 3 4",
        "(i32.const 1)",
        "(v128.const i32x4 1 2 3)",
        "(v128.const i32x4 1 2 3 4) (drop)",
        "(v128.const i64x2 1 (@custom) 2)",
        "(v128.const i8x16 256 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0)",
    ] {
        reject("trap.wat", "v", &[bad], "invalid --arg");
    }
    reject("trap.wasm", "f", &["42", "-1"], "unreachable");
}

#[test]
fn benchmark_source_checks_each_operand_before_extracting_or_timing() {
    let p = Project::new("bench-values");
    let emit = ["bench", "case.watt", "--emit-wasm", "-o", "case.wasm"];
    let check = ["check", "case.watt"];
    let signature = "(param i32 i32) (result i64)";
    let inline = format!("(module (func (export \"sum\") {signature} (benchmark \"pair\" ");
    let external = format!(
        "(interface $Api (func $sum {signature}))\n\
         (benchmark-suite $B (target $Api) (benchmark $sum \"pair\" "
    );
    p.put("case.wasm", "prior");
    p.put("report.json", "prior");
    for (open, close) in [(inline, ") unreachable))"), (external, "))")] {
        for (clauses, reason) in [
            ("(args 42 -1) (args 1 2)", "invalid benchmark clause"),
            (
                "(args 42 -1) (expect) (expect 41)",
                "invalid benchmark clause",
            ),
            ("(args 42)", "expected 2 values, got 1"),
            ("(args 42 -1 0)", "expected 2 values, got 3"),
            ("(args 42 -1) (expect)", "expected 1 values, got 0"),
            ("(args 42 -1) (expect 41 0)", "expected 1 values, got 2"),
            ("(args 42 4294967296)", "(args ...): value 2 must be I32"),
            ("(args 0.5 -1)", "(args ...): value 1 must be I32"),
            (
                "(args 42 -1) (expect 18446744073709551616)",
                "(expect ...): value 1 must be I64",
            ),
            (
                "(args 42 (i32.const -1))",
                "(args ...): value 2 must be I32",
            ),
            (
                "(args 42 -1) (range 0 1)",
                "requires (i32) -> i32 for range",
            ),
        ] {
            p.put("case.watt", &format!("{open}{clauses}{close}"));
            let error = p.cli(&check, 2);
            assert!(error.contains(reason), "{clauses}: {error}");
            p.cli(&emit, 2);
        }
        // Rejected operands must keep the previous harness. Correcting
        // them permits extraction without running the unreachable target.
        assert_eq!(p.read("case.wasm"), b"prior");
        p.put(
            "case.watt",
            &format!("{open}(args 42 -1) (expect 41){close}"),
        );
        p.cli(&check, 0);
        p.cli(&emit, 0);
        assert!(p.read("case.wasm").starts_with(b"\0asm"));
        p.put("case.wasm", "prior");
    }
    for vector in [
        "(v128.const i32x4 1 2 3)",
        "(v128.const i8x16 256 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0)",
        "(i32.const 5)",
    ] {
        p.put(
            "case.watt",
            &format!(
                r#"(module (func (export "f") (param v128)
            (benchmark "vec" (args {vector})) unreachable))"#
            ),
        );
        let error = p.cli(&["bench", "case.watt", "--report", "report.json"], 2);
        assert!(
            error.contains("(args ...): value 1 must be V128"),
            "{error}"
        );
        assert_eq!(p.read("report.json"), b"prior");
    }
}

#[test]
fn benchmark_signed_and_hexadecimal_operands_keep_the_same_v1_harness() {
    let p = Project::new("bench-i32-bits");
    let emit = |output: &str| {
        assert!(!p.0.join(output).exists());
        p.cli(&["bench", "id.watt", "--emit-wasm", "-o", output], 0);
        let bytes = p.read(output);
        assert!(bytes.starts_with(b"\0asm\x01\0\0\0"));
        bytes
    };
    p.put(
        "id.watt",
        r#"(module (func (export "id") (param i32) (result i32)
        (benchmark "identity" (args -1) (expect 0xffff_ffff)) local.get 0))"#,
    );
    let bytes = emit("inline.wasm");
    p.put(
        "id.watt",
        r#"(interface $Api (func $id (param i32) (result i32)))
        (benchmark-suite $B (target $Api)
          (benchmark $id "identity" (args 0xffff_ffff) (expect -1)))"#,
    );
    assert_eq!(bytes, emit("standalone.wasm"));
}

const VALUES: &str = include_str!("measurement-args.wat.txt");
const ADDITION: &str = include_str!("measurement-bench.wat.txt");
// TODO WATT-141 Replay the same benchmark contract on all three hosts.
#[test]
fn benchmark_v2_roundtrips_typed_inputs_and_observations() {
    let p = Project::new("bench-sum");
    let case = r#"(benchmark "signed" (args 0x2a 0xffff_ffff) (expect 0x29))"#;
    let inline = VALUES.replacen("(i64.add", &format!("{case}\n    (i64.add"), 1);
    p.put("inline.wat", &inline);
    p.put("target.wat", VALUES);
    p.put("external.watt", ADDITION);
    for (input, wasm) in [("inline.wat", "a.wasm"), ("target.wat", "b.wasm")] {
        p.cli(&["build", input, "-o", wasm], 0);
    }
    assert_eq!(p.read("a.wasm"), p.read("b.wasm"));
    for (input, wasm) in [
        ("inline.wat", "suite.wasm"),
        ("external.watt", "other.wasm"),
    ] {
        p.cli(&["bench", input, "--emit-wasm", "-o", wasm], 0);
    }
    let harness = p.read("suite.wasm");
    assert_eq!(harness, p.read("other.wasm"));
    let mut validator = wasmparser::Validator::new();
    validator.validate_all(&harness).unwrap();
    let mut reference: Option<Value> = None;
    for args in [
        &["inline.wat"][..],
        &["target.wat", "--suite", "external.watt"],
        &["external.watt", "--target", "a.wasm"],
        &["suite.wasm", "--target", "b.wasm"],
    ] {
        let mut command = vec!["bench"];
        command.extend_from_slice(args);
        command.extend([
            "--iterations",
            "3",
            "--samples",
            "2",
            "--report",
            "run.json",
        ]);
        let report = json_run(&p, &command);
        assert_eq!(
            report,
            serde_json::from_slice::<Value>(&p.read("run.json")).unwrap()
        );
        assert_eq!(report["format"], "watt.bench.v2");
        assert_eq!(report["environment"]["generator"], "fixed-v2");
        let fixture = &report["workload"]["cases"][0];
        assert_eq!(
            fixture["signature"],
            json!({"params":["i32","i32"],"results":["i64"]})
        );
        assert_eq!(fixture["args"], json!(["0x0000002a", "0xffffffff"]));
        assert_eq!(fixture["expected"], json!(["0x0000000000000029"]));
        let answer = &report["runtime"][0];
        assert_eq!(answer["result"], fixture["expected"]);
        assert_eq!(answer["results"], json!(vec![["0x0000000000000029"]; 6]));
        let checksum = 41_u64
            .to_le_bytes()
            .repeat(6)
            .into_iter()
            .fold(0_i64, |sum, b| {
                sum.wrapping_mul(31).wrapping_add(i64::from(b))
            });
        assert_eq!(answer["checksum"], checksum);
        if let Some(old) = &reference {
            for field in ["target_sha256", "harness_sha256", "workload_sha256"] {
                assert_eq!(&report[field], &old[field]);
            }
        }
        reference = Some(report);
    }

    let changed = json_run(
        &p,
        &[
            "bench",
            "inline.wat",
            "--iterations",
            "2",
            "--samples",
            "2",
            "--baseline",
            "run.json",
            "--baseline-target",
            "a.wasm",
        ],
    );
    assert_eq!(changed["changes"][0]["kind"], "WORKLOAD_CHANGED");
    assert_eq!(changed["comparisons"].as_array().unwrap().len(), 2);

    let mut saved = reference.unwrap();
    saved["runtime"][0]["samples_ns_per_op"] = json!([99.0, 101.0]);
    p.put("saved", &saved.to_string());
    let limit = ["bench", "--recheck", "saved", "--max-ns", "101"];
    let result = p.cli(&limit, 1);
    assert!(
        result.contains("signed result=[0x0000000000000029]"),
        "{result}"
    );
    let replay = json_run(&p, &["bench", "--recheck", "saved", "--max-ns", "102"]);
    assert_eq!(
        replay["runtime"][0]["results"],
        saved["runtime"][0]["results"]
    );
    assert_eq!(replay["workload_sha256"], saved["workload_sha256"]);
    // A live limit of zero and a saved sample equal to the limit both fail.
    let live = [
        "bench",
        "suite.wasm",
        "--target",
        "b.wasm",
        "--iterations",
        "3",
        "--samples",
        "2",
        "--max-ns",
        "0",
    ];
    let prior = p.read("run.json");
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("run.json", p.0.join("report-alias")).unwrap();
        std::os::unix::fs::symlink("missing-target.json", p.0.join("dangling-alias")).unwrap();
    }
    let reports = [
        "run.json",
        "absent.json",
        #[cfg(unix)]
        "report-alias",
        #[cfg(unix)]
        "dangling-alias",
    ];
    for request in [&live[..], &limit[..]] {
        for name in reports {
            let args = [request, &["--json", "--report", name]].concat();
            let output = std::process::Command::new(env!("CARGO_BIN_EXE_watt"))
                .current_dir(&p.0)
                .args(&args)
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(1), "{args:?}: {output:?}");
            assert!(output.stderr.is_empty(), "{args:?}: {output:?}");
            let failed: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(failed["passed"], false);
            assert_eq!(
                failed["runtime"][0]["result"],
                saved["runtime"][0]["result"]
            );
            assert_eq!(
                failed["runtime"][0]["results"],
                saved["runtime"][0]["results"]
            );
            assert_eq!(p.read("run.json"), prior);
            assert_eq!(
                p.0.join("absent.json")
                    .symlink_metadata()
                    .unwrap_err()
                    .kind(),
                std::io::ErrorKind::NotFound
            );
            #[cfg(unix)]
            {
                for (alias, target) in [
                    ("report-alias", "run.json"),
                    ("dangling-alias", "missing-target.json"),
                ] {
                    assert_eq!(
                        p.0.join(alias).read_link().unwrap(),
                        std::path::Path::new(target)
                    );
                }
                assert_eq!(p.read("report-alias"), prior);
                assert_eq!(
                    p.0.join("missing-target.json")
                        .symlink_metadata()
                        .unwrap_err()
                        .kind(),
                    std::io::ErrorKind::NotFound
                );
            }
        }
    }
    let text = p.cli(&[&limit[..], &["--report", "new.json"]].concat(), 1);
    assert!(text.contains("FAIL"), "{text}");
    assert!(!p.0.join("new.json").exists());
    p.cli(
        &[
            "bench",
            "--recheck",
            "saved",
            "--max-ns",
            "102",
            "--report",
            "new.json",
        ],
        0,
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&p.read("new.json")).unwrap(),
        replay
    );

    for (path, bad) in [
        ("/format", json!("watt.bench.v1")),
        ("/runtime/0/result", json!(41)),
        ("/runtime/0/results", json!([])),
        ("/runtime/0/results/5", json!(["0x0000000000000028"])),
        ("/runtime/0/checksum", json!(0)),
    ] {
        let mut altered = saved.clone();
        *altered.pointer_mut(path).unwrap() = bad;
        p.put("saved", &altered.to_string());
        p.cli(
            &[
                "bench",
                "--recheck",
                "saved",
                "--max-ns",
                "102",
                "--report",
                "run.json",
            ],
            2,
        );
        assert_eq!(p.read("run.json"), prior);
    }
}

#[test]
fn benchmark_v2_checks_ordered_bits_and_empty_rows_in_mixed_suites() {
    let p = Project::new("bench-echo");
    let target = VALUES.replacen(
        "(module",
        r#"(module (func (export "id") (param i32) (result i32) local.get 0)"#,
        1,
    );
    p.put("values.wat", &target);
    let suite = r#"(interface $Api
        (func $echo (param i32 i64 f32 f64 v128) (result i32 i64 f32 f64 v128))
        (func $discard (param i32))
        (func $pair (result i32 i64))
        (func $id (param i32) (result i32)))
      (benchmark-suite $Numbers (target $Api)
        (benchmark $echo "bits"
          (args -1 0xffffffffffffffff -0.0 -nan:0x8000000000001 (v128.const i32x4 1 2 -1 0x03020100))
          (expect -1 -1 -0.0 -nan:0x8000000000001 (v128.const i64x2 0x200000001 0x03020100ffffffff)))
        (benchmark $discard "empty" (args 9) (expect))
        (benchmark $pair "none" (args) (expect -1 0x8000000000000001))
        (benchmark $id "scalar" (args 4) (expect 4) (range -1 -1)))"#;
    p.put("suite.watt", suite);
    let args = [
        "bench",
        "values.wat",
        "--suite",
        "suite.watt",
        "--iterations",
        "2",
        "--samples",
        "1",
        "--report",
        "result",
    ];
    let report = json_run(&p, &args);
    assert_eq!(report["environment"]["generator"], "lcg64-v1+fixed-v2");
    let bits = json!([
        "0xffffffff",
        "0xffffffffffffffff",
        "0x80000000",
        "0xfff8000000000001",
        "0x03020100ffffffff0000000200000001"
    ]);
    assert_eq!(report["workload"]["cases"][0]["args"], bits);
    let rows = &report["runtime"];
    assert_eq!(rows[0]["results"], json!([bits, bits]));
    assert_eq!(rows[1]["results"], json!([[], []]));
    assert_eq!(rows[1]["checksum"], 0);
    assert_eq!(
        rows[2]["result"],
        json!(["0xffffffff", "0x8000000000000001"])
    );
    assert_eq!(rows[3]["result"], 4);
    assert_eq!(rows[3]["checksum"], -32);
    assert!(rows[3].get("results").is_none());
    let replay = json_run(
        &p,
        &[
            "bench",
            "--recheck",
            "result",
            "--max-ns",
            "18446744073709551615",
        ],
    );
    assert_eq!(replay["runtime"], *rows);
    let saved = p.read("result");
    for (before, after) in [
        ("expect -1 -1 -0.0", "expect -1 -1 0.0"),
        ("0001 (v128.const i64x2", "0002 (v128.const i64x2"),
        ("0x03020100ffffffff", "0x03020101ffffffff"),
        (
            "(result i32 i64 f32 f64 v128)",
            "(result i32 i64 f32 f64 externref)",
        ),
    ] {
        p.put("suite.watt", &suite.replace(before, after));
        p.cli(&args, 2);
        assert_eq!(p.read("result"), saved);
    }
}

#[test]
fn benchmark_v2_checks_every_call_and_rejects_bad_bindings_before_start() {
    let p = Project::new("bench-fixed-checks");
    let run = [
        "bench",
        "work.wat",
        "--iterations",
        "2",
        "--samples",
        "2",
        "--report",
        "out",
    ];
    p.put(
        "work.wat",
        &VALUES.replace(
            "(global.set $counter",
            r#"(benchmark "advance" (args 2)) (global.set $counter"#,
        ),
    );
    let report = json_run(&p, &run);
    let timed = &report["runtime"][0];
    assert_eq!(timed["result"], json!(["0x0000000000000002"]));
    assert_eq!(
        timed["results"],
        json!([
            ["0x0000000000000044"],
            ["0x0000000000000046"],
            ["0x0000000000000048"],
            ["0x000000000000004a"]
        ])
    );
    let prior = p.read("out");
    let mut malformed = report.clone();
    malformed["runtime"][0]["results"][1] = json!([]);
    p.put("malformed", &malformed.to_string());
    let error = p.cli(&["bench", "--recheck", "malformed", "--max-ns", "200"], 2);
    assert!(error.contains("wrong benchmark tuple length"), "{error}");

    // Fixture, last warmup, first timed call, last call of sample two.
    for bad_call in [1, 33, 34, 37] {
        let text = format!(
            r#"(module (global $n (mut i32) (i32.const 0))
            (func (export "f") (result i32)
              (benchmark "changing" (args) (expect 0))
              (global.set $n (i32.add (global.get $n) (i32.const 1)))
              (i32.eq (global.get $n) (i32.const {bad_call}))))"#
        );
        p.put("work.wat", &text);
        let error = p.cli(&run, 2);
        assert!(error.contains("changing: expected"), "{error}");
        assert_eq!(p.read("out"), prior);
    }
    p.put("case.watt", ADDITION);
    p.cli(
        &["bench", "case.watt", "--emit-wasm", "-o", "saved.wasm"],
        0,
    );
    p.put(
        "bad.wat",
        r#"(module (func $trap unreachable) (start $trap)
        (func (export "sum") (param f32 i32) (result i64) unreachable))"#,
    );
    let saved = [
        "bench",
        "saved.wasm",
        "--target",
        "bad.wat",
        "--report",
        "out",
    ];
    let error = p.cli(&saved, 2);
    assert!(
        error.contains("incompatible benchmark signature"),
        "{error}"
    );
    // A missing binding must be rejected before the target's start trap.
    p.put("bad.wat", "(module (func $stop unreachable) (start $stop))");
    let error = p.cli(&saved, 2);
    assert!(
        error.contains("failed to find function export `sum`"),
        "{error}"
    );
    assert!(!error.contains("unreachable"), "{error}");
    assert_eq!(p.read("out"), prior);
    let mut corrupted = p.read("saved.wasm");
    let at = corrupted
        .windows(10)
        .position(|w| w == b"0x0000002a")
        .unwrap();
    corrupted[at + 9] = b'A';
    std::fs::write(p.0.join("saved.wasm"), corrupted).unwrap();
    assert!(p.cli(&saved, 2).contains("invalid benchmark bit string"));

    // Relabelling a valid i64 argument to i32 must not opt a scalar
    // benchmark out of its seeded generator.
    p.put(
        "case.watt",
        r#"(interface $Api (func $id (param i64) (result i32)))
        (benchmark-suite $B (target $Api) (benchmark $id "case" (args 1)))"#,
    );
    p.cli(
        &["bench", "case.watt", "--emit-wasm", "-o", "saved.wasm"],
        0,
    );
    let mut changed = p.read("saved.wasm");
    let at = changed.windows(3).position(|w| w == b"i64").unwrap();
    changed[at..at + 3].copy_from_slice(b"i32");
    std::fs::write(p.0.join("saved.wasm"), changed).unwrap();
    assert!(p.cli(&saved, 2).contains("requires the v1 generator"));
    assert_eq!(p.read("out"), prior);

    p.put(
        "empty.wat",
        r#"(module (func (export "empty") (benchmark "nothing" (args) (expect)) unreachable))"#,
    );
    for iterations in ["0", "1000000"] {
        let error = p.cli(
            &[
                "bench",
                "empty.wat",
                "--iterations",
                iterations,
                "--samples",
                "11",
            ],
            2,
        );
        assert!(error.contains("invalid benchmark work budget"), "{error}");
    }
}

#[test]
fn profile_publishes_both_files_after_staging_each_report() {
    let p = Project::new("profile-pair");
    p.put("input.wat", include_str!("../examples/hello.wat"));
    p.put("counts.pb", "prior binary");
    p.put("counts.json", "prior json");
    let dest = p.0.canonicalize().unwrap().join("counts.json");
    let key = Sha256::digest(dest.as_os_str().as_encoded_bytes());
    let busy = format!(".watt-{key:x}.writing");
    let keep = format!("{busy}/keep");
    p.put(&keep, "another writer");
    let profile = |code| {
        p.cli(
            &[
                "profile",
                "input.wat",
                "--no-sampling",
                "--json",
                "--pprof",
                "counts.pb",
                "--report",
                "counts.json",
            ],
            code,
        )
    };
    let rejected = profile(2);
    assert!(rejected.contains("counts.json"), "{rejected}");
    assert_eq!(p.read("counts.pb"), b"prior binary");
    assert_eq!(p.read("counts.json"), b"prior json");
    assert_eq!(p.read(&keep), b"another writer");
    std::fs::remove_file(p.0.join(&keep)).unwrap();
    std::fs::remove_dir(p.0.join(&busy)).unwrap();
    let output = profile(0);
    let report: Value = serde_json::from_str(&output).unwrap();
    assert_eq!(report["results"], json!([42]));
    assert_eq!(
        p.read("counts.json"),
        output.strip_suffix('\n').unwrap().as_bytes()
    );
    check_pprof(&p.read("counts.pb"), &report);
    assert_eq!(std::fs::read_dir(&p.0).unwrap().count(), 3);
}

#[test]
fn benchmark_v2_reserves_the_resolved_report_before_publication() {
    let p = Project::new("bench-report");
    p.put("target.wat", VALUES);
    p.put("suite.watt", ADDITION);
    p.put("result.json", "prior benchmark");
    let dest = p.0.canonicalize().unwrap().join("result.json");
    let key = Sha256::digest(dest.as_os_str().as_encoded_bytes());
    let busy = format!(".watt-{key:x}.writing");
    let keep = format!("{busy}/keep");
    p.put(&keep, "other writer");
    #[cfg(unix)]
    let name = {
        std::os::unix::fs::symlink("result.json", p.0.join("alias")).unwrap();
        "alias"
    };
    #[cfg(not(unix))]
    let name = "result.json";
    let args = [
        "bench",
        "target.wat",
        "--suite",
        "suite.watt",
        "--iterations",
        "1",
        "--samples",
        "1",
        "--report",
        name,
        "--json",
    ];
    let error = p.cli(&args, 2);
    assert!(error.contains("reserve") && error.contains(name), "{error}");
    assert_eq!(p.read("result.json"), b"prior benchmark");
    assert_eq!(p.read(&keep), b"other writer");
    std::fs::remove_file(p.0.join(&keep)).unwrap();
    std::fs::remove_dir(p.0.join(&busy)).unwrap();
    let output = p.cli(&args, 0);
    assert_eq!(
        p.read("result.json"),
        output.strip_suffix('\n').unwrap().as_bytes()
    );
    assert!(!p.0.join(&busy).exists());
    #[cfg(unix)]
    assert_eq!(
        std::fs::read_link(p.0.join(name)).unwrap(),
        std::path::Path::new("result.json")
    );
}

#[test]
fn benchmark_result_budget_counts_all_fixed_rows_before_start() {
    let p = project("bench-result-budget");
    let source = r#"(module
      (func (export "wide") (result i64) (benchmark "wide" (args)) i64.const 42)
      (func (export "vector") (result v128) (benchmark "vector" (args))
        v128.const i32x4 1 0 0 0))"#;
    p.put("fixed.wat", source);
    p.put(
        "trap.wat",
        &source.replacen("(module", "(module (func $bad unreachable) (start $bad)", 1),
    );
    let run = |file: &str, budget: &str, flags: &[&str], code| {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_watt"))
            .current_dir(&p.0)
            .env("WATT_BENCH_RESULT_BYTES", budget)
            .args(["bench", file, "--iterations", "3", "--samples", "2"])
            .args(flags)
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(code), "{budget}: {err}");
        if code == 0 {
            return String::from_utf8(out.stdout).unwrap();
        }
        assert!(out.stdout.is_empty());
        assert!(
            err.contains("WATT_BENCH_RESULT_BYTES") && !err.contains("unreachable"),
            "{err}"
        );
        err.into_owned()
    };
    // Two cases share one budget. The fixture and warmups add no timed rows.
    let flags = ["--json", "--report", "kept.json"];
    let ok = run("fixed.wat", "144", &flags, 0);
    let saved = p.read("kept.json");
    assert_eq!(saved, ok.trim_end().as_bytes());
    let report: Value = serde_json::from_slice(&saved).unwrap();
    assert_eq!(
        report["runtime"][0]["results"],
        json!(vec![["0x000000000000002a"]; 6])
    );
    assert_eq!(
        report["runtime"][1]["results"],
        json!(vec![["0x00000000000000000000000000000001"]; 6])
    );
    assert!(run("fixed.wat", "145", &[], 0).contains("PASS"));
    run("fixed.wat", "143", &[], 2);
    run("trap.wat", "143", &flags, 2);
    for invalid in ["0", "+144", "0x90", "18446744073709551616"] {
        assert!(run("fixed.wat", invalid, &flags, 2).contains("positive decimal"));
    }
    assert_eq!(p.read("kept.json"), saved);
    assert!(run("square.watt", "0", &[], 0).contains("small result=1764"));
}

#[test]
fn benchmark_vector_lanes_ignore_only_source_trivia() {
    let p = Project::new("bench-vector-trivia");
    let emit = ["bench", "case.watt", "--emit-wasm", "-o", "case.wasm"];
    let signature = "(param v128) (result v128)";
    let inline = format!("(module (func (export \"echo\") {signature} (benchmark \"bits\" ");
    let suite = format!(
        "(interface $Api (func $echo {signature}))\n\
         (benchmark-suite $B (target $Api) (benchmark $echo \"bits\" "
    );
    for (open, close) in [(inline, ") local.get 0))"), (suite, "))")] {
        let write = |arg: &str, expected: &str| {
            p.put("case.watt", &format!(
                "{open}(args (v128.const i64x2 1{arg}2)) (expect (v128.const i64x2 1{expected}2)){close}"
            ));
        };
        write(" ", " ");
        p.cli(&emit, 0);
        let plain = p.read("case.wasm");
        assert!(plain.starts_with(b"\0asm"));
        for (arg, expected) in [
            ("(@note)", "(; lane ;)"),
            ("(; lane ;)", "(@note (i32.const 99))"),
        ] {
            write(arg, expected);
            p.put("case.wasm", "prior");
            p.cli(&emit, 0);
            assert_eq!(p.read("case.wasm"), plain);
        }
        for arg in [
            "(@custom)",
            r#"(@metadata.code.branch_hint "\01")"#,
            "(@note) 999 ",
        ] {
            write(arg, " ");
            p.cli(&emit, 2);
            assert_eq!(p.read("case.wasm"), plain);
        }
    }
}
