//! Threads is a build target. None of these probes grants a runtime profile.
use super::Project;
use std::fs;
use wasmparser::{Operator, Parser, Payload};

const BUILD: &[&str] = &["build", "entry.wat", "-o", "out.wasm"];

#[test]
fn atomic_offsets_follow_the_selected_memory_after_linking() {
    let p = Project::new("atomic-widths");
    p.put("lib.wat", r#"(module (func (export "f") atomic.fence))"#);
    for (first, second, small, wide) in [
        ("$small 1 1 shared", "$wide i64 1 1 shared", 0, 1),
        ("$wide i64 1 1 shared", "$small 1 1 shared", 1, 0),
    ] {
        let source = format!(
            r#"(module
          (import "device.wat" "mem" (memory {first}))
          (memory {second})
          (func (export "main") (result i32)
            i32.const 0 i32.atomic.load $small offset=4294967295 drop
            i64.const 0 i32.atomic.load {wide} offset=4294967296 drop
            i64.const 0 i32.atomic.load $wide offset=18446744073709551615))"#
        );
        // Assemble raw input independently of the source linker.
        fs::write(p.0.join("raw.wasm"), wat::parse_str(&source).unwrap()).unwrap();
        p.cli(&["check", "raw.wasm"], 0);
        let linked = source
            .replace(
                "(module",
                r#"(module (import-source "lib.wat" "f" (func $f))"#,
            )
            .replace("i32.const 0", "call $f i32.const 0");
        p.put("entry.wat", &linked);
        p.cli(BUILD, 0);
        p.cli(&["check", "out.wasm"], 0);
        let saved = p.read("out.wasm");
        let mut loads = Vec::new();
        let mut imports = Vec::new();
        for section in Parser::new(0).parse_all(&saved) {
            match section.unwrap() {
                Payload::ImportSection(items) => {
                    for item in items {
                        let item = item.unwrap();
                        imports.push((item.module, item.name));
                    }
                }
                Payload::CodeSectionEntry(body) => {
                    for op in body.get_operators_reader().unwrap() {
                        if let Operator::I32AtomicLoad { memarg } = op.unwrap() {
                            loads.push((memarg.memory, memarg.offset));
                        }
                    }
                }
                _ => {}
            }
        }
        assert_eq!(imports, [("device.wat", "mem")]);
        assert_eq!(
            loads,
            [(small, 4294967295), (wide, 4294967296), (wide, u64::MAX)]
        );
        let invalid = |text: &str| text.replace("4294967295", "4294967296");
        fs::write(
            p.0.join("raw.wasm"),
            wat::parse_str(invalid(&source)).unwrap(),
        )
        .unwrap();
        p.put("entry.wat", &invalid(&linked));
        for args in [BUILD, &["check", "raw.wasm"], &["run", "raw.wasm"]] {
            let error = p.cli(args, 2);
            assert!(
                error.contains("atomic offset out of range for memory32"),
                "{error}"
            );
        }
        assert_eq!(p.read("out.wasm"), saved);
    }
}

#[test]
fn atomic_alignment_is_exact_even_on_unshared_memory() {
    let p = Project::new("atomic-alignment");
    let source = "(module (memory 1) (func i32.const 1 i32.atomic.load align=4 drop))";
    // A misaligned effective address can trap at runtime. It is valid input.
    p.put("entry.wat", source);
    p.cli(BUILD, 0);
    let bytes = p.read("out.wasm");
    let at = bytes
        .windows(4)
        .position(|w| w == [0xfe, 0x10, 2, 0])
        .unwrap();
    for exponent in [1, 3] {
        let mut raw = bytes.clone();
        raw[at + 2] = exponent;
        fs::write(p.0.join("raw.wasm"), raw).unwrap();
        p.put(
            "entry.wat",
            &source.replace("align=4", &format!("align={}", 1 << exponent)),
        );
        for args in [BUILD, &["check", "raw.wasm"]] {
            let error = p.cli(args, 2);
            assert!(
                error.contains("atomic instructions must always specify maximum alignment"),
                "{error}"
            );
        }
        assert_eq!(p.read("out.wasm"), bytes);
    }
}

#[test]
fn atomic_effects_fail_closed_including_linked_fences() {
    let p = Project::new("atomic-effects");
    let source = r#"(module (memory 1 1 shared)
      (func (export "read") (result i32) (effects memory.read) i32.const 0 i32.load))"#;
    p.put("entry.wat", source);
    p.cli(BUILD, 0);
    let saved = p.read("out.wasm");
    let library = r#"(module (func (export "sync") atomic.fence))"#;
    let entry = r#"(module (import-source "lib.wat" "sync" (func $sync))
      (func (export "main") (effects) call $sync))"#;
    for (lib, main) in [
        (
            library.to_owned(),
            source.replace("i32.load", "i32.atomic.load"),
        ),
        (library.to_owned(), entry.to_owned()),
        (
            library.replace("atomic.fence", "(effects) atomic.fence"),
            entry.replace("(effects)", ""),
        ),
    ] {
        p.put("lib.wat", &lib);
        p.put("entry.wat", &main);
        let error = p.cli(BUILD, 2);
        assert!(error.contains("THREADS_EFFECTS_UNSUPPORTED"), "{error}");
        assert_eq!(p.read("out.wasm"), saved);
    }
}

#[test]
fn threads_and_exceptions_have_distinct_runtime_denials() {
    let p = Project::new("atomic-denials");
    for (fields, reason) in [
        ("(tag $e)", "exception handling is not supported"),
        ("(tag $e) (func atomic.fence)", "threads must be enabled"),
        ("(func atomic.fence)", "threads must be enabled"),
        (
            "(memory 1) (func i32.const 0 i32.atomic.load drop)",
            "threads must be enabled",
        ),
        ("(memory 1 1 shared)", "threads must be enabled"),
    ] {
        p.put(
            "entry.wat",
            &format!(
                r#"(module {fields} (func $init unreachable) (start $init)
          (func (export "main") (result i32) i32.const 42))"#
            ),
        );
        p.cli(BUILD, 0);
        let error = p.cli(&["run", "out.wasm"], 2);
        assert!(
            error.contains(reason) && !error.contains("wasm trap"),
            "{error}"
        );
    }
}

#[test]
fn saved_worker_command_refuses_threads_on_either_side_before_start() {
    let p = Project::new("atomic-saved-worker");
    // Match the exact argv of the saved Test worker, including cache bypass.
    let args = [
        "test",
        "./suite.wasm",
        "--target",
        "./target.wasm",
        "--no-cache",
    ];
    let suite = r#"(module (import "target" "value" (func $value (result i32)))
      (func (export "test_value") (result i32) call $value))"#;
    let target = r#"(module (func (export "value") (result i32) i32.const 1))"#;
    let blocked = "(func $fail unreachable) (start $fail)";
    for (left, right) in [
        (
            suite.replace(
                "(func (export",
                &format!("(memory 1 1 shared) {blocked} (func (export"),
            ),
            target.to_owned(),
        ),
        (
            suite.to_owned(),
            target.replace("(module", &format!("(module (func atomic.fence) {blocked}")),
        ),
    ] {
        for (file, source) in [("suite.wasm", left), ("target.wasm", right)] {
            fs::write(p.0.join(file), wat::parse_str(source).unwrap()).unwrap();
            p.cli(&["check", file], 0);
        }
        let error = p.cli(&args, 2);
        assert!(error.contains("threads must be enabled"), "{error}");
        assert!(
            !error.contains("wasm trap") && !error.contains("PASS"),
            "{error}"
        );
    }
    fs::write(p.0.join("suite.wasm"), wat::parse_str(suite).unwrap()).unwrap();
    fs::write(p.0.join("target.wasm"), wat::parse_str(target).unwrap()).unwrap();
    assert!(p.cli(&args, 0).contains("PASS test_value (1)"));
}
