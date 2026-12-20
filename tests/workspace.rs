mod common;
use common::Project;
use serde_json::{json, Value};

#[test]
fn disk_snapshots_are_consistent_and_compare_before_writing() {
    let p = Project::new("revision");
    p.put("entry.watt", "(module)");
    p.put("dep.wat", "(module)");
    p.put("ignore", "private");
    let snapshot = |disk: &str| -> Value {
        serde_json::from_str(&p.cli(&["disk", "snapshot", disk], 0)).unwrap()
    };
    for disk in ["image", "directory"] {
        let mut create = vec!["disk", "create"];
        if disk == "directory" {
            create.push("--dir");
        }
        create.extend([disk, "dep.wat", "entry.watt", "ignore"]);
        p.cli(&create, 0);
        let before = snapshot(disk);
        assert_eq!(
            before["files"],
            json!([["dep.wat", "(module)"], ["entry.watt", "(module)"]])
        );
        let revision = before["revision"].as_str().unwrap();
        p.put("replacement", "(module (func))");
        p.cli(
            &[
                "disk",
                "put",
                disk,
                "dep.wat",
                "replacement",
                "--revision",
                revision,
            ],
            0,
        );
        assert_ne!(before["revision"], snapshot(disk)["revision"]);
        p.cli(
            &[
                "disk",
                "put",
                disk,
                "entry.watt",
                "replacement",
                "--revision",
                revision,
            ],
            2,
        );
        p.cli(
            &[
                "disk",
                "put",
                disk,
                "entry.watt",
                "replacement",
                "--revision",
            ],
            2,
        );
        assert_eq!(p.cli(&["disk", "cat", disk, "entry.watt"], 0), "(module)");
    }
}

#[test]
fn review_uses_source_forms_and_reports_actual_values() {
    let p = Project::new("review");
    let review = |s: &str| -> Value {
        p.put("a.watt", s);
        serde_json::from_str(&p.cli(&["review", "a.watt"], 0)).unwrap()
    };
    let external = review(include_str!("../examples/contracts/percentage-tests.watt"));
    assert_eq!(external["tests"].as_array().unwrap().len(), 2);
    assert_eq!(external["contracts"].as_array().unwrap().len(), 3);
    let source = r#";; @coverage lines >= 50%
(module
  ;; (test (args) (expect 8))
  (func (export "a") (param i32) (result i32) (test (args 2) (expect 8)) local.get 0)
  (func (export "b") (param i64) (result i64) (test (args -9) (expect 8)) local.get 0)
  (func (export "c") (param f32) (result f32) (test (args -0.0) (expect 0.0)) local.get 0)
  (func (export "d") (param f64) (result f64) (test (args -0.0) (expect 0.0)) local.get 0))"#;
    let before = review(source);
    assert_eq!(before["tests"].as_array().unwrap().len(), 4);
    assert_eq!(before["coverage"], 50);
    p.cli(&["test", "a.watt", "--report", "result"], 1);
    let report: Value = serde_json::from_slice(&p.read("result")).unwrap();
    let failures = &report["run"]["failures"];
    for (i, actual) in [2, -9, 2147483648, i64::MIN].iter().enumerate() {
        assert_eq!(&failures[i]["actual"], actual);
    }
    assert_eq!(failures[0]["expected"], 8);
    assert_eq!(failures[0]["span"]["line"], 4);
}
