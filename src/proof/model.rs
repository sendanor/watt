//! Decode the artifact afresh. Only instructions with explicit proof semantics
//! may reach the kernel. In particular there is no ambient state or start code.
use anyhow::{bail, ensure, Context, Result};
use std::collections::{BTreeMap, BTreeSet};
use wasmparser::{BlockType, ExternalKind, Operator, Parser, Payload, ValType};

pub struct Program {
    exports: BTreeMap<String, u32>,
    pub functions: Vec<Function>,
}

pub struct Function {
    pub arity: usize,
    pub locals: usize,
    pub code: Vec<Op>,
}

pub enum Op {
    Get(u32),
    Tee(u32),
    Const(i32),
    Binary(&'static str),
    Eqz,
    Guard,
    Call(u32),
}

impl Program {
    pub fn export(&self, name: &str) -> Result<u32> {
        self.exports
            .get(name)
            .copied()
            .context("missing function export")
    }

    // Stable within this particular artifact. Include all reachable direct
    // calls, including wrappers, and terminate even on recursive input.
    pub fn dependencies(&self, name: &str) -> Vec<u32> {
        let mut pending = self
            .exports
            .get(name)
            .copied()
            .into_iter()
            .collect::<Vec<_>>();
        let mut seen = BTreeSet::new();
        while let Some(index) = pending.pop() {
            if !seen.insert(index) {
                continue;
            }
            for op in &self.functions[index as usize].code {
                if let Op::Call(callee) = op {
                    pending.push(*callee);
                }
            }
        }
        if let Some(index) = self.exports.get(name) {
            seen.remove(index);
        }
        seen.into_iter().collect()
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        ensure!(bytes.len() <= 256 * 1024, "module exceeds proof budget");
        crate::compiler::validate(bytes)?;
        let mut types = vec![];
        let mut signatures = vec![];
        let mut functions = vec![];
        let mut exports = BTreeMap::new();
        for section in Parser::new(0).parse_all(bytes) {
            match section? {
                Payload::TypeSection(reader) => {
                    for ty in reader.into_iter_err_on_gc_types() {
                        let ty = ty?;
                        ensure!(
                            ty.params().len() <= 9
                                && ty.params().iter().all(|v| *v == ValType::I32)
                                && ty.results() == [ValType::I32],
                            "expected i32 inputs and one i32 result"
                        );
                        types.push(ty.params().len());
                    }
                }
                Payload::FunctionSection(reader) => {
                    for index in reader {
                        signatures.push(types[index? as usize]);
                    }
                }
                Payload::ExportSection(reader) => {
                    for export in reader {
                        let export = export?;
                        ensure!(
                            export.kind == ExternalKind::Func,
                            "expected function exports"
                        );
                        exports.insert(export.name.to_owned(), export.index);
                    }
                }
                Payload::CodeSectionEntry(body) => {
                    let arity = signatures[functions.len()];
                    let mut locals = 0;
                    for local in body.get_locals_reader()? {
                        let (count, ty) = local?;
                        ensure!(
                            ty == ValType::I32 && count <= 16 - locals,
                            "unsupported locals"
                        );
                        locals += count;
                    }
                    let mut code = vec![];
                    let mut reader = body.get_operators_reader()?;
                    while !reader.eof() {
                        use Operator::*;
                        let op = match reader.read()? {
                            End if reader.eof() => break,
                            LocalGet { local_index } => Op::Get(local_index),
                            LocalTee { local_index } => Op::Tee(local_index),
                            I32Const { value } => Op::Const(value),
                            I32Add => Op::Binary("add"),
                            I32Sub => Op::Binary("sub"),
                            I32Mul => Op::Binary("mul"),
                            I32Eq => Op::Binary("eq"),
                            I32Ne => Op::Binary("ne"),
                            I32LtS => Op::Binary("lt_s"),
                            I32LtU => Op::Binary("lt_u"),
                            I32LeS => Op::Binary("le_s"),
                            I32LeU => Op::Binary("le_u"),
                            I32GtS => Op::Binary("gt_s"),
                            I32GtU => Op::Binary("gt_u"),
                            I32GeS => Op::Binary("ge_s"),
                            I32GeU => Op::Binary("ge_u"),
                            I32And => Op::Binary("and"),
                            I32Or => Op::Binary("or"),
                            I32Xor => Op::Binary("xor"),
                            I32Eqz => Op::Eqz,
                            Call { function_index } => Op::Call(function_index),
                            // Only recognize the exact trapping assertion emitted by C0.
                            If {
                                blockty: BlockType::Empty,
                            } => {
                                ensure!(
                                    matches!(reader.read()?, Unreachable)
                                        && matches!(reader.read()?, End),
                                    "unsupported conditional"
                                );
                                Op::Guard
                            }
                            other => bail!("unsupported instruction {other:?}"),
                        };
                        ensure!(code.len() < 512, "instruction budget exceeded");
                        code.push(op);
                    }
                    functions.push(Function {
                        arity,
                        locals: locals as usize,
                        code,
                    });
                }
                Payload::Version { .. }
                | Payload::CodeSectionStart { .. }
                | Payload::CustomSection(_)
                | Payload::End(_) => {}
                _ => bail!("unsupported module section in proof profile"),
            }
        }
        Ok(Self { exports, functions })
    }
}
