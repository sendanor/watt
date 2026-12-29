//! Reuse validated code within a host thread. Stores, instances, WASI handles,
//! capabilities, budgets and mutable guest state always belong to one run.
use super::{validate, Config, Engine, Module, Result};
use std::cell::RefCell;
use std::collections::VecDeque;
use wasmtime::OptLevel;

#[cfg(all(feature = "test-jit-cache", target_os = "linux", debug_assertions))]
#[path = "test_jit_cache.rs"]
mod test_jit_cache;

const MAX_MODULES: usize = 16;
const MAX_BYTES: usize = 32 << 20;

// A command can launch a child synchronously. Release each cache borrow
// before running Wasm, resolving imports or calling back into the host.
thread_local! {
    static PURE: RefCell<Option<Engine>> = const { RefCell::new(None) };
    static COMMAND: RefCell<Option<Engine>> = const { RefCell::new(None) };
    static BUNDLED: RefCell<Option<Engine>> = const { RefCell::new(None) };
    static TEST: RefCell<Option<Engine>> = const { RefCell::new(None) };
    #[cfg(all(feature = "test-jit-cache", target_os = "linux", debug_assertions))]
    static IMAGE_COMMAND: RefCell<Option<Engine>> = const { RefCell::new(None) };
    #[cfg(all(feature = "test-jit-cache", target_os = "linux", debug_assertions))]
    static IMAGE_BUNDLED: RefCell<Option<Engine>> = const { RefCell::new(None) };
    static CODE: RefCell<Cache> = const { RefCell::new(Cache::new()) };
}

pub(super) fn engine(timed: bool) -> Result<Engine> {
    let slot = if timed { &COMMAND } else { &PURE };
    engine_for(slot, timed, OptLevel::Speed)
}

// TODO WATT-056 Measure repeated bundled compilation and verify fresh guest state on every launch.
pub(super) fn bundled_engine() -> Result<Engine> {
    // The CLI usually runs a bundled tool once. Avoid optimizing its native
    // code for longer execution, while keeping fuel and deadlines enabled.
    engine_for(&BUNDLED, true, OptLevel::None)
}

pub(super) fn test_engine() -> Result<Engine> {
    // Fresh development tests spend most of their time compiling the suite
    // and target. Keep the existing fuel and instance limits, while leaving
    // run, benchmark and profile on their own engine configurations.
    engine_for(&TEST, false, OptLevel::None)
}

// Only the explicit, image-only development experiment can load a
// run-owned cache. Host filesystem commands and ordinary engines retain
// their original uncached configuration.
pub(super) fn image_engine(bundled: bool, _allow_cache: bool) -> Result<Engine> {
    #[cfg(all(feature = "test-jit-cache", target_os = "linux", debug_assertions))]
    if std::env::var_os("WATT_TEST_JIT_CACHE_DIR").is_some()
        || std::env::var_os("WATT_TEST_JIT_CACHE_TOKEN").is_some()
    {
        // Reject a granted outer image command before it can launch an
        // otherwise ungranted child that would opt into this cache.
        anyhow::ensure!(
            _allow_cache,
            "test JIT cache experiment cannot combine with host grants"
        );
        let (slot, opt) = if bundled {
            (&IMAGE_BUNDLED, OptLevel::None)
        } else {
            (&IMAGE_COMMAND, OptLevel::Speed)
        };
        return engine_with(slot, true, opt, test_jit_cache::configure);
    }
    if bundled {
        bundled_engine()
    } else {
        engine(true)
    }
}

fn engine_for(
    slot: &'static std::thread::LocalKey<RefCell<Option<Engine>>>,
    timed: bool,
    opt: OptLevel,
) -> Result<Engine> {
    engine_with(slot, timed, opt, |_| Ok(()))
}

fn engine_with(
    slot: &'static std::thread::LocalKey<RefCell<Option<Engine>>>,
    timed: bool,
    opt: OptLevel,
    configure: impl FnOnce(&mut Config) -> Result<()>,
) -> Result<Engine> {
    slot.with_borrow_mut(|saved| {
        if let Some(engine) = saved {
            return Ok(engine.clone());
        }
        let mut config = Config::new();
        config
            .wasm_multi_memory(true)
            .wasm_reference_types(true)
            .wasm_function_references(false)
            .wasm_gc(false)
            .wasm_simd(true)
            .wasm_relaxed_simd(false)
            .consume_fuel(true)
            .epoch_interruption(timed)
            .cranelift_opt_level(opt);
        configure(&mut config)?;
        let engine = Engine::new(&config)?;
        *saved = Some(engine.clone());
        Ok(engine)
    })
}

struct Entry {
    bytes: Box<[u8]>,
    module: Module,
    size: usize,
}

struct Cache {
    recent: VecDeque<Entry>,
    bytes: usize,
}

impl Cache {
    const fn new() -> Self {
        Self {
            recent: VecDeque::new(),
            bytes: 0,
        }
    }

    fn lookup(&mut self, engine: &Engine, bytes: &[u8]) -> Option<Module> {
        // Exact bytes catch overwrites, even at the same path and length.
        // Modules compiled with different engine settings cannot be mixed.
        let index = self.recent.iter().position(|entry| {
            Engine::same(engine, entry.module.engine()) && entry.bytes.as_ref() == bytes
        })?;
        let hit = self.recent.remove(index)?;
        let module = hit.module.clone();
        self.recent.push_front(hit);
        Some(module)
    }

    fn insert(&mut self, bytes: &[u8], module: &Module, budget: usize) {
        let image = module.image_range();
        let size = bytes
            .len()
            .saturating_add(image.end as usize - image.start as usize);
        if size > budget {
            return;
        }
        while self.recent.len() >= MAX_MODULES || self.bytes > budget - size {
            // size fits on its own, so eviction stops at or before empty.
            self.bytes -= self.recent.pop_back().expect("nonempty module cache").size;
        }
        self.recent.push_front(Entry {
            bytes: bytes.into(),
            module: module.clone(),
            size,
        });
        self.bytes += size;
    }
}

pub(super) fn load(engine: &Engine, bytes: &[u8]) -> Result<Module> {
    if let Some(module) = CODE.with_borrow_mut(|cache| cache.lookup(engine, bytes)) {
        return Ok(module);
    }
    validate(bytes)?;
    let module = Module::from_binary(engine, bytes)?;
    CODE.with_borrow_mut(|cache| cache.insert(bytes, &module, MAX_BYTES));
    Ok(module)
}

#[cfg(test)]
#[path = "../../tests/unit/cache.rs"]
mod tests;
