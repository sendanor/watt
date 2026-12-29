// Trusted, deterministic fixtures only. Measure hot typed calls, including
// the result check. Compilation, instantiation, fuel setup and I/O are untimed.
extern crate wasmtime;

use std::time::Instant;
use wasmtime::{
    Config, Engine, Instance, Module, OptLevel, Store, StoreLimits, StoreLimitsBuilder, TypedFunc,
    WasmFeatures as Features,
};

fn engine() -> Engine {
    // Match WATT's deterministic pure engine in src/host.rs and host/cache.rs.
    let base =
        Features::WASM2 | Features::TAIL_CALL | Features::EXTENDED_CONST | Features::MULTI_MEMORY;
    let allowed =
        (base - Features::RELAXED_SIMD - Features::EXCEPTIONS) | Features::FUNCTION_REFERENCES;
    let mut config = Config::new();
    config
        .wasm_features(Features::all() - allowed, false)
        .wasm_features(allowed, true)
        .wasm_branch_hinting(false)
        .consume_fuel(true)
        .epoch_interruption(false)
        .cranelift_opt_level(OptLevel::Speed);
    Engine::new(&config).expect("initialize WATT deterministic engine")
}

struct Arm {
    store: Store<StoreLimits>,
    main: TypedFunc<(), i32>,
    expected: i32,
    fuel: u64,
}

impl Arm {
    fn new(engine: &Engine, path: &str, expected: i32, fuel: u64) -> Self {
        let bytes = std::fs::read(path).expect("read input module");
        let module = Module::from_binary(engine, &bytes).expect("compile input module");
        assert_eq!(module.imports().len(), 0, "module must be closed");
        let limits = StoreLimitsBuilder::new().instances(2).tables(2).build();
        let mut store = Store::new(engine, limits);
        store.limiter(|limits| limits);
        store.set_fuel(fuel).expect("set initial fuel");
        let instance = Instance::new(&mut store, &module, &[]).expect("instantiate input module");
        let main = instance
            .get_typed_func::<(), i32>(&mut store, "main")
            .expect("expected main() -> i32");
        Self {
            store,
            main,
            expected,
            fuel,
        }
    }

    fn batch(&mut self, calls: u64) -> u128 {
        // Fuel metering stays on. Set the aggregate budget once per batch.
        self.store
            .set_fuel(self.fuel.saturating_mul(calls))
            .expect("set batch fuel");
        let start = Instant::now();
        for _ in 0..calls {
            let actual = self.main.call(&mut self.store, ()).expect("main trapped");
            assert_eq!(actual, self.expected, "incorrect main result");
        }
        start.elapsed().as_nanos()
    }
}

fn calibrate(off: &mut Arm, auto: &mut Arm) -> u64 {
    // Use the slower arm to choose one shared count. A multi-millisecond
    // pilot avoids extrapolating from a single timer tick on small kernels.
    const TARGET: u128 = 35_000_000;
    let mut calls = 1u64;
    loop {
        let ns = off.batch(calls).max(auto.batch(calls));
        if ns >= 5_000_000 {
            return ((u128::from(calls) * TARGET + ns / 2) / ns).max(1) as u64;
        }
        calls = calls.checked_mul(2).expect("calibration count overflow");
    }
}

fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    assert_eq!(
        args.len(),
        4,
        "usage: paired-wasmtime OFF.wasm AUTO.wasm I32EXPECTED PAIRS"
    );
    let expected = args[2].parse::<i32>().expect("expected i32 result");
    let pairs = args[3].parse::<usize>().expect("expected pair count");
    assert!(pairs >= 12, "at least 12 paired samples required");
    let fuel = std::env::var("WATT_RUN_FUEL").map_or(1_000_000, |value| {
        value.parse::<u64>().expect("invalid WATT_RUN_FUEL")
    });
    let engine = engine();
    let mut off = Arm::new(&engine, &args[0], expected, fuel);
    let mut auto = Arm::new(&engine, &args[1], expected, fuel);
    for _ in 0..3 {
        off.batch(1);
        auto.batch(1);
    }
    let calls = calibrate(&mut off, &mut auto);
    let mut samples = Vec::new();
    for pair in 1..=pairs {
        let (first, off_ns, auto_ns) = if pair % 2 == 1 {
            let off_ns = off.batch(calls);
            ("off", off_ns, auto.batch(calls))
        } else {
            let auto_ns = auto.batch(calls);
            ("auto", off.batch(calls), auto_ns)
        };
        samples.push((pair, first, off_ns, auto_ns));
    }
    for (pair, first, off_ns, auto_ns) in samples {
        println!(
            r#"{{"pair":{pair},"first":"{first}","calls":{calls},"off_ns":{off_ns},"auto_ns":{auto_ns}}}"#
        );
    }
}
