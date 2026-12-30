use super::*;

fn invoke(source: &str, tests: &str, command: &str) -> String {
    invoke_mode(source, tests, command, 0)
}

fn invoke_mode(source: &str, tests: &str, command: &str, mode: u32) -> String {
    let binary = wat::parse_str(source).unwrap();
    let suite = if tests.is_empty() {
        vec![]
    } else {
        wat::parse_str(tests).unwrap()
    };
    let bytes = [binary.as_slice(), suite.as_slice(), command.as_bytes()].concat();
    let pointer = prepare(bytes.len());
    INPUT.with_borrow_mut(|mem| {
        assert_eq!(mem.as_mut_ptr(), pointer);
        mem.copy_from_slice(&bytes);
    });
    let size = execute(binary.len(), suite.len(), mode);
    OUTPUT.with_borrow(|out| {
        assert_eq!(out.as_ptr(), output());
        assert_eq!(out.len(), size);
        out.clone()
    })
}

#[test]
fn strip_custom_checks_hints_without_running_the_artifact() {
    let check =
        |bytes: &[u8]| candidate::section::inspect(bytes, |_| Ok(())).map_err(|e| e.to_string());
    let base = r#"(module
        (import "env" "f" (func))
        (func unreachable) (start 1)
        (func i32.const 4 if end))"#;
    let plain = wat::parse_str(base).unwrap();
    check(&plain).unwrap();
    let hints =
        |data: &str| format!(r#"(@custom "metadata.code.branch_hint" (before code) "{data}")"#);
    let tagged = |decl: &str| {
        wat::parse_str(base.replacen(
            "(module",
            &format!(
                r#"(module {decl}
        (@custom "tag" (before first) "\ff\00") (@custom "watt.tests.v1" "\ff")"#
            ),
            1,
        ))
        .unwrap()
    };
    let valid = hints(r"\01\02\01\03\81\00\01");
    check(&tagged(&valid)).unwrap();
    for (data, reason) in [
        (r"\01\02\01\01\01\00", "requires if or br_if"),
        (r"\01\02\01\02\01\00", "instruction boundary"),
        (r"\01\02\01\63\01\00", "outside body"),
        (r"\01\02\01\03\01\02", "invalid branch hint value"),
        (r"\01\02\01\03\02\00", "expected one branch hint byte"),
        (r"\01\02\01\03\01", "invalid branch hint at byte"),
        (
            r"\01\02\02\03\01\01\03\01\00",
            "unordered branch hint offset",
        ),
        (r"\02\02\00\02\00", "unordered branch hint function"),
        (r"\01\00\00", "missing or imported function"),
        (r"\00\00", "trailing branch hint bytes"),
    ] {
        let error = check(&tagged(&hints(data))).unwrap_err();
        assert!(error.contains(reason) && error.contains("byte "), "{error}");
    }
    let late = tagged(&valid.replace("before code", "after code"));
    assert!(check(&late).unwrap_err().contains("before code"));
    let empty = wat::parse_str(r#"(module (@custom "metadata.code.branch_hint" "\00"))"#).unwrap();
    assert!(check(&empty).unwrap_err().contains("requires code"));

    let toolchain = include_str!("../../../tests/strip-compiler.wat.txt");
    let args = ["local.wasm", "build", "main.wat", "-o", "out.wasm"];
    let run = |source, role, args: &[&str]| {
        tool(
            source,
            role,
            args,
            &["out.wasm"],
            "",
            &[("main.wat", "(module)")],
        )
    };
    let valid = toolchain.replace(r"\01\00\01\02\01\01", r"\01\00\01\03\01\01");
    assert_eq!(
        run(&valid, 10, &args).unwrap(),
        run(&valid, 0, &args).unwrap()
    );
    assert!(run(toolchain, 0, &args).is_ok());
    assert!(run(toolchain, 10, &args)
        .unwrap_err()
        .contains("offset 2 at byte 58"));
    for field in [1, 3, 4] {
        let mut wrong = args;
        wrong[field] = "test";
        assert!(run(&valid, 10, &wrong).is_err());
    }
    assert!(run(&valid, 10, &args[..4]).is_err());
}

#[test]
fn candidate_build_validates_atomic_products_without_preparing_them_for_execution() {
    // Keep the existing WASI writer and substitute its one output. This
    // bypasses the compiler's own rejection of malformed memory operands.
    let writer = include_str!("../../../tests/strip-compiler.wat.txt");
    let (prefix, rest) = writer.split_once("(data (i32.const 128)").unwrap();
    let (_, body) = rest.split_once("(func (export \"_start\")").unwrap();
    let emit = |target: &str, role, verb| {
        let bytes = wat::parse_str(target).unwrap();
        let payload = bytes
            .iter()
            .map(|b| format!("\\{b:02x}"))
            .collect::<String>();
        let code = format!(
            "{prefix}(data (i32.const 128) \"{payload}\") (func (export \"_start\"){}",
            body.replace("(i32.const 63)", &format!("(i32.const {})", bytes.len()))
        );
        tool(
            &code,
            role,
            &["local.wasm", verb, "main.wat", "-o", "out.wasm"],
            &["out.wasm"],
            "",
            &[("main.wat", "(module)")],
        )
    };
    let target = r#"(module
        (import "env" "wide" (memory i64 1 1 shared)) (memory 1)
        (func $start unreachable) (start $start)
        (func i64.const 0 i32.atomic.load offset=4294967296 drop
              i32.const 0 i32.atomic.load 1 offset=4294967295 drop atomic.fence))"#;
    let bytes = wat::parse_str(target).unwrap();
    for (role, verb) in [(0, "build"), (0, "check"), (0, "bound"), (10, "build")] {
        let frame = emit(target, role, verb).unwrap();
        assert_eq!(&frame[4..4 + bytes.len()], bytes);
        assert!(
            emit(&target.replace("4294967295", "4294967296"), role, verb)
                .unwrap_err()
                .contains("atomic offset out of range for memory32")
        );
    }
    assert!(emit(target, 0, "cover").is_err());
    assert!(interpreted_module(&interpreter(), &bytes).is_err());
    for product in [
        "(module (table 1 funcref))",
        r#"(module (import "device" "t" (table 1 funcref)))"#,
        "(module (table i64 1 funcref))",
        r#"(module (import "device" "t" (table i64 0 4294967296 funcref)))"#,
        "(module (memory i64 1))",
        "(module (memory i64 1) (table i64 1 funcref))",
        include_str!("../../../tests/gc/tree.wat.txt"),
        include_str!("../../../tests/relaxed-simd/swizzle.wat.txt"),
    ] {
        let bytes = wat::parse_str(product).unwrap();
        for (role, verb) in [(0, "build"), (0, "check"), (0, "bound"), (10, "build")] {
            let frame = emit(product, role, verb).unwrap();
            assert_eq!(&frame[4..4 + bytes.len()], bytes);
        }
    }
    for bad in [
        "(module (table i64 1 funcref) (func i32.const 0 table.get 0 drop))",
        "(module (table i64 1 funcref) (memory 1) (func i32.const 0 i32.atomic.load offset=4294967296 drop))",
        "(module (memory i64 1) (table i64 2 1 funcref))",
        "(module (type $T (struct (field i32))) (func i64.const 0 struct.new $T drop))",
        "(module (func (param v128 i32) local.get 0 local.get 1 i8x16.relaxed_swizzle drop))",
        "(module (func (param (ref null (shared any)))))",
        "(module (memory 1 1 shared) (func i32.const 0 i32.atomic.load align=2 drop))",
        "(module (memory 1) (func i32.const 0 i32.atomic.load offset=4294967296 drop))",
    ] {
        assert!(emit(bad, 0, "build").is_err(), "{bad}");
    }
}

#[test]
fn typed_calls_are_a_host_limitation_only_for_valid_input() {
    let typed = include_str!("../../../tests/typed-references/calls.wat.txt");
    let error =
        "Error: WATT Studio's Wasmi 0.46.0 interpreter does not support typed function references";
    assert_eq!(invoke(typed, "", "main"), error);
    assert_eq!(invoke("(module)", typed, ""), error);
    // Keep the interpreter's existing memory widths in both diagnostic
    // validators. A mismatched address is invalid even with typed calls.
    let wide = r#"(module (type $t (func (result i32))) (memory i64 1)
        (func $f (export "f") (type $t) i32.const 42)
        (func (export "main") (result i32)
            i64.const 0 i32.load drop ref.func $f call_ref $t))"#;
    assert_eq!(invoke(wide, "", "main"), error);
    let invalid = wide.replace("i64.const 0", "i32.const 0");
    let result = invoke(&invalid, "", "main");
    assert!(result.starts_with("Error:"), "{result}");
    assert_ne!(result, error);
    for source in include_str!("../../../tests/typed-references/ordinary.txt").lines() {
        assert_eq!(invoke(source, "", "main"), error);
    }
    for source in include_str!("../../../tests/typed-references/invalid.txt")
        .lines()
        .chain(include_str!("../../../tests/references/disabled.txt").lines())
    {
        let result = invoke(source, "", "main");
        assert!(result.starts_with("Error:"), "{result}");
        assert_ne!(result, error, "{source}");
    }
    assert_eq!(
        invoke(
            include_str!("../../../tests/references/dispatch.wat"),
            "",
            "main"
        ),
        "42"
    );
}

#[test]
fn shell_calls_preserve_each_argument_including_empty_exports() {
    let source = r#"(module
        (func (export "scale") (param i32) (result i32) local.get 0)
        (func (export "scale 7") (result i32) i32.const 42)
        (func (export "") (result i32) i32.const 9))"#;
    let shell = |args| invoke_mode(source, "", args, SHELL_ARGS);
    assert_eq!(shell("scale 7"), "42");
    assert_eq!(shell("scale\x007"), "7");
    assert_eq!(shell(""), "9");
    for args in [
        "scale 8",
        "scale  7",
        "scale\0",
        "scale\x007\0",
        "scale\0 7",
    ] {
        assert!(shell(args).starts_with("Error:"), "{args:?}");
    }
    assert_eq!(invoke(source, "", "scale 7"), "7");
}

#[test]
fn scalar_calls_and_traps() {
    let source = r#"(module
        (func (export "echo") (param i32 i64 f32 f64) (result i32 i64 f32 f64)
          local.get 0 local.get 1 local.get 2 local.get 3)
        (func (export "void"))
        (func (export "arg") (param externref))
        (func (export "ref") (result externref) ref.null extern)
        (func (export "spin") (loop br 0)))"#;
    assert_eq!(invoke(source, "", "echo -1 42 0.25 1.5"), "-1 42 0.25 1.5");
    assert_eq!(invoke(source, "", "void"), "OK");
    for call in [
        "missing", "void 1", "echo", "echo a", "arg 1", "ref", "spin",
    ] {
        assert!(invoke(source, "", call).starts_with("Error:"), "{call}");
    }
}

#[test]
fn link_only_the_target_and_report_test_results() {
    let source = r#"(module (func (export "main") (result i32) i32.const 1))"#;
    let suite = r#"(module
        (import "target" "main" (func $main (result i32)))
        (func (export "test_good") (result i32) call $main)
        (func (export "test_bad") (result i32) i32.const 0))"#;
    let log = invoke(source, suite, "");
    assert!(log.contains("PASS test_good") && log.contains("FAIL test_bad"));
    assert!(invoke(source, "(module)", "").contains("No tests found"));
    assert!(invoke(source, &suite.replace("target", "host"), "").starts_with("Error:"));
}

#[test]
fn target_state_cannot_be_imported_alongside_a_valid_function() {
    let target = r#"(module (memory (export "buffer\0aPASS forged") 1)
        (func (export "read") (result i32) i32.const 1))"#;
    let suite = r#"(module (import "target" "read" (func $read (result i32)))
        (import "target" "buffer\0aPASS forged" (memory 1))
        (func (export "test_read") (result i32) call $read))"#;
    assert_eq!(
        invoke(target, suite, ""),
        r"Error: incompatible binding target.buffer\nPASS forged"
    );
    let private = suite.replace(
        r#"(import "target" "buffer\0aPASS forged" (memory 1))"#,
        "(memory 1)",
    );
    assert_eq!(invoke(target, &private, ""), "PASS test_read");
}

#[test]
fn test_result_lines_escape_controls_in_export_names() {
    let suite = r#"(module
        (func (export "test_two\0aFAIL label") (result i32) i32.const 1)
        (func (export "test_a\00b\0dnext\09here\e2\80\a8end") (result i32) i32.const 0)
        (func (export "test_§\e2\80\a9") (result i32) i32.const 1))"#;
    let log = invoke("(module)", suite, "");
    assert_eq!(
        log.lines().collect::<Vec<_>>(),
        [
            r"PASS test_two\nFAIL label",
            r"FAIL test_a\0b\rnext\there\u{2028}end",
            r"PASS test_§\u{2029}",
        ]
    );
}

#[test]
fn reset_target_and_suite_for_every_case() {
    let source = r#"(module (global $n (mut i32) (i32.const 0))
        (func (export "next") (result i32)
          global.get $n i32.const 1 i32.add global.set $n global.get $n))"#;
    let suite = r#"(module (import "target" "next" (func $next (result i32)))
        (global $count (mut i32) (i32.const 0))
        (func $once (export "test_a") (export "test_b") (result i32)
          call $next global.get $count i32.sub i32.const 1 global.set $count))"#;
    set_test_cases(1);
    assert!(invoke(source, suite, "").contains("2 test cases, limit 1"));
    set_test_cases(1024);
    let results = invoke(source, suite, "");
    assert_eq!(results.matches("PASS ").count(), 2);
    assert!(invoke(source, &suite.replace("test_b", "bad"), "").starts_with("Error:"));
}

fn tool(
    code: &str,
    role: u32,
    args: &[&str],
    outputs: &[&str],
    stdin: &str,
    files: &[(&str, &str)],
) -> std::result::Result<Vec<u8>, String> {
    let binary = wat::parse_str(code).unwrap();
    let mut frame = vec![];
    let mut push = |data: &[u8]| {
        frame.extend_from_slice(&(data.len() as u32).to_le_bytes());
        frame.extend_from_slice(data);
    };
    push(&binary);
    if role == 4 {
        let ptr = candidate::prepare_catalog(stdin.len());
        candidate::CATALOG.with_borrow_mut(|catalog| {
            assert_eq!(ptr, catalog.as_mut_ptr());
            catalog.copy_from_slice(stdin.as_bytes());
        });
        push(b"");
    } else {
        push(stdin.as_bytes());
    }
    for name in args.iter().chain(outputs) {
        push(name.as_bytes());
    }
    let names = usize::from(!matches!(role, 4 | 5 | 9 | 10));
    if names != 0 {
        push(b"main.watt");
    }
    for (name, src) in files {
        push(name.as_bytes());
        push(src.as_bytes());
    }
    INPUT.with_borrow_mut(|mem| *mem = frame);
    let len = candidate::candidate(args.len(), outputs.len(), names, role);
    if len < 0 {
        return Err(OUTPUT.with_borrow(Clone::clone));
    }
    Ok(INPUT.with_borrow(|mem| {
        assert_eq!(candidate::artifact(), mem.as_ptr());
        assert_eq!(len as usize, mem.len());
        mem.clone()
    }))
}

#[test]
fn read_only_source_report_retains_both_streams_and_exit_status() {
    let source = include_str!("../../../bootstrap/source.watt");
    let args = [
        "source",
        "checked-query",
        "entry.watt",
        "compiler rejected entry",
        "doc",
        "--external",
        "stub.watt",
        "--format",
        "markdown",
    ];
    let files = [
        (
            "entry.watt",
            "(module $m (func $f (result i32) (i64.const 1)))",
        ),
        (
            "stub.watt",
            "(module $m\n;; Describe f.\n(func $f (result i32)))",
        ),
    ];
    let output = tool(source, 9, &args, &[], "", &files).unwrap();
    let stdout_len = u32::from_le_bytes(output[..4].try_into().unwrap()) as usize;
    let stdout = std::str::from_utf8(&output[4..4 + stdout_len]).unwrap();
    let remaining = &output[4 + stdout_len..];
    let stderr_len = u32::from_le_bytes(remaining[..4].try_into().unwrap()) as usize;
    let stderr = std::str::from_utf8(&remaining[4..4 + stderr_len]).unwrap();
    assert!(stdout.contains("Describe f."));
    assert!(stderr.contains("entry.watt:1:1 INVALID_SOURCE compiler rejected entry"));
    assert_eq!(&remaining[4 + stderr_len..], &[1]);
    assert!(tool(source, 9, &args, &["output"], "", &files).is_err());
    assert!(tool(source, 9, &args, &[], "stdin", &files).is_err());
}

#[test]
fn private_compiler_must_return_both_modules_and_only_named_outputs() {
    let compiler = include_str!("../../../bootstrap/compiler.watt");
    let args = [
        "c",
        "test",
        "--emit-wasm",
        "main.watt",
        "-o",
        "suite.wasm",
        "--module",
        "out.wasm",
        "--report",
        "tests.json",
    ];
    let outputs = ["suite.wasm", "out.wasm", "tests.json"];
    let files = [(
        "main.watt",
        include_str!("../../../examples/square/square.watt"),
    )];
    let legacy = compiler.replace("(export \"watt_test_cases\")", "");
    assert!(tool(&legacy, 0, &args, &outputs, "", &files).is_ok());
    let immutable = r#"(module (global (export "watt_test_cases") i32 (i32.const 1)) (func (export "_start")))"#;
    assert!(tool(immutable, 0, &args, &outputs, "", &files)
        .unwrap_err()
        .contains("invalid request"));
    let pair = files[0].1.replace(
        "(test (args 5)",
        "(test (args 4) (expect 16)) (test (args 5)",
    );
    set_test_cases(1);
    let rejected = tool(compiler, 0, &args, &outputs, "", &[("main.watt", &pair)]);
    set_test_cases(1024);
    assert!(rejected.unwrap_err().contains("limit"));
    // A generous policy must leave the small merged suite within the
    // private compiler's memory grant. Neither file needs extra pages.
    let combined = [args.as_slice(), &["--suite", "extra.watt"]].concat();
    let extra = r#"(interface $I (func $square (param i32) (result i32)))
        (test-suite $T (target $I) (test $square (args 4) (expect 16)))"#;
    let inputs = [files[0], ("extra.watt", extra)];
    let baseline = tool(compiler, 0, &combined, &outputs, "", &inputs).unwrap();
    set_test_cases(u32::MAX as usize);
    let expanded = tool(compiler, 0, &combined, &outputs, "", &inputs);
    set_test_cases(1024);
    assert_eq!(expanded.unwrap(), baseline);
    let result = tool(compiler, 0, &args, &outputs, "", &files).unwrap();
    assert_eq!(
        result.windows(4).filter(|bytes| *bytes == b"\0asm").count(),
        2
    );
    assert!(result.windows(11).any(|s| s == b"test_square"));
    // Swapping the second binary for report text must fail validation.
    let invalid = compiler.replace(
        "(call $publish (global.get $production) (i32.const 8388608)",
        "(call $publish (global.get $production) (i32.const 4096)",
    );
    assert!(tool(&invalid, 0, &args, &outputs, "", &files).is_err());
    assert!(tool(compiler, 0, &args, &outputs[..2], "", &files).is_err());
    assert!(tool(compiler, 2, &args, &outputs, "", &files).is_err());
}

#[test]
fn private_tools_use_only_the_supplied_snapshot() {
    let compiler = include_str!("../../../bootstrap/compiler.watt");
    let source = include_str!("../../../bootstrap/source.watt");
    let shell = include_str!("../../../bootstrap/shell.watt");
    let tools = include_str!("../../../bootstrap/tools.watt");
    let files = [("main.watt", "(module)")];
    let compile = |files: &[(&str, &str)], out: &str| {
        tool(
            compiler,
            0,
            &["c", "build", "main.watt", "-o", out],
            &["out.wasm"],
            "",
            files,
        )
    };
    let result = compile(&files, "out.wasm").unwrap();
    assert_eq!(&result[4..8], b"\0asm");
    assert!(compile(&files, "elsewhere.wasm").is_err());
    assert!(compile(&[], "out.wasm").is_err());
    assert!(tool(shell, 3, &["watt"], &[], "test main.watt\n", &[])
        .unwrap()
        .windows(13)
        .any(|s| s == b"compiler.wasm"));
    assert!(tool(shell, 0, &["watt"], &[], "help\n", &[]).is_err());
    assert!(
        tool(source, 2, &["source", "fmt", "main.watt"], &[], "", &files)
            .unwrap()
            .windows(8)
            .any(|s| s == b"(module)")
    );
    let args = ["source", "lint", "main.watt", "--style", "--json"];
    let legacy = source.replace("(export \"watt_lint_diagnostics\")", "");
    assert!(tool(&legacy, 2, &args, &[], "", &files).is_ok());
    set_lint_limit(1);
    let response = tool(
        source,
        2,
        &args,
        &[],
        "",
        &[("main.watt", "(module (func) (func))")],
    );
    set_lint_limit(100);
    assert!(String::from_utf8_lossy(&response.unwrap()).contains(r#""omitted":1"#));
    let invalid = r#"(module (global (export "watt_lint_diagnostics") i32 (i32.const 0)) (func (export "_start")))"#;
    assert!(tool(invalid, 2, &args, &[], "", &files).is_err());
    assert!(tool(tools, 1, &["tools", "ls"], &[], "", &files)
        .unwrap()
        .windows(9)
        .any(|s| s == b"main.watt"));
    assert_eq!(
        &tool(
            tools,
            1,
            &["tools", "cp", "main.watt", "copy.watt"],
            &["copy.watt"],
            "",
            &files
        )
        .unwrap()[4..12],
        b"(module)"
    );
}

#[test]
fn malformed_tool_requests_are_bounded() {
    let exit = r#"(module (import "wasi_snapshot_preview1" "proc_exit" (func $exit (param i32))) (func (export "_start") i32.const 0 call $exit))"#;
    tool(exit, 1, &[], &[], "", &[]).unwrap();
    assert!(tool(exit, 1, &[], &["missing"], "", &[]).is_err());
    for frame in [vec![], vec![3, 0, 0, 0]] {
        INPUT.with_borrow_mut(|mem| *mem = frame);
        assert!(candidate::candidate(0, 0, 0, 0) < 0);
    }
    let code = r#"(module
        (import "wasi_snapshot_preview1" "fd_read" (func $read (param i32 i32 i32 i32)(result i32)))
        (import "wasi_snapshot_preview1" "fd_write" (func $write (param i32 i32 i32 i32)(result i32)))
        (import "wasi_snapshot_preview1" "path_open" (func $open (param i32 i32 i32 i32 i32 i64 i64 i32 i32)(result i32)))
        (memory (export "memory") 1)
        (func (export "_start") BODY))"#;
    let probe = |body: &str| tool(&code.replace("BODY", body), 1, &[], &[], "", &[]);
    let read = "i32.const 77 i32.const 0 i32.const 1 i32.const 8 call $read drop";
    let write = "i32.const 77 i32.const 0 i32.const 1 i32.const 8 call $write drop";
    let open = "i32.const 3 i32.const 0 i32.const 0 i32.const 0 i32.const 0 i64.const 64 i64.const 0 i32.const 0 i32.const 8 call $open drop";
    probe(&format!("{read} {write} {open}")).unwrap();
    assert!(probe(&format!("loop {read} br 0 end"))
        .unwrap_err()
        .contains("budget"));
    assert!(probe(&read.replace("const 0", "const -1"))
        .unwrap_err()
        .contains("pointer"));
    assert!(probe(&read.replace("const 1", "const 2")).is_err());
    assert!(tool(
        &code
            .replace("BODY", read)
            .replace("(memory (export \"memory\") 1)", ""),
        1,
        &[],
        &[],
        "",
        &[]
    )
    .is_err());
    let bad_launch = r#"(module
        (import "watt_host_v1" "launch" (func $launch (param i32 i32 i32) (result i32)))
        (memory (export "memory") 1)
        (func (export "_start") i32.const 0 i32.const -1 i32.store
        i32.const 1 i32.const 1 i32.const 0 call $launch drop))"#;
    for mode in [7, 9, 10, 11, 13, 16, 20, 28, 29] {
        let launch = bad_launch.replace("i32.const -1", "i32.const 16").replace(
            "i32.const 1 i32.const 1 i32.const 0 call",
            &format!("i32.const {mode} i32.const 1 i32.const 0 call"),
        );
        let result = tool(&launch, 3, &[], &[], "", &[]);
        assert_eq!(
            result.is_ok(),
            matches!(mode, 9 | 10 | 11 | 20 | 28),
            "mode {mode}"
        );
    }
    assert!(tool(bad_launch, 3, &[], &[], "", &[])
        .unwrap_err()
        .contains("Invalid launch"));
}

#[test]
fn catalog_guest_creates_each_authorized_path_once() {
    let source = include_str!("../../../bootstrap/library.watt");
    let catalog = r#"[{"id":"a","owner":"A","projects":[{"id":"p","files":[["f","one"],["g","two"],["h","three"]]}]}]"#;
    let outputs = ["a/p/f", "a/p/g", "a/p/h"];
    let args = ["library", "install", "a/p"];
    let data = tool(source, 4, &args, &outputs, catalog, &[]).unwrap();
    assert!(data.starts_with(b"\x03\0\0\0one\x03\0\0\0two\x05\0\0\0three"));
    let duplicate = catalog.replace("h\"", "f\"");
    assert!(tool(source, 4, &args, &outputs, &duplicate, &[]).is_err());
    assert!(tool(source, 4, &args, &outputs[..2], catalog, &[]).is_err());
    assert!(tool(source, 4, &args, &outputs, catalog, &[("private", "x")]).is_err());
    assert!(tool(source, 2, &args, &outputs, catalog, &[]).is_err());
    assert!(tool(source, 4, &args, &["x"; 129], catalog, &[]).is_err());
}

#[test]
fn catalog_input_does_not_increase_the_output_limit() {
    let guest = r#"(module
        (import "wasi_snapshot_preview1" "fd_read" (func $read (param i32 i32 i32 i32) (result i32)))
        (import "wasi_snapshot_preview1" "fd_write" (func $write (param i32 i32 i32 i32) (result i32)))
        (memory (export "memory") 66)
        (func (export "_start")
            (i32.store (i32.const 0) (i32.const 65536))
            (i32.store (i32.const 4) (i32.const 4194305))
            (drop (call $read (i32.const 0) (i32.const 0) (i32.const 1) (i32.const 8)))
            (if (i32.ne (i32.load (i32.const 8)) (i32.const 4194304)) (then unreachable))
            (i32.store (i32.const 4) (i32.const 1048577))
            (drop (call $write (i32.const 1) (i32.const 0) (i32.const 1) (i32.const 8)))))"#;
    let catalog = "x".repeat(4 << 20);
    let run = |source: &str| {
        tool(
            source,
            4,
            &["library.wasm", "show", "a/p/f"],
            &[],
            &catalog,
            &[],
        )
    };
    let data = run(&guest.replace("1048577", "1")).unwrap();
    assert_eq!(&data[4..5], b"x");
    assert!(run(guest).unwrap_err().contains("Tool I/O limit"));
}

#[test]
fn large_catalog_exports_must_match_the_public_bytes_and_newline() {
    let source = include_str!("../../../bootstrap/library.watt");
    let args = ["library.wasm", "export"];
    let catalog = format!(
        r#"[{{"id":"a","owner":"{}","projects":[]}}]"#,
        "π".repeat(1 << 19)
    );
    let run = |guest: &str| tool(guest, 4, &args, &[], &catalog, &[]);
    let receipt = ((catalog.len() + 1) as u32).to_le_bytes();
    assert_eq!(run(source).unwrap(), receipt);
    let newline = "(call $print (i32.const 1) (i32.const 4240))";
    let body = "(call $send (i32.const 1) (i32.const 65536) (i32.sub (global.get $end) (i32.const 65536)))";
    // Split inside a multi-byte character, then append the LF in the last write.
    let split = catalog.find('π').unwrap() + 1;
    let chunked = source
        .replace(
            body,
            &format!(
                "
        (i32.store8 (global.get $end) (i32.const 10))
        (call $send (i32.const 1) (i32.const 65536) (i32.const {split}))
        (call $send (i32.const 1) (i32.const {}) (i32.const {}))",
                65536 + split,
                catalog.len() + 1 - split
            ),
        )
        .replace(newline, "");
    assert_eq!(run(&chunked).unwrap(), receipt);
    for changed in [
        source.replace(newline, ""),
        source.replace(newline, &newline.repeat(2)),
        source.replace(newline, "(call $print (i32.const 1) (i32.const 4256))"),
        source.replace(
            newline,
            &format!("{newline} (call $print (i32.const 2) (i32.const 4240))"),
        ),
        source.replace(
            body,
            "(call $send (i32.const 1) (i32.const 65536) (i32.const 4))",
        ),
        source.replace(
            "(call $read_catalog)",
            "(call $send (i32.const 1) (i32.const 65536) (i32.const 1))",
        ),
        source.replace(
            "(call $read_catalog)",
            "(call $read_catalog) (i32.store8 (i32.const 65536) (i32.const 0))",
        ),
    ] {
        assert!(run(&changed).unwrap_err().contains("Tool I/O limit"));
    }
    for stop in ["unreachable", "(call $exit (i32.const 7))"] {
        assert!(run(&source.replace(newline, &format!("{newline} {stop}"))).is_err());
    }
    // The full input is charged once. Even zero-length reads at EOF cost
    // 1 KiB per call, so 4096 of them after 4 MiB must exceed the budget.
    let full = "x".repeat(4 << 20);
    let idle = source.replace(
        newline,
        &format!(
            "{newline}
        (global.set $end (i32.const 4096))
        (loop $again
          (drop (call $read (i32.const 0) (i32.const 64) (i32.const 1) (i32.const 72)))
          (global.set $end (i32.sub (global.get $end) (i32.const 1)))
          (br_if $again (global.get $end)))"
        ),
    );
    assert!(tool(&idle, 4, &args, &[], &full, &[])
        .unwrap_err()
        .contains("budget exhausted"));
    let shifted = source.replace("(call $arguments)", "");
    let shifted = shifted.replace(
        "(if (i32.eq (global.get $op) (i32.const 4192))",
        "(if (i32.const 1)",
    );
    for other in [&["tool", "export"], &["library.wasm", "orgs"]] {
        assert!(tool(&shifted, 4, other, &[], &catalog, &[]).is_err());
    }
    assert!(tool(source, 4, &args, &["f"], &catalog, &[]).is_err());
    assert!(tool(source, 5, &args, &[], &catalog, &[]).is_err());
}

#[test]
fn compare_real_results_and_union_only_new_probes() {
    let source = wat::parse_str(
        r#"(module
        (global (export "__watt_coverage_1") (export "__wattx_user") i32 (i32.const 1))
        (func (export "f") (result i32) i32.const 1))"#,
    )
    .unwrap();
    let tests = wat::parse_str(
        r#"(module (import "target" "f" (func $f (result i32)))
        (func (export "test_f") (result i32) call $f))"#,
    )
    .unwrap();
    let probe = r#"(module (global (export "__watt_coverage_1") (export "__wattx_user") i32 (i32.const 1))
        (global (export "__wattxx_coverage_9") i32 (i32.const 0))
        (global (export "__wattxx_coverage_7") i32 (i32.const 1))
        (func (export "f") (result i32) i32.const 1))"#;
    let check = |copy: &str| {
        let copy = wat::parse_str(copy).unwrap();
        INPUT.with_borrow_mut(|mem| *mem = [&source[..], &tests[..], &copy[..]].concat());
        execute(source.len(), tests.len(), COVERAGE);
        OUTPUT.with_borrow(Clone::clone)
    };
    assert_eq!(
        check(probe),
        "PASS coverage 1/2 lines, missing [9]\nPASS test_f"
    );
    for invalid in [
        "(module)".to_owned(),
        probe.replace("coverage_7", "coverage_07"),
        probe.replace("i32.const 0", "i32.const 2"),
        probe.replace("result i32) i32.const 1", "result i32) i32.const 0"),
        probe.replace("result i32) i32.const 1", "result i32) i32.const 2"),
    ] {
        assert!(check(&invalid).starts_with("Error:"));
    }
}

#[test]
fn enforce_both_thresholds_before_running_any_case() {
    fn policy(mut module: Vec<u8>, value: &str) -> Vec<u8> {
        let json = format!(r#"{{"effects":{{}},"traps":{{}},"samples":{{}},"minimum":{value}}}"#);
        module.extend([0, (json.len() + 14) as u8, 13]);
        module.extend(b"watt.tests.v1");
        module.extend(json.as_bytes());
        module
    }
    let source = wat::parse_str("(module)").unwrap();
    let tests =
        wat::parse_str(r#"(module (func (export "test_f") (result i32) i32.const 1))"#).unwrap();
    let copy = wat::parse_str(
        r#"(module
        (global (export "__watt_coverage_1") i32 (i32.const 0))
        (global (export "__watt_coverage_2") i32 (i32.const 1)))"#,
    )
    .unwrap();
    let check = |target: &[u8], suite: &[u8], measured| {
        INPUT.with_borrow_mut(|mem| *mem = [target, suite, &copy].concat());
        // This fixture represents the private target output, including
        // the compiler's minimum. Saved copies are checked separately.
        if execute(
            target.len(),
            suite.len(),
            COMPILER_TARGET | u32::from(measured),
        ) == usize::MAX
        {
            return "request".to_owned();
        }
        OUTPUT.with_borrow(Clone::clone)
    };
    assert_eq!(
        check(&source, &policy(tests.clone(), "0"), false),
        "request"
    );
    assert_eq!(
        check(&policy(source.clone(), "51"), &tests, false),
        "request"
    );
    for (a, b, verdict) in [
        ("50", "null", "PASS"),
        ("0", "51", "FAIL"),
        ("100", "50", "FAIL"),
    ] {
        assert!(
            check(&policy(source.clone(), a), &policy(tests.clone(), b), true).starts_with(verdict)
        );
    }
    for bad in ["101", "00", "false", "-1"] {
        assert!(check(&source, &policy(tests.clone(), bad), true).starts_with("Error:"));
    }
    let double = policy(policy(tests, "50"), "0");
    assert!(check(&source, &double, false).contains("Duplicate"));
}

#[test]
fn policy_sections_require_a_known_role_before_decoding() {
    fn with_section(source: &str, data: &[u8]) -> Vec<u8> {
        let mut bytes = wat::parse_str(source).unwrap();
        assert!(data.len() + 14 < 128);
        bytes.extend([0, (data.len() + 14) as u8, 13]);
        bytes.extend(b"watt.tests.v1");
        bytes.extend(data);
        bytes
    }
    let program = r#"(module (func (export "main") (result i32) i32.const 42))"#;
    let tests = r#"(module (func (export "test_f") (result i32) i32.const 1))"#;
    let suite = wat::parse_str(tests).unwrap();
    let valid = br#"{"effects":{},"traps":{},"samples":{},"minimum":66}"#;
    for data in [valid.as_slice(), b"\0\xff", b"[]"] {
        let bytes = with_section(program, data);
        INPUT.with_borrow_mut(|mem| *mem = [&bytes[..], b"main"].concat());
        execute(bytes.len(), 0, 0);
        assert_eq!(OUTPUT.with_borrow(Clone::clone), "42");
        INPUT.with_borrow_mut(|mem| *mem = [&bytes[..], &suite].concat());
        assert_ne!(execute(bytes.len(), suite.len(), SOURCE_PAIR), usize::MAX);
        assert_eq!(OUTPUT.with_borrow(Clone::clone), "PASS test_f");
        for mode in [0, COVERAGE, COMPILER_TARGET | SOURCE_PAIR] {
            INPUT.with_borrow_mut(|mem| *mem = [&bytes[..], &suite].concat());
            assert_ne!(execute(bytes.len(), suite.len(), mode), usize::MAX);
            assert!(OUTPUT
                .with_borrow(|out| out.starts_with("Error: Ambiguous watt.tests.v1 in target")));
        }
    }
    let engine = interpreter();
    for source in [
        "(module)",
        program,
        r#"(module (func (export "test_f") (param i32) (result i32) local.get 0))"#,
        r#"(module (func (export "test_f") (result i64) i64.const 1))"#,
        r#"(module (memory (export "test_mem") 1))"#,
        r#"(module (import "other" "f" (func)) (func (export "test_f") (result i32) i32.const 1))"#,
    ] {
        let module = Module::new(&engine, with_section(source, b"\xff")).unwrap();
        let err = policy(&module, PolicyRole::Suite)
            .err()
            .unwrap()
            .to_string();
        assert!(err.contains("expected a test suite interface"), "{err}");
    }
    for data in [
        &b"[{},{},{},0]"[..],
        br#"{"effects":{},"traps":{},"samples":{},"minimum":null}"#,
        br#"{"effects":{},"traps":{"test_f":"unreachable"},"samples":{},"minimum":0}"#,
    ] {
        let module = Module::new(&engine, with_section(tests, data)).unwrap();
        assert!(policy(&module, PolicyRole::CompilerTarget).is_err());
    }
}

#[test]
fn trap_expectations_belong_to_the_suite_and_match_only_the_declared_kind() {
    let check = |body: &str, traps: &str, target_policy: bool| {
        let suite = wat::parse_str(format!(
            r#"(module (memory 1)
            (func (export "test_f") (result i32) {body}))"#
        ))
        .unwrap();
        let mut source = wat::parse_str("(module)").unwrap();
        let mut suite = suite;
        let json = format!(r#"{{"effects":{{}},"traps":{traps},"samples":{{}},"minimum":null}}"#);
        let module = if target_policy {
            &mut source
        } else {
            &mut suite
        };
        assert!(json.len() + 14 < 128);
        module.extend([0, (json.len() + 14) as u8, 13]);
        module.extend(b"watt.tests.v1");
        module.extend(json.as_bytes());
        INPUT.with_borrow_mut(|mem| *mem = [&source[..], &suite[..]].concat());
        execute(source.len(), suite.len(), 0);
        OUTPUT.with_borrow(Clone::clone)
    };
    for (body, kind) in [
        ("unreachable", "unreachable"),
        (
            "i32.const 5 i32.const 0 i32.div_s",
            "integer-divide-by-zero",
        ),
        (
            "i32.const -2147483648 i32.const -1 i32.div_s",
            "integer-overflow",
        ),
        ("f64.const nan i32.trunc_f64_s", "invalid-conversion"),
        ("i32.const -1 i32.load", "out-of-bounds"),
    ] {
        let map = format!(r#"{{"test_f":"{kind}"}}"#);
        assert_eq!(check(body, &map, false), "PASS test_f");
        assert_eq!(check("i32.const 1", &map, false), "FAIL test_f");
        assert!(check(body, &map, true).starts_with("Error:"));
    }
    for map in [
        r#"{"test_f":"out-of-bounds"}"#,
        r#"{"test_f":"fuel"}"#,
        r#"{"test_x":"unreachable"}"#,
        r#"{"test_f":"unreachable","test_f":"unreachable"}"#,
        "[]",
    ] {
        assert!(
            check("unreachable", map, false).starts_with("Error:"),
            "{map}"
        );
    }
}

#[test]
fn isolated_numeric_expressions() {
    let line = |body: &str, check| {
        INPUT.with_borrow_mut(|input| {
            *input = wat::parse_str(format!(r#"(module (func (export "main") {body}))"#)).unwrap()
        });
        let size = evaluate(check);
        OUTPUT.with_borrow(|out| {
            assert_eq!(size, out.len());
            serde_json::from_str::<serde_json::Value>(out).unwrap()
        })
    };
    for (body, expected) in [
        ("(result i32) i32.const 5", "5"),
        (
            "(result i64) i64.const 9223372036854775807",
            "9223372036854775807",
        ),
        ("(result f32) f32.const 0.25", "0.25"),
        ("(result f64) f64.const nan", r#""nan""#),
        ("(result f64) f64.const -inf", r#""-inf""#),
    ] {
        assert_eq!(line(body, false)["value"].to_string(), expected);
    }
    for (body, check, kind) in [
        ("(result i64) unreachable", true, "type"),
        ("(result i64) unreachable", false, "trap"),
        ("(result i32) (loop br 0) unreachable", false, "budget"),
        ("", true, "diagnostic"),
    ] {
        assert_eq!(line(body, check)["kind"], kind);
    }
}

#[test]
fn isolated_wasi_commands_keep_streams_separate() {
    let code = include_str!("../../../tests/wasi-command.wat");
    let args = ["probe.wasm", "two arg", "--help"];
    let result = tool(code, 5, &args, &[], "stream", &[]).unwrap();
    assert_eq!(result, b"\x0d\0\0\0two argstream\x06\0\0\0--help\x07");
    assert!(tool(code, 5, &args, &["bad"], "", &[]).is_err());
    assert!(tool(code, 5, &args, &[], "", &[("a", "secret")]).is_err());
    assert!(tool(code, 5, &[], &[], "", &[]).is_err());
    assert!(tool(
        &code.replace("(call $exit (i32.const 7))", "(call $exit (i32.const 256))"),
        5,
        &args,
        &[],
        "",
        &[]
    )
    .is_err());
    let name = r#"(module
      (import "wasi_snapshot_preview1" "fd_prestat_dir_name" (func $dir (param i32 i32 i32)(result i32)))
      (memory (export "memory") 1)
      (func (export "_start")
        (if (i32.ne (call $dir (i32.const 3) (i32.const 0) (i32.const 5)) (i32.const 8)) (then unreachable))))"#;
    assert_eq!(tool(name, 5, &[], &[], "", &[]).unwrap(), vec![0; 9]);
}

#[test]
fn mounted_command_releases_changes_only_on_success() {
    let code = include_str!("../../../tests/wasi-disk.wat");
    let run = |src: &str| tool(src, 6, &["copy.wasm"], &[], "", &[("input.watt", "data")]);
    let changed = run(code).unwrap();
    assert_eq!(
        changed,
        b"\x04\0\0\0data\0\0\0\0\0\x0b\0\0\0result.watt\x04\0\0\0data"
    );
    let failed =
        run(&code.replace("(call $exit (i32.const 0))", "(call $exit (i32.const 7))")).unwrap();
    assert_eq!(failed, b"\x04\0\0\0data\0\0\0\0\x07");
    assert!(run(&code.replace("(call $exit (i32.const 0))", "unreachable")).is_err());
    let prefix = code.split("  (func (export \"_start\")").next().unwrap();
    let probe = |body: &str| {
        let module = format!("{prefix} (func (export \"_start\") {body}))");
        tool(
            &module,
            6,
            &[],
            &[],
            "",
            &[("input.watt", "data"), ("result.watt/sub", "a")],
        )
    };
    for (call, errno) in [
        (
            "(call $file (i32.const 64) (i32.const 10) (i32.const 9) (i64.const 2))",
            76,
        ),
        (
            "(call $file (i32.const 80) (i32.const 11) (i32.const 9) (i64.const 64))",
            54,
        ),
        (
            "(call $read (i32.const 6) (i32.const 8) (i32.const 1) (i32.const 24))",
            8,
        ),
        ("(call $close (i32.const 9))", 8),
    ] {
        probe(&format!(
            "(if (i32.ne {call} (i32.const {errno})) (then unreachable))"
        ))
        .unwrap();
    }
    probe(r#"(drop (call $file (i32.const 64) (i32.const 10) (i32.const 0) (i64.const 2)))
      (if (i32.ne (call $write (i32.const 4) (i32.const 8) (i32.const 1) (i32.const 24)) (i32.const 76)) (then unreachable))
      (loop $more (br_if $more (i32.eqz (call $file (i32.const 64) (i32.const 10) (i32.const 0) (i64.const 2)))))
      (if (i32.ne (call $file (i32.const 64) (i32.const 10) (i32.const 0) (i64.const 2)) (i32.const 33)) (then unreachable))"#).unwrap();
    // A regular file cannot also be a parent directory.
    probe(r#"(i32.store16 (i32.const 74) (i32.const 30767))
      (if (i32.ne (call $file (i32.const 64) (i32.const 12) (i32.const 9) (i64.const 64)) (i32.const 54)) (then unreachable))"#).unwrap();
    let dir = code.replace("input.watt", "main.watt");
    assert!(run(&dir.replace(
        "(call $load (i32.const 64) (i32.const 10))",
        "(call $load (i32.const 64) (i32.const 9))"
    ))
    .is_err());
    assert!(run(&code.replace("input.watt", r"\ffnput.watt")).is_err());
    assert!(probe(
        "(drop (call $file (i32.const 64) (i32.const 513) (i32.const 0) (i64.const 2)))"
    )
    .is_err());
}

#[test]
fn editor_only_proposes_changes_for_the_current_snapshot() {
    let driver = wat::parse_str(include_str!("../../../bootstrap/editor.watt")).unwrap();
    let source = include_str!("../../../examples/source/edit.watt");
    let query = wat::parse_str(include_str!("../../../bootstrap/source.watt")).unwrap();
    let text = include_bytes!("../../../examples/source/main.wat");
    let run = |program: &str| {
        let code = wat::parse_str(program).unwrap();
        let mut frame = Vec::new();
        for field in [
            code.as_slice(),
            driver.as_slice(),
            query.as_slice(),
            b"main.wat",
            text,
        ] {
            frame.extend((field.len() as u32).to_le_bytes());
            frame.extend(field);
        }
        INPUT.with_borrow_mut(|mem| *mem = frame);
        candidate::candidate(3, 0, 0, 7)
    };
    for bad in [
        source.replace("watt_source_v1", "denied"),
        source.replace("(i32.const 64)", "(i32.const 65536)"),
        source.replace("(call $release (local.get $field))", "(loop br 0)"),
        source.replace(
            "(call $release (local.get $field))",
            "(call $release (i32.const 0))",
        ),
    ] {
        assert!(run(&bad) < 0);
    }
    let key = r#"(select (export "main") (descendant (op i32.add)) (operand 1) (where (op i32.const) (value 2)))"#;
    let editor = source
        // A second lookup must issue a fresh handle after release.
        .replace("(local.set $field (call $find (i32.const 0) (i32.const 17)))",
            "(call $release (call $find (i32.const 0) (i32.const 17))) (local.set $field (call $find (i32.const 0) (i32.const 17)))")
        .replace("main/code/const/1", &key.replace('"', "\\\""))
        .replace("const 17", &format!("const {}", key.len()))
        .replace("const 32", "const 128");
    assert!(run(source) > 8);
    assert!(run(&editor.replace("i32.add", "i32.sub")) < 0);
    let n = run(&editor);
    assert!(n > 8, "{:?}", OUTPUT.with_borrow(Clone::clone));
    let frame = INPUT.with_borrow(Clone::clone);
    let parsed: serde_json::Value = serde_json::from_slice(&frame[4..frame.len() - 4]).unwrap();
    assert_eq!(
        parsed,
        serde_json::json!({"revision":"bd17f143f3e5a8a547e6f7b86006af873d599cf67b9aa9fa85be3990b86faf86","edits":[{"id":"main/code/const/1","old":"2","value":"3"}]})
    );
}

fn frame(v: &serde_json::Value) -> String {
    let s = v.to_string();
    format!("Content-Length: {}\r\n\r\n{s}", s.len())
}

fn replay_editor(driver: &[u8], source: &[u8], compiler: &[u8], input: &str) -> i32 {
    let mut data = vec![];
    for bytes in [
        driver,
        source,
        compiler,
        input.as_bytes(),
        b"src/main.watt",
        b"invalid",
        b"lib/math.watt",
        include_bytes!("../../../examples/link/lib/math.watt"),
    ] {
        data.extend((bytes.len() as u32).to_le_bytes());
        data.extend(bytes);
    }
    INPUT.with_borrow_mut(|mem| *mem = data);
    candidate::candidate(2, 0, 0, 8)
}

#[test]
fn record_queries_use_the_open_document_and_reject_incomplete_tool_output() {
    use serde_json::json;
    let driver = wat::parse_str(include_str!("../../../bootstrap/editor.watt")).unwrap();
    let tool = include_str!("../../../bootstrap/source.watt");
    let compiler = wat::parse_str(include_str!("../../../bootstrap/compiler.watt")).unwrap();
    let uri = "file:///home/src/main.watt";
    let input = |text, selectors: &[&str]| {
        let mut wire = frame(&json!({"id":0,"method":"initialize"}));
        wire += &frame(&json!({"method":"textDocument/didOpen","params":{
            "textDocument":{"uri":uri,"version":1,"text":text}}}));
        for (i, selector) in selectors.iter().enumerate() {
            wire += &frame(&json!({"id":i+1,"method":"watt/query","params":{
                "textDocument":{"uri":uri},"select":selector}}));
        }
        wire
    };
    let run = |program: &str, wire: String| {
        let source = wat::parse_str(program).unwrap();
        assert!(replay_editor(&driver, &source, &compiler, &wire) > 8);
        INPUT.with_borrow(|b| String::from_utf8(b[4..b.len() - 4].to_vec()).unwrap())
    };
    let draft =
        "(module (record $Pair (size 24) (field $first i32 offset=0) (field $last i64 offset=16)))";
    let pair = r#"(type "Pair")"#;
    let wire = run(
        tool,
        input(
            draft,
            &[
                pair,
                r#"(type "missing")"#,
                "(type Pair)",
                r#"(type "$")"#,
                r#"(type "Pair""#,
                "(types)",
            ],
        ),
    );
    for expected in [
        r#""name":"$Pair""#,
        r#""offset":16"#,
        "unknown record missing",
        "expected a quoted record name",
        "expected a record name",
        "expected a record selector",
        "invalid selector",
    ] {
        assert!(wire.contains(expected), "{wire}");
    }
    let rejected = run(tool, input("(module (func (result i32)))", &[pair]));
    assert!(
        rejected.contains("INVALID_SOURCE") && rejected.contains(r#""type":null"#),
        "{rejected}"
    );

    // A private tool must return a real diagnostics array before the
    // compiler may expose the layout. Keep the WATT data lengths intact.
    let damaged = tool.replace(r#"\22diagnostics\22"#, r#"\22notices____\22"#);
    let wire = run(&damaged, input(draft, &[pair]));
    assert!(
        wire.contains("invalid selector") && !wire.contains(r#""offset":16"#),
        "{wire}"
    );

    // A replacement compiler can accept check but return no layout JSON.
    // Keep that failure local to the request, distinct from an absent type.
    let silent = wat::parse_str(
        include_str!("../../../bootstrap/compiler.watt")
            .replace("(call $layout-report (local.get $root))", "nop"),
    )
    .unwrap();
    let source = wat::parse_str(tool).unwrap();
    assert!(replay_editor(&driver, &source, &silent, &input(draft, &[pair])) > 8);
    let reply = INPUT.with_borrow(Clone::clone);
    let wire = String::from_utf8_lossy(&reply);
    assert!(wire.contains("record layout failed"), "{wire}");
}

#[test]
fn language_server_rejects_an_editor_start_before_replay() {
    let editor = include_str!("../../../bootstrap/editor.watt");
    // A no-op start would otherwise produce the same successful transcript.
    let changed = editor.replacen("(module", "(module (func $init) (start $init)", 1);
    let forbidden = wat::parse_str(changed).unwrap();
    let driver = wat::parse_str(editor).unwrap();
    let wire = frame(&serde_json::json!({"id":1,"method":"shutdown"}))
        + &frame(&serde_json::json!({"method":"exit"}));
    assert!(replay_editor(&forbidden, &[], &[], &wire) < 0);
    OUTPUT.with_borrow(|error| assert!(error.contains("unexpected start function"), "{error}"));
    assert!(replay_editor(&driver, &[], &[], &wire) > 8);
}

#[test]
fn language_server_replays_an_isolated_transcript() {
    let editor = include_str!("../../../bootstrap/editor.watt");
    let driver = wat::parse_str(editor).unwrap();
    let source = wat::parse_str(include_str!("../../../bootstrap/source.watt")).unwrap();
    let compiler = wat::parse_str(include_str!("../../../bootstrap/compiler.watt")).unwrap();
    let requests: Vec<serde_json::Value> =
        serde_json::from_str(include_str!("../../../tests/lsp.json")).unwrap();
    let replay =
        |driver: &[u8], source: &[u8], input: &str| replay_editor(driver, source, &compiler, input);
    // A coordinate trap must abort the session instead of publishing a bogus range.
    let positions = frame(&requests[0]) + &frame(&requests[3]);
    assert!(replay(&driver, &source, &positions) > 8);
    let update = "local.get $at global.set $point_byte";
    assert_eq!(editor.matches(update).count(), 1);
    let broken = wat::parse_str(editor.replace(update, "unreachable")).unwrap();
    assert!(replay(&broken, &source, &positions) < 0);
    // A replacement source module cannot enable active markup. A bad
    // hover is local to this request and must leave the session usable.
    let at = requests.iter().position(|v| v["id"] == 12).unwrap();
    let shutdown = requests.iter().find(|v| v["method"] == "shutdown").unwrap();
    let probe = frame(&requests[at - 1]) + &frame(&requests[at]) + &frame(shutdown);
    for kind in ["markdown", r"plaintex\ff"] {
        let private = wat::parse_str(
            include_str!("../../../bootstrap/source.watt").replace("plaintext", kind),
        )
        .unwrap();
        assert!(replay(&driver, &private, &probe) > 8);
        let response = INPUT.with_borrow(Clone::clone);
        let wire = String::from_utf8_lossy(&response);
        assert!(wire.contains("invalid source"), "{wire}");
        assert!(!wire.contains("markdown"));
        assert!(wire.contains(r#"{"id":10,"jsonrpc":"2.0","result":null}"#));
    }
    let run = |input: &str| replay(&driver, &source, input);
    let extended = format!("X:{}\n{}", "a".repeat(8192), frame(&requests[2]));
    editor::set_lsp_limits(65536, 1);
    assert!(run(&extended) < 0);
    editor::set_lsp_limits(65536, 8 << 20);
    assert!(run(&extended) > 0);
    editor::set_lsp_limits(8192, 8 << 20);
    assert!(run(&frame(requests.last().unwrap())) < 0);
    for malformed in [
        "Content-Length: 9\r\n\r\n{}",
        "Content-Length: 2\r\ncontent-length: 2\r\n\r\n{}",
        "Content-Length: 2\r\n",
        "Content-Length: 4294967298\n\n{}",
        "Content-Length: +2\n\n{}",
        "Content-Length: 2\n\nxx",
        "Bad header\nContent-Length: 2\n\n{}",
        &format!("X:{}\nContent-Length: 2\n\n{{}}", "a".repeat(8192)),
    ] {
        assert!(run(malformed) < 0);
    }
    assert_eq!(run(""), 8);
    let missing = serde_json::json!({"method":"textDocument/didOpen","params":{"textDocument":{
        "uri":"file:///home/src/main.watt","version":1,
        "text":r#"(module (import-source "missing.watt" "f" (func $f)))"#
    }}});
    assert!(run(&(frame(&requests[0]) + &frame(&missing))) > 8);
    let key = format!("untitled:{}λ", "x".repeat(65535 - "untitled:".len()));
    let wide = frame(
        &serde_json::json!({"method":"textDocument/didOpen","params":{
            "textDocument":{"uri":key,"version":1,"text":"(module (func $wide))"}
        }}),
    ) + &frame(
        &serde_json::json!({"id":1,"method":"textDocument/documentSymbol",
        "params":{"textDocument":{"uri":key}}}),
    );
    assert!(run(&wide) > 8);
    let response = INPUT.with_borrow(Clone::clone);
    assert!(String::from_utf8_lossy(&response).contains("\"name\":\"wide\""));
    let input = format!(
        "Content-Type: application/vscode-jsonrpc; charset=utf-8\r\n{}",
        requests.iter().map(frame).collect::<String>()
    );
    assert!(run(&input) > 8, "{:?}", OUTPUT.with_borrow(Clone::clone));
    let bytes = INPUT.with_borrow(Clone::clone);
    let text = std::str::from_utf8(&bytes[4..bytes.len() - 4]).unwrap();
    assert!(text.contains("Server shut down"));
    assert!(text.contains("invalid or unsupported WAT"));
    let edit = requests.iter().position(|v| v["id"] == 20).unwrap();
    let mut invalid = requests[edit].clone();
    invalid["params"]["patch"]["edits"][0]["id"] = "missing".into();
    let input = frame(&requests[0]) + &frame(&requests[edit - 1]) + &frame(&invalid);
    assert!(run(&input) > 8);
    let response = INPUT.with_borrow(Clone::clone);
    let wire = std::str::from_utf8(&response[4..response.len() - 4]).unwrap();
    assert!(wire.contains("patch rejected"));
    assert!(!wire.contains("\"diff\""));
    assert!(text.contains("stale document version"));
    assert!(text.contains("UNKNOWN_DOC_PARAM"), "{text}");
    assert!(text.contains("REDUNDANT_ADD_ZERO"));
    assert!(text.contains("UNUSED_LOCAL"));
}

#[test]
fn stable_simd_runs_but_relaxed_instructions_fail_before_execution() {
    let source = r#"(module
        (func (export "main") (result i32)
            (i32x4.extract_lane 2 (v128.const i32x4 0 1 42 3))))"#;
    let suite = r#"(module (import "target" "main" (func $main (result i32)))
        (func (export "test_lane") (result i32)
            call $main i32x4.splat i32x4.extract_lane 0 i32.const 42 i32.eq))"#;
    assert_eq!(invoke(source, "", "main"), "42");
    assert!(invoke(source, suite, "").contains("PASS test_lane"));
    let unused =
        "(func (param v128 v128) (result v128) local.get 0 local.get 1 i8x16.relaxed_swizzle)";
    let invalid = |wat: &str| format!("{} {unused})", wat.strip_suffix(')').unwrap());
    for error in [
        invoke(&invalid(source), "", "main"),
        invoke(source, &invalid(suite), ""),
    ] {
        assert!(
            error.starts_with("Error:") && error.contains("relaxed SIMD"),
            "{error}"
        );
    }
}

#[test]
fn profile_arguments_follow_the_export_before_instantiation() {
    use serde_json::{json, Value};
    fn load(module: &[u8], name: &str, words: &str) {
        INPUT.with_borrow_mut(|input| {
            input.clear();
            input.extend_from_slice(module);
            input.extend_from_slice(name.as_bytes());
            input.extend_from_slice(words.as_bytes());
        });
    }
    fn reply() -> Value {
        OUTPUT.with_borrow(|out| serde_json::from_str(out).unwrap())
    }
    let binary = wat::parse_str(include_str!("../../../tests/measurement-args.wat.txt")).unwrap();
    let run = |name: &str, words: Value| {
        load(&binary, name, &words.to_string());
        assert_eq!(profile2(binary.len(), 2, 0, name.len()), 0);
        assert_eq!(profile_run(), 0);
        assert_ne!(profile_finish(), 0);
        reply()
    };
    let report = run(
        "echo",
        json!([
            "0x2a",
            "18446744073709551615",
            "-0.0",
            "-nan:0x8000000000001",
            "(v128.const i32x4 1 2 -1 0x03020100)"
        ]),
    );
    let bits = json!([
        "0x0000002a",
        "0xffffffffffffffff",
        "0x80000000",
        "0xfff8000000000001",
        "0x03020100ffffffff0000000200000001"
    ]);
    assert_eq!(report["args"], bits);
    assert_eq!(report["results"], json!([bits, bits]));
    assert_eq!(run("discard", json!(["0"]))["results"], json!([[], []]));
    let vector = "(v128.const i8x16 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16)";
    assert_eq!(
        run("echo", json!(["(;one;) 0", "0", "0", "0", vector]))["args"][4],
        "0x100f0e0d0c0b0a090807060504030201"
    );

    // Every malformed frame cancels even a successfully prepared session.
    for (count, prefix, len, body) in [
        (0, 0, 3, r#"["42","-1"]"#),
        (1, 1, 3, r#"["42","-1"]"#),
        (1, 0, usize::MAX, "[]"),
        (1, 0, 3, "[]"),
        (1, 0, 3, "[42,-1]"),
        (1, 0, 3, r#"["42","-1"]x"#),
    ] {
        load(&binary, "sum", r#"["42","-1"]"#);
        assert_eq!(profile2(binary.len(), 1, 0, 3), 0);
        load(&binary, "sum", body);
        assert_ne!(profile2(binary.len(), count, prefix, len), 0);
        assert_ne!(profile_run(), 0);
        assert_eq!(reply()["error"], "Missing profile");
    }
    let init = wat::parse_str(
        r#"(module (func $init unreachable) (start $init)
        (func (export "Δ") (param i32) unreachable))"#,
    )
    .unwrap();
    for (words, expected) in [
        (r#"["42","-1"]"#, "expected 1 --arg values, got 2"),
        (r#"["1 2"]"#, "invalid --arg 1"),
        (r#"["1.0"]"#, "invalid --arg 1"),
        (r#"["(;"]"#, "invalid --arg 1"),
    ] {
        load(&init, "Δ", words);
        assert_ne!(profile2(init.len(), 1, 0, "Δ".len()), 0);
        assert_eq!(reply()["error"], expected);
    }
    load(&init, "Δ", r#"["42"]"#);
    assert_ne!(profile2(init.len(), 1, 0, "Δ".len()), 0);
    assert_ne!(profile_run(), 0);

    for bad in [
        "1",
        "(v128.const i32x4 1 2 3)",
        "(v128.const i64x2 1 (@custom) 2)",
        "(v128.const i8x16 256 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0)",
        "(v128.const i8x16 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16) 0",
    ] {
        load(
            &binary,
            "echo",
            &json!(["0", "0", "0", "0", bad]).to_string(),
        );
        assert_ne!(profile2(binary.len(), 1, 0, 4), 0);
        assert_eq!(reply()["error"], "invalid --arg 5");
    }
}

#[test]
fn profile_arguments_share_the_trace_budget_across_pauses() {
    let module = wat::parse_str(
        r#"(module
        (import "watt" "tick" (func $tick (param i32)))
        (func (export "Δ") (param i64) (result i64)
            i32.const 5 call $tick local.get 0))"#,
    )
    .unwrap();
    INPUT.with_borrow_mut(|input| {
        input.clone_from(&module);
        input.extend_from_slice("Δ[\"-1\"]".as_bytes());
    });
    let start = |prefix| profile2(module.len(), 100, prefix, "Δ".len());
    let remaining = || PROFILE.with_borrow(|p| p.as_ref().unwrap().store.get_fuel().unwrap());
    assert_ne!(start(0), 0);
    assert_eq!(start(2), 0);
    let initial = remaining();
    assert!(initial <= 2_000_000);
    assert_eq!(profile_run(), usize::MAX);
    assert_eq!(trace_length(), 64);
    let paused = remaining();
    assert!(paused < initial);
    assert_eq!(profile_run(), 0);
    assert_eq!(trace_length(), 36);
    assert!(remaining() < paused);
    assert_ne!(profile_finish(), 0);
    let report: serde_json::Value = OUTPUT.with_borrow(|out| serde_json::from_str(out).unwrap());
    assert_eq!(
        report["results"],
        serde_json::json!(vec![["0xffffffffffffffff"]; 100])
    );
}

#[test]
fn profiles_numeric_tuples_with_empty_inputs_and_resumable_outputs() {
    fn start(body: &str, count: u32, prefix: usize) -> usize {
        let module = wat::parse_str(format!("(module {body})")).unwrap();
        INPUT.with_borrow_mut(|input| {
            input.clone_from(&module);
            input.extend_from_slice(b"read");
        });
        profile(module.len(), count, prefix)
    }
    fn finish() -> serde_json::Value {
        assert_ne!(profile_finish(), 0);
        OUTPUT.with_borrow(|out| serde_json::from_str(out).unwrap())
    }
    let body = r#"(func (export "read") (result i32 i64 f32 f64 v128)
        i32.const -1 i64.const 0x8000000000000001 f32.const -0.0 f64.const -nan:0x8000000000001
        v128.const i32x4 1 2 -1 0x03020100)"#;
    assert_eq!(start(body, 2, 0), 0);
    assert_eq!(profile_run(), 0);
    let result = finish();
    let row = serde_json::json!([
        "0xffffffff",
        "0x8000000000000001",
        "0x80000000",
        "0xfff8000000000001",
        "0x03020100ffffffff0000000200000001"
    ]);
    assert_eq!(
        result,
        serde_json::json!({
            "format":"watt.profile.v2", "signature":{"params":[],"results":["i32","i64","f32","f64","v128"]},
            "args": [], "results":[row, row], "counters":{}
        })
    );
    assert_eq!(start(r#"(func (export "read"))"#, 2, 0), 0);
    assert_eq!(profile_run(), 0);
    assert_eq!(finish()["results"], serde_json::json!([[], []]));

    let traced = r#"(import "watt" "tick" (func $t (param i32)))
        (global $n (mut i64) (i64.const 0))
        (func (export "read") (result i64 i32)
            global.get $n i64.const 1 i64.add global.set $n
            i32.const 5 call $t global.get $n i32.const 42)"#;
    assert_eq!(start(traced, 100, 2), 0);
    assert_eq!(profile_run(), usize::MAX);
    assert_eq!(trace_length(), 64);
    assert_eq!(profile_run(), 0);
    assert_eq!(trace_length(), 36);
    let series = finish();
    let rows = series["results"].as_array().unwrap();
    assert_eq!(rows.len(), 100);
    for (i, row) in rows.iter().enumerate() {
        assert_eq!(
            *row,
            serde_json::json!([format!("0x{:016x}", i + 1), "0x0000002a"])
        );
    }
    assert_eq!(start(traced, 64, 2), 0);
    assert_eq!(profile_run(), usize::MAX);
    assert_eq!(finish()["error"], "Profile was not executed");
    assert_ne!(profile_run(), 0);

    for body in [
        r#"(func (export "read") (param i32) unreachable)"#,
        r#"(func (export "read") (result funcref) ref.null func)"#,
        r#"(func (export "other"))"#,
    ] {
        assert_ne!(start(body, 1, 0), 0);
        assert_ne!(profile_run(), 0);
    }
    for body in [
        r#"(func (export "read") (result i64) unreachable)"#,
        r#"(func (export "read") (result i64) (loop br 0) unreachable)"#,
    ] {
        assert_eq!(start(body, 1, 2), 0);
        assert!(![0, usize::MAX].contains(&profile_run()));
        assert_ne!(profile_run(), 0);
    }
}

#[test]
fn program_grant_covers_all_memories_and_grows_without_losing_remaining_space() {
    let source = r#"(module
        (memory $a 64)
        (memory $b 63 63)
        (memory $c 0 65536)
        (func (export "grow") (result i32 i32 i32 i32 i32 i32)
            i32.const 2 memory.grow $a
            i32.const 1 memory.grow $b
            i32.const 1 memory.grow $c
            i32.const 1 memory.grow $a
            memory.size $a
            memory.size $c))"#;
    assert_eq!(invoke(source, "", "grow"), "-1 -1 0 -1 64 1");
    assert_eq!(
        invoke(&source.replace("$a 64", "$a 65"), "", "grow"),
        "-1 -1 -1 -1 65 0"
    );
    assert!(invoke(&source.replace("$a 64", "$a 66"), "", "grow").starts_with("Error:"));
}

#[test]
fn submitted_test_memories_share_the_grant_but_cases_have_fresh_state() {
    let module = r#"(module
        (memory 126)
        (func (export "add") (result i32) i32.const 1 memory.grow))"#;
    let suite = r#"(module
        (import "target" "add" (func $add (result i32)))
        (memory 1)
        (func (export "test_target") (result i32)
            call $add i32.const 126 i32.eq
            i32.const 1 memory.grow i32.const -1 i32.eq i32.and)
        (func (export "test_suite") (result i32)
            i32.const 1 memory.grow i32.const 1 i32.eq
            call $add i32.const -1 i32.eq i32.and))"#;
    assert_eq!(
        invoke(module, suite, ""),
        "PASS test_target\nPASS test_suite"
    );
    assert!(invoke(module, &suite.replace("(memory 1)", "(memory 3)"), "").starts_with("Error:"));
}

#[test]
fn explicit_program_memory_grant_is_fresh_and_distinct_from_tool_memory() {
    struct Reset(usize);
    impl Drop for Reset {
        fn drop(&mut self) {
            PROGRAM_MEMORY_BYTES.set(self.0);
        }
    }
    let _reset = Reset(PROGRAM_MEMORY_BYTES.get());
    const PAGE: u32 = 65536;
    let initial = r#"(module (memory 2)
        (func (export "main") (result i32) memory.size))"#;
    let grow = r#"(module (memory 1)
        (func (export "main") (result i32) i32.const 1 memory.grow))"#;
    let module = r#"(module (memory 1)
        (func (export "read") (result i32) memory.size))"#;
    let suite = r#"(module (import "target" "read" (func $read (result i32)))
        (memory 1) (func (export "test_read") (result i32)
            call $read i32.const 1 i32.eq))"#;
    for (cap, accepted) in [
        (2 * PAGE - 1, false),
        (2 * PAGE, true),
        (2 * PAGE + 1, true),
    ] {
        set_program_memory_bytes(cap);
        let result = invoke(initial, "", "main");
        let verdict = invoke(module, suite, "");
        if accepted {
            assert_eq!(result, "2");
            assert_eq!(verdict, "PASS test_read");
        } else {
            assert!(result.starts_with("Error:"), "{result}");
            assert!(verdict.starts_with("Error:"), "{verdict}");
        }
        let expected = if accepted { "1" } else { "-1" };
        assert_eq!(invoke(grow, "", "main"), expected);
        assert_eq!(invoke(grow, "", "main"), expected); // fresh instance
    }
    set_program_memory_bytes(u32::MAX);
    assert_eq!(invoke(initial, "", "main"), "2");
    set_program_memory_bytes(1);
    let code = r#"(module (memory (export "memory") 1) (func (export "_start")))"#;
    assert_eq!(
        tool(code, 5, &["tool.wasm"], &[], "", &[]).unwrap(),
        vec![0; 9]
    );
    // No ambient host capability can name the outer runtime setting.
    let forged = r#"(module (import "host" "set_program_memory_bytes" (func $set (param i32)))
        (func (export "main") (result i32) i32.const -1 call $set i32.const 42))"#;
    assert!(invoke(forged, "", "main").starts_with("Error:"));
}

#[test]
fn raw_memory64_preserves_width_growth_traps_and_the_shared_program_grant() {
    struct Reset(usize);
    impl Drop for Reset {
        fn drop(&mut self) {
            PROGRAM_MEMORY_BYTES.set(self.0);
        }
    }
    let _reset = Reset(PROGRAM_MEMORY_BYTES.get());
    const PAGE: u32 = 65_536;
    let access = include_str!("../../../tests/memory64/access.wat.txt");
    let mixed = include_str!("../../../tests/memory64/mixed.wat.txt");
    let narrow = include_str!("../../../tests/multi-memory/scalar.wat.txt");

    set_program_memory_bytes(4 * PAGE);
    assert_eq!(invoke(narrow, "", "main"), "42");
    assert_eq!(invoke(access, "", "main"), "42");
    assert_eq!(invoke(access, "", "pages"), "1");
    assert_eq!(invoke(access, "", "grow 1"), "1");
    assert_eq!(invoke(access, "", "grow 4294967296"), "-1");
    assert!(invoke(access, "", "far").starts_with("Error:"));
    assert_eq!(invoke(mixed, "", "main"), "42");
    assert_eq!(invoke(mixed, "", "pages"), "1 1");
    assert_eq!(invoke(mixed, "", "grow"), "1 1");
    for call in ["badSource", "badDestination"] {
        assert!(invoke(mixed, "", call).starts_with("Error:"), "{call}");
    }
    // A wide offset, copy operand or growth count must not truncate to
    // memory32. Existing one-store accounting charges both address widths.
    for (cap, access_grow, mixed_grow) in [
        (2 * PAGE - 1, "-1", None),
        (2 * PAGE, "1", Some("-1 -1")),
        (3 * PAGE, "1", Some("1 -1")),
        (4 * PAGE, "1", Some("1 1")),
    ] {
        set_program_memory_bytes(cap);
        assert_eq!(invoke(access, "", "grow 1"), access_grow);
        let result = invoke(mixed, "", "grow");
        if let Some(expected) = mixed_grow {
            assert_eq!(result, expected, "cap {cap}");
        } else {
            assert!(result.starts_with("Error:"), "cap {cap}: {result}");
        }
    }
    set_program_memory_bytes(PAGE - 1);
    assert!(invoke(access, "", "main").starts_with("Error:"));
    set_program_memory_bytes(PAGE);
    assert_eq!(invoke(access, "", "main"), "42");
    assert_eq!(invoke(access, "", "grow 1"), "-1");
    // Never allocate a large wide minimum. Its grant is measured in bytes,
    // before native host representability or allocation can be exceeded.
    assert!(invoke(
        r#"(module (memory i64 65536) (func (export "main") (result i32) i32.const 42))"#,
        "",
        "main"
    )
    .starts_with("Error:"));
    for source in include_str!("../../../tests/memory64/invalid.txt")
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with(";;"))
    {
        let result = invoke(source, "", "main");
        assert!(result.starts_with("Error:"), "{source}: {result}");
        // Independently validate the unmodified raw binary; a missing
        // export alone must not count as a width/limit rejection.
        let bytes = wat::parse_str(source).unwrap();
        assert!(
            Module::new(&interpreter(), bytes.as_slice()).is_err(),
            "{source}"
        );
    }
}

#[test]
fn raw_table64_capability_never_truncates_indices_or_bypasses_table_grants() {
    // Wasmi couples memory64 and table64 in its raw validation flag. This
    // existing interpreter behavior does not enable native table64 execution.
    let source = include_str!("../../../tests/memory64/table64.wat.txt");
    assert_eq!(invoke(source, "", "main"), "42");
    assert!(invoke(source, "", "far").starts_with("Error:"));
    assert_eq!(invoke(source, "", "grow"), "1");
    assert_eq!(invoke(source, "", "huge"), "-1");
    let excessive =
        r#"(module (table i64 4097 funcref) (func (export "main") (result i32) i32.const 42))"#;
    assert!(invoke(excessive, "", "main").starts_with("Error:"));
}
