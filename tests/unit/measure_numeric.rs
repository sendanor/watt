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
