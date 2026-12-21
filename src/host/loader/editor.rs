//! Execute an editor with no WASI, filesystem or loader imports.
use super::{source_record, Disk, Workspace};
use anyhow::{ensure, Result};
use wasmtime::{Caller, Engine, Instance, Linker, Memory, Module, Store, StoreLimits};
mod bridge;

fn fault(message: &'static str) -> anyhow::Error {
    anyhow::Error::msg(message)
}

fn new_store(engine: &Engine) -> Result<Store<StoreLimits>> {
    let mut store = crate::host::store(engine)?;
    store.set_fuel(200_000_000)?;
    Ok(store)
}

fn instantiate<T>(linker: &Linker<T>, store: &mut Store<T>, bytes: &[u8]) -> Result<Instance> {
    ensure!(
        !wasmparser::Parser::new(0)
            .parse_all(bytes)
            .any(|p| matches!(p, Ok(wasmparser::Payload::StartSection { .. }))),
        "editor start functions are forbidden"
    );
    let module = Module::from_binary(store.engine(), bytes)?;
    linker.instantiate(store, &module)
}

pub(super) fn propose(input: Disk, source: &[u8], path: &str, code: &[u8]) -> Result<Vec<u8>> {
    let args = ["query".to_string(), path.to_owned()];
    let (status, snapshot) = source_record(Workspace::Scoped(input, source, None), &args)?;
    ensure!(status == 0, "cannot inspect editor source");
    let driver = wat::parse_str(include_str!("../../../bootstrap/editor.watt"))?;
    bridge::run(
        &crate::host::engine()?,
        &driver,
        code,
        &snapshot,
        crate::host::limits(),
    )
}

#[test]
fn oversized_field_table_aborts_before_editor_instantiation() -> Result<()> {
    // Each field fits the transfer window. Together with the record headers
    // they exceed the WATT session's 4 MiB immutable field arena.
    let fields = (0..64)
        .map(|index| serde_json::json!({"id":index.to_string(),"value":"a".repeat(65536)}))
        .collect::<Vec<_>>();
    let snapshot = serde_json::to_vec(&serde_json::json!({
        "revision":"test", "symbols":[{"fields": fields}]
    }))?;
    let driver = wat::parse_str(include_str!("../../../bootstrap/editor.watt"))?;
    let error = bridge::run(
        &crate::host::engine()?,
        &driver,
        b"never instantiated",
        &snapshot,
        crate::host::limits(),
    )
    .unwrap_err();
    assert_eq!(
        error.downcast_ref::<wasmtime::Trap>(),
        Some(&wasmtime::Trap::UnreachableCodeReached)
    );
    Ok(())
}
