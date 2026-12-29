//! Run each editor in a fresh interpreter with only field capabilities.
use wasmi::{
    Caller, Engine, Error, Instance, Linker, Memory, Module, Store, StoreLimits, StoreLimitsBuilder,
};
#[path = "../../../src/host/loader/editor/bridge.rs"]
mod bridge;
#[path = "../../../src/host/loader/editor/protocol.rs"]
mod protocol;
#[path = "../../../src/host/type_query.rs"]
mod type_query;
type Result<T> = std::result::Result<T, Error>;
fn fault(message: &'static str) -> Error {
    Error::new(message)
}
// Wasmi already returns the editor's error type.
fn guest_result<T>(result: Result<T>) -> Result<T> {
    result
}
fn host_error(error: Error) -> Error {
    error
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
    instantiate_driver(linker, store, bytes, &mut None)
}
fn instantiate_driver<T>(
    linker: &Linker<T>,
    store: &mut Store<T>,
    bytes: &[u8],
    compiled: &mut Option<Module>,
) -> Result<Instance> {
    let module = match compiled {
        Some(module) => module,
        None => compiled.insert(super::interpreted_module(store.engine(), bytes)?),
    };
    Ok(linker
        .instantiate(&mut *store, module)?
        .ensure_no_start(store)?)
}
/// The host supplies the saved snapshot. Only reachable sources enter a compiler call.
struct Scope {
    saved: std::collections::BTreeMap<Vec<u8>, Vec<u8>>,
    compiler: Vec<u8>,
    program: Vec<u8>,
    path: String,
    text: Vec<u8>,
    fuel: u64,
}

fn push(frame: &mut Vec<u8>, bytes: &[u8]) {
    frame.extend((bytes.len() as u32).to_le_bytes());
    frame.extend(bytes);
}

impl Scope {
    fn query(&mut self, selector: Option<&str>) -> Result<Vec<u8>> {
        self.source("query", selector.map(|key| ("--select", key)))
    }
    // Frame the active WATT tools with a disposable input and only the
    // requested output. The interpreter validates role 0 Wasm before return.
    fn compile(
        &mut self,
        command: &str,
        code: &[u8],
        files: std::collections::BTreeMap<String, Vec<u8>>,
    ) -> Result<String> {
        let mut frame = Vec::new();
        for field in [
            self.compiler.as_slice(),
            b"",
            b"compiler.wasm",
            command.as_bytes(),
            self.path.as_bytes(),
            b"-o",
            b"out.wasm",
            b"out.wasm",
            self.path.as_bytes(),
            code,
        ] {
            push(&mut frame, field);
        }
        for (path, data) in files {
            push(&mut frame, path.as_bytes());
            push(&mut frame, &data);
        }
        match super::candidate::execute(&frame, 5, 1, 0, 0, &mut self.fuel) {
            Ok(_) => Ok(String::new()),
            Err(error) => Ok(error.to_string()),
        }
    }

    fn record_layout(&mut self, name: &str) -> Result<serde_json::Value> {
        let mut frame = Vec::new();
        for field in [
            self.compiler.as_slice(),
            b"",
            b"compiler.wasm",
            b"record-layout",
            b"input.watt",
            name.as_bytes(),
            b"input.watt",
            &self.text,
        ] {
            push(&mut frame, field);
        }
        let result = super::candidate::execute(&frame, 4, 0, 0, 2, &mut self.fuel)?;
        let size = u32::from_le_bytes(result[..4].try_into().unwrap()) as usize;
        serde_json::from_slice(&result[4..4 + size]).map_err(|_| fault("invalid record layout"))
    }

    fn invoke(&mut self, verb: &str, extra: &[&str], patch: Option<&[u8]>) -> Result<Vec<u8>> {
        let mut frame = Vec::new();
        for field in [
            self.program.as_slice(),
            b"",
            b"source.wasm",
            verb.as_bytes(),
            self.path.as_bytes(),
        ] {
            push(&mut frame, field);
        }
        for arg in extra {
            push(&mut frame, arg.as_bytes());
        }
        push(&mut frame, self.path.as_bytes());
        push(&mut frame, &self.text);
        if let Some(data) = patch {
            push(&mut frame, b"change.patch.json");
            push(&mut frame, data);
        }
        let count = 3 + extra.len();
        let result = super::candidate::execute(&frame, count, 0, 0, 2, &mut self.fuel)?;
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
        saved: Default::default(),
        compiler: vec![],
        fuel: 200_000_000,
        program,
        path,
        text,
    };
    let snapshot = scope.query(None)?;
    bridge::run(engine, driver, code, scope, &snapshot, limits())
}

thread_local! {
    static FRAME_LIMITS: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((8192, 8 << 20)) };
}

#[no_mangle]
pub extern "C" fn set_lsp_limits(header: usize, body: usize) {
    assert!((1..=65536).contains(&header) && (1..=8 << 20).contains(&body));
    FRAME_LIMITS.set((header, body));
}

pub(super) fn lsp(
    engine: &Engine,
    driver: &[u8],
    program: Vec<u8>,
    compiler: Vec<u8>,
    input: &[u8],
    saved: std::collections::BTreeMap<Vec<u8>, Vec<u8>>,
) -> Result<Vec<u8>> {
    let scope = Scope {
        saved,
        compiler,
        program,
        path: "buffer.watt".into(),
        text: vec![],
        fuel: 200_000_000,
    };
    let mut buffer = vec![0; (1 << 20) - 8];
    let mut output = &mut buffer[..];
    let status = protocol::serve(
        engine,
        driver,
        scope,
        FRAME_LIMITS.get(),
        input,
        &mut output,
    )?;
    let left = output.len();
    buffer.truncate(buffer.len() - left);
    if status != 0 {
        return Err(fault("exit before shutdown"));
    }
    Ok(buffer)
}
