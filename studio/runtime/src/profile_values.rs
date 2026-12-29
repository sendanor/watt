//! Wasmi owns the values for one pass. Each pass gets fresh argument and
//! result buffers. Only numeric bit patterns cross back to the Worker.
use super::ProgramLimits;
use serde_json::{json, Value};
use wasmi::{core::ValType, Func, ResumableCall, ResumableCallHostTrap, Store, Val};

type Error = Box<dyn std::error::Error>;

pub(super) struct Series {
    call: Func,
    args: Vec<Val>,
    rows: Vec<Vec<Val>>,
    finished: usize,
    paused: Option<ResumableCallHostTrap>,
}

impl Series {
    pub fn new(
        call: Func,
        store: &Store<ProgramLimits>,
        args: Vec<Val>,
        count: usize,
    ) -> Result<Self, Error> {
        let ty = call.ty(store);
        if ty.params().iter().chain(ty.results()).any(ValType::is_ref) {
            return Err("Expected numeric profile values".into());
        }
        if !ty.params().iter().copied().eq(args.iter().map(Val::ty)) {
            return Err("Profile arguments do not match the selected export".into());
        }
        // The validator bounds the signature, and the request has 1..=100
        // iterations. Reserve the complete series outside the timer. An
        // empty result row still accounts for exactly one invocation.
        let row: Vec<_> = ty.results().iter().copied().map(Val::default).collect();
        Ok(Self {
            call,
            args,
            rows: vec![row; count],
            finished: 0,
            paused: None,
        })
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
    pub fn report(&self) -> Value {
        json!({
            "format": "watt.profile.v2",
            "signature": {
                "params": names(&self.args),
                "results": names(&self.rows[0]),
            },
            "args": bits(&self.args),
            "results": self.rows.iter().map(|row| bits(row)).collect::<Vec<_>>(),
        })
    }
}

fn names(values: &[Val]) -> Vec<&'static str> {
    values
        .iter()
        .map(|v| match v.ty() {
            ValType::I32 => "i32",
            ValType::I64 => "i64",
            ValType::F32 => "f32",
            ValType::F64 => "f64",
            ValType::V128 => "v128",
            _ => unreachable!("checked numeric signature"),
        })
        .collect()
}

fn bits(values: &[Val]) -> Vec<String> {
    values
        .iter()
        .map(|v| match v {
            Val::I32(n) => format!("0x{n:08x}"),
            Val::I64(n) => format!("0x{n:016x}"),
            Val::F32(n) => format!("0x{:08x}", n.to_bits()),
            Val::F64(n) => format!("0x{:016x}", n.to_bits()),
            Val::V128(n) => format!("0x{:032x}", n.as_u128()),
            _ => unreachable!("checked numeric signature"),
        })
        .collect()
}
