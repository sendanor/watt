//! Test-only instrumentation. Add globals after the user's globals so
//! existing indices, memory size, data and imports remain unchanged.
use super::{expand::Expansion, Source};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use wasm_encoder::{self as enc, reencode::Reencode, Instruction};
use wast::core::{FuncKind, Instruction as Op, ModuleField, ModuleKind};

#[derive(Default)]
pub struct Probes {
    pub lines: BTreeSet<usize>,
    pub prefix: String,
    functions: VecDeque<Vec<Option<usize>>>,
    indices: BTreeMap<usize, u32>,
}

#[derive(Serialize)]
pub struct Summary {
    pub covered: usize,
    pub total: usize,
    pub missing: Vec<usize>,
    pub minimum: Option<u8>,
    pub passed: bool,
}

impl Probes {
    pub fn plan(input: &Source, raw: &str, expansion: &Expansion) -> Result<Self> {
        let mut plan = Self {
            prefix: probe_prefix(&input.wasm)?,
            ..Self::default()
        };
        let mut buf = wast::parser::ParseBuffer::new(&input.wat)?;
        buf.track_instr_spans(true);
        let wat = wast::parser::parse::<wast::Wat>(&buf)?;
        let mut starts = vec![0];
        starts.extend(
            raw.match_indices(['\r', '\n'])
                .filter(|&(i, _)| super::newline_at(raw.as_bytes(), i))
                .map(|(i, _)| i + 1),
        );
        if let wast::Wat::Module(wast::core::Module {
            kind: ModuleKind::Text(fields),
            ..
        }) = wat
        {
            for field in fields {
                if let ModuleField::Func(wast::core::Func {
                    kind: FuncKind::Inline { expression, .. },
                    ..
                }) = field
                {
                    let mut lines = vec![];
                    for (op, span) in expression
                        .instrs
                        .iter()
                        .zip(expression.instr_spans.context("missing spans")?.iter())
                    {
                        let line = if matches!(
                            op,
                            Op::End(_) | Op::Else(_) | Op::Block(_) | Op::Loop(_)
                        ) {
                            None
                        } else {
                            expansion.coverage_site(span.offset()).map(|at| {
                                let line = starts.partition_point(|&offset| offset <= at);
                                plan.lines.insert(line);
                                line
                            })
                        };
                        lines.push(line);
                    }
                    plan.functions.push_back(lines);
                }
            }
        }
        ensure!(
            !plan.lines.is_empty(),
            "coverage unavailable: no executable lines"
        );
        ensure!(plan.lines.len() <= 16384, "coverage probe limit exceeded");
        let mut first = 0;
        for payload in wasmparser::Parser::new(0).parse_all(&input.wasm) {
            if let wasmparser::Payload::GlobalSection(section) = payload? {
                first = section.count();
            }
        }
        for (i, &line) in plan.lines.iter().enumerate() {
            plan.indices.insert(line, first + i as u32);
        }
        Ok(plan)
    }

    pub fn declare(&self, globals: &mut enc::GlobalSection, exports: &mut enc::ExportSection) {
        for (&line, &index) in &self.indices {
            globals.global(
                enc::GlobalType {
                    val_type: enc::ValType::I32,
                    mutable: true,
                    shared: false,
                },
                &enc::ConstExpr::i32_const(0),
            );
            exports.export(
                &format!("{}coverage_{line}", self.prefix),
                enc::ExportKind::Global,
                index,
            );
        }
    }

    pub fn body(
        &mut self,
        map: &mut super::super::compiler::Indices,
        code: &mut enc::CodeSection,
        body: wasmparser::FunctionBody<'_>,
    ) -> Result<()> {
        let lines = self
            .functions
            .pop_front()
            .context("missing function spans")?;
        let mut function = map.new_function_with_parsed_locals(&body)?;
        let mut reader = body.get_operators_reader()?;
        for line in lines {
            if let Some(line) = line {
                function
                    .instruction(&Instruction::I32Const(1))
                    .instruction(&Instruction::GlobalSet(self.indices[&line]));
            }
            function.instruction(&map.parse_instruction(&mut reader)?);
        }
        // WAT omits the final function end.
        function.instruction(&map.parse_instruction(&mut reader)?);
        ensure!(reader.eof(), "invalid coverage source map");
        code.function(&function);
        Ok(())
    }
}

// Pick the first free probe namespace once per module. No source
// identifier, including a string escaped in WAT, can shadow a counter.
pub fn probe_prefix(bytes: &[u8]) -> Result<String> {
    let mut used = BTreeSet::new();
    for payload in wasmparser::Parser::new(0).parse_all(bytes) {
        if let wasmparser::Payload::ExportSection(exports) = payload? {
            for export in exports {
                let name = export?.name;
                if let Some(prefix) = name.strip_prefix("__watt").and_then(|s| s.split_once('_')) {
                    used.insert(prefix.0);
                }
            }
        }
    }
    let mut n = String::new();
    while used.contains(n.as_str()) {
        n.push('x');
    }
    Ok(format!("__watt{n}_"))
}

pub struct Instrumented {
    pub wasm: Vec<u8>,
    pub lines: BTreeSet<usize>,
    pub prefix: String,
}

impl Instrumented {
    // Only the guest compiler knows the source map. Read its added globals
    // under a namespace selected independently from the production exports.
    pub fn guest(target: &[u8], copy: &[u8]) -> Result<Self> {
        let prefix = probe_prefix(target)?;
        let marker = format!("{prefix}coverage_");
        let mut lines = BTreeSet::new();
        for payload in wasmparser::Parser::new(0).parse_all(copy) {
            if let wasmparser::Payload::ExportSection(exports) = payload? {
                for export in exports {
                    if let Some(line) = export?.name.strip_prefix(&marker) {
                        let n = line.parse::<usize>()?;
                        ensure!(
                            n > 0 && n.to_string() == line && lines.insert(n),
                            "invalid line probe"
                        );
                    }
                }
            }
        }
        ensure!(
            (1..=16384).contains(&lines.len()),
            "invalid coverage probe count"
        );
        Ok(Self {
            wasm: copy.to_vec(),
            lines,
            prefix,
        })
    }

    pub fn name(&self, line: usize) -> String {
        format!("{}coverage_{line}", self.prefix)
    }
    pub fn summarize(&self, hits: &BTreeSet<usize>, minimum: Option<u8>) -> Summary {
        let total = self.lines.len();
        let missing: Vec<_> = self.lines.difference(hits).copied().collect();
        let covered = total - missing.len();
        let passed = covered * 100 >= usize::from(minimum.unwrap_or_default()) * total;
        println!(
            "{} coverage {covered}/{total} lines, missing {missing:?}",
            if passed { "PASS" } else { "FAIL" }
        );
        Summary {
            covered,
            total,
            missing,
            minimum,
            passed,
        }
    }
}
