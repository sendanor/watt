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

#[test]
fn reencoder_declares_the_remapped_private_library_reference_once() -> Result<()> {
    use wasmparser::{ElementItems, ElementKind, Operator};

    // The library export is the only declaration of $answer before linking.
    // The entry's host function takes index zero when the export disappears.
    let library = source::parse(
        r#"(module
        (func $answer (export "answer") (result i32) i32.const 42)
        (func (export "get") (result funcref) ref.func $answer drop ref.func $answer))"#,
    )?;
    let entry = source::parse(
        r#"(module
        (import-source "lib.watt" "get" (func $get (result funcref)))
        (import "host" "fallback" (func $fallback (result i32)))
        (elem $seed func $fallback)
        (func (export "value") (result funcref) call $get))"#,
    )?;
    let mut linker = Linker::default();
    let mut lib_map = Indices {
        type_base: 0,
        functions: vec![1, 2],
    };
    assert!(linker
        .encode(&library.wasm, &library.imports, &mut lib_map, false)?
        .is_empty());
    let mut entry_map = Indices {
        type_base: linker.types.len(),
        functions: vec![2, 0, 3],
    };
    let bytes = linker.encode(&entry.wasm, &entry.imports, &mut entry_map, true)?;
    validate(&bytes)?;

    let mut targets = Vec::new();
    let mut segments = Vec::new();
    for section in Parser::new(0).parse_all(&bytes) {
        match section? {
            Payload::CodeSectionEntry(body) => {
                for op in body.get_operators_reader()? {
                    if let Operator::RefFunc { function_index } = op? {
                        targets.push(function_index);
                    }
                }
            }
            Payload::ElementSection(elements) => {
                for element in elements {
                    let element = element?;
                    let kind = match element.kind {
                        ElementKind::Passive => "passive",
                        ElementKind::Declared => "declared",
                        ElementKind::Active { .. } => bail!("unexpected active segment"),
                    };
                    let ElementItems::Functions(indices) = element.items else {
                        bail!("expected a function index segment");
                    };
                    segments.push((kind, indices.into_iter().collect::<Result<Vec<_>, _>>()?));
                }
            }
            _ => {}
        }
    }
    assert_eq!(targets, [1, 1]);
    assert_eq!(segments, [("passive", vec![0]), ("declared", vec![1])]);
    Ok(())
}

#[test]
fn binary_locations_follow_section_items_and_offset_instructions() -> Result<()> {
    // Test imported and defined tags separately. The offset expressions use
    // distinct operators so the flat and folded forms cannot mask each other.
    let raw = r#"(module
        (; λ 🌊 ;) (type $init (func))
        (import "env" "base" (global $base i64))
        (import "env" "signal" (tag $signal (type $init)))
        (memory $mem 1) (table $tab 1 funcref)
        (tag $local (type $init))
        (global $n i32 (i32.add (i32.const 40) (i32.const 2)))
        (func $boot (export "entry") (type $init) nop)
        (start $boot)
        (export "store" (memory $mem))
        (data $cold "a")
        (data (memory $mem) (offset i32.const 5 i32.const 2 i32.sub) "b")
        (elem $refs func $boot)
        (elem (table $tab) (i32.mul (i32.const 0) (i32.const 2)) func $boot))"#;
    let bytes = wat::parse_str(raw)?;
    wasmparser::validate(&bytes)?;
    let mut checked = 0;
    let mut check = |at, needle: &str| {
        let start = raw.find(needle).unwrap();
        assert_eq!(
            source::binary_location(raw, &bytes, at),
            Some(start),
            "{needle} at binary byte {at}"
        );
        checked += 1;
    };
    let third = |expr: wasmparser::ConstExpr<'_>| -> Result<usize> {
        Ok(expr
            .get_operators_reader()
            .into_iter_with_offsets()
            .nth(2)
            .context("missing arithmetic instruction")??
            .1)
    };
    for section in Parser::new(0).parse_all(&bytes) {
        match section? {
            Payload::TypeSection(s) => check(s.original_position(), "(type $init (func)"),
            Payload::ImportSection(s) => {
                let mut imports = s.into_iter_with_offsets();
                check(imports.next().unwrap()?.0, "i64");
                check(imports.next().unwrap()?.0, "(tag $signal");
            }
            Payload::MemorySection(s) => check(s.original_position(), "(memory $mem 1"),
            Payload::TableSection(s) => check(s.original_position(), "(table $tab 1"),
            Payload::TagSection(s) => {
                // The count byte only names a field when the tag limit is exceeded.
                assert_eq!(source::binary_location(raw, &bytes, s.range().start), None);
                check(s.original_position(), "(tag $local");
            }
            Payload::StartSection { range, .. } => check(range.start, "(start $boot"),
            Payload::GlobalSection(s) => {
                check(third(s.into_iter().next().unwrap()?.init_expr)?, "i32.add");
            }
            Payload::DataSection(s) => {
                for item in s.into_iter_with_offsets() {
                    let (at, data) = item?;
                    match data.kind {
                        wasmparser::DataKind::Passive => check(at, "(data $cold"),
                        wasmparser::DataKind::Active { offset_expr, .. } => {
                            check(third(offset_expr)?, "i32.sub")
                        }
                    }
                }
            }
            Payload::ElementSection(s) => {
                for item in s.into_iter_with_offsets() {
                    let (at, elem) = item?;
                    match elem.kind {
                        wasmparser::ElementKind::Passive => check(at, "(elem $refs"),
                        wasmparser::ElementKind::Active { offset_expr, .. } => {
                            check(third(offset_expr)?, "i32.mul")
                        }
                        wasmparser::ElementKind::Declared => {
                            panic!("unexpected declarative element")
                        }
                    }
                }
            }
            Payload::ExportSection(s) => {
                let mut exports = s.into_iter_with_offsets();
                check(exports.next().unwrap()?.0, r#"(export "entry""#);
                check(exports.next().unwrap()?.0, r#"(export "store""#);
            }
            Payload::CodeSectionEntry(body) => {
                check(body.get_operators_reader()?.original_position(), "nop")
            }
            _ => {}
        }
    }
    assert_eq!(checked, 15);
    assert_eq!(source::binary_location(raw, &bytes, 0), None);
    Ok(())
}

#[test]
fn reencoder_remaps_entry_tags_and_hints_without_declaring_entry_references() -> Result<()> {
    // Linking shifts both the tag signature and the hinted function by one.
    // The exported entry already declares its own ref.func.
    let library = wat::parse_str("(module (func (result i64) i64.const 0))")?;
    let entry = wat::parse_str(
        r#"(module
        (type $signal (func (param i32)))
        (tag $raised (type $signal))
        (func $f (export "f")
            ref.func $f drop i32.const 1
            (@metadata.code.branch_hint "\01") if
                i32.const 42 throw $raised
            end))"#,
    )?;
    let mut linker = Linker::default();
    let mut map = Indices {
        type_base: 0,
        functions: vec![0],
    };
    assert!(linker
        .encode(&library, &BTreeMap::new(), &mut map, false)?
        .is_empty());
    let mut map = Indices {
        type_base: linker.types.len(),
        functions: vec![1],
    };
    let bytes = linker.encode(&entry, &BTreeMap::new(), &mut map, true)?;
    validate_for_build(&bytes)?;
    assert!(validate(&bytes).unwrap_err().is::<crate::host::Rejection>());
    assert!(linker.library_references.is_empty());
    let mut tags = Vec::new();
    let mut hint = None;
    for section in Parser::new(0).parse_all(&bytes) {
        match section? {
            Payload::TagSection(items) => {
                for tag in items {
                    tags.push(tag?.func_type_idx);
                }
            }
            Payload::CustomSection(s) if s.name() == hints::NAME => {
                assert!(hint.replace(s.data()).is_none());
            }
            _ => {}
        }
    }
    assert_eq!(tags, [1]);
    // One hint on function 1, at byte 6 including the local vector count.
    assert_eq!(hint.context("missing entry hint")?, &[1, 1, 1, 6, 1, 1]);
    Ok(())
}

#[test]
fn code_section_prefixes_and_binary_text_have_no_instruction_site() -> Result<()> {
    let raw = "(module (func $f i32.const 42 drop))";
    let bytes = wat::parse_str(raw)?;
    let mut found = false;
    for section in Parser::new(0).parse_all(&bytes) {
        if let Payload::CodeSectionEntry(body) = section? {
            // The body size precedes the body. An immediate inside the body
            // has a function fallback, whereas the opcode has a token.
            let at = body.get_operators_reader()?.original_position();
            assert_eq!(
                source::binary_location(raw, &bytes, body.range().start - 1),
                None
            );
            assert_eq!(
                source::binary_location(raw, &bytes, at),
                raw.find("i32.const")
            );
            assert_eq!(
                source::binary_location(raw, &bytes, at + 1),
                raw.find("func")
            );
            use std::fmt::Write;
            let mut escaped = String::new();
            for byte in &bytes {
                write!(escaped, "\\{byte:02x}")?;
            }
            let binary = format!(r#"(module binary "{escaped}")"#);
            assert_eq!(wat::parse_str(&binary)?, bytes);
            assert_eq!(source::binary_location(&binary, &bytes, at), None);
            found = true;
        }
    }
    assert!(found);
    Ok(())
}

#[test]
fn code_sites_distinguish_inline_types_synthesized_signatures_and_bad_lanes() -> Result<()> {
    // Scan past a complete function with unrelated type uses before the
    // implicit try_table signature. Its type error precedes the code section.
    let prefix = r#"(module (table 1 funcref)
        (func block loop i32.const 0 if end end end
            i32.const 1 i32.const 0 call_indirect (param i32) (result i32) drop
            i32.const 1 i32.const 0 return_call_indirect (param i32))
        (func "#;
    for (body, bad, good) in [
        (
            "block (result (ref null (shared any))) unreachable end drop",
            "(ref null (shared any))",
            "i32",
        ),
        (
            "try_table (result v128 (ref null (shared any))) unreachable end drop drop",
            "(ref null (shared any))",
            "i32",
        ),
        (
            "v128.const i32x4 0 0 0 0 i32x4.extract_lane 4 drop",
            "4 drop",
            "3 drop",
        ),
    ] {
        let raw = format!("{prefix}{body}))");
        let bytes = wat::parse_str(&raw)?;
        let error = validate_for_build(&bytes).unwrap_err();
        let validator = error
            .downcast_ref::<ValidationError>()
            .context("expected validator error")?;
        let at = validator.offset;
        assert_eq!(
            source::binary_location(&raw, &bytes, at),
            raw.find(bad),
            "{raw}"
        );
        if body.starts_with("try_table") {
            // A stale spelling without the second result must not direct a
            // diagnostic to the first result or to an unrelated signature.
            let stale = raw.replace("v128 (ref null (shared any))", "v128");
            assert_eq!(source::binary_location(&stale, &bytes, at), None);
        }
        if bad == "4 drop" {
            assert_eq!(validator.message, "invalid lane index");
            // Preserve the public binary diagnostic separately from the
            // raw message and exact binary offset used for source mapping.
            assert_eq!(
                validator.to_string(),
                format!("invalid lane index (at offset 0x{at:x})")
            );
            // A decoding failure can only identify its own invalid immediate.
            assert_eq!(source::binary_location(&raw, &bytes, at - 1), None);
        }
        validate_for_build(&wat::parse_str(raw.replace(bad, good))?)?;
    }
    Ok(())
}

#[test]
fn table64_rejection_preserves_message_and_binary_location() -> Result<()> {
    for input in [
        "(module (table i64 1 funcref))",
        r#"(module (import "env" "wide" (table i64 1 funcref)))"#,
    ] {
        let bytes = wat::parse_str(input)?;
        let (_, expected) = memory_widths(&bytes)?;
        let expected = expected.context("expected table64 declaration offset")?;
        validate_for_build(&bytes)?;
        let denied = validate(&bytes).unwrap_err();
        assert_eq!(
            denied.downcast_ref::<crate::host::Rejection>().unwrap().0,
            "WebAssembly table64 is not supported by the Wasmtime runtime"
        );
        let error = validate_with_profile(&bytes, ExecutionProfile::Memory64).unwrap_err();
        let validator = error
            .downcast_ref::<ValidationError>()
            .context("expected validator error")?;
        assert_eq!(
            validator.message,
            "WebAssembly table64 remains unsupported by the memory64 operator"
        );
        assert_eq!(validator.offset, expected);
        assert_eq!(
            validator.to_string(),
            format!("{} (at offset 0x{expected:x})", validator.message)
        );
    }
    Ok(())
}

#[test]
fn raw_type_members_distinguish_functions_from_heap_types() -> Result<()> {
    let bytes = wat::parse_str(
        "(module (type (func (param i32))) (rec (type (struct)) (type (array i32))) (type (func (result i64))))",
    )?;
    validate_for_build(&bytes)?;
    for item in Parser::new(0).parse_all(&bytes) {
        if let Payload::TypeSection(reader) = item? {
            assert_eq!(reader.count(), 3);
            let layout = RawTypeLayout::decode(reader)?;
            assert_eq!(layout.members()?, 4);
            assert_eq!(layout.function(0)?.params(), &[wasmparser::ValType::I32]);
            assert_eq!(layout.function(3)?.results(), &[wasmparser::ValType::I64]);
            for index in [1, 2, 4, u32::MAX] {
                assert!(layout.function(index).is_err());
            }
            return Ok(());
        }
    }
    bail!("missing type section")
}

fn link_gc_fixture(entry: &str, library: &str) -> Result<Vec<u8>> {
    let files = BTreeMap::from([
        (PathBuf::from("main.watt"), entry),
        (PathBuf::from("lib.watt"), library),
    ]);
    let bytes = selected_gc_source("main.watt", &files)?;
    validate_for_build(&bytes)?;
    assert!(validate(&bytes).is_err());
    Ok(bytes)
}

fn run_linked_gc_fixture(bytes: &[u8]) -> Result<i32> {
    let mut config = crate::host::runtime_config();
    config
        .wasm_gc(true)
        .collector(wasmtime::Collector::DeferredReferenceCounting);
    let engine = wasmtime::Engine::new(&config)?;
    let module = wasmtime::Module::from_binary(&engine, bytes)?;
    assert!(module.imports().next().is_none());
    let mut store = wasmtime::Store::new(&engine, ());
    store.set_fuel(100_000)?;
    let instance = wasmtime::Instance::new(&mut store, &module, &[])?;
    Ok(instance
        .get_typed_func::<(), i32>(&mut store, "main")?
        .call(&mut store, ())?)
}

#[test]
fn recursive_groups_rebase_linked_signatures_and_metadata() -> Result<()> {
    use wasmparser::{CompositeInnerType, HeapType, Operator, StorageType, UnpackedIndex, ValType};
    let library = r#"(module
        (rec (type $node (struct (field (ref null $items)) (field i32)))
             (type $items (array (ref null $node))))
        (func (export "value") (result i32)
            ref.null $items i32.const 20 struct.new $node struct.get $node 1))"#;
    let entry = r#"(module
        (type $Base (sub (struct (field i32))))
        (rec (type $Box (sub $Base (struct (field i32) (field (ref null $Items)))))
             (type $Items (array (ref null $Box))))
        (type $Read (func (param (ref null $Box)) (result i32)))
        (import-source "lib.watt" "value" (func $value (result i32)))
        (func $read (type $Read) local.get 0 struct.get $Base 0)
        (func (export "main") (result i32)
            (ensures (i32.eq (local.get $result) (i32.const 42)))
            (test (args) (expect 42))
            (benchmark "answer" (args) (expect 42))
            call $value i32.const 22 ref.null $Items struct.new $Box call $read i32.add))"#;
    let bytes = link_gc_fixture(entry, library)?;
    assert_eq!(link_gc_fixture(entry, library)?, bytes);
    assert_eq!(run_linked_gc_fixture(&bytes)?, 42);

    // Library: two groups but three raw members. Entry: Base=3,
    // Box=4, Items=5, Read=6. Never emit a canonical ID or group ordinal.
    let mut groups = Vec::new();
    let mut allocations = Vec::new();
    for item in Parser::new(0).parse_all(&bytes) {
        match item? {
            Payload::TypeSection(reader) => {
                groups = reader.into_iter().collect::<Result<Vec<_>, _>>()?;
            }
            Payload::CodeSectionEntry(body) => {
                for op in body.get_operators_reader()? {
                    if let Operator::StructNew { struct_type_index } = op? {
                        allocations.push(struct_type_index);
                    }
                }
            }
            _ => {}
        }
    }
    assert_eq!(allocations, [0, 4]);
    assert!(groups[0].is_explicit_rec_group() && groups[3].is_explicit_rec_group());
    let mut members = groups[3].types();
    let subtype = members.next().unwrap();
    assert_eq!(
        subtype.supertype_idx.unwrap().unpack(),
        UnpackedIndex::Module(3)
    );
    let CompositeInnerType::Struct(node) = &subtype.composite_type.inner else {
        bail!("lost recursive struct");
    };
    let CompositeInnerType::Array(items) = &members.next().unwrap().composite_type.inner else {
        bail!("lost recursive array");
    };
    let reference = |storage| match storage {
        StorageType::Val(ValType::Ref(ty)) => ty.heap_type(),
        _ => panic!("missing reference"),
    };
    assert_eq!(
        reference(node.fields[1].element_type),
        HeapType::Concrete(UnpackedIndex::Module(5))
    );
    let boxed = HeapType::Concrete(UnpackedIndex::Module(4));
    assert_eq!(reference(items.0.element_type), boxed);
    let read = groups[4].types().next().unwrap().unwrap_func();
    assert_eq!(reference(StorageType::Val(read.params()[0])), boxed);
    let bounded = entry.replace("(test (args)", "(effects) (test (args)");
    let error = link_gc_fixture(&bounded, library).unwrap_err();
    assert!(
        format!("{error:#}").contains("GC_EFFECTS_UNSUPPORTED:"),
        "{error:#}"
    );
    Ok(())
}

#[test]
fn recursive_imports_require_matching_canonical_members() -> Result<()> {
    let library = r#"(module
        (rec (type $N (struct (field (ref null $A)) (field i32)))
             (type $A (array (ref null $N))))
        (func (export "make") (result (ref $N))
            ref.null $A i32.const 42 struct.new $N))"#;
    let entry = r#"(module
        (type $unused (func))
        (rec (type $Node (struct (field (ref null $Items)) (field i32)))
             (type $Items (array (ref null $Node))))
        (import-source "lib.watt" "make" (type $Make (func (result (ref $Node)))))
        (import-source "lib.watt" "make" (func $make (type $Make)))
        (func (export "main") (result i32) call $make struct.get $Node 1))"#;
    let bytes = link_gc_fixture(entry, library)?;
    assert_eq!(run_linked_gc_fixture(&bytes)?, 42);
    // Checking a type-only edge must emit neither code nor types.
    let runtime_only = entry.replace(
        r#"(import-source "lib.watt" "make" (type $Make (func (result (ref $Node)))))"#,
        "(type $Make (func (result (ref $Node))))",
    );
    assert_eq!(link_gc_fixture(&runtime_only, library)?, bytes);
    for text in [entry, runtime_only.as_str()] {
        // Align the raw indices but change the mutability of the field.
        // Both independently valid modules must now fail at the import.
        let mismatch = text
            .replace("(type $unused (func))", "")
            .replace("(field i32)", "(field (mut i32))");
        let error = link_gc_fixture(&mismatch, library).unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("incompatible signature"), "{message}");
        assert_eq!(message.contains("import-source type"), text == entry);
    }
    let combined = entry.replace("(func (export", "(memory i64 1) (func (export");
    let error = link_gc_fixture(&combined, library).unwrap_err();
    assert!(error.is::<ValidationError>(), "{error:#}");
    Ok(())
}

#[test]
fn recursive_function_imports_preserve_the_enclosing_group_identity() -> Result<()> {
    let library = r#"(module
        (rec (type $A (struct)) (type $F (func (result i32))))
        (func (export "value") (type $F) i32.const 42))"#;
    let entry = r#"(module
        (rec (type $A (struct)) (type $F (func (result i32))))
        (import-source "lib.watt" "value" (func $v (type $F)))
        (global $g (ref $F) (ref.func $v))
        (func (export "main") (result i32) global.get $g call_ref $F))"#;
    let bytes = link_gc_fixture(entry, library)?;
    assert_eq!(run_linked_gc_fixture(&bytes)?, 42);

    // In the first negative case only the sibling struct changes. In the
    // second the same ABI is declared outside that group. Reject both at
    // the source edge, before dropping or re-encoding an import.
    for (source, edge) in [
        (
            entry.replace("(struct)", "(struct (field i32))"),
            "import-source \"lib.watt\"",
        ),
        (
            r#"(module (import-source "lib.watt" "value" (type $F (func (result i32)))))"#
                .to_owned(),
            "import-source type \"lib.watt\"",
        ),
    ] {
        let error = link_gc_fixture(&source, library).unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains(edge), "{message}");
        assert_eq!(
            error.root_cause().to_string(),
            "incompatible signature for \"value\": different recursive type identity"
        );
    }
    Ok(())
}

#[cfg(target_os = "linux")]
struct GcProject(PathBuf);

#[cfg(target_os = "linux")]
impl GcProject {
    fn new() -> Result<Self> {
        use std::os::unix::fs::DirBuilderExt;

        let base = std::env::var_os("WATT_TEST_SCRATCH")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let id = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos();
        let dir = base
            .canonicalize()?
            .join(format!("watt-gc-{}-{id}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&dir)?;
        Ok(Self(dir))
    }
}

#[cfg(target_os = "linux")]
impl Drop for GcProject {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn gc_source_operator_compiles_only_confined_valid_graphs() -> Result<()> {
    let project = GcProject::new()?;
    let root = &project.0;
    fs::create_dir(root.join("app"))?;
    let entry = root.join("app/main.watt");
    let library = root.join("tree.wat");
    let raw = r#"(module
        ;; Strings, comments and identifiers are not (effects) declarations.
        (import-source "../tree.wat" "visit" (func $visit (param i32) (result i32)))
        (import-source "../tree.wat" "signed" (func $effects (param i32) (result i32)))
        (func (export "main") (export "assert") (result i32)
            i32.const 0 call $visit call $effects))"#;
    let tree = include_str!("../gc/tree.wat.txt");
    fs::write(&entry, raw)?;
    fs::write(&library, tree)?;
    let bytes = build_gc_source_in(root, &entry)?;
    assert_eq!(
        build_gc_source_in(root, Path::new("./app/main.watt"))?,
        bytes
    );
    validate_for_build(&bytes)?;
    assert_eq!(run_linked_gc_fixture(&bytes)?, 42);

    let invalid = tree.replace("(mut i32)", "i32");
    fs::write(&library, &invalid)?;
    let error = format!("{:#}", build_gc_source_in(root, &entry).unwrap_err());
    assert!(
        error.contains("struct field is immutable")
            && error.contains("tree.wat")
            && error.contains(&format!(
                "near byte {}",
                invalid.find("struct.set").unwrap()
            )),
        "{error}"
    );
    fs::write(&library, tree)?;
    fs::write(&entry, raw.replace("../tree.wat", "../../tree.wat"))?;
    let error = format!("{:#}", build_gc_source_in(root, &entry).unwrap_err());
    assert!(error.contains("source import outside project"), "{error}");
    assert!(build_gc_source_in(root, &root.parent().unwrap().join("tree.wat")).is_err());
    fs::write(&entry, raw)?;
    fs::rename(&library, root.join("other.wat"))?;
    std::os::unix::fs::symlink("other.wat", library)?;
    let error = format!("{:#}", build_gc_source_in(root, &entry).unwrap_err());
    assert!(
        error.contains("expected a regular source without links"),
        "{error}"
    );
    Ok(())
}

#[test]
fn gc_source_operator_rejects_contracts_and_unsupported_combinations() -> Result<()> {
    assert!(build_gc_source(Path::new("unsupported.wasm")).is_err());
    #[cfg(target_os = "linux")]
    {
        let project = GcProject::new()?;
        let root = &project.0;
        let entry = root.join("main.wat");
        for (text, reason) in [
            (
                r#"(module (import "wasi_snapshot_preview1" "proc_exit" (func (param i32))))"#,
                "import-free raw module",
            ),
            (
                "(module (memory i64 1) (func i32.const 42 ref.i31 drop))",
                "unsupported C0 feature",
            ),
            ("(module binary)", "requires text source"),
            ("(module (assert (i32.const 1)))", "GC_EFFECTS_UNSUPPORTED:"),
            (
                "(module (func (effects) i32.const 42 ref.i31 drop))",
                "GC_EFFECTS_UNSUPPORTED:",
            ),
            (
                "(module (func (param i32) (requires (local.get 0))))",
                "GC_EFFECTS_UNSUPPORTED:",
            ),
        ] {
            fs::write(&entry, text)?;
            let error = format!("{:#}", build_gc_source_in(root, &entry).unwrap_err());
            assert!(error.contains(reason), "{text}: {error}");
        }

        fs::write(
            &entry,
            r#"(module (import-source "lib.watt" "f" (type $F (func))))"#,
        )?;
        fs::write(
            root.join("lib.watt"),
            r#"(module (func (export "f") (effects)))"#,
        )?;
        let error = format!("{:#}", build_gc_source_in(root, &entry).unwrap_err());
        assert!(
            error.contains("lib.watt") && error.contains("GC_EFFECTS_UNSUPPORTED:"),
            "{error}"
        );
    }
    Ok(())
}
