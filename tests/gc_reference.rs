//! WATT-067 external reference. No WATT compiler or runtime flags are changed.
use std::process::Command;
use wasmparser::{Validator, WasmFeatures};

const INVALID_GC: [(&str, &str); 4] = [
        ("(module (type $S (struct (field i32))) (func i64.const 42 struct.new $S drop))",
         "type mismatch"),
        ("(module (type $S (struct (field i32))) (func (param (ref $S)) local.get 0 i32.const 1 struct.set $S 0))",
         "struct field is immutable"),
        ("(module (type $A (array i32)) (func (param (ref $A)) local.get 0 i32.const 0 i32.const 1 array.set $A))",
         "array is immutable"),
        ("(module (type $A (array (ref i31))) (func ref.null i31 array.new_fixed $A 1 drop))",
         "type mismatch"),
];

#[test]
fn gc_tree_and_rejections_match_v8() -> anyhow::Result<()> {
    // Change only GC between validators. Neither profile belongs to a WATT host.
    let base = WasmFeatures::WASM2 | WasmFeatures::FUNCTION_REFERENCES;
    let gc = base | WasmFeatures::GC;
    let scalar = wat::parse_str(r#"(module (func (export "main") (result i32) i32.const 42))"#)?;
    Validator::new_with_features(WasmFeatures::WASM1).validate_all(&scalar)?;
    let tree = wat::parse_str(include_str!("gc/tree.wat.txt"))?;
    let Err(error) = Validator::new_with_features(base).validate_all(&tree) else {
        panic!("accepted a recursive group without GC");
    };
    assert!(error.message().contains("rec group"), "{error}");
    Validator::new_with_features(gc).validate_all(&tree)?;

    // These must assemble. A syntax error is never a successful rejection.
    let mut invalid = Vec::new();
    for (source, reason) in INVALID_GC {
        let bytes = wat::parse_str(source)?;
        let Err(error) = Validator::new_with_features(gc).validate_all(&bytes) else {
            panic!("accepted {source}");
        };
        assert!(error.message().contains(reason), "{source}: {error}");
        invalid.push(bytes);
    }

    // Give V8 the exact byte arrays already checked by wasmparser.
    let output = Command::new("node")
        .arg("tests/gc/reference.mjs")
        .arg(serde_json::to_string(&(scalar, tree, invalid))?)
        .env_remove("NODE_OPTIONS")
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, b"PASS GC reference\n");
    Ok(())
}

// A separate raw Wasmtime reference, not the WATT runtime profile. The
// stock feature set stays identical to host::runtime_config on this pin.
fn native_config(gc: bool) -> wasmtime::Config {
    use wasmtime::{Collector, WasmFeatures as Features};
    let mut allowed = Features::WASM2
        | Features::TAIL_CALL
        | Features::EXTENDED_CONST
        | Features::MULTI_MEMORY
        | Features::FUNCTION_REFERENCES;
    if gc {
        allowed |= Features::GC;
    }
    let mut config = wasmtime::Config::new();
    config
        .wasm_features(Features::all() - allowed, false)
        .wasm_features(allowed, true)
        .wasm_branch_hinting(false)
        .consume_fuel(true);
    if gc {
        // Pin the only collector enabled by this repository's Wasmtime
        // dependency, not Wasmtime's evolving automatic selection.
        config
            .collector(Collector::DeferredReferenceCounting)
            .gc_heap_initial_size(0);
    }
    config
}

#[test]
fn native_raw_gc_matches_the_existing_reference_without_changing_stock() -> anyhow::Result<()> {
    use wasmtime::{Engine, Instance, Module, Store, Trap};
    let scalar = wat::parse_str(r#"(module (func (export "main") (result i32) i32.const 42))"#)?;
    let tree = wat::parse_str(include_str!("gc/tree.wat.txt"))?;
    let stock = Engine::new(&native_config(false))?;
    let gc = Engine::new(&native_config(true))?;
    assert!(Module::from_binary(&stock, &tree).is_err());
    for engine in [&stock, &gc] {
        let scalar = Module::from_binary(engine, &scalar)?;
        let mut store = Store::new(engine, ());
        store.set_fuel(1_000_000)?;
        assert_eq!(store.gc_heap_capacity(), 0);
        let instance = Instance::new(&mut store, &scalar, &[])?;
        assert_eq!(
            instance
                .get_typed_func::<(), i32>(&mut store, "main")?
                .call(&mut store, ())?,
            42
        );
        assert_eq!(store.gc_heap_capacity(), 0);
    }
    for (source, _) in INVALID_GC {
        let bytes = wat::parse_str(source)?;
        assert!(
            Module::validate(&gc, &bytes).is_err(),
            "accepted invalid GC source: {source}"
        );
    }
    let module = Module::from_binary(&gc, &tree)?;
    let mut store = Store::new(&gc, ());
    store.set_fuel(1_000_000)?;
    let instance = Instance::new(&mut store, &module, &[])?;
    let visit = instance.get_typed_func::<i32, i32>(&mut store, "visit")?;
    let nullable = instance.get_typed_func::<(), i32>(&mut store, "nullable")?;
    let wrong = instance.get_typed_func::<(), i32>(&mut store, "wrong_type")?;
    let signed = instance.get_typed_func::<i32, i32>(&mut store, "signed")?;
    let unsigned = instance.get_typed_func::<i32, i32>(&mut store, "unsigned")?;
    assert_eq!(visit.call(&mut store, 0)?, 42);
    assert_eq!(nullable.call(&mut store, ())?, 1);
    assert_eq!(
        wrong
            .call(&mut store, ())
            .unwrap_err()
            .downcast_ref::<Trap>(),
        Some(&Trap::CastFailure)
    );
    assert_eq!(
        visit
            .call(&mut store, 1)
            .unwrap_err()
            .downcast_ref::<Trap>(),
        Some(&Trap::CastFailure)
    );
    for index in [2, -1] {
        assert_eq!(
            visit
                .call(&mut store, index)
                .unwrap_err()
                .downcast_ref::<Trap>(),
            Some(&Trap::ArrayOutOfBounds)
        );
    }
    assert_eq!(visit.call(&mut store, 0)?, 42);
    for (input, s, u) in [
        (0x8000002au32 as i32, 42, 42),
        (0x40000000, -1073741824, 1073741824),
        (-1, -1, 2147483647),
    ] {
        assert_eq!(signed.call(&mut store, input)?, s);
        assert_eq!(unsigned.call(&mut store, input)?, u);
    }
    assert!(store.gc_heap_capacity() > 0);
    // Dropping one store must not make the next store's heap or roots live.
    drop(store);
    let mut fresh = Store::new(&gc, ());
    fresh.set_fuel(1_000_000)?;
    assert_eq!(fresh.gc_heap_capacity(), 0);
    let new_instance = Instance::new(&mut fresh, &module, &[])?;
    assert_eq!(
        new_instance
            .get_typed_func::<i32, i32>(&mut fresh, "visit")?
            .call(&mut fresh, 0)?,
        42
    );
    Ok(())
}

// Test-local recording limiter. Wasmtime's GC heap uses the same allocation
// hooks as linear memory. This is a proof of the pinned raw engine boundary,
// not a claim that WATT's production Aggregate has already accepted GC.
struct MemoryBudget {
    limit: usize,
    used: usize,
    before: Option<usize>,
    denied: usize,
    seen: Vec<(usize, usize)>,
}
impl wasmtime::ResourceLimiter for MemoryBudget {
    fn memory_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        self.before = None;
        self.seen.push((current, desired));
        let next = desired
            .checked_sub(current)
            .and_then(|delta| self.used.checked_add(delta));
        if current > self.used
            || maximum.is_some_and(|max| desired > max)
            || next.is_none_or(|n| n > self.limit)
        {
            self.denied += 1;
            return Ok(false);
        }
        self.before = Some(self.used);
        self.used = next.expect("checked growth");
        Ok(true)
    }
    fn memory_grow_failed(&mut self, _error: wasmtime::Error) -> wasmtime::Result<()> {
        self.used = self.before.take().expect("growth was reserved");
        Ok(())
    }
    fn table_growing(
        &mut self,
        _current: usize,
        _desired: usize,
        _maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        Ok(false)
    }
}

#[test]
fn native_raw_gc_heap_growth_shares_the_linear_memory_budget() -> anyhow::Result<()> {
    use wasmtime::{Engine, Instance, Module, Store};
    const PAGE: usize = 65536;
    let engine = Engine::new(&native_config(true))?;
    let bytes = wat::parse_str(
        r#"(module
        (type $A (array i32))
        (memory 1)
        (func (export "allocate") (param i32) (result i32)
          local.get 0 array.new_default $A array.len)
        (func (export "grow") (result i32) i32.const 1 memory.grow))"#,
    )?;
    let module = Module::from_binary(&engine, &bytes)?;
    let mut store = Store::new(
        &engine,
        MemoryBudget {
            limit: 2 * PAGE,
            used: 0,
            before: None,
            denied: 0,
            seen: Vec::new(),
        },
    );
    store.limiter(|budget| budget);
    store.set_fuel(1_000_000)?;
    assert_eq!(store.gc_heap_capacity(), 0);
    let instance = Instance::new(&mut store, &module, &[])?;
    let allocate = instance.get_typed_func::<i32, i32>(&mut store, "allocate")?;
    let grow = instance.get_typed_func::<(), i32>(&mut store, "grow")?;
    assert_eq!(allocate.call(&mut store, 32)?, 32);
    let heap = store.gc_heap_capacity();
    assert_eq!(heap, PAGE);
    assert_eq!(store.data().used, PAGE + heap);
    assert!(
        store
            .data()
            .seen
            .iter()
            .filter(|&&(current, desired)| current == 0 && desired == PAGE)
            .count()
            >= 2
    );
    // An ordinary memory.grow must not reuse bytes already used by the GC heap.
    let before = store.data().denied;
    assert_eq!(grow.call(&mut store, ())?, -1);
    assert!(store.data().denied > before);
    assert_eq!(store.data().used, 2 * PAGE);
    // Conversely a large GC allocation must not escape the same budget.
    let before = store.data().denied;
    assert!(allocate.call(&mut store, 65536).is_err());
    assert!(
        store.data().denied > before,
        "allocation did not reach the limiter"
    );
    assert_eq!(store.gc_heap_capacity(), heap);
    assert_eq!(store.data().used, 2 * PAGE);
    // No claim that DRC collects cycles: only the acyclic array fixture is
    // reclaimed here, and all objects die when the store is dropped.
    store.gc(None)?;
    assert_eq!(allocate.call(&mut store, 32)?, 32);
    assert_eq!(store.data().used, 2 * PAGE);
    Ok(())
}
