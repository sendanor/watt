use super::*;

#[test]
fn target_policy_requires_the_original_compiler_files_and_launch_order() -> Result<()> {
    let mut disk = Disk::new(std::path::Path::new(""))?;
    disk.insert("compiler.wasm", crate::host::bundled_compiler().to_vec())?;
    disk.insert("main.watt", b"(module)".to_vec())?;
    disk.insert(
        "app.wasm",
        wat::parse_str(
            r#"(module (@custom "watt.tests.v1" "{\22effects\22:{},\22traps\22:{},\22samples\22:{},\22minimum\22:100}"))"#,
        )?,
    )?;
    disk.insert("cases.wasm", vec![1])?;
    disk.insert("copy.wasm", vec![2])?;
    let target = ["compiler.wasm", "target", "main.watt", "-o", "app.wasm"].map(String::from);
    let cover = ["compiler.wasm", "cover", "main.watt", "-o", "copy.wasm"].map(String::from);
    let produce = || origin::Product::after(None, &target, true, &disk, &disk);
    let check = |product, files: &Disk, request: &[String]| {
        origin::minimum(product, files, true, "cases.wasm", "app.wasm", request)
    };
    // Neither the cover vector nor an invocation on a different compiler
    // can confer a policy role, even if the output has an identical shape.
    assert!(check(None, &disk, &cover).is_err());
    assert_eq!(check(produce(), &disk, &cover)?, Some(100));
    let mut other = disk.clone();
    other.insert("compiler.wasm", wat::parse_str("(module)")?)?;
    assert!(origin::Product::after(None, &target, true, &other, &disk).is_none());
    assert!(origin::Product::after(None, &target, false, &disk, &disk).is_none());
    assert!(check(produce(), &other, &cover).is_err());
    assert!(produce().and_then(origin::Product::into_scratch).is_none());
    for path in ["main.watt", "app.wasm"] {
        let mut changed = disk.clone();
        let mut bytes = disk.get(path)?.to_vec();
        *bytes.last_mut().unwrap() = b' ';
        changed.insert(path, bytes)?;
        assert!(check(produce(), &changed, &cover).is_err());
    }

    let extraction = [
        "compiler.wasm",
        "test",
        "--emit-wasm",
        "cases.watt",
        "-o",
        "cases.wasm",
    ]
    .map(String::from);
    let extract = || origin::Product::after(produce(), &extraction, true, &disk, &disk);
    let instrument = || origin::Product::after(extract(), &cover, true, &disk, &disk);
    let request = ["copy.wasm".to_owned()];
    assert_eq!(check(instrument(), &disk, &request)?, Some(100));
    assert!(origin::Product::after(instrument(), &cover, true, &disk, &disk).is_none());
    assert!(origin::Product::after(extract(), &extraction, true, &disk, &disk).is_none());
    assert!(check(instrument(), &disk, &cover).is_err());
    for path in ["copy.wasm", "cases.wasm"] {
        let mut changed = disk.clone();
        changed.insert(path, vec![3])?;
        assert!(check(instrument(), &changed, &request).is_err());
    }
    Ok(())
}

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

#[test]
fn published_pair_proof_enters_scratch_once_and_expires_on_an_unrelated_launch() -> Result<()> {
    let text = r#"(module (@custom "watt.tests.v1" "\ff")
        (func (export "main") (result i32) (test (args) (expect 42)) i32.const 42))"#;
    let mut input = Disk::new(std::path::Path::new(""))?;
    input.insert("compiler.wasm", crate::host::bundled_compiler().to_vec())?;
    input.insert("main.watt", text.as_bytes().to_vec())?;
    let mut output = input.clone();
    output.insert("app.wasm", crate::source::parse(text)?.wasm)?;
    output.insert(
        "cases.wasm",
        wat::parse_str(
            r#"(module (import "target" "main" (func $main (result i32)))
            (func (export "test_main") (result i32) call $main i32.const 42 i32.eq))"#,
        )?,
    )?;
    let args = [
        "compiler.wasm",
        "test",
        "--emit-wasm",
        "main.watt",
        "-o",
        "cases.wasm",
        "--module",
        "app.wasm",
    ]
    .map(String::from);
    let pair = || origin::Product::after(None, &args, false, &input, &output);
    let cover = ["compiler.wasm", "cover", "main.watt", "-o", "copy.wasm"].map(String::from);
    let check =
        |product| origin::minimum(product, &output, false, "cases.wasm", "app.wasm", &cover);
    // The production section is opaque only for the matching source pair.
    assert_eq!(check(pair())?, None);
    let scratch = pair().and_then(origin::Product::into_scratch).unwrap();
    assert!(scratch.into_scratch().is_none());
    let expired = origin::Product::after(pair(), &["other.wasm".into()], false, &output, &output);
    assert!(expired.is_none());
    assert!(check(expired)
        .unwrap_err()
        .to_string()
        .contains("ambiguous watt.tests.v1 in saved target"));
    Ok(())
}
