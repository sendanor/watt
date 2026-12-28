use super::*;

#[test]
fn non_numeric_signatures_report_the_inline_test_location() -> Result<()> {
    use wasmparser::ValType::{F32, F64, I32, I64, V128};

    // Validate the case constructor independently of vector support in module signatures.
    let raw = r#"(module (func (export "id") (param i32) (result i32)
  (test (args 7) (expect 7)) local.get 0))"#;
    let case = |param, result| {
        let test = source::parse(raw)?.tests.remove(0);
        Case::new("id", 0, &FuncType::new([param], [result]), test)
    };
    for scalar in [I32, I64, F32, F64] {
        case(scalar, scalar)?;
    }
    for (param, result) in [(V128, I32), (I32, V128)] {
        let Err(error) = case(param, result) else {
            panic!("accepted a vector test signature");
        };
        assert_eq!(error.to_string(), "2:3");
        assert_eq!(
            error.root_cause().to_string(),
            "tests require numeric types, found v128"
        );
    }
    Ok(())
}

#[test]
fn reencoder_refuses_unknown_sections_even_without_the_frontend() {
    let mut module = enc::Module::new();
    module.section(&enc::RawSection { id: 99, data: &[] });
    let mut map = Indices {
        type_base: 0,
        functions: vec![],
    };
    let err = Linker::default()
        .encode(&module.finish(), &BTreeMap::new(), &mut map, true)
        .unwrap_err();
    assert!(err.to_string().contains("unsupported module section"));
}

#[test]
fn reencoder_preserves_entry_state_and_remaps_references() -> Result<()> {
    // Put the library between the native import and the entry functions.
    // The start function, direct call and table must use the remapped indices.
    let library = source::parse("(module (func (export \"init\") (result i32) i32.const 42))")?;
    let entry = source::parse(
        r#"(module
        (type $ret (func (result i32)))
        (import "host" "adjust" (global $adjust i32))
        (import-source "lib.watt" "init" (func $init (result i32)))
        (import "host" "log" (func (param i32)))
        (memory 1) (data "*") (table 1 funcref) (elem (i32.const 0) $init)
        (global $n (mut i32) (i32.const 0))
        (func $start call $init global.set $n data.drop 0)
        (start $start)
        (func (export "value") (result i32) global.get $n
            i32.const 0 call_indirect (type $ret) i32.add global.get $adjust i32.add))"#,
    )?;
    let mut linker = Linker::default();
    let mut lib_map = Indices {
        type_base: 0,
        functions: vec![1],
    };
    assert!(linker
        .encode(&library.wasm, &library.imports, &mut lib_map, false)?
        .is_empty());
    let mut entry_map = Indices {
        type_base: 1,
        functions: vec![1, 0, 2, 3],
    };
    let bytes = linker.encode(&entry.wasm, &entry.imports, &mut entry_map, true)?;
    validate(&bytes)?;
    let engine = wasmtime::Engine::default();
    let module = wasmtime::Module::from_binary(&engine, &bytes)?;
    let mut store = wasmtime::Store::new(&engine, ());
    let log = wasmtime::Func::wrap(&mut store, |_: i32| {});
    let adjust = wasmtime::Global::new(
        &mut store,
        wasmtime::GlobalType::new(wasmtime::ValType::I32, wasmtime::Mutability::Const),
        wasmtime::Val::I32(1),
    )?;
    let instance = wasmtime::Instance::new(&mut store, &module, &[adjust.into(), log.into()])?;
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut store, "value")?
            .call(&mut store, ())?,
        85
    );
    Ok(())
}

#[test]
fn appended_helpers_keep_the_original_module_boundary() -> Result<()> {
    for source in [
        include_str!("../../examples/source/macro.watt"),
        include_str!("../../examples/source/pipeline.watt"),
    ] {
        let expanded = source::expand::lower(source, true)?;
        let end = expanded.text.rfind(')').unwrap();
        assert_eq!(expanded.original(end), source.rfind(')').unwrap());
        assert_eq!(expanded.original(expanded.text.len()), source.len());
    }
    Ok(())
}

#[test]
fn reencoder_combines_coverage_and_appended_wrappers() -> Result<()> {
    let raw = r#"(module (func (export "value") (result i32) i32.const 12))"#;
    let expansion = source::expand::lower(raw, true)?;
    let entry = source::parse(raw)?;
    let mut probes = source::coverage::Probes::plan(&entry, raw, &expansion)?;
    let mut linker = Linker {
        probes: Some(&mut probes),
        ..Linker::default()
    };
    let mut wrapper = enc::Function::new([]);
    wrapper
        .instruction(&enc::Instruction::Call(0))
        .instruction(&enc::Instruction::End);
    linker.wrappers.push((0, wrapper));
    let mut map = Indices {
        type_base: 0,
        functions: vec![1],
    };
    let bytes = linker.encode(&entry.wasm, &entry.imports, &mut map, true)?;
    validate(&bytes)?;
    let engine = wasmtime::Engine::default();
    let module = wasmtime::Module::from_binary(&engine, &bytes)?;
    let mut store = wasmtime::Store::new(&engine, ());
    let instance = wasmtime::Instance::new(&mut store, &module, &[])?;
    let probe = instance
        .get_global(&mut store, "__watt_coverage_1")
        .unwrap();
    assert_eq!(probe.get(&mut store).i32(), Some(0));
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut store, "value")?
            .call(&mut store, ())?,
        12
    );
    assert_eq!(probe.get(&mut store).i32(), Some(1));
    Ok(())
}

#[test]
fn passive_segments_keep_their_own_sites_beside_extended_offsets() -> Result<()> {
    let raw = r#"(module
        (memory 1) (table 1 funcref) (func $f)
        (data (i32.sub (i32.const 5) (i32.const 3)) "a")
        (data $bytes "b")
        (elem (offset i32.const 1 i32.const 1 i32.sub) func $f)
        (elem $refs func $f))"#;
    let bytes = wat::parse_str(raw)?;
    let mut seen = Vec::new();
    for section in Parser::new(0).parse_all(&bytes) {
        let (position, name) = match section? {
            Payload::DataSection(items) => (
                items.into_iter_with_offsets().nth(1).unwrap()?.0,
                "(data $bytes",
            ),
            Payload::ElementSection(items) => (
                items.into_iter_with_offsets().nth(1).unwrap()?.0,
                "(elem $refs",
            ),
            _ => continue,
        };
        assert_eq!(
            source::binary_location(raw, &bytes, position),
            raw.find(name)
        );
        seen.push(name);
    }
    assert_eq!(seen, ["(elem $refs", "(data $bytes"]);
    Ok(())
}

#[test]
fn local_vector_length_is_not_a_local_type() -> Result<()> {
    // The local declaration count has no source token. The first run
    // starts one byte later and does have a written type.
    let raw = "(module (func $f (local i64 i64) (local f32)))";
    let bytes = wat::parse_str(raw)?;
    let mut found = false;
    for section in Parser::new(0).parse_all(&bytes) {
        if let Payload::CodeSectionEntry(body) = section? {
            let at = body.range().start;
            // A stale source can have more functions than the binary. The
            // body size prefix must not map to the next function or section.
            assert_eq!(
                source::binary_location("(module (func) (func))", &bytes, at - 1),
                None
            );
            assert_eq!(source::binary_location(raw, &bytes, at), raw.find("func"));
            assert_eq!(
                source::binary_location(raw, &bytes, at + 1),
                raw.find("i64")
            );
            found = true;
        }
    }
    assert!(found);
    Ok(())
}

#[test]
fn an_unmapped_precondition_failure_retains_the_binary_call_offset() -> Result<()> {
    let raw = r#"(module
        (func $id (export "id") (param $v i32) (result i32)
            (requires (i32.gt_s (local.get $v) (i32.const 0))) local.get $v)
        (func (export "probe") (result i32) i32.const 0 call $id))"#;
    let mut source = source::parse(raw)?;
    let mut call = None;
    for section in Parser::new(0).parse_all(&source.wasm) {
        if let Payload::CodeSectionEntry(body) = section? {
            for op in body.get_operators_reader()?.into_iter_with_offsets() {
                if let (wasmparser::Operator::Call { .. }, at) = op? {
                    call = Some(at);
                }
            }
        }
    }
    let offset = call.context("expected a direct call")?;
    assert_eq!(
        source::binary_location(&source.wat, &source.wasm, offset),
        raw.find("call")
    );
    // The complete map identifies the call in the caller.
    let intact = source::parse(raw)?;
    let Err(mapped) = Linker::default().link(Path::new("probe.watt"), Some((raw, intact))) else {
        panic!("accepted a literal that violates the precondition");
    };
    assert_eq!(mapped.to_string(), "4:57");
    assert_eq!(source::expand::offset(&mapped), raw.find("call").unwrap());
    assert_eq!(
        mapped.root_cause().to_string(),
        "PRECONDITION_FAILED at call"
    );
    // Simulate a prepared binary whose source map lacks the calling body.
    source.wat = "(module)".into();
    let Err(error) = Linker::default().link(Path::new("probe.watt"), Some((raw, source))) else {
        panic!("lost a failing precondition with its source map");
    };
    assert_eq!(error.to_string(), format!("call offset {offset}"));
    assert_eq!(
        error.root_cause().to_string(),
        "PRECONDITION_FAILED at call"
    );
    Ok(())
}
