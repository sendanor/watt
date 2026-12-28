//! C0 linking checks. The independent WABT inspector uses the same library.
mod common;
use common::Project;
use wasmparser::{Parser, Payload};

const LIBRARY: &str = include_str!("branch-hints.wat.txt");
const ANNOTATION: &str = r#"(@metadata.code.branch_hint "\01")"#;
const MAIN: &str = r#"(module
  (import-source "lib.wat" "classify" (func $classify (param i32) (result i32)))
  (func (export "main") (result i32)
    (@metadata.code.branch_hint "\01")
    (if (result i32) (call $classify (i32.const 0))
      (then (i32.const 42)) (else (i32.const 13)))))"#;

#[test]
fn branch_hints_follow_widened_calls_and_folded_conditions() {
    let p = Project::new("linked-hints");
    let library = LIBRARY.replacen("(module", &format!("(module{}", "(func)".repeat(128)), 1);
    p.put("lib.wat", &library);
    let build = |text: &str| {
        p.put("main.watt", text);
        p.cli(&["build", "main.watt", "-o", "main.wasm"], 0);
        p.read("main.wasm")
    };
    let bytes = build(MAIN);
    assert_eq!(p.cli(&["run", "main.wasm"], 0), "42\n");
    let mut hints = None;
    for payload in Parser::new(0).parse_all(&bytes) {
        match payload.unwrap() {
            Payload::CustomSection(section) => {
                assert_eq!(section.name(), "metadata.code.branch_hint");
                assert!(hints.replace(section.data()).is_none());
            }
            Payload::CodeSectionStart { .. } => assert!(hints.is_some()),
            _ => {}
        }
    }
    // classify is now function 128. Its two branches did not move.
    // main is function 129. Its call grew by one byte before the if.
    assert_eq!(
        hints.unwrap(),
        &[2, 128, 1, 2, 11, 1, 0, 20, 1, 1, 129, 1, 1, 6, 1, 1]
    );

    // The local main index is 1 and the original if offset is 5.
    // The payload length is a padded, legal u32 encoding of one.
    let raw = MAIN.replace(ANNOTATION, "").replacen(
        "(module",
        r#"(module (@custom "metadata.code.branch_hint" (before code) "\01\01\01\05\81\00\01")"#,
        1,
    );
    assert_eq!(build(&raw), bytes);
    // Both imports link the same library. Keep its explicit records once,
    // around a single remapped branch section at its requested boundary.
    let mixed = raw
        .replace("(before code)", "(before first)")
        .replacen(
            "(module",
            r#"(module (@custom "edge" (before first) "a")"#,
            1,
        )
        .replacen(
            "(func (export",
            r#"(@custom "edge" (before first) "b")
              (import-source "lib.wat" "classify" (func $second (param i32) (result i32)))
              (func (export"#,
            1,
        )
        .replace(r#""\01\01\01\05"#, r#""\01\02\01\05"#);
    p.put(
        "lib.wat",
        &library.replacen(
            "(module",
            r#"(module (@custom "lib" (after export) "\fe")"#,
            1,
        ),
    );
    let linked = build(&mixed);
    let custom = Parser::new(0)
        .parse_all(&linked)
        .filter_map(|item| match item.unwrap() {
            Payload::CustomSection(c) => Some((c.name(), c.data())),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        custom,
        vec![
            ("edge", &b"a"[..]),
            ("metadata.code.branch_hint", hints.unwrap()),
            ("edge", &b"b"[..]),
            ("lib", &b"\xfe"[..])
        ]
    );
    assert_eq!(p.cli(&["run", "main.wasm"], 0), "42\n");
    p.put(
        "lib.wat",
        &library
            .replace(ANNOTATION, "")
            .replace(r#"(@metadata.code.branch_hint "\00")"#, ""),
    );
    let plain = build(&MAIN.replace(ANNOTATION, ""));
    assert_eq!(p.cli(&["run", "main.wasm"], 0), "42\n");
    let mut core = bytes[..8].to_vec();
    for payload in Parser::new(0).parse_all(&bytes) {
        if let Some((id, range)) = payload.unwrap().as_section() {
            if id != 0 {
                wasm_encoder::Section::append_to(
                    &wasm_encoder::RawSection {
                        id,
                        data: &bytes[range],
                    },
                    &mut core,
                );
            }
        }
    }
    assert_eq!(core, plain);
}

#[test]
fn malformed_branch_hints_never_replace_the_previous_binary() {
    let p = Project::new("rejected-hints");
    p.put("out.wasm", "previous");
    let reject = |text: &str| {
        p.put("bad.wat", text);
        let message = p.cli(&["build", "bad.wat", "-o", "out.wasm"], 2);
        let at = text.find("(@").unwrap();
        assert!(
            message.contains("branch hint") && message.contains(&format!("byte {at}")),
            "{message}"
        );
        assert_eq!(p.read("out.wasm"), b"previous");
    };
    for data in [
        r"\01\00\01\02\01\00",          // immediate byte 04
        r"\01\00\01\01\01\00",          // i32.const
        r"\01\00\01\03\01\02",          // invalid value
        r"\01\00\01\03\02\01",          // invalid size
        r"\01\00\01\03\01",             // truncated
        r"\01\00\02\03\01\00\03\01\01", // duplicate offset
        r"\02\00\00\00\00",             // duplicate function
        r"\01\01\00",                   // missing function
        r"\00\00",                      // trailing bytes
    ] {
        reject(&format!(
            r#"(module ;; λ
  (@custom "metadata.code.branch_hint" (before code) "{data}")
  (func i32.const 4 if end))"#
        ));
    }
    for body in [
        r#"(@metadata.code.branch_hint "\02") if end"#,
        r#"(@metadata.code.branch_hint "\01" "\00") if end"#,
        r#"(@metadata.code.branch_hint "\01") (@metadata.code.branch_hint "\00") if end"#,
        r#"(@metadata.code.branch_hint "\01") drop"#,
        r#"drop (@metadata.code.branch_hint "\01")"#,
    ] {
        reject(&format!("(module (func i32.const 1 {body}))"));
    }
    let raw = r#"(@custom "metadata.code.branch_hint" (before code) "\00")"#;
    reject(&format!("(module {raw})"));
    reject(&format!(
        "(module {} (func))",
        raw.replace("before", "after")
    ));
    reject(
        r#"(module (@custom "metadata.code.branch_hint" (before code) "\01\00\00")
        (import "host" "f" (func)) (func))"#,
    );
    p.put("bad.wat", &format!("(module {raw} {raw} (func))"));
    let message = p.cli(&["build", "bad.wat", "-o", "fresh.wasm"], 2);
    assert!(message.contains("duplicate section"), "{message}");
    assert!(!p.0.join("fresh.wasm").exists());
}
