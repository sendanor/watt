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
    p.put("main.wasm", "previous");
    assert_eq!(build(&raw), bytes);

    // Re-import the same library in binary notation. Both inputs now
    // supply explicit sections. The linker must combine their rows once
    // and still account for the wider call in the entry module.
    p.cli(&["build", "lib.wat", "-o", "lib.wasm"], 0);
    let mut binary = String::new();
    for byte in p.read("lib.wasm") {
        use std::fmt::Write;
        write!(&mut binary, "\\{byte:02x}").unwrap();
    }
    p.put("lib.wat", &format!(r#"(module binary "{binary}")"#));
    p.put("main.wasm", "previous");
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
fn unknown_annotations_keep_the_source_and_inline_case_identity() {
    let p = Project::new("annotation-trivia");
    p.put("empty.wat", r#"(module (@unsupported "x"))"#);
    p.cli(&["check", "empty.wat"], 0);

    let note = r#"(@"λ\0a" (test $hidden (args) (expect 0)) (@nested "x)") (; ) ;))"#;
    let case = "(test $chosen (args) (expect 42))";
    let source = format!(
        "(@before)(module\r\n  (func $local (export \"main\") (result i32)\r\n    {note}{case}\r\n    i32.const(@label)42))(@after)"
    );
    p.put("notes.wat", &source);
    assert_eq!(
        p.cli(&["query", "notes.wat", "--format", "source"], 0),
        source
    );
    let formatted = p.cli(&["fmt", "notes.wat"], 0);
    assert!(formatted.contains(note), "{formatted}");
    for text in [&source, &formatted] {
        p.put("notes.wat", text);
        assert_eq!(
            p.cli(&["test", "notes.wat", "--report", "cases.json"], 0),
            "PASS test_main@chosen (1)\n"
        );
        let report: serde_json::Value = serde_json::from_slice(&p.read("cases.json")).unwrap();
        let span = &report["tests"][0]["span"];
        assert_eq!(span["start"], text.find(case).unwrap());
        assert_eq!(span["line"], 3);
    }

    p.put("out.wasm", "previous");
    for bad in [r#"(@"\ff")"#, "(@)", "(@outer (@))", "(@unfinished"] {
        p.put("bad.wat", &format!("{bad}(module)"));
        let error = p.cli(&["build", "bad.wat", "-o", "out.wasm"], 2);
        assert!(error.contains("annotation"), "{error}");
        assert_eq!(p.read("out.wasm"), b"previous");
    }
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

    // An if in an initializer has no function body to own its hint.
    // Report the placement error before validating constant expressions.
    p.put(
        "bad.wat",
        r#"(module (global i32
          (@metadata.code.branch_hint "\01")
          (if (result i32) (i32.const 1)
            (then (i32.const 42)) (else (i32.const 0)))))"#,
    );
    let message = p.cli(&["build", "bad.wat", "-o", "out.wasm"], 2);
    assert!(
        message.contains("branch hint outside a function body"),
        "{message}"
    );
    assert_eq!(p.read("out.wasm"), b"previous");
}

#[test]
fn saved_profiles_check_branch_hints_before_execution_and_keep_both_reports() {
    let p = Project::new("saved-profile-hints");
    // Both branch opcodes occur as immediate bytes too. The first size is
    // a padded u32. None of the other custom sections has a profiling role.
    let mut bytes = wat::parse_str(
        r#"(module
        (@custom "watt.tests.v1" (before first) "\ff\00")
        (@custom "metadata.code.branch_hint\00" (before code) "\80")
        (@custom "metadata.code.branch_hint" (before code) "\01\00\02\05\81\00\00\0a\01\01")
        (func (export "main") (result i32)
          block i32.const 13 br_if 0 end
          i32.const 4 if (result i32) i32.const 42 else i32.const 7 end)
        (@custom "watt.tests.v1" (after code) "\80"))"#,
    )
    .unwrap();
    let (mut data, mut body) = (0, 0);
    for payload in Parser::new(0).parse_all(&bytes) {
        match payload.unwrap() {
            Payload::CustomSection(c) if c.name() == "metadata.code.branch_hint" => {
                data = c.data_offset()
            }
            Payload::CodeSectionEntry(f) => body = f.range().start,
            _ => {}
        }
    }
    assert!(data > 0 && body > data);
    assert_eq!(&bytes[body + 4..body + 6], &[13, 13]);
    assert_eq!(&bytes[body + 9..body + 11], &[4, 4]);
    let save = |bytes: &[u8]| std::fs::write(p.0.join("target.wasm"), bytes).unwrap();
    save(&bytes);
    p.put("shell.watt", include_str!("../bootstrap/shell.watt"));
    p.cli(
        &["build", "shell.watt", "--no-cache", "-o", "shell.wasm"],
        0,
    );
    p.cli(
        &[
            "disk",
            "create",
            "--indexed",
            "dev",
            "shell.wasm",
            "target.wasm",
        ],
        0,
    );
    let native = [
        "profile",
        "target.wasm",
        "--no-sampling",
        "--report",
        "profile.json",
        "--pprof",
        "profile.pb",
        "--json",
    ];
    let mut disk = vec!["run", "--shell", "--disk", "dev", "shell.wasm", "--"];
    disk.extend(native);
    for command in [&native[..], disk.as_slice()] {
        let report: serde_json::Value = serde_json::from_str(&p.cli(command, 0)).unwrap();
        assert_eq!(report["results"], serde_json::json!([42]));
        assert_eq!(report["sites"][2]["offset"], body + 5);
        assert_eq!(report["sites"][4]["offset"], body + 10);
    }
    let json = p.read("profile.json");
    let pb = p.read("profile.pb");
    assert!(!json.is_empty() && !pb.is_empty());
    let reject = |bytes: &[u8], reason: &str| {
        save(bytes);
        p.cli(&["disk", "put", "dev", "target.wasm", "target.wasm"], 0);
        let original = p.read("dev");
        for command in [&native[..], disk.as_slice()] {
            let result = std::process::Command::new(env!("CARGO_BIN_EXE_watt"))
                .current_dir(&p.0)
                .args(command)
                .output()
                .unwrap();
            let error = String::from_utf8(result.stderr).unwrap();
            assert_eq!(result.status.code(), Some(2), "{error}");
            assert!(result.stdout.is_empty());
            assert!(error.contains(reason), "{error}");
            assert!(!error.contains("command trapped"), "{error}");
            assert_eq!(p.read("profile.json"), json);
            assert_eq!(p.read("profile.pb"), pb);
            assert_eq!(p.read("dev"), original);
            assert_eq!(p.read("target.wasm"), bytes);
        }
    };
    bytes[data + 3] = 4;
    reject(
        &bytes,
        &format!(
            "branch hint function 0 offset 4 at byte {} is not an instruction boundary",
            body + 4
        ),
    );
    assert_eq!(p.cli(&["run", "target.wasm"], 0), "42\n");

    // Make the then arm trap. A preflight failure must win over the trap.
    bytes[data + 3] = 5;
    assert_eq!(&bytes[body + 12..body + 14], &[0x41, 42]);
    bytes[body + 12..body + 14].copy_from_slice(&[0x00, 0x01]);
    save(&bytes);
    let trap = p.cli(&["run", "target.wasm"], 2);
    assert!(trap.contains("unreachable"), "{trap}");
    bytes[data + 9] = 2;
    reject(
        &bytes,
        &format!(
            "invalid branch hint value 2 in function 0 offset 10 at byte {}",
            data + 9
        ),
    );
}
