//! WATT-067: isolated native GC operator groundwork, compiled only in tests.
//!
//! The public operator grant is deliberately not wired until the shared C0/C1
//! typed-reference mapping and this profile's independent gates are accepted.
//! No ordinary module cache, guest child, WASI, filesystem or other host grant.
use super::{entry_point, pure_store, runtime_config, StoreLimits};
use anyhow::{ensure, Context, Result};
use wasmtime::{Collector, Engine, Instance, Module, Store};

// Keep the binary validator independent of the engine, just as the ordinary
// host does. This selected profile adds typed references and GC ONLY to the
// exact stock baseline. Other optional profiles must not compose implicitly.
fn validate(bytes: &[u8]) -> Result<()> {
    use wasmparser::{Validator, WasmFeatures as F};
    let allowed = (F::WASM2
        | F::TAIL_CALL
        | F::EXTENDED_CONST
        | F::MULTI_MEMORY
        | F::FUNCTION_REFERENCES
        | F::GC)
        - F::RELAXED_SIMD
        - F::EXCEPTIONS;
    Validator::new_with_features(allowed)
        .validate_all(bytes)
        .map_err(|error| {
            anyhow::anyhow!(
                "invalid WebAssembly or unsupported GC feature: {}",
                crate::output::single_line(&error.to_string())
            )
        })?;
    Ok(())
}

fn prepare(bytes: &[u8]) -> Result<(Engine, Module)> {
    // Reject malformed or unapproved proposals before creating an engine.
    validate(bytes)?;
    let mut config = runtime_config();
    config
        .wasm_function_references(true)
        .wasm_gc(true)
        .collector(Collector::DeferredReferenceCounting)
        .gc_heap_initial_size(0);
    // No implicit GC-specific cap. The existing aggregate limiter observes
    // both linear memory and GC heap capacity on the same store. DRC cannot
    // reclaim cycles; every run owns a fresh store and drops all roots when
    // it ends. An explicit byte grant must not be bypassed by a cyclic graph.
    let engine = Engine::new(&config)?;
    let module = Module::from_binary(&engine, bytes)?;
    ensure!(
        module.imports().next().is_none(),
        "GC operator requires an import-free raw module"
    );
    Ok((engine, module))
}

/// Test-only pure operator grant consumer. The only host ABI is () -> i32.
pub(super) fn run(bytes: &[u8], name: &str) -> Result<i32> {
    let (engine, module) = prepare(bytes)?;
    // A module start function may trap or consume the entire fuel grant.
    // Reject a missing or non-scalar entry before it can run.
    ensure!(
        matches!(module.get_export(name), Some(wasmtime::ExternType::Func(f))
            if f.params().len() == 0 && f.results().len() == 1
                && matches!(f.results().next(), Some(wasmtime::ValType::I32))),
        super::Rejection("GC operator requires a () -> i32 function export".into())
    );
    let (mut store, fuel) = pure_store(&engine, "WATT_RUN_FUEL")?;
    let instance = Instance::new(&mut store, &module, &[]).map_err(fuel.on_error())?;
    scalar(&instance, &mut store, name).map_err(fuel.on_error())
}

fn scalar(instance: &Instance, store: &mut Store<StoreLimits>, name: &str) -> Result<i32> {
    entry_point(instance, store, name)?
        .call(store, ())
        .map_err(anyhow::Error::from)
        .context("execution failed")
}

#[cfg(test)]
mod tests {
    use super::*;
    use wasmtime::{StoreLimitsBuilder, Trap};

    const PAGE: usize = 65536;

    fn store(engine: &Engine, grant: Option<usize>, fuel: u64) -> Result<Store<StoreLimits>> {
        let limits = StoreLimits::new(
            StoreLimitsBuilder::new().instances(2).tables(2).build(),
            grant,
        );
        let mut store = Store::new(engine, limits);
        store.limiter(|limits| limits);
        store.set_fuel(fuel)?;
        Ok(store)
    }

    #[test]
    fn gc_operator_raw_scalar_boundary_and_proposal_gates() -> Result<()> {
        let bytes = wat::parse_str(
            r#"(module
            (type $S (struct (field i32)))
            (func (export "main") (result i32) i32.const 42 struct.new $S struct.get $S 0)
            (func (export "ref") (result (ref i31)) i32.const 42 ref.i31))"#,
        )?;
        assert_eq!(run(&bytes, "main")?, 42);
        assert_eq!(run(&bytes, "main")?, 42);
        assert!(super::super::run(&bytes, "main").is_err());
        assert!(
            run(&bytes, "ref").is_err(),
            "GC reference escaped the scalar host boundary"
        );
        assert!(run(&bytes, "missing").is_err());
        for source in [
            "(module (memory i64 1))",
            "(module (memory 1 1 shared))",
            "(module (tag (param i32)))",
            "(module (func (export \"main\") (result i32) v128.const i32x4 42 0 0 0 v128.const i32x4 0x03020100 0 0 0 i8x16.relaxed_swizzle i32x4.extract_lane 0))",
        ] {
            let raw = wat::parse_str(source)?;
            assert!(validate(&raw).is_err(), "accepted unrelated proposal: {source}");
        }
        let imported = wat::parse_str(
            r#"(module (import "host" "f" (func $f)) (func (export "main") (result i32) call $f i32.const 42))"#,
        )?;
        validate(&imported)?;
        let Err(error) = prepare(&imported) else {
            panic!("accepted a host import in the pure GC profile");
        };
        assert!(error.to_string().contains("import-free"));
        Ok(())
    }

    #[test]
    fn gc_operator_actual_aggregate_accounts_both_heaps_and_unset_grant() -> Result<()> {
        let bytes = wat::parse_str(
            r#"(module
            (type $A (array i32))
            (memory 1)
            (func (export "allocate") (param i32) (result i32) local.get 0 array.new_default $A array.len)
            (func (export "grow") (result i32) i32.const 1 memory.grow))"#,
        )?;
        let (engine, module) = prepare(&bytes)?;
        let mut limited = store(&engine, Some(2 * PAGE), 1_000_000)?;
        assert_eq!(limited.gc_heap_capacity(), 0);
        let instance = Instance::new(&mut limited, &module, &[])?;
        let allocate = instance.get_typed_func::<i32, i32>(&mut limited, "allocate")?;
        let grow = instance.get_typed_func::<(), i32>(&mut limited, "grow")?;
        assert_eq!(allocate.call(&mut limited, 32)?, 32);
        assert_eq!(limited.gc_heap_capacity(), PAGE);
        assert_eq!(limited.data().used, 2 * PAGE);
        assert_eq!(grow.call(&mut limited, ())?, -1);
        assert!(allocate.call(&mut limited, 65536).is_err());
        assert_eq!(limited.gc_heap_capacity(), PAGE);
        assert_eq!(limited.data().used, 2 * PAGE);
        limited.gc(None)?;
        assert_eq!(allocate.call(&mut limited, 32)?, 32);
        assert_eq!(limited.data().used, 2 * PAGE);
        drop(limited);
        // An unset grant delegates to the engine: no new artificial budget
        // for GC or linear capacity, and no aggregate bookkeeping writes.
        let mut unlimited = store(&engine, None, 1_000_000)?;
        assert_eq!(unlimited.gc_heap_capacity(), 0);
        let instance = Instance::new(&mut unlimited, &module, &[])?;
        let allocate = instance.get_typed_func::<i32, i32>(&mut unlimited, "allocate")?;
        let grow = instance.get_typed_func::<(), i32>(&mut unlimited, "grow")?;
        assert_eq!(allocate.call(&mut unlimited, 65536)?, 65536);
        assert_eq!(grow.call(&mut unlimited, ())?, 1);
        assert!(unlimited.gc_heap_capacity() > PAGE);
        assert_eq!(unlimited.data().used, 0);
        Ok(())
    }

    #[test]
    fn gc_operator_cycles_stay_bounded_and_store_drop_resets_capacity() -> Result<()> {
        let bytes = wat::parse_str(
            r#"(module
          (rec
            (type $Node (struct (field $self (mut (ref null $Node))) (field $payload (ref $A))))
            (type $A (array i32)))
          (func (export "cycle") (param i32) (result i32)
            (local $node (ref null $Node))
            ref.null $Node local.get 0 array.new_default $A struct.new $Node
            local.tee $node local.get $node struct.set $Node $self i32.const 1))"#,
        )?;
        let (engine, module) = prepare(&bytes)?;
        let mut limited = store(&engine, Some(2 * PAGE), 1_000_000)?;
        let instance = Instance::new(&mut limited, &module, &[])?;
        let cycle = instance.get_typed_func::<i32, i32>(&mut limited, "cycle")?;
        assert_eq!(cycle.call(&mut limited, 8000)?, 1);
        let mut denied = false;
        for _ in 0..8 {
            match cycle.call(&mut limited, 8000) {
                Ok(value) => assert_eq!(value, 1),
                Err(error) => {
                    assert_ne!(error.downcast_ref::<Trap>(), Some(&Trap::OutOfFuel));
                    denied = true;
                    break;
                }
            }
        }
        assert!(denied, "cyclic allocation escaped the explicit budget");
        assert!(limited.gc_heap_capacity() <= 2 * PAGE);
        assert!(limited.get_fuel()? > 0);
        assert_eq!(limited.data().used, limited.gc_heap_capacity());
        // DRC cannot collect cyclic graphs; do not promise reclamation. The
        // next call in this store remains subject to its same capacity grant.
        limited.gc(None)?;
        assert!(cycle.call(&mut limited, 8000).is_err());
        assert_eq!(limited.data().used, limited.gc_heap_capacity());
        drop(limited);
        let mut fresh = store(&engine, Some(2 * PAGE), 1_000_000)?;
        assert_eq!(fresh.gc_heap_capacity(), 0);
        assert_eq!(fresh.data().used, 0);
        let instance = Instance::new(&mut fresh, &module, &[])?;
        assert_eq!(
            instance
                .get_typed_func::<i32, i32>(&mut fresh, "cycle")?
                .call(&mut fresh, 8000)?,
            1
        );
        Ok(())
    }

    #[test]
    fn gc_operator_allocation_loop_uses_existing_fuel() -> Result<()> {
        let bytes = wat::parse_str(
            r#"(module
          (type $A (array i32))
          (func (export "main") (result i32)
            (loop $again i32.const 1 array.new_default $A drop br $again) unreachable))"#,
        )?;
        let (engine, module) = prepare(&bytes)?;
        let mut limited = store(&engine, None, 1000)?;
        let instance = Instance::new(&mut limited, &module, &[])?;
        let error = scalar(&instance, &mut limited, "main").unwrap_err();
        assert_eq!(error.downcast_ref::<Trap>(), Some(&Trap::OutOfFuel));
        Ok(())
    }
}
