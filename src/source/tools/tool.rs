//! An editor gets exactly one snapshot. It can propose replacements but
//! cannot open a path, spawn a process, or commit a change itself.
use super::{
    edit::{Edit, Patch},
    *,
};
use crate::host::StoreLimits;
use wasmtime::{Caller, Linker, Memory, Module, Store};

const ABI: &str = "watt_source_v1";

struct State {
    limits: StoreLimits,
    text: String,
    snapshot: Snapshot,
    handles: Vec<Option<Field>>,
    budget: usize,
    changes: Vec<Edit>,
}

fn memory(caller: &mut Caller<'_, State>) -> Result<Memory> {
    caller
        .get_export("memory")
        .and_then(|e| e.into_memory())
        .context("tool needs memory")
}

fn string(caller: &mut Caller<'_, State>, ptr: u32, len: u32) -> Result<String> {
    ensure!(len <= 65536, "source buffer exceeds 64 KiB");
    let mut bytes = vec![0; len as usize];
    memory(caller)?.read(caller, ptr as usize, &mut bytes)?;
    Ok(String::from_utf8(bytes)?)
}

fn find(mut caller: Caller<'_, State>, ptr: u32, len: u32) -> Result<u32> {
    let id = string(&mut caller, ptr, len)?;
    let state = caller.data_mut();
    ensure!(state.handles.len() < 256, "lookup limit exceeded");
    let value = if id.starts_with("(select ") {
        edit::operand(&Tree::parse(&state.text)?, &state.snapshot, &id)?
    } else {
        lookup(&state.snapshot, &id)?
    };
    state.handles.push(Some(value.clone()));
    Ok(state.handles.len() as u32)
}

fn lookup<'a>(snapshot: &'a Snapshot, id: &str) -> Result<&'a Field> {
    let mut matches = snapshot
        .symbols
        .iter()
        .flat_map(|s| &s.fields)
        .filter(|field| field.id == id);
    let field = matches.next().context("unknown field")?;
    ensure!(matches.next().is_none(), "ambiguous field");
    Ok(field)
}

fn field(state: &mut State, id: u32) -> Result<&mut Option<Field>> {
    state
        .handles
        .get_mut(id.wrapping_sub(1) as usize)
        .filter(|v| v.is_some())
        .context("invalid field handle")
}

fn release(mut caller: Caller<'_, State>, id: u32) -> Result<()> {
    *field(caller.data_mut(), id)? = None;
    Ok(())
}

fn read(mut caller: Caller<'_, State>, id: u32, ptr: u32, cap: u32) -> Result<u32> {
    let state = caller.data_mut();
    let value = field(state, id)?
        .as_ref()
        .context("missing value")?
        .value
        .clone();
    state.budget = state
        .budget
        .checked_sub(value.len() + 1)
        .context("read limit exceeded")?;
    ensure!(value.len() <= cap as usize, "short source buffer");
    memory(&mut caller)?.write(&mut caller, ptr as usize, value.as_bytes())?;
    Ok(value.len() as u32)
}

fn replace(mut caller: Caller<'_, State>, id: u32, ptr: u32, len: u32) -> Result<()> {
    ensure!(caller.data().changes.len() < 256, "edit limit exceeded");
    let field = field(caller.data_mut(), id)?
        .as_ref()
        .context("missing field")?
        .clone();
    let value = string(&mut caller, ptr, len)?;
    caller.data_mut().changes.push(Edit {
        id: field.id,
        old: field.value,
        value,
    });
    Ok(())
}

pub(super) fn run(bytes: &[u8], view: &Snapshot, text: &str) -> Result<Patch> {
    compiler::validate(bytes)?;
    let engine = host::engine()?;
    let module = Module::from_binary(&engine, bytes)?;
    let mut linker = Linker::new(&engine);
    let find_host = |caller: Caller<'_, State>, ptr, len| {
        find(caller, ptr, len).map_err(wasmtime::Error::from_anyhow)
    };
    linker.func_wrap(ABI, "find", find_host)?;
    let read_host = |caller: Caller<'_, State>, id, ptr, cap| {
        read(caller, id, ptr, cap).map_err(wasmtime::Error::from_anyhow)
    };
    linker.func_wrap(ABI, "read", read_host)?;
    let release_host =
        |caller: Caller<'_, State>, id| release(caller, id).map_err(wasmtime::Error::from_anyhow);
    linker.func_wrap(ABI, "release", release_host)?;
    let replace_host = |caller: Caller<'_, State>, id, ptr, len| {
        replace(caller, id, ptr, len).map_err(wasmtime::Error::from_anyhow)
    };
    linker.func_wrap(ABI, "replace", replace_host)?;
    let mut store = Store::new(
        &engine,
        State {
            limits: host::limits()?,
            text: text.into(),
            snapshot: view.clone(),
            handles: vec![],
            budget: 4 << 20,
            changes: vec![],
        },
    );
    store.limiter(|s| &mut s.limits);
    store.set_fuel(1_000_000)?;
    let instance = linker.instantiate(&mut store, &module)?;
    let edit = instance.get_typed_func::<(), ()>(&mut store, "edit")?;
    edit.call(&mut store, ())?;
    Ok(Patch {
        revision: view.revision.clone(),
        edits: store.into_data().changes,
    })
}
