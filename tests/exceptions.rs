//! C0 supports producing standard exceptions independently of host execution.
mod common;
use common::Project;
use std::fs;
use wasmparser::{ExternalKind, Parser, Payload, TypeRef};

const HANDLERS: &str = include_str!("exceptions.wat.txt");
const UNSUPPORTED: &str = "WebAssembly exception handling is not supported by the Wasmtime runtime";

fn unsupported(p: &Project, args: &[&str]) {
    let output = p.cli(args, 2);
    assert!(output.contains(UNSUPPORTED), "{args:?} {output}");
    for unexpected in ["PASS", "wasm trap", "backtrace", "invalid WebAssembly"] {
        assert!(!output.contains(unexpected), "{args:?} {output}");
    }
}

#[test]
fn executable_profile_detects_exceptions_without_relying_on_tag_sections() {
    let p = Project::new("exception-profiles");
    // All but the first two have no tag import or definition. Some have
    // no exception instructions either. A start trap must never fire.
    for source in [
        HANDLERS,
        r#"(module (import "device" "signal" (tag (param i32))))"#,
        "(module (type (func (param exnref))))",
        "(module (func (local exnref)))",
        "(module (func (throw_ref (ref.null exn))))",
        "(module (func unreachable throw_ref))",
        "(module (func $init unreachable) (start $init) (func try_table nop end))",
    ] {
        p.put("entry.wat", source);
        p.cli(&["check", "entry.wat"], 0);
        p.cli(&["build", "entry.wat", "-o", "entry.wasm"], 0);
        let bytes = p.read("entry.wasm");
        wasmparser::validate(&bytes).unwrap();
        p.cli(&["check", "entry.wasm"], 0);
        for file in ["entry.wat", "entry.wasm"] {
            unsupported(&p, &["run", file, "--invoke", "caught"]);
        }
    }

    // Opcode bytes in a passive segment are data. They cannot trigger the
    // diagnostic or change how the host reports real traps.
    p.put(
        "scalar.wat",
        r#"(module (memory 1) (data "\1f\08\0a\0d")
          (func (export "main") (result i32) i32.const 42)
          (func (export "trap") (result i32) unreachable))"#,
    );
    assert_eq!(p.cli(&["run", "scalar.wat"], 0), "42\n");
    let trap = p.cli(&["run", "scalar.wat", "--invoke", "trap"], 2);
    assert!(
        trap.contains("backtrace") && trap.contains("unreachable"),
        "{trap}"
    );
}

#[test]
fn exception_launches_cannot_satisfy_trap_tests_or_replace_a_saved_profile() {
    let p = Project::new("exception-runner");
    p.put(
        "case.wat",
        r#"(module (tag $failure)
          (func (export "main") (result i32)
            (test (args) (expect (trap unreachable)))
            throw $failure))"#,
    );
    p.cli(&["build", "case.wat", "-o", "case.wasm"], 0);
    p.put("saved.json", "prior");
    unsupported(&p, &["test", "case.wat", "--report", "saved.json"]);
    for file in ["case.wat", "case.wasm"] {
        unsupported(&p, &["profile", file, "--report", "saved.json"]);
    }
    assert_eq!(p.read("saved.json"), b"prior");
}

#[test]
fn exception_tags_keep_import_order_and_follow_relocated_signatures() {
    let p = Project::new("exception-link");
    p.put(
        "library.wat",
        r#"(module (func (export "n") (result i32) i32.const 42))"#,
    );
    p.put(
        "entry.wat",
        r#"(module
      (type $signal (func (param i32)))
      (import-source "library.wat" "n" (func $n (result i32)))
      (import "host" "signal" (tag $remote (type $signal)))
      (memory 1)
      (tag $local (export "own") (type $signal))
      (global i32 (i32.const 1))
      (export "other" (tag $remote))
      (func (export "main") (result i32)
        (block $done (result i32)
          (try_table (catch $local $done) (throw $local (call $n)))
          unreachable)))"#,
    );
    let build = ["build", "entry.wat", "-o", "entry.wasm"];
    p.cli(&build, 0);
    let bytes = p.read("entry.wasm");
    wasmparser::validate(&bytes).unwrap();
    let mut imports = Vec::new();
    let mut definitions = Vec::new();
    let mut exports = Vec::new();
    for payload in Parser::new(0).parse_all(&bytes) {
        match payload.unwrap() {
            Payload::ImportSection(items) => {
                for item in items {
                    let item = item.unwrap();
                    let TypeRef::Tag(tag) = item.ty else {
                        panic!("unexpected import")
                    };
                    imports.push((item.module, item.name, tag.func_type_idx));
                }
            }
            Payload::TagSection(items) => {
                for item in items {
                    definitions.push(item.unwrap().func_type_idx);
                }
            }
            Payload::ExportSection(items) => {
                for item in items {
                    let item = item.unwrap();
                    if item.kind == ExternalKind::Tag {
                        exports.push((item.name, item.index));
                    }
                }
            }
            _ => {}
        }
    }
    assert_eq!(imports, [("host", "signal", 1)]);
    assert_eq!(definitions, [1]);
    exports.sort_unstable();
    assert_eq!(exports, [("other", 0), ("own", 1)]);
    p.put(
        "library.wat",
        r#"(module (tag) (func (export "n") (result i32) i32.const 42))"#,
    );
    assert!(p
        .cli(&build, 2)
        .contains("source libraries support functions only"));
    assert_eq!(p.read("entry.wasm"), bytes);
}

#[test]
fn malformed_modules_keep_their_own_diagnostics_before_the_runtime_gate() {
    let p = Project::new("exception-errors");
    let build = ["build", "input.wat", "-o", "saved.wasm"];
    p.put("input.wat", HANDLERS);
    p.cli(&build, 0);
    let previous = p.read("saved.wasm");
    for (body, site, reason) in [
        (
            "(tag) (tag (result i32))",
            "(tag (result",
            "non-empty tag result",
        ),
        (
            "(tag (param i32)) (func (throw 0 (i64.const 4)))",
            "throw",
            "type mismatch",
        ),
        ("(func (throw 0))", "throw", "unknown tag"),
        (
            "(tag) (func (try_table (catch 0 2)))",
            "try_table",
            "unknown label",
        ),
        (
            "(func (throw_ref (i32.const 3)))",
            "throw_ref",
            "type mismatch",
        ),
        (
            "(tag) (func i32.const 1 i64.eqz drop)",
            "i64.eqz",
            "type mismatch",
        ),
        (
            "(func i32.const 1 i64.eqz drop)",
            "i64.eqz",
            "type mismatch",
        ),
    ] {
        let source = format!("(module ;; λ🌊\r\n  {body})");
        p.put("input.wat", &source);
        let error = p.cli(&build, 2);
        let offset = source.find(site).unwrap();
        assert!(error.contains(&format!("near byte {offset}:")), "{error}");
        assert!(error.contains(reason), "{error}");
        assert_eq!(p.read("saved.wasm"), previous);
        fs::write(p.0.join("raw.wasm"), wat::parse_str(&source).unwrap()).unwrap();
        for command in ["check", "run"] {
            let error = p.cli(&[command, "raw.wasm"], 2);
            assert!(error.contains(reason), "{error}");
            assert!(!error.contains(UNSUPPORTED), "{error}");
        }
    }
}

#[test]
fn malformed_handler_encoding_and_legacy_instructions_do_not_pass_validation() {
    let p = Project::new("exception-encoding");
    // A catch_all with depth zero follows the empty block type and count.
    // Replace just its kind. The first unassigned kind is 4.
    let mut invalid = wat::parse_str("(module (func (block (try_table (catch_all 0)))))").unwrap();
    let at = invalid
        .windows(5)
        .position(|w| w == [0x1f, 0x40, 1, 2, 0])
        .unwrap();
    invalid[at + 3] = 4;
    // Replace block/nop with legacy try/catch_all, keeping both lengths.
    let mut legacy = wat::parse_str("(module (func block nop end))").unwrap();
    let at = legacy
        .windows(5)
        .position(|w| w == [2, 0x40, 1, 0x0b, 0x0b])
        .unwrap();
    legacy[at] = 6;
    legacy[at + 2] = 0x19;
    for (bytes, reason) in [
        (invalid, "invalid leading byte (0x4) for catch"),
        (legacy, "legacy exceptions support is not enabled"),
    ] {
        fs::write(p.0.join("bad.wasm"), bytes).unwrap();
        for command in ["check", "run"] {
            let error = p.cli(&[command, "bad.wasm"], 2);
            assert!(error.contains(reason), "{error}");
            assert!(!error.contains(UNSUPPORTED), "{error}");
        }
    }
}
