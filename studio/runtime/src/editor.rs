//! Run each editor in a fresh interpreter with only field capabilities.
use wasmi::{
    Caller, Engine, Error, Instance, Linker, Memory, Module, Store, StoreLimits, StoreLimitsBuilder,
};
#[path = "../../../src/host/loader/editor/bridge.rs"]
mod bridge;
#[path = "../../../src/host/loader/editor/protocol.rs"]
mod protocol;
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
/// Only the host can supply this immutable single-file query scope.
struct Scope {
    program: Vec<u8>,
    path: String,
    text: Vec<u8>,
    fuel: u64,
}

impl Scope {
    fn query(&mut self, selector: Option<&str>) -> Result<Vec<u8>> {
        self.source("query", selector.map(|key| ("--select", key)))
    }
    fn source(&mut self, verb: &str, selector: Option<(&str, &str)>) -> Result<Vec<u8>> {
        // Role 2 is the existing read-only source tool. It cannot invoke
        // another editor. Each query receives one file and no output grants.
        let mut frame = Vec::new();
        let mut push = |bytes: &[u8]| {
            frame.extend((bytes.len() as u32).to_le_bytes());
            frame.extend(bytes);
        };
        push(&self.program);
        push(b"");
        push(b"source.wasm");
        push(verb.as_bytes());
        push(self.path.as_bytes());
        if let Some((option, key)) = selector {
            push(option.as_bytes());
            push(key.as_bytes());
        }
        push(self.path.as_bytes());
        push(&self.text);
        let result = super::candidate::execute(
            &frame,
            if selector.is_some() { 5 } else { 3 },
            0,
            0,
            2,
            &mut self.fuel,
        )?;
        // With no outputs the first framed value is stdout.
        let size = u32::from_le_bytes(result[..4].try_into().unwrap()) as usize;
        Ok(result[4..4 + size].to_vec())
    }
}

pub(super) fn run(
    engine: &Engine,
    driver: &[u8],
    code: &[u8],
    program: Vec<u8>,
    path: String,
    text: Vec<u8>,
) -> Result<Vec<u8>> {
    let mut scope = Scope {
        fuel: 200_000_000,
        program,
        path,
        text,
    };
    let snapshot = scope.query(None)?;
    bridge::run(engine, driver, code, scope, &snapshot, limits())
}

pub(super) fn lsp(
    engine: &Engine,
    driver: &[u8],
    program: Vec<u8>,
    input: &[u8],
) -> Result<Vec<u8>> {
    let scope = Scope {
        program,
        path: "buffer.watt".into(),
        text: vec![],
        fuel: 200_000_000,
    };
    let mut buffer = vec![0; (1 << 20) - 8];
    let mut output = &mut buffer[..];
    let status = protocol::serve(engine, driver, scope, input, &mut output)?;
    let left = output.len();
    buffer.truncate(buffer.len() - left);
    if status != 0 {
        return Err(fault("exit before shutdown"));
    }
    Ok(buffer)
}
