use super::Project;

#[test]
fn shared_target_allows_suite_extraction_but_not_execution() {
    let p = Project::new("shared-target-suite");
    let checks = r#"(interface $Api (func $read (result i32)))
        (test-suite $Checks (target $Api)
          (test $read (args) (expect 0)))"#;
    p.put("checks.watt", checks);
    let emit = [
        "test",
        "target.wat",
        "--suite",
        "checks.watt",
        "--emit-wasm",
        "-o",
        "suite.wasm",
    ];
    let run = ["test", "suite.wasm", "--target", "target.wasm"];
    let build = ["build", "target.wat", "-o", "target.wasm"];
    for (memory, address, reason) in [
        ("1 1 shared", "i32", "threads must be enabled"),
        ("i64 1 1 shared", "i64", "memory64 is not supported"),
    ] {
        let target = format!(
            r#"(module (memory {memory})
              (func (export "read") (result i32) {address}.const 0 i32.atomic.load))"#
        );
        p.put("target.wat", &target);
        p.cli(&build, 0);
        p.cli(&emit, 0);
        let suite = p.read("suite.wasm");
        let error = p.cli(&run, 2);
        assert!(error.contains(reason), "{error}");

        // Check the external binding even when this host cannot run the target.
        p.put("checks.watt", &checks.replace("result i32", "result i64"));
        let error = p.cli(&emit, 2);
        assert!(
            error.contains("incompatible binding target.read"),
            "{error}"
        );
        assert_eq!(p.read("suite.wasm"), suite);
        p.put("checks.watt", checks);
    }

    // The extracted suite itself needs no shared memory or Threads grant.
    p.put(
        "target.wat",
        r#"(module (func (export "read") (result i32) i32.const 0))"#,
    );
    p.cli(&build, 0);
    assert_eq!(p.cli(&run, 0).matches("PASS").count(), 1);
}
