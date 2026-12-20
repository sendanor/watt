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
    old["runtime"][0]["samples_ns_per_op"] = json!([]);
    p.put("bad", &old.to_string());
    p.cli(&["bench", "--recheck", "bad", "--max-ns", "101"], 2);
    old["workload"]["iterations"] = json!(99);
    p.put("bad", &old.to_string());
    p.cli(&["bench", "--recheck", "bad", "--max-ns", "101"], 2);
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
    old["environment"]["runtime"] = json!("other");
    assert_eq!(compare(&old)["reason"], "ENVIRONMENT_CHANGED_OR_UNKNOWN");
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
    p.cli(&["profile", "square.watt", "--invoke", "square"], 2);
    p.put(
        "trap.wat",
        r#"(module (func (export "main") (result i32) unreachable))"#,
    );
    p.cli(&["profile", "trap.wat", "--report", "trap.json"], 2);
    assert!(!p.0.join("trap.json").exists());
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
    let pb = p.read("hot.pb");
    for name in [
        "instructions",
        "growth",
        "samples",
        "profile.watt",
        "sum",
        "grow",
    ] {
        assert!(pb.windows(name.len()).any(|s| s == name.as_bytes()));
    }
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
