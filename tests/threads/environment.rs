// Exercise the shared shell's ordinary, scoped and candidate compiler paths.
// The test module has a valid scalar entry so only the target profile can
// prevent execution. The compiler itself always needs the execution grant.
fn shell_build_target(field: &str, body: &str, denied: &str) {
    let p = workspace("shell-build-target", true);
    let source = format!(
        r#"(module
          (@custom "target" "keep")
          {field}
          (func (export "main") (result i32) {body}))"#
    );
    put(&p, "src/app.watt", &source);
    put(
        &p,
        "src/bad.watt",
        &source.replace("(result i32)", "(result f64)"),
    );
    script(
        &p,
        concat!(
            "build src/app.watt full.wasm\n",
            "check --root src src/app.watt\n",
            "build src/app.watt rooted.wasm --root src\n",
            "--compiler compiler.wasm build src/app.watt candidate.wasm\n",
            "build --strip-custom src/app.watt -o stripped.wasm\n",
            "--compiler compiler.wasm build src/app.watt clean.wasm --root src --strip-custom\n",
        ),
        0,
    );
    let full = p.read("dev/files/full.wasm");
    assert_eq!(full, p.read("dev/files/rooted.wasm"));
    assert_eq!(full, p.read("dev/files/candidate.wasm"));
    let stripped = p.read("dev/files/stripped.wasm");
    assert!(stripped.len() < full.len());
    assert_eq!(stripped, p.read("dev/files/clean.wasm"));
    for file in ["dev/files/full.wasm", "dev/files/clean.wasm"] {
        p.cli(&["check", file], 0);
    }
    let before = p.cli(&["disk", "list", "dev", "--json"], 0);
    for line in [
        "run candidate.wasm",
        "run --root src src/app.watt",
        "--compiler full.wasm build src/app.watt rooted.wasm",
    ] {
        let error = script(&p, &format!("{line}\n"), 2);
        assert!(error.contains(denied), "{line}: {error}");
        assert_eq!(p.cli(&["disk", "list", "dev", "--json"], 0), before);
    }
    let error = script(
        &p,
        "--compiler compiler.wasm build src/bad.watt rooted.wasm --root src\n",
        2,
    );
    assert!(error.contains("src/bad.watt"), "{error}");
    assert_eq!(p.cli(&["disk", "list", "dev", "--json"], 0), before);
    assert_eq!(p.read("dev/files/rooted.wasm"), full);
}

#[test]
fn shell_builds_wide_and_exception_targets_without_execution() {
    shell_build_target(
        "(memory i64 1 2)",
        "i32.const 42",
        "memory64 is not supported",
    );
    shell_build_target(
        "(tag $failure (param i32))",
        "i32.const 42",
        "exception handling is not supported",
    );
}

#[test]
fn shell_builds_shared_targets_without_execution() {
    shell_build_target(
        "(memory 1 1 shared)",
        "i32.const 0 i32.atomic.load",
        "threads must be enabled",
    );
}
