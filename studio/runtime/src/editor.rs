//! Run each editor in a fresh interpreter with only field capabilities.
use wasmi::{
    Caller, Engine, Error, Instance, Linker, Memory, Module, Store, StoreLimits, StoreLimitsBuilder,
};
#[path = "../../../src/host/loader/editor/bridge.rs"]
mod bridge;
type Result<T> = std::result::Result<T, Error>;
fn fault(message: &'static str) -> Error {
    Error::new(message)
}
fn limits() -> StoreLimits {
    StoreLimitsBuilder::new()
        .memory_size(16 << 20)
        .table_elements(4096)
        .memories(1)
        .tables(1)
        .instances(1)
        .build()
}
fn new_store(engine: &Engine) -> Result<Store<StoreLimits>> {
    let mut store = Store::new(engine, limits());
    store.limiter(|s| s);
    store.set_fuel(200_000_000)?;
    Ok(store)
}
fn instantiate<T>(linker: &Linker<T>, store: &mut Store<T>, bytes: &[u8]) -> Result<Instance> {
    let m = Module::new(store.engine(), bytes)?;
    Ok(linker
        .instantiate(&mut *store, &m)?
        .ensure_no_start(store)?)
}
pub(super) fn run(engine: &Engine, driver: &[u8], code: &[u8], snapshot: &[u8]) -> Result<Vec<u8>> {
    bridge::run(engine, driver, code, snapshot, limits())
}
