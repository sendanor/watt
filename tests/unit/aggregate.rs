use super::StoreLimits;
use anyhow::Result;
use wasmtime::{ResourceLimiter, StoreLimitsBuilder};

const PAGE: usize = 65536;

#[test]
fn rollback_restores_only_the_failed_request_and_keeps_existing_limits() -> Result<()> {
    // Inject the failure callback directly. No real allocator exhaustion.
    let host = StoreLimitsBuilder::new()
        .instances(2)
        .memories(2)
        .tables(2)
        .memory_size(2 * PAGE)
        .table_elements(3)
        .build();
    let mut budget = StoreLimits::new(host, Some(3 * PAGE));
    assert_eq!(
        (budget.instances(), budget.memories(), budget.tables()),
        (2, 2, 2)
    );
    assert!(!budget.table_growing(0, 4, None)?);
    budget.table_grow_failed(wasmtime::Error::msg("allocation failed"))?;
    assert!(budget.memory_growing(0, PAGE, None)?);
    // Both requests would fit in the aggregate. Respect the module maximum
    // and an independently configured host ceiling.
    assert!(!budget.memory_growing(PAGE, 2 * PAGE, Some(PAGE))?);
    assert!(!budget.memory_growing(PAGE, 3 * PAGE, None)?);
    assert_eq!(budget.used, PAGE);
    assert!(budget.memory_growing(0, PAGE, None)?);
    assert!(budget.memory_growing(PAGE, 2 * PAGE, None)?);
    assert_eq!(budget.used, 3 * PAGE);
    budget.memory_grow_failed(wasmtime::Error::msg("allocation failed"))?;
    assert_eq!(budget.used, 2 * PAGE);
    assert!(budget
        .memory_grow_failed(wasmtime::Error::msg("duplicate callback"))
        .is_err());
    assert!(budget.memory_growing(PAGE, 2 * PAGE, None)?);
    assert_eq!(budget.used, 3 * PAGE);
    Ok(())
}

#[test]
fn byte_arithmetic_cannot_wrap_or_refund_an_unobserved_allocation() -> Result<()> {
    // Only callback arguments approach the host address limit.
    let mut budget = StoreLimits::new(wasmtime::StoreLimits::default(), Some(usize::MAX));
    assert!(!budget.memory_growing(PAGE, 2 * PAGE, None)?);
    assert!(budget.memory_growing(0, PAGE, None)?);
    assert!(!budget.memory_growing(PAGE, 0, None)?);
    assert!(!budget.memory_growing(0, usize::MAX - PAGE + 1, None)?);
    assert_eq!(budget.used, PAGE);
    assert!(budget.memory_growing(0, usize::MAX - PAGE, None)?);
    assert_eq!(budget.used, usize::MAX);
    Ok(())
}

#[test]
fn unset_budget_delegates_to_the_engine_without_an_undo_record() -> Result<()> {
    let mut limits = StoreLimits::new(wasmtime::StoreLimits::default(), None);
    assert!(limits.memory_growing(0, PAGE, None)?);
    limits.memory_grow_failed(wasmtime::Error::msg("allocation failed"))?;
    assert_eq!(limits.used, 0);
    assert!(!limits.memory_growing(PAGE, PAGE * 2, Some(PAGE))?);
    Ok(())
}

#[test]
fn only_the_embedded_measurement_driver_uses_the_scratch_grant() -> Result<()> {
    // Switching the byte grant around instantiation requires all scratch
    // storage to be allocated before any measured call can begin.
    use wasmparser::{Operator, Parser, Payload};
    let bytes = wat::parse_str(include_str!("../../bootstrap/measure.watt"))?;
    let mut pages = Vec::new();
    for payload in Parser::new(0).parse_all(&bytes) {
        match payload? {
            Payload::ImportSection(imports) => assert_eq!(imports.count(), 0),
            Payload::MemorySection(memories) => {
                for memory in memories {
                    pages.push(memory?.initial);
                }
            }
            Payload::CodeSectionEntry(body) => {
                for op in body.get_operators_reader()? {
                    assert!(!matches!(op?, Operator::MemoryGrow { .. }));
                }
            }
            _ => {}
        }
    }
    assert_eq!(pages, [62]);
    let engine = super::engine()?;
    let mut store = wasmtime::Store::new(
        &engine,
        StoreLimits::new(wasmtime::StoreLimits::default(), Some(PAGE)),
    );
    store.limiter(|limits| limits);
    store.set_fuel(1_000_000)?;
    let memory = wasmtime::MemoryType::new(1, None);
    wasmtime::Memory::new(&mut store, memory.clone())?;
    super::MeasurementDriver::new(&engine)?.instantiate(&mut store)?;
    assert_eq!(store.data().used, PAGE);
    assert!(wasmtime::Memory::new(&mut store, memory).is_err());
    Ok(())
}

// WATT-065 reference only: leave every production and Studio engine gate
// unchanged. This test opts into memory64 on a separate, fuel-enabled engine
// to prove the existing aggregate byte limiter on small real allocations.
fn memory64_reference_engine() -> Result<wasmtime::Engine> {
    let mut config = super::runtime_config();
    config.wasm_features(wasmtime::WasmFeatures::MEMORY64, true);
    Ok(wasmtime::Engine::new(&config)?)
}

fn reference_store(
    engine: &wasmtime::Engine,
    bytes: usize,
) -> Result<wasmtime::Store<StoreLimits>> {
    let mut store = wasmtime::Store::new(
        engine,
        StoreLimits::new(StoreLimitsBuilder::new().build(), Some(bytes)),
    );
    store.limiter(|limits| limits);
    store.set_fuel(1_000_000)?;
    Ok(store)
}

#[test]
fn memory64_reference_keeps_wide_addresses_and_memory32_control_under_byte_grants() -> Result<()> {
    use wasmtime::{Instance, Module, Trap};
    let source = include_str!("../memory64/access.wat.txt");
    let bytes = wat::parse_str(source).expect("fixed memory64 access reference");
    // Build validation now admits memory64, but that does not authorize
    // the ordinary runtime. Retain the raw engine denial independently.
    crate::compiler::validate_for_build(&bytes)?;
    let rejection = crate::compiler::validate(&bytes).unwrap_err();
    assert!(rejection.is::<crate::host::Rejection>());
    assert_eq!(
        rejection.to_string(),
        "WebAssembly memory64 is not supported by the Wasmtime runtime"
    );
    assert!(Module::from_binary(&super::engine()?, &bytes).is_err());
    let engine = memory64_reference_engine()?;
    let reference = Module::from_binary(&engine, &bytes)?;
    let scalar = Module::from_binary(
        &engine,
        &wat::parse_str(include_str!("../multi-memory/scalar.wat.txt"))?,
    )?;
    let mut control = reference_store(&engine, 2 * PAGE)?;
    let scalar = Instance::new(&mut control, &scalar, &[])?;
    assert_eq!(
        scalar
            .get_typed_func::<(), i32>(&mut control, "main")?
            .call(&mut control, ())?,
        42
    );
    let expected = scalar
        .get_memory(&mut control, "bytes")
        .expect("scalar bytes")
        .data(&control)
        .to_vec();
    assert_eq!(expected.len(), PAGE);
    assert_eq!(control.data().used, PAGE);
    let mut store = reference_store(&engine, 2 * PAGE)?;
    let wide = Instance::new(&mut store, &reference, &[])?;
    let memory = wide.get_memory(&mut store, "bytes").expect("wide bytes");
    assert_eq!(
        wide.get_typed_func::<(), i32>(&mut store, "main")?
            .call(&mut store, ())?,
        42
    );
    assert_eq!(memory.data(&store), expected.as_slice());
    let pages = wide.get_typed_func::<(), i64>(&mut store, "pages")?;
    let grow = wide.get_typed_func::<i64, i64>(&mut store, "grow")?;
    let edge = wide.get_typed_func::<i64, ()>(&mut store, "edge")?;
    let far = wide.get_typed_func::<(), ()>(&mut store, "far")?;
    assert_eq!(pages.call(&mut store, ())?, 1);
    assert_eq!(grow.call(&mut store, 0)?, 1);
    for address in [65534, 1i64 << 32, -1] {
        let error = edge
            .call(&mut store, address)
            .expect_err("wide address must trap");
        assert_eq!(error.downcast_ref::<Trap>(), Some(&Trap::MemoryOutOfBounds));
        assert_eq!(memory.data(&store), expected.as_slice());
    }
    let error = far
        .call(&mut store, ())
        .expect_err("wide immediate must not truncate");
    assert_eq!(error.downcast_ref::<Trap>(), Some(&Trap::MemoryOutOfBounds));
    assert_eq!(memory.data(&store), expected.as_slice());
    assert_eq!(grow.call(&mut store, 1)?, 1);
    assert_eq!(pages.call(&mut store, ())?, 2);
    assert_eq!(store.data().used, 2 * PAGE);
    let mut grown = expected;
    grown.resize(2 * PAGE, 0);
    assert_eq!(memory.data(&store), grown.as_slice());
    edge.call(&mut store, 65534)?;
    grown[PAGE - 1..PAGE + 1].copy_from_slice(&0x1234u16.to_le_bytes());
    assert_eq!(memory.data(&store), grown.as_slice());
    assert_eq!(grow.call(&mut store, 1)?, -1);
    assert_eq!(memory.data(&store), grown.as_slice());
    assert_eq!(store.data().used, 2 * PAGE);
    Ok(())
}

#[test]
fn memory64_reference_mixed_memories_charge_one_grant_and_preserve_failed_growth() -> Result<()> {
    use wasmtime::{Instance, Module, Trap};
    let engine = memory64_reference_engine()?;
    let bytes = wat::parse_str(include_str!("../memory64/mixed.wat.txt"))?;
    let target = Module::from_binary(&engine, &bytes)?;
    let mut too_small = reference_store(&engine, PAGE)?;
    assert!(Instance::new(&mut too_small, &target, &[]).is_err());
    for (grant, result, sizes) in [
        (3 * PAGE, (1i32, -1i64), (2i32, 1i64)),
        (4 * PAGE, (1, 1), (2, 2)),
    ] {
        let mut store = reference_store(&engine, grant)?;
        let instance = Instance::new(&mut store, &target, &[])?;
        let small = instance
            .get_memory(&mut store, "small")
            .expect("small memory");
        let wide = instance
            .get_memory(&mut store, "wide")
            .expect("wide memory");
        let pages = instance.get_typed_func::<(), (i32, i64)>(&mut store, "pages")?;
        let grow = instance.get_typed_func::<(), (i32, i64)>(&mut store, "grow")?;
        assert_eq!(pages.call(&mut store, ())?, (1, 1));
        assert_eq!(store.data().used, 2 * PAGE);
        assert_eq!(
            instance
                .get_typed_func::<(), i32>(&mut store, "main")?
                .call(&mut store, ())?,
            42
        );
        instance
            .get_typed_func::<(), ()>(&mut store, "patch")?
            .call(&mut store, ())?;
        let mut expected_small = vec![0; PAGE];
        let mut expected_wide = vec![0; PAGE];
        expected_small[5] = 17;
        expected_small[10] = 25;
        expected_wide[5] = 25;
        expected_wide[10] = 17;
        expected_wide[12..18].copy_from_slice(&[170, 187, 170, 187, 7, 7]);
        for name in ["badSource", "badDestination"] {
            let error = instance
                .get_typed_func::<(), ()>(&mut store, name)?
                .call(&mut store, ())
                .expect_err("wide copy must trap");
            assert_eq!(error.downcast_ref::<Trap>(), Some(&Trap::MemoryOutOfBounds));
            assert_eq!(small.data(&store), expected_small.as_slice());
            assert_eq!(wide.data(&store), expected_wide.as_slice());
        }
        assert_eq!(grow.call(&mut store, ())?, result);
        assert_eq!(pages.call(&mut store, ())?, sizes);
        assert_eq!(store.data().used, grant);
        expected_small.resize(sizes.0 as usize * PAGE, 0);
        expected_wide.resize(sizes.1 as usize * PAGE, 0);
        assert_eq!(small.data(&store), expected_small.as_slice());
        assert_eq!(wide.data(&store), expected_wide.as_slice());
        assert_eq!(grow.call(&mut store, ())?, (-1, -1));
        assert_eq!(pages.call(&mut store, ())?, sizes);
        assert_eq!(store.data().used, grant);
        assert_eq!(small.data(&store), expected_small.as_slice());
        assert_eq!(wide.data(&store), expected_wide.as_slice());
    }
    Ok(())
}

#[test]
fn memory64_reference_rejects_width_mismatches_and_overflowing_limits_without_allocating(
) -> Result<()> {
    use wasmparser::{Validator, WasmFeatures};
    let profile = WasmFeatures::WASM2 | WasmFeatures::MULTI_MEMORY | WasmFeatures::MEMORY64;
    let engine = memory64_reference_engine()?;
    let invalid = include_str!("../memory64/invalid.txt");
    let mut cases = 0;
    for source in invalid
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with(";;"))
    {
        cases += 1;
        if let Ok(bytes) = wat::parse_str(source) {
            assert!(
                Validator::new_with_features(profile)
                    .validate_all(&bytes)
                    .is_err(),
                "{source}"
            );
            assert!(
                wasmtime::Module::from_binary(&engine, &bytes).is_err(),
                "{source}"
            );
        }
    }
    assert_eq!(cases, 13);
    // The full core ceiling is a validation-only declaration. Do not
    // instantiate or require an engine to reserve this address space.
    let ceiling = wat::parse_str("(module (memory i64 0 281474976710656))")?;
    Validator::new_with_features(profile).validate_all(&ceiling)?;
    Ok(())
}

#[test]
fn memory64_operator_grant_uses_host_representability_without_widening_ordinary() -> Result<()> {
    use crate::compiler::{validate_with_profile, ExecutionProfile::Memory64};
    let bytes = wat::parse_str(include_str!("../memory64/access.wat.txt"))?;
    assert_eq!(super::run_with_profile(&bytes, "main", Memory64)?, 42);
    let error = super::run(&bytes, "main").unwrap_err();
    assert!(error.is::<super::Rejection>());
    assert!(error.to_string().contains("memory64 is not supported"));

    // A present, empty import section conveys no authority. The WAT
    // encoder normally omits this section altogether.
    let empty_imports = b"\0asm\x01\0\0\0\x02\x01\0\x05\x03\x01\x04\x01";
    validate_with_profile(empty_imports, Memory64)?;
    for (source, reason) in [
        (
            "(module (memory 1))",
            "requires a 64-bit memory declaration",
        ),
        (
            "(module (memory i64 1) (table i64 1 funcref))",
            "table64 remains unsupported",
        ),
        (
            r#"(module (import "device" "read" (func)) (memory i64 1))"#,
            "requires a closed module without imports",
        ),
        (
            "(module (memory i64 1) (func i32.const 0 i32.load drop))",
            "invalid WebAssembly or unsupported memory64 operator feature",
        ),
    ] {
        let bytes = wat::parse_str(source)?;
        let error = validate_with_profile(&bytes, Memory64).unwrap_err();
        assert!(error.to_string().contains(reason), "{source}: {error:#}");
    }

    // The build fallback retries a wide module under the broader build
    // validator. It must still reject a narrow address in wide memory.
    let wrong = wat::parse_str("(module (memory i64 1) (func i32.const 0 i32.load drop))")?;
    let rejected = crate::compiler::validate_for_build(&wrong).unwrap_err();
    let diagnostic = format!("{rejected:#}");
    assert!(
        diagnostic.contains("type mismatch") && diagnostic.contains("expected i64"),
        "{diagnostic}"
    );
    assert!(
        !diagnostic.contains("memory64 must be enabled"),
        "{diagnostic}"
    );

    // An explicitly selected exception engine never gains wide addresses
    // from the ordinary build fallback. Preserve the original feature error.
    let error =
        validate_with_profile(&bytes, crate::compiler::ExecutionProfile::Exceptions).unwrap_err();
    let reason = format!("{error:#}");
    assert!(
        reason.contains("memory64") && !reason.contains("requires a closed module"),
        "{reason}"
    );

    assert_eq!(super::memory_grant_width(PAGE as u64, false)?, PAGE);
    assert_eq!(super::memory_grant_width(PAGE as u64, true)?, PAGE);
    let beyond = (1u64 << 32) + 1;
    assert!(super::memory_grant_width(beyond, false).is_err());
    if let Ok(expected) = usize::try_from(beyond) {
        assert_eq!(super::memory_grant_width(beyond, true)?, expected);
    } else {
        assert!(super::memory_grant_width(beyond, true).is_err());
    }
    Ok(())
}
