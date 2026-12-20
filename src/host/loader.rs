//! Synchronous disk-only loader. A child can never grant itself a loader.
use super::{execute, Command, Role, Workspace};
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
    let disk = &state.mount.as_ref().context("missing disk")?.disk;
    let Some(name) = disk.name(index as usize) else {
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

fn launch(mut caller: Caller<'_, Command>, mode: u32, argc: u32, argv: u32) -> Result<u32> {
    let memory = memory(&mut caller)?;
    let args = arguments(memory.data(&caller), argc, argv)?;
    let state = caller.data_mut();
    let mount = state.mount.as_mut().context("missing disk")?;
    ensure!(mount.launches < 32, "shell launch limit exceeded");
    mount.launches += 1;
    let module = std::path::Path::new(&args[0]);
    let path = crate::module_name(module)?;
    match (mode, &args[1..]) {
        (0, child_args) => {
            let grant = state
                .ai
                .as_ref()
                .and_then(|g| g.for_child(path, &mount.disk));
            // A successful child replaces the in-memory snapshot. Only the
            // outermost successful shell can publish to the native disk.
            let (status, child) = execute(
                module,
                child_args,
                Workspace::Image(mount.disk.clone()),
                Role::Child,
                grant,
            )?;
            if status == 0 {
                mount.disk = child.context("missing child disk")?.disk;
            }
            Ok(status.into())
        }
        (1, []) => {
            println!("{}", super::run(mount.disk.get(path)?, "main")?);
            Ok(0)
        }
        (2, [target]) => {
            let target = crate::module_name(target.as_ref())?;
            Ok(u32::from(!super::test(
                mount.disk.get(path)?,
                mount.disk.get(target)?,
            )?))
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
