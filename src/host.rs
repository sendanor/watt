//! Only explicit command invocations receive WASI capabilities.
use crate::{compiler::validate, disk::Disk, disk_wasi::Mount};
use anyhow::{bail, ensure, Context, Result};
use std::path::Path;
use wasmtime::{
    Config, Engine, ExternType, FuncType, Instance, Module, Store, StoreLimits, StoreLimitsBuilder,
};
use wasmtime_wasi::preview1;

mod loader;

#[derive(Clone, Copy, PartialEq)]
enum Role {
    Plain,
    Shell,
    Child,
    Checker,
}

pub struct Command {
    wasi: preview1::WasiP1Ctx,
    limits: StoreLimits,
    pub mount: Option<Mount>,
}

pub enum Workspace<'a> {
    Host(Option<&'a std::path::Path>),
    Image(Disk),
}

pub(crate) fn engine() -> Result<Engine> {
    Engine::new(Config::new().consume_fuel(true))
}

pub(crate) fn limits() -> StoreLimits {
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
    ensure!(suite.exports().len() <= 1024, "suite exceeds test limit");
    for export in suite.exports() {
        let name = export.name();
        ensure!(name.len() <= 512, "test name too long");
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
    path: &std::path::Path,
    args: &[String],
    workspace: Workspace<'_>,
    shell: bool,
) -> Result<u8> {
    let role = if shell { Role::Shell } else { Role::Plain };
    let (status, mount) = execute(path, args, workspace, role)?;
    if status == 0 {
        if let Some(mount) = mount {
            mount.disk.publish()?;
        }
    }
    Ok(status)
}

// Assemble the trusted compiler source with the seed assembler. Its own
// source uses only WAT, so the first build needs no prior compiler binary.
pub fn typed(mut disk: Disk, source: &str, cases: bool) -> Result<crate::compiler::Build> {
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
    disk.insert(
        &executable,
        wat::parse_str(include_str!("../bootstrap/compiler.watt"))?,
    )?;
    let run = |disk, args: &[&str]| -> Result<Disk> {
        let args = args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>();
        let (status, mount) = execute(
            Path::new(&executable),
            &args,
            Workspace::Image(disk),
            Role::Checker,
        )?;
        let mount = mount.context("missing compiler disk")?;
        ensure!(
            status == 0,
            "{}",
            String::from_utf8_lossy(&mount.diagnostics.unwrap_or_default()).trim()
        );
        Ok(mount.disk)
    };
    disk = run(disk, &["build", source, "-o", &output])?;
    let wasm = disk.get(&output)?.to_vec();
    validate(&wasm)?;
    let tests = if cases {
        disk = run(
            disk,
            &[
                "test",
                "--emit-wasm",
                source,
                "-o",
                &suite,
                "--report",
                &report,
            ],
        )?;
        serde_json::from_slice::<crate::suite::Report>(disk.get(&report)?)?.tests
    } else {
        Vec::new()
    };
    Ok(crate::compiler::Build { wasm, tests })
}

fn execute(
    path: &std::path::Path,
    args: &[String],
    workspace: Workspace<'_>,
    role: Role,
) -> Result<(u8, Option<Mount>)> {
    use wasmtime_wasi::{DirPerms, FilePerms, I32Exit, WasiCtxBuilder};
    let engine = Engine::new(Config::new().consume_fuel(true).epoch_interruption(true))?;
    let name = path
        .file_name()
        .context("missing module name")?
        .to_string_lossy();
    let mut builder = WasiCtxBuilder::new();
    builder.inherit_stdio().arg(name).args(args);
    let (module, mount) = match workspace {
        Workspace::Host(root) => {
            if let Some(dir) = root {
                builder.preopened_dir(dir, "/home", DirPerms::all(), FilePerms::all())?;
            }
            (load(&engine, &crate::read(path)?)?, None)
        }
        Workspace::Image(disk) => {
            let bytes = disk.get(path.to_str().context("invalid command path")?)?;
            let module = load(&engine, bytes)?;
            let mut mount = Mount::new(disk);
            if role == Role::Checker {
                mount.diagnostics = Some(Vec::new());
            }
            (module, Some(mount))
        }
    };
    for import in module.imports() {
        ensure!(
            loader::allows(role, import.module(), import.name())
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
    let mut store = Store::new(
        &engine,
        Command {
            wasi: builder.build_p1(),
            limits: limits(),
            mount,
        },
    );
    store.limiter(|state| &mut state.limits);
    // Reassembling the entire compiler needs more fuel than a scalar test.
    store.set_fuel(500_000_000)?;
    let mut linker = wasmtime::Linker::new(&engine);
    preview1::add_to_linker_sync(&mut linker, |state: &mut Command| &mut state.wasi)?;
    if store.data().mount.is_some() {
        crate::disk_wasi::install(&mut linker)?;
        loader::install(&mut linker, role)?;
    }
    // Interrupt guest execution after 30 seconds. Dropping the sender on
    // return wakes the timer immediately. Blocking host I/O is outside Wasm.
    store.set_epoch_deadline(1);
    let _cancel = start_timer(&engine, std::time::Duration::from_secs(30))?;
    let instance = linker.instantiate(&mut store, &module)?;
    let start = instance.get_typed_func::<(), ()>(&mut store, "_start")?;
    let status = match start.call(&mut store, ()) {
        Ok(()) => 0,
        Err(error) => match error.downcast_ref::<I32Exit>() {
            Some(code) => u8::try_from(code.0).context("invalid command exit status")?,
            None => return Err(error.context("command trapped")),
        },
    };
    Ok((status, store.into_data().mount))
}

fn start_timer(
    engine: &Engine,
    timeout: std::time::Duration,
) -> Result<std::sync::mpsc::Sender<()>> {
    let (cancel, timer) = std::sync::mpsc::channel::<()>();
    let clock = engine.clone();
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
