//! Standalone native Wasmi diagnostic. Do not add a production policy switch
//! or a Cargo test target. Link the exact reviewed Wasmi rlib on the host.
//! This is not a measurement of the staged Wasm/JavaScript Worker.
#![forbid(unsafe_code)]
#[path = "../../studio/runtime/src/program.rs"]
mod program;

use program::ProgramLimits;
use std::error::Error;
use std::sync::{Arc, Mutex};
use std::time::Instant;
use wasmi::{
    core::{LimiterError, ResourceLimiter},
    Config, Engine, Linker, Module, Store, StoreLimitsBuilder,
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

struct Workload {
    calls: usize,
    grant: usize,
    copy_bytes: u64,
    fill_bytes: u64,
    grow_pages: u64,
    expected: fn(usize) -> i32,
}
fn workload(name: &str) -> Result<Workload> {
    Ok(match name {
        // The original native audit fixtures and expected results.
        "copy" => Workload {
            calls: 100,
            grant: 131072,
            copy_bytes: 200,
            fill_bytes: 0,
            grow_pages: 0,
            expected: |_| 42,
        },
        "append" => Workload {
            calls: 100,
            grant: 6684672,
            copy_bytes: 65536 * 100,
            fill_bytes: 65536 * 100,
            grow_pages: 100,
            expected: |i| (i + 1) as i32,
        },
        "sum" => Workload {
            calls: 4,
            grant: 327680,
            copy_bytes: 0,
            fill_bytes: 0,
            grow_pages: 4,
            expected: |_| 1784293664,
        },
        _ => return Err("unknown workload".into()),
    })
}

// Only the separate --observe arm wraps callbacks. Timed runs keep the
// native limiter objects unchanged. Requests are not allocator callbacks.
#[derive(Default)]
struct Counts {
    memory_requests: u64,
    zero_current_requests: u64,
    requested_bytes: u128,
    approved: u64,
    denied: u64,
    errors: u64,
    memory_failed: u64,
    table_requests: u64,
    table_failed: u64,
}

struct Observed<T> {
    inner: T,
    counts: Arc<Mutex<Counts>>,
}
impl<T: ResourceLimiter> ResourceLimiter for Observed<T> {
    fn memory_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> std::result::Result<bool, LimiterError> {
        let result = self.inner.memory_growing(current, desired, maximum);
        let mut c = self.counts.lock().unwrap();
        c.memory_requests += 1;
        c.zero_current_requests += u64::from(current == 0);
        c.requested_bytes += desired.saturating_sub(current) as u128;
        match &result {
            Ok(true) => c.approved += 1,
            Ok(false) => c.denied += 1,
            Err(_) => c.errors += 1,
        }
        result
    }
    fn memory_grow_failed(&mut self, error: &LimiterError) {
        self.counts.lock().unwrap().memory_failed += 1;
        self.inner.memory_grow_failed(error);
    }
    fn table_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> std::result::Result<bool, LimiterError> {
        self.counts.lock().unwrap().table_requests += 1;
        self.inner.table_growing(current, desired, maximum)
    }
    fn table_grow_failed(&mut self, error: &LimiterError) {
        self.counts.lock().unwrap().table_failed += 1;
        self.inner.table_grow_failed(error);
    }
    fn instances(&self) -> usize {
        self.inner.instances()
    }
    fn tables(&self) -> usize {
        self.inner.tables()
    }
    fn memories(&self) -> usize {
        self.inner.memories()
    }
}

struct Observation {
    instantiate_ns: u128,
    calls_ns: u128,
    fuel_before: u64,
    fuel_after: u64,
    results: Vec<i32>,
}

fn measure<T: ResourceLimiter + 'static>(
    engine: &Engine,
    module: &Module,
    limits: T,
    fuel: u64,
    workload: &Workload,
) -> Result<Observation> {
    let instantiate = Instant::now();
    let mut store = Store::new(engine, limits);
    store.limiter(|s| s);
    store.set_fuel(fuel)?;
    let instance = Linker::new(engine)
        .instantiate(&mut store, module)?
        .ensure_no_start(&mut store)?;
    let main = instance.get_typed_func::<(), i32>(&store, "main")?;
    let instantiate_ns = instantiate.elapsed().as_nanos();
    let fuel_before = store.get_fuel()?;
    let mut results = Vec::with_capacity(workload.calls);
    let elapsed = Instant::now();
    for _ in 0..workload.calls {
        results.push(main.call(&mut store, ())?);
    }
    let calls_ns = elapsed.elapsed().as_nanos();
    let fuel_after = store.get_fuel()?;
    for (i, &actual) in results.iter().enumerate() {
        if actual != (workload.expected)(i) {
            return Err(format!("wrong result at call {}: {actual}", i + 1).into());
        }
    }
    Ok(Observation {
        instantiate_ns,
        calls_ns,
        fuel_before,
        fuel_after,
        results,
    })
}

fn run<T: ResourceLimiter + 'static>(
    engine: &Engine,
    module: &Module,
    limits: T,
    fuel: u64,
    workload: &Workload,
    counts: Option<Arc<Mutex<Counts>>>,
) -> Result<Observation> {
    match counts {
        Some(counts) => measure(
            engine,
            module,
            Observed {
                inner: limits,
                counts,
            },
            fuel,
            workload,
        ),
        None => measure(engine, module, limits, fuel, workload),
    }
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let (mode, name, input, fuel, observe) = match args.as_slice() {
        [mode, name, input, fuel] => (mode, name, input, fuel, false),
        [mode, name, input, fuel, flag] if flag == "--observe" => (mode, name, input, fuel, true),
        _ => {
            return Err(
                "usage: diagnostic off|on copy|append|sum INPUT.wasm FUEL [--observe]".into(),
            )
        }
    };
    let counts = observe.then(|| Arc::new(Mutex::new(Counts::default())));
    let workload = workload(name)?;
    let fuel: u64 = fuel.parse()?;
    if fuel == 0 || !matches!(mode.as_str(), "off" | "on") {
        return Err("invalid measurement mode or fuel".into());
    }
    // Same enabled features as Studio's interpreter, on the native host.
    let mut config = Config::default();
    config
        .consume_fuel(true)
        .wasm_simd(true)
        .wasm_relaxed_simd(false);
    let bytes = std::fs::read(input)?;
    let compilation = Instant::now();
    let engine = Engine::new(&config);
    let module = Module::new(&engine, bytes.as_slice())?;
    let compile_ns = compilation.elapsed().as_nanos();
    let observation = if mode == "on" {
        run(
            &engine,
            &module,
            ProgramLimits::new(workload.grant),
            fuel,
            &workload,
            counts.clone(),
        )?
    } else {
        // Keep the exact non-byte limits from the production ProgramLimits.
        // This is the isolated no-additional-aggregate-byte-accounting arm.
        let baseline = StoreLimitsBuilder::new()
            .table_elements(4096)
            .instances(2)
            .tables(2)
            .build();
        run(&engine, &module, baseline, fuel, &workload, counts.clone())?
    };
    // These guest copy/fill/growth counts describe the known fixture, not
    // observed physical allocations or copies performed by the host.
    let callbacks = counts.map_or_else(|| "null".to_owned(), |counts| {
        let c = counts.lock().unwrap();
        format!("{{\"memory_requests\":{},\"zero_current_requests\":{},\"requested_bytes\":{},\"approved\":{},\"denied\":{},\"errors\":{},\"memory_failed\":{},\"table_requests\":{},\"table_failed\":{}}}",
            c.memory_requests, c.zero_current_requests, c.requested_bytes, c.approved,
            c.denied, c.errors, c.memory_failed, c.table_requests, c.table_failed)
    });
    println!(
        "{{\"mode\":\"{mode}\",\"workload\":\"{name}\",\"fuel\":{fuel},\"grant_reference_bytes\":{},\"compile_ns\":{compile_ns},\"instantiate_ns\":{},\"calls_ns\":{},\"fuel_before_calls\":{},\"fuel_after_calls\":{},\"results\":{:?},\"expected_guest_copy_bytes\":{},\"expected_guest_fill_bytes\":{},\"expected_guest_grow_pages\":{},\"limiter_callbacks\":{callbacks},\"host_allocations\":null,\"physical_copied_bytes\":null}}",
        workload.grant,
        observation.instantiate_ns,
        observation.calls_ns,
        observation.fuel_before,
        observation.fuel_after,
        observation.results,
        workload.copy_bytes,
        workload.fill_bytes,
        workload.grow_pages,
    );
    Ok(())
}
