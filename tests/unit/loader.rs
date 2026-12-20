use super::*;

#[test]
fn scalar_boundary_preserves_integer_limits_and_float_signs() -> Result<()> {
    let engine = crate::host::engine()?;
    let module = wasmtime::Module::from_binary(
        &engine,
        &wat::parse_str(
            r#"(module
        (func (export "limits") (param i32 i64 f32 f64) (result i32 i64 f32 f64)
          local.get 0 i32.const -2147483648 i32.ne if unreachable end
          local.get 1 i64.const 9223372036854775807 i64.ne if unreachable end
          local.get 2 i32.reinterpret_f32 i32.const -2147483648 i32.ne if unreachable end
          local.get 3 f64.const -0.5 f64.ne if unreachable end
          local.get 0 local.get 1 local.get 2 local.get 3))"#,
        )?,
    )?;
    invoke_scalar(
        &module,
        &[
            "limits".into(),
            i32::MIN.to_string(),
            i64::MAX.to_string(),
            "-0".into(),
            "-0.5".into(),
        ],
    )
}

#[test]
fn scalar_boundary_rejects_vectors_even_if_profile_expands() -> Result<()> {
    let engine = crate::host::engine()?;
    let module = wasmtime::Module::from_binary(
        &engine,
        &wat::parse_str(
            r#"(module
        (func (export "ref") (param v128))
        (func (export "result") (result v128) v128.const i32x4 0 0 0 0))"#,
        )?,
    )?;
    assert!(invoke_scalar(&module, &["ref".into(), "0".into()])
        .unwrap_err()
        .to_string()
        .contains("scalar argument"));
    assert!(invoke_scalar(&module, &["result".into()])
        .unwrap_err()
        .to_string()
        .contains("scalar result"));
    Ok(())
}
