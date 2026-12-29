//! Shared Wasmtime/Wasmi capability adapter. The editor and the user's
//! module live in separate stores. No guest receives the other's memory.
use super::{
    fault, host_error, instantiate, new_store, Caller, Engine, Instance, Linker, Memory, Result,
    Store, StoreLimits,
};
use serde::Deserialize;

const ABI: &str = "watt_source_v1";
const ID: usize = 65536;
const VALUE: usize = 131072;

#[derive(Deserialize)]
struct Snapshot {
    revision: String,
    symbols: Vec<Symbol>,
}

#[derive(Deserialize)]
struct Symbol {
    fields: Vec<Field>,
}

#[derive(Deserialize)]
struct Field {
    id: String,
    value: String,
}

use super::Scope;

#[derive(Deserialize)]
struct Selection {
    revision: String,
    node: Field,
}

struct Session {
    scope: Scope,
    revision: String,
    selections: std::collections::BTreeMap<String, String>,
    store: Store<StoreLimits>,
    instance: Instance,
    memory: Memory,
    limits: StoreLimits,
}

fn memory(caller: &mut Caller<'_, Session>) -> Result<Memory> {
    caller
        .get_export("memory")
        .and_then(|e| e.into_memory())
        .ok_or(fault("missing editor memory"))
}

fn copy_from(caller: &mut Caller<'_, Session>, ptr: u32, n: u32, slot: usize) -> Result<()> {
    check_size(n as usize)?;
    let memory = memory(caller)?;
    let (bytes, session) = memory.data_and_store_mut(caller);
    let slice = bytes
        .get(ptr as usize..)
        .and_then(|tail| tail.get(..n as usize))
        .ok_or(fault("invalid editor buffer"))?;
    utf8(slice)?;
    session.memory.write(&mut session.store, slot, slice)?;
    Ok(())
}

fn utf8(slice: &[u8]) -> Result<&str> {
    std::str::from_utf8(slice)
        .ok()
        .ok_or(fault("invalid editor UTF-8"))
}

fn check_size(n: usize) -> Result<()> {
    (n <= 65536)
        .then_some(())
        .ok_or(fault("editor buffer exceeds 64 KiB"))
}

fn find(mut caller: Caller<'_, Session>, ptr: u32, n: u32) -> Result<u32> {
    copy_from(&mut caller, ptr, n, ID)?;
    let s = caller.data_mut();
    // Resolve computed expressions at lookup time. Never interpret a selector
    // as a path or let a NUL truncate it at the WASI argv boundary.
    let key = utf8(&s.memory.data(&s.store)[ID..ID + n as usize])?;
    let n = if key.starts_with("(select ") {
        (!key.contains('\0'))
            .then_some(())
            .ok_or(fault("invalid selector"))?;
        if !s.selections.contains_key(key) {
            let bytes = s.scope.query(Some(key))?;
            let result: Selection = serde_json::from_slice(&bytes)
                .ok()
                .ok_or(fault("invalid selection"))?;
            (result.revision == s.revision)
                .then_some(())
                .ok_or(fault("stale selection"))?;
            check_size(result.node.id.len())?;
            s.selections.insert(key.to_owned(), result.node.id);
        }
        let id = &s.selections[key];
        s.memory.write(&mut s.store, ID, id.as_bytes())?;
        id.len() as u32
    } else {
        n
    };
    let find = s
        .instance
        .get_typed_func::<u32, u32>(&mut s.store, "find")?;
    super::guest_result(find.call(&mut s.store, n))
}

fn read(mut caller: Caller<'_, Session>, handle: u32, ptr: u32, capacity: u32) -> Result<u32> {
    let memory = memory(&mut caller)?;
    let (bytes, s) = memory.data_and_store_mut(&mut caller);
    let read = s
        .instance
        .get_typed_func::<(u32, u32), u32>(&mut s.store, "read")?;
    let n = read.call(&mut s.store, (handle, capacity))?;
    check_size(n as usize)?;
    let dest = bytes
        .get_mut(ptr as usize..)
        .and_then(|tail| tail.get_mut(..n as usize))
        .ok_or(fault("invalid editor destination"))?;
    s.memory.read(&s.store, VALUE, dest)?;
    Ok(n)
}

fn replace(mut caller: Caller<'_, Session>, handle: u32, ptr: u32, n: u32) -> Result<()> {
    copy_from(&mut caller, ptr, n, VALUE)?;
    let s = caller.data_mut();
    let replace = s
        .instance
        .get_typed_func::<(u32, u32), ()>(&mut s.store, "replace")?;
    super::guest_result(replace.call(&mut s.store, (handle, n)))
}

fn release(mut caller: Caller<'_, Session>, handle: u32) -> Result<()> {
    let s = caller.data_mut();
    let release = s
        .instance
        .get_typed_func::<u32, ()>(&mut s.store, "release")?;
    super::guest_result(release.call(&mut s.store, handle))
}

// Only the bundled WATT session writes this table. Check every range
// before extracting a proposal, including on 32-bit Wasm hosts.
fn proposals(s: &mut Session, revision: &str) -> Result<Vec<u8>> {
    let finish = s
        .instance
        .get_typed_func::<(), u32>(&mut s.store, "finish")?;
    let count = finish.call(&mut s.store, ())?;
    (count <= 256)
        .then_some(())
        .ok_or(fault("too many edits"))?;
    let bytes = s.memory.data(&s.store);
    let word = |at: usize| -> Result<usize> {
        let raw = bytes
            .get(at..)
            .and_then(|tail| tail.get(..4))
            .ok_or(fault("invalid proposal pointer"))?;
        Ok(u32::from_le_bytes(raw.try_into().unwrap()) as usize)
    };
    let text = |at: usize, n: usize| {
        let slice = bytes
            .get(at..)
            .and_then(|tail| tail.get(..n))
            .ok_or(fault("invalid proposal range"))?;
        utf8(slice)
    };
    let mut edits = Vec::new();
    let mut total = 0;
    for i in 0..count as usize {
        let slot = 2048 + 12 * i;
        let field = word(slot)?;
        (field <= bytes.len())
            .then_some(())
            .ok_or(fault("invalid field offset"))?;
        let id_len = word(field + 4)?;
        let old_len = word(field + 8)?;
        let size = word(slot + 8)?;
        check_size(id_len)?;
        check_size(old_len)?;
        check_size(size)?;
        total += id_len + old_len + size;
        (total <= 4 << 20)
            .then_some(())
            .ok_or(fault("proposal limit exceeded"))?;
        let id = text(field + 12, id_len)?;
        let old = text(field + 12 + id_len, old_len)?;
        let value = text(word(slot + 4)?, size)?;
        edits.push(serde_json::json!({"id":id,"old":old,"value":value}));
    }
    Ok(serde_json::json!({"revision":revision,"edits":edits})
        .to_string()
        .into_bytes())
}

pub(super) fn run(
    engine: &Engine,
    driver: &[u8],
    code: &[u8],
    scope: Scope,
    snapshot: &[u8],
    limits: StoreLimits,
) -> Result<Vec<u8>> {
    let snapshot: Snapshot = serde_json::from_slice(snapshot)
        .ok()
        .ok_or(fault("invalid source snapshot"))?;
    let mut store = new_store(engine)?;
    let instance = instantiate(&Linker::new(engine), &mut store, driver)?;
    let memory = instance
        .get_memory(&mut store, "memory")
        .ok_or(fault("missing field memory"))?;
    let define = instance.get_typed_func::<(u32, u32), ()>(&mut store, "define")?;
    for field in snapshot
        .symbols
        .into_iter()
        .flat_map(|symbol| symbol.fields)
    {
        check_size(field.id.len())?;
        check_size(field.value.len())?;
        memory.write(&mut store, ID, field.id.as_bytes())?;
        memory.write(&mut store, VALUE, field.value.as_bytes())?;
        let lengths = (field.id.len() as u32, field.value.len() as u32);
        define.call(&mut store, lengths)?;
    }
    let mut tool = Store::new(
        engine,
        Session {
            scope,
            revision: snapshot.revision.clone(),
            selections: Default::default(),
            store,
            instance,
            memory,
            limits,
        },
    );
    tool.limiter(|s| &mut s.limits);
    tool.set_fuel(1_000_000)?;
    let mut linker = Linker::new(engine);
    let find_host = |caller: Caller<'_, Session>, ptr, n| find(caller, ptr, n).map_err(host_error);
    linker.func_wrap(ABI, "find", find_host)?;
    let read_host = |caller: Caller<'_, Session>, handle, ptr, capacity| {
        read(caller, handle, ptr, capacity).map_err(host_error)
    };
    linker.func_wrap(ABI, "read", read_host)?;
    let replace_host = |caller: Caller<'_, Session>, handle, ptr, n| {
        replace(caller, handle, ptr, n).map_err(host_error)
    };
    linker.func_wrap(ABI, "replace", replace_host)?;
    let release_host =
        |caller: Caller<'_, Session>, handle| release(caller, handle).map_err(host_error);
    linker.func_wrap(ABI, "release", release_host)?;
    let instance = instantiate(&linker, &mut tool, code)?;
    let edit = instance.get_typed_func::<(), ()>(&mut tool, "edit")?;
    edit.call(&mut tool, ())?;
    proposals(tool.data_mut(), &snapshot.revision)
}
