mod common;
use common::Project;
use serde_json::Value;

#[test]
fn review_partitions_the_workload_and_the_rules_from_code() {
    let p = Project::new("agent-review");
    let review = |s: &str| -> Value {
        p.put("input.watt", s);
        serde_json::from_str(&p.cli(&["review", "input.watt"], 0)).unwrap()
    };
    let square = include_str!("../examples/measure/square.watt");
    let first = review(square);
    let next = review(&format!(
        ";; @coverage lines >= 50%\n{}",
        square.replace("1764", "1763")
    ));
    assert_eq!(first["implementation"], next["implementation"]);
    assert_ne!(first["tests"], next["tests"]);
    assert_ne!(first["workloads"], next["workloads"]);
    assert_ne!(first["coverage"], next["coverage"]);
    assert_ne!(
        first["implementation"],
        review(&square.replace("i32.mul", "i32.add"))["implementation"]
    );
    assert_eq!(
        review(include_str!("../examples/measure/square-bench.watt"))["workloads"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        review(include_str!("../examples/link/src/main.watt"))["dependencies"][0],
        "../lib/math.watt"
    );
}

#[test]
fn offline_optimizer_requires_a_real_improvement_and_correctness() {
    let p = Project::new("agent-mock");
    p.put("base.json", include_str!("../examples/agent/baseline.json"));
    p.put(
        "edits.json",
        include_str!("../examples/agent/candidates.json"),
    );
    let out = p.cli(
        &[
            "optimize",
            "--target",
            "cpu",
            "--baseline",
            "base.json",
            "--mock-candidates",
            "edits.json",
        ],
        0,
    );
    assert!(out.contains("A PASS") && out.contains("B FAIL"));
    p.cli(
        &[
            "generate",
            "add",
            "--output",
            "../add.watt",
            "--mock",
            "edits.json",
            "--suite",
            "tests.watt",
        ],
        2,
    );
    p.cli(&["index"], 2);
}

#[test]
fn reuse_a_pinned_export_and_rebuild_without_the_agent() {
    let p = Project::new("agent-reuse");
    for (name, text) in [
        ("math.watt", include_str!("../examples/agent/math.watt")),
        ("checks.watt", include_str!("../examples/agent/checks.watt")),
        ("reuse.json", include_str!("../examples/agent/reuse.json")),
    ] {
        p.put(name, text);
    }
    for file in ["math.watt", "checks.watt"] {
        p.cli(&["fmt", file, "--check"], 0);
        p.cli(&["lint", file, "--strict"], 0);
    }
    let index: Value = serde_json::from_str(&p.cli(&["index", "math.watt", "--json"], 0)).unwrap();
    let library = &index["entries"][0];
    assert_eq!(library["symbols"][0]["exports"][0], "add");
    let pin = format!("math.watt@{}", library["sha256"].as_str().unwrap());
    let mut args = vec![
        "generate",
        "Reuse add",
        "--use",
        &pin,
        "--suite",
        "checks.watt",
        "--output",
        "main.watt",
        "--mock",
        "reuse.json",
        "--json",
    ];
    p.cli(&args, 0);
    assert!(!p.0.join("main.watt").exists());
    args.push("--write");
    let report: Value = serde_json::from_str(&p.cli(&args, 0)).unwrap();
    assert_eq!(report["published"], true);
    let text = String::from_utf8(p.read("main.watt")).unwrap();
    assert!(text.contains("import-source") && !text.contains("i32.add"));
    p.cli(&["test", "checks.watt", "--target", "main.watt"], 0);
    for out in ["first.wasm", "second.wasm"] {
        p.cli(&["build", "main.watt", "-o", out], 0);
    }
    assert_eq!(p.read("first.wasm"), p.read("second.wasm"));
    p.put("math.watt", "(module)");
    assert!(p.cli(&args, 2).contains("PIN_MISMATCH"));
}
