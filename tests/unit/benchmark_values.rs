use super::*;
use wasmparser::{Parser, Payload};

fn declaration(signature: &str, clauses: &str) -> Result<(Declaration, FuncType)> {
    let source = crate::source::parse(&format!(
        r#"(module (type $T (func {signature}))
            (func (export "f") (type $T) (benchmark "sample" {clauses}) unreachable))"#
    ))?;
    let ty = Parser::new(0)
        .parse_all(&source.wasm)
        .find_map(|section| match section.unwrap() {
            Payload::TypeSection(types) => Some(types.into_iter_err_on_gc_types().next().unwrap()),
            _ => None,
        })
        .unwrap()?;
    Ok((source.benchmarks.into_iter().next().unwrap().2, ty))
}

#[test]
fn benchmark_operands_use_the_declared_types_in_order() -> Result<()> {
    let (case, ty) = declaration("(param i32 i32) (result i64)", "(args 42 -1) (expect 41)")?;
    let fixture = case.resolve(&ty)?;
    assert_eq!(fixture.args, [Value::I32(42), Value::I32(u32::MAX)]);
    assert_eq!(fixture.expected, Some(vec![Value::I64(41)]));

    let (case, ty) = declaration(
        "(param i64 f32 f64 v128) (result v128 i64 f32)",
        "(args 0xffff_ffff_ffff_ffff -0.0 -nan:0x8000000000001
          (v128.const i32x4 1 (; lane 1 ;) 2 -1 0x03020100))
         (expect (v128.const i64x2 0x200000001 0x03020100ffffffff) -1 nan:0x400001)",
    )?;
    let fixture = case.resolve(&ty)?;
    let vector = Value::V128(0x03020100ffffffff0000000200000001_u128.to_le_bytes());
    assert_eq!(
        fixture.args,
        [
            Value::I64(u64::MAX),
            Value::F32(0x80000000),
            Value::F64(0xfff8000000000001),
            vector
        ]
    );
    assert_eq!(
        fixture.expected,
        Some(vec![vector, Value::I64(u64::MAX), Value::F32(0x7fc00001)])
    );
    Ok(())
}

#[test]
fn benchmark_empty_results_are_distinct_from_an_omitted_check() -> Result<()> {
    let (case, ty) = declaration("", "(args) (expect)")?;
    let fixture = case.resolve(&ty)?;
    assert!(fixture.args.is_empty());
    assert_eq!(fixture.expected, Some(vec![]));
    let (case, ty) = declaration("(param i32) (result i64)", "(args 1)")?;
    assert_eq!(case.resolve(&ty)?.expected, None);
    assert!(matches!(
        case.bind("f", &ty)?,
        Case::Fixed(Fixed { expected: None, .. })
    ));
    Ok(())
}

#[test]
fn legacy_benchmark_defaults_keep_the_saved_case_layout() -> Result<()> {
    let (case, ty) = declaration("(param i32) (result i32)", "(args 0xffff_ffff)")?;
    assert_eq!(
        serde_json::to_string(&case.bind("f", &ty)?)?,
        r#"{"target":"f","name":"sample","input":-1,"expected":null,"range":[0,255]}"#
    );
    Ok(())
}

#[test]
fn benchmark_binding_preserves_signed_ranges_and_rejects_narrowing() -> Result<()> {
    let signature = "(param i32) (result i32)";
    let (case, ty) = declaration(signature, "(args -1) (expect 0xffff_ffff) (range -4 3)")?;
    let Case::Scalar(bound) = case.bind("f", &ty)? else {
        panic!("lost the scalar generator");
    };
    assert_eq!(bound.input, -1);
    assert_eq!(bound.expected, Some(-1));
    assert_eq!(bound.range, [-4, 3]);

    // Each endpoint must be a WAT i32 before the range can be bound.
    for range in ["-2147483649 0", "0 4294967296"] {
        assert!(declaration(signature, &format!("(args 0) (range {range})")).is_err());
    }
    let (case, ty) = declaration(signature, "(args 0) (expect 4294967296)")?;
    let error = case.bind("f", &ty).err().unwrap();
    assert!(error.to_string().contains("(expect ...)"), "{error}");

    // Wide inputs or results must not enter the scalar harness even when
    // the particular fixture would fit in a signed 32-bit integer.
    for signature in ["(param i64) (result i32)", "(param i32) (result i64)"] {
        let (case, ty) = declaration(signature, "(args 1) (expect 1)")?;
        let Case::Fixed(bound) = case.bind("f", &ty)? else {
            panic!("narrowed a wide fixture");
        };
        assert_eq!(bound.signature, Signature::from_wasm(&ty, true)?);
        assert_eq!(
            bound.args[0].len(),
            2 + bound.signature.params()[0].width() * 2
        );
        assert_eq!(
            bound.expected.unwrap()[0].len(),
            2 + bound.signature.results()[0].width() * 2
        );
    }
    Ok(())
}
