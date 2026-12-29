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
