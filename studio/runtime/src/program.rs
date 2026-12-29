//! One public program budget per fresh store. A submitted suite is guest
//! code too. The Worker's trusted commands and editor own separate stores.
use wasmi::{
    core::{LimiterError, ResourceLimiter},
    StoreLimits, StoreLimitsBuilder,
};

pub(super) struct ProgramLimits {
    other: StoreLimits,
    used: usize,
    budget: usize,
    before: Option<usize>,
}

impl ProgramLimits {
    pub fn new(budget: usize) -> Self {
        Self {
            other: StoreLimitsBuilder::new()
                .table_elements(4096)
                .instances(2)
                .tables(2)
                .build(),
            used: 0,
            budget,
            before: None,
        }
    }
}

impl ResourceLimiter for ProgramLimits {
    fn memory_growing(
        &mut self,
        current: usize,
        desired: usize,
        _maximum: Option<usize>,
    ) -> Result<bool, LimiterError> {
        // Wasmi validates the declared page maximum before this callback.
        // On wasm32 the byte version of a 65536-page maximum can truncate.
        // Charge actual allocations, never imports or re-exports of handles.
        self.before = None;
        let Some(delta) = desired.checked_sub(current) else {
            return Ok(false);
        };
        let Some(total) = self.used.checked_add(delta) else {
            return Ok(false);
        };
        if current > self.used || total > self.budget {
            return Ok(false);
        }
        // Growth is synchronous. Wasmi reports failure (including lack
        // of fuel) before the next request, with no callback on success.
        self.before = Some(self.used);
        self.used = total;
        Ok(true)
    }

    fn memory_grow_failed(&mut self, _error: &LimiterError) {
        if let Some(previous) = self.before.take() {
            self.used = previous;
        }
    }

    fn table_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> Result<bool, LimiterError> {
        self.other.table_growing(current, desired, maximum)
    }

    fn table_grow_failed(&mut self, error: &LimiterError) {
        self.other.table_grow_failed(error);
    }

    fn instances(&self) -> usize {
        self.other.instances()
    }

    fn tables(&self) -> usize {
        self.other.tables()
    }

    fn memories(&self) -> usize {
        self.other.memories()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wasmi::{Linker, Memory, MemoryType, Module, Store};

    const PAGE: usize = 1 << 16;

    #[test]
    fn aliased_imports_charge_only_allocations_and_growth() {
        let engine = crate::interpreter();
        // Direct bindings are a host-side test. Studio's public suite linker
        // still rejects memory imports, including legitimate target exports.
        let module = Module::new(
            &engine,
            wat::parse_str(
                r#"(module
                (import "state" "a" (memory $a 1))
                (import "state" "b" (memory $b 1))
                (func (export "grow") (result i32)
                    i32.const 1 memory.grow $b)
                (func (export "pages") (result i32) memory.size $a))"#,
            )
            .unwrap(),
        )
        .unwrap();
        for alias in [false, true] {
            let mut store = Store::new(&engine, ProgramLimits::new(2 * PAGE));
            store.limiter(|limits| limits);
            store.set_fuel(2_000_000).unwrap();
            let ty = MemoryType::new(1, None);
            let first = Memory::new(&mut store, ty).unwrap();
            let second = if alias {
                first
            } else {
                Memory::new(&mut store, ty).unwrap()
            };
            let mut linker = Linker::new(&engine);
            linker.define("state", "a", first).unwrap();
            linker.define("state", "b", second).unwrap();
            let instance = linker
                .instantiate(&mut store, &module)
                .unwrap()
                .ensure_no_start(&mut store)
                .unwrap();
            let grow = instance.get_typed_func::<(), i32>(&store, "grow").unwrap();
            let pages = instance.get_typed_func::<(), i32>(&store, "pages").unwrap();
            assert_eq!(store.data().used, if alias { PAGE } else { 2 * PAGE });
            assert_eq!(
                grow.call(&mut store, ()).unwrap(),
                if alias { 1 } else { -1 }
            );
            assert_eq!(
                pages.call(&mut store, ()).unwrap(),
                if alias { 2 } else { 1 }
            );
            assert_eq!(grow.call(&mut store, ()).unwrap(), -1);
            assert_eq!(store.data().used, 2 * PAGE);
        }
    }

    #[test]
    fn wasmi_releases_a_reservation_when_growth_runs_out_of_fuel() {
        // Wasmi approves memory growth before charging for zeroing the
        // new page. Exhaust that charge after a successful reservation.
        let engine = crate::interpreter();
        let mut store = Store::new(&engine, ProgramLimits::new(PAGE));
        store.limiter(|limits| limits);
        store.set_fuel(100).unwrap();
        let code = wat::parse_str(
            r#"(module (memory (export "m") 0 1)
            (func (export "grow") (result i32) i32.const 1 memory.grow))"#,
        )
        .unwrap();
        let module = Module::new(&engine, code).unwrap();
        let instance = Linker::new(&engine)
            .instantiate(&mut store, &module)
            .unwrap()
            .ensure_no_start(&mut store)
            .unwrap();
        let grow = instance.get_typed_func::<(), i32>(&store, "grow").unwrap();
        let memory = instance.get_memory(&store, "m").unwrap();
        assert_eq!(store.data().before, Some(0));
        let error = grow.call(&mut store, ()).unwrap_err();
        assert_eq!(error.as_trap_code(), Some(wasmi::core::TrapCode::OutOfFuel));
        assert_eq!(store.data().before, None);
        assert_eq!(memory.size(&store), 0);
        assert_eq!(store.data().used, 0);
        store.set_fuel(2_000_000).unwrap();
        assert_eq!(grow.call(&mut store, ()).unwrap(), 0);
        assert_eq!(memory.size(&store), 1);
        assert_eq!(store.data().used, PAGE);
        assert!(Memory::new(&mut store, MemoryType::new(1, None)).is_err());
        assert_eq!(store.data().used, PAGE);
    }

    #[test]
    fn failed_reservation_is_rolled_back_exactly_once() {
        let mut grant = ProgramLimits::new(2 * PAGE - 1);
        assert!(grant.memory_growing(0, PAGE, None).unwrap());
        assert!(!grant.memory_growing(0, PAGE, None).unwrap());
        assert_eq!(grant.used, PAGE);
        assert!(!grant.memory_growing(PAGE, 0, None).unwrap());
        assert!(!grant.memory_growing(0, usize::MAX, None).unwrap());
        assert!(!grant.memory_growing(PAGE + 1, PAGE + 2, None).unwrap());
        assert!(grant.memory_growing(0, PAGE - 1, None).unwrap());
        assert_eq!(grant.used, 2 * PAGE - 1);
        grant.memory_grow_failed(&LimiterError::OutOfFuel { required_fuel: 1 });
        grant.memory_grow_failed(&LimiterError::OutOfSystemMemory);
        assert_eq!(grant.used, PAGE);
        assert!(grant.memory_growing(PAGE, 2 * PAGE - 1, None).unwrap());
        assert_eq!(grant.used, 2 * PAGE - 1);
        grant.table_grow_failed(&LimiterError::OutOfSystemMemory);
        assert!(!grant.table_growing(0, 4097, None).unwrap());
        assert_eq!(grant.used, 2 * PAGE - 1);
    }
}
