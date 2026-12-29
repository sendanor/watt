//! C0 CLI checks using the same source as the independent Wasm inspector.
mod common;
use common::Project;
use wasmparser::{Parser, Payload};

fn sections(bytes: &[u8]) -> Vec<(u8, &str, &[u8])> {
    let mut result = Vec::new();
    for payload in Parser::new(0).parse_all(bytes) {
        let payload = payload.unwrap();
        if let Payload::CustomSection(section) = &payload {
            result.push((0, section.name(), section.data()));
        } else if let Some((id, _)) = payload.as_section() {
            result.push((id, "", &[][..]));
        }
    }
    result
}

#[test]
fn explicit_sections_keep_bytes_and_order_without_compiler_names() {
    let p = Project::new("custom-layout");
    p.put("app.wat", include_str!("custom-sections.wat.txt"));
    p.cli(&["build", "app.wat", "-o", "app.wasm"], 0);
    let bytes = p.read("app.wasm");
    let expected: &[(u8, &str, &[u8])] = &[
        (0, "edge", b"start"),
        (0, "type-note", b"T"),
        (1, "", b""),
        (3, "", b""),
        (7, "", b""),
        (0, "item", b"A"),
        (0, "item", b"\xff\0\x80"),
        (0, "item", b""),
        (10, "", b""),
        (0, "metadata.code.vendor", b"\x80"),
        (0, "edge", b"\0\xfe"),
        (0, "mλ", b"end"),
        (0, "name", b"\0\x02\x01N"),
    ];
    assert_eq!(sections(&bytes), expected);
    assert_eq!(p.cli(&["run", "app.wasm"], 0), "42\n");
    // Binary notation already contains the user's name section. There are
    // no new compiler names to discard when the same bytes are linked.
    let mut binary = String::new();
    for byte in &bytes {
        use std::fmt::Write;
        write!(&mut binary, "\\{byte:02x}").unwrap();
    }
    p.put("binary.wat", &format!(r#"(module binary "{binary}")"#));
    p.cli(&["build", "binary.wat", "-o", "copy.wasm"], 0);
    assert_eq!(p.read("copy.wasm"), bytes);
    p.put(
        "empty.wat",
        r#"(module (@custom "x") (@custom "" (before first)))"#,
    );
    p.cli(&["build", "empty.wat", "-o", "empty.wasm"], 0);
    let empty: &[(u8, &str, &[u8])] = &[(0, "", b""), (0, "x", b"")];
    assert_eq!(sections(&p.read("empty.wasm")), empty);
}

#[test]
fn data_count_is_before_code_in_placement_order() {
    let p = Project::new("custom-data-count");
    p.put(
        "app.wat",
        r#"(module (memory 1) (data "x")
        (@custom "before-code" (before code))
        (@custom "after-count" (after datacount))
        (@custom "before-count" (before datacount))
        (@custom "after-code" (after code))
        (func data.drop 0))"#,
    );
    p.cli(&["build", "app.wat", "-o", "app.wasm"], 0);
    let bytes = p.read("app.wasm");
    let layout: Vec<_> = sections(&bytes)
        .into_iter()
        .map(|(id, name, _)| (id, name))
        .collect();
    assert_eq!(
        layout,
        [
            (1, ""),
            (3, ""),
            (5, ""),
            (0, "before-count"),
            (12, ""),
            (0, "after-count"),
            (0, "before-code"),
            (10, ""),
            (0, "after-code"),
            (11, "")
        ]
    );
}

#[test]
fn malformed_custom_sections_never_replace_previous_output() {
    let p = Project::new("bad-custom");
    p.put("out.wasm", "previous");
    for field in [
        r#"(@custom)"#,
        r#"(@custom "\ff")"#,
        r#"(@custom "x" (before last))"#,
        r#"(@custom "x" (after first))"#,
        r#"(@custom "x" (after memory))"#,
        r#"(@custom "x" (before code extra))"#,
        r#"(@custom "x" (bad code))"#,
        r#"(@custom "x" (before code) 42)"#,
        r#"(@custom "x" (before unknown))"#,
    ] {
        let text = format!("(module ;; λ\r\n  {field} (func))");
        p.put("bad.wat", &text);
        let log = p.cli(&["build", "bad.wat", "-o", "out.wasm"], 2);
        let at = text.find(field).unwrap();
        assert!(
            log.contains("custom section") && log.contains(&format!("byte {at}")),
            "{log}"
        );
        assert_eq!(p.read("out.wasm"), b"previous");
    }
    p.put("bad.wat", r#"(module (func (@custom "nested")))"#);
    p.cli(&["build", "bad.wat", "-o", "fresh.wasm"], 2);
    assert!(!p.0.join("fresh.wasm").exists());
    p.put(
        "bad.wat",
        r#"(module (@custom "x") binary "\00asm\01\00\00\00")"#,
    );
    p.cli(&["build", "bad.wat", "-o", "fresh.wasm"], 2);
    assert!(!p.0.join("fresh.wasm").exists());
}

#[test]
fn strip_custom_only_filters_complete_production_builds() {
    let p = Project::new("strip-production");
    let text = include_str!("strip-custom.wat.txt");
    p.put("app.wat", text);
    p.cli(&["build", "app.wat", "-o", "full.wasm"], 0);
    let full = p.read("full.wasm");
    let names = sections(&full)
        .into_iter()
        .filter(|s| s.0 == 0)
        .map(|s| s.1)
        .collect::<Vec<_>>();
    assert_eq!(
        names,
        [
            "tag",
            "metadata.code.branch_hint",
            "watt.tests.v1",
            "name",
            "tag"
        ]
    );
    let args = ["build", "app.wat", "-o", "out.wasm", "--strip-custom"];
    p.cli(&args, 0);
    let out = p.read("out.wasm");
    assert_eq!(p.cli(&["run", "out.wasm"], 0), "42\n");
    assert!(sections(&out).iter().all(|s| s.0 != 0));
    // Compile an independent, annotation-free source as the byte oracle.
    let plain = text
        .lines()
        .filter(|s| !s.contains("(@custom"))
        .collect::<Vec<_>>()
        .join("\n")
        .replace(r#"(@metadata.code.branch_hint "\01")"#, "");
    p.put("plain.wat", &plain);
    p.cli(&["build", "plain.wat", "-o", "plain.wasm"], 0);
    assert_eq!(out, p.read("plain.wasm"));
    p.cli(&["build", "app.wat", "-o", "again.wasm"], 0);
    assert_eq!(full, p.read("again.wasm"));
    let rejected: &[&[&str]] = &[
        &[
            "build",
            "--strip-custom",
            "app.wat",
            "--strip-custom",
            "-o",
            "out.wasm",
        ],
        &[
            "test",
            "--emit-wasm",
            "app.wat",
            "--strip-custom",
            "-o",
            "out.wasm",
        ],
        &[
            "build",
            "--strip-custom",
            "--require-verified",
            "app.wat",
            "-o",
            "out.wasm",
        ],
    ];
    for args in rejected {
        assert!(p.cli(args, 2).contains("--strip-custom"));
        assert_eq!(out, p.read("out.wasm"));
    }
    p.put(
        "named.wat",
        r#"(module (func (export "--strip-custom") (result i32) i32.const 83))"#,
    );
    assert_eq!(
        p.cli(&["run", "named.wat", "--invoke", "--strip-custom"], 0),
        "83\n"
    );
    for (from, to, reason) in [
        (r#"_hint "\01""#, r#"_hint "\02""#, "branch hint"),
        ("before first", "before memory", "custom section"),
        ("i32.const 42", "i64.const 42", "type mismatch"),
    ] {
        p.put("app.wat", &text.replace(from, to));
        let error = p.cli(&args, 2);
        assert!(error.contains(reason), "{error}");
        assert_eq!(out, p.read("out.wasm"));
    }
}

const POLICY: &str = r#"{"effects":{},"traps":{},"samples":{},"minimum":100}"#;

fn field(json: &str) -> String {
    format!(
        r#"(@custom "watt.tests.v1" "{}")"#,
        json.replace('"', "\\22")
    )
}

#[test]
fn user_policy_names_are_opaque_on_build_run_and_inline_test() {
    let p = Project::new("opaque-policy");
    let source = r#"(module FIELD
        (func (export "main") (result i32) (test (args) (expect 42)) i32.const 42))"#;
    let valid = field(POLICY);
    for declaration in [
        valid.clone(),
        r#"(@custom "watt.tests.v1" "\ff")"#.into(),
        valid.repeat(2),
    ] {
        p.put("app.watt", &source.replace("FIELD", &declaration));
        p.cli(&["build", "app.watt", "-o", "app.wasm"], 0);
        let bytes = p.read("app.wasm");
        let opaque: Vec<_> = sections(&bytes).into_iter().filter(|s| s.0 == 0).collect();
        let data = if declaration.contains(r"\ff") {
            &b"\xff"[..]
        } else {
            POLICY.as_bytes()
        };
        assert_eq!(
            opaque,
            vec![(0, "watt.tests.v1", data); declaration.matches("@custom").count()]
        );
        assert_eq!(p.cli(&["run", "app.wasm"], 0), "42\n");
        assert_eq!(p.cli(&["test", "app.watt"], 0), "PASS test_main (1)\n");
        p.cli(&["test", "app.watt", "--emit-wasm", "-o", "tests.wasm"], 0);
        assert!(sections(&p.read("tests.wasm"))
            .iter()
            .all(|s| s.1 != "watt.tests.v1"));
        p.put("report.json", "prior");
        let test = |target, status| {
            p.cli(
                &[
                    "test",
                    "tests.wasm",
                    "--target",
                    target,
                    "--report",
                    "report.json",
                ],
                status,
            )
        };
        let log = test("app.wasm", 2);
        assert!(
            log.contains("ambiguous watt.tests.v1") && !log.contains("PASS"),
            "{log}"
        );
        assert_eq!(p.read("report.json"), b"prior");
        assert_eq!(p.read("app.wasm"), bytes);
        assert_eq!(test("app.watt", 0), "PASS test_main (1)\n");
    }
}

#[test]
fn policy_needs_an_unambiguous_suite_with_matching_test_exports() {
    let p = Project::new("saved-policy");
    p.put("app.wat", "(module)");
    p.cli(&["build", "app.wat", "-o", "app.wasm"], 0);
    let run = |function: &str, fields: &str, status| {
        p.put("candidate.wat", &format!("(module {fields} {function})"));
        p.cli(&["build", "candidate.wat", "-o", "candidate.wasm"], 0);
        p.cli(
            &[
                "test",
                "candidate.wasm",
                "--target",
                "app.wasm",
                "--report",
                "result.json",
            ],
            status,
        )
    };
    let case = r#"(func (export "test_ok") (result i32) i32.const 1)"#;
    let policy = field(&POLICY.replace("100", "null"));
    assert_eq!(run(case, &policy, 0), "PASS test_ok (1)\n");
    let saved = p.read("result.json");
    for (function, fields) in [
        ("".into(), policy.clone()),
        (
            r#"(global (export "test_ok") i32 (i32.const 1))"#.into(),
            policy.clone(),
        ),
        (
            format!(r#"(import "foreign" "call" (func)) {case}"#),
            policy.clone(),
        ),
        (case.replace("test_ok", "main"), policy.clone()),
        (
            case.replace("(result", "(param i32) (result"),
            policy.clone(),
        ),
        (case.into(), policy.repeat(2)),
        (case.into(), field("[{}, {}, {}, null]")),
        (
            case.into(),
            field(r#"{"effects":{},"traps":{},"samples":{},"extra":1}"#),
        ),
        (
            case.into(),
            field(r#"{"effects":{"absent":[]},"traps":{},"samples":{}}"#),
        ),
        (
            case.into(),
            field(
                r#"{"effects":{},"traps":{},"samples":{"absent":[{"seed":1,"index":0,"version":1,"property":"p"},[]]}}"#,
            ),
        ),
    ] {
        let log = run(&function, &fields, 2);
        assert!(
            log.contains("watt.tests.v1") && !log.contains("PASS"),
            "{log}"
        );
        assert_eq!(p.read("result.json"), saved);
    }
}
