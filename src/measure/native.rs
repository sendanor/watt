//! Boundary between numeric measurements and Wasmtime. The signature is
//! obtained from the selected export before any module code can run.
use super::abi::{self, NumericType, Signature, Value};
use crate::{
    host::{Rejection, StoreLimits},
    output::single_line,
};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value as Json};
use wasmtime::{Func, Instance, Module, Store, TypedFunc, Val};

// Translate the validated engine type back to the type used by the
// compiler. Do not assign a numeric representation to a reference.
fn numeric(ty: wasmtime::ValType) -> Result<wasmparser::ValType> {
    use wasmparser::ValType as Wasm;
    use wasmtime::ValType as Host;
    Ok(match ty {
        Host::I32 => Wasm::I32,
        Host::I64 => Wasm::I64,
        Host::F32 => Wasm::F32,
        Host::F64 => Wasm::F64,
        Host::V128 => Wasm::V128,
        Host::Ref(_) => bail!("unsupported measurement value type {ty}"),
    })
}

pub(super) fn signature(module: &Module, name: &str) -> Result<Signature> {
    let Some(wasmtime::ExternType::Func(export)) = module.get_export(name) else {
        bail!(Rejection(format!(
            "failed to find function export `{}`",
            single_line(name)
        )))
    };
    let params = export.params().map(numeric).collect::<Result<Vec<_>>>()?;
    let results = export.results().map(numeric).collect::<Result<Vec<_>>>()?;
    // The profiling engine validates fixed-width SIMD and rejects relaxed
    // operators when it compiles the module, before this lookup.
    Signature::from_wasm(&wasmparser::FuncType::new(params, results), true)
}

pub(super) fn argument(value: Value) -> Val {
    match value {
        Value::I32(n) => Val::I32(n as i32),
        Value::I64(n) => Val::I64(n as i64),
        Value::F32(bits) => Val::F32(bits),
        Value::F64(bits) => Val::F64(bits),
        Value::V128(bytes) => Val::V128(u128::from_le_bytes(bytes).into()),
    }
}

pub(super) fn observation(value: Val) -> Result<Value> {
    Ok(match value {
        Val::I32(n) => Value::I32(n as u32),
        Val::I64(n) => Value::I64(n as u64),
        Val::F32(bits) => Value::F32(bits),
        Val::F64(bits) => Value::F64(bits),
        Val::V128(bits) => Value::V128(bits.as_u128().to_le_bytes()),
        _ => bail!("unexpected reference result in numeric measurement"),
    })
}

// The shared ABI parses immediates. An argument vector literal is one
// complete WAT constant, so retain the exact lane spelling between the
// operator and its closing parenthesis. Reject extra expressions or nested
// annotations instead of letting the WAT parser silently skip them.
pub(super) fn immediate(ty: NumericType, text: &str) -> Result<&str> {
    use wast::lexer::{Lexer, TokenKind::*};
    let mut items = Vec::new();
    for token in Lexer::new(text).iter(0) {
        let token = token?;
        if !matches!(token.kind, LineComment | BlockComment | Whitespace) {
            items.push(token);
        }
    }
    if ty != NumericType::V128 {
        ensure!(items.len() == 1, "expected one scalar literal");
        return Ok(text);
    }
    let [open, operator, operands @ .., close] = items.as_slice() else {
        bail!("expected one (v128.const ...) argument")
    };
    ensure!(
        open.kind == LParen
            && operator.src(text) == "v128.const"
            && close.kind == RParen
            && operands
                .iter()
                .all(|t| matches!(t.kind, Keyword | Integer(_) | Float(_))),
        "expected one (v128.const ...) argument"
    );
    Ok(&text[operator.offset + operator.len as usize..close.offset])
}

pub(super) fn type_names(types: &[NumericType]) -> Vec<&'static str> {
    types
        .iter()
        .map(|ty| match ty {
            NumericType::I32 => "i32",
            NumericType::I64 => "i64",
            NumericType::F32 => "f32",
            NumericType::F64 => "f64",
            NumericType::V128 => "v128",
        })
        .collect()
}

// Keep bits out of JSON numbers. The vector is one 128-bit word with
// lane zero in its low bits, independent of host byte order.
pub(super) fn bits(values: &[Value]) -> Vec<String> {
    values
        .iter()
        .map(|value| match value {
            Value::I32(n) | Value::F32(n) => format!("0x{n:08x}"),
            Value::I64(n) | Value::F64(n) => format!("0x{n:016x}"),
            Value::V128(bytes) => format!("0x{:032x}", u128::from_le_bytes(*bytes)),
        })
        .collect()
}

// Engines and instances are private to each pass. Cross the boundary with
// a checked signature and one packed tuple, never with store-owned values.
struct Inputs {
    signature: Signature,
    bytes: Vec<u8>,
}

impl Inputs {
    fn parse(signature: Signature, name: &str, words: &[String]) -> Result<Self> {
        let params = signature.params();
        ensure!(
            params.len() == words.len(),
            Rejection(format!(
                "failed to convert function `{}` to given type: expected {} --arg values, got {}",
                single_line(name),
                params.len(),
                words.len()
            ))
        );
        let parse = || -> Result<_> {
            let literals = params
                .iter()
                .zip(words)
                .map(|(&ty, word)| immediate(ty, word))
                .collect::<Result<Vec<_>>>()?;
            abi::parse_values(params, &literals)
        };
        let values = parse().map_err(|error| {
            Rejection(format!(
                "invalid --arg for `{}`: {}",
                single_line(name),
                single_line(&error.to_string())
            ))
        })?;
        // This is a single host tuple bounded by the validated Wasm type.
        // No Wasm linear memory or series of generated inputs is allocated.
        let mut bytes = vec![0; abi::packed_size(signature.params(), 1, usize::MAX)?];
        abi::encode_values(signature.params(), &values, &mut bytes)?;
        Ok(Self { signature, bytes })
    }

    fn values(&self) -> Result<Vec<Value>> {
        let types = self.signature.params();
        let mut row = abi::zero_values(types)?;
        abi::decode_values(types, &self.bytes, &mut row)?;
        Ok(row)
    }
}

pub(super) struct Invocation<'a> {
    pub name: &'a str,
    pub iterations: u32,
    // Only the old six-, eight- and nine-word disk requests use None.
    // Some(empty) infers the full result type for a zero-argument export.
    literals: Option<&'a [String]>,
    input: Option<Inputs>,
}

impl<'a> Invocation<'a> {
    pub fn new(name: &'a str, iterations: u32, literals: Option<&'a [String]>) -> Self {
        Self {
            name,
            iterations,
            literals,
            input: None,
        }
    }

    // Only the first pass parses the literals. Even a rewriter that keeps
    // the same tuple width must preserve the types and order of all slots.
    pub fn prepare(&mut self, module: &Module) -> Result<Option<Buffers>> {
        let Some(words) = self.literals else {
            return Ok(None);
        };
        let signature = signature(module, self.name)?;
        let input = match &mut self.input {
            Some(input) => {
                ensure!(
                    input.signature == signature,
                    "profile export signature changed"
                );
                input
            }
            slot @ None => slot.insert(Inputs::parse(signature, self.name, words)?),
        };
        // Keep the existing () -> i32 invocation and report byte format.
        if input.signature.params().is_empty() && input.signature.results() == [NumericType::I32] {
            return Ok(None);
        }
        let arguments = input.values()?.into_iter().map(argument).collect();
        // Wasmtime overwrites every result slot on success. A zero-result
        // function still receives one call per iteration.
        let row = vec![Val::I32(0); input.signature.results().len()];
        Ok(Some(Buffers {
            arguments,
            results: vec![row; self.iterations as usize],
        }))
    }
}

pub(super) struct Buffers {
    arguments: Vec<Val>,
    results: Vec<Vec<Val>>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Results {
    Legacy(Vec<i32>),
    Numeric(Vec<Vec<Value>>),
}

pub(super) enum Bound {
    Legacy(TypedFunc<(), i32>, Vec<i32>),
    Numeric(Func, Buffers),
}

impl Bound {
    pub fn bind(
        invocation: &Invocation,
        buffers: Option<Buffers>,
        instance: &Instance,
        store: &mut Store<StoreLimits>,
    ) -> Result<Self> {
        Ok(match buffers {
            None => Self::Legacy(
                crate::host::entry_point(instance, store, invocation.name)?,
                Vec::with_capacity(invocation.iterations as usize),
            ),
            Some(buffers) => Self::Numeric(
                instance
                    .get_func(store, invocation.name)
                    .context("missing checked profile export")?,
                buffers,
            ),
        })
    }

    pub fn run(&mut self, store: &mut Store<StoreLimits>, iterations: u32) -> Result<()> {
        match self {
            Self::Legacy(function, results) => {
                for _ in 0..iterations {
                    results.push(function.call(&mut *store, ())?);
                }
            }
            Self::Numeric(function, buffers) => {
                for results in &mut buffers.results {
                    function.call(&mut *store, &buffers.arguments, results)?;
                }
            }
        }
        Ok(())
    }

    // Decode raw values only after the clock stops. The comparison uses
    // integer bit patterns so a signed zero or NaN payload change is visible.
    pub fn finish(self) -> Result<Results> {
        Ok(match self {
            Self::Legacy(_, results) => Results::Legacy(results),
            Self::Numeric(_, buffers) => Results::Numeric(
                buffers
                    .results
                    .into_iter()
                    .map(|row| row.into_iter().map(observation).collect())
                    .collect::<Result<Vec<_>>>()?,
            ),
        })
    }
}

impl Results {
    pub fn report(&self, invocation: &Invocation, mut report: Json) -> Result<Json> {
        match self {
            Self::Legacy(results) => report["results"] = json!(results),
            Self::Numeric(rows) => {
                let input = invocation
                    .input
                    .as_ref()
                    .context("missing profile signature")?;
                report["format"] = json!("watt.profile.v2");
                report["signature"] = json!({
                    "params": type_names(input.signature.params()),
                    "results": type_names(input.signature.results())
                });
                report["args"] = json!(bits(&input.values()?));
                report["results"] = json!(rows.iter().map(|row| bits(row)).collect::<Vec<_>>());
            }
        }
        Ok(report)
    }

    pub fn summary(&self, report: &Json) -> String {
        match self {
            Self::Legacy(values) => format!("results={values:?}"),
            Self::Numeric(_) => format!(
                "format=watt.profile.v2 signature={} args={} results={}",
                report["signature"], report["args"], report["results"]
            ),
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/measure_numeric.rs"]
mod tests;
