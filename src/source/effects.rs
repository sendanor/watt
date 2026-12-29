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
            // TODO WATT-058 Verify return_call_ref effects and stack attribution with typed dispatch.
            Call { function_index } | ReturnCall { function_index } => {
                self.calls.push(function_index);
                return;
            }
            // TODO WATT-061 Verify typed dispatch preserves the conservative indirect effect closure.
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
            Payload::CodeSectionEntry(code) => {
                let mut body = Body::default();
                for op in code.get_operators_reader()? {
                    body.observe(op?);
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
