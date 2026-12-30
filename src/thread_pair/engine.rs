//! The explicitly selected child owns one distinct, fixed shared allocation.
//! A memory declaration cannot create workers; the operator supplies both
//! entry names. Never instantiate through the ordinary WATT engine.
use anyhow::{bail, ensure, Context, Result};
use std::sync::{mpsc, Arc, Barrier};
use std::thread;
use std::time::Duration;
use wasmparser::{DataKind, Parser, Payload, TypeRef, Validator, WasmFeatures};
use wasmtime::{
    Config, Engine, Instance, MemoryType, Module, SharedMemory, Store, StoreLimitsBuilder,
};

const PAGE: u64 = 65_536;
pub const SETTINGS: &[&str] = &[
    "WATT_MEMORY_BYTES",
    "WATT_TABLE_ELEMENTS",
    "WATT_RUN_FUEL",
    "WATT_TEST_FUEL",
    "WATT_COMMAND_FUEL",
    "WATT_COMMAND_TIMEOUT_MS",
];

#[derive(Clone, Copy)]
pub struct Grants {
    pub memory: Option<u64>,
    pub fuel: u64,
    pub timeout: Duration,
}

impl Grants {
    pub fn read() -> Result<Self> {
        fn setting(key: &str) -> Result<Option<u64>> {
            let Some(value) = std::env::var_os(key) else {
                return Ok(None);
            };
            let n = value
                .to_str()
                .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|s| s.parse::<u64>().ok())
                .filter(|n| *n > 0)
                .with_context(|| format!("{key} must be a positive decimal integer"))?;
            Ok(Some(n))
        }
        let memory = setting("WATT_MEMORY_BYTES")?;
        ensure!(
            memory.is_none_or(|n| n <= 1u64 << 32),
            "WATT_MEMORY_BYTES exceeds memory32"
        );
        if let Some(n) = setting("WATT_TABLE_ELEMENTS")? {
            u32::try_from(n).context("WATT_TABLE_ELEMENTS exceeds a table index")?;
        }
        let fuel = setting("WATT_RUN_FUEL")?
            .unwrap_or(1_000_000)
            .min(setting("WATT_TEST_FUEL")?.unwrap_or(1_000_000))
            .min(setting("WATT_COMMAND_FUEL")?.unwrap_or(500_000_000));
        let timeout = Duration::from_millis(setting("WATT_COMMAND_TIMEOUT_MS")?.unwrap_or(30_000));
        Ok(Self {
            memory,
            fuel,
            timeout,
        })
    }

    fn split(self) -> Result<[u64; 2]> {
        ensure!(
            self.fuel >= 2,
            "insufficient total fuel for the selected pair"
        );
        Ok([self.fuel / 2, self.fuel - self.fuel / 2])
    }
}

/// Validated, host-authorized exactly one fixed memory32 import. No fixed
/// one-page policy: the module's actual initial/max pages and explicit
/// operator memory grant determine the allocation.
struct FixedAllocation {
    pages: u32,
    bytes: usize,
}

fn profile() -> WasmFeatures {
    WasmFeatures::WASM2
        | WasmFeatures::TAIL_CALL
        | WasmFeatures::EXTENDED_CONST
        | WasmFeatures::MULTI_MEMORY
        | WasmFeatures::THREADS
}

fn authorize(bytes: &[u8], grant: Option<u64>) -> Result<FixedAllocation> {
    Validator::new_with_features(profile())
        .validate_all(bytes)
        .context("invalid shared-memory module or unsupported proposal")?;
    inspect_imports(bytes, grant)
}

// Keep the decoder fallible independently of validation. The parser sees
// the same bytes and only the validated path can reach the native engine.
fn inspect_imports(bytes: &[u8], grant: Option<u64>) -> Result<FixedAllocation> {
    let mut allocation = None;
    for section in Parser::new(0).parse_all(bytes) {
        match section? {
            Payload::ImportSection(items) => {
                for item in items {
                    let item = item?;
                    let TypeRef::Memory(ty) = item.ty else {
                        bail!("only the fixed shared memory import is authorized");
                    };
                    ensure!(
                        allocation.is_none() && (item.module, item.name) == ("watt", "memory"),
                        "expected exactly one watt.memory binding"
                    );
                    ensure!(
                        ty.shared
                            && !ty.memory64
                            && ty.maximum == Some(ty.initial)
                            && ty.page_size_log2.is_none(),
                        "expected fixed shared memory32"
                    );
                    allocation = Some(fixed_allocation(ty.initial, grant)?);
                }
            }
            Payload::MemorySection(s) if s.count() != 0 => bail!("additional memory allocation"),
            Payload::TableSection(s) if s.count() != 0 => {
                bail!("table allocation is not authorized")
            }
            Payload::StartSection { .. } => bail!("automatic start is not authorized"),
            Payload::DataSection(items) => {
                for item in items {
                    ensure!(
                        matches!(item?.kind, DataKind::Passive),
                        "shared data initializer is not authorized"
                    );
                }
            }
            _ => {}
        }
    }
    allocation.context("missing fixed shared memory import")
}

fn fixed_allocation(initial: u64, grant: Option<u64>) -> Result<FixedAllocation> {
    let pages = u32::try_from(initial).context("memory page count")?;
    let bytes = checked_bytes(u64::from(pages), grant)?;
    Ok(FixedAllocation { pages, bytes })
}

fn checked_bytes(pages: u64, grant: Option<u64>) -> Result<usize> {
    let count = pages
        .checked_mul(PAGE)
        .context("shared allocation overflow")?;
    ensure!(count <= 1u64 << 32, "shared allocation exceeds memory32");
    ensure!(
        grant.is_none_or(|limit| count <= limit),
        "WATT_MEMORY_BYTES below fixed shared allocation"
    );
    usize::try_from(count).context("shared allocation exceeds host address space")
}

fn configuration() -> Config {
    use wasmtime::WasmFeatures as Features;
    let allowed = Features::WASM2
        | Features::TAIL_CALL
        | Features::EXTENDED_CONST
        | Features::MULTI_MEMORY
        | Features::THREADS;
    let mut config = Config::new();
    config
        .wasm_features(Features::all() - allowed, false)
        .wasm_features(allowed, true)
        // Wasmtime 48 separately gates allocation of shared memories.
        // This tier-2 capability is confined to this supervised process.
        .shared_memory(true)
        .wasm_branch_hinting(false)
        .consume_fuel(true)
        .epoch_interruption(true);
    config
}

pub fn run(bytes: &[u8], entries: [&str; 2], grants: Grants, trace: bool) -> Result<[i32; 2]> {
    // All checks precede SharedMemory::new; one allocation is charged once
    // and both stores import its same handle. No store can create a memory.
    let allocation = authorize(bytes, grants.memory)?;
    let fuel = grants.split()?;
    execute(
        &configuration(),
        bytes,
        entries,
        allocation,
        fuel,
        grants.timeout,
        trace,
    )
}

fn execute(
    config: &Config,
    bytes: &[u8],
    entries: [&str; 2],
    allocation: FixedAllocation,
    fuel: [u64; 2],
    timeout: Duration,
    trace: bool,
) -> Result<[i32; 2]> {
    let engine = Engine::new(config)?;
    let module = Module::from_binary(&engine, bytes)?;
    let memory = SharedMemory::new(
        &engine,
        MemoryType::shared(allocation.pages, allocation.pages),
    )?;
    ensure!(
        memory.data_size() == allocation.bytes,
        "shared allocation differs from reservation"
    );

    // Resolve both typed exports before any thread is launched. The only
    // memory reachable from either store is the one already charged.
    let mut workers = Vec::new();
    for (name, budget) in entries.into_iter().zip(fuel) {
        let limits = StoreLimitsBuilder::new()
            .instances(1)
            .memories(1)
            .tables(0)
            .memory_size(0)
            .build();
        let mut store = Store::new(&engine, limits);
        store.limiter(|limits| limits);
        store.set_fuel(budget)?;
        store.set_epoch_deadline(1);
        let instance = Instance::new(&mut store, &module, &[memory.clone().into()])?;
        let function = instance
            .get_typed_func::<(), i32>(&mut store, name)
            .map_err(anyhow::Error::from)
            .context("expected selected entry () -> i32")?;
        workers.push((store, function));
    }
    let clock = engine.clone();
    let timer = thread::Builder::new().spawn(move || {
        thread::sleep(timeout);
        clock.increment_epoch();
    });

    // A failed launch must return immediately: joining a lone worker at
    // the two-party barrier would deadlock this disposable child.
    let (send, receive) = mpsc::sync_channel(2);
    let handles = timer.and_then(|timer| {
        drop(timer);
        let gate = Arc::new(Barrier::new(2));
        workers
            .into_iter()
            .enumerate()
            .map(|(index, (mut store, function))| {
                let gate = gate.clone();
                let send = send.clone();
                thread::Builder::new().spawn(move || {
                    gate.wait();
                    let result = function.call(&mut store, ());
                    let _ = send.send((index, result));
                })
            })
            .collect::<std::io::Result<Vec<_>>>()
    });
    drop(send);
    handles.map_err(anyhow::Error::from).and_then(|handles| {
        let results = collect_pair(receive, handles, trace)?;
        ensure!(
            memory.data_size() == allocation.bytes,
            "shared allocation changed"
        );
        Ok(results)
    })
}

fn collect_pair(
    receive: mpsc::Receiver<(usize, wasmtime::Result<i32>)>,
    handles: Vec<thread::JoinHandle<()>>,
    trace: bool,
) -> Result<[i32; 2]> {
    let mut results = [0; 2];
    for _ in 0..2 {
        let (index, value) = receive.recv()?;
        // A trap causes the disposable child to exit, including a peer
        // parked in an indefinite atomic wait. No partial result is sent.
        results[index] = value.map_err(|error| {
            let category = match error.downcast_ref::<wasmtime::Trap>() {
                Some(wasmtime::Trap::HeapMisaligned) => "misaligned atomic access",
                Some(wasmtime::Trap::MemoryOutOfBounds) => "memory out of bounds",
                Some(wasmtime::Trap::OutOfFuel) => "fuel exhausted",
                Some(wasmtime::Trap::UnreachableCodeReached) => "unreachable instruction",
                _ => "native worker trapped",
            };
            anyhow::Error::from(error).context(category)
        })?;
        if trace {
            // Fixed host progress only, never a partial guest result.
            std::eprintln!("worker {index} returned");
        }
    }
    for handle in handles {
        handle
            .join()
            .map_err(|_| anyhow::anyhow!("shared worker panicked"))?;
    }
    Ok(results)
}

#[cfg(all(test, target_os = "linux"))]
pub(super) fn check_failures() {
    // Invalid sections, then truncated import and data entries. The public
    // route rejects these earlier in Validator, before inspecting imports.
    let empty = b"\0asm\x01\0\0\0";
    for tail in [&[2, 1][..], &[2, 2, 1, 1], &[11, 2, 1, 3]] {
        let bytes = [&empty[..], tail].concat();
        let error = inspect_imports(&bytes, None).err().unwrap();
        assert!(error.is::<wasmparser::BinaryReaderError>());
    }
    assert_eq!(
        fixed_allocation(1 << 32, None).err().unwrap().to_string(),
        "memory page count"
    );
    assert_eq!(
        checked_bytes(u64::MAX, None).unwrap_err().to_string(),
        "shared allocation overflow"
    );
    assert_eq!(
        checked_bytes(65537, None).unwrap_err().to_string(),
        "shared allocation exceeds memory32"
    );

    // Exercise independent host failures before launching any guest.
    // The empty module takes no imports, so it cannot accept our memory.
    let refuse = |config: &Config, bytes: &[u8]| {
        execute(
            config,
            bytes,
            ["a", "b"],
            fixed_allocation(1, None).unwrap(),
            [100; 2],
            Duration::from_secs(1),
            false,
        )
        .unwrap_err()
        .to_string()
    };
    assert!(refuse(configuration().max_wasm_stack(0), empty).contains("max_wasm_stack"));
    let engine = Engine::new(&configuration()).unwrap();
    let malformed = Module::from_binary(&engine, b"broken").err().unwrap();
    assert_eq!(refuse(&configuration(), b"broken"), malformed.to_string());
    let mut disabled = configuration();
    disabled.shared_memory(false);
    let restricted = Engine::new(&disabled).unwrap();
    let forbidden = SharedMemory::new(&restricted, MemoryType::shared(1, 1))
        .err()
        .unwrap();
    assert_eq!(refuse(&disabled, empty), forbidden.to_string());
    assert!(refuse(configuration().consume_fuel(false), empty).contains("fuel"));
    assert!(refuse(&configuration(), empty).contains("import"));

    let (tx, rx) = mpsc::sync_channel(2);
    drop(tx);
    assert!(collect_pair(rx, Vec::new(), false)
        .unwrap_err()
        .is::<mpsc::RecvError>());

    // Even two delivered values do not prove both producers returned.
    let (tx, rx) = mpsc::sync_channel(2);
    let peer = tx.clone();
    let first = thread::spawn(move || tx.send((0, Ok(1))).unwrap());
    let last = thread::spawn(move || {
        peer.send((1, Ok(2))).unwrap();
        panic!("lost worker after send");
    });
    assert_eq!(
        collect_pair(rx, vec![first, last], false)
            .unwrap_err()
            .to_string(),
        "shared worker panicked"
    );
}
