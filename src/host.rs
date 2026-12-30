//! Only explicit command invocations receive WASI capabilities.
use crate::{
    compiler::{validate, ExecutionProfile},
    disk::Disk,
    disk_wasi::Mount,
    source::coverage::{Instrumented, Summary},
    suite::{self, Metadata},
};
use anyhow::{bail, ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::path::Path;
use wasmtime::{Config, Engine, ExternType, FuncType, Instance, Module, Store, StoreLimitsBuilder};
use wasmtime_wasi::p1;

mod aggregate;
#[cfg(test)]
#[path = "../tests/unit/aggregate.rs"]
mod aggregate_tests;
pub(crate) use aggregate::Aggregate as StoreLimits;
mod ai;
mod cache;
pub(crate) mod expression;
// Raw GC gets an isolated store only through the dedicated companion.
#[cfg(any(test, feature = "native-operator-profiles"))]
mod gc_profile;
pub(crate) mod type_query;
use cache::load;
mod loader;
mod policy;
pub(crate) use loader::{simd_hint_record, Rejection};
pub(crate) use policy::{metadata, saved_target};

#[derive(Clone, Copy, PartialEq)]
enum Role {
    Plain,
    Shell,
    Child,
    Checker,
    Inspector,
    Record,
    Library,
}

pub struct Command {
    ai: Option<ai::Grant>,
    wasi: p1::WasiP1Ctx,
    limits: StoreLimits,
    launches: Option<loader::LaunchBudget>,
    pub mount: Option<Mount>,
}

pub enum Workspace<'a> {
    Host(Option<&'a std::path::Path>),
    Image(Disk),
    // A shell may supply an executable without preopening any filesystem.
    Isolated(&'a [u8]),
    // Resolve the executable outside the disposable child disk.
    Scoped(Disk, &'a [u8], Option<&'a str>),
}

// WATT-142 Keep this native profile independent of the Studio interpreter.
// Pin the execution feature set independently of Wasmtime defaults and keep
// raw binary loads under the same proposal gates as the source validator.
// Typed calls use the native deterministic profile. Operator grants remain separate.
pub(crate) fn runtime_config() -> Config {
    runtime_config_for(ExecutionProfile::Deterministic)
}

pub(crate) fn runtime_config_for(profile: ExecutionProfile) -> Config {
    use wasmtime::WasmFeatures as Features;
    let base =
        Features::WASM2 | Features::TAIL_CALL | Features::EXTENDED_CONST | Features::MULTI_MEMORY;
    let allowed = match profile {
        ExecutionProfile::Deterministic => {
            (base - Features::RELAXED_SIMD - Features::EXCEPTIONS) | Features::FUNCTION_REFERENCES
        }
        #[cfg(any(test, feature = "native-operator-profiles"))]
        ExecutionProfile::RelaxedSimd => (base - Features::EXCEPTIONS) | Features::RELAXED_SIMD,
        #[cfg(any(test, feature = "native-operator-profiles"))]
        ExecutionProfile::Exceptions => (base - Features::RELAXED_SIMD) | Features::EXCEPTIONS,
        #[cfg(any(test, feature = "native-operator-profiles"))]
        ExecutionProfile::Memory64 => {
            (base - Features::RELAXED_SIMD - Features::EXCEPTIONS) | Features::MEMORY64
        }
    };
    let mut config = Config::new();
    config
        .wasm_features(Features::all() - allowed, false)
        .wasm_features(allowed, true)
        .wasm_branch_hinting(false)
        .consume_fuel(true);
    config
}

pub(crate) fn engine() -> Result<Engine> {
    cache::engine(false)
}

pub(crate) fn pure_module(bytes: &[u8]) -> Result<Module> {
    load(&engine()?, bytes)
}

pub(crate) fn limits() -> Result<StoreLimits> {
    execution_limits(2)
}

// A measured invocation adds a trusted WATT driver to the two guest
// instances. Other execution grants retain their original limit.
// Wasmtime checks declared minima at instantiation and each subsequent
// grow against the same limiter, including memories without an export.
pub(crate) fn execution_limits(instances: usize) -> Result<StoreLimits> {
    execution_limits_for(instances, false)
}

fn memory_grant_width(bytes: u64, wide: bool) -> Result<usize> {
    ensure!(
        wide || bytes <= 1u64 << 32,
        "WATT_MEMORY_BYTES exceeds the Wasm32 address space"
    );
    usize::try_from(bytes).context("WATT_MEMORY_BYTES exceeds the host address space")
}

fn execution_limits_for(instances: usize, wide: bool) -> Result<StoreLimits> {
    // Unset grants impose no additional cap. Wasmtime's validated module,
    // implementation and host address space still bound the actual resources.
    let mut limits = StoreLimitsBuilder::new();
    let grant = if let Some(bytes) = optional_allowance("WATT_MEMORY_BYTES")? {
        Some(memory_grant_width(bytes, wide)?)
    } else {
        None
    };
    if let Some(elements) = optional_allowance("WATT_TABLE_ELEMENTS")? {
        let elements = u32::try_from(elements)
            .context("WATT_TABLE_ELEMENTS exceeds the Wasm32 index space")?;
        limits = limits.table_elements(elements as usize);
    }
    // The separate Linux pair supervisor owns its fixed shared allocation. Ordinary stores have no sharing grant.
    // Module validation already bounds the number of memories. Keep
    // Wasmtime's store count limit and share one optional byte grant across
    // all untrusted allocations, including any submitted test harness.
    Ok(StoreLimits::new(
        limits.instances(instances).tables(2).build(),
        grant,
    ))
}

// This wrapper is the only way to allocate the private measurement
// driver's scratch memory separately. No caller supplies bytes or a path.
pub(crate) struct MeasurementDriver(Module);

impl MeasurementDriver {
    pub(crate) fn new(engine: &Engine) -> Result<Self> {
        let bytes = wat::parse_str(include_str!("../bootstrap/measure.watt"))?;
        Ok(Self(Module::from_binary(engine, &bytes)?))
    }

    pub(crate) fn engine(&self) -> &Engine {
        self.0.engine()
    }

    pub(crate) fn instantiate(&self, store: &mut Store<StoreLimits>) -> Result<Instance> {
        // The bundled module has one fixed-size scratch allocation, no
        // imports and no grow instruction. Only its instantiation gets this
        // allowance. Restore the program's limiter before any workload can
        // run, including calls back through the benchmark dispatch table.
        const SCRATCH_BYTES: usize = 62 * 65536;
        let scratch = StoreLimits::new(store.data().host.clone(), Some(SCRATCH_BYTES));
        let program = std::mem::replace(store.data_mut(), scratch);
        let result = Instance::new(&mut *store, &self.0, &[]);
        *store.data_mut() = program;
        result.map_err(anyhow::Error::from)
    }
}

pub(crate) fn store(engine: &Engine) -> Result<Store<StoreLimits>> {
    let mut store = Store::new(engine, limits()?);
    store.limiter(|limits| limits);
    store.set_fuel(1_000_000)?;
    Ok(store)
}

// The trusted measurement driver stays on its ordinary engine. Its store
// still has to parse the selected byte grant, including values above 2^32,
// before the fixed private driver scratch allowance is substituted.
pub(crate) fn store_for_profile(
    engine: &Engine,
    profile: ExecutionProfile,
) -> Result<Store<StoreLimits>> {
    #[cfg(any(test, feature = "native-operator-profiles"))]
    if profile == ExecutionProfile::Memory64 {
        let mut store = Store::new(engine, execution_limits_for(2, true)?);
        store.limiter(|limits| limits);
        store.set_fuel(1_000_000)?;
        return Ok(store);
    }
    let _ = profile;
    store(engine)
}

// Keep user exports and individual suite cases independent from compiler,
// editor and profiling budgets even when they share the same engine.
fn pure_store(engine: &Engine, key: &'static str) -> Result<(Store<StoreLimits>, FuelBudget)> {
    store_with_fuel(engine, key, 1_000_000)
}

pub(crate) fn store_with_fuel(
    engine: &Engine,
    key: &'static str,
    default: u64,
) -> Result<(Store<StoreLimits>, FuelBudget)> {
    let mut store = store(engine)?;
    let fuel = FuelBudget::read(key, default)?;
    store.set_fuel(fuel.limit)?;
    Ok((store, fuel))
}

const TEST_FUEL_SETTING: &str = "WATT_TEST_FUEL";

// Wasmtime's combined typed lookup includes the raw export name in
// errors. Resolve the exact name and escape only its diagnostic spelling.
pub(crate) fn entry_point(
    instance: &Instance,
    store: &mut Store<StoreLimits>,
    name: &str,
) -> Result<wasmtime::TypedFunc<(), i32>> {
    instance
        .get_func(&mut *store, name)
        .with_context(|| {
            Rejection(format!(
                "failed to find function export `{}`",
                crate::output::single_line(name)
            ))
        })?
        .typed::<(), i32>(&*store)
        .map_err(anyhow::Error::from)
        .with_context(|| {
            Rejection(format!(
                "failed to convert function `{}` to given type",
                crate::output::single_line(name)
            ))
        })
}

#[derive(Debug)]
struct UncaughtException {
    pending: bool,
}
impl std::fmt::Display for UncaughtException {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.pending {
            out.write_str("uncaught WebAssembly exception")
        } else {
            out.write_str("uncaught WebAssembly exception (missing pending object)")
        }
    }
}
impl std::error::Error for UncaughtException {}

fn execution_error<T: 'static>(
    profile: ExecutionProfile,
    store: &mut Store<T>,
    error: wasmtime::Error,
) -> anyhow::Error {
    #[cfg(any(test, feature = "native-operator-profiles"))]
    if profile == ExecutionProfile::Exceptions
        && error.downcast_ref::<wasmtime::ThrownException>().is_some()
    {
        // Only consume the owning store's pending exception. Do not log
        // guest payloads or conflate this typed signal with a Trap.
        let pending = store.take_pending_exception().is_some();
        return anyhow::Error::from(error).context(UncaughtException { pending });
    }
    let _ = (profile, store);
    error.into()
}

fn run_module(bytes: &[u8], profile: ExecutionProfile) -> Result<(Engine, Module)> {
    match profile {
        ExecutionProfile::Deterministic => {
            let engine = engine()?;
            let module = load(&engine, bytes)?;
            Ok((engine, module))
        }
        #[cfg(any(test, feature = "native-operator-profiles"))]
        ExecutionProfile::RelaxedSimd
        | ExecutionProfile::Exceptions
        | ExecutionProfile::Memory64 => {
            // Validate before creating an engine. The experimental lane is
            // fresh and never enters the ordinary module/JIT/result caches.
            crate::compiler::validate_with_profile(bytes, profile)?;
            let engine = Engine::new(&runtime_config_for(profile))?;
            let module = Module::from_binary(&engine, bytes)?;
            Ok((engine, module))
        }
    }
}

pub fn run(bytes: &[u8], name: &str) -> Result<i32> {
    run_with_profile(bytes, name, ExecutionProfile::Deterministic)
}

// Only the separate trusted operator entrypoint can construct this grant.
// A request to the ordinary CLI, Studio, MCP or a child never receives it.
#[cfg(feature = "native-operator-profiles")]
pub(crate) fn run_operator(
    grant: crate::native_operator::OperatorRun<'_>,
) -> Result<crate::native_operator::OperatorResult> {
    use crate::native_operator::{OperatorOperation, OperatorProfile, OperatorResult};
    let (bytes, operation) = grant.into_parts();
    match operation {
        OperatorOperation::Pure { name, profile } => {
            let profile = match profile {
                OperatorProfile::RelaxedSimd => ExecutionProfile::RelaxedSimd,
                OperatorProfile::Exceptions => ExecutionProfile::Exceptions,
                OperatorProfile::Memory64 => ExecutionProfile::Memory64,
                OperatorProfile::Gc => {
                    return gc_profile::run(bytes, name).map(OperatorResult::Scalar)
                }
            };
            Ok(OperatorResult::Scalar(run_with_profile(
                bytes, name, profile,
            )?))
        }
        OperatorOperation::ExceptionWasi { name, args } => {
            // The token owns the exact already-read bytes; name is only argv[0].
            // No second path read or host capability selection is possible.
            let (status, mount) = execute_command_with_profile(
                name,
                args,
                Workspace::Isolated(bytes),
                Role::Plain,
                None,
                false,
                ExecutionProfile::Exceptions,
            )?;
            operator_command_status(status, mount).map(OperatorResult::Command)
        }
        OperatorOperation::Memory64Profile {
            name,
            args,
            iterations,
            sample,
        } => Ok(OperatorResult::Profile(
            crate::measure::profile_operator_memory64(bytes, name, &args, iterations, sample)?,
        )),
    }
}

#[cfg(feature = "native-operator-profiles")]
fn operator_command_status(status: u8, mount: Option<Mount>) -> Result<u8> {
    // This is a defensive postcondition of the production isolated path.
    // Test the same function with a real in-memory Mount; the parser still
    // has no workspace or grant selection.
    ensure!(
        mount.is_none(),
        "operator exception command must not mount a disk"
    );
    Ok(status)
}

fn run_with_profile(bytes: &[u8], name: &str, profile: ExecutionProfile) -> Result<i32> {
    let (engine, module) = run_module(bytes, profile)?;
    #[cfg(any(test, feature = "native-operator-profiles"))]
    let wide = profile == ExecutionProfile::Memory64;
    #[cfg(not(any(test, feature = "native-operator-profiles")))]
    let wide = false;
    let (mut store, fuel) = if wide {
        // This path is reachable only from the closed operator operation.
        // A wide byte grant is still checked against the actual host type.
        let mut store = Store::new(&engine, execution_limits_for(2, true)?);
        store.limiter(|limits| limits);
        let fuel = FuelBudget::read("WATT_RUN_FUEL", 1_000_000)?;
        store.set_fuel(fuel.limit)?;
        (store, fuel)
    } else {
        pure_store(&engine, "WATT_RUN_FUEL")?
    };
    let instance = Instance::new(&mut store, &module, &[])
        .map_err(|error| fuel.diagnose(execution_error(profile, &mut store, error), None))?;
    let function = entry_point(&instance, &mut store, name)?;
    function
        .call(&mut store, ())
        .map_err(|error| execution_error(profile, &mut store, error))
        .context("execution failed")
        .map_err(fuel.on_error())
}

pub fn test(suite: &[u8], implementation: &[u8]) -> Result<bool> {
    saved_target(implementation)?;
    Ok(measure(suite, implementation, None, None, &[])?.passed)
}

#[derive(serde::Serialize)]
pub struct Run {
    pub passed: bool,
    pub coverage: Option<Summary>,
    pub counterexamples: Vec<serde_json::Value>,
    pub failures: Vec<serde_json::Value>,
}

pub(crate) fn print_test_result(name: &str, result: i32) {
    let name = crate::output::single_line(name);
    println!(
        "{} {name} ({result})",
        if result == 1 { "PASS" } else { "FAIL" }
    );
}

// The portable suite returns a boolean. Reproduce the actual value in a
// fresh pure instance, outside coverage accounting and result printing.
fn replay_failure(
    engine: &Engine,
    target: &Module,
    case: &suite::Case,
) -> Result<serde_json::Value> {
    let (mut store, fuel) = pure_store(engine, TEST_FUEL_SETTING)?;
    Instance::new(&mut store, target, &[])
        .map_err(anyhow::Error::from)
        .and_then(|instance| case.failure(&mut store, instance))
        .map_err(|error| fuel.diagnose(error, Some(&case.export)))
}

pub fn measure(
    bytes: &[u8],
    implementation: &[u8],
    instrumented: Option<&Instrumented>,
    minimum: Option<u8>,
    cases: &[suite::Case],
) -> Result<Run> {
    let engine = cache::test_engine()?;
    let suite = load(&engine, bytes)?;
    let meta = metadata(bytes)?;
    // The caller supplies source policy or has already checked a saved
    // target. Never interpret production custom bytes as policy here.
    let minimum = minimum.max(meta.minimum);
    ensure!(
        minimum.is_none() || instrumented.is_some(),
        "required coverage unavailable: provide source"
    );
    crate::source::effects::check(implementation, &meta.effects)?;
    let mut run = Run {
        passed: true,
        coverage: None,
        counterexamples: vec![],
        failures: vec![],
    };
    let mut hits = std::collections::BTreeSet::new();
    let target = load(&engine, implementation)?;
    let results = execute_cases(&engine, &suite, &target, &meta, None, &mut hits)?;
    if let Some(copy) = instrumented {
        let probed = load(&engine, &copy.wasm)?;
        let checked = execute_cases(&engine, &suite, &probed, &meta, Some(copy), &mut hits)
            .context("coverage unavailable: instrumented execution failed")?;
        ensure!(
            results == checked,
            "coverage unavailable: instrumented results differ"
        );
        let summary = copy.summarize(&hits, minimum);
        run.passed = summary.passed;
        run.coverage = Some(summary);
    }
    for (export, result) in suite.exports().zip(results) {
        let name = export.name();
        run.passed &= result == 1;
        print_test_result(name, result);
        if result == 0 {
            if let Some(case) = cases.iter().find(|case| case.export == name) {
                run.failures.push(replay_failure(&engine, &target, case)?);
            }
        }
        if let Some((sample, args)) = meta.samples.get(name).filter(|_| result == 0) {
            let failure = serde_json::json!({"sample":sample,"args":args});
            println!("counterexample {}", crate::output::json_line(&failure));
            run.counterexamples.push(failure);
        }
    }
    Ok(run)
}

fn check_bindings(suite: &Module, target: &Module) -> Result<()> {
    for import in suite.imports() {
        let name = import.name();
        ensure!(
            import.module() == "target",
            "unsupported suite import module"
        );
        let actual = target.get_export(name).with_context(|| {
            format!(
                "missing binding target.{}",
                crate::output::single_line(name)
            )
        })?;
        match (import.ty(), actual) {
            (ExternType::Func(a), ExternType::Func(b)) if FuncType::eq(&a, &b) => {}
            _ => bail!(
                "incompatible binding target.{}",
                crate::output::single_line(name)
            ),
        }
    }

    Ok(())
}

fn execute_cases(
    engine: &Engine,
    suite: &Module,
    target: &Module,
    meta: &Metadata,
    copy: Option<&Instrumented>,
    hits: &mut std::collections::BTreeSet<usize>,
) -> Result<Vec<i32>> {
    // A mismatch in the submitted pair is a shell input error. If the
    // instrumented copy alone fails, retain the coverage error context.
    let bindings = check_bindings(suite, target);
    if copy.is_some() {
        bindings?;
    } else {
        bindings.map_err(Rejection::input)?;
    }
    let mut results = vec![];
    ensure!(suite.exports().len() > 0, "suite has no tests");
    suite::check_count(suite.exports().len())?;
    for export in suite.exports() {
        let name = export.name();
        ensure!(name.len() <= suite::MAX_NAME, "test name too long");
        ensure!(
            name.starts_with("test_"),
            "unexpected suite export {name:?}"
        );
        let (mut store, fuel) = pure_store(engine, TEST_FUEL_SETTING)?;
        let fuel_error = |error| fuel.diagnose(error, Some(name));
        let instance = Instance::new(&mut store, target, &[])
            .map_err(anyhow::Error::from)
            .context("target instantiation failed")
            .map_err(fuel_error)?;
        let bindings = suite
            .imports()
            .map(|import| {
                instance
                    .get_export(&mut store, import.name())
                    .context("missing target export")
            })
            .collect::<Result<Vec<_>>>()?;
        let tests = Instance::new(&mut store, suite, &bindings)
            .map_err(anyhow::Error::from)
            .context("suite instantiation failed")
            .map_err(fuel_error)?;
        let case = entry_point(&tests, &mut store, name)?;
        let actual = case.call(&mut store, ()).map_err(anyhow::Error::from);
        let result = if let Some(expected) = meta.traps.get(name) {
            let kind = suite::expected_trap(expected)?;
            match actual {
                Ok(_) => Ok(0),
                Err(e) if e.downcast_ref::<wasmtime::Trap>() == Some(&kind) => Ok(1),
                Err(e) => Err(e.context(format!(
                    "unexpected trap in {}, expected {expected}",
                    crate::output::single_line(name)
                ))),
            }
        } else {
            actual.with_context(|| format!("trap in {}", crate::output::single_line(name)))
        }
        .map_err(fuel_error)?;
        if let Some(probes) = copy {
            for &line in &probes.lines {
                let global = instance
                    .get_global(&mut store, &probes.name(line))
                    .context("missing line probe")?;
                let value = global.get(&mut store).i32();
                ensure!(matches!(value, Some(0 | 1)), "invalid line probe");
                if value == Some(1) {
                    hits.insert(line);
                }
            }
        }
        ensure!(
            matches!(result, 0 | 1),
            "invalid result from {}: {result}",
            crate::output::single_line(name)
        );
        results.push(result);
    }
    Ok(results)
}

pub struct CommandGrants {
    pub provider: Option<String>,
    pub child: Option<String>,
    pub requests: u8,
    pub git: bool,
}

pub fn command(
    path: &std::path::Path,
    args: &[String],
    workspace: Workspace<'_>,
    shell: bool,
    grants: CommandGrants,
) -> Result<u8> {
    let CommandGrants {
        provider,
        child,
        requests,
        git,
    } = grants;
    let role = if shell { Role::Shell } else { Role::Plain };
    let grant = provider
        .map(|p| ai::Grant::new(p, &workspace, shell, child, requests))
        .transpose()?;
    let (status, mount) = execute_command(path, args, workspace, role, grant, git)?;
    if status == 0 {
        if let Some(mount) = mount {
            mount.disk.publish()?;
        }
    }
    Ok(status)
}

// Cargo assembles only the trusted tools. Each command still gets a fresh
// store and an exact compiler cache key. TODO WATT-158: encode Threads in the guest compiler.
fn bundled_source() -> &'static [u8] {
    include_bytes!(concat!(env!("OUT_DIR"), "/source.wasm"))
}

pub(crate) fn bundled_compiler() -> &'static [u8] {
    include_bytes!(concat!(env!("OUT_DIR"), "/compiler.wasm"))
}

// The C0 assembler omits the WAT parser's trailing debug-name section.
// Match either exact representation, never an arbitrary module with the
// same filename. Only inspect the trusted embedded module, not guest data.
fn bundled_tool(bytes: &[u8], named: &[u8]) -> bool {
    if bytes == named {
        return true;
    }
    if !named.starts_with(bytes) {
        return false;
    }
    let mut previous_end = 8; // magic and version
    for payload in wasmparser::Parser::new(0).parse_all(named) {
        let Ok(payload) = payload else {
            return false;
        };
        if let wasmparser::Payload::CustomSection(section) = &payload {
            if section.name() == "name"
                && section.range().end == named.len()
                && previous_end == bytes.len()
            {
                return true;
            }
        }
        if let Some((_, range)) = payload.as_section() {
            previous_end = range.end;
        }
    }
    false
}

pub(crate) fn record_layout(
    compiler: Option<&[u8]>,
    text: &[u8],
    name: &str,
) -> Result<serde_json::Value> {
    type_query::validate_name(name)?;
    let bytes = compiler_record(compiler, text, "record-layout", &[name])
        .map_err(|error| anyhow::anyhow!("record layout failed: {error}"))?;
    Ok(serde_json::from_slice(&bytes)?)
}

pub(crate) fn assertion_plan(text: &[u8]) -> Result<Vec<u8>> {
    compiler_record(None, text, "assert-plan", &[])
}

// A private compiler record sees only disposable input. Stdout is
// captured separately from the location-aware compiler diagnostic.
fn compiler_record(
    compiler: Option<&[u8]>,
    text: &[u8],
    command: &str,
    extra: &[&str],
) -> Result<Vec<u8>> {
    let compiler = match compiler {
        Some(compiler) => compiler,
        None => bundled_compiler(),
    };
    let mut disk = Disk::new(Path::new(""))?;
    disk.insert("input.watt", text.to_vec())?;
    let mut args = vec![command.into(), "input.watt".into()];
    args.extend(extra.iter().map(|arg| (*arg).into()));
    let (status, child) = execute(
        Path::new("compiler.wasm"),
        &args,
        Workspace::Scoped(disk, compiler, None),
        Role::Checker,
        None,
    )?;
    let child = child.context("missing compiler query workspace")?;
    if status != 0 {
        let detail = loader::compiler_message(&child.diagnostics.unwrap_or_default());
        bail!(located_compiler_error(&detail, "input.watt"));
    }
    child.capture.context("missing compiler record")
}

// The bundled compiler ends diagnostics with an offset into its input.
// A filename may contain the marker, so use only the last occurrence.
fn located_compiler_error(message: &str, file: &str) -> crate::source::expand::Located {
    let at = message
        .rsplit_once(" near byte ")
        .and_then(|(_, n)| n.parse().ok())
        .or_else(|| {
            // A duplicate prints the rejected case first, followed by
            // the earlier declaration. Both must belong to this input.
            let (current, previous) = message.split_once('\n')?;
            previous
                .strip_prefix(file)?
                .strip_prefix(": previous case at byte ")?
                .parse::<usize>()
                .ok()?;
            current
                .strip_prefix(file)?
                .strip_prefix(": duplicate case at byte ")?
                .parse()
                .ok()
        })
        .unwrap_or_default();
    crate::source::expand::Located(at, message.into())
}

// The source tool sees only this snapshot. No host paths or provider
// grants are available, and no guest writes are published.
pub fn inspect_source(file: &str, text: &str, strict: bool, style: bool, json: bool) -> Result<u8> {
    let mut disk = Disk::new(Path::new(""))?;
    let path = "source.wasm";
    disk.insert(path, bundled_source().to_vec())?;
    let name = if crate::disk::valid(file) && !disk.exists(file) && !disk.conflicts(file) {
        file
    } else {
        "input.watt"
    };
    disk.insert(name, text.as_bytes().to_vec())?;
    let mut args = if style {
        vec!["lint".into(), name.into(), "--style".into()]
    } else {
        vec!["doc".into(), name.into(), "--format".into(), "tasks".into()]
    };
    if json {
        args.push("--json".into());
    }
    if strict {
        args.push("--strict".into());
    }
    let workspace = Workspace::Image(disk);
    let (status, _) = execute(Path::new(path), &args, workspace, Role::Plain, None)?;
    Ok(status)
}

pub enum TypedCommand {
    Build { tests: bool },
    Cover,
    Mapped,
}

// The trusted compiler uses only WAT; building the CLI needs no prior
// compiler binary.
pub fn typed(disk: Disk, source: &str, command: TypedCommand) -> Result<crate::compiler::Build> {
    typed_with_compiler(disk, source, command, bundled_compiler().to_vec())
}

pub(crate) fn typed_with_compiler(
    mut disk: Disk,
    source: &str,
    command: TypedCommand,
    compiler: Vec<u8>,
) -> Result<crate::compiler::Build> {
    // Reserve private filenames without replacing a source file.
    let mut prefix = String::new();
    while ["compiler.wasm", "module.wasm", "tests.wasm", "tests.json"]
        .iter()
        .any(|file| {
            disk.conflicts(&format!("{prefix}{file}")) || disk.exists(&format!("{prefix}{file}"))
        })
    {
        prefix.push('_');
    }
    let executable = format!("{prefix}compiler.wasm");
    let output = format!("{prefix}module.wasm");
    let suite = format!("{prefix}tests.wasm");
    let report = format!("{prefix}tests.json");
    disk.insert(&executable, compiler)?;
    let run = |disk, args: &[&str]| -> Result<Disk> {
        let args = args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>();
        let (status, mount) = execute(
            Path::new(&executable),
            &args,
            Workspace::Image(disk),
            Role::Checker,
            None,
        )?;
        let mount = mount.context("missing compiler disk")?;
        if status != 0 {
            let bytes = mount.diagnostics.unwrap_or_default();
            let message = String::from_utf8_lossy(&bytes);
            bail!(located_compiler_error(message.trim(), source));
        }
        Ok(mount.disk)
    };
    // Normalize every case even for production-only builds. Hashing both
    // binaries for an unused guest report can exhaust the compiler budget.
    // The native suite writer computes its own final artifact digests.
    let tests = if let TypedCommand::Build { tests: true } = command {
        disk = run(
            disk,
            &[
                "test",
                "--emit-wasm",
                source,
                "-o",
                &suite,
                "--module",
                &output,
                "--cases",
                &report,
            ],
        )?;
        serde_json::from_slice(disk.get(&report)?)?
    } else {
        let op = match command {
            TypedCommand::Cover => "cover",
            TypedCommand::Mapped => "mapped",
            TypedCommand::Build { .. } => "build",
        };
        disk = run(disk, &[op, source, "-o", &output])?;
        Vec::new()
    };
    let wasm = disk.get(&output)?.to_vec();
    // TODO WATT-164: verify typed EH and memory64 products on cold and warm cache routes.
    // Even when extracting inline cases, this output is the production
    // module. The runner checks it again before any instantiation.
    match command {
        TypedCommand::Build { .. } => crate::compiler::validate_for_build(&wasm)?,
        TypedCommand::Cover | TypedCommand::Mapped => validate(&wasm)?,
    }
    Ok(crate::compiler::Build {
        benchmarks: vec![],
        code_sha256: format!("{:x}", Sha256::digest(&wasm)),
        wasm,
        tests,
        rules: Default::default(),
        test_contracts: Default::default(),
    })
}

// Host policy only. Never copy these environment variables into WASI or
// accept overrides from a mounted project, a guest command or an MCP call.
pub(crate) fn allowance(key: &str, default: u64) -> Result<u64> {
    Ok(optional_allowance(key)?.unwrap_or(default))
}

fn optional_allowance(key: &str) -> Result<Option<u64>> {
    let Some(raw) = std::env::var_os(key) else {
        return Ok(None);
    };
    raw.to_str()
        .filter(|value| value.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|n| *n != 0)
        .map(Some)
        .with_context(|| format!("{key} must be a positive decimal integer"))
}

fn explain_limit() -> Result<u32> {
    u32::try_from(allowance("WATT_EXPLAIN_BYTES", 8192)?)
        .context("WATT_EXPLAIN_BYTES exceeds the unsigned 32-bit prompt length")
}

pub(crate) fn lint_limit() -> Result<u32> {
    u32::try_from(allowance("WATT_LINT_DIAGNOSTICS", 100)?)
        .context("WATT_LINT_DIAGNOSTICS exceeds the unsigned 32-bit diagnostic count")
}

/// The editor transfers one header page and decodes into an eight MiB arena.
pub(crate) fn lsp_limits() -> Result<(usize, usize)> {
    let header = allowance("WATT_LSP_HEADER_BYTES", 8192)?;
    let body = allowance("WATT_LSP_BODY_BYTES", 8 << 20)?;
    ensure!(
        header <= 65536,
        "WATT_LSP_HEADER_BYTES requested {header} bytes, maximum 65536 bytes"
    );
    ensure!(
        body <= 8 << 20,
        "WATT_LSP_BODY_BYTES requested {body} bytes, maximum 8388608 bytes"
    );
    Ok((header as usize, body as usize))
}

fn command_budget(
    compiler: bool,
    grant: Option<&ai::Grant>,
) -> Result<(FuelBudget, std::time::Duration)> {
    let mut fuel = FuelBudget::read("WATT_COMMAND_FUEL", 500_000_000)?;
    let mut millis = allowance(
        "WATT_COMMAND_TIMEOUT_MS",
        grant.map_or(30, ai::Grant::seconds) * 1000,
    )?;
    if compiler {
        fuel = FuelBudget::read("WATT_COMPILER_FUEL", fuel.limit)?;
        millis = allowance("WATT_COMPILER_TIMEOUT_MS", millis)?;
    }
    Ok((fuel, std::time::Duration::from_millis(millis)))
}

// Read the grant once. A nested command or a later phase of the same
// store may have a different budget, even with the same numeric limit.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FuelBudget {
    pub(crate) limit: u64,
    setting: &'static str,
}

impl FuelBudget {
    pub(crate) fn read(setting: &'static str, default: u64) -> Result<Self> {
        Ok(Self {
            setting,
            limit: allowance(setting, default)?,
        })
    }

    fn diagnose(self, error: impl Into<anyhow::Error>, test: Option<&str>) -> anyhow::Error {
        let error = error.into();
        // Only a typed signal from a nested store can override this grant.
        if let Some(inner) = error.downcast_ref::<FuelExhausted>() {
            anyhow::Error::new(inner.clone())
        } else if error.downcast_ref::<wasmtime::Trap>() == Some(&wasmtime::Trap::OutOfFuel) {
            anyhow::Error::new(FuelExhausted {
                budget: self,
                test: test.map(str::to_owned),
            })
        } else {
            error
        }
    }

    pub(crate) fn on_error<E: Into<anyhow::Error>>(self) -> impl Fn(E) -> anyhow::Error + Copy {
        move |error| self.diagnose(error, None)
    }
}

#[derive(Clone, Debug)]
struct FuelExhausted {
    budget: FuelBudget,
    test: Option<String>,
}

impl std::fmt::Display for FuelExhausted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(test) = &self.test {
            write!(f, "test {}: ", crate::output::single_line(test))?;
        }
        write!(
            f,
            "all fuel consumed by WebAssembly (fuel limit {}, set {} on the host)",
            self.budget.limit, self.budget.setting
        )
    }
}

impl std::error::Error for FuelExhausted {}

fn execute(
    path: &std::path::Path,
    args: &[String],
    workspace: Workspace<'_>,
    role: Role,
    grant: Option<ai::Grant>,
) -> Result<(u8, Option<Mount>)> {
    execute_command(path, args, workspace, role, grant, false)
}

fn execute_command(
    path: &Path,
    args: &[String],
    workspace: Workspace<'_>,
    role: Role,
    grant: Option<ai::Grant>,
    git: bool,
) -> Result<(u8, Option<Mount>)> {
    execute_command_with_profile(
        path,
        args,
        workspace,
        role,
        grant,
        git,
        ExecutionProfile::Deterministic,
    )
}

fn execute_command_with_profile(
    path: &Path,
    args: &[String],
    workspace: Workspace<'_>,
    role: Role,
    grant: Option<ai::Grant>,
    git: bool,
    profile: ExecutionProfile,
) -> Result<(u8, Option<Mount>)> {
    use wasmtime_wasi::{FsPerms, I32Exit, WasiCtxBuilder};
    // Only the operator's already-read exception bytes may carry a native
    // profile into WASI. Unit tests use the exact same isolated byte route.
    enum CommandProfile {
        Deterministic,
        #[cfg(any(test, feature = "native-operator-profiles"))]
        Exceptions,
    }
    let command_profile = match profile {
        ExecutionProfile::Deterministic => CommandProfile::Deterministic,
        #[cfg(any(test, feature = "native-operator-profiles"))]
        _ => {
            ensure!(
                profile == ExecutionProfile::Exceptions
                    && matches!(&workspace, Workspace::Isolated(_))
                    && role == Role::Plain
                    && grant.is_none()
                    && !git,
                "native exception execution requires a direct WASI command without host or disk grants"
            );
            CommandProfile::Exceptions
        }
    };
    // The WATTLE loader resolves its built-in compiler at the disk root.
    // A standalone WASI file with the same name is still a plain command.
    let compiler =
        role == Role::Checker || (role == Role::Child && path == Path::new("compiler.wasm"));
    // Validate host grants before the shell can execute any commands.
    let launches = if role == Role::Shell {
        suite::case_limit()?;
        lint_limit()?;
        Some(loader::LaunchBudget::from_host()?)
    } else {
        None
    };
    let (fuel, timeout) = command_budget(compiler, grant.as_ref())?;
    let name = path
        .file_name()
        .context("missing module name")?
        .to_string_lossy();
    let mut builder = WasiCtxBuilder::new();
    builder.inherit_stdio().arg(&name).args(args);
    let (executable, scoped_revision) = match &workspace {
        Workspace::Scoped(_, bytes, revision) => (Some(*bytes), *revision),
        _ => (None, None),
    };
    let (module, mount) = match workspace {
        Workspace::Isolated(bytes) => {
            let module = match command_profile {
                CommandProfile::Deterministic => load(&cache::engine(true)?, bytes)?,
                #[cfg(any(test, feature = "native-operator-profiles"))]
                CommandProfile::Exceptions => {
                    crate::compiler::validate_with_profile(bytes, profile)?;
                    let mut config = runtime_config_for(profile);
                    config.epoch_interruption(true);
                    Module::from_binary(&Engine::new(&config)?, bytes)?
                }
            };
            (module, None)
        }
        Workspace::Host(root) => {
            if let Some(dir) = root {
                builder.preopened_dir(dir, "/home", FsPerms::ReadWrite)?;
            }
            // The precheck excludes every selected profile from Host.
            let module = load(&cache::engine(true)?, &crate::read(path)?)?;
            (module, None)
        }
        Workspace::Image(disk) | Workspace::Scoped(disk, _, _) => {
            let bytes = match executable {
                Some(bytes) => bytes,
                None => disk.get(path.to_str().context("invalid command path")?)?,
            };
            // WATTLE can check the same input through a scoped checker or
            // a compiler child. Use one engine across checks and builds so
            // a mixed session can reuse compiled code. The role and path
            // alone cannot identify a tool on a writable disk.
            let bundled = (compiler && bundled_tool(bytes, bundled_compiler()))
                || bundled_tool(bytes, bundled_source());
            let engine = cache::image_engine(bundled, !git && grant.is_none())?;
            let module = load(&engine, bytes)?;
            let mut mount = Mount::new(disk);
            mount.git = git;
            if role == Role::Child {
                let dir = if name == "tools.wasm" && args.first().is_some_and(|s| s == "ls") {
                    args.get(1).map_or("", String::as_str)
                } else {
                    ""
                };
                mount.listing = if name == "tools.wasm" && args.first().is_some_and(|s| s == "list")
                {
                    mount.disk.file_names()
                } else if name == "tools.wasm"
                    && matches!(args,[op,_,_,_] if matches!(op.as_str(),"put"|"preview"))
                {
                    let source = mount.disk.get(&args[1])?;
                    let old = mount.disk.get(&args[2]).ok();
                    let same = match old {
                        None => "",
                        Some(bytes) if bytes == source => "1",
                        Some(_) => "0",
                    };
                    vec![
                        match scoped_revision {
                            Some(pin) => pin.to_owned(),
                            None => mount.disk.revision()?,
                        },
                        old.map_or(0, <[u8]>::len).to_string(),
                        source.len().to_string(),
                        same.into(),
                    ]
                } else if name == "tools.wasm" && args.first().is_some_and(|s| s == "snapshot") {
                    let mut listing = vec![mount.disk.revision()?];
                    for (path, _) in mount.disk.snapshot_sources()? {
                        listing.push(path.to_owned());
                    }
                    listing
                } else {
                    mount.disk.entries(dir)
                };
            }
            if role == Role::Library {
                mount.catalog = Some(std::io::Cursor::new(crate::library::catalog()?));
                if args.first().is_some_and(|op| op == "install") {
                    mount.listing = crate::library::destinations();
                }
            }
            if role == Role::Record {
                mount.capture = Some(Vec::new());
                if args.first().is_some_and(|arg| arg == "explain") {
                    // The private record includes two ten-digit line numbers,
                    // a dash and LF. A grant is a ceiling, never a reservation.
                    mount.allow_record(explain_limit()?);
                }
            }
            if executable.is_some() || matches!(role, Role::Inspector | Role::Record) {
                // An inspector may print a snapshot but must never consume the
                // following commands in the parent shell.
                mount.disconnect_input();
            }
            if role == Role::Checker {
                mount.diagnostics = Some(Vec::new());
                if matches!(
                    args.first().map(String::as_str),
                    Some("record-layout" | "assert-plan")
                ) {
                    mount.capture = Some(Vec::new());
                }
            }
            (module, Some(mount))
        }
    };
    let allow_ai = grant.is_some() && role != Role::Shell;
    for import in module.imports() {
        ensure!(
            loader::allows(role, import.module(), import.name())
                || (allow_ai && import.module() == ai::ABI && import.name() == "generate")
                || import.module() == "wasi_snapshot_preview1"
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
    let engine = module.engine();
    let mut store = Store::new(
        engine,
        Command {
            ai: grant,
            wasi: builder.build_p1(),
            limits: limits()?,
            launches,
            mount,
        },
    );
    store.limiter(|state| &mut state.limits);
    // Reassembling the entire compiler needs more fuel than a scalar test.
    store.set_fuel(fuel.limit)?;
    let mut linker = wasmtime::Linker::new(engine);
    if allow_ai {
        let generate_host =
            |caller: wasmtime::Caller<'_, Command>, input, length, output, capacity| {
                ai::generate(caller, input, length, output, capacity)
                    .map_err(wasmtime::Error::from_anyhow)
            };
        linker.func_wrap(ai::ABI, "generate", generate_host)?;
    }
    p1::add_to_linker_sync(&mut linker, |state: &mut Command| &mut state.wasi)?;
    if store.data().mount.is_some() {
        crate::disk_wasi::install(&mut linker)?;
        loader::install(&mut linker, role)?;
    }
    // Bound the wall clock by the host allowance, never by guest arguments.
    let _cancel = deadline(&mut store, timeout)?;
    let budget_error = fuel.on_error();
    let instance = match linker.instantiate(&mut store, &module) {
        Ok(instance) => instance,
        Err(error) => {
            // A WASI module can exit from its start section before _start
            // exists as a callable export. Only the grant-free exception
            // profile accepts this status here. Keep normal loader semantics.
            #[cfg(any(test, feature = "native-operator-profiles"))]
            if profile == ExecutionProfile::Exceptions {
                if let Some(code) = error.downcast_ref::<I32Exit>() {
                    return Ok((
                        u8::try_from(code.0).context("invalid command exit status")?,
                        store.into_data().mount,
                    ));
                }
            }
            return Err(budget_error(execution_error(profile, &mut store, error)));
        }
    };
    // A compiler opts into the case grant through a mutable i32 export.
    // Keep ordinary commands and older compiler binaries unchanged.
    if let Some(setting) = instance.get_global(&mut store, "watt_test_cases") {
        let ty = setting.ty(&store);
        if ty.mutability() == wasmtime::Mutability::Var
            && matches!(ty.content(), wasmtime::ValType::I32)
        {
            setting.set(&mut store, wasmtime::Val::I32(suite::case_limit()? as i32))?;
        }
    }
    if args.first().is_some_and(|arg| arg == "explain") {
        if let Some(setting) = instance.get_global(&mut store, "watt_explain_bytes") {
            let ty = setting.ty(&store);
            if ty.mutability() == wasmtime::Mutability::Var
                && matches!(ty.content(), wasmtime::ValType::I32)
            {
                setting.set(&mut store, wasmtime::Val::I32(explain_limit()? as i32))?;
            }
        }
    }
    if args.first().is_some_and(|arg| arg == "lint")
        || (role == Role::Child
            && args.first().is_some_and(|arg| {
                matches!(
                    arg.as_str(),
                    "checked-query" | "mapped-query" | "rejected-query" | "isolated-query"
                )
            })
            && args.get(3).is_some_and(|arg| arg == "lint"))
    {
        if let Some(setting) = instance.get_global(&mut store, "watt_lint_diagnostics") {
            let ty = setting.ty(&store);
            if ty.mutability() == wasmtime::Mutability::Var
                && matches!(ty.content(), wasmtime::ValType::I32)
            {
                setting.set(&mut store, wasmtime::Val::I32(lint_limit()? as i32))?;
            }
        }
    }
    let start = instance.get_typed_func::<(), ()>(&mut store, "_start")?;
    let status = match start
        .call(&mut store, ())
        .map_err(|error| budget_error(execution_error(profile, &mut store, error)))
    {
        Ok(()) => 0,
        Err(error) if error.is::<FuelExhausted>() || error.is::<UncaughtException>() => {
            return Err(error)
        }
        Err(error) => {
            // A typed lookup may have a lower-level Wasmtime cause. The
            // rejection carries the user-facing name and expected operation.
            if let Some(reason) = error.downcast_ref::<Rejection>() {
                bail!("{reason}");
            }
            match error.downcast_ref::<I32Exit>() {
                Some(code) => u8::try_from(code.0).context("invalid command exit status")?,
                None => return Err(error.context("command trapped")),
            }
        }
    };
    Ok((status, store.into_data().mount))
}

// Epoch ticks are shared by all stores on this engine. A nested launch
// can expire first. Only the store whose own deadline passed must trap.
fn deadline(
    store: &mut Store<Command>,
    timeout: std::time::Duration,
) -> Result<std::sync::mpsc::Sender<()>> {
    let (cancel, timer) = std::sync::mpsc::channel::<()>();
    let end = std::time::Instant::now()
        .checked_add(timeout)
        .context("command timeout exceeds the host clock range")?;
    store.set_epoch_deadline(1);
    store.epoch_deadline_callback(move |_| {
        if std::time::Instant::now() >= end {
            Err(wasmtime::Trap::Interrupt.into())
        } else {
            Ok(wasmtime::UpdateDeadline::Continue(1))
        }
    });
    let clock = store.engine().clone();
    let interrupt = move || {
        if timer.recv_timeout(timeout) == Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
            clock.increment_epoch();
        }
    };
    std::thread::Builder::new().spawn(interrupt)?;
    Ok(cancel)
}

#[cfg(test)]
#[path = "../tests/unit/host.rs"]
mod tests;

#[cfg(test)]
#[path = "../tests/unit/relaxed_simd.rs"]
mod relaxed_simd_tests;

// Exact previous native exception raw and semantic probe sources.
#[cfg(test)]
type NativeExecutionProfile = ExecutionProfile;
#[cfg(test)]
#[path = "../tests/unit/exception_native_host.rs"]
mod exception_native_host_tests;
#[cfg(test)]
#[path = "../tests/unit/exception_runtime.rs"]
mod exception_runtime_tests;
