//! WATT-063 and WATT-070. Exercise the pinned engine in isolation, without
//! enabling new imports or multiple memories in either production host.
#[path = "multi-memory/accounting/aggregate.rs"]
mod aggregate;

use aggregate::Aggregate;
use anyhow::{anyhow, Context, Result};
use wasmtime::{Engine, Instance, Memory, MemoryType, Module, ResourceLimiter, StoreLimitsBuilder};

const PAGE: usize = 65536;
const ALIASES: &str = include_str!("multi-memory/accounting/aliases.wat.txt");
const GROW: &str = include_str!("multi-memory/accounting/profile-grow.wat.txt");

fn limits() -> StoreLimitsBuilder {
    StoreLimitsBuilder::new().instances(2).memories(2).tables(2)
}

#[test]
fn import_and_export_names_never_charge_an_allocation_twice() -> Result<()> {
    let engine = Engine::default();
    let module = Module::from_binary(&engine, &wat::parse_str(ALIASES)?)?;
    for alias in [true, false] {
        let mut store = Aggregate::store(&engine, limits().build(), 2 * PAGE);
        let left = Memory::new(&mut store, MemoryType::new(1, Some(2)))?;
        let right = if alias {
            left
        } else {
            Memory::new(&mut store, MemoryType::new(1, Some(2)))?
        };
        let initial = if alias { PAGE } else { 2 * PAGE };
        assert_eq!(store.data().used(), initial);
        let instance = Instance::new(&mut store, &module, &[left.into(), right.into()])?;
        let again = instance
            .get_memory(&mut store, "again")
            .context("missing alias")?;
        let write = instance.get_typed_func::<(), i32>(&mut store, "write")?;
        let grow = instance.get_typed_func::<i32, i32>(&mut store, "growRight")?;
        assert_eq!(write.call(&mut store, ())?, if alias { 42 } else { 17 });
        assert_eq!(grow.call(&mut store, 0)?, 1);
        assert_eq!(grow.call(&mut store, 2)?, -1);
        assert_eq!(store.data().used(), initial);

        // The same declared maximum permits one more page in either case.
        // Only sharing the initial allocation leaves room in this grant.
        assert_eq!(grow.call(&mut store, 1)?, if alias { 1 } else { -1 });
        assert_eq!(store.data().used(), 2 * PAGE);
        assert_eq!(again.size(&store), if alias { 2 } else { 1 });
        assert_eq!(again.data(&store)[5], 42);
        assert_eq!(left.size(&store), again.size(&store));
        assert_eq!(left.data(&store)[5], if alias { 42 } else { 17 });
    }
    Ok(())
}

#[test]
fn initial_minima_and_growth_share_one_grant_separate_from_the_driver() -> Result<()> {
    let engine = Engine::default();
    let module = Module::from_binary(&engine, &wat::parse_str(GROW)?)?;
    let mut short = Aggregate::store(&engine, limits().build(), 2 * PAGE - 1);
    let failure = Instance::new(&mut short, &module, &[]).unwrap_err();
    assert!(
        format!("{failure:#}").contains("exceeds memory limits"),
        "{failure:#}"
    );
    assert_eq!(short.data().used(), PAGE);
    drop(short);

    // Both roles run the same code. The host chooses each store's budget.
    let mut program = Aggregate::store(&engine, limits().build(), 3 * PAGE - 1);
    let mut driver = Aggregate::store(&engine, limits().build(), 3 * PAGE);
    let target = Instance::new(&mut program, &module, &[])?;
    let harness = Instance::new(&mut driver, &module, &[])?;
    let program_grow = target.get_typed_func::<(), i32>(&mut program, "main")?;
    let driver_grow = harness.get_typed_func::<(), i32>(&mut driver, "main")?;
    assert_eq!(program.data().used(), 2 * PAGE);
    assert_eq!(driver.data().used(), 2 * PAGE);
    assert_eq!(program_grow.call(&mut program, ())?, -1);
    assert_eq!(driver_grow.call(&mut driver, ())?, 1);
    assert_eq!(driver_grow.call(&mut driver, ())?, -1);
    assert_eq!(program_grow.call(&mut program, ())?, -1);
    assert_eq!(program.data().used(), 2 * PAGE);
    assert_eq!(driver.data().used(), 3 * PAGE);
    Ok(())
}

#[test]
fn rollback_restores_only_the_failed_request_and_keeps_existing_limits() -> Result<()> {
    // Inject the failure callback directly. No real allocator exhaustion.
    let engine = Engine::default();
    let host = limits().memory_size(2 * PAGE).table_elements(3).build();
    let mut store = Aggregate::store(&engine, host, 3 * PAGE);
    let budget = store.data_mut();
    assert_eq!(
        (budget.instances(), budget.memories(), budget.tables()),
        (2, 2, 2)
    );
    assert!(!budget.table_growing(0, 4, None)?);
    assert!(budget.memory_growing(0, PAGE, None)?);
    // Both requests would fit in the aggregate. Respect the module maximum
    // and an independently configured host ceiling.
    assert!(!budget.memory_growing(PAGE, 2 * PAGE, Some(PAGE))?);
    assert!(!budget.memory_growing(PAGE, 3 * PAGE, None)?);
    assert_eq!(budget.used(), PAGE);
    assert!(budget.memory_growing(0, PAGE, None)?);
    assert!(budget.memory_growing(PAGE, 2 * PAGE, None)?);
    assert_eq!(budget.used(), 3 * PAGE);
    budget.memory_grow_failed(anyhow!("allocation failed"))?;
    assert_eq!(budget.used(), 2 * PAGE);
    assert!(budget
        .memory_grow_failed(anyhow!("duplicate callback"))
        .is_err());
    assert!(budget.memory_growing(PAGE, 2 * PAGE, None)?);
    assert_eq!(budget.used(), 3 * PAGE);
    Ok(())
}

#[test]
fn byte_arithmetic_cannot_wrap_or_refund_an_unobserved_allocation() -> Result<()> {
    // Only callback arguments approach the host address limit.
    let engine = Engine::default();
    let mut store = Aggregate::store(&engine, limits().build(), usize::MAX);
    let budget = store.data_mut();
    assert!(!budget.memory_growing(PAGE, 2 * PAGE, None)?);
    assert!(budget.memory_growing(0, PAGE, None)?);
    assert!(!budget.memory_growing(PAGE, 0, None)?);
    assert!(!budget.memory_growing(0, usize::MAX - PAGE + 1, None)?);
    assert_eq!(budget.used(), PAGE);
    assert!(budget.memory_growing(0, usize::MAX - PAGE, None)?);
    assert_eq!(budget.used(), usize::MAX);
    Ok(())
}
