//! Instrument only an in-memory copy of each guest. One byte per source
//! line lives on a separate page beyond all production memory arenas.
#[path = "common/project.rs"]
mod project;
use anyhow::{ensure, Result};
use project::Project as Scratch;
use std::collections::BTreeSet;
use std::fs;
use wasmparser::Validator;
use wasmtime::{Engine, Linker, Module, Store};
use wasmtime_wasi::p2::pipe::{MemoryInputPipe, MemoryOutputPipe};
use wasmtime_wasi::{p1, FsPerms, I32Exit, WasiCtxBuilder};
use wast::core::{FuncKind, Instruction, MemArg, MemoryKind, ModuleField, ModuleKind};
use wast::parser::{parse, ParseBuffer};
use wast::token::Index;

const SOURCE: &str = include_str!("../bootstrap/compiler.watt");
const PAGE: usize = 65536;

fn instrument(source: &str) -> Result<(Vec<u8>, usize, BTreeSet<usize>)> {
    let mut buffer = ParseBuffer::new(source)?;
    buffer.track_instr_spans(true);
    let wast::Wat::Module(mut module) = parse(&buffer)? else {
        anyhow::bail!("expected a core module")
    };
    let ModuleKind::Text(fields) = &mut module.kind else {
        anyhow::bail!("expected source text")
    };
    let mut base = None;
    for field in fields.iter_mut() {
        if let ModuleField::Memory(memory) = field {
            if let MemoryKind::Normal(ty) = &mut memory.kind {
                base = Some(ty.limits.min as usize * PAGE);
                ty.limits.min += 1;
            }
        }
    }
    let base = base.unwrap();
    let mut lines = BTreeSet::new();
    for field in fields {
        let ModuleField::Func(function) = field else {
            continue;
        };
        let FuncKind::Inline { expression, .. } = &mut function.kind else {
            continue;
        };
        let spans = expression.instr_spans.take().unwrap();
        assert_eq!(spans.len(), expression.instrs.len());
        let mut code = Vec::new();
        for (op, span) in expression.instrs.iter().zip(spans.iter()) {
            // End and Else delimit folded expressions. There is no source
            // operation to run at a closing parenthesis.
            if !matches!(op, Instruction::End(_) | Instruction::Else(_)) {
                let line = span.linecol_in(source).0 + 1;
                assert!(line < PAGE);
                lines.insert(line);
                code.push(Instruction::I32Const((base + line) as i32));
                code.push(Instruction::I32Const(1));
                code.push(Instruction::I32Store8(MemArg {
                    align: 1,
                    offset: 0,
                    memory: Index::Num(0, *span),
                }));
            }
            code.push(op.clone());
        }
        expression.instrs = code.into_boxed_slice();
    }
    let bytes = module.encode()?;
    Validator::new().validate_all(&bytes)?;
    Ok((bytes, base, lines))
}

#[derive(Clone, Copy, PartialEq)]
enum Host {
    Normal,
    CompileWideMemory,
    CompileTypedReference,
    ReturningExit,
    ExpandedCases,
    WriteError,
}

fn compiler_annotation_lines(
    output: &std::path::Path,
    run: &mut impl FnMut(&str, &[&str], i32, Host) -> Result<()>,
) -> Result<()> {
    let build = ["build", "input.watt", "-o", "output.wasm"];
    let plain = r#"(module
      (@custom "name" "\00\02\01N")
      (func $private (export "main") (result i32)
        i32.const 1 (@metadata.code.branch_hint "\01")
        if (result i32) i32.const 42 else i32.const 7 end))"#;
    run(plain, &build, 0, Host::Normal)?;
    let reference = fs::read(output)?;
    // Unknown annotations may contain directives, reserved forms and
    // unbalanced string contents. None can alter the surrounding module.
    let note = r#"(@"λ\0a" (import-source "absent.watt") (@nested "x)" "\ff")
        (@custom "hidden") (@metadata.code.branch_hint "\02") (; (; ) ;) ;)
        ;; @coverage lines >= 999%
      )"#
    .replace('\n', "\r\n");
    let annotated = plain
        .replace("@custom", r#"@"cus\74om" (@name "secret")"#)
        .replace(
            "@metadata.code.branch_hint",
            r#"@"metadata.code.branch_\68int""#,
        )
        .replace("if (result", &format!("{note}if (result"));
    run(&annotated, &build, 0, Host::Normal)?;
    assert_eq!(fs::read(output)?, reference);

    // Before the if, locals occupy one byte, the block and its end three,
    // and the two calls, br_if and return_call two each. Coverage inserts
    // probes, so the hint at offset 12 must follow the actual opcode.
    let cover = ["cover", "input.watt", "-o", "output.wasm"];
    let inline = r#"(module
      (func $predicate (result i32) i32.const 1)
      (func (result i32)
        block
          call $predicate
          br_if 0
          return_call $predicate
        end
        call $predicate
        (@metadata.code.branch_hint "\01") if (result i32)
          i32.const 42 else i32.const 0 end))"#;
    let raw = inline
        .replace(r#"(@metadata.code.branch_hint "\01")"#, "")
        .replacen(
            "(module",
            r#"(module (@custom "metadata.code.branch_hint" (before code) "\01\01\01\0c\01\01")"#,
            1,
        );
    run(inline, &cover, 0, Host::Normal)?;
    let expected = fs::read(output)?;
    run(&raw, &cover, 0, Host::Normal)?;
    assert_eq!(fs::read(output)?, expected);
    run(&raw.replace(r"\0c", r"\0b"), &cover, 2, Host::Normal)?;

    for bad in [
        "(module ( @note))",
        "(module (@))",
        "(module) (@unfinished",
        r#"(module (@note"adjacent"))"#,
        r#"(module (@"\ff"))"#,
        r#"(module (@note "bad\zz"))"#,
        r#"(module (@"cus\74om"))"#,
    ] {
        run(bad, &build, 2, Host::Normal)?;
    }
    Ok(())
}

#[test]
fn compiler_source_lines() -> Result<()> {
    // Extend only the test module, after all production instruction spans.
    let mut source = SOURCE.to_owned();
    source.insert_str(SOURCE.rfind("\n)").unwrap(), CANONICAL_EXPORTS);
    let (bytes, base, lines) = instrument(&source)?;
    let engine = Engine::new(wasmtime::Config::new().consume_fuel(true))?;
    let module = Module::from_binary(&engine, &bytes)?;
    let dir = Scratch::new("coverage");
    let input = dir.0.join("input.watt");
    let output = dir.0.join("output.wasm");
    let mut missing = lines.clone();
    {
        let mut store = Store::new(&engine, WasiCtxBuilder::new().build_p1());
        store.set_fuel(1_000_000_000)?;
        let mut linker = Linker::new(&engine);
        p1::add_to_linker_sync(&mut linker, |ctx| ctx)?;
        let instance = linker.instantiate(&mut store, &module)?;
        compiler_canonical_invariants(&mut store, instance)?;
        compiler_hint_invariants(&mut store, instance)?;
        let memory = instance.get_memory(&mut store, "memory").unwrap();
        missing.retain(|line| memory.data(&store)[base + line] == 0);
    }
    let mut run = |source: &str, args: &[&str], status: i32, host: Host| -> Result<()> {
        fs::write(&input, source)?;
        if output.exists() {
            fs::remove_file(&output)?;
        }
        let layout = args.first() == Some(&"record-layout");
        let plan = args.first() == Some(&"assert-plan");
        let stdout = MemoryOutputPipe::new(65536);
        let mut builder = WasiCtxBuilder::new();
        if layout || plan {
            builder.stdout(stdout.clone());
        }
        builder.arg("compiler.wasm").args(args).preopened_dir(
            &dir.0,
            "/home",
            FsPerms::ReadWrite,
        )?;
        let mut store = Store::new(&engine, builder.build_p1());
        store.set_fuel(1_000_000_000)?;
        let mut linker = Linker::new(&engine);
        p1::add_to_linker_sync(&mut linker, |ctx| ctx)?;
        if host == Host::ReturningExit {
            // A nonconforming host returning from proc_exit must still trap.
            linker.allow_shadowing(true).func_wrap(
                "wasi_snapshot_preview1",
                "proc_exit",
                |_: i32| {},
            )?;
        }
        if host == Host::WriteError {
            linker.allow_shadowing(true).func_wrap(
                "wasi_snapshot_preview1",
                "fd_write",
                |_: i32, _: i32, _: i32, _: i32| 29i32,
            )?;
        }
        let instance = linker.instantiate(&mut store, &module)?;
        if host == Host::ExpandedCases {
            instance
                .get_global(&mut store, "watt_test_cases")
                .unwrap()
                .set(&mut store, wasmtime::Val::I32(4608))?;
        }
        let result = instance
            .get_typed_func::<(), ()>(&mut store, "_start")?
            .call(&mut store, ())
            .map_err(anyhow::Error::from);
        if host == Host::ReturningExit {
            let err = result.unwrap_err();
            assert_eq!(
                err.downcast_ref::<wasmtime::Trap>(),
                Some(&wasmtime::Trap::UnreachableCodeReached)
            );
        } else if status == 0 {
            result?;
            if layout {
                let report: serde_json::Value = serde_json::from_slice(&stdout.contents())?;
                assert_eq!(
                    report["name"],
                    if args[2].trim_start_matches('$') == "Coast" {
                        serde_json::json!("$Coast")
                    } else {
                        serde_json::Value::Null
                    }
                );
                assert!(!output.exists());
            } else if plan {
                assert_eq!(&stdout.contents()[..], b"CD");
                assert!(!output.exists());
            } else {
                if host == Host::CompileWideMemory {
                    use wasmparser::WasmFeatures;
                    Validator::new_with_features(
                        WasmFeatures::WASM2
                            | WasmFeatures::MULTI_MEMORY
                            | WasmFeatures::MEMORY64
                            | WasmFeatures::TAIL_CALL,
                    )
                    .validate_all(&fs::read(&output)?)?;
                } else if host == Host::CompileTypedReference {
                    use wasmparser::WasmFeatures;
                    Validator::new_with_features(
                        WasmFeatures::WASM2
                            | WasmFeatures::MULTI_MEMORY
                            | WasmFeatures::FUNCTION_REFERENCES
                            | WasmFeatures::TAIL_CALL
                            | WasmFeatures::EXTENDED_CONST,
                    )
                    .validate_all(&fs::read(&output)?)?;
                } else {
                    Validator::new().validate_all(&fs::read(&output)?)?;
                }
            }
        } else {
            let err = result.unwrap_err();
            assert_eq!(
                err.downcast_ref::<I32Exit>().map(|e| e.0),
                Some(status),
                "{err:#}"
            );
        }
        if host == Host::WriteError {
            assert!(fs::read(&output)?.is_empty());
        } else if status != 0 {
            ensure!(!output.exists(), "failed compilation wrote output");
        }
        let memory = instance.get_memory(&mut store, "memory").unwrap();
        missing.retain(|line| memory.data(&store)[base + line] == 0);
        Ok(())
    };
    compiler_annotation_lines(&output, &mut run)?;
    let build = ["build", "input.watt", "-o", "output.wasm"];
    // Check both low-byte collisions with vector immediates (0x10c and
    // 0x10d) while recording sites. Never execute the compiled target.
    run(
        include_str!("relaxed-simd/operators.wat.txt"),
        &["mapped", "input.watt", "-o", "output.wasm"],
        0,
        Host::Normal,
    )?;
    // Compile only. Exercise the mapped atomic path and its folded operands
    // without linking shared memory or executing the rendezvous.
    for wat in [
        include_str!("native-thread-pair/pair.wat.txt"),
        "(module (memory (export \"shared\") i32 1 1 shared))",
        "(module (memory $m 1 1 shared) (func atomic.fence
          i32.const 0 i32.atomic.load $m offset=128 align=4 drop))",
        "(module (tag (param (ref func))) (func (result funcref exnref)
          (try_table (catch_ref 0 0)) unreachable))",
    ] {
        run(
            wat,
            &["mapped", "input.watt", "-o", "output.wasm"],
            0,
            Host::Normal,
        )?;
    }
    // A leading ref.func must not refine a block or else-arm input.
    let declared = r#"(module (type $T (func)) (func $f (export "f") (type $T))
        (func (param (ref null $T)) local.get 0 block (param (ref null $T))
          ref.func $f drop call_ref $T end))"#;
    run(declared, &build, 0, Host::CompileTypedReference)?;
    run(
        &declared.replace("(ref null $T)", "funcref"),
        &build,
        2,
        Host::Normal,
    )?;
    for wat in [
        r#"(module (type $T (func)) (func $f (export "f") (type $T))
          (func (param funcref i32) local.get 0 local.get 1 if (param funcref)
            drop else ref.func $f drop call_ref $T end))"#,
        "(module (tag (param funcref)) (func (result (ref func))
          (try_table (catch 0 0)) unreachable))",
        "(module (memory 1 shared))",
        "(module (memory 1 1 shared) (func i32.const 0 i32.atomic.load align=2 drop))",
        "(module (memory 1) (func i32.const 0 i32.const 0 i32.const 0 memory.atomic.wait32 drop))",
    ] {
        run(wat, &build, 2, Host::Normal)?;
    }
    // Exercise byte diagnostics with raw control characters and with
    // decoded control bytes that occur in a missing identifier.
    for bad in [
        "(module\u{b})",
        "(module (memory 1) (data \"\t\"))",
        r#"(module (memory 1) (data "\1z"))"#,
        r#"(module (func call $"a\c2\85\e2\80\a8\e2\80\a9"))"#,
    ] {
        run(bad, &build, 2, Host::Normal)?;
    }
    // The full path fits the source. Its rendered name may still exceed
    // the editor's limit, in which case the diagnostic keeps the location.
    for prefix in [String::new(), "./".repeat(452)] {
        let absent = format!(r#"(module (import-source "{prefix}absent.watt" "f" (func)))"#);
        run(&absent, &build, 2, Host::Normal)?;
    }
    run(
        include_str!("assert-scalars.wat.txt"),
        &build,
        0,
        Host::Normal,
    )?;
    run(
        r#"(module
          (distinct $Count i32)
          (record $Coast (size 512) (field $bores i64 offset=472))
          (assert (i32.eq (sizeof $Coast) (i32.const 512)))
          (assert (i32.eq (alignof $Coast) (i32.const 8)))
          (assert (i32.eq (offsetof $Coast $bores) (i32.const 472)))
          (assert (unwrap $Count (select (wrap $Count (i32.const 0)) (wrap $Count (i32.const 1)) (i32.const 0)))))"#,
        &build,
        0,
        Host::Normal,
    )?;
    run(
        r#"(module
          (runtime-assertions off)
          (distinct $Count i32)
          (record $Coast (field $id i32))
          (global $n i32 (i32.const 1))
          (func (param $v i32)
            (assert (select (global.get $n) (local.get $v) (i32.const 1)))
            (assert (i32.add (local.get $v) (offsetof $Coast $id)))
            (assert (unwrap $Count (wrap $Count (local.get $v))))))"#,
        &build,
        0,
        Host::Normal,
    )?;
    run(
        "(module (runtime-assertions on) (func (param i32) (assert (local.get 0))))",
        &build,
        0,
        Host::Normal,
    )?;
    for (policy, expression) in [
        ("off", "(call 0)"),
        ("off", "(i32.div_s (i32.const 1) (local.get 0))"),
        ("off", "(i64.extend_i32_s (local.get 0))"),
        ("off", "(i32.add (local.get (nop)) (local.get 0))"),
        ("off", "(i32.add (local.get 0) nop)"),
        ("off", "(i32.add (local.get 0) (offsetof $R (nop)))"),
        ("off", "(i32.add (local.get 0) (wrap (nop) (local.get 0)))"),
        ("invalid", "(local.get 0)"),
        ("off) (runtime-assertions on", "(local.get 0)"),
    ] {
        run(
            &format!("(module (record $R (field $id i32)) (runtime-assertions {policy}) (func (param i32) (assert {expression})))"),
            &build,
            2,
            Host::Normal,
        )?;
    }
    for expression in [
        "(i32.const 0)",
        "(local.get 0)",
        "(i64.const 1)",
        "(i32.div_s (i32.const -2147483648) (i32.const -1))",
        "(i64.eqz (i64.div_u (i64.const 1) (i64.const 0)))",
        "(i32.trunc_f64_s (f64.const nan))",
    ] {
        run(
            &format!("(module (assert {expression}))"),
            &build,
            2,
            Host::Normal,
        )?;
    }
    run(
        "(module (assert (i32.const 1)) (assert (local.get 0)))",
        &["assert-plan", "input.watt"],
        0,
        Host::Normal,
    )?;
    run(
        r#"(module
          (distinct $Count i32)
          (record $Coast (field $id i32))
          (func (param $x i32)
            (assert (alignof $Coast))
            (assert (unwrap $Count (wrap $Count (i32.const 1))))
            (assert (i32.add (local.get $x) (i32.const 1))))
          (func (assert (unreachable))))"#,
        &build,
        0,
        Host::Normal,
    )?;
    for expression in [
        "1",
        "(wrap)",
        "(unknown.operator)",
        "(call $missing)",
        "(i64.const 1)",
    ] {
        run(
            &format!("(module (func (assert {expression})))"),
            &build,
            2,
            Host::Normal,
        )?;
    }
    let record = "(module (record $Coast (size 512) (field $year i32 offset=0) (field $bores (readonly i64) offset=472)))";
    run(
        record,
        &["record-layout", "input.watt", "Coast"],
        0,
        Host::Normal,
    )?;
    run(
        record,
        &["record-layout", "input.watt", "Other"],
        0,
        Host::Normal,
    )?;
    run(
        record,
        &["record-layout", "input.watt", "$Coast"],
        0,
        Host::Normal,
    )?;
    run(
        "(interface $Layout) (test-suite $Checks (target $Layout))",
        &["record-layout", "input.watt", "CoastAbsent"],
        0,
        Host::Normal,
    )?;
    run(record, &["record-layout", "input.watt"], 2, Host::Normal)?;
    let tests = ["test", "--emit-wasm", "input.watt", "-o", "output.wasm"];
    let bench = ["bench", "--emit-wasm", "input.watt", "-o", "output.wasm"];
    let square = include_str!("../examples/measure/square.watt");
    let suite = include_str!("../examples/measure/square-bench.watt");
    // Unused members stay scalar, even when a benchmark can measure vectors.
    for (example, command) in [
        (include_str!("../examples/agent/checks.watt"), &tests),
        (suite, &bench),
    ] {
        for signature in ["(param i32 v128)", "(result v128)"] {
            let bad = example.replacen(
                "(interface $Math",
                &format!("(interface $Math (func $extra {signature})"),
                1,
            );
            assert_ne!(example, bad);
            run(&bad, command, 2, Host::Normal)?;
        }
    }

    compiler_canonical_lines(&dir, &mut run)?;
    compiler_gc_lines(&dir, &mut run)?;
    compiler_benchmark_lines(&dir, &mut run)?;
    run(square, &bench, 0, Host::Normal)?;
    let external = [
        "bench",
        "--emit-wasm",
        "target.wasm",
        "-o",
        "output.wasm",
        "--suite",
        "input.watt",
    ];
    run(suite, &external, 0, Host::Normal)?;
    run(square, &external, 2, Host::Normal)?;
    run(
        square,
        &[
            "bench",
            "--emit-wasm",
            "input.watt",
            "-o",
            "output.wasm",
            "--module",
            "target.wasm",
        ],
        2,
        Host::Normal,
    )?;
    run(suite, &bench, 0, Host::Normal)?;
    run(
        suite,
        &["check", "input.watt", "-o", "output.wasm"],
        0,
        Host::Normal,
    )?;
    run(
        r#"(module (func (export "\01\09\0a\22") (param i32) (result i32)
      (benchmark "£\\" (range -2 5) (args 0xffff_ffff)) local.get 0))"#,
        &bench,
        0,
        Host::Normal,
    )?;
    run("(module)", &bench, 2, Host::Normal)?;
    run(SOURCE, &build, 0, Host::Normal)?;
    run(
        r#"(module (func (param $"a\20)" i32) local.get $"a )" drop))"#,
        &build,
        0,
        Host::Normal,
    )?;
    for invalid in [r#"$"""#, r#"$"\ff""#, r#"$"abc"extra"#, r#"$x"y""#] {
        run(
            &format!("(module (func (param {invalid} i32)))"),
            &build,
            2,
            Host::Normal,
        )?;
    }
    run(
        "(module (func (param i32) block local.get 0 br_table 0 0 end))",
        &["mapped", "input.watt", "-o", "output.wasm"],
        0,
        Host::Normal,
    )?;
    run(
        include_str!("../examples/types/generics.watt"),
        &["mapped", "input.watt", "-o", "output.wasm"],
        0,
        Host::Normal,
    )?;
    let cover = ["cover", "input.watt", "-o", "output.wasm"];
    run(
        &format!(
            r#"(module (func (export "__watt{}_reserved") nop))"#,
            "x".repeat(4097)
        ),
        &cover,
        0,
        Host::Normal,
    )?;
    run("(module (memory 1))", &cover, 2, Host::Normal)?;
    run(
        r#"(module (func (export "__wattx_coverage_3") (export "__watt_any")
        (export "__watty") (export "__watt") (export "a")
        (block (br_table 0 (i32.const 0)))))"#,
        &cover,
        0,
        Host::Normal,
    )?;
    run(
        include_str!("../examples/types/branches.watt"),
        &cover,
        0,
        Host::Normal,
    )?;
    let numbers = include_str!("../examples/contracts/numbers.watt");
    let with_report = [tests.as_slice(), &["--report", "numbers.json"]].concat();
    run(numbers, &with_report, 0, Host::Normal)?;
    run(
        &numbers.replace("integer-divide-by-zero", "unknown"),
        &tests,
        2,
        Host::Normal,
    )?;
    run(
        &numbers.replace("$zero", "$negative"),
        &tests,
        2,
        Host::Normal,
    )?;
    run(
        &numbers.replace("nan:0x400001", "nope"),
        &tests,
        2,
        Host::Normal,
    )?;
    run(
        &numbers.replace("$negative", "$name#%@"),
        &tests,
        0,
        Host::Normal,
    )?;
    run(
        &numbers.replace("$negative", &("$".to_owned() + &"a".repeat(504))),
        &tests,
        2,
        Host::Normal,
    )?;
    let named = r#"(interface $A (func $div (param i32 i32) (result i32)))
        (test-suite $T (target $A)
          (test $div $zero (args 8 0) (expect (trap integer-divide-by-zero)))
          (test $div (args 1 1) (expect 1)))"#;
    let combined_numbers = [with_report.as_slice(), &["--suite", "named.watt"]].concat();
    for (spec, status) in [
        (named.to_owned(), 0),
        (named.replace("8 0", "7 0"), 2),
        (
            named.replace("integer-divide-by-zero", "integer-overflow"),
            2,
        ),
        (named.replace("(trap integer-divide-by-zero)", "0"), 2),
    ] {
        fs::write(dir.0.join("named.watt"), spec)?;
        run(numbers, &combined_numbers, status, Host::Normal)?;
    }
    let external = include_str!("../examples/agent/checks.watt");
    let check = ["check", "input.watt", "-o", "output.wasm"];
    run(external, &check, 0, Host::Normal)?;
    run("(module)", &check, 0, Host::Normal)?;
    run(external, &tests, 0, Host::Normal)?;
    run(external, &build, 2, Host::Normal)?;
    let module = r#"(module (func (export "add") (param i32 i32) (result i32)
        (test (args 4 5) (expect 9))
        (test (args -1 1) (expect 0))
        local.get 0 local.get 1 i32.add))"#;
    let mut combined = tests.to_vec();
    combined.extend([
        "--module",
        "added.wasm",
        "--report",
        "added.json",
        "--suite",
        "checks.watt",
    ]);
    let extra = dir.0.join("checks.watt");
    fs::write(&extra, external)?;
    run(module, &combined, 0, Host::Normal)?;
    let log: serde_json::Value = serde_json::from_slice(&fs::read(dir.0.join("added.json"))?)?;
    assert_eq!(log["tests"].as_array().unwrap().len(), 3);
    assert_eq!(log["tests"][2]["file"], "checks.watt");
    run(&module.replacen("add", "a@dd", 1), &tests, 0, Host::Normal)?;
    run(&module.replace("4 5", "-1 1"), &combined, 2, Host::Normal)?;
    run(
        &module.replace("expect 0", "expect 1"),
        &combined,
        2,
        Host::Normal,
    )?;
    run(external, &combined, 2, Host::Normal)?;
    run(
        module,
        &[tests.as_slice(), &["--suite", "checks.watt"]].concat(),
        0,
        Host::Normal,
    )?;
    run(
        module,
        &[
            tests.as_slice(),
            &["--module", "m", "--report", "r", "--bad", "x"],
        ]
        .concat(),
        2,
        Host::Normal,
    )?;
    fs::write(&extra, external.replace("param i32 i32", "param i64 i32"))?;
    run(module, &combined, 2, Host::Normal)?;
    for interface in ["", "(func $add (param i32 i32) (result i32))"] {
        fs::write(
            &extra,
            format!("(interface $I {interface}) (test-suite $T (target $I))"),
        )?;
        run(module, &combined, 0, Host::Normal)?;
        run("(module)", &combined, 2, Host::Normal)?;
    }
    // Exceed the production namespace size in the separate suite. The
    // external case must resolve after the inline table has grown.
    let mut large = String::from(r#"(module (func (export "id") (param i32) (result i32)"#);
    for n in 0..4100 {
        large.push_str(&format!("(test $t{n} (args {n}) (expect {n}))"));
    }
    large.push_str("local.get 0))");
    fs::write(
        &extra,
        r#"(interface $I (func $id (param i32) (result i32)))
        (test-suite $T (target $I) (test $id (args -1) (expect -1)))"#,
    )?;
    run(
        &large,
        &[tests.as_slice(), &["--suite", "checks.watt"]].concat(),
        0,
        Host::ExpandedCases,
    )?;
    fs::write(&extra, "(module)")?;
    run(module, &combined, 2, Host::Normal)?;
    // Distinct cases exercise hash probing and both sides of the runner limit.
    let mut many = String::from(r#"(module (func (export "f") (param i32) (result i32)"#);
    for n in 0..1024 {
        many.push_str(&format!("(test (args {n}) (expect {n}))"));
    }
    run(&format!("{many} local.get 0))"), &tests, 0, Host::Normal)?;
    run(
        &format!("{many} (test (args -1) (expect -1)) local.get 0))"),
        &tests,
        2,
        Host::Normal,
    )?;
    run(
        &format!("{many} (test (args -1) (expect -1)) local.get 0))"),
        &tests,
        0,
        Host::ExpandedCases,
    )?;
    run(
        external,
        &[
            "test",
            "--emit-wasm",
            "input.watt",
            "-o",
            "output.wasm",
            "--module",
            "prod.wasm",
        ],
        2,
        Host::Normal,
    )?;
    let policy = " \t;;\u{a0}@coverage\u{2009}lines >=\u{3000}100%\r\n";
    run(&format!("{policy}{external}"), &tests, 0, Host::Normal)?;
    let clamp = include_str!("../examples/contracts/clamp.watt");
    run(
        clamp,
        &["target", "input.watt", "-o", "output.wasm"],
        0,
        Host::Normal,
    )?;
    run(
        clamp,
        &[
            "test",
            "--emit-wasm",
            "input.watt",
            "-o",
            "output.wasm",
            "--report",
            "tests.json",
        ],
        0,
        Host::Normal,
    )?;
    run(
        &format!(";; @coveragelines\n{clamp}"),
        &cover,
        0,
        Host::Normal,
    )?;
    for malformed in [
        external.replace("$Independent", "$"),
        external.replace("target $Math", "target $Other"),
        external.replace("test $add", "test $missing"),
        external.replace("test $add", "test 0"),
        external.replace("(args 2 3)", "(args 2)"),
        external.replace("(expect 5)", "(trap)"),
        external.replace("(func $add", "(func $add) (func $add"),
        "(interface $I (func $f)) (test-suite $T (target $I))".into(),
        format!("{external}(module)"),
        format!(";;  @coverage lines >= 101%\n{external}"),
        format!(";; @coverage\n{external}"),
        format!("{external}\n;; @coverage"),
        format!(";; @coverage lines >= 1%\n;; @coverage lines >= 2%\n{external}"),
        format!("(module) ;; @coverage lines >= 3%\n{external}"),
        include_str!("../examples/contracts/percentage-tests.watt").to_string(),
        external.replace("$add", &format!("${}", "a".repeat(507))),
        external.replace(
            "(test $add (args 2 3) (expect 5))",
            &"(test $add (args 2 3) (expect 5))".repeat(1024),
        ),
    ] {
        run(&malformed, &tests, 2, Host::Normal)?;
    }
    for source in [
        include_str!("../examples/types/identity.watt"),
        include_str!("../examples/types/branches.watt"),
        include_str!("../examples/types/interfaces.watt"),
        include_str!("../examples/types/generics.watt"),
        include_str!("../examples/types/points.watt"),
        include_str!("../examples/types/records.watt"),
        include_str!("../examples/types/immutable.watt"),
    ] {
        run(source, &build, 0, Host::Normal)?;
        run(source, &cover, 0, Host::Normal)?;
    }
    fs::write(
        dir.0.join("interfaces.watt"),
        include_str!("../examples/types/interfaces.watt"),
    )?;
    run(
        include_str!("../examples/types/link.watt"),
        &build,
        0,
        Host::Normal,
    )?;
    run(
        include_str!("../examples/types/generics.watt"),
        &[
            "test",
            "--emit-wasm",
            "input.watt",
            "-o",
            "output.wasm",
            "--report",
            "generic.json",
        ],
        0,
        Host::Normal,
    )?;
    for line in include_str!("types-invalid.txt").lines() {
        let (_, source) = line.split_once(' ').unwrap();
        run(source, &build, 2, Host::Normal).unwrap_or_else(|e| panic!("{source}: {e:#}"));
    }
    for fields in ["(field $x i64)", "(size 16) (field $x i64 offset=8)"] {
        run(
            &format!(
                "(module (record $R {fields}) (memory 1)
          (func (param $addr i32) (param $value i64) (result i64)
            (i64.store offset=(offsetof $R $x) (local.get $addr) (local.get $value))
            (i64.load offset=(offsetof $R $x) align=1 (local.get $addr))))"
            ),
            &build,
            0,
            Host::Normal,
        )?;
    }
    fs::write(
        dir.0.join("library.watt"),
        include_str!("../examples/compat/library.watt"),
    )?;
    fs::write(
        dir.0.join("reexport.watt"),
        include_str!("../examples/compat/reexport.watt"),
    )?;
    for wat in [
        include_str!("../examples/compat/dispatch.wat"),
        include_str!("../examples/compat/control.wat"),
        include_str!("../examples/compat/multivalue.wat"),
        include_str!("tail-calls.watt.txt"),
        include_str!("../examples/compat/native.wat"),
        include_str!("../examples/compat/segments.wat"),
        include_str!("multi-memory/pair.wat.txt"),
        include_str!("multi-memory/vectors.wat.txt"),
        include_str!("multi-memory/imported.wat.txt"),
        include_str!("multi-memory/accounting/aliases.wat.txt"),
        include_str!("extended-const.wat.txt"),
        include_str!("extended-const-closed.wat.txt"),
        include_str!("../examples/compat/text.wat"),
        r#"(module (memory $m 1) (data $d "*") (func i32.const 0 i32.const 0 i32.const 1 memory.init $m $d memory.size $m drop))"#,
        r#"(module (memory 1) (data (i32.const 0) "\u{1_f355}"))"#,
        include_str!("../examples/compat/bulk.wat"),
        include_str!("../examples/compat/numeric.wat"),
        include_str!("../examples/compat/floats.wat"),
        "(module (func (result f64) f64.const -1e-1101))",
    ] {
        run(wat, &build, 0, Host::Normal)?;
    }
    // Explicit memory zero keeps the short encoding for data and accesses.
    run(
        include_str!("multi-memory/scalar.wat.txt"),
        &build,
        0,
        Host::Normal,
    )?;
    let implicit = fs::read(&output)?;
    run(
        include_str!("multi-memory/zero.wat.txt"),
        &build,
        0,
        Host::Normal,
    )?;
    assert_eq!(fs::read(&output)?, implicit);
    // The existing record example needs storage in memory zero. A second
    // declaration can neither shrink that bound nor supply missing pages.
    for (first, second, status) in [(1, 0, 0), (0, 1, 2)] {
        let records = include_str!("../examples/types/records.watt").replace(
            r#"(memory (export "memory") 1)"#,
            &format!(r#"(memory (export "memory") {first}) (memory {second})"#),
        );
        run(&records, &build, status, Host::Normal)?;
    }
    // Keep distinct type ID 123 available alongside the core vector type.
    let distinct = (1..=122)
        .map(|i| format!("(distinct $D{i} i64)"))
        .collect::<String>();
    run(
        &format!("(module {distinct} (func (param $D122 v128) (result $D122 v128) local.get 0 local.get 1))"),
        &build, 0, Host::Normal,
    )?;
    run(
        "(module (func (result v128) v128.const i32x4 0 0 0 0))",
        &build,
        0,
        Host::Normal,
    )?;
    run(
        r#"(module
        (memory $m 1)
        (global v128 v128.const i8x16 -128 255 0 1 2 3 4 5 6 7 8 9 10 11 12 13)
        (global v128 (v128.const i16x8 -32768 65535 1 2 3 4 5 6))
        (func (result i32)
          (v128.store $m offset=128 align=1 (i32.const 0)
            (v128.bitselect (v128.const f32x4 -0 nan:0x42 2 3)
              (v128.const f64x2 1.5 -inf) (v128.const i64x2 0 -1)))
          (i64x2.splat (i64.const 42)) drop
          (f32x4.splat (f32.const 0)) drop
          (f64x2.splat (f64.const 0)) drop
          (i8x16.shuffle 31 30 29 28 27 26 25 24 7 6 5 4 3 2 1 0
            (v128.load8_lane 0 15 (i32.const 0) (global.get 0))
            (v128.load16_lane $m offset=128 align=1 7 (i32.const 0) (global.get 1)))
          i32x4.extract_lane 1))"#,
        &["mapped", "input.watt", "-o", "output.wasm"],
        0,
        Host::Normal,
    )?;
    for text in [
        include_str!("multi-memory/bad-zero.wat.txt"),
        include_str!("multi-memory/bad-index.wat.txt"),
        include_str!("multi-memory/bad-source.wat.txt"),
        include_str!("multi-memory/bad-destination.wat.txt"),
        include_str!("multi-memory/bad-segment.wat.txt"),
        include_str!("multi-memory/bad-import.wat.txt"),
        include_str!("multi-memory/bad-align.wat.txt"),
        include_str!("multi-memory/bad-lane.wat.txt"),
        "(module (func $v (param v128)) (func i32.const 0 call $v))",
        "(module (func $v (param i32)) (func v128.const i64x2 0 0 call $v))",
        "(module (func (result v128) (v128.const i32x4 0 0 0 0 1)))",
        "(module (global v128 (i32.const 0)))",
        "(module (func (result v128) (v128.const bad 0)))",
    ] {
        run(text, &build, 2, Host::Normal)?;
    }
    for wat in include_str!("compat-invalid.txt")
        .lines()
        .chain(include_str!("extended-const-invalid.txt").lines())
    {
        run(wat, &build, 2, Host::Normal).unwrap_or_else(|e| panic!("{wat}: {e:#}"));
    }
    // Memory64 compilation is separate from the ordinary runtime profile.
    for wat in [
        "(module (memory i64 1))",
        "(module (memory i64 0 281474976710656))",
        include_str!("memory64/access.wat.txt"),
        include_str!("memory64/mixed.wat.txt"),
        include_str!("memory64/table64-mixed.wat.txt"),
        include_str!("memory64/table64.wat.txt"),
        "(module (table i64 10000000 0xffff_ffff_ffff_ffff funcref))",
        "(module (memory 1) (memory $wide i64 1) (func (result v128) (v128.load $wide offset=18446744073709551615 (i64.const 0))))",
    ] {
        run(wat, &build, 0, Host::CompileWideMemory)?;
    }
    for wat in include_str!("memory64/invalid.txt")
        .lines()
        .chain(include_str!("memory64/table64-invalid.txt").lines())
        .filter(|line| !line.is_empty() && !line.starts_with(";;"))
    {
        run(wat, &build, 2, Host::Normal)?;
    }
    // wasmparser validates the output. The pinned host runs only the compiler.
    for wat in [
        include_str!("exceptions.wat.txt"),
        include_str!("exceptions-indices.wat.txt"),
        include_str!("exceptions-metadata.wat.txt"),
        r#"(module (import "x" "t" (tag)) (@custom "a" (after type)))"#,
        "(module (table exnref (elem (ref.null exn))))",
        r#"(module (import "x" "t" (tag $t)) (func try_table (catch $t 0) throw 0 end))"#,
    ] {
        run(
            wat,
            &["mapped", "input.watt", "-o", "output.wasm"],
            0,
            Host::Normal,
        )?;
    }
    for wat in [
        "(module (func $take (param exnref)) (func ref.null func call $take))",
        "(module (func $take (param i32)) (func ref.null exn call $take))",
        r#"(module (import "x" "t" (tag)) (@custom "a" (after tag)))"#,
        "(module (tag (result i32)))",
        "(module (tag (param i64)) (func i32.const 0 throw 0))",
        "(module (func (throw_ref (ref.null extern))))",
        "(module (func (try_table (catch_all 1))))",
        "(module (func (try_table (catch_all_ref 0))))",
        "(module (func try nop end))",
    ] {
        run(wat, &build, 2, Host::Normal)?;
    }
    // The guest emits one type per tag plus the function type. The block
    // index is 64 even before linking, so its signed LEB takes two bytes.
    // The if starts after locals (1), block (3), two constants (4) and end.
    let wide_tag_types = format!(
        r#"(module {} (@custom "metadata.code.branch_hint" (after tag) "\01\00\01\09\01\01")
          (func block (result i32 i32) i32.const 0 i32.const 1 end if end drop))"#,
        "(tag)".repeat(63)
    );
    run(&wide_tag_types, &build, 0, Host::Normal)?;
    // A linked provider's export can be the sole declaration authorizing
    // ref.func. It disappears on linking, but must never become entry elem 0.
    fs::write(
        dir.0.join("provider.watt"),
        r#"(module (func $f (export "f"))
          (func (export "get") (result funcref) ref.func $f))"#,
    )?;
    for wat in [
        include_str!("references/dispatch.wat"),
        include_str!("references/extern.wat"),
        include_str!("references/imports.wat"),
        include_str!("references/inline.wat"),
        include_str!("references/transfer.wat"),
        "(module (table externref (elem (ref.null extern))) (elem declare funcref (item ref.null func)))",
        "(module (table 1 funcref) (elem (i32.const 0) 0) (func))",
        r#"(module (import-source "provider.watt" "get" (type $T (func (result funcref)))))"#,
        r#"(module (import-source "provider.watt" "get" (func $get (result funcref)))
          (table 1 externref) (elem $empty externref (ref.null extern))
          (func i32.const 0 i32.const 0 i32.const 1 table.init $empty call $get drop))"#,
    ] {
        run(wat, &["mapped", "input.watt", "-o", "output.wasm"], 0, Host::Normal)?;
    }
    for wat in include_str!("typed-references/ordinary.txt")
        .lines()
        .chain([
        include_str!("typed-references/calls.wat.txt"),
        "(module (type $T (func)) (table 1 funcref) (elem (i32.const 0) funcref (ref.null $T)))",
        r#"(module (type $T (func)) (func
              block $f (result funcref) block $e (result externref) block $t (result (ref null $T))
                unreachable br_table $e $f $t
              end drop unreachable end drop unreachable end drop))"#,
        include_str!("typed-references/branches.wat.txt"),
        include_str!("typed-references/profile.wat.txt"),
        // Exercise the same definite assignment, widening and multi-target
        // paths as the C1/C3 execution tests with the compiler probes on.
        r#"(module (type $T (func (result i32)))
              (type $Maker (func (result (ref $T))))
              (func $answer (type $T) i32.const 42)
              (func $make (type $Maker) ref.func $answer)
              (elem declare func $answer $make)
              (func (result (ref null $T)) return_call $make)
              (func (result i32) (local $r (ref $T))
                block (result i32)
                  ref.func $answer local.set $r local.get $r call_ref $T
                end)
              (func (param $which i32) (result i32)
                block $outer (result i32 (ref null $T))
                  block $inner (result i32 (ref $T))
                    i32.const 5 ref.func $answer local.get $which br_table $inner $outer
                  end
                end call_ref $T i32.add))"#,
        r#"(module (type $T (func (result i32)))
              (type $Echo (func (param (ref extern)) (result (ref extern))))
              (global $f (ref func) (ref.func $answer))
              (global $nullable (ref null func) (ref.null func))
              (func $answer (type $T) i32.const 42)
              (func $echo (type $Echo) local.get 0)
              (elem declare func $echo)
              (func (result (ref func)) global.get $f)
              (func (param externref) (result (ref extern))
                local.get 0 ref.as_non_null ref.func $echo call_ref $Echo))"#,
    ]) {
        run(
            wat,
            &["mapped", "input.watt", "-o", "output.wasm"],
            0,
            Host::CompileTypedReference,
        )?;
    }
    // These GC and relaxed SIMD cases are denied at the execution boundary.
    // The guest must still emit valid modules for offline consumers.
    for wat in include_str!("references/disabled.txt").lines() {
        run(wat, &build, 0, Host::Normal).unwrap_or_else(|e| panic!("{wat}: {e:#}"));
    }
    for wat in include_str!("references/invalid.txt")
        .lines()
        .chain(include_str!("typed-references/invalid.txt").lines())
        .chain(include_str!("typed-references/invalid-branches.txt").lines())
        .chain([
            // Exercise the named direct argument diagnostic, including
            // the expected and the actual non-null reference families.
            "(module (func $take (param (ref func))) (func (param (ref extern)) local.get 0 call $take))",
            "(module (func $take (param (ref exn))) (func i32.const 0 call $take))",
            "(module (func block $o (result i64) block $i (result i32) unreachable br_table $i $o end drop unreachable end drop))",
            "(module (type $T (func)) (func block $o (result externref (ref null $T)) block $i (result funcref (ref null $T)) unreachable br_table $i $o end drop drop unreachable end drop drop))",
            "(module (type $T (func)) (func (local (ref $T)) local.get 0 drop))",
            r#"(module (type $T (func)) (func $f (type $T))
              (elem declare func $f)
              (func (local (ref $T))
                block ref.func $f local.set 0 end local.get 0 drop))"#,
            "(module (func (param (ref extern)) (result (ref func)) local.get 0))",
            "(module (func (param (ref func)) (result (ref exn)) local.get 0))",
            r#"(module (type $T (func)) (func (param (ref null $T))
              block $o (result (ref null $T)) block $i (result (ref $T))
                local.get 0 i32.const 0 br_table $o $i
              end end drop))"#,
            "(module (func (param funcref)) (func ref.null extern call 0))",
            "(module (func (param externref)) (func ref.null func call 0))",
            r#"(module (import-source "provider.watt" "get" (func $get (result funcref)))
              (func ref.func $get drop))"#,
            r#"(module (import-source "provider.watt" "get" (func $a (result funcref)))
              (import-source "provider.watt" "get" (func $b (result funcref)))
              (export "a" (func $a)) (func ref.func $b drop))"#,
        ])
    {
        run(wat, &build, 2, Host::Normal).unwrap_or_else(|e| panic!("{wat}: {e:#}"));
    }
    for src in [
        include_str!("../examples/compat/type-only.watt"),
        include_str!("../examples/compat/aliases.watt"),
        include_str!("../examples/compat/bindings.watt"),
        include_str!("../examples/bytes.watt"),
        include_str!("../examples/square/square.watt"),
        r#"(module (; (;nested;) ;)
            (func (export "wide#%") (param i64) (result i64)
              (test (args 0xffff_ffff_ffff_ffff) (expect -1))
              (test (args 0) (expect 0)) local.get 0))"#,
    ] {
        run(src, &build, 0, Host::Normal)?;
        run(src, &tests, 0, Host::Normal)?;
    }
    run(
        r#"(module (memory 1) (data (i32.const 0) "\n\r\t\"\\")
        (func (result i32) (block (br 0)) i32.const 42))"#,
        &build,
        0,
        Host::Normal,
    )?;
    run(
        "(module)",
        &["build", "/home/input.watt", "-o", "/home/output.wasm"],
        0,
        Host::Normal,
    )?;
    run("(module)", &[], 2, Host::ReturningExit)?;
    run("(module (invalid))", &build, 2, Host::ReturningExit)?;
    run("(module (func (result invalid)))", &build, 2, Host::Normal)?;
    for input in [
        "(module (distinct $T i32) (func $f (param $T)) (func i32.const 1 call $f))",
        "(module (memory 1) (record $R (field $x i32)) (func $f (param i32)) (func (with-object $r $R 64 4 (call $f (readonly $R (object.at $r 0))))))",
    ] {
        run(input, &build, 2, Host::Normal)?;
    }
    run("(module (func unknown))", &build, 2, Host::Normal)?;
    run(
        r#"(module (func global.get $"missing\0aname" drop))"#,
        &build,
        2,
        Host::Normal,
    )?;
    run(
        "(module (func (result f32) f64.const 0))",
        &build,
        2,
        Host::Normal,
    )?;
    run("(module)", &tests, 2, Host::Normal)?;
    run("(module)", &build, 2, Host::WriteError)?;
    run(
        "(module)",
        &["build", "input.watt", "-x", "output.wasm"],
        2,
        Host::Normal,
    )?;
    run(
        r#"(module (func (export "f")) (func (export "f")))"#,
        &build,
        2,
        Host::Normal,
    )?;
    // Shift the first newline through every byte lane. A multibyte
    // comment on the case line counts as scalars, while spans use bytes.
    for pad in 0..8 {
        let prefix = format!(
            "(module{}\n(func (export \"id\") (result i32) (;ä🙂;) ",
            " ".repeat(pad)
        );
        let case = "(test (args) (expect 7))";
        let args = [&tests[..], &["--cases", "positions.json"]].concat();
        run(
            &format!("{prefix}{case} i32.const 7))"),
            &args,
            0,
            Host::Normal,
        )?;
        let rows: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.0.join("positions.json"))?)?;
        let span = &rows[0]["span"];
        assert_eq!(span["line"], 2);
        assert_eq!(
            span["column"],
            prefix.lines().last().unwrap().chars().count() + 1
        );
        assert_eq!(span["start"], prefix.len());
        assert_eq!(span["end"], prefix.len() + case.len());
    }
    // Cross multiple pages after the report moves. Check the digest
    // placeholder was relocated too, without overwriting coverage probes.
    let mut wide = String::from(r#"(module (func (export "id") (param i32) (result i32)"#);
    for id in 0..800 {
        wide.push_str(&format!(
            "(test ${id}_{} (args 1) (expect 1))",
            "x".repeat(145)
        ));
    }
    wide.push_str(" local.get 0))");
    run(&wide, &with_report, 0, Host::Normal)?;
    let raw = fs::read(dir.0.join("numbers.json"))?;
    assert!(raw.len() > 5 * PAGE);
    let wide_report: serde_json::Value = serde_json::from_slice(&raw)?;
    assert_eq!(wide_report["tests"].as_array().unwrap().len(), 800);
    use sha2::{Digest, Sha256};
    assert_eq!(
        wide_report["suite_sha256"],
        format!("{:x}", Sha256::digest(fs::read(&output)?))
    );
    // A data section still owns exactly its own arena.
    let full = format!(
        r#"(module (memory 6) (data (i32.const 0) "{}"))"#,
        "x".repeat(262144)
    );
    run(&full, &build, 2, Host::Normal)?;
    let report_source = include_str!("../examples/compat/report.watt");
    for (flag, name, status) in [
        ("--bad", "out.json", 2),
        ("--cases", "input.watt", 2),
        ("--cases", "cases.json", 0),
        ("--report", "input.watt", 2),
        ("--report", "out.json", 0),
    ] {
        run(
            report_source,
            &[
                "test",
                "--emit-wasm",
                "input.watt",
                "-o",
                "output.wasm",
                flag,
                name,
            ],
            status,
            Host::Normal,
        )?;
    }
    let json: serde_json::Value = serde_json::from_slice(&fs::read(dir.0.join("out.json"))?)?;
    let cases: serde_json::Value = serde_json::from_slice(&fs::read(dir.0.join("cases.json"))?)?;
    assert_eq!(cases, json["tests"]);
    assert_eq!(json["tests"][0]["args"][0], i64::MIN);
    assert_eq!(json["tests"][1]["expect"], i64::MAX);
    let suite = fs::read(&output)?;
    let expected_report = fs::read(dir.0.join("out.json"))?;
    run(report_source, &build, 0, Host::Normal)?;
    let binary = fs::read(&output)?;
    for (options, status) in [
        (vec!["--module", "input.watt"], 2),
        (vec!["--module", "output.wasm"], 2),
        (
            vec!["--module", "paired.wasm", "--report", "paired.wasm"],
            2,
        ),
        (vec!["--report", "paired.json", "--report", "more.json"], 2),
        (vec!["--module", "paired.wasm", "--module", "more.wasm"], 2),
        (vec!["--module", "paired.wasm"], 0),
        (
            vec!["--module", "paired.wasm", "--report", "paired.json"],
            0,
        ),
    ] {
        let mut args = tests.to_vec();
        args.extend(options);
        run(report_source, &args, status, Host::Normal)?;
        if status == 0 {
            assert_eq!(fs::read(&output)?, suite);
            assert_eq!(fs::read(dir.0.join("paired.wasm"))?, binary);
        } else {
            assert!(!dir.0.join("paired.wasm").exists());
        }
    }
    assert_eq!(fs::read(dir.0.join("paired.json"))?, expected_report);
    let cases = "(test (args) (expect 1))".repeat(10);
    let ten = format!(r#"(module (func (export "f") (result i32) {cases} i32.const 1))"#);
    run(&ten, &tests, 2, Host::Normal)?;
    let distinct = (1..=10)
        .map(|i| format!("(test (args {i}) (expect 1))"))
        .collect::<String>();
    let ten =
        format!(r#"(module (func (export "f") (param i32) (result i32) {distinct} i32.const 1))"#);
    run(&ten, &tests, 0, Host::Normal)?;
    let suite = Module::from_binary(&engine, &fs::read(&output)?)?;
    assert!(suite.get_export("test_f#10").is_some());
    for name in [
        "missing",
        "/other/input.watt",
        "../input.watt",
        "./input.watt",
        "input.watt/",
        "input.watt",
    ] {
        run(
            "(module)",
            &["build", name, "-o", "input.watt"],
            2,
            Host::Normal,
        )?;
    }
    fs::create_dir(dir.0.join("lib"))?;
    fs::write(
        dir.0.join("lib/add.watt"),
        include_str!("../examples/link/lib/math.watt"),
    )?;
    fs::write(
        dir.0.join("lib/helper.watt"),
        r#"(module
        (import-source "../lib/add.watt" "add" (func $sum (param i32 i32) (result i32)))
        (func (export "double") (param i32) (result i32) local.get 0 local.get 0 call $sum))"#,
    )?;
    let linked = r#"(module
        (import-source "./lib/helper.watt" "double" (func $double (param i32) (result i32)))
        (import-source "lib/add.watt" "add" (func $add (param i32 i32) (result i32)))
        (func (export "main") (result i32) (test (args) (expect 8))
            i32.const 3 call $double i32.const 2 call $add))"#;
    let bound = ["bound", "input.watt", "-o", "output.wasm"];
    run(linked, &bound, 0, Host::Normal)?;
    fs::write(
        dir.0.join("lib/reexport.watt"),
        r#"(module
        (import-source "add.watt" "add" (func $sum (param i32 i32) (result i32)))
        (export "add" (func $sum)))"#,
    )?;
    run(
        r#"(module (import-source "lib/reexport.watt" "add"
            (func $sum (param i32 i32) (result i32))))"#,
        &bound,
        0,
        Host::Normal,
    )?;
    run(linked, &build, 0, Host::Normal)?;
    run(linked, &cover, 0, Host::Normal)?;
    run(linked, &tests, 0, Host::Normal)?;
    // Library test data shares scratch memory with the entry's probe
    // table. Include a bare CR in the entry to check physical line ends.
    fs::write(
        dir.0.join("lib/add.watt"),
        r#"(module (func (export "add") (param i32 i32) (result i32)
            (test (args 1 2) (expect 3)) local.get 0 local.get 1 i32.add))"#,
    )?;
    run(&linked.replace('\n', "\r"), &cover, 0, Host::Normal)?;
    fs::write(
        dir.0.join("lib/add.watt"),
        r#"(module (import-source "absent.watt" "add" (func (param i32 i32) (result i32))))"#,
    )?;
    run(linked, &build, 2, Host::Normal)?;
    // Fail inside the nested import while the entry token is still live.
    fs::write(
        dir.0.join("lib/add.watt"),
        r#"(module (func (export "add") (param i32 i32) (result i32) call $missing))"#,
    )?;
    run(linked, &build, 2, Host::Normal)?;
    let private = "(module (func $rise (result i32) (test $one (args) (expect 1)) i32.const 1))";
    run(private, &build, 2, Host::Normal)?;
    run(&private.replace("$rise ", ""), &build, 2, Host::Normal)?;
    // Both paths fit the compiler, but the pair can overflow an editor
    // message. Exercise the linked form and the repeated entry path.
    let prefix = "directory/".repeat(49);
    fs::create_dir_all(dir.0.join(&prefix))?;
    let name = format!("{prefix}input.watt");
    let deep = ["build", name.as_str(), "-o", "output.wasm"];
    let path = dir.0.join(&name);
    fs::write(
        dir.0.join(format!("{prefix}leaf.watt")),
        r#"(module (func (export "f") call $missing))"#,
    )?;
    fs::write(&path, r#"(module (import-source "leaf.watt" "f" (func)))"#)?;
    run("", &deep, 2, Host::Normal)?;
    fs::write(
        path,
        r#"(module (func (export "f") (result i32)
          (test $x (args) (expect 1)) (test $x (args) (expect 1)) i32.const 1))"#,
    )?;
    run("", &deep, 2, Host::Normal)?;
    fs::write(
        dir.0.join("lib/add.watt"),
        private.replace(
            "(module",
            "(module (func (export \"add\") (param i32 i32) (result i32) i32.const 0)",
        ),
    )?;
    run(linked, &build, 2, Host::Normal)?;
    run(&" ".repeat(983040), &build, 2, Host::Normal)?;
    run(
        &format!("(module (func {}))", "nop ".repeat(131070)),
        &build,
        2,
        Host::Normal,
    )?;
    compiler_section_lines(&dir, &mut run)?;
    report("compiler.watt", SOURCE, &missing, lines.len());
    Ok(())
}

const CANONICAL_EXPORTS: &str = r#"
  (export "__hint_open" (func $hint-open))
  (export "__hint_push" (func $hint-push))
  (export "__hint_row" (global $hint-row))
  (export "__hint_base" (global $hint-buffer))
  (export "__shadow_allocate" (func $shadow-allocate))
  (export "__shadow_release" (func $shadow-release))
  (export "__shadow_slot" (func $shadow-slot))
  (export "__cell" (func $signature-cell-index))
  (export "__canonical_type" (func $canonical-type))
  (export "__canonical_match" (func $canonical-match-vector))
  (export "__canonical_results" (func $canonical-write-results))
  (export "__canonical_ref" (func $canonical-reference))
  (export "__canonical_record" (func $canonical-record))"#;

// Use a fresh instance, with the same packed signatures and intervening
// allocation as scripts/check-compiler-arena-ownership.mjs.
fn compiler_canonical_invariants(
    store: &mut Store<p1::WasiP1Ctx>,
    instance: wasmtime::Instance,
) -> Result<()> {
    let memory = instance.get_memory(&mut *store, "memory").unwrap();
    let cell = instance.get_typed_func::<i32, i32>(&mut *store, "__cell")?;
    let ty = instance.get_typed_func::<i32, i32>(&mut *store, "__canonical_type")?;
    let matches = instance.get_typed_func::<(i32, i32), i32>(&mut *store, "__canonical_match")?;
    let results =
        instance.get_typed_func::<(i32, i32, i32), ()>(&mut *store, "__canonical_results")?;
    let reference = instance.get_typed_func::<(i32, i32), i32>(&mut *store, "__canonical_ref")?;
    let record = instance.get_typed_func::<i32, i32>(&mut *store, "__canonical_record")?;
    let unreachable = |err: wasmtime::Error| {
        assert_eq!(
            err.downcast_ref::<wasmtime::Trap>(),
            Some(&wasmtime::Trap::UnreachableCodeReached)
        );
    };
    assert_eq!(cell.call(&mut *store, 7_600_127)?, 540_927);
    assert_eq!(cell.call(&mut *store, 7_800_000)?, 540_928);
    unreachable(cell.call(&mut *store, 7_600_128).unwrap_err());

    let sig = 3_276_800;
    memory.write(&mut *store, sig as usize, &[0, 1, 127])?;
    assert_eq!(reference.call(&mut *store, (sig, 0))?, 256);
    assert_eq!(ty.call(&mut *store, 256)?, 256);
    unreachable(ty.call(&mut *store, 258).unwrap_err()); // Not yet interned.
    unreachable(ty.call(&mut *store, 129).unwrap_err()); // No scalar representation.

    // One i32 result uses two 16-bit cells. A short predicted end
    // must trap before the record can be published.
    let out = 7_600_000;
    memory.write(&mut *store, out as usize, &[0xa5; 5])?;
    results.call(&mut *store, (sig + 1, out, out + 4))?;
    unreachable(
        results
            .call(&mut *store, (sig + 1, out, out + 2))
            .unwrap_err(),
    );
    assert_eq!(
        &memory.data(&*store)[out as usize..][..5],
        &[1, 0, 127, 0, 0xa5]
    );

    let first = record.call(&mut *store, 0)?;
    let saved = memory.data(&*store)[first as usize..][..14].to_vec();
    // Eight header bytes and an empty two-byte parameter vector precede results.
    assert_eq!(matches.call(&mut *store, (sig + 1, first + 10))?, 1);
    memory.write(&mut *store, sig as usize, &[0, 1, 126])?;
    assert_eq!(matches.call(&mut *store, (sig + 1, first + 10))?, 0);

    // Force more distinct identities than buckets and a new record chunk.
    let other = memory.grow(&mut *store, 1)? as usize * PAGE;
    memory.data_mut(&mut *store)[other..other + PAGE].fill(0xa5);
    let mut signature = [7, 0, 0, 0, 0, 0, 0, 0, 0];
    for n in 0..4096 {
        for (i, code) in signature[1..8].iter_mut().enumerate() {
            *code = 124 + ((n >> (2 * i)) & 3) as u8;
        }
        memory.write(&mut *store, sig as usize, &signature)?;
        assert_eq!(reference.call(&mut *store, (sig, 0))?, 258 + 2 * n);
    }
    assert!(record.call(&mut *store, 4096)? as usize >= other + PAGE);
    assert_eq!(record.call(&mut *store, 0)?, first);
    assert_eq!(&memory.data(&*store)[first as usize..][..14], &saved);
    assert!(memory.data(&*store)[other..other + PAGE]
        .iter()
        .all(|&b| b == 0xa5));
    Ok(())
}

// Only the instrumented module exposes these internal operations. The
// active row must survive a move, including a foreign page in the gap.
fn compiler_hint_invariants(
    store: &mut Store<p1::WasiP1Ctx>,
    instance: wasmtime::Instance,
) -> Result<()> {
    let memory = instance.get_memory(&mut *store, "memory").unwrap();
    let open = instance.get_typed_func::<(), ()>(&mut *store, "__hint_open")?;
    let push = instance.get_typed_func::<u32, ()>(&mut *store, "__hint_push")?;
    let base = instance.get_global(&mut *store, "__hint_base").unwrap();
    let row = instance.get_global(&mut *store, "__hint_row").unwrap();
    open.call(&mut *store, ())?;
    let start = base.get(&mut *store).unwrap_i32() as usize;
    assert_eq!(row.get(&mut *store).unwrap_i32() as usize, start + 4);
    // First exercise the contiguous extension. Then make the second
    // extension relocate the row without touching the intervening owner.
    for i in 2..(PAGE / 2) {
        push.call(&mut *store, i as u32)?;
    }
    let other = memory.grow(&mut *store, 1)? as usize * PAGE;
    assert_eq!(other, start + 2 * PAGE);
    memory.data_mut(&mut *store)[other..other + PAGE].fill(0xa5);
    push.call(&mut *store, 0xabcd)?;
    let moved = base.get(&mut *store).unwrap_i32() as usize;
    assert!(moved >= other + PAGE);
    assert_eq!(row.get(&mut *store).unwrap_i32() as usize, moved + 4);
    let bytes = memory.data(&*store);
    assert!(bytes[other..other + PAGE].iter().all(|&b| b == 0xa5));
    assert_eq!(&bytes[moved..moved + 2 * PAGE], &bytes[start..other]);
    assert_eq!(&bytes[moved + 2 * PAGE..][..4], &0xabcdu32.to_le_bytes());

    // A module returns its page only after completing all hint lookups.
    let allocate = instance.get_typed_func::<(), ()>(&mut *store, "__shadow_allocate")?;
    let release = instance.get_typed_func::<(), ()>(&mut *store, "__shadow_release")?;
    let slot = instance.get_typed_func::<u32, u32>(&mut *store, "__shadow_slot")?;
    allocate.call(&mut *store, ())?;
    let first = slot.call(&mut *store, 0)?;
    memory.write(&mut *store, first as usize, &42u32.to_le_bytes())?;
    release.call(&mut *store, ())?;
    let err = slot.call(&mut *store, 0).unwrap_err();
    assert_eq!(
        err.downcast_ref::<wasmtime::Trap>(),
        Some(&wasmtime::Trap::UnreachableCodeReached)
    );
    allocate.call(&mut *store, ())?;
    assert_eq!(slot.call(&mut *store, 0)?, first);
    assert!(memory.data(&*store)[first as usize..][..PAGE]
        .iter()
        .all(|&b| b == 0));
    Ok(())
}

include!("gc/guest-lines.rs");

fn compiler_canonical_lines(
    dir: &Scratch,
    run: &mut impl FnMut(&str, &[&str], i32, Host) -> Result<()>,
) -> Result<()> {
    let build = ["build", "input.watt", "-o", "output.wasm"];
    let tests = ["test", "--emit-wasm", "input.watt", "-o", "output.wasm"];
    // The raw equivalent of the two independently measured annotations in
    // check-c1-typed-raw-hints.mjs. Offsets 12 and 65 refer to function 3.
    let raw = r#"(module (@custom "metadata.code.branch_hint" (before code) "\01\03\02\0c\01\01\41\01\00")
    (type $T (func (result i32))) (type $U (func (result i64))) (type $Alias (func (result i64)))
    (import "env" "typed" (func $typed (param (ref null $T))))
    (import "env" "f" (func $f (result i32)))
    (table $t 1 (ref null $U))
    (func $wide (type $U) i64.const 17)
    (elem (i32.const 0) (ref $U) (ref.func $wide))
    (func (export "main") (result i32)
      (local $r (ref null $U)) (local $sum i32)
      ref.func $wide local.set $r
       (if (result i32) (i32.const 1) (then (i32.const 1)) (else (i32.const 0))) local.set $sum
      block (result (ref null $U)) local.get $r end
      ref.null $Alias i32.const 1 select (result (ref null $U))
      call_ref $U i32.wrap_i64
      i32.const 0 call_indirect $t (type $U) i32.wrap_i64 i32.add
      call $f i32.add local.get $sum i32.add
      block (result i32 i32) i32.const 1 i32.const 2 end i32.add i32.add local.set $sum
       (if (result i32) (i32.const 1) (then (local.get $sum)) (else (i32.const -1)))))"#;
    run(raw, &build, 0, Host::CompileTypedReference)?;
    run(&raw.replace(r"\0c", r"\0d"), &build, 2, Host::Normal)?;
    // The first use of $outer must also allocate its inner type in the
    // raw module's index space, even before either one has a local use.
    let dependency = r#"(module
      (@custom "metadata.code.branch_hint" (before code) "\01\00\01\03\01\00")
      (type $inner (func (result i32)))
      (type $outer (func (param (ref null $inner))))
      (func (param (ref null $outer)) i32.const 0 if end))"#;
    run(dependency, &build, 0, Host::CompileTypedReference)?;
    // The provider and caller use different indices for the same signature.
    // The non-null result must still match in the linker's scratch slot.
    fs::write(
        dir.0.join("canonical.watt"),
        r#"(module
          (type $reply (func (result i32)))
          (func $answer (export "answer") (type $reply) i32.const 42)
          (func (export "get") (result (ref $reply)) ref.func $answer))"#,
    )?;
    let linked = r#"(module
      (type $unused (func))
      (type $entry (func (result i32)))
      (import-source "canonical.watt" "get" (func $get (result (ref $entry))))
      (func (export "main") (result i32) call $get return_call_ref $entry))"#;
    run(linked, &build, 0, Host::CompileTypedReference)?;
    // In the unlinked form the imported function precedes the body.
    // A type returned by the alias participates in raw hint index replay.
    let hinted = r#"(module
      (@custom "metadata.code.branch_hint" (before code) "\01\01\01\03\01\00")
      (type $entry (func (result i32)))
      (import-source "canonical.watt" "get" (func $get (result (ref $entry))))
      (func (export "main") (result i32)
        i32.const 0 if end call $get return_call_ref $entry))"#;
    run(hinted, &build, 0, Host::CompileTypedReference)?;
    run(
        &linked.replace("(ref $entry)", "(ref null $entry)"),
        &build,
        2,
        Host::Normal,
    )?;

    // Each type-only link rolls back the provider's emitted indices.
    let type_only = r#"(module
      (type $wrong (func (result i64)))
      (import-source "canonical.watt" "answer" (type $entry (func (result i32))))
      (import-source "canonical.watt" "get" (type $Getter (func (result (ref $entry)))))
      (func (export "main") (result i32) i32.const 11))"#;
    run(type_only, &build, 0, Host::CompileTypedReference)?;
    run(
        &type_only.replace("ref $entry", "ref $wrong"),
        &build,
        2,
        Host::Normal,
    )?;

    // Emit $base before $nested, then copy $nested from a declaration
    // slot. Building the separate suite resets the output map.
    let nested = r#"(module
      (type $base (func (result i32)))
      (type $nested (func (param (ref null $base) (ref extern)) (result (ref extern))))
      (func (param (ref null $nested)) (result (ref null $nested)) local.get 0)
      (func (type $nested) local.get 1)
      (func (export "main") (result i32) (test (args) (expect 42)) i32.const 42))"#;
    run(nested, &build, 0, Host::CompileTypedReference)?;
    run(nested, &tests, 0, Host::CompileTypedReference)
}

fn compiler_benchmark_lines(
    dir: &Scratch,
    run: &mut impl FnMut(&str, &[&str], i32, Host) -> Result<()>,
) -> Result<()> {
    let output = dir.0.join("output.wasm");
    let bench = ["bench", "--emit-wasm", "input.watt", "-o", "output.wasm"];
    let standalone = include_str!("measurement-bench.wat.txt");
    run(standalone, &bench, 0, Host::Normal)?;
    let signed = fs::read(&output)?;
    let inline = include_str!("measurement-args.wat.txt").replacen(
        "(i64.add",
        r#"(benchmark "signed" (args 0x2a 0xffff_ffff) (expect 0x29)) (i64.add"#,
        1,
    );
    run(&inline, &bench, 0, Host::Normal)?;
    assert_eq!(fs::read(&output)?, signed);

    // Check the whole wire image against C0, including the scalar range,
    // NaN payload, lane order and the distinction between [] and null.
    let mixed = r#"
(interface $Api
  (func $id (param i32) (result i32))
  (func $echo (param i32 i64 f32 f64 v128) (result i32 i64 f32 f64 v128))
  (func $noop))
(benchmark-suite $B (target $Api)
  (benchmark $id "old" (args 4) (expect 4) (range -1 -1))
  (benchmark $echo "bits"
    (args -1 0xffffffffffffffff -0.0 -nan:0x8000000000001 (v128.const i32x4 1 2 -1 0x03020100))
    (expect -1 -1 -0.0 -nan:0x8000000000001 (v128.const i64x2 0x200000001 0x03020100ffffffff)))
  (benchmark $noop "empty" (args) (expect))
  (benchmark $noop "omitted" (args)))
"#;
    let reference = || {
        std::process::Command::new(env!("CARGO_BIN_EXE_watt"))
            .current_dir(&dir.0)
            .args(["bench", "input.watt", "--emit-wasm", "-o", "reference.wasm"])
            .output()
    };
    run(mixed, &bench, 0, Host::Normal)?;
    let image = fs::read(&output)?;
    let result = reference()?;
    ensure!(
        result.status.success(),
        "C0: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    let native = dir.0.join("reference.wasm");
    assert_eq!(fs::read(&native)?, image);
    run(
        mixed,
        &["check", "input.watt", "-o", "output.wasm"],
        0,
        Host::Normal,
    )?;
    run(
        &mixed.replace("i32x4 1 2", "i32x4 1"),
        &bench,
        2,
        Host::Normal,
    )?;
    assert_eq!(reference()?.status.code(), Some(2));
    assert_eq!(fs::read(native)?, image);

    let types = "i64 ".repeat(16);
    let values = "-1 ".repeat(16);
    run(
        &format!(
            r#"(module (func (export "wide") (param {types}) (result {types})
            (benchmark "wide" (args {values}) (expect {values})) unreachable))"#
        ),
        &bench,
        0,
        Host::Normal,
    )?;
    for bad in [
        standalone.replace("42 -1", "42"),
        standalone.replace("42 -1", "42 -1 0"),
        standalone.replace("(expect 41)", "(expect)"),
        standalone.replace("(expect 41)", "(range -1 1)"),
        mixed.replace("i32x4 1 2", "i32x4 1 2 3"),
        mixed.replace("(v128.const i32x4 1 2 -1 0x03020100)", "0"),
        mixed.replace("(args) (expect)", "(args) (expect 0)"),
        r#"(module (func (export "ref") (result funcref) (benchmark "ref" (args)) ref.null func))"#
            .into(),
    ] {
        run(&bad, &bench, 2, Host::Normal)?;
    }
    Ok(())
}

fn compiler_section_lines(
    dir: &Scratch,
    run: &mut impl FnMut(&str, &[&str], i32, Host) -> Result<()>,
) -> Result<()> {
    // Follow the same section order, payload and relocation oracles as
    // branch-hints.mjs on the instrumented compiler's actual Wasm output.
    type Section<'a> = (u8, &'a str, &'a [u8]);
    fn sections(bytes: &[u8]) -> Result<Vec<Section<'_>>> {
        let mut rows: Vec<Section<'_>> = Vec::new();
        for item in wasmparser::Parser::new(0).parse_all(bytes) {
            let item = item?;
            if let wasmparser::Payload::CustomSection(custom) = item {
                rows.push((0, custom.name(), custom.data()));
            } else if let Some((id, _)) = item.as_section() {
                rows.push((id, "", &[]));
            }
        }
        Ok(rows)
    }

    const HINT: &str = "metadata.code.branch_hint";
    let build = ["build", "input.watt", "-o", "output.wasm"];
    let output = dir.0.join("output.wasm");
    run(
        include_str!("custom-sections.wat.txt"),
        &build,
        0,
        Host::Normal,
    )?;
    let expected: &[Section<'_>] = &[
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
    assert_eq!(sections(&fs::read(&output)?)?, expected);

    let annotated = include_str!("branch-hints.wat.txt");
    run(annotated, &build, 0, Host::Normal)?;
    let direct = fs::read(&output)?;
    let expected: &[Section<'_>] = &[
        (1, "", b""),
        (3, "", b""),
        (7, "", b""),
        (0, HINT, &[1, 0, 2, 11, 1, 0, 20, 1, 1]),
        (10, "", b""),
    ];
    assert_eq!(sections(&direct)?, expected);

    // The row count uses all five u32 bytes. A padded site length spans
    // two strings, and neither empty chunk may consume a payload byte.
    let raw = annotated
        .replace(r#"(@metadata.code.branch_hint "\00")"#, "")
        .replace(r#"(@metadata.code.branch_hint "\01")"#, "")
        .replacen(
            "(module",
            r#"(module (@custom "metadata.code.branch_hint" (before code)
            "\81\80\80\80\00\00" "" "\02\0b\81" "\00\00\14\01\01" "")"#,
            1,
        );
    run(&raw, &build, 0, Host::Normal)?;
    assert_eq!(fs::read(&output)?, direct);

    // Data-count anchors follow binary order. The empty first row must
    // not consume the next function's first hint.
    run(
        r#"(module (memory 1) (data "x") (func data.drop 0) (func i32.const 1 if end)
        (@custom "a" (before code)) (@custom "b" (after datacount))
        (@custom "c" (before datacount))
        (@custom "metadata.code.branch_hint" (before code) "\02\00\00\01\01\03\01\01"))"#,
        &build,
        0,
        Host::Normal,
    )?;
    let counted = fs::read(&output)?;
    let expected: &[Section<'_>] = &[
        (1, "", b""),
        (3, "", b""),
        (5, "", b""),
        (0, "c", b""),
        (12, "", b""),
        (0, "b", b""),
        (0, "a", b""),
        (0, HINT, &[2, 0, 0, 1, 1, 3, 1, 1]),
        (10, "", b""),
        (11, "", b""),
    ];
    assert_eq!(sections(&counted)?, expected);

    // Linking widens ref.func and the signed block type by a byte each.
    // The branch originally at 11 in function 1 moves to 13 in function 129.
    fs::write(
        dir.0.join("hint-leaf.wat"),
        format!(
            r#"(module {} (func (export "f")) (@custom "lib" (after export) "x"))"#,
            "(func)".repeat(128)
        ),
    )?;
    run(
        r#"(module (import-source "hint-leaf.wat" "f" (func $f))
        (export "f" (func $f))
        (@custom "metadata.code.branch_hint" (before code) "\01\01\01\0b\01\01")
        (func (export "main") ref.func $f drop
          block (result i32 i32) i32.const 0 i32.const 1 end if end drop))"#,
        &build,
        0,
        Host::Normal,
    )?;
    let linked = fs::read(&output)?;
    let expected: &[Section<'_>] = &[
        (1, "", b""),
        (3, "", b""),
        (7, "", b""),
        (0, "lib", b"x"),
        (0, HINT, &[1, 0x81, 1, 1, 13, 1, 1]),
        (10, "", b""),
    ];
    assert_eq!(sections(&linked)?, expected);

    // The harness clears output.wasm on every call. Keep an independently
    // named real module to detect even a truncated write on rejection.
    let previous = dir.0.join("previous-hints.wasm");
    fs::write(&previous, &direct)?;
    for (command, bad) in [
        ("build", r#"(module (@custom "x" (before unknown)))"#),
        ("build", r#"(module (@custom "x" (after memory)))"#),
        (
            "target",
            r#"(module (@custom "watt.tests.v1" "{}") (func (export "main")))"#,
        ),
        (
            "build",
            r#"(module (@custom "metadata.code.branch_hint" (before code) "\80\80\80\80\10") (func))"#,
        ),
        // Offset 2 is the immediate byte of i32.const, not the if at 3.
        (
            "build",
            r#"(module (@custom "metadata.code.branch_hint" (before code) "\01\00\01\02\01\00") (func i32.const 4 if end))"#,
        ),
    ] {
        run(
            bad,
            &[command, "input.watt", "-o", "previous-hints.wasm"],
            2,
            Host::Normal,
        )?;
        assert_eq!(fs::read(&previous)?, direct, "{bad}");
    }
    Ok(())
}

fn report(name: &str, source: &str, missing: &BTreeSet<usize>, total: usize) {
    for line in missing {
        eprintln!(
            "uncovered {line}: {}",
            source.lines().nth(*line - 1).unwrap()
        );
    }
    println!(
        "{name}: {} of {total} executable lines",
        total - missing.len()
    );
    assert!(total > 0 && missing.is_empty());
}

// Exercise the guest control flow with repeatable input and status codes.
// tests/environment.rs also runs the unmodified programs on the real loader.
type ToolCommand<'a> = dyn FnMut(&[&str], &str, i32) -> Result<Vec<u8>> + 'a;

fn documentation_lines(dir: &Scratch, run: &mut ToolCommand<'_>) -> Result<()> {
    let file = dir.0.join("example");
    // An instruction's result is not a function result. A policy
    // reserves its former field ID but never becomes editable prose.
    let controls = concat!(
        "(module\r\n",
        "  ;; @coverage lines >= 100%\r\n",
        "  ;; Drop the value.\r\n",
        "  (func $void (export \"void\") block (result i32) i32.const 5 end drop)\r\n",
        "  (; Return the value.\r\n",
        "     * @returns {i32} A number.\r\n",
        "  ;)\r\n",
        "  (func $value (export \"value\") (result i32) i32.const 5))",
    );
    fs::write(&file, controls)?;
    let view: serde_json::Value = serde_json::from_slice(&run(
        &["lint", "example", "--style", "--json", "--strict"],
        "",
        1,
    )?)?;
    let warnings = view["diagnostics"].as_array().unwrap();
    assert_eq!(warnings.len(), 1);
    assert_eq!(warnings[0]["code"], "NO_INLINE_TEST");
    assert_eq!(warnings[0]["span"]["line"], 8);
    let view: serde_json::Value = serde_json::from_slice(&run(&["query", "example"], "", 0)?)?;
    let fields = view["symbols"][0]["fields"].as_array().unwrap();
    assert_eq!(fields[0]["id"], "void/doc/description/1");
    assert_eq!(fields[0]["value"], "Drop the value.");
    assert_eq!(view["symbols"][1]["fields"][1]["span"]["line"], 6);

    // Keep a policy's former ordinal reserved when the two remaining
    // descriptions contain identical words and the saved revision is unchanged.
    let source = "(module\r\n  ;; @lint-ignore SIMD_I64_PAIR: reason\r\n  ;; Same words.\r\n  ;; Same words.\r\n  (func $f))";
    fs::write(&file, source)?;
    let view: serde_json::Value = serde_json::from_slice(&run(&["query", "example"], "", 0)?)?;
    let fields = view["symbols"][0]["fields"].as_array().unwrap();
    let offsets: Vec<_> = source
        .match_indices("Same words.")
        .map(|(at, _)| at)
        .collect();
    assert_eq!(fields.len(), 2);
    for (i, field) in fields.iter().enumerate() {
        assert_eq!(field["id"], format!("f/doc/description/{}", i + 1));
        assert_eq!(field["span"]["start"], offsets[i]);
    }
    let revision = &view["revision"];
    let edit = dir.0.join("lint-ordinal-edit");
    let removed = serde_json::json!({"revision":revision,"edits":[{"id":"f/doc/description/0","old":"@lint-ignore SIMD_I64_PAIR: reason","value":"removed"}]});
    fs::write(&edit, removed.to_string())?;
    run(
        &["patch-plan", "example", "lint-ordinal-edit", "--json"],
        "",
        2,
    )?;
    assert_eq!(fs::read_to_string(&file)?, source);
    for (i, at) in offsets.into_iter().enumerate() {
        let saved = serde_json::json!({"revision":revision,"edits":[{"id":format!("f/doc/description/{}",i+1),"old":"Same words.","value":"Edited."}]});
        fs::write(&edit, saved.to_string())?;
        let output = run(
            &["patch-plan", "example", "lint-ordinal-edit", "--json"],
            "",
            0,
        )?;
        let output = std::str::from_utf8(&output)?;
        let candidate: String = serde_json::from_str(output.lines().next().unwrap())?;
        let mut expected = source.to_owned();
        expected.replace_range(at..at + "Same words.".len(), "Edited.");
        assert_eq!(candidate, expected);
        assert_eq!(fs::read_to_string(&file)?, source);
    }

    fs::write(&file, "(module\n;; @since {release} 1.0\n(func $add))")?;
    let view: serde_json::Value = serde_json::from_slice(&run(&["query", "example"], "", 0)?)?;
    let since = &view["symbols"][0]["fields"][0];
    assert_eq!(since["id"], "add/doc/since");
    assert_eq!(since["value"], "1.0");

    // A word with a shared prefix is still prose, including when
    // an embedded zero coincides with the vocabulary terminator.
    for suffix in ["X", "\0"] {
        let comment = format!("@coverage{suffix} lines >= 100%");
        fs::write(&file, format!("(module\n;; {comment}\n(func $plain))"))?;
        let doc: serde_json::Value = serde_json::from_slice(&run(&["query", "example"], "", 0)?)?;
        let field = &doc["symbols"][0]["fields"][0];
        assert_eq!(field["id"], "plain/doc/description/0");
        assert_eq!(field["value"], comment);
    }

    // A comment can contain NUL. Keep a bare CR and the next LF
    // distinct even after collapsing the intervening blank line.
    fs::write(&file, "(module\r   \n  (; a\0b ;))")?;
    let preview = run(&["fmt", "example"], "", 0)?;
    assert!(preview.windows(3).any(|s| s == b"\r \n"));
    assert!(preview.windows(3).any(|s| s == b"a\0b"));

    // The final CR lands exactly at the end of the read window.
    // Look ahead for LF without including the following line.
    fs::write(dir.0.join("question"), "Why?")?;
    let padding = "x".repeat(PAGE - "\nchosen\r".len());
    for (tail, expected) in [("\nprivate", "chosen\r"), ("private", "chosen")] {
        fs::write(&file, format!("{padding}\nchosen\r{tail}"))?;
        let frame = String::from_utf8(run(&["explain", "example", "2", "question"], "", 0)?)?;
        let (range, prompt) = frame.split_once('\n').unwrap();
        assert_eq!(range, "2-2");
        let record: serde_json::Value = serde_json::from_str(&prompt[prompt.find('{').unwrap()..])?;
        assert_eq!(record["snippet"], expected);
    }
    Ok(())
}

fn signature_slots(dir: &Scratch, run: &mut ToolCommand<'_>) -> Result<()> {
    let file = dir.0.join("example");
    // A source function import does not reserve a type slot.
    let imported = r#"(module
                (import-source "a" "first" (func $first))
                (import-source "a" "id" (type $T (func (param i32) (result i32))))
                (func $copy (type 0) local.get 0))"#;
    fs::write(&file, imported)?;
    let bytes = run(&["query", "example", "--symbol", "copy"], "", 0)?;
    let view: serde_json::Value = serde_json::from_slice(&bytes)?;
    assert_eq!(view["symbols"][0]["results"], serde_json::json!(["i32"]));

    // Structural types take indices too, even though only a function
    // declaration can supply an omitted signature to an editor query.
    let grouped = include_str!("references/recursive-signature.wat");
    fs::write(&file, grouped)?;
    let view: serde_json::Value = serde_json::from_slice(&run(&["query", "example"], "", 0)?)?;
    let symbols = &view["symbols"];
    for i in [0, 1] {
        assert_eq!(symbols[i]["params"], serde_json::json!([["", "i32"]]));
        assert_eq!(symbols[i]["results"], serde_json::json!(["i32"]));
    }
    assert_eq!(symbols[2]["results"], serde_json::json!(["i64"]));
    fs::write(&file, grouped.replace("(type 1)", "(type 0)"))?;
    let view: serde_json::Value = serde_json::from_slice(&run(&["query", "example"], "", 0)?)?;
    assert_eq!(view["symbols"][0]["params"], serde_json::json!([]));
    assert_eq!(view["symbols"][0]["results"], serde_json::json!([]));

    // Only the function specialization reserves a slot. The block
    // executes in source order but keeps the snapshot's field IDs.
    let slots = r#"(module
              (generic $box (param $T scalar) (record $box (field $item $T)))
              (generic $id (param $T scalar) (func $id (param $T) (result $T) local.get 0))
              (specialize $Row $box i32)
              (specialize $copy $"i\64" i32)
              (func $balance (result i32)
                (block (result i32) i32.const 50 (i32.const 12) i32.const 3 i32.sub i32.add))
              (export "balance" (func 1)))"#;
    fs::write(&file, slots)?;
    let select = r#"(select (export "balance") (descendant (op i32.sub)) (operand 0) (where (op i32.const) (value 12)))"#;
    let view: serde_json::Value =
        serde_json::from_slice(&run(&["query", "example", "--select", select], "", 0)?)?;
    assert_eq!(view["node"]["id"], "balance/code/const/0");
    assert_eq!(view["node"]["span"]["start"], slots.find("12)").unwrap());

    // Incomplete requests in a draft cannot steal the next function's export.
    fs::write(
        &file,
        r#"(module (specialize) (specialize $half) (specialize $bad $missing i32)
                  (func $real) (export "available" (func 0)))"#,
    )?;
    let draft: serde_json::Value = serde_json::from_slice(&run(&["query", "example"], "", 0)?)?;
    assert_eq!(
        draft["symbols"][0]["exports"],
        serde_json::json!(["available"])
    );

    // As in check-selector-sequences.mjs, a call target ending in
    // .get must not consume the next instruction as its immediate.
    let program = r#"(module (func $value.get (result i32) i32.const 3)
                    (func $fromGet (export "fromGet") (result i32)
                      call $value.get i32.const 7 i32.add i32.const 7 i32.sub))"#;
    let select = r#"(select (export "fromGet") (descendant (op i32.add)) (operand 1) (where (op i32.const) (value 7)))"#;
    fs::write(&file, program)?;
    let bytes = run(&["query", "example", "--select", select], "", 0)?;
    let view: serde_json::Value = serde_json::from_slice(&bytes)?;
    let at = program.find('7').unwrap();
    assert_eq!(view["node"]["id"], "fromGet/code/const/0");
    assert_eq!(view["node"]["span"]["start"], at);
    assert_eq!(view["node"]["span"]["end"], at + 1);
    Ok(())
}

fn quoted_parameters(dir: &Scratch, run: &mut ToolCommand<'_>) -> Result<()> {
    let file = dir.0.join("example");
    // Decode the tag and the local reference independently of their declarations.
    let fee = r#"(module
              ;; @param {i32} $"net\u{20}f\65e" Amount in cents.
              (func $fee (param $"net fee" i32) (result i32)
                (local $"slot#_!" i32) local.get 0 local.set $slot#_! local.get $slot#_!))"#;
    fs::write(&file, fee)?;
    let report: serde_json::Value =
        serde_json::from_slice(&run(&["lint", "example", "--json", "--strict"], "", 0)?)?;
    assert_eq!(report["diagnostics"], serde_json::json!([]));
    let symbol = &report["symbols"][0];
    assert_eq!(symbol["params"][0][0], r#""net fee""#);
    assert_eq!(symbol["fields"][0]["value"], "Amount in cents.");

    // A malformed tag stays on its own line. A complete later tag
    // still resolves to its parameter and reports the type error.
    let tags = [
        r#"$"open"#,
        "$\"raw\u{7f}\"",
        r#"$"\q""#,
        r#"$"\ff""#,
        r#"$"\u"#,
        r#"$"\ux""#,
        r#"$"\u{41"#,
    ];
    let mut docs = String::from("(module\n");
    for tag in tags {
        docs.push_str(&format!(";; @param {tag}\n"));
    }
    docs.push_str(
        ";; @param {i64} \"net fee\" Wrong type.\n(func $fee (param $\"net\\20fee\" i32)))",
    );
    fs::write(&file, docs)?;
    let report: serde_json::Value =
        serde_json::from_slice(&run(&["doc", "example", "--json", "--strict"], "", 1)?)?;
    let warnings = report["diagnostics"].as_array().unwrap();
    assert_eq!(warnings.len(), tags.len() + 1);
    for (i, warning) in warnings[..tags.len()].iter().enumerate() {
        assert_eq!(warning["code"], "UNKNOWN_DOC_PARAM");
        assert_eq!(warning["span"]["line"], i + 2);
    }
    assert_eq!(warnings[tags.len()]["code"], "DOC_PARAM_TYPE");

    let bind = ["doc-bind", "example", "external"];
    let stub = dir.0.join("external");
    // Escaping a named type is allowed. Removing its sigil is not.
    fs::write(&file, "(module $m (func $f (param $v $Age) (result $i32)))")?;
    for (result, code) in [(r#"$"i\33\32""#, 0), ("i32", 2)] {
        fs::write(
            &stub,
            format!(r#"(module $m (func $f (param $v $"A\67e") (result {result})))"#),
        )?;
        let output = run(&bind, "", code)?;
        assert_eq!(output.is_empty(), code != 0);
    }
    // An invalid spelling must never compare equal to a decoded
    // parameter, even if its raw bytes spell the same text.
    for (name, quoted) in [("$bad[", r#"$"bad[""#), ("$", r#"$"valid""#)] {
        fs::write(&file, format!("(module $m (func $f (param {quoted} i32)))"))?;
        fs::write(&stub, format!("(module $m (func $f (param {name} i32)))"))?;
        assert!(run(&bind, "", 2)?.is_empty());
    }
    Ok(())
}

fn external_documentation(dir: &Scratch, run: &mut ToolCommand<'_>) -> Result<()> {
    let file = dir.0.join("example");
    let stub = dir.0.join("external");
    let bind = ["doc-bind", "example", "external"];
    // A selector must be a real identifier or export. Generated display
    // keys can coincide with both, in either document.
    fs::write(&file, r##"(module $m (func) (func $"#0"))"##)?;
    fs::write(&stub, r#"(module $m (func $"\230"))"#)?;
    assert_eq!(run(&bind, "", 0)?, br##"["\"#0\""]"##);
    fs::write(&stub, "(module $m (func))")?;
    assert!(run(&bind, "", 2)?.is_empty());
    fs::write(&file, "(module $m (func $read) (func $read#1))")?;
    fs::write(
        &stub,
        r#"(module $m (func $read) (func) (export "read" (func 1)))"#,
    )?;
    assert_eq!(run(&bind, "", 0)?, br#"["read","read"]"#);

    // Quotes protect both delimiters inside the second result name.
    let tags = r#"(module $m
;; @param {$"A\u{67}e"} age Count.
;; @returns {$"A\67e" $"unit }"} Pair.
(func $f (param $age $Age) (result $Age $"unit }")))"#;
    let lint = ["doc", "example", "--json", "--strict"];
    for (types, status) in [
        (r#"$"A\67e" $"unit }""#, 0),
        ("$", 1),
        ("$Age", 1),
        (r#"$Age $"unit }" i32"#, 1),
        (r#"$Age $"open"#, 1),
    ] {
        fs::write(&file, tags.replace(r#"$"A\67e" $"unit }""#, types))?;
        let report: serde_json::Value = serde_json::from_slice(&run(&lint, "", status)?)?;
        let warnings = report["diagnostics"].as_array().unwrap();
        assert_eq!(warnings.len(), status as usize);
        if status != 0 {
            assert_eq!(warnings[0]["code"], "DOC_RETURN_TYPE");
        }
    }

    // An anonymous stub binds by export. Both tags name parameter zero.
    fs::write(
        &file,
        "(module $m\n;; @param cost Local.\n(func $charge (export \"pay\") (param $cost i32)))",
    )?;
    fs::write(
        dir.0.join("external"),
        r#"(module $m
;; @param $"co\73t" External.
(func (export "pay") (param $"co\73t" i32)))"#,
    )?;
    let report = run(
        &[
            "doc",
            "example",
            "--external",
            "external",
            "--json",
            "--strict",
        ],
        "",
        1,
    )?;
    let view: serde_json::Value = serde_json::from_slice(&report)?;
    let fields = view["symbols"][0]["fields"].as_array().unwrap();
    assert_eq!(fields.len(), 1);
    assert_eq!(fields[0]["id"], "charge/doc/param/cost");
    assert_eq!(fields[0]["value"], "Local.");
    assert_eq!(view["diagnostics"][0]["code"], "DOC_CONFLICT");
    assert_eq!(view["diagnostics"][0]["related"][0], "example");
    Ok(())
}

fn diagnostic_locations(dir: &Scratch, run: &mut ToolCommand<'_>) -> Result<()> {
    let file = dir.0.join("example");
    // Match both paths before attributing the first location.
    // This is the repeated case from check-shell-suite.mjs.
    let repeated = concat!(
        ";; Ω 🌖\r\n(module (distinct $T i32)\r\n",
        "  (func $read (export \"read\") (param i32) (result i32)\r\n",
        "    (test (args 7) (expect 7))\r\n",
        "    (; α 🧭 ;) (test (args 7) (expect 7))\r\n",
        "    local.get 0))\r\n",
    );
    fs::write(&file, repeated)?;
    let first = repeated.find("(test ").unwrap();
    let second = repeated.rfind("(test ").unwrap();
    let message =
        format!("example: duplicate case at byte {second}\nexample: previous case at byte {first}");
    let bytes = run(&["checked-query", "example", &message], "", 0)?;
    let view: serde_json::Value = serde_json::from_slice(&bytes)?;
    let issue = &view["diagnostics"][0];
    assert_eq!(issue["code"], "INVALID_SOURCE");
    assert_eq!(issue["message"], message);
    assert_eq!(
        issue["span"],
        serde_json::json!({"line":5,"column":15,"start":second,"end":second+1})
    );
    for bad in [
        format!("example: duplicate case at byte {second}"),
        message.replace(&second.to_string(), "12x"),
        message.replace(&second.to_string(), "4194305"),
        message.replace("\nexample:", "\nother:"),
        message.replace("\nexample:", "\nExample:"),
        message.replace("previous", "Previous"),
    ] {
        let bytes = run(&["checked-query", "example", &bad], "", 0)?;
        let view: serde_json::Value = serde_json::from_slice(&bytes)?;
        let issue = &view["diagnostics"][0];
        assert_eq!(issue["message"], bad);
        assert_eq!(
            issue["span"],
            serde_json::json!({"line":1,"column":1,"start":0,"end":1}),
            "{bad}"
        );
    }

    // Review must validate the suite name even when it is never referenced.
    for (name, status) in [(r#"$"\00""#, 0), (r#"$"""#, 2), ("$", 2)] {
        fs::write(
            &file,
            format!(r#"(interface $API) (test-suite {name} (target $"A\50I"))"#),
        )?;
        let report = run(&["review", "example"], "", status)?;
        assert_eq!(report.is_empty(), status == 2);
    }

    // Decode the path before validating the complete UTF-8 scalar.
    for path in [r"\e2\82", r"\e2\82A", r"\e2\82\ac"] {
        let source = format!(r#"(module (import-source "{path}" "f" (func $f)))"#);
        fs::write(&file, source)?;
        if path == r"\e2\82\ac" {
            let bytes = run(&["review", "example"], "", 0)?;
            let view: serde_json::Value = serde_json::from_slice(&bytes)?;
            assert_eq!(view["dependencies"], serde_json::json!(["€"]));
        } else {
            assert!(run(&["review", "example"], "", 2)?.is_empty());
        }
    }
    Ok(())
}

fn duplicate_regions(dir: &Scratch, run: &mut ToolCommand<'_>) -> Result<()> {
    let file = dir.0.join("example");
    // The test arena has room for 16 regions or 320 bytes
    // of temporary names. Overflow must skip just that function.
    let full = "(block nop)".repeat(16);
    fs::write(
        &file,
        format!(
            "(module (func $missing (if (call $absent) (then nop)))
                            (func $sixteen {full})
                            (func $seventeen {full}(block nop))
                            (func $after (if (i32.const 1) (then nop))))"
        ),
    )?;
    let bytes = run(&["index-entry", "example", "duplicates", ""], "", 0)?;
    let index: serde_json::Value = serde_json::from_slice(&bytes)?;
    let rows = index["functions"].as_array().unwrap();
    assert_eq!(index["skipped"], 2);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["symbol"], "$sixteen");
    assert_eq!(rows[0]["blocks"].as_array().unwrap().len(), 16);
    let after = rows.last().unwrap();
    assert_eq!(after["symbol"], "$after");
    assert_eq!(after["blocks"][0]["values"], serde_json::json!(["1"]));

    // Test arguments and benchmark samples never enter the production body.
    fs::write(&file, include_str!("../examples/measure/square.watt"))?;
    let bytes = run(&["index-entry", "example", "duplicates", ""], "", 0)?;
    let view: serde_json::Value = serde_json::from_slice(&bytes)?;
    assert_eq!(view["skipped"], 0);
    let row = &view["functions"][0];
    assert_eq!(row["symbol"], "$square");
    assert_eq!(row["values"], serde_json::json!([]));
    assert!(row["shape"]
        .as_array()
        .unwrap()
        .iter()
        .any(|op| op == "i32.mul"));

    // The guest indexes drafts too. Never accept a conversion suffix
    // with an incompatible destination just because the suffix is known.
    fs::write(&file, include_str!("../examples/compat/floats.wat"))?;
    let bytes = run(&["index-entry", "example", "duplicates", ""], "", 0)?;
    let view: serde_json::Value = serde_json::from_slice(&bytes)?;
    assert_eq!(view["skipped"], 0);
    let functions = view["functions"].as_array().unwrap();
    assert_eq!(functions.len(), 14);
    for (slot, opcode) in [
        (6, "i32.reinterpret_f32"),
        (9, "i32.trunc_f32_s"),
        (13, "f64.convert_i64_s"),
    ] {
        assert!(functions[slot]["shape"]
            .as_array()
            .unwrap()
            .iter()
            .any(|op| op == opcode));
    }
    fs::write(
        &file,
        "(module (func i32.extend32_s) (func f32.promote_f32)
                 (func i64.reinterpret_f32) (func $valid (param i64) (result i32)
                   local.get 0 i32.wrap_i64))",
    )?;
    let bytes = run(&["index-entry", "example", "duplicates", ""], "", 0)?;
    let view: serde_json::Value = serde_json::from_slice(&bytes)?;
    assert_eq!(view["skipped"], 3);
    assert_eq!(view["functions"][0]["symbol"], "$valid");

    // At 165 bytes the names fit separately but not together. At 321
    // even one spelling would run into the source-import table.
    for len in [165, 321] {
        let name = "x".repeat(len);
        fs::write(
            &file,
            format!(
                r#"(module (func $"{}" nop) (func $caller call ${}) (func $ok nop))"#,
                name, name,
            ),
        )?;
        let bytes = run(&["index-entry", "example", "duplicates", ""], "", 0)?;
        let view: serde_json::Value = serde_json::from_slice(&bytes)?;
        assert_eq!(view["skipped"], 1);
        assert_eq!(view["functions"][1]["symbol"], "$ok");
    }
    Ok(())
}

fn index_metadata(dir: &Scratch, run: &mut ToolCommand<'_>) -> Result<()> {
    use sha2::{Digest, Sha256};

    let file = dir.0.join("example");
    let source = ";; λ💰\r\n(module (func $answer (export \"answer\") (result i32) i32.const 42))";
    let pin = format!("{:x}", Sha256::digest(source.as_bytes()));
    fs::write(&file, source)?;
    let args = ["index-entry", "example", "meta", pin.as_str()];
    let record = String::from_utf8(run(&args, "", 0)?)?;
    assert_eq!(
        run(&["index-entry", "example", "meta", ""], "", 0)?,
        record.as_bytes()
    );
    let (header, entry) = record.split_once('\n').unwrap();
    assert_eq!(header, format!("\"example\":\"{pin}\""));
    let entry: serde_json::Value = serde_json::from_str(entry)?;
    assert_eq!(entry["file"], "example");
    assert_eq!(entry["sha256"], pin);
    assert_eq!(entry["sourceBytes"], source.len());
    assert_eq!(entry.get("source"), Some(&serde_json::Value::Null));

    // The guest escapes each control byte with four lowercase hex digits.
    // Reinserting the original text must reproduce both lines byte for byte.
    let quoted = serde_json::to_string(source)?.replace("\\r\\n", "\\u000d\\u000a");
    let restored = record.replacen(
        &format!(r#""source":null,"sourceBytes":{},"rules":"#, source.len()),
        &format!(r#""source":{quoted},"rules":"#),
        1,
    );
    assert_eq!(
        run(&["index-entry", "example", "json", &pin], "", 0)?,
        restored.as_bytes()
    );
    assert_eq!(fs::read(&file)?, source.as_bytes());
    assert!(run(&["index-entry", "example", "metadata", ""], "", 2)?.is_empty());
    fs::write(&file, "(module)")?;
    assert!(run(&args, "", 2)?.is_empty());
    fs::write(&file, "(module")?;
    assert!(run(&["index-entry", "example", "meta", ""], "", 2)?.is_empty());
    Ok(())
}

fn private_indices(dir: &Scratch, run: &mut ToolCommand<'_>) -> Result<()> {
    let file = dir.0.join("example");
    // Function 2 is private. Offset 2 in the element segment
    // remains a table position, as in check-private-helper-indices.mjs.
    let source = concat!(
        "(module ;; 𝄞\r\n  (macro $private nop)\r\n",
        "  (func $init nop) (func $run call 0) (start 1)\r\n",
        "  (table 4 funcref) (elem (table 0) (i32.const 2) func 0 1))",
    );
    fs::write(&file, source)?;
    let bytes = run(&["expand", "example"], "", 0)?;
    let expanded: serde_json::Value = serde_json::from_slice(&bytes)?;
    let text = expanded["text"].as_str().unwrap();
    assert!(text.contains("(func $run call 0) (start 1)"));
    assert!(text.contains("(elem (table 0) (i32.const 2) func 0 1)"));
    assert!(text.contains("(func $__watt_0"));
    for (old, new) in [
        ("call 0", "call 0x0_2"),
        ("start 1", "start 2"),
        ("func 0 1", "func 0 2"),
    ] {
        let bad = source.replace(old, new);
        let at = bad.find(new).unwrap() + new.rfind(' ').unwrap() + 1;
        fs::write(&file, &bad)?;
        assert!(run(&["expand", "example"], "", 2)?.is_empty());
        let failure = run(&["query-input", "example"], "", 0)?;
        assert_eq!(
            std::str::from_utf8(&failure)?,
            format!("EFunction index cannot select a generated helper. near byte {at}")
        );
    }

    // Two escaped names already occupy the first two helper candidates.
    fs::write(
        &file,
        r#"(module
  (func $"__watt_\u{30}_")
  (func $"__watt_\30")
  (macro $seven (result i32) (i32.const 7))
  (func (result i32) ($"\73even")))"#,
    )?;
    let report = run(&["expand", "example"], "", 0)?;
    let expanded: serde_json::Value = serde_json::from_slice(&report)?;
    let text = expanded["text"].as_str().unwrap();
    assert!(text.contains("(call $__watt_0__)"));
    assert!(text.contains("(func $__watt_0__ (result i32) (i32.const 7))"));
    Ok(())
}

fn simd_hint_lines(dir: &Scratch, run: &mut ToolCommand<'_>) -> Result<()> {
    use serde_json::{json, Value};

    let file = dir.0.join("simd-probe.wat");
    let add = r#"(module
  (func $sum (param $v i32)
    (local $a i32) (local $b i32) (local $c i32) (local $d i32)
    (local.set $a (i32.add (local.get $v) (local.get $v)))
    (local.set $b (i32.add (local.get $v) (local.get $v)))
    (local.set $c (i32.add (local.get $v) (local.get $v)))
    (local.set $d (i32.add (local.get $v) (local.get $v)))))"#;
    let loads = include_str!("simd-reads.wat.txt");
    let stores = include_str!("simd-writes.wat.txt");
    // File-backed lint can encounter malformed bytes inside a comment.
    // Even a visible prefix must not make a broken reason suppress a hint.
    let (head, tail) = stores.split_at(stores.find("(i32.store ").unwrap());
    let malformed: &[&[u8]] = &[
        b";; @lint-ignore SIMD_I32_STORE_QUAD: measured \xe2\x82", // truncated
        b";; @lint-ignore SIMD_I32_STORE_QUAD: measured \xc3x",    // bad continuation
        b";; @lint-ignore SIMD_I32_STORE_QUAD: measured \xed\xa0\x80", // surrogate
        b";; @lint-ignore SIMD-I32_STORE_QUAD: measured",          // invalid rule character
    ];
    for &directive in malformed {
        let input = [head.as_bytes(), directive, b"\n    ", tail.as_bytes()].concat();
        fs::write(&file, &input)?;
        let report: Value = serde_json::from_slice(&run(
            &[
                "lint",
                "simd-probe.wat",
                "--simd-hints",
                "--json",
                "--strict",
            ],
            "",
            0,
        )?)?;
        assert_eq!(report["hints"][0]["code"], "SIMD_I32_STORE_QUAD");
        let audit = &report["lint_ignores"][0];
        assert_eq!(audit["status"], "malformed");
        assert_eq!(audit["reason"], "");
        assert!(audit.get("target").is_none());
        assert_eq!(audit["span"]["start"], head.len());
        assert_eq!(audit["span"]["end"], head.len() + directive.len());
        assert_eq!(fs::read(&file)?, input);
    }
    let narrow = |width| {
        let op = format!("i32.store{}", width * 8);
        let args = "(i32.const 65520) (local.get $v)";
        let mut body = format!("(module (memory 1) (func (param $v i32) ({op} {args})");
        for offset in (width..16).step_by(width) {
            body.push_str(&format!("\n({op} offset={offset} {args})"));
        }
        format!("{body}))")
    };
    let bytes: &str = &narrow(1);
    let halves: &str = &narrow(2);
    let packed = "v128.store";
    let mut expected = Vec::new();
    for (source, code, op, lanes, advice) in [
        (add, "SIMD_I32_QUAD", "i32.add", 4, "i32x4.add"),
        (loads, "SIMD_I32_LOAD_QUAD", "i32.load", 4, "v128.load"),
        (stores, "SIMD_I32_STORE_QUAD", "i32.store", 4, packed),
        (bytes, "SIMD_I8_STORE_GROUP", "i32.store8", 16, packed),
        (halves, "SIMD_I16_STORE_GROUP", "i32.store16", 8, packed),
    ] {
        fs::write(&file, source)?;
        let plain: Value =
            serde_json::from_slice(&run(&["lint", "simd-probe.wat", "--json"], "", 0)?)?;
        let mut view: Value = serde_json::from_slice(&run(
            &[
                "lint",
                "simd-probe.wat",
                "--simd-hints",
                "--json",
                "--strict",
            ],
            "",
            0,
        )?)?;
        let hints = view.as_object_mut().unwrap().remove("hints").unwrap();
        assert_eq!(view, plain);
        assert_eq!(hints.as_array().unwrap().len(), 1);
        assert_eq!(hints[0]["code"], code);
        assert_eq!(hints[0]["op"], op);
        assert_eq!(hints[0]["lanes"], lanes);
        if lanes > 4 {
            let start = source.find("(i32.store").unwrap();
            assert_eq!(
                hints[0]["span"],
                json!({"start": start, "end": source.len() - 2, "line": 1, "column": start + 1})
            );
        }
        assert!(hints[0]["message"].as_str().unwrap().contains(advice));
        let text = run(
            &["lint", "simd-probe.wat", "--simd-hints", "--strict"],
            "",
            0,
        )?;
        let text = std::str::from_utf8(&text)?;
        assert!(text.contains(code) && text.contains(advice));
        assert_eq!(fs::read_to_string(&file)?, source);
        if lanes > 4 {
            let start = hints[0]["span"]["start"].as_u64().unwrap() as usize;
            let annotated = format!(
                "{};; @lint-ignore {code}: measured cost\n    {}",
                &source[..start],
                &source[start..]
            );
            fs::write(&file, annotated)?;
            let report: Value =
                serde_json::from_slice(&run(&["simd-review", "simd-probe.wat"], "", 0)?)?;
            assert_eq!(report["hints"], json!([]));
            assert_eq!(report["lint_ignores"][0]["code"], code);
            assert_eq!(report["lint_ignores"][0]["status"], "suppressed");
        }
        expected.push(hints);
    }

    // Advisory directives are tested in the same source-tool process harness.
    for (source, marker, code) in [
        (add, "    (local.set $a", "SIMD_I32_QUAD"),
        (loads, "    (; μ ;) (local.set $a", "SIMD_I32_LOAD_QUAD"),
        (stores, "    (i32.store (", "SIMD_I32_STORE_QUAD"),
    ] {
        let marker = marker.replace("(; μ ;) ", "");
        let annotated = source.replace("(; μ ;) ", "").replacen(
            &marker,
            &format!("    ;; @lint-ignore {code}: λ ja 🚀\n{marker}"),
            1,
        );
        fs::write(&file, annotated.as_bytes())?;
        let report: Value =
            serde_json::from_slice(&run(&["simd-review", "simd-probe.wat"], "", 0)?)?;
        assert_eq!(report["hints"], json!([]));
        assert_eq!(report["lint_ignores"][0]["code"], code);
        assert_eq!(report["lint_ignores"][0]["status"], "suppressed");
        if code == "SIMD_I32_STORE_QUAD" {
            // The public text and JSON renderers must locate the same comment
            // and the same suppressed operation as the internal review.
            let lint = ["lint", "simd-probe.wat", "--simd-hints", "--strict"];
            let mut json_args = lint.to_vec();
            json_args.push("--json");
            let public: Value = serde_json::from_slice(&run(&json_args, "", 0)?)?;
            assert_eq!(public["hints"], json!([]));
            assert_eq!(public["lint_ignores"], report["lint_ignores"]);
            let text = String::from_utf8(run(&lint, "", 0)?)?;
            assert!(
                text.contains(&format!(
                    "lint-ignore {code} suppressed λ ja 🚀 target simd-probe.wat:4:5"
                )),
                "{text}"
            );
            assert_eq!(fs::read_to_string(&file)?, annotated);
        }
    }
    for (directive, status) in [
        (";; @lint-ignore SIMD_I32_LOAD_QUAD: wrong rule", "unmatched"),
        (";; @lint-ignore SIMD_UNKNOWN: unknown rule", "unknown"),
        (";; @lint-ignore SIMD_I32_STORE_QUAD: ", "malformed"),
        (";; @lint-ignore", "malformed"),
        (";; @lint-ignore SIMD_I32_STORE_QUAD", "malformed"),
        (";; @lint-ignore SIMD_I32_STORE_QUAD: first\n    ;; @lint-ignore SIMD_I32_STORE_QUAD: second", "duplicate"),
        (";; @lint-ignore SIMD_I32_STORE_QUAD: stale\n    ;; intervening comment", "unmatched"),
        (";; @lint-ignore SIMD_I32_STORE_QUAD: \u{0085}", "malformed"),
        (";; @lint-ignore SIMD_I32_STORE_QUAD: visible\u{009b}prose", "malformed"),
        (";; @lint-ignore SIMD_I32_STORE_QUAD: visible\u{202e}prose", "malformed"),
        (";; @lint-ignore SIMD_I32_STORE_QUAD: \u{200b}\u{fe0f}", "malformed"),
    ] {
        let annotated = stores.replacen("    (i32.store (", &format!("    {directive}\n    (i32.store ("), 1);
        fs::write(&file, annotated.as_bytes())?;
        let report: Value = serde_json::from_slice(&run(&["simd-review", "simd-probe.wat"], "", 0)?)?;
        assert_eq!(report["hints"][0]["code"], "SIMD_I32_STORE_QUAD");
        assert_eq!(report["lint_ignores"][0]["status"], status);
    }
    // The integrated loop rules share the active and dismissed span builder.
    let byte = include_str!("simd-byte-equal.wat.txt");
    let endian = include_str!("../experiments/simd-endian-hint/positive.wat");
    for (source, marker, rule) in [
        (byte, "    (; θ ;) (loop $more", "SIMD_BYTE_EQUAL"),
        (endian, "    (loop $words", "SIMD_ENDIAN32_BLOCK"),
    ] {
        let marker = marker.replace("(; θ ;) ", "");
        let annotated = source.replace("(; θ ;) ", "").replacen(
            &marker,
            &format!("    ;; @lint-ignore {rule}: λ measured cost\n{marker}"),
            1,
        );
        fs::write(&file, annotated.replace("@lint-ignore", "@lint-offset"))?;
        let active: Value =
            serde_json::from_slice(&run(&["simd-review", "simd-probe.wat"], "", 0)?)?;
        fs::write(&file, &annotated)?;
        let dismissed: Value =
            serde_json::from_slice(&run(&["simd-review", "simd-probe.wat"], "", 0)?)?;
        assert_eq!(dismissed["hints"], json!([]));
        assert_eq!(dismissed["lint_ignores"][0]["code"], rule);
        assert_eq!(
            dismissed["lint_ignores"][0]["target"],
            active["hints"][0]["span"]
        );
    }
    let compiler = include_str!("../bootstrap/compiler.watt");
    let start = compiler.find("  (func $equal ").unwrap();
    let end = compiler[start..].find("\n\n").unwrap() + start;
    let block = format!("(module (memory 1) {})", &compiler[start..end]);
    fs::write(&file, &block)?;
    let active: Value = serde_json::from_slice(&run(&["simd-review", "simd-probe.wat"], "", 0)?)?;
    assert_eq!(active["hints"][0]["code"], "SIMD_BYTE_EQUAL");
    for rejected in [
        block.replace("$done", "$more"),
        byte.replace(
            "(local.get $b) (local.get $n)",
            "(local.get $b) (local.get $a)",
        ),
        // Keep the record counts but move address arithmetic to a different operand.
        byte.replace("(i32.add (local.get $a) (local.get $n))", "(local.get $a)")
            .replace("(local.get $b)", "(i32.add (local.get $b) (i32.const 1))"),
        endian
            .replace("(i32.add (local.get $p) (local.get $i))", "(local.get $p)")
            .replace(
                "offset=50500 (local.get $i)",
                "offset=50500 (i32.add (local.get $i) (i32.const 4))",
            ),
        // The source-only review must also decline a draft with duplicate parameters.
        byte.replace("$b", "$a"),
        endian.replace("(result i32) (local $i i32)", "(param $i i32) (result i32)"),
        endian.replace("(param $p i32) (result i32)", "(result i32) (local $p i32)"),
        include_str!("../experiments/simd-endian-hint/negative-quoted-helper.wat").to_owned(),
        include_str!("../experiments/simd-endian-hint/negative-import-source.wat").to_owned(),
        include_str!("../experiments/simd-endian-hint/negative-partial-write-trap.wat").to_owned(),
    ] {
        fs::write(&file, rejected)?;
        let report: Value =
            serde_json::from_slice(&run(&["simd-review", "simd-probe.wat"], "", 0)?)?;
        assert_eq!(report["hints"], json!([]));
    }
    let stores_function = stores.trim_end().split_once("(func").unwrap().1;
    let mixed = format!(
        "{}\n  (func{stores_function}",
        loads.trim_end().strip_suffix(')').unwrap()
    );
    fs::write(&file, &mixed)?;
    let hints: Value = serde_json::from_slice(&run(&["simd-hints", "simd-probe.wat"], "", 0)?)?;
    assert_eq!(hints[0], expected[1][0]);
    assert_eq!(hints[1]["code"], "SIMD_I32_STORE_QUAD");
    assert!(hints[0]["span"]["start"].as_u64() < hints[1]["span"]["start"].as_u64());
    assert_eq!(hints.as_array().unwrap().len(), 2);

    let warning = format!(
        "{} i32.const 1 i32.const 0 i32.add drop))",
        add.strip_suffix("))").unwrap()
    );
    fs::write(&file, warning)?;
    let report: Value = serde_json::from_slice(&run(
        &[
            "lint",
            "simd-probe.wat",
            "--simd-hints",
            "--json",
            "--strict",
        ],
        "",
        1,
    )?)?;
    assert_eq!(report["hints"], expected[0]);
    assert_eq!(report["diagnostics"][0]["code"], "REDUNDANT_ADD_ZERO");
    let failure: Value = serde_json::from_slice(&run(
        &[
            "checked-query",
            "simd-probe.wat",
            "type mismatch",
            "lint",
            "--simd-hints",
            "--json",
        ],
        "",
        1,
    )?)?;
    assert_eq!(failure["hints"], json!([]));
    assert!(failure["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .any(|issue| issue["code"] == "INVALID_SOURCE"));

    // The private analysis receives immutable source after the host check.
    // Probe malformed drafts here as well so skipped shapes stay inert.
    for source in [
        add.replace("(param $v i32)", "(param $\"v\" i32)"),
        add.replace("(param $v i32)", "(param $v)"),
        add.replace("(param $v i32)", "(param $v i64)"),
        add.replace("(param $v i32)", "(type 0) (param $v i32)"),
        add.replacen("(local.get $v)", "(local.get 0)", 1),
        add.replacen("(local.get $v)", "(local.get $a)", 1),
        add.replacen("(local.get $v)", "(local.get)", 1),
        add.replace("(local.set $d", "(local.set $c"),
        add.replacen(
            "(i32.add (local.get $v) (local.get $v))",
            "(i32.add (local.get $v))",
            1,
        ),
        loads.replace("1 1)", "1 1) (memory $other 1)"),
        loads.replace(
            "(memory $m (export \"memory\") 1 1)",
            "(import \"env\" \"memory\" (memory 1))",
        ),
        loads.replace("1 1)", "1 1 shared)"),
        loads.replace("1 1)", "i64 1)"),
        loads.replace("offset=8", "offset=6"),
        loads.replace("offset=8", "align=1"),
        loads.replace("offset=8", "offset=bad"),
        // A type use can supply bindings outside the function header.
        // Keep the four stores unchanged and require a conservative result.
        stores
            .replace(
                "(module",
                "(module (type $sig (func (param i32 i32 i32 i32)))",
            )
            .replace("(param $a i32)", "(type $sig) (param $a i32)"),
        stores.replace("65520", "65521"),
        stores.replace("offset=12", "offset=8"),
        stores.replace("(i32.const 65520)", "(local.get $a)"),
        stores.replace("(local.get $d)", "(i32.load (i32.const 65520))"),
        bytes.replace("65520", "65521"),
        halves.replace("65520", "65521"),
        bytes.replace("offset=15", "offset=14"),
        halves.replace("offset=14", "offset=12"),
        bytes.replace("i32.store8 offset=8", "i32.store16 offset=8"),
        halves.replace("i32.store16 offset=8", "i32.store8 offset=8"),
    ] {
        fs::write(&file, &source)?;
        let hints: Value = serde_json::from_slice(&run(&["simd-hints", "simd-probe.wat"], "", 0)?)?;
        assert_eq!(hints, json!([]), "{source}");
    }

    fs::write(&file, loads.replace("1 1)", "1)"))?;
    let implicit_maximum: Value =
        serde_json::from_slice(&run(&["simd-hints", "simd-probe.wat"], "", 0)?)?;
    assert_eq!(implicit_maximum[0]["code"], "SIMD_I32_LOAD_QUAD");
    for (ty, count, code, folded) in [
        ("i64", 2, "SIMD_I64_PAIR", false),
        ("f32", 4, "SIMD_F32_QUAD", true),
        ("f64", 2, "SIMD_F64_PAIR", true),
    ] {
        let result = format!("(result {})", vec![ty; count].join(" "));
        let locals = (0..count)
            .map(|i| format!("(local $out{i} {ty})"))
            .collect::<Vec<_>>()
            .join(" ");
        let lanes = (0..count)
            .map(|i| format!("(local.set $out{i} ({ty}.add (local.get $a) (local.get $b)))"))
            .collect::<Vec<_>>()
            .join(" ");
        let outputs = (0..count)
            .map(|i| {
                if folded {
                    format!("(local.get $out{i})")
                } else {
                    format!("local.get $out{i}")
                }
            })
            .collect::<Vec<_>>()
            .join(" ");
        let source = format!(
            "(module (func (param $a {ty}) (param $b {ty}) {result} {locals} {lanes} {outputs}))"
        );
        fs::write(&file, &source)?;
        let hints: Value = serde_json::from_slice(&run(&["simd-hints", "simd-probe.wat"], "", 0)?)?;
        assert_eq!(hints.as_array().unwrap().len(), 1);
        assert_eq!(hints[0]["code"], code);
        let text = run(
            &["lint", "simd-probe.wat", "--simd-hints", "--strict"],
            "",
            0,
        )?;
        assert!(std::str::from_utf8(&text)?.contains(code));
        let start = hints[0]["span"]["start"].as_u64().unwrap() as usize;
        let annotated = format!(
            "{};; @lint-ignore {code}: measured cost\n    {}",
            &source[..start],
            &source[start..]
        );
        fs::write(&file, annotated)?;
        let report: Value =
            serde_json::from_slice(&run(&["simd-review", "simd-probe.wat"], "", 0)?)?;
        assert_eq!(report["hints"], json!([]));
        assert_eq!(report["lint_ignores"][0]["code"], code);
        assert_eq!(report["lint_ignores"][0]["status"], "suppressed");

        let reversed = outputs.replacen("$out0", "$out1", 1);
        fs::write(&file, source.replace(&outputs, &reversed))?;
        let hints: Value = serde_json::from_slice(&run(&["simd-hints", "simd-probe.wat"], "", 0)?)?;
        assert_eq!(hints, json!([]));
    }
    let loop_add = r#"(module (memory 1)
  (func (result i32) (local $p i32)
    (local.set $p (i32.const 16))
    (loop $next
      (i32.store (local.get $p) (i32.add (i32.load (local.get $p)) (i32.const -3)))
      (local.set $p (i32.add (local.get $p) (i32.const 4)))
      (br_if $next (i32.lt_u (local.get $p) (i32.const 64))))
    (local.get $p)))"#;
    let anonymous = loop_add
        .replace("(loop $next", "(loop")
        .replace("br_if $next", "br_if 0")
        .replace("i32.const -3", "i32.const 1");
    for source in [loop_add, &anonymous] {
        fs::write(&file, source)?;
        let hints: Value = serde_json::from_slice(&run(&["simd-hints", "simd-probe.wat"], "", 0)?)?;
        assert_eq!(hints.as_array().unwrap().len(), 1);
        assert_eq!(hints[0]["code"], "SIMD_I32_ARRAY_ADD");
        assert_eq!(hints[0]["span"]["start"], source.find("(loop").unwrap());
        let annotated = source.replacen(
            "(loop",
            ";; @lint-ignore SIMD_I32_ARRAY_ADD: measured cost\n    (loop",
            1,
        );
        fs::write(&file, annotated)?;
        let report: Value =
            serde_json::from_slice(&run(&["simd-review", "simd-probe.wat"], "", 0)?)?;
        assert_eq!(report["hints"], json!([]));
        assert_eq!(report["lint_ignores"][0]["code"], "SIMD_I32_ARRAY_ADD");
        assert_eq!(report["lint_ignores"][0]["status"], "suppressed");
        fs::write(&file, source)?;
    }
    let text = run(
        &["lint", "simd-probe.wat", "--simd-hints", "--strict"],
        "",
        0,
    )?;
    assert!(std::str::from_utf8(&text)?.contains("v128.store"));
    for source in [
        loop_add.replace(
            "i32.load (local.get $p)",
            "i32.load offset=4 (local.get $p)",
        ),
        loop_add.replace("i32.load (local.get $p)", "i32.load (i32.const 16)"),
        loop_add.replace("(local.set $p (i32.add", "(local.set $q (i32.add"),
        loop_add.replace("i32.const -3", "i32.const -2147483649"),
        loop_add.replace("i32.const -3", "i32.const -3 0"),
        loop_add.replace("i32.const 64", "i32.const 60"),
        // The range proof applies only to an unsigned loop condition.
        loop_add.replace("i32.lt_u", "i32.lt_s"),
    ] {
        fs::write(&file, &source)?;
        let hints: Value = serde_json::from_slice(&run(&["simd-hints", "simd-probe.wat"], "", 0)?)?;
        assert_eq!(hints, json!([]), "{source}");
    }
    assert!(run(
        &["lint", "simd-probe.wat", "--simd-hints", "--style"],
        "",
        2
    )?
    .is_empty());
    assert!(run(
        &["lint", "simd-probe.wat", "--simd-hints", "--simd-hints"],
        "",
        2
    )?
    .is_empty());
    include!("interleave/guest-lines.rs");
    Ok(())
}

#[test]
fn shell_and_tools_source_lines() -> Result<()> {
    let engine = Engine::new(wasmtime::Config::new().consume_fuel(true))?;
    let dir = Scratch::new("tools");
    fs::write(dir.0.join("src"), "data")?;
    for (name, source) in [
        ("shell.watt", include_str!("../bootstrap/shell.watt")),
        ("tools.watt", include_str!("../bootstrap/tools.watt")),
        ("library.watt", include_str!("../bootstrap/library.watt")),
        ("source.watt", include_str!("../bootstrap/source.watt")),
    ] {
        // Exercise real memory.grow with a short excerpt. Keep all writes
        // below the coverage page by shortening only the initial grant.
        let instrumented_source = source.replace(
            "(local.set $frame (global.get $write_at))",
            "(local.set $frame (global.get $write_at)) (global.set $write_limit (i32.add (local.get $frame) (i32.const 16)))",
        );
        // A 320-byte region table holds sixteen duplicate regions.
        // This exercises its boundary without saturating the parser first.
        let instrumented_source = instrumented_source.replace(
            "(global $copy_region_end i32 (i32.const 10551296))",
            "(global $copy_region_end i32 (i32.const 8520000))",
        );
        let (bytes, base, lines) = instrument(&instrumented_source)?;
        check_data_ranges(name, &bytes)?;
        let mut missing = lines.clone();
        let module = Module::from_binary(&engine, &bytes)?;
        let (profiles, requests) = std::sync::mpsc::channel();
        let mut run = |args: &[&str], input: &str, status: i32| -> Result<Vec<u8>> {
            let out = MemoryOutputPipe::new(65536);
            let mut builder = WasiCtxBuilder::new();
            builder
                .arg(name)
                .args(args)
                .stdin(MemoryInputPipe::new(input.as_bytes().to_vec()))
                .stdout(out.clone())
                .preopened_dir(&dir.0, "/home", FsPerms::ReadWrite)?;
            let mut store = Store::new(&engine, builder.build_p1());
            store.set_fuel(10_000_000)?;
            let mut linker = Linker::new(&engine);
            p1::add_to_linker_sync(&mut linker, |ctx| ctx)?;
            let lint_batch = args.first() == Some(&"--lint-batch");
            // Capture borrowed argv while the command line is still live.
            let record = input.starts_with("profile ").then(|| profiles.clone());
            linker.func_wrap(
                "watt_host_v1",
                "launch",
                move |mut caller: wasmtime::Caller<'_, p1::WasiP1Ctx>,
                      mode: i32,
                      argc: u32,
                      argv: u32| {
                    if let Some(record) = &record {
                        assert_eq!(mode, 3);
                        let memory = caller.get_export("memory").unwrap().into_memory().unwrap();
                        let bytes = memory.data(&caller);
                        let words = bytes[argv as usize..(argv + 4 * argc) as usize]
                            .as_chunks::<4>()
                            .0
                            .iter()
                            .map(|word| {
                                let at = u32::from_le_bytes(*word) as usize;
                                std::ffi::CStr::from_bytes_until_nul(&bytes[at..])
                                    .unwrap()
                                    .to_str()
                                    .unwrap()
                                    .to_owned()
                            })
                            .collect::<Vec<_>>();
                        record.send(words).unwrap();
                    }
                    match mode {
                        4 if lint_batch => 2,
                        20 if lint_batch => 1,
                        _ => i32::from(mode == 1),
                    }
                },
            )?;
            let snapshot = args.first() == Some(&"snapshot");
            let transfer = matches!(args.first(), Some(&"put" | &"preview"));
            let paths = args.first() == Some(&"list");
            linker.func_wrap(
                "watt_host_v1",
                "name",
                move |mut caller: wasmtime::Caller<'_, p1::WasiP1Ctx>, i: u32, p: u32| {
                    let bytes: &[u8] = match (i, paths) {
                        (0, _) if transfer => &[b'a'; 64],
                        (1..=2, _) if transfer => b"4",
                        (3, _) if transfer => b"1",
                        (0, _) if snapshot => &[b'a'; 64],
                        (1, _) if snapshot => b"demo.watt",
                        (2, _) if snapshot => b"src",
                        (0, _) => b"src",
                        (1, true) => b"sub/a\"b",
                        _ => return 0,
                    };
                    let memory = caller.get_export("memory").unwrap().into_memory().unwrap();
                    memory.write(&mut caller, p as usize, bytes).unwrap();
                    bytes.len() as i32
                },
            )?;
            let instance = linker.instantiate(&mut store, &module)?;
            let result = instance
                .get_typed_func::<(), ()>(&mut store, "_start")?
                .call(&mut store, ())
                .map_err(anyhow::Error::from);
            let actual = match result {
                Ok(()) => 0,
                Err(err) => err.downcast::<I32Exit>()?.0,
            };
            assert_eq!(actual, status, "{name} {args:?}");
            let memory = instance.get_memory(&mut store, "memory").unwrap();
            missing.retain(|line| memory.data(&store)[base + line] == 0);
            Ok(out.contents().to_vec())
        };
        if name == "shell.watt" {
            run(
                &["query", "src", "--type", "Coast", "--format", "json"],
                "",
                0,
            )?;
            run(
                &["query", "src", "--type", "Coast", "--format", "source"],
                "",
                2,
            )?;
            run(&["query", "src", "--type", "--stdin"], "", 2)?;
            run(&["doc", "src", "--type", "Coast"], "", 2)?;
            let batch = ["--lint-batch"];
            run(&batch, "pwd\n", 2)?;
            run(&batch, "lint main.watt --json\n", 0)?;
            run(&batch, "lint a --style --source-only --strict\nexit\n", 1)?;
            run(
                &batch,
                "lint a\nwatt lint b --style --source-only --strict",
                2,
            )?;
            run(&["bench", "x", "--emit-wasm", "-o", "y.wasm"], "", 0)?;
            run(
                &["bench", "--emit-wasm", "x", "--suite", "s", "-o", "y.wasm"],
                "",
                0,
            )?;
            // The first request keeps its original ten words. A new
            // operation ensures older hosts cannot drop trailing values.
            run(
                &[],
                "profile x\nprofile x --arg 42 --invoke sum --arg -1 --json\n",
                0,
            )?;
            assert_eq!(
                requests.try_recv()?,
                ["profile", "", "x", "main", "1", "", "", "", "", ""]
            );
            assert_eq!(
                requests.try_recv()?,
                ["profile2", "", "x", "sum", "1", "json", "", "", "", "", "42", "-1"]
            );
            run(
                &[],
                &format!("profile x{} --json\n", " --arg -1".repeat(36)),
                0,
            )?;
            assert_eq!(requests.try_recv()?.len(), 46);
            // The fixed header and the operand terminator take 25 bytes.
            run(&[], &format!("profile x --arg {}\n", "0".repeat(3559)), 0)?;
            assert_eq!(requests.try_recv()?[10].len(), 3559);
            run(&[], &format!("profile x --arg {}\n", "0".repeat(3560)), 2)?;
            assert!(requests.try_recv().is_err());
            for line in [
                "profile x --pprof a.pb --root src --report counts.json --invoke f --iterations 2 --no-sampling --json",
                "bench x --json --iterations 7 --samples 3 --seed 18446744073709551615 --max-ns 0 --report a.json",
                "--compiler private.wasm bench x --target app.wasm",
                "bench x --suite s",
                "bench --recheck a.json --max-ns 1",
                "bench --baseline b.json x --baseline-target prev --root src",
                "bench x --root src --emit-wasm -o test.wasm",
            ] { run(&[], &format!("{line}\n"),0)?; }
            for command in [
                "build x -o",
                "build x -o --json",
                "build x -o --strip-custom",
                "build x --strip-custom --strip-custom",
                "profile x --pprof --typo.pb",
                "profile x --report --typo.json",
                "profile x --pprof a.json",
                "profile x --iterations 101",
                "profile x --unknown y",
                "profile x --arg",
                "profile x --arg --json",
                "profile x --arg -o",
                "profile x --arg ''",
                "profile2 x --arg 42",
                "bench x --baseline old --baseline old",
                "bench x --baseline-target x",
                "bench x --baseline b --emit-wasm -o x.wasm",
                "bench x --recheck saved --max-ns 1",
                "bench --recheck saved --max-ns 1 --baseline a",
                "bench --recheck saved --max-ns 1 --samples 3",
                "bench --recheck saved",
                "bench --recheck saved --seed 1 --max-ns 1",
                "bench x --json --json",
                "bench x --seed 18446744073709551616",
                "bench x --iterations 0",
                "bench x --samples 32",
                "bench x --samples 2 --samples 3",
                "bench x --seed invalid",
                "bench x --target y --suite s",
                "bench x --report x.watt",
                "bench x --iterations 5 --emit-wasm -o x.wasm",
                "bench x -o y.wasm",
                "bench x --emit-wasm",
                "bench x --emit-wasm -o a.json",
                "bench x --coverage --emit-wasm -o a.wasm",
            ] {
                run(&[], &format!("{command}\n"), 2)?;
            }
            run(
                &[],
                "\nls\ncat x\ncp x y\nbuild x y\ntest a b c\ntest a b c report.json\ncheck c b\nexec b x\nexit\n",
                0,
            )?;
            run(&[], "  ls", 0)?;
            run(
                &["repl"],
                "i32.const 7\n:check i64 i64.const 2\nunreachable\n:quit\n",
                0,
            )?;
            run(&[], "repl\nf32 f32.const 1\n:quit\npwd\n", 0)?;
            run(&["repl", "(i32.const 2)"], "", 0)?;
            for line in [
                "repl i32.const (; \" (; ;) ;) 7 ;; )\r\n",
                "watt repl :check\t\ti64 i64.const 2\n",
                r#"repl (local $"a\" )" i32) i32.const 5 local.tee $"a\" )""#,
                "repl 'i32.const 3'  \n",
            ] {
                assert!(run(&[], line, 0)?.is_empty(), "{line}");
            }
            for bad in [
                ") (",
                ";;",
                "(",
                "1 ;",
                "(;",
                "i32.const 1 ;;\n2",
                "\"unfinished",
                "x \"\\",
            ] {
                assert!(String::from_utf8(run(&["repl", bad], "", 0)?)?.contains("diagnostic"));
            }
            for line in [
                "generate 'Add one' to x --output=a.watt --use math.watt --suite test.watt",
                "generate --output new.watt -- -one",
                "generate x --iterations=32 --session=progress.json --resume --output app.watt",
                "optimize --use=lib.watt --use add.watt --suite=t.watt main.watt",
                "optimize",
            ] {
                run(&[], line, 0)?;
            }
            for line in [
                "optimize --iterations=0",
                "optimize --iterations=33",
                "optimize --iterations=x",
                "optimize --iterations 2 --iterations 3",
                "optimize --session a --session b",
                "optimize --resume",
                "optimize --resume --resume --session a.json",
                "generate task",
                "generate --output new.watt",
                "generate x --output a.watt --output b.watt",
                "optimize a.watt b.watt",
                "optimize --output a.watt",
                "optimize --suite a --suite b",
                "optimize --use",
                "generate task --unknown y",
                "generate --use --suite",
                "optimize --use=",
                "optimize --use a --use a --use a --use a --use a --use a --use a --use a --use a",
            ] {
                run(&[], line, 2)?;
            }
            run(
                &[],
                "review --architecture a.watt b.watt --json --approve rev --mcp-port=1234",
                0,
            )?;
            run(&[], "lint --json a.wat --duplicates b.watt", 0)?;
            for line in [
                "lint --duplicates a.watt --json",
                "lint --duplicates a.watt b.watt",
                "lint --duplicates --duplicates --json a.watt b.watt",
                "lint --duplicates --json --json a.watt b.watt",
                "lint --duplicates --strict --json a.watt b.watt",
                "review --architecture a.watt",
                "review --architecture --json --json",
                "review --architecture --approve",
                "review --architecture --approve --json",
                "review --architecture --approve a --approve b",
                "review --architecture --unknown x",
            ] {
                run(&[], line, 2)?;
            }
            run(&["explain"], "", 0)?;
            run(
                &[],
                "explain --lines=2-3 --question 'What is x?' --json --mcp-port 9001 -- a.watt\n",
                0,
            )?;
            for line in [
                "explain --lines 2 --lines 4",
                "explain --question x --question=y",
                "explain --mcp-port 1 --mcp-port 2",
                "explain --json --json",
                "explain a.watt b.watt",
                "explain --lines --json",
                "explain --lines=",
                "explain --unknown option",
                "explain --question",
            ] {
                run(&[], line, 2)?;
            }
            run(&["index"], "", 0)?;
            run(&["index", "a.watt"], "", 0)?;
            run(&["index", "a.watt", "--root=dir", "--claims=b.watt"], "", 0)?;
            run(&[], &format!("index {}", "x".repeat(3575)), 2)?;
            run(
                &[
                    "index",
                    "a.watt",
                    "--claims",
                    "b.watt",
                    "--benchmark",
                    "c.watt",
                    "--json",
                    "--root",
                    "dir",
                    "--",
                    "d.watt",
                ],
                "",
                0,
            )?;
            for args in [
                vec!["index", "--json"],
                vec!["index", "a.watt", "--json", "--json"],
                vec!["index", "--claims", "a", "--claims", "b"],
                vec!["index", "--root", "a", "--root", "b"],
                vec!["index", "--benchmark", "a", "--benchmark", "b"],
                vec!["index", "--root", "--json"],
                vec!["index", "--bad", "file"],
                vec!["index", "--root"],
                vec!["index", ""],
                vec!["index", "a\nb"],
            ] {
                run(&args, "", 2)?;
            }
            run(&["ls"], "", 0)?;
            let help = run(&["help"], "", 0)?;
            assert!(help.starts_with(b"WATT shell") && help.ends_with(b"disk changes.\n"));
            assert!(std::str::from_utf8(&help)?.contains("--simd-hints"));
            let lint_help = run(&["help", "lint"], "", 0)?;
            assert!(std::str::from_utf8(&lint_help)?.contains("--simd-hints"));
            run(
                &["lint", "src", "--simd-hints", "--strict", "--json"],
                "",
                0,
            )?;
            run(&["lint", "src", "--simd-hints", "--source-only"], "", 2)?;
            assert_eq!(help, run(&["--help"], "", 0)?);
            assert_eq!(help, run(&["-h"], "", 0)?);
            assert_eq!(help, run(&["watt"], "", 0)?);
            assert_eq!(
                run(&["-V"], "", 0)?,
                format!("watt {}\n", env!("CARGO_PKG_VERSION")).as_bytes()
            );
            let topic = run(&["help", "build"], "", 0)?;
            assert_eq!(topic, run(&["build", "demo.watt", "-h"], "", 0)?);
            assert!(topic.starts_with(b"Usage\n  watt build "));
            run(&["help", "disk", "create"], "", 0)?;
            assert!(String::from_utf8(run(&["help", "prove"], "", 0)?)?.contains("native CLI"));
            let pin = "a".repeat(64);
            run(
                &[
                    "disk",
                    "put",
                    "/home",
                    "dst",
                    "src",
                    "--dry-run",
                    "--revision",
                    &pin,
                ],
                "",
                0,
            )?;
            run(&["disk", "create", "--dir", "tree", "src"], "", 0)?;
            run(&["disk", "create", "--dir"], "", 2)?;
            run(&["disk", "create", "out.wdisk"], "", 0)?;
            run(&["disk", "create"], "", 2)?;
            run(&["disk", "create", "--bad"], "", 2)?;
            run(&["disk", "put", "dst", "src"], "", 0)?;
            run(&["disk", "put", "demo", "dst", "src", "--dry-run"], "", 0)?;
            run(&["disk", "put", "/home", "dst"], "", 2)?;
            run(&["disk", "put", "dst", "src", "--revision", "bad"], "", 2)?;
            run(
                &["disk", "put", "dst", "src", "--dry-run", "--dry-run"],
                "",
                2,
            )?;
            run(&["disk", "snapshot", "/home"], "", 0)?;
            run(&["disk", "snapshot", "--json"], "", 2)?;
            run(&["disk", "list"], "", 0)?;
            run(&["disk", "list", "/home", "--json"], "", 0)?;
            run(&["disk", "cat", "src"], "", 0)?;
            run(&["disk"], "", 2)?;
            run(&["disk", "list", "demo"], "", 0)?;
            run(&["disk", "list", "--json"], "", 0)?;
            run(&["disk", "list", "--bad"], "", 2)?;
            run(&["disk", "cat", "demo", "src"], "", 0)?;
            run(&["disk", "list", "demo", "bad"], "", 2)?;
            run(&["disk", "snapshot", "demo", "--json"], "", 2)?;
            run(&["disk", "cat", "a", "b", "c"], "", 2)?;
            run(&["disk", "cat"], "", 2)?;
            run(&["disk", "--help"], "", 0)?;
            run(&["disk", &"x".repeat(59)], "", 2)?;
            run(&["help", "disk", "lsit"], "", 2)?;
            run(&["buil"], "", 2)?;
            run(&["builx"], "", 2)?;
            run(&["builds"], "", 2)?;
            run(&["hélp"], "", 2)?;
            run(&["exec", "x", "--", "-h"], "", 0)?;
            run(&["exit", "wrong"], "", 2)?;
            run(&["--compiler", "dev.wasm", "test", "x"], "", 0)?;
            run(
                &[],
                "test a --coverage cov0.wasm cov1.wasm\ntest x --coverage --impl src\n",
                0,
            )?;
            run(&["test", "a", "--coverage", "--coverage"], "", 2)?;
            run(&["test", "a", "--coverage", "--target", "a.wasm"], "", 2)?;
            run(
                &["test", "a", "--coverage", "--emit-wasm", "-o", "b.wasm"],
                "",
                2,
            )?;
            run(&["--compiler", "dev.wasm"], "", 2)?;
            run(&["--compiler", "dev.wasm", "exec"], "", 2)?;
            run(&["run", "--wasi", "a.wasm", "--", "--help"], "", 0)?;
            run(&["run", "a.wasm", "--wasi"], "", 0)?;
            run(&["run", "--wasi"], "", 2)?;
            run(
                &["run", "--disk", "dev", "a.wasm", "--invoke", "add", "3"],
                "",
                0,
            )?;
            run(&["run", "a.wasm", "--disk", "dev", "--"], "", 2)?;
            run(
                &["run", "--disk", "dev", "--invoke", "f", "--invoke", "g"],
                "",
                2,
            )?;
            run(&["run", "--disk", "dev", "--disk", "dev"], "", 2)?;
            run(&["run", "--disk", "dev"], "", 2)?;
            run(&["run", "--disk"], "", 2)?;
            run(&["run", "--disk", "--bad"], "", 2)?;
            run(&["run", "--disk", "dev", "a.wat"], "", 2)?;
            run(
                &["test", "--disk", "dev", "s.wasm", "--target", "m.wasm"],
                "",
                0,
            )?;
            run(&["test", "--disk", "dev", "s.wasm"], "", 2)?;
            run(
                &["run", "--disk", "dev", "--wasi", "a.wasm", "--", "x"],
                "",
                0,
            )?;
            run(&["run", "--wasi", "--disk"], "", 2)?;
            run(&["run", "--wasi", "--wasi"], "", 2)?;
            run(&["run", "--wasi", "--disk", "--bad"], "", 2)?;
            run(&["run", "--wasi", "a.wat"], "", 2)?;
            run(&["run", "--wasi", "a.wasm", "--invoke"], "", 2)?;
            run(&["run", "a.wasm"], "", 1)?;
            run(&[], "watt check 'a b'\nbuild x -o y\nwatt run x --invoke f 1\ntest x\ncd dir\nrun\nbuild\n",0)?;
            run(&["--editor", "a.watt"], "test\n", 0)?;
            run(&["run", "x", "--invoke"], "", 2)?;
            run(&["check", "--root", "src", "src/main.watt"], "", 0)?;
            run(&["run", "--root", "src", "--disk", "dev", "x.wasm"], "", 2)?;
            run(&["check", "--root", "src"], "", 2)?;
            run(&["build", "--root", "--bad"], "", 2)?;
            run(
                &[
                    "build",
                    "--strip-custom",
                    "src/x",
                    "--root",
                    "src",
                    "-o",
                    "out.wasm",
                ],
                "",
                0,
            )?;
            run(&["build", "--strip-custom"], "", 0)?;
            run(&["run", "x", "--", "--wasi"], "", 2)?;
            run(&["run", "--invoke", "f", "x", "-4"], "", 0)?;
            run(&["build", "--help"], "", 0)?;
            run(&["doc", "--format", "tasks", "file", "--strict"], "", 0)?;
            run(&["doc", "file", "--json"], "", 0)?;
            run(&["doc", "file", "--json", "--format", "json"], "", 0)?;
            run(&["doc", "file", "--json", "--format", "tasks"], "", 2)?;
            run(&["doc", "file", "--format", "other"], "", 2)?;
            run(&["doc", "file", "--json", "--symbol", "f"], "", 2)?;
            run(&["doc", "file", "--json", "--stdin"], "", 2)?;
            run(
                &["doc", "--source-only", "--format", "tasks", "file"],
                "",
                0,
            )?;
            run(&["lint", "--style", "--source-only", "--strict"], "", 0)?;
            run(&["lint", "--style", "--strict", "--json"], "", 0)?;
            run(&["lint", "--json", "--json"], "", 2)?;
            run(&["lint", "example.watt", "--json"], "", 0)?;
            run(&["lint", "--source-only"], "", 2)?;
            run(&["doc", "--source-only", "--root", "."], "", 2)?;
            run(&["doc", "--source-only", "--source-only"], "", 2)?;
            run(&["doc", "--format"], "", 2)?;
            run(&["doc", "--format", "tasks", "--format", "tasks"], "", 0)?;
            run(
                &[
                    "lint", "--style", "--strict", "--format", "markdown", "--strict",
                ],
                "",
                2,
            )?;
            run(&["fmt", "--check"], "", 0)?;
            run(&["lint", "a", "b"], "", 2)?;
            run(&["lint", "--strict", "--style", "--strict"], "", 2)?;
            run(&["patch", "x"], "", 2)?;
            run(&["tool", "x"], "", 2)?;
            run(&["tool", "editor.wasm", "x"], "", 0)?;
            run(&["tool", "--disk", "tree", "editor.wasm", "x"], "", 0)?;
            run(&["tool", "a", "b", "--disk"], "", 2)?;
            run(&["tool", "--disk", "--write", "a", "b"], "", 2)?;
            run(&["tool", "--disk", "a", "--disk", "b", "c", "d"], "", 2)?;
            run(&["patch", "--disk", "tree", "a", "b"], "", 2)?;
            run(&["lsp"], "", 0)?;
            run(&["lsp", "extra"], "", 2)?;
            run(&["prove"], "", 2)?;
            run(&["patch", "--json", "x", "y", "--write"], "", 0)?;
            run(&["patch", "--write", "--write"], "", 2)?;
            run(&["patch", "--json", "--json"], "", 2)?;
            run(&["patch", "x", "y", "z"], "", 2)?;
            run(&["review", "x"], "", 0)?;
            run(&["review", "--root", "src", "x"], "", 0)?;
            run(&["fmt", "--root", ".", "x", "--write"], "", 0)?;
            run(&["doc", "--root", "."], "", 0)?;
            run(&["lint", "--external", "docs", "--json", "x"], "", 0)?;
            run(&["fmt", "--external", "docs"], "", 2)?;
            run(&["lint", "--root"], "", 2)?;
            run(&["fmt", "--root", ".", "--root", "."], "", 2)?;
            run(&["review", "x", "--root", "one", "--root", "two"], "", 2)?;
            run(&["expand"], "", 0)?;
            run(&["expand", "--unfused", "x"], "", 0)?;
            run(&["expand", "--unfused", "--unfused"], "", 2)?;
            run(&["expand", "--json", "--root", ".", "x"], "", 0)?;
            run(&["expand", "--json", "--json"], "", 2)?;
            run(&["expand", "--bad"], "", 2)?;
            run(&["query", "x"], "", 0)?;
            run(&["query", "--root", ".", "x", "--stdin"], "", 0)?;
            run(&["query", "x", "--stdin", "--stdin"], "", 2)?;
            run(&["query", "x", "--stdin", "--format", "source"], "", 0)?;
            run(&["query", "x", "--stdin", "--format", "tasks"], "", 2)?;
            run(
                &[
                    "query", "--select", "s", "--format", "json", "x", "--symbol", "f",
                ],
                "",
                0,
            )?;
            run(&["query", "--format", "json", "x", "--symbol", "f"], "", 0)?;
            run(&["query", "x", "--symbol", "f", "--symbol", "g"], "", 2)?;
            run(&["repl"], ":doc (module)\n:quit\n", 0)?;
            run(
                &[],
                "watt repl :doc (module (func (export \"x\")))\nrepl :doc (module)\n",
                0,
            )?;
            run(&[], "cat :doc plain\ncat x :doc plain\n:doc x\n", 2)?;
            run(&["repl", ":doc", &"x".repeat(3501)], "", 2)?;
            run(&[], "lint x --strict\nfmt x --write\nfmt x --check\n", 0)?;
            run(&[], "cat 'broken\n", 2)?;
            run(&["bad"], "", 2)?;
            run(&["test", "a", "b", "b"], "", 2)?;
            run(
                &["test", "--emit-wasm", "a", "-o", "b", "--report", "c"],
                "",
                0,
            )?;
            run(&["test", "a", "--target", "b"], "", 0)?;
            run(&["test", "--suite", "b", "a", "m", "s", "r"], "", 0)?;
            run(&["test", "a", "--suite", "b", "--target", "c"], "", 0)?;
            run(&["test", "a.wasm", "--suite", "b", "--target", "c"], "", 2)?;
            run(&["test", "a", "--suite", "b", "--suite", "c"], "", 2)?;
            run(&["test", "checks.watt", "--impl", "tests.wasm"], "", 0)?;
            run(&["test", "out.wasm", "--target", "lib.watt"], "", 0)?;
            run(&["test", "cases.wasm", "--target", "app.wasm"], "", 0)?;
            run(&["test", "a", "--impl", "b", "--target", "c"], "", 2)?;
            for args in [
                vec!["test", "a", "--unknown", "b"],
                vec!["test", "a", "-o", "b"],
                vec!["test", "a", "--emit-wasm"],
                vec!["test", "a", "--emit-wasm", "--emit-wasm"],
                vec!["test", "a", "--target"],
                vec!["test", "a", "--target", "--report"],
                vec!["test", "a", "--target", "b", "--target", "c"],
                vec!["test", "a", "--report", "b", "--report", "c"],
                vec!["test", "a", "-o", "b", "-o", "c"],
                vec!["test", "--emit-wasm", "a", "b", "c"],
                vec!["test", "a", "b", "c", "d", "--report", "e"],
            ] {
                run(&args, "", 2)?;
            }
        } else if name == "library.watt" {
            let catalog = r#"[{"id":"a","owner":"A","projects":[{"id":"p","files":[["f.watt","ÄÖΛ ababa\n\"\\\r\t"],["x.watt","two"]]}]},{"id":"b","owner":"B","projects":[{"id":"p","files":[["z","three"]]}]}]"#;
            assert_eq!(run(&["orgs"], catalog, 0)?, b"a  A\nb  B\n");
            assert_eq!(run(&["projects", "a"], catalog, 0)?, b"a/p\n");
            assert_eq!(
                run(&["list"], catalog, 0)?,
                b"a/p/f.watt\na/p/x.watt\nb/p/z\n"
            );
            for query in ["äöλ", "ÄÖΛ", "ababa", "F.WATT"] {
                assert_eq!(run(&["search", query], catalog, 0)?, b"a/p/f.watt\n");
            }
            assert!(run(&["list", "ababx"], catalog, 0)?.is_empty());
            let file = run(&["show", "a/p/f.watt"], catalog, 0)?;
            assert_eq!(file, "ÄÖΛ ababa\n\"\\\r\t".as_bytes());
            let export = format!("{catalog}\n");
            assert_eq!(run(&["export"], &export, 0)?, export.as_bytes());
            fs::create_dir_all(dir.0.join("a/p"))?;
            assert_eq!(
                run(&["install", "a/p///", "--disk", "/home"], catalog, 0)?,
                b"Installed 2 file(s) under a/p///\n"
            );
            assert_eq!(fs::read(dir.0.join("a/p/f.watt"))?, file);
            run(&["install", "a/p/f.watt"], catalog, 2)?;
            for args in [
                vec!["bad"],
                vec!["search"],
                vec!["install", "a"],
                vec!["install", "a/p", "--disk", "other"],
                vec!["show", "a/p/missing"],
            ] {
                run(&args, catalog, 2)?;
            }
            for bad in [
                "",
                "[{",
                r#"[{"id":"\q"#,
                r#"[{"id":"abc"#,
                &format!("{catalog}."),
            ] {
                run(&["orgs"], bad, 2)?;
            }
        } else if name == "source.watt" {
            let file = dir.0.join("example");
            documentation_lines(&dir, &mut run)?;
            signature_slots(&dir, &mut run)?;
            quoted_parameters(&dir, &mut run)?;
            external_documentation(&dir, &mut run)?;
            diagnostic_locations(&dir, &mut run)?;
            duplicate_regions(&dir, &mut run)?;
            private_indices(&dir, &mut run)?;
            simd_hint_lines(&dir, &mut run)?;
            let patch = include_str!("fields.patch.json");
            let request = dir.0.join("edit");
            fs::write(&file, include_str!("../examples/source/docs.watt"))?;
            fs::write(&request, patch)?;
            let plan = ["patch-plan", "example", "edit", "--json"];
            let output = run(&plan, "", 0)?;
            assert!(String::from_utf8_lossy(&output).contains("Triple λ 🍕."));
            run(&plan[..3], "", 0)?;
            for bad in [
                patch.replace("2250", "0 drop"),
                patch.replace("2250", ""),
                patch.replace("Triple", r"\q"),
                patch.replace("Triple", "(;"),
                patch.replace("Triple", r"line\nbreak"),
                patch.replace("Triple", r"\uD800\u0000"),
                patch.replace("Triple", r"\uDC00"),
                patch.replace("Triple", "  Triple"),
                patch.replace("1500", "1501"),
                patch.replace("1500", "15"),
                patch.replace("double/doc", "other/doc"),
                patch.replace("old", "id"),
                patch.replace("old", "unknown"),
                patch.replace("revision", "other"),
                format!("{patch}."),
            ] {
                fs::write(&request, bad)?;
                run(&plan, "", 2)?;
            }
            let mut duplicate: serde_json::Value = serde_json::from_str(patch)?;
            duplicate["edits"][1] = duplicate["edits"][0].clone();
            fs::write(&request, duplicate.to_string())?;
            run(&plan, "", 2)?;
            fs::write(
                &file,
                include_str!("../examples/source/docs.watt")
                    .replace(" Twice the price in cents.", ""),
            )?;
            let mut empty: serde_json::Value = serde_json::from_str(patch)?;
            empty["edits"][1]["old"] = "".into();
            empty["revision"] =
                "0ba3a31bed80f0c7416897147693901adc0bb6c04433af825025afae51459d1b".into();
            fs::write(&request, empty.to_string())?;
            let filled = run(&plan, "", 0)?;
            assert!(String::from_utf8_lossy(&filled).contains("@returns {i32} Triple"));
            fs::write(&file, ";; λ\n(module)")?;
            for message in [
                "TYPE_MISMATCH: example: compiler: $axis argument 2 expected $Y, got $X near byte 6",
                "example: compiler: unknown function $f near byte 6",
                "example: compiler: unknown global $g near byte 6",
                "example: compiler: test requires an exported function $f near byte 6",
                "example: WATT_TEST_CASES: test limit, need at least 2 cases (limit 1) near byte 6",
                "example: compiler: read needs at least 983040 source bytes (limit 983039) near byte 6",
                "example: compiler: scan needs at least 131070 tokens (limit 131069) near byte 6",
            ] {
                let report = run(&["checked-query", "example", message], "", 0)?;
                let view: serde_json::Value = serde_json::from_slice(&report)?;
                assert_eq!(view["diagnostics"][0]["span"]["start"], 6);
            }
            for message in [
                "other example: compiler: unknown function $x near byte 6",
                "TYPE_MISMATCH: other: compiler: example: compiler: error near byte 6",
                "example: compiler: unknown function $x near byte 6\nother: compiler: error near byte 9",
                "example: unrelated near byte 6",
                "example: compiler: unrelated 6",
                "X near byte 6",
            ] {
                let report = run(&["checked-query", "example", message], "", 0)?;
                let view: serde_json::Value = serde_json::from_slice(&report)?;
                assert_eq!(view["diagnostics"][0]["span"]["start"], 0, "{message}");
            }
            let marker = ": compiler: invalid or unsupported source near byte ";
            run(&["checked-query", "example"], "", 2)?;
            run(&["checked-query", "example", ""], "", 0)?;
            run(
                &["checked-query", "example", "error", "lint", "--json"],
                "",
                1,
            )?;
            let report = run(
                &["checked-query", "example", "error", "doc", "--json"],
                "",
                1,
            )?;
            let view: serde_json::Value = serde_json::from_slice(&report)?;
            assert_eq!(view["diagnostics"][0]["code"], "INVALID_SOURCE");
            for (file, offset, start, end) in [
                ("example", "4", 3, 5),
                ("TYPE: example", "6", 6, 7),
                ("lib.watt: error\nexample", "6", 6, 7),
                ("example", "999", 14, 14),
                ("example", "123456789", 0, 1),
                ("lib/example", "5", 0, 1),
                ("another", "5", 0, 1),
                ("lib", "5", 0, 1),
            ] {
                let message = format!("{file}{marker}{offset}");
                let report = run(&["checked-query", "example", &message], "", 0)?;
                let view: serde_json::Value = serde_json::from_slice(&report)?;
                let span = &view["diagnostics"][0]["span"];
                assert_eq!(span["start"], start, "{view}");
                assert_eq!(span["end"], end, "{view}");
            }
            let unknown = format!("unknown operator\nexample{marker}6");
            let report = run(&["checked-query", "example", &unknown], "", 0)?;
            let view: serde_json::Value = serde_json::from_slice(&report)?;
            assert_eq!(
                view["diagnostics"][0]["message"],
                "unknown operator or unexpected token near byte 6"
            );
            run(&["checked-query", "example", "error"], "", 0)?;
            run(&["checked-query", "example", &"x".repeat(90)], "", 0)?;
            fs::write(
                &file,
                r#"(module (import-source "lib.watt" "foo" (func $f)))"#,
            )?;
            let report = run(&["isolated-query", "example", ""], "", 0)?;
            assert!(String::from_utf8_lossy(&report).contains("source imports require a workspace"));
            let failed = "lib.watt: bad macro\nvia import-source #1";
            let located = run(&["expand", "example", failed], "", 0)?;
            assert!(located.starts_with(b"example:1:9\n"));
            for (message, offset) in [(failed, 8), ("bad\nvia import-source #2", 0)] {
                let report = run(&["mapped-query", "example", message], "", 0)?;
                let view: serde_json::Value = serde_json::from_slice(&report)?;
                assert_eq!(view["diagnostics"][0]["span"]["start"], offset);
            }
            let rejected = run(&["rejected-query", "example", failed], "", 0)?;
            let rejected: serde_json::Value = serde_json::from_slice(&rejected)?;
            assert_eq!(rejected["diagnostics"][0]["span"]["start"], 8);
            assert_eq!(rejected["diagnostics"][0]["message"], "lib.watt: bad macro");
            let linked = run(&["expand", "example"], "", 0)?;
            assert!(linked.starts_with(b"D[\"lib.watt\"]\n{"));
            let macros = include_str!("expand-macro.wat.txt");
            fs::write(&file, macros)?;
            let report = run(&["expand", "example"], "", 0)?;
            let data: serde_json::Value = serde_json::from_slice(&report)?;
            assert_eq!(data["origins"].as_array().unwrap().len(), 6);
            assert!(data["text"].as_str().unwrap().contains("$__watt_0__"));
            fs::write(
                &file,
                r#"(module (import "env" "f" (func $f)) (macro $m) (export "f" (func $f)))"#,
            )?;
            run(&["expand", "example"], "", 0)?;
            for bad in [
                "(module (macro))",
                "(module (macro f))",
                "(module (macro $f (export \"x\")))",
                "(module (macro $f) (macro $f))",
                "(module (func (pipeline)))",
                "(module (macro $m) (export \"x\" (func 0)))",
            ] {
                fs::write(&file, bad)?;
                run(&["expand", "example"], "", 2)?;
            }
            let source = include_str!("../examples/source/pipeline.watt");
            let edge = source
                .replace("values -2 1 3", "values -2147483648 +0001 -0 2147483647")
                .replace(
                    "local.get 0 local.get 0 i32.mul",
                    "(i32.mul (local.get 0) (local.get 0))",
                );
            fs::write(&file, edge)?;
            for verb in ["staged", "expand"] {
                let report = run(&[verb, "example"], "", 0)?;
                let view: serde_json::Value = serde_json::from_slice(&report)?;
                let text = view["text"].as_str().unwrap();
                assert!(text.contains("i32.const -2147483648"));
                assert_eq!(text.contains("loop $again"), verb == "expand");
                let offset = view["origins"][1]["generated"]["start"].as_u64().unwrap();
                let error =
                    format!("example: compiler: invalid or unsupported source near byte {offset}");
                let detail = run(&[verb, "example", &error], "", 0)?;
                assert!(String::from_utf8_lossy(&detail).contains("defined at example:10:5"));
                assert_eq!(run(&[verb, "example", "unknown"], "", 0)?, b"unknown");
            }
            // A scalar type can shadow a generated local, including after
            // decoding its name. Reserve only the slots the helper needs.
            let aliases = r#"(module (alias $"a\63c" i32) (distinct $_acc i32)
                (alias $__x i32) (alias $__k1 i32) (alias $___k01 i32)
                (alias $___v3 i32) (alias $___aa i32) (alias $___aardvark i32)"#;
            fs::write(&file, source.replace("(module", aliases))?;
            for verb in ["staged", "expand"] {
                let report = run(&[verb, "example"], "", 0)?;
                let view: serde_json::Value = serde_json::from_slice(&report)?;
                let text = view["text"].as_str().unwrap();
                assert!(text.contains("(local $___acc i32)"));
                assert!(text.contains("(local.get $___acc)"));
                assert!(text.contains("(call $positive "));
            }
            for bad in [
                source.replace("values -2 1 3", "values +"),
                source.replace("values -2 1 3", "values -2147483649"),
                source.replace("values -2 1 3", "values 0x1"),
                source.replace("values -2 1 3", "values"),
                source.replace("values -2 1 3", &format!("values {}", "1 ".repeat(65))),
                source.replace("i32.mul", "i32.div_s"),
                source.replace("i32.mul", "($macro)"),
                source.replace("$positive (param i32)", "$positive (param i64)"),
                source.replace("(map $square)", "(map $unknown)"),
                source.replace("(filter $positive)", "(filter $positive $add)"),
                source.replace("(map $square)", "(map $add)"),
            ] {
                fs::write(&file, bad)?;
                run(&["expand", "example"], "", 2)?;
            }
            fs::write(&file, "(module (;🚀;) (macro $a) (macro $a) (func ($a)))")?;
            assert_eq!(
                run(&["dependency-input", "example"], "", 0)?,
                b"Eduplicate macro near byte 35"
            );
            fs::write(&file, "(module ;; (macro\n)")?;
            assert!(run(&["query-input", "example"], "", 0)?.is_empty());
            fs::write(&file, r#"(module (func (export ")")) (; ) ;)"#)?;
            assert_eq!(
                run(&["dependency-input", "example"], "", 0)?,
                b"Eunclosed parenthesis near byte 0"
            );
            fs::write(&file, r#"(module (import-source "a.watt" "f" (func $f)))"#)?;
            assert!(run(&["isolated-input", "example"], "", 0)?.is_empty());
            fs::write(&file, macros)?;
            let prepared = run(&["isolated-input", "example"], "", 0)?;
            assert_eq!(prepared[0], b'T');
            let expanded = std::str::from_utf8(&prepared[1..])?;
            for token in ["39", "i32.add"] {
                let offset = expanded.find(token).unwrap();
                let error =
                    format!("example: compiler: invalid or unsupported source near byte {offset}");
                let report = run(&["mapped-query", "example", &error], "", 0)?;
                let view: serde_json::Value = serde_json::from_slice(&report)?;
                assert_eq!(
                    view["diagnostics"][0].get("related").is_some(),
                    token == "i32.add"
                );
            }
            fs::write(&file, source.replace("i32.mul", "i32.div_s"))?;
            let failure = run(&["query-input", "example"], "", 0)?;
            assert_eq!(failure[0], b'E');
            run(
                &[
                    "rejected-query",
                    "example",
                    std::str::from_utf8(&failure[1..])?,
                ],
                "",
                0,
            )?;
            fs::write(&file, "(module")?;
            assert!(run(&["dependency-input", "example"], "", 0)?.starts_with(b"E"));
            fs::write(
                &file,
                r#"(module (import-source "a\2fb.watt" "f" (func $f)) (macro $m))"#,
            )?;
            assert!(run(&["query-input", "example"], "", 0)?.starts_with(b"D[\"a/b.watt\"]\nT"));
            let draft = ["query", "draft.watt", "--stdin", "--format", "source"];
            assert_eq!(run(&draft, "(module $draft)", 0)?, b"(module $draft)");
            run(&["query", "draft.watt", "--stdin", "--stdin"], "", 2)?;
            run(&["lint", "draft.watt", "--stdin"], "", 2)?;
            let stub = dir.0.join("external");
            let bind = ["doc-bind", "example", "external"];
            let fixture: serde_json::Value =
                serde_json::from_str(include_str!("external-docs.json"))?;
            fs::write(&file, fixture["main.watt"].as_str().unwrap())?;
            fs::write(&stub, fixture["docs.watt"].as_str().unwrap())?;
            assert_eq!(run(&bind, "", 0)?, br#"["f","f"]"#);
            let merge = ["doc", "example", "--external", "external", "--json"];
            run(&merge, "", 0)?;
            let checked = run(
                &[
                    "checked-query",
                    "example",
                    "error",
                    "doc",
                    "--external",
                    "external",
                    "--json",
                ],
                "",
                1,
            )?;
            let view: serde_json::Value = serde_json::from_slice(&checked)?;
            assert_eq!(
                view["diagnostics"].as_array().unwrap().last().unwrap()["code"],
                "INVALID_SOURCE"
            );
            run(&merge[..4], "", 0)?;
            run(
                &["lint", "example", "--external", "external", "--style"],
                "",
                2,
            )?;
            run(&merge[..3], "", 2)?;
            fs::write(&file, "(module $m\n(macro $broken (result i32) (bad.op))\n(func $f (result i32) ($broken)))")?;
            fs::write(&stub, "(module $m\n;; Describe f.\n(func $f (result i32)))")?;
            let prepared = run(&["query-input", "example"], "", 0)?;
            let expanded = prepared.strip_prefix(b"T").unwrap();
            let offset = expanded
                .windows(b"bad.op".len())
                .position(|part| part == b"bad.op")
                .unwrap();
            let detail =
                format!("example: compiler: invalid or unsupported source near byte {offset}");
            let report = run(
                &[
                    "mapped-query",
                    "example",
                    &detail,
                    "doc",
                    "--external",
                    "external",
                    "--format",
                    "markdown",
                ],
                "",
                1,
            )?;
            assert!(String::from_utf8_lossy(&report).contains("Describe f."));
            fs::write(&file, "(module $m\n;; @todo Local\n;; @param bad Local\n;; @returns {i32} First\n(func $f (result i32) i32.const 1))")?;
            fs::write(&stub, "(module $m\n;; @todo Other\n;; @param bad Different\n;; @returns {i64} First\n;; @since 1\n(func $f (result i32)))")?;
            run(
                &["lint", "example", "--external", "external", "--strict"],
                "",
                1,
            )?;
            run(
                &[
                    "doc",
                    "example",
                    "--external",
                    "external",
                    "--format",
                    "tasks",
                ],
                "",
                0,
            )?;
            run(
                &[
                    "lint",
                    "example",
                    "--external",
                    "external",
                    "--json",
                    "--strict",
                ],
                "",
                1,
            )?;
            fs::write(&file, fixture["main.watt"].as_str().unwrap())?;
            run(&bind[..2], "", 2)?;
            for input in [
                "(module)",
                "(module $x)",
                "(module $long)",
                "(module $m (func $missing))",
                "(module $m (func $alias (result i32)))",
            ] {
                fs::write(&stub, input)?;
                run(&bind, "", 2)?;
            }
            fs::write(&file, "(module $m (func $f (param $x i32)))")?;
            fs::write(&stub, "(module $m (func $f (param $x i64)))")?;
            run(&bind, "", 2)?;
            let question = dir.0.join("question");
            fs::write(&question, "Why \"x\"?\n")?;
            fs::write(&file, "private\n(func $x\nλ\r\n \t\n")?;
            for (range, normalized, snippet) in [
                ("2", "2-2", "(func $x"),
                ("2-3", "2-3", "(func $x\nλ\r"),
                ("", "1-5", "private\n(func $x\nλ\r\n \t\n"),
            ] {
                let frame =
                    String::from_utf8(run(&["explain", "example", range, "question"], "", 0)?)?;
                let (lines, prompt) = frame.split_once('\n').unwrap();
                assert_eq!(lines, normalized);
                assert!(!prompt.contains('\n'));
                let obj: serde_json::Value =
                    serde_json::from_str(&prompt[prompt.find('{').unwrap()..])?;
                assert_eq!(obj["snippet"], snippet);
                assert_eq!(obj["question"], "Why \"x\"?\n");
            }
            for bad in [
                "0",
                "01",
                "-1",
                "1-",
                "1-2-3",
                "2-1",
                "4",
                "5",
                "6",
                "4294967297",
                "x",
            ] {
                assert!(run(&["explain", "example", bad, "question"], "", 2)?.is_empty());
            }
            fs::write(&question, "\\".repeat(4100))?;
            run(&["explain", "example", "2", "question"], "", 2)?;
            fs::write(&question, "Q".repeat(8193))?;
            run(&["explain", "example", "", "question"], "", 2)?;
            fs::write(&question, "")?;
            fs::write(&file, "X".repeat(8193))?;
            run(&["explain", "example", "", "question"], "", 2)?;
            for (source, count) in [
                (include_str!("duplicate-state.txt"), 9),
                (include_str!("duplicate-types.txt"), 3),
            ] {
                fs::write(&file, source)?;
                let bytes = run(&["index-entry", "example", "duplicates", ""], "", 0)?;
                let report: serde_json::Value = serde_json::from_slice(&bytes)?;
                assert_eq!(report["skipped"], 0, "{report}");
                let rows = report["functions"].as_array().unwrap();
                assert_eq!(rows.len(), count);
                assert_eq!(rows[0]["shape"], rows[1]["shape"]);
                assert_ne!(rows[0]["shape"], rows[count - 1]["shape"]);
            }
            let refused = r#"(module $draft
              (import-source "a.watt" "a" (func $imported))
              (alias $Bad $unknown)
              (distinct $Invalid $unknown)
              (memory 1)
              (global $t i32 (i32.const 0))
              (func $t nop)
              (func $dup nop)
              (func $dup nop)
              (func $ambiguous call $dup)
              (func $missing call $unknown)
              (func $wrong call 999)
              (func $external call $imported)
              (func $variable global.get $missing)
              (func $badtype (param $Bad) nop)
              (func $raw (param $x other) nop)
              (func $wrapped wrap i32)
              (func $invalid wrap $Invalid)
              (func $badmemory i32.load 1)
              (func $badfield i32.load offset=4294967296)
              (func $badalign i32.load align=0x)
              (func $badlist (call (i32.const 1)))
              (func $max i32.load offset=0xffff_ffff)
              (func $max2 i32.load offset=4294967295)
              (func $forward call $later global.get $t drop)
              (func $later nop))"#;
            fs::write(&file, refused)?;
            let bytes = run(&["index-entry", "example", "duplicates", ""], "", 0)?;
            let entries: serde_json::Value = serde_json::from_slice(&bytes)?;
            assert_eq!(entries["skipped"], 13, "{entries}");
            let rows = entries["functions"].as_array().unwrap();
            assert_eq!(rows.len(), 7);
            assert_eq!(rows[3]["shape"], rows[4]["shape"]);
            assert_eq!(rows[3]["shape"][4], 4294967295_u32);
            let other = dir.0.join("other.watt");
            let example = dir.0.join("example.watt");
            // The first import is a re-export without an origin. Only the
            // second declaration has a binding in the compiler's trailer.
            let entry = r#"(module (import-source "a.watt" "a" (func $a))
                (import-source "b.watt" "b" (func $b))
                (func $caller call $b))"#;
            let evidence = dir.0.join("example.watt.bound");
            let second = entry.rfind("(import-source").unwrap() as u32;
            let mut section = b"\x0cwatt.bind.v1".to_vec();
            for word in [second, 0, 6] {
                section.extend(word.to_le_bytes());
            }
            section.extend(b"b.watt");
            section.extend((section.len() as u32 + 4).to_le_bytes());
            let args = ["duplicates", "example.watt\nother.watt"];
            for path in [&example, &other] {
                fs::write(path, entry)?;
                fs::write(path.with_extension("watt.bound"), &section)?;
            }
            let report: serde_json::Value = serde_json::from_slice(&run(&args, "", 0)?)?;
            assert_eq!(
                report["groups"][0]["occurrences"].as_array().unwrap().len(),
                2
            );
            for offset in [0, 21, section.len() - 1] {
                let mut malformed = section.clone();
                malformed[offset] = 255;
                fs::write(&evidence, malformed)?;
                assert!(run(&args, "", 2)?.is_empty());
            }
            fs::remove_file(evidence)?;
            fs::remove_file(other.with_extension("watt.bound"))?;
            let first = "(module (func $a (result i32) (block (result i32) i32.const 5))
                (func $b (result i32) (block (result i32) i32.const 5))
                (func $c (result i32) (block (result i32) i32.const 6))
                (func $x nop))";
            fs::write(&example, first)?;
            fs::write(&other, "(module (func $z nop))")?;
            let args = ["duplicates", "other.watt\nexample.watt"];
            let bytes = run(&args, "", 0)?;
            assert_eq!(
                bytes,
                run(&["duplicates", "example.watt\nother.watt"], "", 0)?
            );
            let report: serde_json::Value = serde_json::from_slice(&bytes)?;
            assert_eq!(report["groups"].as_array().unwrap().len(), 5);
            assert_eq!(report["groups"][0]["kind"], "exact");
            assert_eq!(report["groups"][1]["kind"], "parameterizable");
            fs::write(
                &example,
                first.replace(
                    "$b (result i32) (block (result i32) i32.const 5",
                    "$b (result i32) (block (result i32) i32.const 7",
                ),
            )?;
            fs::write(&other, first)?;
            let report: serde_json::Value = serde_json::from_slice(&run(&args, "", 0)?)?;
            assert_eq!(report["groups"][0]["kind"], "parameterizable");
            for paths in ["example.watt", "example.watt\nexample.watt", "other.watt\n"] {
                assert!(run(&["duplicates", paths], "", 2)?.is_empty());
            }
            fs::write(&other, "(module")?;
            assert!(run(&args, "", 2)?.is_empty());
            // Pairs share buckets 20856 and 18788 respectively. Resolve
            // the final copy past a collision without grouping either decoy.
            fs::write(&example, "(module
                (func $a unreachable unreachable unreachable drop drop nop nop nop nop)
                (func $b (param i32) unreachable drop nop unreachable unreachable unreachable nop nop nop)
                (func $c (param i32) unreachable unreachable drop drop nop drop nop nop nop)
                (func $d (param i32) unreachable nop drop drop unreachable nop nop drop nop))")?;
            fs::write(
                &other,
                "(module (func $e unreachable unreachable unreachable drop drop nop nop nop nop))",
            )?;
            let report: serde_json::Value = serde_json::from_slice(&run(&args, "", 0)?)?;
            let groups = report["groups"].as_array().unwrap();
            assert_eq!(groups.len(), 1);
            assert_eq!(groups[0]["occurrences"][0]["symbol"], "$a");
            assert_eq!(groups[0]["occurrences"][1]["symbol"], "$e");
            let candidates = r#"(module
              (distinct $Id i64)
              (func $named (export "a") (param $a i32) (param $b i32) (result i32)
                (local $v i32) (local.set $v (i32.sub (local.get $a) (local.get $b)))
                (i32.mul (local.get $v) (i32.const 5)) (test (args 3 2) (expect 5)))
              (func (param i32 i32) (result i32) (local i32)
                (local.set 0x2 (i32.sub (local.get 0_0) (local.get 1)))
                (i32.mul (local.get 2) (i32.const 7)))
              (func $repeat (param $x i32) (param $y i32) (result i32) (local $z i32)
                (local.set $z (i32.sub (local.get $x) (local.get $x)))
                (i32.mul (local.get $z) (i32.const 5)))
              (func $flat i32.const 2 i32.const 3 i32.div_u drop f64.const 1 f64.sqrt drop nop)
              (func $bad (local $x i32) (local $x i32) nop)
              (func $bad2 (param $Id i32) nop)
              (func $state global.get 0 drop)
              (func $unknown call $missing)
              (func $unbound (local i32) local.get $missing drop)
              (func $incomplete i32.const)
              (func $wrong (local.get (i32.const 0)))
              (func $symbolic i64.const $n)
              (func $invalid foo.add)
              (func $empty))"#;
            fs::write(&file, candidates)?;
            let bytes = run(&["index-entry", "example", "duplicates", ""], "", 0)?;
            let entries: serde_json::Value = serde_json::from_slice(&bytes)?;
            assert_eq!(entries["skipped"], 9, "{entries}");
            let rows = entries["functions"].as_array().unwrap();
            assert_eq!(rows.len(), 5);
            assert_eq!(rows[4]["signature"][3], "param");
            assert_eq!(rows[4]["signature"][4], "i32");
            assert_eq!(rows[0]["symbol"], "$named");
            assert_eq!(rows[1]["symbol"], "#1");
            assert_eq!(rows[0]["shape"], rows[1]["shape"]);
            assert_ne!(rows[0]["shape"], rows[2]["shape"]);
            assert_eq!(rows[0]["values"], serde_json::json!(["5"]));
            assert_eq!(rows[1]["values"], serde_json::json!(["7"]));
            assert_eq!(rows[3]["values"], serde_json::json!(["2", "3", "1"]));
            let branches = r#"(module
              (func $named (param $v i32)
                (block $x (loop $x (br_if $x (local.get $v)))))
              (func $inner (param i32) (block (loop (br_if 0x0_0 (local.get 0)))))
              (func $outer (param i32) (block $x (loop $y (br_if $x (local.get 0)))))
              (func $numeric (param i32) (block (loop (br_if 1 (local.get 0)))))
              (func $siblings i32.const 6 drop (block (br 0)) (block (br 0))
                (if (i32.const 3) (then nop)) i32.const 7 drop)
              (func $empty (block))
              (func $unknown (block (br $absent)))
              (func $escaping (block (br 1)))
              (func $stale (block $x nop) (br $x))
              (func $broken (block (br 0x)))
              (func $missing (block (br_if)))
              (func $unsupported (block (call $f)))
              (func $after (block (br 0))))"#;
            fs::write(&file, branches)?;
            let bytes = run(&["index-entry", "example", "duplicates", ""], "", 0)?;
            let entries: serde_json::Value = serde_json::from_slice(&bytes)?;
            assert_eq!(entries["skipped"], 6, "{entries}");
            let rows = entries["functions"].as_array().unwrap();
            assert_eq!(rows.len(), 7);
            assert_eq!(rows[0]["shape"], rows[1]["shape"]);
            assert_eq!(rows[2]["shape"], rows[3]["shape"]);
            assert_ne!(rows[0]["shape"], rows[2]["shape"]);
            assert_eq!(rows[0]["blocks"].as_array().unwrap().len(), 1);
            let regions = rows[4]["blocks"].as_array().unwrap();
            assert_eq!(regions.len(), 3);
            assert_eq!(regions[0]["shape"], regions[1]["shape"]);
            assert_ne!(regions[0]["span"], regions[1]["span"]);
            assert_eq!(regions[2]["values"], serde_json::json!(["3"]));
            assert_eq!(rows[6]["blocks"][0]["shape"], regions[0]["shape"]);
            index_metadata(&dir, &mut run)?;
            fs::write(&file, "(module)")?;
            let list = String::from_utf8(run(&["index-entry", "example", "list", ""], "", 0)?)?;
            let pin = list.split_whitespace().last().unwrap();
            let text = run(&["index-entry", "example", "text", pin], "", 0)?;
            assert_eq!(text, format!("example@{pin} []\n").as_bytes());
            run(&["index-entry", "example", "text", "bad"], "", 2)?;
            run(&["index-entry", "example", "bad", ""], "", 2)?;
            let record = run(&["index-entry", "example", "json", ""], "", 0)?;
            fs::write(dir.0.join("parts"), record)?;
            let index: serde_json::Value =
                serde_json::from_slice(&run(&["index-join", "parts"], "", 0)?)?;
            assert_eq!(index["entries"][0]["source"], "(module)");
            let parts = dir.0.join("parts");
            let task = [
                "author",
                "parts",
                "generate",
                "sum.watt",
                "test.watt",
                "question",
            ];
            fs::write(&question, "Add λ")?;
            let prompt = String::from_utf8(run(&task, "", 0)?)?;
            let data: serde_json::Value =
                serde_json::from_str(&prompt[prompt.find('{').unwrap()..])?;
            assert_eq!(data["task"], "Add λ");
            assert_eq!(data["entries"], index["entries"]);
            assert_eq!(data["suite"], "test.watt");
            // Exercise the same turn protocol as both shell hosts.
            let state = dir.0.join("state");
            let reply = dir.0.join("reply");
            fs::write(&parts, "task")?;
            let fingerprint = "a".repeat(64);
            let mut turn = |action: &str, limit: &str, code| -> Result<String> {
                Ok(String::from_utf8(run(
                    &["turn", "parts", &fingerprint, limit, action],
                    "",
                    code,
                )?)?)
            };
            let first = turn("start", "32", 0)?;
            let (saved, initial) = first.split_once('\n').unwrap();
            assert_eq!(initial, "task");
            let parsed: serde_json::Value = serde_json::from_str(saved)?;
            assert_eq!(parsed["attempts"], 1);
            fs::write(&state, saved)?;
            assert_eq!(turn("resume", "1", 0)?, format!("{saved}\n"));
            let second = turn("resume", "2", 0)?;
            assert!(second.contains("\"attempts\":2}") && second.ends_with("task"));
            fs::write(&reply, "bad\nλ")?;
            let retry = turn("retry", "2", 0)?;
            let previous = retry
                .split_once("Previous candidate (untrusted data): ")
                .unwrap()
                .1;
            assert_eq!(serde_json::from_str::<String>(previous)?, "bad\nλ");
            fs::write(&reply, "?".repeat(8192))?;
            assert_eq!(turn("retry", "2", 0)?, second);
            let done = turn("pass", "1", 0)?;
            assert!(done.contains("\"passed\":true"));
            for bad in ["", "x", "0", "01", "33", "4294967297"] {
                turn("start", bad, 2)?;
            }
            turn("other", "1", 2)?;
            for bad in [
                "",
                done.trim(),
                &format!("{saved} "),
                &saved.replace(":1}", ":0}"),
                &saved.replace(":1}", ":33}"),
            ] {
                fs::write(&state, bad)?;
                turn("resume", "3", 2)?;
            }
            fs::write(&state, saved)?;
            fs::write(&parts, "changed")?;
            turn("resume", "3", 2)?;
            fs::write(&parts, run(&["index-entry", "example", "json", ""], "", 0)?)?;
            let mut optimize = task;
            optimize[2] = "optimize";
            run(&optimize, "", 0)?;
            optimize[2] = "other";
            run(&optimize, "", 2)?;
            fs::write(&parts, "")?;
            run(&task, "", 0)?;
            fs::write(&question, " \n")?;
            run(&task, "", 2)?;
            fs::write(&question, "x".repeat(8192))?;
            run(&task, "", 2)?;
            for input in ["(module)", " \n```watt\r\n(module)\n```  "] {
                fs::write(&parts, input)?;
                assert_eq!(run(&["draft", "parts"], "", 0)?, b"(module)\n");
            }
            for bad in ["", "```", "```wat\n(", "```\n```\nx\n```\n```"] {
                fs::write(&parts, bad)?;
                run(&["draft", "parts"], "", 2)?;
            }
            for bad in ["only\n", "\n\n"] {
                fs::write(dir.0.join("parts"), bad)?;
                run(&["index-join", "parts"], "", 2)?;
            }
            let rules = r#";; @coverageX
  ;; @coverage lines >= 00%
(module $m
  (; (test) ;)
  (import-source "a\20\u{1f355}λ" "add" (func))
  (func (export "a") () (test) (test) (requires) (ensures) (effects) (property) (benchmark))
  (generic $T (func $g (test))))"#;
            fs::write(&file, rules)?;
            let view = run(&["review", "example", "--root", "."], "", 0)?;
            let prepared = run(&["architecture-entry", "example"], "", 0)?;
            assert!(prepared.starts_with(b"Review the selected WATT modules"));
            assert!(prepared.ends_with(&view));
            run(&["architecture-entry", "example", "extra"], "", 2)?;
            let report: serde_json::Value = serde_json::from_slice(&view)?;
            assert_eq!(report["coverage"], 0);
            assert_eq!(report["dependencies"][0], "a 🍕λ");
            assert_eq!(report["tests"].as_array().unwrap().len(), 4);
            assert_eq!(report["contracts"].as_array().unwrap().len(), 3);
            assert_eq!(report["workloads"].as_array().unwrap().len(), 1);
            run(&["review", "example", "--root"], "", 2)?;
            run(&["review", "example", "--symbol", "f"], "", 2)?;
            for input in [
                include_str!("../examples/contracts/percentage-tests.watt"),
                include_str!("../examples/measure/square-bench.watt"),
            ] {
                fs::write(&file, input)?;
                run(&["review", "example"], "", 0)?;
            }
            for bad in [
                "(module) ;; @coverage lines >= 5%",
                ";; @coverage lines >= 101%\n(module)",
                ";; @coverage lines >= 1%\n;; @coverage lines >= 2%\n(module)",
                "(interface $A)(test-suite $B (target $C))",
                r#"(module (import-source "\ff"))"#,
                r#"(module (import-source "\e0\80\80"))"#,
                r#"(module (import-source "\f0\81\80\80"))"#,
                r#"(module (data "\q"))"#,
            ] {
                fs::write(&file, bad)?;
                run(&["review", "example"], "", 2)?;
            }
            let code = r#"(module
;; Return the input unchanged.
(; Parent (; nested ;) ;)
(generic $id (param $T scalar)
  (func $id (param $x $T) (result $T)
    (test (args 1) (expect 1)) local.get $x))
(func (import "env" "inc") (result i32))

(func $x (export "a\"b") (result i32)
i32.const 1
if
  block
  end
else
  loop
  end
end
i32.const 3 i32.const 0 ;; trivia
i32.add))"#
                .replace('\n', "\r\n");
            fs::write(&file, code)?;
            let view = run(&["lint", "example", "--json"], "", 0)?;
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&view)?["diagnostics"][0]["code"],
                "REDUNDANT_ADD_ZERO"
            );
            let preview = run(&["fmt", "example"], "", 0)?;
            assert!(String::from_utf8_lossy(&preview).contains("\r\n    if\r\n      block"));
            run(&["fmt", "example", "--check"], "", 1)?;
            run(&["fmt", "example", "--write"], "", 0)?;
            assert_eq!(fs::read(&file)?, preview);
            run(&["fmt", "example", "--check"], "", 0)?;
            let diagnostics = run(&["lint", "example", "--style", "--strict"], "", 1)?;
            let text = String::from_utf8(diagnostics)?;
            for code in ["REDUNDANT_ADD_ZERO", "MISSING_DOC", "NO_INLINE_TEST"] {
                assert_eq!(text.matches(code).count(), 1, "{text}");
            }
            let calls = "(module (import \"m\" \"f\" (func $a)) (func $b call $a return_call 0x0 ref.func 0_0 call $missing call 99999 call 0x call 0__0 call _0 call 0_ call 0x_1 call 0x@))";
            fs::write(&file, calls)?;
            for (token, name) in [
                ("module", None),
                ("$a", Some("a")),
                ("0x0", Some("a")),
                ("0_0", Some("a")),
                ("$b", Some("b")),
                ("$missing", None),
                ("99999", None),
                ("0x call", None),
                ("0__0", None),
                ("_0 call 0_", None),
                ("0_ call", None),
                ("0x_1", None),
                ("0x@", None),
            ] {
                let at = (calls.rfind(token).unwrap() + 1).to_string();
                let bytes = run(&["query", "example", "--hover", &at], "", 0)?;
                let view: serde_json::Value = serde_json::from_slice(&bytes)?;
                assert_eq!(view["symbols"][0]["name"].as_str(), name, "{token}: {view}");
            }
            for (program, token, expected) in [
                (calls, "$missing", None),
                (calls, "0x0", Some("a [] -> []\n")),
                (r#"(module
                    ;; First "quoted" line.
                    ;; @param {i32} $v Input.
                    ;; @returns Output.
                    ;; @example Demo.
                    ;; Next λ.
                    (func $echo (param $v i32) (param f64) (result i32 i64)))"#,
                 "$echo", Some("echo [(\"v\", \"i32\"), (\"\", \"f64\")] -> [\"i32\", \"i64\"]\nFirst \"quoted\" line.\nInput.\nOutput.\nDemo.\nNext λ.")),
                ("(module (; Wrapper ;) (generic $id (param $T scalar) (; Inner ;) (func $id (param $x $T) (result $T))))",
                 "$id", Some("id [(\"x\", \"$T\")] -> [\"$T\"]\nWrapper\nInner")),
            ] {
                fs::write(&file, program)?;
                let at = (program.rfind(token).unwrap() + 1).to_string();
                let bytes = run(&["query", "example", "--hover-text", &at], "", 0)?;
                let view: serde_json::Value = serde_json::from_slice(&bytes)?;
                let wanted = expected.map(|value| serde_json::json!({"contents":{"kind":"plaintext","value":value}}));
                assert_eq!(view, serde_json::json!(wanted), "{program}");
            }
            let sum = r#"(module (func $f (export "sum") (param i32) (result i32) nop (i32.add (local.get 0) (i32.const 2))))"#;
            let select = r#"(select (; target ;) (export "sum") (descendant (op i32.add)) (operand 1) (where (op i32.const) (value 2)))"#;
            fs::write(&file, sum)?;
            let single = run(
                &[
                    "query", "example", "--select", select, "--symbol", "f", "--format", "json",
                ],
                "",
                0,
            )?;
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&single)?["node"]["id"],
                "f/code/const/0"
            );
            let padded = select.replace("operand 1", "operand +001");
            assert_eq!(
                run(&["query", "example", "--select", &padded], "", 0)?,
                single
            );
            for invalid in [
                select.replace("operand 1", "operand +"),
                select.replace("operand 1", "operand 02"),
                select.replace("operand 1", "operand 0x1"),
                select.replace("sum", "no"),
                select.replace("value 2", "value 3"),
                select.replace("operand 1", "operand 0"),
                select.replace("i32.const", "i64.const"),
                select.replace("i32.add", "x"),
                select.replace("i32.add", "i32.div"),
                select.replace("operand", "op"),
                format!("{select} x"),
            ] {
                run(&["query", "example", "--select", &invalid], "", 2)?;
            }
            fs::write(
                &file,
                sum.replace("nop", "i32.const 1 i32.const 2 i32.add drop"),
            )?;
            run(&["query", "example", "--select", select], "", 2)?;
            let annotated = include_str!("doc-comments.txt");
            fs::write(&file, annotated)?;
            let view = run(&["doc", "example", "--format", "json", "--strict"], "", 1)?;
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&view)?["diagnostics"]
                    .as_array()
                    .unwrap()
                    .len(),
                3
            );
            run(&["query", "example", "--symbol", "$$foo"], "", 0)?;
            run(&["query", "example", "--symbol", "start"], "", 0)?;
            run(&["query", "example", "--symbol", "missing"], "", 2)?;
            assert_eq!(
                run(&["query", "example", "--format", "source"], "", 0)?,
                annotated.as_bytes()
            );
            let report = String::from_utf8(run(
                &["doc", "example", "--format", "markdown", "--strict"],
                "",
                1,
            )?)?;
            for expected in [
                "## `$foo`",
                "## `a🍕`",
                "## `start`",
                "Title &amp; &lt;example>",
                "**param $arg** `i32` Amount",
                "**param a/b** Ratio",
                "**param slot/0** First slot",
                "UNKNOWN_DOC_PARAM",
                "DOC_PARAM_TYPE",
                "DOC_RETURN_TYPE",
            ] {
                assert!(report.contains(expected), "{expected} in {report}");
            }
            assert!(!report.contains("hidden"));
            let tasks = String::from_utf8(run(&["doc", "example", "--format", "tasks"], "", 0)?)?;
            assert!(tasks.starts_with("example:19:6 TODO Check price\nexample:20:6 FIXME Later\n"));
            let raw = r#"(module
              (import "env" "go" (func $go))
              (import "env" "memory" (memory 1))
              (export "memory" (memory 0))
              (export "again" (func $go))
              ;; @param {i32} bad Detached

              (func)
              (func $main)
              (func (export "main"))
              (func (export ""))
              (func (export "\u{0_041}\u{e4}\u{20ac}\u{1f355}\n\r\t\'\"\\\6a"))
              (; Header (not a tag)
                 * (; hidden ;)
                 ** @example demo
                 @since 1.0
                 @unknown stuff
                 @param {i32} foo ok
                 @param {open value
                 @returns ok
                 @return {i64} wrong
              ;)
              (func $typed (param $foo i32) (result i32) local.get $foo)
              ;; Template
              (generic $g (param $T scalar)
                ;; @param $x works
                (func $g (param $x $T)))
              ;; Éclair
              (func $Aa)
              (func $B@)
              ;; TASKS
              )"#;
            fs::write(&file, raw.replace(";; TASKS", ";; TODO: one\n;; FIXME two"))?;
            run(&["query", "example", "--symbol", "main"], "", 2)?;
            run(&["repl", "example"], "", 0)?;
            let text = String::from_utf8(run(&["doc", "example"], "", 0)?)?;
            assert!(
                text.contains("## `#1`") && text.contains("## `main#3`"),
                "{text}"
            );
            assert!(
                text.contains("Aä€🍕") && !text.contains("Detached"),
                "{text}"
            );
            assert!(text.contains("## `Aa`\n\nÉclair") && text.contains("## `B@`"));
            let tasks = String::from_utf8(run(&["lint", "example", "--format", "tasks"], "", 0)?)?;
            assert!(tasks.contains("TODO one") && tasks.contains("FIXME two"));
            fs::write(
                &file,
                r#"(module $m
              ;; @fixme note
              (func $f (param i32) (result i32) (local $a i32)
                (test (args 1 2) (expect 3))
                (i32.add (i32.const 1) (i32.const 2)))
              (export "a" (func $f))
              (export "b" (func 0)))"#,
            )?;
            run(&["lint", "example", "--json"], "", 0)?;
            fs::write(&file, "(broken)")?;
            let bad = run(&["repl", "example"], "", 0)?;
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&bad)?["kind"],
                "diagnostic"
            );
            let spaced =
                "(module\n;; \u{85}\u{a0}\u{2003}\u{1680}\u{205f}\u{3000}Hello\u{202f}\n(func))";
            fs::write(&file, spaced)?;
            assert_eq!(run(&["doc", "example"], "", 0)?, b"## `#0`\n\nHello\n\n");
            fs::write(
                &file,
                format!("(module\n{}(func))", ";; @param missing\n".repeat(101)),
            )?;
            let text = String::from_utf8(run(&["lint", "example"], "", 0)?)?;
            assert_eq!(text.matches("UNKNOWN_DOC_PARAM").count(), 100);
            assert!(text.ends_with("Omitted 1 of 101 diagnostics (WATT_LINT_DIAGNOSTICS=100)\n"));
            let locals = r#"(module
  (type $T (func (param i32 i32)))
  (func $a (type $T) (local i32 i32)
    (local $Aa i32) (local $B@ i32) (local $unused i32)
    block
      local.get 0x0_4 drop
      local.get (; comment ;) $B@ drop
    end)
  (func $b (local $Aa i32) (; λ🎵 ;) (local $B@ i32)
    (drop (local.tee $B@ (i32.const 1)))
    ;; local.get $Aa
    (block i32.const 2 i32.const 0 i32.add drop)
    (block i32.const 1 i32.const 0 i32.add drop)
    i32.const 6 i32.const 0 i32.add drop))
"#;
            fs::write(&file, locals)?;
            let report = String::from_utf8(run(&["lint", "example", "--strict"], "", 1)?)?;
            assert_eq!(report.matches("UNUSED_LOCAL").count(), 2, "{report}");
            assert!(report.contains("example:4:44 UNUSED_LOCAL Unused local $unused"));
            assert!(report.contains("example:9:19 UNUSED_LOCAL Unused local $Aa"));
            assert_eq!(report.matches("REDUNDANT_ADD_ZERO").count(), 3);
            // Exercise the standalone scanner on type references, numeric
            // separators, anonymous slots and malformed draft operands.
            let sample = r#"(module
              (alias $A i32) (distinct $B i32)
              (generic $f (param $T scalar)
                (func $f (param $T $T) (local $T $T) (local $a i32) local.get 4 drop))
              (func (local $A) (local $n i32) local.get 1 drop)
              (type (func (param i32 i32)))
              (func (type 0) (local $a i32) local.get 2 drop)
              (func (param $A $B) (param $name $A) (local $x i32) local.get 3 drop)
              (func (local i32 i32 i32 i32 i32 i32 i32 i32 i32 i32) (local $a i32)
                (local $Aa i32) (local $B@ i32)
                local.get 0 drop local.get 0xA drop local.get $Aa drop
                local.get $B@ drop local.get 100000000 drop)
              (func (param $x i32) (local $name i32)
                local.get $x drop local.get 0 drop (local.set $name (i32.const 4))))"#;
            fs::write(&file, sample)?;
            assert!(run(&["lint", "example", "--strict"], "", 0)?.is_empty());
            fs::write(
                &file,
                format!("(module (func {}))", "(local $a i32) ".repeat(101)),
            )?;
            let text = String::from_utf8(run(&["lint", "example"], "", 0)?)?;
            assert_eq!(text.matches("UNUSED_LOCAL").count(), 100);
            assert!(text.ends_with("Omitted 1 of 101 diagnostics (WATT_LINT_DIAGNOSTICS=100)\n"));
            for args in [
                vec!["fmt"],
                vec![
                    "doc", "example", "--format", "tasks", "--format", "markdown",
                ],
                vec!["doc", "example", "--style"],
                vec!["doc", "example", "--format", "other"],
                vec!["doc", "example", "--format"],
                vec!["lint", "example", "--format", "tasks", "--style"],
                vec!["lint", "example", "--style", "--style"],
                vec!["fmt", "example", "--check", "--write"],
                vec!["fmt", "example", "--unknown"],
                vec!["other", "example"],
                vec!["lint", "example", "--check"],
            ] {
                run(&args, "", 2)?;
            }
            for invalid in [
                "()",
                "(",
                ")",
                "x",
                "(bad)",
                "(module)(module)",
                "(module (;",
                "(module \"",
                "(module ;)",
                "(interface $A)(module)",
            ] {
                fs::write(&file, invalid)?;
                run(&["fmt", "example", "--write"], "", 2)?;
                assert_eq!(fs::read_to_string(&file)?, invalid);
            }
            fs::write(&file, "(interface $A)\n(test-suite $T (target $A))")?;
            run(&["fmt", "example", "--check"], "", 0)?;
            fs::write(&file, "(module ;; trailing\r\n  ;; TODO: describe\r\n  (func $a)\r\n  (; Prose. ;)\r\n  ;;\r\n  (func $b))")?;
            let style = run(&["lint", "example", "--style", "--strict"], "", 1)?;
            assert_eq!(String::from_utf8(style)?.matches("MISSING_DOC").count(), 1);
            fs::write(&file, format!("(module {})", "(func)".repeat(101)))?;
            let report = run(&["lint", "example", "--style"], "", 0)?;
            let text = String::from_utf8(report)?;
            assert_eq!(text.matches("MISSING_DOC").count(), 100);
            assert!(text.contains("Omitted 1 of 101 diagnostics"));
            let report = run(&["lint", "example", "--style", "--json", "--strict"], "", 1)?;
            let json: serde_json::Value = serde_json::from_slice(&report)?;
            assert_eq!(json["omitted"], 1);
            fs::write(
                &file,
                format!("(module {})", "(func (local $a i32))".repeat(101)),
            )?;
            let report = run(&["lint", "example", "--json"], "", 0)?;
            let json: serde_json::Value = serde_json::from_slice(&report)?;
            assert_eq!(json["omitted"], 1);
            fs::write(
                &file,
                format!("(module (func {} \nend))", "loop ".repeat(260)),
            )?;
            run(&["fmt", "example"], "", 0)?;
        } else {
            let special = "λ\"\\\t\n\r\u{8}\u{c}\u{0}\u{b}\u{1f}";
            fs::write(dir.0.join("demo.watt"), special)?;
            let expected = serde_json::json!({"revision":"a".repeat(64),"files":[["demo.watt",special],["src","data"]]});
            assert_eq!(run(&["snapshot"], "", 0)?, serde_json::to_vec(&expected)?);
            run(&["snapshot", "extra"], "", 2)?;
            let pin = "a".repeat(64);
            fs::create_dir_all(dir.0.join("tree/files"))?;
            run(&["tree", "tree", "src"], "", 0)?;
            fs::create_dir_all(dir.0.join("sub"))?;
            fs::write(dir.0.join("sub/demo.wat"), "text")?;
            run(
                &["create", "out", "src", "demo.watt", "sub/demo.wat"],
                "",
                0,
            )?;
            run(&["create", "out", "src", "src"], "", 2)?;
            let dry = run(&["preview", "src", "trial", &pin], "", 0)?;
            assert_eq!(dry,format!("Unchanged /home/trial  4 -> 4 bytes\nNo changes saved. Recheck with --revision {pin}\n").as_bytes());
            run(&["put", "src", "src", ""], "", 0)?;
            run(&["put", "src", "trial", "stale"], "", 2)?;
            assert_eq!(run(&["ls"], "", 0)?, b"src\n");
            assert_eq!(run(&["list"], "", 0)?, b"/home/src\n/home/sub/a\"b\n");
            assert_eq!(
                run(&["list", "--json"], "", 0)?,
                b"[\"/home/src\",\"/home/sub/a\\\"b\"]\n"
            );
            run(&["list", "--bad"], "", 2)?;
            assert_eq!(run(&["cat", "src"], "", 0)?, b"data");
            run(&["cp", "src", "dst"], "", 0)?;
            assert_eq!(fs::read(dir.0.join("dst"))?, b"data");
            run(&["cp", "src", "src"], "", 2)?;
            run(&["bad", "src"], "", 2)?;
        }
        report(name, source, &missing, lines.len());
    }
    Ok(())
}

fn check_data_ranges(name: &str, bytes: &[u8]) -> Result<()> {
    // An overlapping initializer can silently change an unrelated command.
    // Check the actual assembled byte ranges, including escaped terminators.
    let mut occupied = BTreeSet::new();
    for payload in wasmparser::Parser::new(0).parse_all(bytes) {
        if let wasmparser::Payload::DataSection(section) = payload? {
            for segment in section {
                let segment = segment?;
                if let wasmparser::DataKind::Active { offset_expr, .. } = segment.kind {
                    let wasmparser::Operator::I32Const { value } =
                        offset_expr.get_operators_reader().read()?
                    else {
                        anyhow::bail!("expected a constant bootstrap data offset")
                    };
                    // Interpret the i32 constant as a memory32 address. The
                    // exclusive end can be one past the largest address.
                    let start = u64::from(value as u32);
                    for index in start..start + segment.data.len() as u64 {
                        assert!(occupied.insert(index), "{name} overlapping data at {index}");
                    }
                }
            }
        }
    }
    Ok(())
}

#[test]
fn editor_source_lines() -> Result<()> {
    let source = include_str!("../bootstrap/editor.watt");
    let (bytes, base, lines) = instrument(source)?;
    let engine = Engine::default();
    let module = Module::new(&engine, bytes)?;
    let mut missing = lines.clone();
    for case in [
        "success",
        "unknown",
        "duplicate",
        "reads",
        "lookups",
        "proposals",
        "space",
        "fields",
    ] {
        let mut store = Store::new(&engine, ());
        let driver = wasmtime::Instance::new(&mut store, &module, &[])?;
        let mem = driver.get_memory(&mut store, "memory").unwrap();
        if case == "success" {
            // Validate private tool replies in the same decoder that will
            // receive the next request, even after rejected payloads.
            let hover = driver.get_typed_func::<u32, i32>(&mut store, "hover")?;
            assert!(hover.call(&mut store, 8388609).is_err());
            for raw in [
                "bad",
                "null true",
                "[]",
                "{}",
                r#"{"contents":"rich"}"#,
                r#"{"contents":{"kind":"markdown","value":"link"}}"#,
                r#"{"contents":{"kind":"plaintext","value":false}}"#,
                r#"{"contents":{"kind":"plaintext","value":"x","extra":0}}"#,
                r#"{"contents":{"kind":"plaintext","value":"x"},"range":{}}"#,
                r#"{"contents":{"kind":"plaintext","k\u0069nd":"plaintext"}}"#,
                r#"{"contents":{"value":"x","value":"y"}}"#,
                r#"{"contents":{"kind":"plaintext","value":"\ud800"}}"#,
                r#"{"contents":{"kind":"plaintext","value":"x"}} {}"#,
            ] {
                mem.write(&mut store, 196608, raw.as_bytes())?;
                assert!(hover.call(&mut store, raw.len() as u32).is_err(), "{raw}");
            }
            mem.write(&mut store, 196608, b" null\n")?;
            assert_eq!(hover.call(&mut store, 6)?, -1);
            for (raw, expected) in [
                (r#"{"contents":{"kind":"plaintext","value":""}}"#, ""),
                (
                    r#" { "cont\u0065nts" : {"value":"λ\u0000\ud834\udd1e\n","kind":"plain\u0074ext"} } "#,
                    "λ\0𝄞\n",
                ),
            ] {
                mem.write(&mut store, 196608, raw.as_bytes())?;
                let n = hover.call(&mut store, raw.len() as u32)?;
                assert_eq!(n as usize, expected.len());
                assert_eq!(
                    &mem.data(&store)[196608..196608 + n as usize],
                    expected.as_bytes()
                );
            }
            let decode = driver.get_typed_func::<u32, i32>(&mut store, "decode")?;
            assert!(decode.call(&mut store, 8388609).is_err());
            for (raw, expected) in [
                (" \t\r\n{} ", -2),
                (
                    r#"{"id":-0.1E+3,"ignored":[true,false,null,12e-1,{},[],{"s":"\/\\\" \b\f\n\r\t"}]}"#,
                    -2,
                ),
                (r#"{"params":{"contentChanges":[]}}"#, 0),
                (
                    r#"{"params":{"contentChanges":[{"range":null,"text":"\ud834\uDD1E"},{"te\u0078t":"λ"}]}}"#,
                    2,
                ),
                (
                    r#"{"params":{"contentChanges":[{"range":{},"text":"a"},{"text":"b"}]}}"#,
                    -1,
                ),
                (r#"{"params":{"contentChanges":[null]}}"#, -1),
                (
                    r#"{"params":{"contentChanges":[{"text":"a"}]},"params":{"position":{},"textDocument":{}}}"#,
                    -2,
                ),
                (
                    r#"{"method":"exit","method":{"method":"exit"},"\u00ff":0,"i\u0064":1,"id\u0000":2,"params":{"patch":{"id":3},"select":"x"}}"#,
                    -2,
                ),
            ] {
                mem.write(&mut store, 196608, raw.as_bytes())?;
                assert_eq!(
                    decode.call(&mut store, raw.len() as u32)?,
                    expected,
                    "{raw}"
                );
            }
            let bytes = mem.data(&store);
            let start = u32::from_le_bytes(bytes[12000..12004].try_into()?) as usize;
            assert_eq!(bytes[start], b'1');
            assert_eq!(&bytes[12008..12064], &[0; 56]);
            // Escaped key suffixes cannot alias ASCII by dropping high bits.
            let escaped = r#"{"method":"\u0061","id":9,"\u0169d":0,"params":{"textDocument":{"uri":"🌱\ud834\udd1e\u03bb\u20AC","text":"\b\f\r\n\t\/\\\"\u0000"},"select":""}}"#;
            mem.write(&mut store, 196608, escaped.as_bytes())?;
            decode.call(&mut store, escaped.len() as u32)?;
            let bytes = mem.data(&store);
            let word = |i: usize| u32::from_le_bytes(bytes[i..i + 4].try_into().unwrap()) as usize;
            for (slot, expected) in [
                (0, "9"),
                (1, "a"),
                (2, "🌱𝄞λ€"),
                (4, "\x08\x0c\r\n\t/\\\"\0"),
                (9, ""),
            ] {
                let start = word(12000 + slot * 8);
                assert!(start >= 196608);
                assert_eq!(
                    &bytes[start..start + word(12004 + slot * 8)],
                    expected.as_bytes()
                );
            }
            for number in [
                "0",
                "-0",
                "-1",
                "1.5",
                "2e3",
                "9223372036854775807",
                "-9223372036854775808",
                "-9223372036854775809",
                "9223372036854775808",
                "18446744073709551615",
                "18446744073709551616",
                "99999999999999999999",
                "null",
                "true",
                "\"1\"",
            ] {
                let raw = r#"{"params":{"textDocument":{"version":N},"position":{"line":N,"character":N}}}"#.replace('N',number);
                let reference: serde_json::Value = serde_json::from_str(number)?;
                mem.write(&mut store, 196608, raw.as_bytes())?;
                decode.call(&mut store, raw.len() as u32)?;
                let bytes = mem.data(&store);
                let flags = bytes[12100];
                let wide = |at: usize| u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap());
                assert_eq!(
                    (flags & 2 != 0).then(|| wide(12024) as i64),
                    reference.as_i64(),
                    "{number}"
                );
                for (bit, at) in [(16, 12048), (32, 12056)] {
                    assert_eq!(
                        (flags & bit != 0).then(|| wide(at)),
                        reference.as_u64(),
                        "{number}"
                    );
                }
            }
            for raw in [
                "",
                "[",
                "01",
                "1e",
                "-.",
                "[true,]",
                "{\"a\":2,}",
                "null false",
                "truX",
                r#""\q""#,
                r#""\u123k""#,
                r#""\ud800\u0041""#,
                r#""\udfff""#,
                "\"\n\"",
                &format!("{}{}", "[".repeat(128), "]".repeat(128)),
            ] {
                mem.write(&mut store, 196608, raw.as_bytes())?;
                assert!(decode.call(&mut store, raw.len() as u32).is_err(), "{raw}");
            }
        }
        let define = driver.get_typed_func::<(u32, u32), ()>(&mut store, "define")?;
        let find = driver.get_typed_func::<u32, u32>(&mut store, "find")?;
        let read = driver.get_typed_func::<(u32, u32), u32>(&mut store, "read")?;
        let replace = driver.get_typed_func::<(u32, u32), ()>(&mut store, "replace")?;
        let release = driver.get_typed_func::<u32, ()>(&mut store, "release")?;
        let finish = driver.get_typed_func::<(), u32>(&mut store, "finish")?;
        let position = driver.get_typed_func::<(u32, u32), u64>(&mut store, "position")?;
        let cursor = driver.get_typed_func::<(u32, u32, u32), u32>(&mut store, "cursor")?;
        let reserve = driver.get_typed_func::<(u32, u32, u32, i64), i32>(&mut store, "reserve")?;
        let close = driver.get_typed_func::<u32, ()>(&mut store, "close")?;
        let lookup = driver.get_typed_func::<(u32, u32), u32>(&mut store, "lookup")?;
        let first = reserve.call(&mut store, (0, 3, 5, 1))? as u32;
        let empty = reserve.call(&mut store, (0, 0, 0, 1))? as u32;
        let active = reserve.call(&mut store, (0, 2, 9, 1))? as u32;
        mem.write(&mut store, 196613, b"a\0b")?;
        mem.write(&mut store, 196616, "x\n🎵λ\nxy".as_bytes())?;
        assert_eq!(lookup.call(&mut store, (0, 0))?, empty);
        mem.write(&mut store, 65536, b"a\0c")?;
        assert_eq!(lookup.call(&mut store, (3, 0))?, 0);
        mem.write(&mut store, 65536, b"a\0b")?;
        assert_eq!(lookup.call(&mut store, (3, 0))?, first);
        assert_eq!(reserve.call(&mut store, (active, 2, 9, 2))?, active as i32);
        assert_eq!(reserve.call(&mut store, (first, 3, 8388608, 2))?, -2);
        assert_eq!(reserve.call(&mut store, (0, 0, u32::MAX, 1))?, -2);
        assert_eq!(reserve.call(&mut store, (first, 3, 2, 2))?, first as i32);
        assert_eq!(&mem.data(&store)[196608..196617], "x\n🎵λ\n".as_bytes());
        mem.write(&mut store, 65536, b"xy")?;
        assert_eq!(lookup.call(&mut store, (2, 0))?, active);
        close.call(&mut store, empty)?;
        close.call(&mut store, first)?;
        assert!(close.call(&mut store, empty).is_err());
        assert!(close.call(&mut store, active + 1).is_err());
        for (line, col, expected) in [(0, 0, 1), (1, 1, 3), (1, 2, 7), (1, 9, 9), (3, 0, 10)] {
            assert_eq!(cursor.call(&mut store, (active, line, col))?, expected);
        }
        let source = "x\n🎵λ\n";
        for at in (0..=source.len()).chain((0..source.len()).rev()) {
            let before = &source[..source.floor_char_boundary(at)];
            let line = before.matches('\n').count() as u64;
            let col = before.rsplit('\n').next().unwrap().encode_utf16().count() as u64;
            assert_eq!(
                position.call(&mut store, (active, at as u32))?,
                line << 32 | col
            );
        }
        assert_eq!(position.call(&mut store, (active, u32::MAX))?, 2 << 32);
        assert_eq!(reserve.call(&mut store, (active, 2, 9, 3))?, active as i32);
        mem.write(&mut store, 196608, b"abcdefghi")?;
        assert_eq!(position.call(&mut store, (active, 9))?, 9);
        mem.write(&mut store, 196608, source.as_bytes())?;
        assert_eq!(reserve.call(&mut store, (active, 2, 9, 4))?, active as i32);
        let item = driver
            .get_typed_func::<(i32, u32, u32, u32, u32, u32, u32), u32>(&mut store, "item")?;
        let long = reserve.call(&mut store, (0, 0, 24, 1))? as u32;
        let body_start =
            u32::from_le_bytes(mem.data(&store)[long as usize..long as usize + 4].try_into()?)
                as usize;
        mem.write(&mut store, body_start, b"abcdefghijkl\nabcdefghijk")?;
        for (op, code, related, slots) in [
            (7, "", u32::MAX, 1),
            (9, "", u32::MAX, 1),
            (-4, "", u32::MAX, 1),
            (4, "INVALID_SOURCE", 0, 3),
            (4, "INVALID_SOURC_", u32::MAX, 2),
            (4, "OTHER", u32::MAX, 2),
        ] {
            mem.write(&mut store, 65536, code.as_bytes())?;
            let n = item.call(
                &mut store,
                (op, long, 12, 24, related, 2, code.len() as u32),
            )? as usize;
            assert!(n < 512);
            let record = std::str::from_utf8(&mem.data(&store)[65536..65536 + n])?;
            assert_eq!(record.matches('\x01').count(), slots);
            let value: serde_json::Value =
                serde_json::from_str(&record.replace('\x01', "\"data\""))?;
            if op != -4 {
                assert_eq!(
                    value["range"]["end"],
                    serde_json::json!({"line":1,"character":11})
                );
            }
            if op == 7 {
                assert_eq!(value["selectionRange"], value["range"]);
                assert_eq!(value["range"]["start"]["character"], 12);
            } else if op == 4 {
                assert_eq!(
                    value["severity"],
                    if code == "INVALID_SOURCE" { 1 } else { 2 }
                );
                assert_eq!(value.get("relatedInformation").is_some(), related == 0);
            }
        }
        assert!(item.call(&mut store, (8, long, 0, 0, 0, 0, 0)).is_err());
        // A bare CR ends the first eight-byte chunk. The following CRLF
        // advances once, and the final CR must not read past the body.
        let mixed = "abcdefg\r12345678\r\n🎵X\r";
        assert_eq!(mixed.len(), 24);
        assert_eq!(reserve.call(&mut store, (long, 0, 24, 2))?, long as i32);
        mem.write(&mut store, body_start, mixed.as_bytes())?;
        for (byte, point) in [(24, 3 << 32), (18, 2 << 32), (22, (2 << 32) | 2)] {
            assert_eq!(position.call(&mut store, (long, byte))?, point);
        }
        for (line, col, byte) in [(0, 99, 8), (1, 99, 17), (2, 1, 19), (2, 2, 23), (3, 0, 25)] {
            assert_eq!(cursor.call(&mut store, (long, line, col))?, byte);
        }
        close.call(&mut store, long)?;
        let header = driver.get_typed_func::<u32, i32>(&mut store, "header")?;
        assert_eq!(header.call(&mut store, 65537)?, -1);
        for (line, expected) in [
            ("bad", -1),
            ("bad\n", -1),
            ("bad key: 1\n", -1),
            (": 1\n", -1),
            ("Content-Type: application/json\r\n", 0),
            ("\n", -1),
            ("Content-Length: 8388609\n", -1),
            ("Content-Length: 1 2\n", -1),
            ("Content-Length: +2\n", -1),
            ("Content-Length: 0\n", -1),
            ("CONTENT-length:\t8388608 \r\n", 0),
            ("Content-Length: 2\n", -1),
            ("\r\n", 8388608),
            ("Content-Length: 012\n", 0),
            ("\n", 12),
        ] {
            mem.write(&mut store, 65536, line.as_bytes())?;
            assert_eq!(
                header.call(&mut store, line.len() as u32)?,
                expected,
                "{line}"
            );
        }
        let envelope = driver.get_typed_func::<(i32, i32), u32>(&mut store, "envelope")?;
        for (op, failed, payload, field) in [
            (1, 0, "", "result"),
            (2, 0, "null", "result"),
            (4, 0, "[]", "params"),
            (5, 0, "[]", "params"),
            (6, 0, "[]", "params"),
            (7, 0, "[]", "result"),
            (-2, 1, "\"shutdown\"", "error"),
            (10, 0, "\"λ\"", "result"),
            (10, 1, "\"missing line\"", "error"),
        ] {
            let start = envelope.call(&mut store, (op, failed))? as usize;
            let mut pieces = mem.data(&store)[start + 1..start + 256].split(|&b| b == 0);
            let mut next = || std::str::from_utf8(pieces.next().unwrap()).unwrap();
            let key = "\"λ\\u0000\"";
            let (a, b) = if mem.data(&store)[start] == 1 {
                (payload, key)
            } else {
                (key, payload)
            };
            let wire = format!("{}{a}{}{b}{}", next(), next(), next());
            let value: serde_json::Value = serde_json::from_str(&wire)?;
            assert_eq!(value["jsonrpc"], "2.0");
            assert!(value.get(field).is_some());
            if field == "params" {
                assert_eq!(value["params"]["uri"], "λ\0");
                assert!(value.get("id").is_none());
            } else {
                assert_eq!(value["id"], "λ\0");
            }
        }
        let reply = driver.get_typed_func::<u32, u32>(&mut store, "reply")?;
        for size in [0, 7, 8388608, u32::MAX] {
            let start = reply.call(&mut store, size)? as usize;
            assert_eq!(
                &mem.data(&store)[start..65568],
                format!("Content-Length: {size}\r\n\r\n").as_bytes()
            );
        }
        let preview = driver.get_typed_func::<(u32, u32, u32), i32>(&mut store, "preview")?;
        for (flags, expected) in [
            ((0, 0, 0), 0),
            ((0, 1, 0), -1),
            ((1, 0, 0), -2),
            ((1, 0, 1), 1),
            ((1, 1, 1), -1),
            ((0, 0, 1), 0),
            ((1, 0, 2), -2),
        ] {
            assert_eq!(preview.call(&mut store, flags)?, expected);
        }
        let change = driver.get_typed_func::<(u32, u32), i32>(&mut store, "change")?;
        mem.write(&mut store, 65536, &vec![2; 65536])?;
        assert_eq!(change.call(&mut store, (0, 65536))?, 65536);
        assert_eq!(change.call(&mut store, (65536, 1))?, 65537);
        mem.write(&mut store, 65536, &[2, 3, 2])?;
        assert_eq!(change.call(&mut store, (0, 3))?, -1);
        assert!(change.call(&mut store, (0, 65537)).is_err());
        assert!(change.call(&mut store, (8388609, 1)).is_err());
        let request =
            driver.get_typed_func::<(u32, u32, u32, i64, i32), i32>(&mut store, "request")?;
        mem.write(&mut store, 65536, b"textDocument/didChange")?;
        assert_eq!(request.call(&mut store, (22, 11, active, 4, 1))?, -3);
        for (method, flags, slot, selected, expected) in [
            ("initialize", 1, 0, 0, 1),
            ("initialized", 0, 0, 0, 0),
            ("unknown", 1, 0, 0, -5),
            ("", 65, 0, 0, -7),
            ("exit", 0, 0, 0, -1),
            ("textDocument/didOpen", 6, 0, 0, 4),
            ("textDocument/didOpen", 5, 0, 0, -8),
            ("textDocument/didOpen", 3, 0, 0, -9),
            ("textDocument/didChange", 11, active, 1, 5),
            ("textDocument/didChange", 11, 0, 1, -3),
            ("textDocument/didChange", 3, active, 0, -10),
            ("textDocument/didChange", 11, active, 0, -11),
            ("textDocument/didChange", 11, active, -1, -4),
            ("textDocument/didChange", 10, active, -1, 0),
            ("textDocument/hover", 1, active, 0, -12),
            ("textDocument/hover", 17, active, 0, -13),
            ("textDocument/hover", 49, active, 0, 10),
            ("textDocument/didClose", 0, 0, 0, 6),
            ("watt/query", 1, active, 0, 8),
            ("unknown", 1, active, 0, -6),
            ("shutdown", 1, 0, 0, 2),
            ("initialize", 1, 0, 0, -2),
            ("exit", 0, 0, 0, 3),
        ] {
            mem.write(&mut store, 65536, method.as_bytes())?;
            assert_eq!(
                request.call(&mut store, (method.len() as u32, flags, slot, 5, selected))?,
                expected
            );
        }

        close.call(&mut store, active)?;
        assert!(cursor.call(&mut store, (active, 0, 0)).is_err());
        assert!(position.call(&mut store, (active, 0)).is_err());
        if case == "space" {
            let wide = reserve.call(&mut store, (0, 65537, 0, 1))? as u32;
            let name = vec![b'x'; 65537];
            mem.write(&mut store, 196608, &name)?;
            mem.write(&mut store, 65536, &name[..65536])?;
            assert_eq!(lookup.call(&mut store, (65537, 0))?, 0);
            assert_eq!(lookup.call(&mut store, (65537, 65536))?, wide);
            mem.write(&mut store, 65536, b"y")?;
            assert_eq!(lookup.call(&mut store, (65537, 0))?, 0);
            mem.write(&mut store, 65536, b"x")?;
            assert_eq!(lookup.call(&mut store, (65537, 65536))?, 0);
            close.call(&mut store, wide)?;
            let full = reserve.call(&mut store, (0, 1, 8388607, i64::MAX))? as u32;
            assert_eq!(reserve.call(&mut store, (0, 1, 0, 1))?, -2);
            close.call(&mut store, full)?;
            for _ in 0..256 {
                assert!(reserve.call(&mut store, (0, 1, 0, 1))? > 0);
            }
            assert_eq!(reserve.call(&mut store, (0, 1, 0, 1))?, -1);
            close.call(&mut store, full)?;
            assert_eq!(reserve.call(&mut store, (0, 1, 0, 1))?, full as i32);
        }
        let id = 65536;
        let value = 131072;
        mem.write(&mut store, id, b"a\0b")?;
        mem.write(&mut store, value, b"old")?;
        define.call(&mut store, (3, 65536))?;
        match case {
            "unknown" => {
                mem.write(&mut store, id, b"a\0c")?;
                assert!(find.call(&mut store, 3).is_err());
            }
            "duplicate" => {
                define.call(&mut store, (3, 1))?;
                assert!(find.call(&mut store, 3).is_err());
            }
            "reads" => {
                let h = find.call(&mut store, 3)?;
                for _ in 0..63 {
                    assert_eq!(read.call(&mut store, (h, 65536))?, 65536);
                }
                assert!(read.call(&mut store, (h, 65536)).is_err());
            }
            "lookups" => {
                for n in 1..=256 {
                    assert_eq!(find.call(&mut store, 3)?, n);
                    release.call(&mut store, n)?;
                }
                assert!(find.call(&mut store, 3).is_err());
            }
            "proposals" | "space" => {
                let h = find.call(&mut store, 3)?;
                let (count, n) = if case == "space" {
                    (64, 65536)
                } else {
                    (256, 1)
                };
                for _ in 0..count {
                    replace.call(&mut store, (h, n))?;
                }
                assert!(replace.call(&mut store, (h, n)).is_err());
            }
            "fields" => {
                for _ in 0..62 {
                    define.call(&mut store, (3, 65536))?;
                }
                assert!(define.call(&mut store, (3, 65536)).is_err());
            }
            _ => {
                mem.write(&mut store, id, b"d")?;
                define.call(&mut store, (1, 3))?;
                let h = find.call(&mut store, 1)?;
                mem.write(&mut store, value, b"new")?;
                replace.call(&mut store, (h, 3))?;
                assert_eq!(read.call(&mut store, (h, 3))?, 3);
                assert_eq!(&mem.data(&store)[value..value + 3], b"old");
                release.call(&mut store, h)?;
                assert_eq!(finish.call(&mut store, ())?, 1);
                assert_eq!(&mem.data(&store)[4390912..4390915], b"new");
                assert!(find.call(&mut store, 1).is_err());
            }
        }
        missing.retain(|line| mem.data(&store)[base + line] == 0);
    }
    report("editor.watt", source, &missing, lines.len());
    Ok(())
}

// Use the linked-source fixture's instruction bytes. Insert the raw metadata
// ourselves so malformed sections reach the same instrumented driver.
fn check_profile_hints(store: &mut Store<()>, driver: &wasmtime::Instance) -> Result<()> {
    use wasm_encoder::{CustomSection, Section};
    use wasmparser::{Parser, Payload};

    const HINT: &str = "metadata.code.branch_hint";
    const OUTPUT: usize = 2_097_152;
    let core = wat::parse_str(
        include_str!("branch-hints.wat.txt")
            .replace(r#"(@metadata.code.branch_hint "\00")"#, "")
            .replace(r#"(@metadata.code.branch_hint "\01")"#, "")
            .replacen(
                "(module",
                r#"(module (func) (@custom "metadata.code.branch_Hint" "\ff")"#,
                1,
            ),
    )?;
    let insert = |bytes: &[u8], at: usize, data: &[u8]| {
        let mut input = bytes[..at].to_vec();
        CustomSection {
            name: HINT.into(),
            data: data.into(),
        }
        .append_to(&mut input);
        let offset = input.len() - data.len();
        input.extend_from_slice(&bytes[at..]);
        (input, offset)
    };
    let early = |data: &[u8]| insert(&core, 8, data);
    // Empty function 0, then br_if and if in classify. Pad the first length.
    let hints = [2, 0, 0, 1, 2, 11, 0x81, 0x80, 0x80, 0x80, 0, 0, 20, 1, 1];
    let (input, offset) = early(&hints);
    let mut body = 0;
    for payload in Parser::new(0).parse_all(&input) {
        if let Payload::CodeSectionEntry(code) = payload? {
            body = code.range().start;
        }
    }
    let arena = driver.get_memory(&mut *store, "memory").unwrap();
    let words = |store: &Store<()>, at: usize| {
        let bytes = &arena.data(store)[at..at + 16];
        std::array::from_fn::<_, 4, _>(|i| {
            u32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap())
        })
    };
    for (mode, shift, branch, condition) in [("instrument", 0, 46, 83), ("trace", 1, 41, 74)] {
        let rewrite = driver.get_typed_func::<u32, u32>(&mut *store, mode)?;
        arena.write(&mut *store, 0, &input)?;
        let n = rewrite.call(&mut *store, input.len() as u32)? as usize;
        let saved = arena.data(&*store)[OUTPUT..OUTPUT + n].to_vec();
        Validator::new().validate_all(&saved)?;
        assert_eq!(&arena.data(&*store)[..input.len()], input);
        assert_eq!(words(store, 4_001_200), [13, 6, 13, 0]);
        // The private tick import changes only the emitted function index.
        for (site, at) in [(4, 11), (8, 20)] {
            assert_eq!(
                words(store, 1_048_576 + 16 * site),
                [1, (body + at) as u32, site as u32, 0]
            );
        }
        let custom = Parser::new(0)
            .parse_all(&saved)
            .filter_map(|p| match p.unwrap() {
                Payload::CustomSection(c) if c.name() != "name" => Some((c.name(), c.data())),
                _ => None,
            })
            .collect::<Vec<_>>();
        let expected = [2, shift, 0, 1 + shift, 2, branch, 1, 0, condition, 1, 1];
        assert_eq!(
            custom,
            [
                (HINT, expected.as_slice()),
                ("metadata.code.branch_Hint", &b"\xff"[..])
            ]
        );

        for (bad, at) in [
            early(&[]),
            early(&[0, 0]), // trailing bytes
            early(&[1, 1, 1, 11, 0x81, 0x80, 0x80, 0x80, 16, 0]),
            early(&[1, 1, 1, 11, 2, 0, 1]),
            early(&[1, 1, 1, 11, 1, 2]),
            early(&[1, 1, 1, 3, 1, 0]), // i32.const
            early(&[1, 1, 1, 4, 1, 1]), // its immediate resembles if
            early(&[1, 1, 2, 11, 1, 0, 11, 1, 1]),
            early(&[1, 2, 0]), // nonexistent function
            insert(&input, offset + hints.len(), &hints),
            insert(&core, core.len(), &hints),
        ] {
            arena.write(&mut *store, 0, &bad)?;
            let err = rewrite.call(&mut *store, bad.len() as u32).unwrap_err();
            assert_eq!(
                err.downcast_ref::<wasmtime::Trap>(),
                Some(&wasmtime::Trap::UnreachableCodeReached)
            );
            assert_eq!(words(store, 4_001_200), [0, 0, 0, at as u32]);
            assert_eq!(&arena.data(&*store)[..bad.len()], bad);
            assert_eq!(&arena.data(&*store)[OUTPUT..OUTPUT + n], saved);
        }
        // A non-hint trap and a successful retry must both clear the diagnostic.
        if mode == "trace" {
            assert!(rewrite.call(&mut *store, 1_048_577).is_err());
            assert_eq!(words(store, 4_001_200), [0; 4]);
        }
        arena.write(&mut *store, 0, &input)?;
        assert_eq!(rewrite.call(&mut *store, input.len() as u32)? as usize, n);
        assert_eq!(words(store, 4_001_200), [13, 6, 13, 0]);
        assert_eq!(&arena.data(&*store)[OUTPUT..OUTPUT + n], saved);
    }
    Ok(())
}

// Exercise the private decoder without instantiating the target or its copies.
// One unreachable instruction makes the stack polymorphic for every atomic.
// The second discards any result after the following nop sentinel.
fn check_atomic_profile(store: &mut Store<()>, driver: &wasmtime::Instance) -> Result<()> {
    use wasmparser::{Parser, Payload, WasmFeatures};

    fn module(memories: &[u8], atomic: &[u8]) -> Vec<u8> {
        let mut bytes = b"\0asm\x01\0\0\0\x01\x04\x01\x60\0\0\x03\x02\x01\0".to_vec();
        bytes.extend([5, memories.len() as u8]);
        bytes.extend(memories);
        let size = u8::try_from(atomic.len() + 5).unwrap();
        bytes.extend([10, size + 2, 1, size, 0, 0]);
        bytes.extend(atomic);
        bytes.extend([1, 0, 11]);
        bytes
    }

    fn instructions(bytes: &[u8]) -> Result<Vec<&[u8]>> {
        for payload in Parser::new(0).parse_all(bytes) {
            if let Payload::CodeSectionEntry(body) = payload? {
                let mut reader = body.get_operators_reader()?;
                let mut ops = Vec::new();
                while !reader.eof() {
                    let start = reader.original_position();
                    reader.read()?;
                    ops.push(&bytes[start..reader.original_position()]);
                }
                return Ok(ops);
            }
        }
        anyhow::bail!("missing atomic function")
    }

    let memory = driver.get_memory(&mut *store, "memory").unwrap();
    let features = WasmFeatures::WASM2
        | WasmFeatures::MULTI_MEMORY
        | WasmFeatures::MEMORY64
        | WasmFeatures::THREADS;
    let narrow = [1, 3, 0, 1];
    let mixed = [2, 3, 1, 1, 7, 0, 1];
    let mut cases = vec![
        (vec![0], vec![0xfe, 3, 0]),
        (vec![1, 0, 1], vec![0xfe, 0x10, 2, 0]),
        (
            narrow.to_vec(),
            vec![0xfe, 0x90, 0, 2, 255, 255, 255, 255, 15],
        ),
    ];
    // Both waits, notify and nine rows of seven access widths. Select the
    // second memory with a padded index and an offset beyond memory32.
    for op in (0u8..=2).chain(0x10..=0x4e) {
        let align = match op {
            0 | 1 => 2,
            2 => 3,
            _ => [2, 3, 0, 1, 0, 1, 2][usize::from((op - 16) % 7)],
        };
        cases.push((
            mixed.to_vec(),
            vec![0xfe, op, 64 | align, 129, 0, 128, 128, 128, 128, 16],
        ));
    }
    for name in ["instrument", "trace"] {
        let rewrite = driver.get_typed_func::<u32, u32>(&mut *store, name)?;
        for (descriptor, atomic) in &cases {
            let input = module(descriptor, atomic);
            Validator::new_with_features(features).validate_all(&input)?;
            memory.write(&mut *store, 0, &input)?;
            let n = rewrite.call(&mut *store, input.len() as u32)? as usize;
            let data = memory.data(&*store);
            assert_eq!(&data[..input.len()], input);
            let copy = &data[2097152..2097152 + n];
            Validator::new_with_features(features).validate_all(copy)?;
            let ops = instructions(copy)?;
            let mut accesses = ops.iter().filter(|op| op[0] == 0xfe);
            assert_eq!(accesses.next().copied(), Some(atomic.as_slice()));
            assert!(accesses.next().is_none());
            assert_eq!(ops.iter().filter(|op| op[0] == 1).count(), 1);
            let word = |at: usize| u32::from_le_bytes(data[at..at + 4].try_into().unwrap());
            assert_eq!((word(4001200), word(4001208)), (4, 4));
            let first = input.len() - atomic.len() - 4;
            let offsets = [first, first + 1, input.len() - 3, input.len() - 2];
            for (index, offset) in offsets.into_iter().enumerate() {
                let slot = 1048576 + 16 * index;
                assert_eq!(
                    [word(slot), word(slot + 4), word(slot + 8), word(slot + 12)],
                    [0, offset as u32, index as u32, 0]
                );
            }
        }

        // An unterminated offset cannot borrow the body's final end byte.
        let mut truncated = module(&mixed, &[0xfe, 16, 2]);
        let end = truncated.len() - 1;
        truncated[end - 2..end].fill(128);
        memory.write(&mut *store, 0, &truncated)?;
        assert!(rewrite.call(&mut *store, truncated.len() as u32).is_err());
        for descriptors in [
            &[1, 2, 0][..],
            &[1, 6, 0],
            &[1, 8, 0],
            &[1, 3, 2, 1],
            &[1, 3, 0, 129, 128, 4],
        ] {
            let bytes = module(descriptors, &[0xfe, 3, 0]);
            memory.write(&mut *store, 0, &bytes)?;
            assert!(rewrite.call(&mut *store, bytes.len() as u32).is_err());
        }
        for atomic in [
            &[0xfe, 3, 1][..],
            &[0xfe, 4],
            &[0xfe, 15],
            &[0xfe, 79],
            &[0xfe, 131, 128, 128, 128, 16, 0],
            &[0xfe, 16, 66, 2, 0],
            &[0xfe, 16, 2, 128, 128, 128, 128, 16],
        ] {
            let bytes = module(&mixed, atomic);
            memory.write(&mut *store, 0, &bytes)?;
            assert!(rewrite.call(&mut *store, bytes.len() as u32).is_err());
        }

        // Valid exception modules are outside both rewriting profiles.
        // Test a tag without EH instructions and tagless EH independently.
        for bytes in [
            wat::parse_str("(module (memory 1 1 shared) (tag) (func atomic.fence))")?,
            module(&narrow, &[0x1f, 0x40, 0, 0x0b]),
            module(&narrow, &[0x0a]),
        ] {
            Validator::new_with_features(features | WasmFeatures::EXCEPTIONS)
                .validate_all(&bytes)?;
            memory.write(&mut *store, 0, &bytes)?;
            assert!(rewrite.call(&mut *store, bytes.len() as u32).is_err());
            assert_eq!(&memory.data(&*store)[..bytes.len()], bytes);

            // Reuse the same driver immediately after each rejection.
            let valid = module(&narrow, &[0xfe, 3, 0]);
            memory.write(&mut *store, 0, &valid)?;
            let n = rewrite.call(&mut *store, valid.len() as u32)? as usize;
            let data = memory.data(&*store);
            assert_eq!(&data[..valid.len()], valid);
            Validator::new_with_features(features).validate_all(&data[2097152..2097152 + n])?;
        }
    }
    Ok(())
}

fn check_typed_profile(store: &mut Store<()>, driver: &wasmtime::Instance) -> Result<()> {
    use wasmparser::{Operator, Parser, Payload};

    // Type 128 and both padded label indices occupy two bytes. In the
    // trace copy the tick import moves the initializer target 127 to 128.
    let text = include_str!("typed-references/profile.wat.txt")
        .replacen(
            "(module",
            &format!("(module {}", "(type (func))".repeat(128)),
            1,
        )
        .replacen(
            "(func $value",
            &format!("{}(func $value", "(func)".repeat(127)),
            1,
        )
        .replace("br_on_null $missing", "br_on_null $missing nop")
        .replace("br_on_non_null $ready", "br_on_non_null $ready nop");
    let mut input = wat::parse_str(text)?;
    for op in [0xd5, 0xd6] {
        let at = input.windows(3).position(|w| w == [op, 0, 1]).unwrap();
        input[at + 1..at + 3].copy_from_slice(&[0x80, 0]);
    }
    for op in [0x14, 0x15] {
        assert!(input.windows(3).any(|w| w == [op, 0x80, 1]));
    }
    let allowed = wasmtime::WasmFeatures::WASM2
        | wasmtime::WasmFeatures::FUNCTION_REFERENCES
        | wasmtime::WasmFeatures::TAIL_CALL
        | wasmtime::WasmFeatures::EXTENDED_CONST
        | wasmtime::WasmFeatures::MULTI_MEMORY;
    let engine = Engine::new(
        wasmtime::Config::new()
            .wasm_features(wasmtime::WasmFeatures::all() - allowed, false)
            .wasm_features(allowed, true)
            .wasm_branch_hinting(false)
            .consume_fuel(true),
    )?;
    Module::validate(&engine, &input)?;
    let mut offsets = vec![];
    for payload in Parser::new(0).parse_all(&input) {
        if let Payload::CodeSectionEntry(body) = payload? {
            for item in body.get_operators_reader()?.into_iter_with_offsets() {
                let (op, at) = item?;
                if !matches!(op, Operator::End | Operator::Else) {
                    offsets.push(at);
                }
            }
        }
    }
    assert_eq!(offsets.len(), 22);
    let arena = driver.get_memory(&mut *store, "memory").unwrap();
    let mut linker = Linker::new(&engine);
    linker.func_wrap(
        "watt",
        "tick",
        |mut caller: wasmtime::Caller<'_, Vec<i32>>, id: i32| {
            caller.data_mut().push(id);
        },
    )?;
    let mut bad = input.clone();
    let select = bad
        .windows(5)
        .position(|w| w == [0x1c, 1, 0x63, 0x80, 1])
        .unwrap();
    bad[select + 1] = 2;
    assert!(Module::validate(&engine, &bad).is_err());
    for mode in ["instrument", "trace"] {
        let rewrite = driver.get_typed_func::<u32, u32>(&mut *store, mode)?;
        arena.write(&mut *store, 0, &bad)?;
        assert!(rewrite.call(&mut *store, bad.len() as u32).is_err());
        assert_eq!(&arena.data(&*store)[..bad.len()], bad);
        arena.write(&mut *store, 0, &input)?;
        let n = rewrite.call(&mut *store, input.len() as u32)? as usize;
        let bytes = arena.data(&*store);
        assert_eq!(&bytes[..input.len()], input);
        let word = |at| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
        assert_eq!(word(4_001_200), offsets.len());
        for (i, &offset) in offsets.iter().enumerate() {
            assert_eq!(word(1_048_576 + 16 * i + 4), offset);
        }
        let copy = Module::new(&engine, &bytes[2_097_152..2_097_152 + n])?;
        let mut observer = Store::new(&engine, Vec::<i32>::new());
        observer.set_fuel(1_000_000)?;
        let instance = linker.instantiate(&mut observer, &copy)?;
        let main = instance.get_typed_func::<(), i32>(&mut observer, "main")?;
        assert_eq!(main.call(&mut observer, ())?, 42);
        if mode == "trace" {
            // call_ref at 12 suspends main, return_call_ref at 3 replaces
            // the tail frame. Only the two ordinary calls emit returns.
            assert_eq!(
                observer.data(),
                &[
                    4,
                    5,
                    6,
                    7,
                    8,
                    9,
                    10,
                    16384 + 12,
                    0,
                    32768,
                    13,
                    14,
                    15,
                    16,
                    17,
                    18,
                    19,
                    16384 + 20,
                    1,
                    2,
                    3,
                    0,
                    32768,
                    21,
                ]
            );
        } else {
            assert!(observer.data().is_empty());
            for (i, offset) in offsets.iter().enumerate() {
                let hits = instance
                    .get_global(&mut observer, &format!("__watt_hits_{offset}"))
                    .unwrap();
                let count = match i {
                    0 => 2,
                    11 => 0,
                    _ => 1,
                };
                assert_eq!(hits.get(&mut observer).i64(), Some(count), "site {i}");
            }
        }
    }
    Ok(())
}

#[test]
fn measurement_driver_source_lines() -> Result<()> {
    let source = include_str!("../bootstrap/measure.watt");
    let (bytes, base, lines) = instrument(source)?;
    check_data_ranges("measure.watt", &bytes)?;
    let engine = Engine::default();
    let mut store = Store::new(&engine, ());
    let module = Module::new(&engine, bytes)?;
    let driver = wasmtime::Instance::new(&mut store, &module, &[])?;
    let identity = wasmtime::Func::wrap(&mut store, |x: i32| x);
    driver.get_table(&mut store, "workload").unwrap().set(
        &mut store,
        0,
        wasmtime::Ref::Func(Some(identity)),
    )?;
    let begin = driver.get_typed_func::<(u32, u32, u32, u32), u32>(&mut store, "profile_begin")?;
    let step =
        driver.get_typed_func::<(u32, u32, u32, u32, u32), u32>(&mut store, "profile_step")?;
    let plain = (1, 100, 1, 0, 0);
    let counted = (2, 100, 1, 16384, 0);
    assert_eq!(step.call(&mut store, plain)?, 0);
    for invalid in [
        (2, 1, 1, 1),
        (1, 3, 1, 1),
        (0, 4, 1, 0),
        (1, 0, 1, 1),
        (0, 1, 0, 0),
        (0, 2, 101, 0),
        (1, 1, 1, 4097),
        (0, 1, 1, 1),
        (1, 2, 1, 0),
    ] {
        assert_eq!(begin.call(&mut store, invalid)?, 0);
        assert_eq!(step.call(&mut store, plain)?, 0);
    }
    // A sampler may be available but disabled. A short enabled run can
    // also return no stacks without losing its distinct third pass.
    for capability in [0, 1, 2] {
        assert_eq!(begin.call(&mut store, (0, capability, 100, 0))?, 1);
        assert_eq!(step.call(&mut store, plain)?, 2);
        assert_eq!(step.call(&mut store, counted)?, 5);
        assert_eq!(step.call(&mut store, (5, 100, 1, 16384, 0))?, 0);
    }
    for (capability, pass, stacks) in [(1, 3, 4096), (2, 4, 0)] {
        assert_eq!(begin.call(&mut store, (1, capability, 100, 4096))?, 1);
        assert_eq!(step.call(&mut store, plain)?, 2);
        assert_eq!(step.call(&mut store, counted)?, pass);
        assert_eq!(step.call(&mut store, (pass, 100, 1, 16384, stacks))?, 5);
        assert_eq!(step.call(&mut store, counted)?, 0);
    }
    // A wrong pass, truncated row set, tuple mismatch, changed site set
    // or over-budget stack count consumes the ticket even on rejection.
    for (completed, invalid) in [
        (0, counted),
        (0, (1, 100, 1, 1, 0)),
        (0, (1, 99, 1, 0, 0)),
        (1, plain),
        (1, (2, 100, 0, 0, 0)),
        (1, (2, 100, 1, 16385, 0)),
        (1, (2, 100, 1, 16384, 1)),
        (2, (4, 100, 1, 16384, 0)),
        (2, (3, 100, 0, 16384, 0)),
        (2, (3, 100, 1, 16383, 0)),
        (2, (3, 100, 1, 16384, 2)),
    ] {
        assert_eq!(begin.call(&mut store, (1, 1, 100, 1))?, 1);
        let passes = [plain, counted, (3, 100, 1, 16384, 1)];
        for &pass in &passes[..completed] {
            assert_eq!(step.call(&mut store, pass)?, pass.0 + 1);
        }
        assert_eq!(step.call(&mut store, invalid)?, 0);
        assert_eq!(step.call(&mut store, passes[completed])?, 0);
    }
    let allowed = driver.get_typed_func::<(u32, u32, u32), u32>(&mut store, "allowed")?;
    for (dims, expected) in [
        ((1, 1, 1), 1),
        ((1, 1_000_000, 10), 1),
        ((1, 1_000_000, 11), 0),
        ((33, 1, 1), 0),
        ((1, 0, 1), 0),
        ((1, 1, 32), 0),
    ] {
        assert_eq!(allowed.call(&mut store, dims)?, expected);
    }
    let prepare = driver.get_typed_func::<(u32, u64, i32, i32), ()>(&mut store, "prepare")?;
    let sample = driver.get_typed_func::<(), i64>(&mut store, "sample")?;
    let observe = driver.get_typed_func::<u64, f64>(&mut store, "observe")?;
    let median = driver.get_typed_func::<(), f64>(&mut store, "median")?;
    let mad = driver.get_typed_func::<(), f64>(&mut store, "mad")?;
    let rate = driver.get_typed_func::<(), f64>(&mut store, "rate")?;
    let passes = driver.get_typed_func::<(u64, u32), u32>(&mut store, "passes")?;
    assert!(sample.call(&mut store, ()).is_err());
    assert!(median.call(&mut store, ()).is_err());
    for dims in [(0, 0, 1, 1), (1, 0, 1, 0)] {
        assert!(prepare.call(&mut store, dims).is_err());
    }
    prepare.call(&mut store, (2, 42, -5, -5))?;
    assert_eq!(sample.call(&mut store, ())?, -160);
    for ns in [6, 2, 4] {
        assert_eq!(observe.call(&mut store, ns)?, ns as f64 / 2.0);
    }
    assert_eq!(median.call(&mut store, ())?, 2.0);
    assert_eq!(mad.call(&mut store, ())?, 1.0);
    assert_eq!(rate.call(&mut store, ())?, 500_000_000.0);
    assert_eq!(passes.call(&mut store, (3, 1))?, 0);
    assert_eq!(passes.call(&mut store, (4, 1))?, 1);
    observe.call(&mut store, 10)?;
    assert_eq!(median.call(&mut store, ())?, 2.5);
    for _ in 4..31 {
        observe.call(&mut store, 0)?;
    }
    assert_eq!(passes.call(&mut store, (4, 1))?, 0);
    assert!(observe.call(&mut store, 1).is_err());
    let plan = driver.get_typed_func::<(u32, u32, u32), u32>(&mut store, "comparison")?;
    for (flags, code) in [
        ((1, 0, 1), 0),
        ((0, 0, 0), 1),
        ((0, 0, 1), 2),
        ((0, 1, 0), 3),
        ((1, 1, 0), 4),
    ] {
        assert_eq!(plan.call(&mut store, flags)?, code);
    }
    let reset = driver.get_typed_func::<(), ()>(&mut store, "reset")?;
    let record = driver.get_typed_func::<f64, ()>(&mut store, "record")?;
    let remember = driver.get_typed_func::<(), ()>(&mut store, "remember")?;
    let verdict = driver.get_typed_func::<u32, u32>(&mut store, "verdict")?;
    for invalid in [f64::NAN, f64::INFINITY, 0.0, -0.01] {
        reset.call(&mut store, ())?;
        record.call(&mut store, invalid)?;
        assert_eq!(passes.call(&mut store, (0, 0))?, 0);
    }
    for (value, code) in [(1.0, 2), (2.0, 0), (3.0, 0), (4.0, 0), (5.0, 3)] {
        reset.call(&mut store, ())?;
        for ns in [4.0, 2.0, 3.0] {
            record.call(&mut store, ns)?;
        }
        remember.call(&mut store, ())?;
        for _ in 0..2 {
            record.call(&mut store, value)?;
        }
        assert_eq!(verdict.call(&mut store, 0)?, 0);
        record.call(&mut store, value)?;
        assert_eq!(verdict.call(&mut store, 0)?, code);
        assert_eq!(verdict.call(&mut store, 1)?, 1);
    }
    let encode = driver.get_typed_func::<(u32, u32, u32, u32), u32>(&mut store, "pprof")?;
    let arena = driver.get_memory(&mut store, "memory").unwrap();
    let limitations = driver.get_typed_func::<(u32, u32, u32), u32>(&mut store, "limitations")?;
    let n = limitations.call(&mut store, (0, 0, 0))? as usize;
    assert_eq!(&arena.data(&store)[2097152..2097152+n],b"allocations, allocated_bytes, live_bytes, peak_live_bytes, host_memory, cpu_samples, source_locations, timing");
    assert_eq!(limitations.call(&mut store, (1, 1, 1))?, 70);
    let row = driver
        .get_typed_func::<(u32, u32, u32, u32, u32, u64, u32, u32, u64), u32>(&mut store, "site")?;
    arena.write(&mut store, 0, "λ".as_bytes())?;
    for (pages, label) in [(0, "Some(0)"), (u64::MAX, "None")] {
        let n = row.call(&mut store, (2, 1, 3, 7, 128, u64::MAX, 4, 8, pages))? as usize;
        assert_eq!(&arena.data(&store)[2097152..2097152+n],format!("λ:1:3 wasm-function[7] @128 hits=18446744073709551615 exclusive=4 inclusive=8 growth_pages={label}").as_bytes());
    }
    // Two sites, one shared function, an empty stack and a full stack.
    // 64 frames force the nested protobuf length to use two bytes.
    let mut input = vec![0u8; 68];
    input[24] = 1;
    input.extend(0u32.to_le_bytes());
    input.extend(64u32.to_le_bytes());
    input.extend([255u8; 256]);
    input.extend([0u8; 16]);
    arena.write(&mut store, 0, &input)?;
    let len = input.len() as u32;
    assert!(encode.call(&mut store, (len, 2, 1, 2))? > 128);
    assert!(encode.call(&mut store, (8, 0, 0, 0))? > 0);
    for args in [
        (len - 1, 2, 1, 2),
        (len + 1, 2, 1, 2),
        (2097153, 0, 0, 0),
        (8, 0, 0, 4097),
        (8, 0, 1, 0),
    ] {
        assert!(encode.call(&mut store, args).is_err());
    }
    for (offset, value) in [(76, 2u32), (72, 65)] {
        arena.write(&mut store, offset, &value.to_le_bytes())?;
        assert!(encode.call(&mut store, (len, 2, 1, 2)).is_err());
    }
    arena.write(&mut store, 0, &2000000u32.to_le_bytes())?;
    assert!(encode.call(&mut store, (2000008, 0, 0, 0)).is_err());
    let attribute = driver.get_typed_func::<(u32, u32, u32), u32>(&mut store, "attribute")?;
    let frames = [3u32, 1, 1, 0, 0, 2, u32::MAX, 0, 1, 1];
    let encoded = frames
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect::<Vec<_>>();
    arena.write(&mut store, 0, &encoded)?;
    assert_eq!(attribute.call(&mut store, (40, 2, 4))?, 2);
    let counts = |store: &_| {
        arena.data(store)[2097152..2097176]
            .as_chunks::<4>()
            .0
            .iter()
            .map(|w| u32::from_le_bytes(*w))
            .collect::<Vec<_>>()
    };
    assert_eq!(counts(&store), [0, 2, 3, 2, 2, 4]);
    assert_eq!(attribute.call(&mut store, (0, 2, 0))?, 0);
    assert_eq!(counts(&store), [0; 6]);
    for invalid in [
        (40, 1, 4),
        (40, 2, 3),
        (39, 2, 4),
        (0, 16385, 0),
        (0, 0, 4097),
        (2097153, 1, 1),
    ] {
        assert!(attribute.call(&mut store, invalid).is_err());
    }
    arena.write(&mut store, 0, &65u32.to_le_bytes())?;
    assert!(attribute.call(&mut store, (4, 2, 1)).is_err());
    let locations = driver.get_typed_func::<u32, u32>(&mut store, "locations")?;
    let mut mapped = b"\0asm\x01\0\0\0\0\x2d\x0bwatt.map.v1".to_vec();
    for word in [0u32, 1, 1] {
        mapped.extend(word.to_le_bytes());
    }
    mapped.push(b'x');
    for word in [7u32, 0, 3, 4, 8] {
        mapped.extend(word.to_le_bytes());
    }
    arena.write(&mut store, 0, &mapped)?;
    assert_eq!(locations.call(&mut store, mapped.len() as u32)?, 8);
    assert_eq!(arena.data(&store)[2097152], 7);
    for at in [8, 9, 10, 19, 26, 33, 35, 39, 51] {
        let mut bad = mapped.clone();
        bad[at] = 255;
        arena.write(&mut store, 0, &bad)?;
        assert!(
            locations.call(&mut store, bad.len() as u32).is_err(),
            "{at}"
        );
    }
    let capture = driver.get_typed_func::<(u32, u32), u32>(&mut store, "capture")?;
    for bad in [32768, 32769] {
        assert!(capture.call(&mut store, (bad, 1)).is_err());
    }
    for i in 0..70 {
        assert_eq!(capture.call(&mut store, (16384 + i, 0))?, 0);
    }
    assert_eq!(capture.call(&mut store, (3, 1))?, 64);
    assert_eq!(&arena.data(&store)[..8], &[3, 0, 0, 0, 69, 0, 0, 0]);
    for _ in 0..70 {
        assert_eq!(capture.call(&mut store, (32768, 1))?, 0);
    }
    assert_eq!(capture.call(&mut store, (3, 1))?, 1);
    check_profile_hints(&mut store, &driver)?;
    check_typed_profile(&mut store, &driver)?;
    check_atomic_profile(&mut store, &driver)?;
    decoder::check(&mut store, &driver)?;
    let trace = driver.get_typed_func::<u32, u32>(&mut store, "trace")?;
    let instrument = driver.get_typed_func::<u32, u32>(&mut store, "instrument")?;
    let recursive = wat::parse_str(
        r#"(module
        (memory (export "memory") 1)
        (func $down (param i32) (result i32)
          local.get 0 if
            local.get 0 i32.const 1 i32.sub call $down return
          end i32.const 42)
        (func (export "main") (result i32) i32.const 2 call $down))"#,
    )?;
    arena.write(&mut store, 0, &recursive)?;
    let length = trace.call(&mut store, recursive.len() as u32)? as usize;
    let traced = Module::new(&engine, &arena.data(&store)[2097152..2097152 + length])?;
    let mut observer = Store::new(&engine, Vec::<i32>::new());
    let mut linker = Linker::new(&engine);
    linker.func_wrap(
        "watt",
        "tick",
        |mut caller: wasmtime::Caller<'_, Vec<i32>>, id: i32| {
            caller.data_mut().push(id);
        },
    )?;
    let copy = linker.instantiate(&mut observer, &traced)?;
    assert!(copy.get_memory(&mut observer, "memory").is_some());
    assert_eq!(
        copy.get_typed_func::<(), i32>(&mut observer, "main")?
            .call(&mut observer, ())?,
        42
    );
    assert_eq!(
        observer.data(),
        &[
            8, 16393, 0, 1, 2, 3, 4, 16389, 0, 1, 2, 3, 4, 16389, 0, 1, 7, 32768, 6, 32768, 6,
            32768
        ]
    );
    assert_eq!(&arena.data(&store)[..recursive.len()], recursive);
    // The tick import shifts $via and the table's $answer by one. Neither
    // tail transfer leaves a caller frame or a matching return event.
    let tail = wat::parse_str(
        r#"(module
        (table 1 funcref) (elem (i32.const 0) func $answer)
        (func $answer (result i32) i32.const 42)
        (func $via (result i32) i32.const 0 return_call_indirect (result i32))
        (func $forward (result i32) return_call $via)
        (func (export "main") (result i32) call $forward))"#,
    )?;
    arena.write(&mut store, 0, &tail)?;
    let n = trace.call(&mut store, tail.len() as u32)? as usize;
    let module = Module::new(&engine, &arena.data(&store)[2097152..2097152 + n])?;
    observer.data_mut().clear();
    let copy = linker.instantiate(&mut observer, &module)?;
    assert_eq!(
        copy.get_typed_func::<(), i32>(&mut observer, "main")?
            .call(&mut observer, ())?,
        42
    );
    assert_eq!(observer.data(), &[16384 + 4, 3, 1, 2, 0, 32768]);
    assert_eq!(&arena.data(&store)[..tail.len()], tail);
    for (index, value, sizes) in [(0u8, 17, [2u64, 1]), (1, 42, [1, 2])] {
        // Change just the selected memory. Neither the two-byte offset nor
        // the SIMD lane is a separate instruction in the trace.
        let access = include_str!("multi-memory/accounting/profile-access.wat.txt")
            .replace(" 1 offset=131", &format!(" {index} offset=131"));
        let bytes = wat::parse_str(access)?;
        arena.write(&mut store, 0, &bytes)?;
        let n = trace.call(&mut store, bytes.len() as u32)? as usize;
        assert_eq!(&arena.data(&store)[..bytes.len()], bytes);
        let traced = Module::new(&engine, &arena.data(&store)[2097152..2097152 + n])?;
        observer.data_mut().clear();
        let copy = linker.instantiate(&mut observer, &traced)?;
        for name in ["scalar", "vector", "lane"] {
            let load = copy.get_typed_func::<(), i32>(&mut observer, name)?;
            assert_eq!(load.call(&mut observer, ())?, value, "{name}");
        }
        assert_eq!(observer.data(), &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9]);

        // Site 1 follows i32.const. Its page counter must describe actual
        // growth of the selected memory even after the second request fails.
        let grow = include_str!("multi-memory/accounting/profile-grow.wat.txt")
            .replace("memory.grow 1", &format!("memory.grow {index}"));
        let bytes = wat::parse_str(grow)?;
        arena.write(&mut store, 0, &bytes)?;
        let n = instrument.call(&mut store, bytes.len() as u32)? as usize;
        let data = arena.data(&store);
        assert_eq!(&data[..bytes.len()], bytes);
        let site = 1_048_576 + 16;
        let at = u32::from_le_bytes(data[site + 4..site + 8].try_into()?) as usize;
        assert_eq!(&bytes[at..at + 2], &[0x40, index]);
        let counted = Module::new(&engine, &data[2097152..2097152 + n])?;
        let copy = wasmtime::Instance::new(&mut observer, &counted, &[])?;
        let main = copy.get_typed_func::<(), i32>(&mut observer, "main")?;
        let left = copy.get_memory(&mut observer, "left").unwrap();
        let right = copy.get_memory(&mut observer, "right").unwrap();
        let pages = copy
            .get_global(&mut observer, &format!("__watt_pages_{at}"))
            .unwrap();
        let hits = copy
            .get_global(&mut observer, &format!("__watt_hits_{at}"))
            .unwrap();
        for (result, calls) in [(1, 1), (-1, 2)] {
            assert_eq!(main.call(&mut observer, ())?, result);
            assert_eq!([left.size(&observer), right.size(&observer)], sizes);
            assert_eq!(pages.get(&mut observer).i64(), Some(1));
            assert_eq!(hits.get(&mut observer).i64(), Some(calls));
        }
    }
    // Compile-only driver instrumentation can be tested independently of
    // the still-disabled production memory64 profile. Only this fixture's
    // separate reference engine enables wide memories and no imports.
    let wide_bytes = wat::parse_str(include_str!("memory64/profile-grow.wat.txt"))?;
    arena.write(&mut store, 0, &wide_bytes)?;
    let n = instrument.call(&mut store, wide_bytes.len() as u32)? as usize;
    let data = arena.data(&store);
    assert_eq!(&data[..wide_bytes.len()], wide_bytes);
    let wide_copy = &data[2097152..2097152 + n];
    let profile = wasmparser::WasmFeatures::WASM2
        | wasmparser::WasmFeatures::MULTI_MEMORY
        | wasmparser::WasmFeatures::MEMORY64;
    Validator::new_with_features(profile).validate_all(wide_copy)?;
    let mut wide_offsets = Vec::new();
    for payload in wasmparser::Parser::new(0).parse_all(&wide_bytes) {
        if let wasmparser::Payload::CodeSectionEntry(body) = payload? {
            for item in body.get_operators_reader()?.into_iter_with_offsets() {
                if let (wasmparser::Operator::MemoryGrow { mem }, at) = item? {
                    wide_offsets.push((mem, at));
                }
            }
        }
    }
    assert_eq!(wide_offsets.len(), 2);
    let mut reference_config = wasmtime::Config::new();
    reference_config
        .wasm_features(wasmtime::WasmFeatures::MEMORY64, true)
        .consume_fuel(true);
    let reference = Engine::new(&reference_config)?;
    let counted = Module::new(&reference, wide_copy)?;
    let mut target = Store::new(&reference, ());
    target.set_fuel(1_000_000)?;
    let copy = wasmtime::Instance::new(&mut target, &counted, &[])?;
    let grow32 = copy.get_typed_func::<(), i32>(&mut target, "grow32")?;
    let grow64 = copy.get_typed_func::<(), i64>(&mut target, "grow64")?;
    let left = copy.get_memory(&mut target, "left").unwrap();
    let right = copy.get_memory(&mut target, "right").unwrap();
    for (result, calls) in [(1, 1), (-1, 2)] {
        assert_eq!(grow32.call(&mut target, ())?, result);
        assert_eq!(grow64.call(&mut target, ())?, i64::from(result));
        assert_eq!([left.size(&target), right.size(&target)], [2, 2]);
        for &(_, at) in &wide_offsets {
            let pages = copy
                .get_global(&mut target, &format!("__watt_pages_{at}"))
                .unwrap();
            let hits = copy
                .get_global(&mut target, &format!("__watt_hits_{at}"))
                .unwrap();
            assert_eq!(pages.get(&mut target).i64(), Some(1));
            assert_eq!(hits.get(&mut target).i64(), Some(calls));
        }
    }
    assert!(copy
        .get_typed_func::<(), i32>(&mut target, "far")?
        .call(&mut target, ())
        .is_err());
    // Reusing the same driver must not inherit the previous width table.
    let memory32 = wat::parse_str(include_str!("multi-memory/accounting/profile-grow.wat.txt"))?;
    arena.write(&mut store, 0, &memory32)?;
    let n = instrument.call(&mut store, memory32.len() as u32)? as usize;
    Validator::new().validate_all(&arena.data(&store)[2097152..2097152 + n])?;
    let start = wat::parse_str("(module (func $f nop) (start $f))")?;
    arena.write(&mut store, 0, &start)?;
    assert!(trace.call(&mut store, start.len() as u32).is_err());

    // Shifting function 127 expands the LEB in initializers and code.
    let boundary = format!(
        r#"(module
        (type $answer (func (result i32)))
        (table 2 funcref) (table $other 2 funcref)
        {}
        (func $f (result i32) i32.const 42)
        (global funcref (ref.func $f))
        (elem (i32.const 0) funcref (ref.func $f) (ref.null func))
        (elem (table $other) (i32.const 1) func $f)
        (elem (table $other) (i32.const 0) funcref (ref.func $f))
        (elem funcref (ref.func $f))
        (elem declare funcref (ref.func $f))
        (func (export "main") (result i32)
          ref.null func ref.is_null drop ref.func $f drop
          i32.const 0 call_indirect (type $answer)))"#,
        "(func nop)".repeat(127)
    );
    // Replace each table index and its following nop with a padded
    // two-byte index for table 1. This keeps both length fields intact
    // without exceeding the validator's limit of 100 tables.
    let mut tables = wat::parse_str(
        r#"(module (table 0 funcref) (table 0 42 funcref)
        (func $size (result i32) table.size 1 nop)
        (func (export "main") (result i32)
          ref.null func i32.const 42 table.grow 1 nop drop
          i32.const 0 ref.null func i32.const 42 table.fill 1 nop
          call $size))"#,
    )?;
    for op in [15, 16, 17] {
        let at = tables
            .windows(4)
            .position(|w| w == [0xfc, op, 1, 1])
            .unwrap();
        tables[at + 2..at + 4].copy_from_slice(&[0x81, 0]);
    }
    Validator::new().validate_all(&tables)?;
    for fixture in [
        include_str!("../examples/compat/segments.wat"),
        boundary.as_str(),
        r#"(module (memory 1)
          (func $lane (param v128) (result i32) local.get 0 i32x4.extract_lane 0)
          (func (export "main") (result i32)
            i32.const 0 v128.const i32x4 42 11 253 64 v128.store offset=128
            i32.const 0 i32.const 0 v128.load32_zero offset=128
            v128.load8_lane offset=128 15
            v128.const i64x2 0 0
            i8x16.shuffle 0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 31
            call $lane))"#,
    ]
    .into_iter()
    .map(wat::parse_str)
    .chain([Ok(tables)])
    {
        let bytes = fixture?;
        arena.write(&mut store, 0, &bytes)?;
        let n = trace.call(&mut store, bytes.len() as u32)? as usize;
        assert_eq!(&arena.data(&store)[..bytes.len()], bytes);
        let module = Module::new(&engine, &arena.data(&store)[2097152..2097152 + n])?;
        observer.data_mut().clear();
        let copy = linker.instantiate(&mut observer, &module)?;
        assert_eq!(
            copy.get_typed_func::<(), i32>(&mut observer, "main")?
                .call(&mut observer, ())?,
            42
        );
        assert!(observer.data().iter().any(|id| (16384..32768).contains(id)));
        assert_eq!(observer.data().last(), Some(&32768));
    }
    for text in [
        include_str!("references/dispatch.wat"),
        include_str!("references/extern.wat"),
        include_str!("../examples/measure/profile.watt"),
        r#"(module (func nop))"#,
        r#"(module (global (mut i32) (i32.const 0)) (memory 1)
          (func (export "__watt_hits_1") (export "__wattx_pages_2") (export "__wattz")
            (export "another") (export "__wattxx") (export "__watte")
            (param i32)
            local.get 0 if nop else nop end
            block i32.const 0 br_table 0 0 end
            i32.const 0 i32.load drop
            f64.const 4 drop f32.const 2 drop
            f32.const 2 i32.trunc_sat_f32_s drop
            i32.const 0 i32.const 1 i32.const 0 select (result i32) drop
            i32.const 0 i32.const 0 i32.const 0 memory.fill))"#,
    ] {
        let bytes = wat::parse_str(text)?;
        arena.write(&mut store, 0, &bytes)?;
        let n = instrument.call(&mut store, bytes.len() as u32)? as usize;
        assert_eq!(&arena.data(&store)[..bytes.len()], bytes);
        Validator::new().validate_all(&arena.data(&store)[2097152..2097152 + n])?;
    }
    // A real, empty body is distinct from an absent code section. Switch
    // passes on this same driver to expose stale counters after nonempty input.
    let empty = wat::parse_str(r#"(module (func (export "main") (local i64)))"#)?;
    for sampling in [false, true, false] {
        arena.write(&mut store, 0, &empty)?;
        let rewrite = if sampling { &trace } else { &instrument };
        let n = rewrite.call(&mut store, empty.len() as u32)? as usize;
        let data = arena.data(&store);
        let copy = &data[2097152..2097152 + n];
        assert_eq!(&data[..empty.len()], empty);
        assert_eq!(&data[4001200..4001204], &[0; 4]);
        assert_eq!(&data[4001208..4001212], &[0; 4]);
        Validator::new().validate_all(copy)?;
        if sampling {
            let traced = Module::new(&engine, copy)?;
            let mut observer = Store::new(&engine, Vec::<i32>::new());
            let module = linker.instantiate(&mut observer, &traced)?;
            module
                .get_typed_func::<(), ()>(&mut observer, "main")?
                .call(&mut observer, ())?;
            assert!(observer.data().is_empty());
        } else {
            assert_eq!(copy, empty);
        }
    }
    let long = wat::parse_str(format!(
        r#"(module (func (export "__watt{}") nop))"#,
        "x".repeat(16384)
    ))?;
    arena.write(&mut store, 0, &long)?;
    instrument.call(&mut store, long.len() as u32)?;
    for text in ["(module)", r#"(module (import "a" "b" (func)))"#] {
        let bytes = wat::parse_str(text)?;
        arena.write(&mut store, 0, &bytes)?;
        assert!(instrument.call(&mut store, bytes.len() as u32).is_err());
    }
    assert!(instrument.call(&mut store, 1048577).is_err());
    let memory = driver.get_memory(&mut store, "memory").unwrap();
    let missing = lines
        .iter()
        .copied()
        .filter(|line| memory.data(&store)[base + line] == 0)
        .collect();
    report("measure.watt", source, &missing, lines.len());
    Ok(())
}

#[test]
#[should_panic(expected = "alias.watt overlapping data at 4294967295")]
fn bootstrap_data_ranges_use_unsigned_memory32_addresses() {
    // Validate without allocating the 65,536 pages. The last byte ends at
    // 2^32, and its signed and unsigned spellings name the same address.
    let check = |file, fields: &str| {
        let bytes = wat::parse_str(format!("(module (memory 65536) {fields})")).unwrap();
        Validator::new().validate_all(&bytes).unwrap();
        check_data_ranges(file, &bytes).unwrap();
    };
    check(
        "adjacent.watt",
        r#"(data (i32.const 65535) "A") (data (i32.const 65536) "B")
           (data (i32.const 4294967294) "C") (data (i32.const -1) "D")"#,
    );
    check(
        "alias.watt",
        r#"(data (i32.const 4294967295) "A") (data (i32.const -1) "B")"#,
    );
}

#[path = "measurement/decoder.rs"]
mod decoder;
