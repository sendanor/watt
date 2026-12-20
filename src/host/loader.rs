//! Synchronous disk-only loader. A child can never grant itself a loader.
use super::{execute, Command, Disk, Mount, Role, Workspace};
use anyhow::{bail, ensure, Context, Result};
use wasmtime::{Caller, Linker, Memory};

const ABI: &str = "watt_host_v1";

pub(super) fn allows(role: Role, module: &str, name: &str) -> bool {
    module == ABI
        && matches!(
            (role, name),
            (Role::Shell, "launch") | (Role::Child, "name")
        )
}

fn memory(caller: &mut Caller<'_, Command>) -> Result<Memory> {
    caller
        .get_export("memory")
        .and_then(|e| e.into_memory())
        .context("missing guest memory")
}

fn name(mut caller: Caller<'_, Command>, index: u32, out: u32) -> Result<u32> {
    let memory = memory(&mut caller)?;
    let (bytes, state) = memory.data_and_store_mut(&mut caller);
    let listing = &state.mount.as_ref().context("missing disk")?.listing;
    let Some(name) = listing.get(index as usize) else {
        return Ok(0);
    };
    bytes
        .get_mut(out as usize..)
        .and_then(|tail| tail.get_mut(..name.len()))
        .context("invalid name buffer")?
        .copy_from_slice(name.as_bytes());
    Ok(name.len() as u32)
}

fn arguments(bytes: &[u8], argc: u32, argv: u32) -> Result<Vec<String>> {
    ensure!((1..=64).contains(&argc), "invalid loader argument count");
    let table = bytes
        .get(argv as usize..)
        .and_then(|tail| tail.get(..argc as usize * 4))
        .context("invalid loader argument table")?;
    let mut available = 3584;
    let mut args = Vec::new();
    for word in table.as_chunks::<4>().0 {
        let start = u32::from_le_bytes(*word) as usize;
        let arg = bytes.get(start..).context("invalid argument pointer")?;
        let n = arg
            .iter()
            .take(available)
            .position(|c| *c == 0)
            .context("invalid or oversized arguments")?;
        available -= n + 1;
        args.push(std::str::from_utf8(&arg[..n])?.into());
    }
    Ok(args)
}

// Paths always stay on the mounted disk. Check each component before
// following .. so that nonexistent and file parents cannot be traversed.
fn resolve(disk: &Disk, cwd: &str, path: &str) -> Result<String> {
    let mut base = cwd.to_owned();
    let mut parts = path.split('/');
    if path.starts_with('/') {
        parts.next();
        ensure!(parts.next() == Some("home"), "only /home is mounted");
        base.clear();
    }
    for part in parts {
        ensure!(disk.is_dir(&base), "directory not found");
        match part {
            "" | "." => {}
            ".." => {
                ensure!(!base.is_empty(), "path escapes /home");
                base.truncate(base.rfind('/').unwrap_or(0));
            }
            _ => {
                if !base.is_empty() {
                    base.push('/');
                }
                base.push_str(part);
            }
        }
    }
    ensure!(base.is_empty() || disk.accepts(&base), "invalid disk path");
    Ok(base)
}

fn capability(mount: &mut Mount, args: &[String]) -> Result<u32> {
    let disk = &mut mount.disk;
    match (args[0].as_str(), &args[1..]) {
        ("pwd", []) => println!(
            "/home{}",
            if mount.cwd.is_empty() {
                String::new()
            } else {
                format!("/{}", mount.cwd)
            }
        ),
        ("cd", paths) if paths.len() <= 1 => {
            let path = resolve(
                disk,
                &mount.cwd,
                paths.first().map_or("/home", String::as_str),
            )?;
            ensure!(disk.is_dir(&path), "directory not found");
            mount.cwd = path;
        }
        ("mkdir" | "rmdir", [name]) => {
            let path = resolve(disk, &mount.cwd, name)?;
            ensure!(
                path != mount.cwd && !mount.cwd.starts_with(&format!("{path}/")),
                "cannot remove working directory"
            );
            disk.directory_change(&path, args[0] == "mkdir")?;
        }
        ("library", ops) => crate::library::mounted(disk, ops)?,
        _ => bail!(
            "unsupported host capability or invalid arguments: {}",
            args[0]
        ),
    }
    Ok(0)
}

// The scalar ABI is intentionally separate from the WASI loader.
fn scalar(bytes: &[u8], args: &[String]) -> Result<()> {
    let engine = super::engine()?;
    let module = super::load(&engine, bytes)?;
    invoke_scalar(&module, args)
}

fn invoke_scalar(module: &wasmtime::Module, args: &[String]) -> Result<()> {
    let mut store = super::store(module.engine())?;
    let instance = wasmtime::Instance::new(&mut store, module, &[])?;
    let function = instance
        .get_func(&mut store, &args[0])
        .context("function not exported")?;
    let signature = function.ty(&store);
    ensure!(
        signature.params().len() == args.len() - 1,
        "wrong argument count"
    );
    let mut values = Vec::new();
    for (ty, word) in signature.params().zip(&args[1..]) {
        use wasmtime::{Val, ValType};
        values.push(match ty {
            ValType::I32 => Val::I32(word.parse()?),
            ValType::I64 => Val::I64(word.parse()?),
            ValType::F32 => Val::F32(word.parse::<f32>()?.to_bits()),
            ValType::F64 => Val::F64(word.parse::<f64>()?.to_bits()),
            _ => bail!("expected scalar argument"),
        });
    }
    let mut results = vec![wasmtime::Val::I32(0); signature.results().len()];
    function.call(&mut store, &values, &mut results)?;
    let mut output = Vec::new();
    for value in results {
        use wasmtime::Val;
        output.push(match value {
            Val::I32(n) => n.to_string(),
            Val::I64(n) => n.to_string(),
            Val::F32(n) => f32::from_bits(n).to_string(),
            Val::F64(n) => f64::from_bits(n).to_string(),
            _ => bail!("expected scalar result"),
        });
    }
    println!("{}", output.join(" "));
    Ok(())
}

fn launch(mut caller: Caller<'_, Command>, mode: u32, argc: u32, argv: u32) -> Result<u32> {
    let memory = memory(&mut caller)?;
    let mut args = arguments(memory.data(&caller), argc, argv)?;
    let state = caller.data_mut();
    let mount = state.mount.as_mut().context("missing disk")?;
    ensure!(mount.launches < 32, "shell launch limit exceeded");
    mount.launches += 1;
    if mode == 3 {
        return capability(mount, &args);
    }
    ensure!(matches!(mode,0..=2|4..=6), "invalid loader request");
    let temporary = mode >= 4;
    let kind = mode & 3;
    let directory = &mount.cwd;
    let local = |s: &str| resolve(&mount.disk, directory, s);
    // Keep tool binaries rooted at /home, even after cd. Explicit exec
    // arguments belong to the child, except for the known tool ABIs.
    match (kind, args[0].as_str()) {
        (0, "tools.wasm") if args.len() >= 2 => {
            if args.get(1).is_some_and(|s| s == "ls") {
                let dir = local(args.get(2).map_or(".", String::as_str))?;
                ensure!(mount.disk.is_dir(&dir), "directory not found");
                if args.len() == 2 {
                    args.push(dir);
                } else {
                    args[2] = dir;
                }
            } else {
                for input in &mut args[2..] {
                    *input = local(input)?;
                }
            }
        }
        (0, "source.wasm") if args.len() >= 3 => {
            args[2] = local(&args[2])?;
        }
        (0, "compiler.wasm") => {
            let source = if args.get(1).is_some_and(|s| s == "test") {
                3
            } else {
                2
            };
            for index in (source..args.len()).step_by(2) {
                args[index] = local(&args[index])?;
            }
        }
        _ => {
            args[0] = local(&args[0])?;
            if kind == 2 && args.len() == 2 {
                args[1] = local(&args[1])?;
            }
        }
    }
    if temporary && kind == 0 && args.get(1).is_some_and(|s| s == "build") {
        mount.scratch = Some(mount.disk.clone());
    }
    let disk = if temporary {
        mount.scratch.as_mut().context("missing temporary build")?
    } else {
        &mut mount.disk
    };
    let module = std::path::Path::new(&args[0]);
    let path = crate::module_name(module)?;
    match (kind, &args[1..]) {
        (0, child_args) => {
            let grant = state.ai.as_ref().and_then(|g| g.for_child(path, disk));
            let (status, child) = execute(
                module,
                child_args,
                Workspace::Image(disk.clone()),
                Role::Child,
                grant,
            )?;
            if status == 0 {
                *disk = child.context("missing child disk")?.disk;
            }
            Ok(status.into())
        }
        (1, []) => {
            println!("{}", super::run(disk.get(path)?, "main")?);
            Ok(0)
        }
        (1, call) => {
            scalar(disk.get(path)?, call)?;
            Ok(0)
        }
        (2, [target]) => {
            let target = crate::module_name(target.as_ref())?;
            Ok(u32::from(!super::test(disk.get(path)?, disk.get(target)?)?))
        }
        _ => bail!("invalid loader request"),
    }
}

pub(super) fn install(linker: &mut Linker<Command>, role: Role) -> Result<()> {
    match role {
        Role::Plain | Role::Checker => {}
        Role::Shell => {
            // Store-local counter, shared by every launch from this shell.
            linker.func_wrap(ABI, "launch", launch)?;
        }
        Role::Child => {
            linker.func_wrap(ABI, "name", name)?;
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "../../tests/unit/loader.rs"]
mod tests;
