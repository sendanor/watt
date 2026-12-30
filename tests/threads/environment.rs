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

#[test]
fn shell_indexes_and_diagnoses_shared_targets_without_execution() {
    use serde_json::{json, Value};

    let p = workspace("shared-analysis", false);
    let source = r#"(module
        (import-source "lib.watt" "address" (func $address (result i32)))
        (memory 1 1 shared)
        (func (export "main") (result i32) call $address i32.atomic.load))"#;
    put(&p, "app.watt", source);
    put(
        &p,
        "lib.watt",
        r#"(module (func (export "address") (result i32) i32.const 0))"#,
    );
    let before = p.read("dev");
    let parse = |text: String| serde_json::from_str::<Value>(&text).unwrap();
    let index = parse(script(&p, "index --json app.watt lib.watt\n", 0));
    assert_eq!(index["entries"][0]["file"], "app.watt");
    assert_eq!(index["entries"][0]["source"], source);
    let duplicates = parse(script(
        &p,
        "lint --duplicates --json app.watt lib.watt\n",
        0,
    ));
    assert_eq!(duplicates["groups"], json!([]));
    // The disk has the dependency, but an unselected file is outside the grant.
    let error = script(&p, "index --json app.watt\n", 2);
    assert!(error.contains("lib.watt"), "{error}");

    let open = |uri: &str, text: &str| {
        json!({"method":"textDocument/didOpen","params":{
            "textDocument":{"uri":uri,"version":1,"text":text}
        }})
    };
    // didOpen checks the module, while patch preview builds a new one.
    let text = r#"(module (memory 1 1 shared) (func (export "main") (result i32) (i32.const 2)))"#;
    let revision = format!("{:x}", <sha2::Sha256 as sha2::Digest>::digest(text));
    let input = [
        json!({"id":0,"method":"initialize"}),
        open("untitled:valid", text),
        open("untitled:invalid", "(module (memory 1 shared))"),
        json!({"id":1,"method":"watt/patch","params":{
            "textDocument":{"uri":"untitled:valid"},
            "patch":{"revision":revision,"edits":[{"id":"main/code/const/0","old":"2","value":"3"}]}
        }}),
        json!({"id":2,"method":"shutdown"}),
        json!({"method":"exit"}),
    ]
    .iter()
    .map(|request| {
        let body = request.to_string();
        format!("Content-Length: {}\r\n\r\n{body}", body.len())
    })
    .collect::<String>();
    let replies = lsp_replies(&session(&p, &["lsp"], &input, 0));
    assert_eq!(replies[1]["params"]["diagnostics"], json!([]));
    assert_eq!(
        replies[2]["params"]["diagnostics"][0]["code"],
        "INVALID_SOURCE"
    );
    assert_eq!(
        replies[3]["result"]["text"],
        text.replace("const 2", "const 3")
    );
    let error = script(&p, "run app.watt\n", 2);
    assert!(error.contains("threads must be enabled"), "{error}");
    assert_eq!(p.read("dev"), before);
}

#[test]
fn shell_builds_gc_relaxed_and_table64_targets_without_native_execution() {
    shell_build_target("", "i32.const 42 ref.i31 i31.get_s", "GC is not supported");
    shell_build_target(
        "",
        "v128.const i32x4 42 0 0 0 v128.const i32x4 0x03020100 0 0 0 i8x16.relaxed_swizzle i32x4.extract_lane 0",
        "relaxed SIMD is not supported",
    );
    shell_build_target(
        "(table i64 1 2 funcref)",
        "i64.const 0 table.get 0 ref.is_null",
        "table64 is not supported",
    );
}
