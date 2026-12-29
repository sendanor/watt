//! Wasmi owns the values for one pass. Each pass gets fresh argument and
//! result buffers. Only numeric bit patterns cross back to the Worker.
use super::ProgramLimits;
use serde_json::{json, Value};
use wasmi::{core::ValType, Func, ResumableCall, ResumableCallHostTrap, Store, Val};

type Error = Box<dyn std::error::Error>;

// Match src/measure/native.rs and abi.rs. Accept one scalar immediate or
// one complete vector constant. The WAT parser normally skips annotations,
// so check the envelope before asking wast to parse the typed immediate.
fn literal(ty: ValType, text: &str) -> Option<Val> {
    use wasmi::core::{F32, F64};
    use wast::lexer::{Lexer, TokenKind::*};
    use wast::parser::{parse, ParseBuffer};

    let mut tokens = Vec::new();
    for token in Lexer::new(text).iter(0) {
        let token = token.ok()?;
        if !matches!(token.kind, LineComment | BlockComment | Whitespace) {
            // The longest form is (v128.const i8x16 <16 lanes>).
            if tokens.len() == 20 {
                return None;
            }
            tokens.push(token);
        }
    }
    let immediate = match tokens.as_slice() {
        [_] if ty != ValType::V128 => text,
        [open, op, operands @ .., close]
            if ty == ValType::V128
                && open.kind == LParen
                && op.src(text) == "v128.const"
                && close.kind == RParen
                && operands
                    .iter()
                    .all(|t| matches!(t.kind, Keyword | Integer(_) | Float(_))) =>
        {
            &text[op.offset + op.len as usize..close.offset]
        }
        _ => return None,
    };
    let buf = ParseBuffer::new(immediate).ok()?;
    Some(match ty {
        ValType::I32 => Val::I32(parse(&buf).ok()?),
        ValType::I64 => Val::I64(parse(&buf).ok()?),
        ValType::F32 => Val::F32(F32::from_bits(parse::<wast::token::F32>(&buf).ok()?.bits)),
        ValType::F64 => Val::F64(F64::from_bits(parse::<wast::token::F64>(&buf).ok()?.bits)),
        ValType::V128 => {
            let bytes = parse::<wast::core::V128Const>(&buf).ok()?.to_le_bytes();
            Val::V128(u128::from_le_bytes(bytes).into())
        }
        _ => return None,
    })
}

pub(super) fn arguments(ty: &wasmi::FuncType, words: &[String]) -> Result<Vec<Val>, Error> {
    if ty.params().iter().chain(ty.results()).any(ValType::is_ref) {
        return Err("Expected numeric profile values".into());
    }
    if ty.params().len() != words.len() {
        return Err(format!(
            "expected {} --arg values, got {}",
            ty.params().len(),
            words.len()
        )
        .into());
    }
    let mut args = Vec::with_capacity(words.len());
    for (index, (&kind, word)) in ty.params().iter().zip(words).enumerate() {
        args.push(literal(kind, word).ok_or_else(|| format!("invalid --arg {}", index + 1))?);
    }
    Ok(args)
}

pub(super) struct Series {
    call: Func,
    args: Vec<Val>,
    rows: Vec<Vec<Val>>,
    finished: usize,
    paused: Option<ResumableCallHostTrap>,
}

impl Series {
    pub fn new(call: Func, args: Vec<Val>, results: &[ValType], count: usize) -> Self {
        // The validator bounds the signature, and the request has 1..=100
        // iterations. Reserve the complete series outside the timer. An
        // empty result row still accounts for exactly one invocation.
        let row: Vec<_> = results.iter().copied().map(Val::default).collect();
        Self {
            call,
            args,
            rows: vec![row; count],
            finished: 0,
            paused: None,
        }
    }

    pub fn finished(&self) -> usize {
        self.finished
    }

    // A trace batch can stop mid-call. Resume with no values for the tick
    // import and the same output row for the function being profiled.
    pub fn run(&mut self, store: &mut Store<ProgramLimits>, trace: bool) -> Result<bool, Error> {
        while let Some(row) = self.rows.get_mut(self.finished) {
            if trace {
                let step = match self.paused.take() {
                    Some(pause) => pause.resume(&mut *store, &[], row),
                    None => self.call.call_resumable(&mut *store, &self.args, row),
                }?;
                match step {
                    ResumableCall::Finished => {}
                    ResumableCall::HostTrap(pause) => {
                        self.paused = Some(pause);
                        return Ok(false);
                    }
                    ResumableCall::OutOfFuel(_) => return Err("Trace fuel exhausted".into()),
                }
            } else {
                self.call.call(&mut *store, &self.args, row)?;
            }
            self.finished += 1;
        }
        Ok(true)
    }

    // Called after the clock stops and only for a complete series. Never
    // coerce a Wasm number to a JavaScript number for transport.
    pub fn report(&self) -> Result<Value, Error> {
        Ok(json!({
            "format": "watt.profile.v2",
            "signature": {
                "params": names(&self.args)?,
                "results": names(&self.rows[0])?,
            },
            "args": bits(&self.args)?,
            "results": self.rows.iter().map(|row| bits(row)).collect::<Result<Vec<_>, _>>()?,
        }))
    }
}

fn names(values: &[Val]) -> Result<Vec<&'static str>, Error> {
    values
        .iter()
        .map(|v| {
            Ok(match v.ty() {
                ValType::I32 => "i32",
                ValType::I64 => "i64",
                ValType::F32 => "f32",
                ValType::F64 => "f64",
                ValType::V128 => "v128",
                _ => return Err("Expected numeric profile values".into()),
            })
        })
        .collect()
}

fn bits(values: &[Val]) -> Result<Vec<String>, Error> {
    values
        .iter()
        .map(|v| {
            Ok(match v {
                Val::I32(n) => format!("0x{n:08x}"),
                Val::I64(n) => format!("0x{n:016x}"),
                Val::F32(n) => format!("0x{:08x}", n.to_bits()),
                Val::F64(n) => format!("0x{:016x}", n.to_bits()),
                Val::V128(n) => format!("0x{:032x}", n.as_u128()),
                _ => return Err("Expected numeric profile values".into()),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn references_have_no_numeric_argument_or_report_encoding() {
        for ty in [ValType::FuncRef, ValType::ExternRef] {
            assert!(literal(ty, "0").is_none());
            let row = [Val::I32(1), Val::default(ty)];
            assert_eq!(
                names(&row).unwrap_err().to_string(),
                "Expected numeric profile values"
            );
            assert_eq!(
                bits(&row).unwrap_err().to_string(),
                "Expected numeric profile values"
            );
        }
    }
}
