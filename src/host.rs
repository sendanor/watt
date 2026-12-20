//! A fresh, fuel-limited Wasmtime store per invocation. No WASI or host imports.
use crate::compiler::validate;
use anyhow::{bail, ensure, Context, Result};
use wasmtime::{
    Config, Engine, ExternType, FuncType, Instance, Module, Store, StoreLimits, StoreLimitsBuilder,
};

fn engine() -> Result<Engine> {
    Engine::new(Config::new().consume_fuel(true))
}

fn store(engine: &Engine) -> Result<Store<StoreLimits>> {
    let limits = StoreLimitsBuilder::new()
        .memory_size(16 * 1024 * 1024)
        .table_elements(10_000)
        .instances(2)
        .memories(2)
        .tables(2)
        .build();
    let mut store = Store::new(engine, limits);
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
