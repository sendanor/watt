use super::*;
use wasmparser::{FuncType, ValType};

#[test]
fn rejects_changed_signatures_before_binding_the_next_instance() -> Result<()> {
    let engine = crate::host::engine()?;
    let module = |params: &str| {
        let wat = format!(r#"(module (func (export "f") (param {params}) unreachable))"#);
        Module::from_binary(&engine, &wat::parse_str(wat)?)
    };
    let args = ["0".to_string(), "0".to_string()];
    let mut invocation = Invocation::new("f", 1, Some(&args));
    let original = module("i32 f32")?;
    assert!(invocation.prepare(&original)?.is_some());
    let changed = module("f32 i32")?;
    assert!(matches!(invocation.prepare(&changed), Err(error) if
        error.to_string() == "profile export signature changed"));
    assert!(invocation.prepare(&original)?.is_some());
    Ok(())
}

#[test]
fn packed_values_reject_wrong_shapes_and_host_references() -> Result<()> {
    use NumericType::{I32, V128};

    assert!(numeric(wasmtime::ValType::FUNCREF).is_err());
    assert!(observation(Val::null_func_ref()).is_err());
    for ty in [ValType::V128, ValType::Ref(wasmparser::RefType::FUNCREF)] {
        assert!(Signature::from_wasm(&FuncType::new([], [ty]), false).is_err());
    }

    // One f32 and one i32 have the same encoded width. The type still
    // matters and malformed storage must leave the entire tuple unchanged.
    let mut bytes = [0xaa; 4];
    assert!(abi::encode_values(&[I32], &[Value::F32(0)], &mut bytes).is_err());
    assert_eq!(bytes, [0xaa; 4]);
    assert!(abi::encode_values(&[I32], &[Value::I32(1)], &mut bytes[..3]).is_err());
    let mut values = [Value::I32(1)];
    assert!(abi::decode_values(&[I32], &bytes[..3], &mut values).is_err());
    assert_eq!(values, [Value::I32(1)]);
    assert!(abi::validate_values(&[I32], &[]).is_err());
    assert!(abi::parse_values(&[I32], &[]).is_err());
    assert_eq!(abi::tuple_end(usize::MAX - 16, &V128)?, usize::MAX);
    assert_eq!(
        abi::tuple_end(usize::MAX - 15, &V128)
            .unwrap_err()
            .to_string(),
        "measurement tuple size overflow"
    );
    assert!(abi::packed_size(&[V128], usize::MAX, usize::MAX).is_err());
    assert!(abi::packed_size(&[V128], 2, 31).is_err());
    assert_eq!(abi::packed_size(&[V128], 2, 32)?, 32);
    Ok(())
}

#[test]
fn numeric_host_values_roundtrip_exact_bits_and_wasm_types() -> Result<()> {
    use wasmtime::ValType as Host;

    let lanes = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
    for (host, wasm, value) in [
        (Host::I32, ValType::I32, Value::I32(u32::MAX)),
        (Host::I64, ValType::I64, Value::I64(0x8000_0000_0000_0001)),
        (Host::F32, ValType::F32, Value::F32(0x8000_0000)),
        (Host::F64, ValType::F64, Value::F64(0xfff8_0000_0000_0001)),
        (Host::V128, ValType::V128, Value::V128(lanes)),
    ] {
        assert_eq!(numeric(host)?, wasm);
        assert_eq!(observation(argument(value))?, value);
    }
    Ok(())
}

#[test]
fn profile_keeps_unmapped_guard_hints_and_rejects_open_modules() -> Result<()> {
    use crate::{compiler::hints, measure::Locations};
    use std::path::Path;
    use wasmparser::Payload;

    // Only the original function has a source map. The added guard can
    // branch, but must keep its own instruction offsets and gain no sites.
    let source = "(module (func i32.const 5 drop))";
    let expansion = crate::source::expand::lower(source, true)?;
    let mut locations = Locations::default();
    locations.record(0, Path::new("guard.wat"), source, source, &expansion)?;
    let bytes = wat::parse_str(
        r#"(module (func i32.const 5 drop)
          (func (export "guard") i32.const 1 (@metadata.code.branch_hint "\00") if call 0 end))"#,
    )?;
    let (copy, sites) = locations.instrument(&bytes, "__test_")?;
    assert_eq!(sites.len(), 2);
    assert!(sites.iter().all(|site| site.function == 0));
    let mut bodies = Vec::new();
    let mut rows = Vec::new();
    for payload in wasmparser::Parser::new(0).parse_all(&copy) {
        match payload? {
            Payload::CodeSectionEntry(body) => bodies.push(body.as_bytes()),
            Payload::CustomSection(section) if section.name() == hints::NAME => {
                rows.push(section.data());
            }
            _ => {}
        }
    }
    assert_eq!(bodies.len(), 2);
    assert_eq!(bodies[1], &[0, 0x41, 1, 0x04, 0x40, 0x10, 0, 0x0b, 0x0b]);
    assert_eq!(rows, [&[1, 1, 1, 3, 1, 0][..]]);

    let open = wat::parse_str(r#"(module (import "env" "guard" (func)))"#)?;
    let Err(error) = Locations::default().instrument(&open, "__test_") else {
        panic!("instrumented a module with an unresolved import");
    };
    assert_eq!(error.to_string(), "profile requires a closed module");
    Ok(())
}

#[test]
fn profile_preflight_rejects_start_before_running_the_target() -> Result<()> {
    // The trap in boot must never be reached. The same binary without an
    // automatic start can be profiled at the safe export.
    let source = r#"(module (func $boot unreachable) (start $boot)
        (func (export "main") (result i32) i32.const 42))"#;
    let profile = |bytes: &[u8]| {
        crate::measure::profile_guest(bytes, ("main", None), 1, "json", false, None, false)
    };
    let bytes = wat::parse_str(source)?;
    crate::compiler::validate(&bytes)?;
    let error = profile(&bytes)
        .err()
        .context("unexpected execution of start")?;
    assert!(error.is::<Rejection>());
    assert_eq!(error.to_string(), "profile disallows start functions");
    let plain = wat::parse_str(source.replace(" (start $boot)", ""))?;
    let result = profile(&plain)?;
    let report: Json = serde_json::from_str(&result.json)?;
    assert_eq!(report["results"], json!([42]));
    Ok(())
}
