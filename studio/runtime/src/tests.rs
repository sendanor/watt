use super::*;

fn invoke(source: &str, tests: &str, command: &str) -> String {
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
    let size = execute(binary.len(), suite.len());
    OUTPUT.with_borrow(|out| {
        assert_eq!(out.as_ptr(), output());
        assert_eq!(out.len(), size);
        out.clone()
    })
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
fn reset_target_and_suite_for_every_case() {
    let source = r#"(module (global $n (mut i32) (i32.const 0))
        (func (export "next") (result i32)
          global.get $n i32.const 1 i32.add global.set $n global.get $n))"#;
    let suite = r#"(module (import "target" "next" (func $next (result i32)))
        (global $count (mut i32) (i32.const 0))
        (func $once (export "test_a") (export "test_b") (result i32)
          call $next global.get $count i32.sub i32.const 1 global.set $count))"#;
    let results = invoke(source, suite, "");
    assert_eq!(results.matches("PASS ").count(), 2);
    assert!(invoke(source, &suite.replace("test_b", "bad"), "").starts_with("Error:"));
}
