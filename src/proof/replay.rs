//! Concrete replay is deliberately separate from symbolic simplification.
//! The only executable bytes come from the selected artifact and its contract.
use crate::source::contract::{Expression, Rule};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use wasmtime::{Instance, Module, Store, Trap, Val};

pub struct Replay<'a> {
    pub rule: &'a Rule,
    pub name: &'a str,
    pub bytes: &'a [u8],
}

impl Replay<'_> {
    pub fn check(&self, inputs: &[i32]) -> Result<Option<Value>> {
        #[cfg(test)]
        super::tests::event("replay");
        ensure!(inputs.len() == self.rule.arity, "witness arity mismatch");
        let mut values = inputs.iter().copied().map(i64::from).collect::<Vec<_>>();
        let holds = |expr: &Expression, args: &[i64]| -> Result<bool> {
            Ok(expr.evaluator()?.call(args)? != 0)
        };
        if let Some(pre) = &self.rule.contract.requires {
            if !holds(pre, &values)? {
                return Ok(None);
            }
        }
        #[cfg(test)]
        super::tests::event("engine");
        let engine = crate::host::engine()?;
        let module = Module::from_binary(&engine, self.bytes)?;
        let mut store = Store::new(&engine, ());
        store.set_fuel(100_000)?;
        #[cfg(test)]
        super::tests::event("instantiate");
        let instance = Instance::new(&mut store, &module, &[])?;
        let args = inputs.iter().copied().map(Val::I32).collect::<Vec<_>>();
        let mut result = [Val::I32(0)];
        let func = instance
            .get_func(&mut store, self.name)
            .context("missing replay target")?;
        #[cfg(test)]
        super::tests::event("call");
        if let Err(e) = func.call(&mut store, &args, &mut result) {
            // A runtime resource limit is not a semantic counterexample.
            ensure!(
                e.downcast_ref::<Trap>() == Some(&Trap::UnreachableCodeReached),
                "replay resource limit"
            );
            return Ok(Some(json!({"inputs":inputs,"trap":"unreachable"})));
        }
        let actual = result[0].i32().context("missing i32 result")?;
        values.push(i64::from(actual));
        if let Some(post) = &self.rule.contract.ensures {
            if !holds(post, &values)? {
                return Ok(Some(json!({"inputs":inputs,"actual":actual})));
            }
        }
        Ok(None)
    }
}
