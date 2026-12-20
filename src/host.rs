//! Only explicit command invocations receive WASI capabilities.
use crate::compiler::validate;
use anyhow::{bail, ensure, Context, Result};
use wasmtime::{
    Config, Engine, ExternType, FuncType, Instance, Module, Store, StoreLimits, StoreLimitsBuilder,
};

fn engine() -> Result<Engine> {
    Engine::new(Config::new().consume_fuel(true))
}

fn limits() -> StoreLimits {
    StoreLimitsBuilder::new()
        .memory_size(16 * 1024 * 1024)
        .table_elements(10_000)
        .instances(2)
        .memories(2)
        .tables(2)
        .build()
}

fn store(engine: &Engine) -> Result<Store<StoreLimits>> {
    let mut store = Store::new(engine, limits());
    store.limiter(|limits| limits);
    store.set_fuel(1_000_000)?;
    Ok(store)
}

fn load(engine: &Engine, bytes: &[u8]) -> Result<Module> {
    validate(bytes)?;
    Module::from_binary(engine, bytes)
}

pub fn run(bytes: &[u8], name: &str) -> Result<i32> {
    let engine = engine()?;
    let module = load(&engine, bytes)?;
    let mut store = store(&engine)?;
    let instance = Instance::new(&mut store, &module, &[])?;
    let function = instance.get_typed_func::<(), i32>(&mut store, name)?;
    function.call(&mut store, ()).context("execution failed")
}

pub fn test(suite: &[u8], implementation: &[u8]) -> Result<bool> {
    let engine = engine()?;
    let suite = load(&engine, suite)?;
    let target = load(&engine, implementation)?;
    for import in suite.imports() {
        let name = import.name();
        ensure!(
            import.module() == "target",
            "unsupported suite import module"
        );
        let actual = target
            .get_export(name)
            .with_context(|| format!("missing binding target.{name}"))?;
        match (import.ty(), actual) {
            (ExternType::Func(a), ExternType::Func(b)) if FuncType::eq(&a, &b) => {}
            _ => bail!("incompatible binding target.{name}"),
        }
    }
    let mut passed = true;
    ensure!(suite.exports().len() > 0, "suite has no tests");
    for export in suite.exports() {
        let name = export.name();
        ensure!(
            name.starts_with("test_"),
            "unexpected suite export {name:?}"
        );
        let mut store = store(&engine)?;
        let instance =
            Instance::new(&mut store, &target, &[]).context("target instantiation failed")?;
        let bindings = suite
            .imports()
            .map(|import| {
                instance
                    .get_export(&mut store, import.name())
                    .context("missing target export")
            })
            .collect::<Result<Vec<_>>>()?;
        let tests =
            Instance::new(&mut store, &suite, &bindings).context("suite instantiation failed")?;
        let case = tests.get_typed_func::<(), i32>(&mut store, name)?;
        let result = case
            .call(&mut store, ())
            .with_context(|| format!("trap in {name}"))?;
        ensure!(
            matches!(result, 0 | 1),
            "invalid result from {name}: {result}"
        );
        passed &= result == 1;
        println!(
            "{} {name} ({result})",
            if result == 1 { "PASS" } else { "FAIL" }
        );
    }
    Ok(passed)
}

pub fn command(
    bytes: &[u8],
    name: &str,
    args: &[String],
    root: Option<&std::path::Path>,
) -> Result<u8> {
    use wasmtime_wasi::{preview1, DirPerms, FilePerms, I32Exit, WasiCtxBuilder};
    let engine = Engine::new(Config::new().consume_fuel(true).epoch_interruption(true))?;
    let module = load(&engine, bytes)?;
    for import in module.imports() {
        ensure!(
            import.module() == "wasi_snapshot_preview1"
                && matches!(
                    import.name(),
                    "args_sizes_get"
                        | "args_get"
                        | "fd_prestat_get"
                        | "fd_prestat_dir_name"
                        | "path_open"
                        | "fd_read"
                        | "fd_write"
                        | "fd_close"
                        | "proc_exit"
                ),
            "unsupported command import {}.{}",
            import.module(),
            import.name()
        );
    }
    ensure!(
        matches!(module.get_export("memory"), Some(ExternType::Memory(_))),
        "command must export memory"
    );
    ensure!(
        matches!(module.get_export("_start"),
        Some(ExternType::Func(f)) if f.params().len() == 0 && f.results().len() == 0),
        "command must export _start with no parameters or results"
    );
    let mut builder = WasiCtxBuilder::new();
    builder.inherit_stdio().arg(name).args(args);
    if let Some(dir) = root {
        builder.preopened_dir(dir, "/home", DirPerms::all(), FilePerms::all())?;
    }
    let mut store = Store::new(&engine, (builder.build_p1(), limits()));
    store.limiter(|state| &mut state.1);
    // Reassembling the entire compiler needs more fuel than a scalar test.
    store.set_fuel(500_000_000)?;
    let mut linker = wasmtime::Linker::new(&engine);
    preview1::add_to_linker_sync(
        &mut linker,
        |state: &mut (preview1::WasiP1Ctx, StoreLimits)| &mut state.0,
    )?;
    // Interrupt guest execution after 30 seconds. Dropping the sender on
    // return wakes the timer immediately. Blocking host I/O is outside Wasm.
    store.set_epoch_deadline(1);
    let (_cancel, timer) = std::sync::mpsc::channel::<()>();
    let clock = engine.clone();
    std::thread::Builder::new().spawn(move || {
        if matches!(
            timer.recv_timeout(std::time::Duration::from_secs(30)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        ) {
            clock.increment_epoch();
        }
    })?;
    let instance = linker.instantiate(&mut store, &module)?;
    let start = instance.get_typed_func::<(), ()>(&mut store, "_start")?;
    match start.call(&mut store, ()) {
        Ok(()) => Ok(0),
        Err(error) => match error.downcast_ref::<I32Exit>() {
            Some(code) => Ok(u8::try_from(code.0).context("invalid command exit status")?),
            None => Err(error.context("command trapped")),
        },
    }
}
