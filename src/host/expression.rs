//! One import-free numeric call. The native and guest REPLs supply their
//! own compiled modules. Nothing in the store survives a line.
use super::{engine, load, pure_store, validate};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};

fn float(n: f64) -> Value {
    if n.is_nan() {
        json!("nan")
    } else if n == f64::INFINITY {
        json!("inf")
    } else if n == f64::NEG_INFINITY {
        json!("-inf")
    } else {
        json!(n)
    }
}

pub(crate) fn failure(e: anyhow::Error) -> Value {
    let kind = match e.downcast_ref::<wasmtime::Trap>() {
        Some(wasmtime::Trap::OutOfFuel) => "budget",
        Some(_) => "trap",
        None => "diagnostic",
    };
    json!({"kind":kind,"message":format!("{e:#}")})
}

pub(crate) fn run(wasm: &[u8], check_only: bool) -> Result<Value> {
    validate(wasm)?;
    let engine = engine()?;
    let module = load(&engine, wasm)?;
    ensure!(module.imports().len() == 0, "expression has imports");
    let signature = module
        .get_export("main")
        .and_then(|export| export.func().cloned())
        .context("missing main")?;
    let mut types = signature.results();
    let ty = types.next().context("missing result")?.to_string();
    ensure!(
        signature.params().len() == 0
            && types.len() == 0
            && matches!(ty.as_str(), "i32" | "i64" | "f32" | "f64"),
        "expected a numeric expression"
    );
    if check_only {
        return Ok(json!({"kind":"type","type":ty}));
    }
    // REPL responses classify the original trap as a structured budget result.
    let (mut store, _) = pure_store(&engine, "WATT_RUN_FUEL")?;
    let instance = wasmtime::Instance::new(&mut store, &module, &[])?;
    let f = instance
        .get_func(&mut store, "main")
        .context("missing main")?;
    let mut results = [wasmtime::Val::I32(0)];
    f.call(&mut store, &[], &mut results)?;
    let value = match results[0] {
        wasmtime::Val::I32(n) => json!(n),
        wasmtime::Val::I64(n) => json!(n),
        wasmtime::Val::F32(n) => float(f32::from_bits(n).into()),
        v => float(v.f64().context("expected a numeric result")?),
    };
    Ok(json!({"kind":"value","type":ty,"value":value}))
}
