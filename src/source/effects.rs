//! Check declared upper bounds against the linked call graph. An indirect
//! call can reach any function, including imports and recursive cycles.
use super::contract::{Evaluator, Rules};
use crate::output::single_line;
use anyhow::{ensure, Context, Result};
use std::collections::{BTreeMap, BTreeSet};
use wasmparser::{ExternalKind, Operator, Parser, Payload, TypeRef};

pub type Limits = BTreeMap<String, BTreeSet<String>>;
pub(crate) type LinkedLimits = BTreeMap<u32, (String, BTreeSet<String>)>;
pub fn limits(rules: &Rules) -> Limits {
    rules
        .iter()
        .filter_map(|(name, r)| Some((name.clone(), r.contract.effects.clone()?)))
        .collect()
}

#[derive(Default)]
struct Body {
    direct: BTreeSet<String>,
    calls: Vec<u32>,
    indirect: bool,
}

impl Body {
    fn observe(&mut self, op: Operator<'_>) {
        use Operator::*;
        let effects: &[&str] = match op {
            // WATT-058 A direct tail transfer inherits the same callee effects as a call.
            Call { function_index } | ReturnCall { function_index } => {
                self.calls.push(function_index);
                return;
            }
            // WATT-061 Both typed transfers can reach any compatible function.
            CallRef { .. } | ReturnCallRef { .. } => {
                // The operand is a reference. Only an actual table
                // instruction used to obtain it incurs a table effect.
                self.indirect = true;
                &["indirect"]
            }
            CallIndirect { .. } | ReturnCallIndirect { .. } => {
                self.indirect = true;
                &["indirect", "table.read"]
            }
            GlobalGet { .. } => &["global.read"],
            GlobalSet { .. } => &["global.write"],
            I32Load { .. }
            | I32Load8S { .. }
            | I32Load8U { .. }
            | I32Load16S { .. }
            | I32Load16U { .. }
            | I64Load { .. }
            | I64Load8S { .. }
            | I64Load8U { .. }
            | I64Load16S { .. }
            | I64Load16U { .. }
            | I64Load32S { .. }
            | I64Load32U { .. }
            | F32Load { .. }
            | F64Load { .. }
            | V128Load { .. }
            | V128Load8x8S { .. }
            | V128Load8x8U { .. }
            | V128Load16x4S { .. }
            | V128Load16x4U { .. }
            | V128Load32x2S { .. }
            | V128Load32x2U { .. }
            | V128Load8Splat { .. }
            | V128Load16Splat { .. }
            | V128Load32Splat { .. }
            | V128Load64Splat { .. }
            | V128Load32Zero { .. }
            | V128Load64Zero { .. }
            | V128Load8Lane { .. }
            | V128Load16Lane { .. }
            | V128Load32Lane { .. }
            | V128Load64Lane { .. }
            | MemorySize { .. } => &["memory.read"],
            I32Store { .. }
            | I32Store8 { .. }
            | I32Store16 { .. }
            | I64Store { .. }
            | I64Store8 { .. }
            | I64Store16 { .. }
            | I64Store32 { .. }
            | F32Store { .. }
            | F64Store { .. }
            | V128Store { .. }
            | V128Store8Lane { .. }
            | V128Store16Lane { .. }
            | V128Store32Lane { .. }
            | V128Store64Lane { .. }
            | MemoryFill { .. }
            | MemoryInit { .. }
            | DataDrop { .. }
            | MemoryGrow { .. } => &["memory.write"],
            MemoryCopy { .. } => &["memory.read", "memory.write"],
            TableGet { .. } | TableSize { .. } => &["table.read"],
            TableSet { .. }
            | TableGrow { .. }
            | TableFill { .. }
            | TableInit { .. }
            | ElemDrop { .. } => &["table.write"],
            TableCopy { .. } => &["table.read", "table.write"],
            _ => return,
        };
        self.direct.extend(effects.iter().map(|s| s.to_string()));
    }
}

// Do not infer heap effects from linear-memory labels or silently treat a
// newly available GC instruction as pure. Derive the complete proposal set
// from the pinned decoder, not a hand-maintained subset of mutating ops.
// Even an atomic load on unshared memory or a fence without memory needs
// synchronization semantics beyond the current read/write vocabulary.
fn require_reviewed_effects(op: &Operator<'_>) -> Result<()> {
    macro_rules! review {
        (gc) => {
            Some("GC_EFFECTS_UNSUPPORTED: declared effects require reviewed GC semantics")
        };
        (threads) => {
            Some("THREADS_EFFECTS_UNSUPPORTED: declared effects require reviewed atomic semantics")
        };
        ($other:ident) => {
            None
        };
    }
    macro_rules! match_proposal {
        ($( @$proposal:ident $variant:ident $({ $($arg:ident: $argty:ty),* })? => $visit:ident)*) => {
            match op {
                $(Operator::$variant $({ $($arg: _),* })? => review!($proposal),)*
            }
        };
    }
    if let Some(message) = wasmparser::for_each_operator!(match_proposal) {
        anyhow::bail!(message);
    }
    Ok(())
}

// The GC proposal permits allocation in constant expressions. Check all
// reference-valued initializers, even when no function reads the result.
fn check_initializer(expr: wasmparser::ConstExpr<'_>) -> Result<()> {
    for op in expr.get_operators_reader() {
        require_reviewed_effects(&op?)?;
    }
    Ok(())
}

pub fn check(bytes: &[u8], limits: &Limits) -> Result<()> {
    check_linked(bytes, limits, &LinkedLimits::new())
}

pub(crate) fn check_linked(bytes: &[u8], limits: &Limits, linked: &LinkedLimits) -> Result<()> {
    if limits.is_empty() && linked.is_empty() {
        return Ok(());
    }
    let mut bodies = vec![];
    let mut exports = BTreeMap::new();
    for payload in Parser::new(0).parse_all(bytes) {
        match payload? {
            Payload::ImportSection(imports) => {
                for i in imports {
                    let i = i?;
                    if matches!(i.ty, TypeRef::Func(_)) {
                        let mut body = Body::default();
                        body.direct.insert(format!("host.{}.{}", i.module, i.name));
                        bodies.push(body);
                    }
                }
            }
            Payload::ExportSection(section) => {
                for e in section {
                    let e = e?;
                    if e.kind == ExternalKind::Func {
                        exports.insert(e.name, e.index);
                    }
                }
            }
            Payload::GlobalSection(globals) => {
                for global in globals {
                    check_initializer(global?.init_expr)?;
                }
            }
            Payload::TableSection(tables) => {
                for table in tables {
                    if let wasmparser::TableInit::Expr(expr) = table?.init {
                        check_initializer(expr)?;
                    }
                }
            }
            Payload::ElementSection(elements) => {
                for segment in elements {
                    if let wasmparser::ElementItems::Expressions(_, items) = segment?.items {
                        for expr in items {
                            check_initializer(expr?)?;
                        }
                    }
                }
            }
            Payload::CodeSectionEntry(code) => {
                let mut body = Body::default();
                for op in code.get_operators_reader()? {
                    let op = op?;
                    // A declared bound applies this check to the entire
                    // linked module, independently of call-graph precision.
                    require_reviewed_effects(&op)?;
                    body.observe(op);
                }
                bodies.push(body);
            }
            _ => {}
        }
    }
    let named = limits.iter().map(|(name, allowed)| -> Result<_> {
        let index = *exports
            .get(name.as_str())
            .with_context(|| format!("missing binding target.{}", single_line(name)))?;
        Ok((index, name, allowed))
    });
    let internal = linked
        .iter()
        .map(|(&index, (name, allowed))| Ok((index, name, allowed)));
    for root in internal.chain(named) {
        let (index, name, allowed) = root?;
        let mut pending = vec![index];
        let mut seen = BTreeSet::new();
        let mut indirect = false;
        while let Some(index) = pending.pop() {
            if !seen.insert(index) {
                continue;
            }
            let body = bodies.get(index as usize).context("invalid effect edge")?;
            for effect in &body.direct {
                ensure!(
                    allowed.contains(effect),
                    "UNDECLARED_EFFECT {}: {}",
                    single_line(name),
                    single_line(effect)
                );
            }
            if body.indirect && !indirect {
                indirect = true;
                pending.extend(0..bodies.len() as u32);
            }
            pending.extend(&body.calls);
        }
    }
    Ok(())
}

// Consecutive constants supply known call operands. At any other stack
// operation forget them and rely on the generated guard for dynamic calls.
pub fn check_literal_calls(
    bytes: &[u8],
    pre: &mut BTreeMap<u32, (usize, Evaluator)>,
    location: impl Fn(usize) -> super::expand::Located,
) -> Result<()> {
    if pre.is_empty() {
        return Ok(());
    }
    let mut literals = vec![];
    for item in Parser::new(0).parse_all(bytes) {
        if let Payload::CodeSectionEntry(body) = item? {
            for op in body.get_operators_reader()?.into_iter_with_offsets() {
                let (op, offset) = op?;
                match op {
                    Operator::I32Const { value } => {
                        literals.push(i64::from(value));
                        continue;
                    }
                    Operator::Call { function_index } | Operator::ReturnCall { function_index } => {
                        if let Some((count, check)) = pre.get_mut(&function_index) {
                            if literals.len() >= *count {
                                // The predicate runs in a separate module. Its trap offset
                                // cannot identify the instruction supplying these arguments.
                                let args = &literals[literals.len() - *count..];
                                let passed = check.call(args).with_context(|| location(offset))?;
                                if passed == 0 {
                                    return Err(anyhow::anyhow!("PRECONDITION_FAILED at call")
                                        .context(location(offset)));
                                }
                            }
                        }
                    }
                    _ => {}
                }
                literals.clear();
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod gc_effect_tests {
    use super::*;

    #[test]
    fn gc_operations_cannot_satisfy_unreviewed_declared_effects() -> Result<()> {
        let empty = Limits::new();
        let declared = Limits::from([("root".to_owned(), BTreeSet::new())]);
        let linked = LinkedLimits::from([(0, ("linked".to_owned(), BTreeSet::new()))]);
        for raw in [
            "(module (type $T (struct (field i32))) (func (export \"root\") i32.const 1 struct.new $T drop))",
            "(module (type $T (struct (field i32))) (func (export \"root\") (param (ref $T)) local.get 0 struct.get $T 0 drop))",
            "(module (type $T (struct (field (mut i32)))) (func (export \"root\") (param (ref $T)) local.get 0 i32.const 1 struct.set $T 0))",
            "(module (type $A (array (mut i32))) (func (export \"root\") (param (ref $A) (ref $A)) local.get 0 i32.const 0 local.get 1 i32.const 0 i32.const 1 array.copy $A $A))",
            "(module (type $T (struct)) (func (export \"root\") (param anyref) local.get 0 ref.cast (ref $T) drop))",
            "(module (func (export \"root\") i32.const 1 ref.i31 i31.get_s drop))",
            "(module (func (export \"root\") (param eqref eqref) local.get 0 local.get 1 ref.eq drop))",
            r#"(module (global i31ref (ref.i31 (i32.const 1))) (func (export "root")))"#,
            r#"(module (table 1 i31ref (ref.i31 (i32.const 1))) (func (export "root")))"#,
            r#"(module (elem i31ref (ref.i31 (i32.const 1))) (func (export "root")))"#,
            // GC in a separate function must not be hidden by an incomplete
            // future typed/indirect call graph or an unrelated export.
            "(module (func (export \"root\")) (func i32.const 1 ref.i31 drop))",
        ] {
            let bytes = wat::parse_str(raw)?;
            // Valid raw modules remain unaffected without a declared effect
            // bound; the normal compiler's GC gate is independent of this.
            let features = wasmparser::WasmFeatures::WASM2
                | wasmparser::WasmFeatures::GC | wasmparser::WasmFeatures::FUNCTION_REFERENCES;
            wasmparser::Validator::new_with_features(features).validate_all(&bytes)?;
            check(&bytes, &empty)?;
            for result in [check(&bytes, &declared), check_linked(&bytes, &empty, &linked)] {
                let error = result.unwrap_err();
                assert!(error.to_string().starts_with("GC_EFFECTS_UNSUPPORTED:"), "{error}");
            }
        }
        // A declared pure scalar contract still passes. Ordinary linear
        // memory remains tracked rather than being classified as GC.
        let scalar = wat::parse_str("(module (func (export \"root\") (result i32) i32.const 42))")?;
        check(&scalar, &declared)?;
        let ordinary_references = wat::parse_str("(module (func (export \"root\") (result i32) ref.null func ref.is_null) (func (param externref) local.get 0 ref.is_null drop))")?;
        wasmparser::Validator::new_with_features(wasmparser::WasmFeatures::WASM2)
            .validate_all(&ordinary_references)?;
        check(&ordinary_references, &declared)?;
        check_linked(&ordinary_references, &empty, &linked)?;
        let linear = wat::parse_str(
            "(module (memory 1) (func (export \"root\") i32.const 0 i32.load drop))",
        )
        .expect("parse the fixed linear memory fixture");
        let error = check(&linear, &declared).unwrap_err();
        assert_eq!(error.to_string(), "UNDECLARED_EFFECT root: memory.read");
        check(
            &linear,
            &Limits::from([(
                "root".to_owned(),
                BTreeSet::from(["memory.read".to_owned()]),
            )]),
        )
        .expect("the explicit memory.read contract must allow the load");
        Ok(())
    }
}
