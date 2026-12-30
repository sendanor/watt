//! Execute an editor with no WASI, filesystem or loader imports.
use super::{source_record, Disk, Workspace};
use crate::host::{type_query, StoreLimits};
use anyhow::{ensure, Result};
use wasmtime::{Caller, Engine, Instance, Linker, Memory, Module, Store};
mod bridge;
mod protocol;

fn fault(message: &'static str) -> anyhow::Error {
    anyhow::Error::msg(message)
}

// Shared editor operations return the host's error type. Convert errors
// crossing out of the Wasmtime store only at this boundary.
fn guest_result<T>(result: wasmtime::Result<T>) -> Result<T> {
    result.map_err(anyhow::Error::from)
}

fn host_error(error: anyhow::Error) -> wasmtime::Error {
    wasmtime::Error::from_anyhow(error)
}

fn new_store(engine: &Engine) -> Result<Store<StoreLimits>> {
    let mut store = crate::host::store(engine)?;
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
    ensure!(
        !wasmparser::Parser::new(0)
            .parse_all(bytes)
            .any(|p| matches!(p, Ok(wasmparser::Payload::StartSection { .. }))),
        "editor start functions are forbidden"
    );
    let module = match compiled {
        Some(module) => module,
        None => compiled.insert(Module::from_binary(store.engine(), bytes)?),
    };
    linker
        .instantiate(store, module)
        .map_err(anyhow::Error::from)
}

/// Only the host can supply this immutable single-file query scope.
struct Scope {
    saved: std::collections::BTreeMap<Vec<u8>, Vec<u8>>,
    compiler: Vec<u8>,
    program: Vec<u8>,
    path: String,
    text: Vec<u8>,
}

impl Scope {
    fn query(&mut self, selector: Option<&str>) -> Result<Vec<u8>> {
        self.source("query", selector.map(|key| ("--select", key)))
    }
    fn compile(
        &self,
        command: &str,
        code: &[u8],
        files: std::collections::BTreeMap<String, Vec<u8>>,
    ) -> Result<String> {
        let mut disk = Disk::new(std::path::Path::new(""))?;
        disk.insert(&self.path, code.to_vec())?;
        for (path, data) in files {
            disk.insert(&path, data)?;
        }
        let args = [
            command.into(),
            self.path.clone(),
            "-o".into(),
            "out.wasm".into(),
        ];
        let (status, child) = super::execute(
            "compiler.wasm".as_ref(),
            &args,
            Workspace::Scoped(disk, &self.compiler, None),
            super::Role::Checker,
            None,
        )?;
        let child = child.ok_or(fault("missing compiler workspace"))?;
        if status != 0 {
            return Ok(super::compiler_message(
                &child.diagnostics.unwrap_or_default(),
            ));
        }
        // Only the checker executes. The editor discards the proposed target.
        crate::compiler::validate_for_build(child.disk.get("out.wasm")?)?;
        Ok(String::new())
    }

    fn record_layout(&mut self, name: &str) -> Result<serde_json::Value> {
        crate::host::record_layout(Some(&self.compiler), &self.text, name)
    }

    fn invoke(&mut self, verb: &str, extra: &[&str], patch: Option<&[u8]>) -> Result<Vec<u8>> {
        let mut input = Disk::new(std::path::Path::new(""))?;
        input.insert(&self.path, self.text.clone())?;
        if let Some(data) = patch {
            input.insert("change.patch.json", data.to_vec())?;
        }
        let mut args = vec![verb.to_string(), self.path.clone()];
        args.extend(extra.iter().map(|arg| arg.to_string()));
        let (status, record) = source_record(Workspace::Scoped(input, &self.program, None), &args)?;
        ensure!(status == 0, "cannot inspect editor source");
        Ok(record)
    }
}

pub(super) fn propose(text: &[u8], source: &[u8], path: &str, code: &[u8]) -> Result<Vec<u8>> {
    let mut scope = Scope {
        saved: Default::default(),
        compiler: vec![],
        program: source.to_vec(),
        path: path.to_owned(),
        text: text.to_vec(),
    };
    let snapshot = scope.query(None)?;
    let driver = wat::parse_str(include_str!("../../../bootstrap/editor.watt"))?;
    bridge::run(
        &crate::host::engine()?,
        &driver,
        code,
        scope,
        &snapshot,
        crate::host::limits()?,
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
        Scope {
            saved: Default::default(),
            compiler: vec![],
            program: vec![],
            path: String::new(),
            text: vec![],
        },
        &snapshot,
        crate::host::limits()?,
    )
    .unwrap_err();
    assert_eq!(
        error.downcast_ref::<wasmtime::Trap>(),
        Some(&wasmtime::Trap::UnreachableCodeReached)
    );
    Ok(())
}

pub(super) fn lsp(disk: &Disk) -> Result<u32> {
    let mut saved = std::collections::BTreeMap::new();
    for path in disk.sources("") {
        let bytes = disk.get(&path)?.to_vec();
        saved.insert(path.into_bytes(), bytes);
    }
    let scope = Scope {
        saved,
        compiler: disk.get("compiler.wasm")?.to_vec(),
        program: disk.get("source.wasm")?.to_vec(),
        path: "buffer.watt".into(),
        text: vec![],
    };
    let driver = wat::parse_str(include_str!("../../../bootstrap/editor.watt"))?;
    protocol::serve(
        &crate::host::engine()?,
        &driver,
        scope,
        crate::host::lsp_limits()?,
        std::io::stdin().lock(),
        crate::output::Stdout,
    )
}

#[test]
fn lsp_shutdown_is_local_to_one_session() -> Result<()> {
    let engine = crate::host::engine()?;
    let run = |driver: &[u8], input: &str| {
        let scope = Scope {
            saved: Default::default(),
            compiler: vec![],
            program: vec![],
            path: "buffer.watt".into(),
            text: vec![],
        };
        protocol::serve(
            &engine,
            driver,
            scope,
            (8192, 8 << 20),
            input.as_bytes(),
            std::io::sink(),
        )
    };
    let forbidden = wat::parse_str("(module (func) (start 0))")?;
    assert_eq!(
        run(&forbidden, "").unwrap_err().to_string(),
        "editor start functions are forbidden"
    );

    let driver = wat::parse_str(include_str!("../../../bootstrap/editor.watt"))?;
    let frame = |body: &str| format!("Content-Length: {}\r\n\r\n{body}", body.len());
    let shutdown = frame(r#"{"jsonrpc":"2.0","id":1,"method":"shutdown"}"#);
    let exit = frame(r#"{"jsonrpc":"2.0","method":"exit"}"#);
    assert_eq!(run(&driver, &(shutdown + &exit))?, 0);
    assert_eq!(run(&driver, &exit)?, 1);
    Ok(())
}
