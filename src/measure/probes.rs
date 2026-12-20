//! Map original instruction offsets before inserting counters in a private copy.
use super::*;
use wasm_encoder::{
    self as enc,
    reencode::{Reencode, RoundtripReencoder},
    Instruction::*,
};
use wasmparser::Payload;
use wast::core::{FuncKind, ModuleField, ModuleKind};

struct Origin {
    file: String,
    name: String,
    positions: Vec<(usize, usize)>,
}

#[derive(Default)]
pub struct Locations {
    functions: BTreeMap<u32, Origin>,
    count: usize,
}

#[derive(Serialize)]
pub(super) struct Site {
    pub file: String,
    pub name: String,
    pub function: u32,
    pub line: usize,
    pub column: usize,
    pub offset: usize,
    pub hits: u64,
    pub growth_pages: Option<u64>,
    pub exclusive: u64,
    pub inclusive: u64,
}

impl Locations {
    pub fn record(
        &mut self,
        start: u32,
        file: &Path,
        input: &str,
        raw: &str,
        expansion: &crate::source::expand::Expansion,
    ) -> Result<()> {
        let mut buf = wast::parser::ParseBuffer::new(input)?;
        buf.track_instr_spans(true);
        let wat = wast::parser::parse::<wast::Wat>(&buf)?;
        let mut starts = vec![0];
        starts.extend(raw.match_indices('\n').map(|(i, _)| i + 1));
        let mut index = start;
        let wast::Wat::Module(wast::core::Module {
            kind: ModuleKind::Text(fields),
            ..
        }) = wat
        else {
            bail!("profile requires a text module")
        };
        for field in fields {
            if let ModuleField::Func(wast::core::Func {
                id,
                exports,
                kind: FuncKind::Inline { expression, .. },
                ..
            }) = field
            {
                self.count += expression.instrs.len();
                ensure!(self.count <= 16384, "profile instruction limit exceeded");
                let name = id
                    .map(|id| id.name())
                    .or(exports.names.first().copied())
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("func{index}"));
                ensure!(name.len() <= 1024, "profile function name too long");
                let mut positions = vec![];
                for span in expression
                    .instr_spans
                    .context("missing profile spans")?
                    .iter()
                {
                    let at = expansion.original(span.offset());
                    let line = starts.partition_point(|&offset| offset <= at);
                    positions.push((line, at - starts[line - 1] + 1));
                }
                self.functions.insert(
                    index,
                    Origin {
                        file: file.display().to_string(),
                        name,
                        positions,
                    },
                );
                index += 1;
            }
        }
        Ok(())
    }

    pub(super) fn instrument(self, bytes: &[u8]) -> Result<(Vec<u8>, Vec<Site>)> {
        let mut globals = enc::GlobalSection::new();
        let mut exports = enc::ExportSection::new();
        let mut code = enc::CodeSection::new();
        let mut sites = vec![];
        let mut r = RoundtripReencoder;
        for payload in wasmparser::Parser::new(0).parse_all(bytes) {
            match payload? {
                Payload::ImportSection(reader) => {
                    ensure!(reader.count() == 0, "profile requires a closed module")
                }
                Payload::GlobalSection(reader) => r.parse_global_section(&mut globals, reader)?,
                Payload::ExportSection(reader) => r.parse_export_section(&mut exports, reader)?,
                Payload::CodeSectionEntry(body) => {
                    let function = code.len();
                    let mut f = r.new_function_with_parsed_locals(&body)?;
                    let mut ops = body.get_operators_reader()?;
                    if let Some(origin) = self.functions.get(&function) {
                        for &(line, column) in &origin.positions {
                            let offset = ops.original_position();
                            let op = r.parse_instruction(&mut ops)?;
                            if matches!(op, End | Else) {
                                f.instruction(&op);
                                continue;
                            }
                            let mut counter = |kind: &str| {
                                let n = globals.len();
                                globals.global(
                                    enc::GlobalType {
                                        val_type: enc::ValType::I64,
                                        mutable: true,
                                        shared: false,
                                    },
                                    &enc::ConstExpr::i64_const(0),
                                );
                                // TODO: Avoid collisions with user exports. A main function
                                // also exported as __watt_hits_51 with its first op
                                // at byte 51 runs but fails profile --no-sampling.
                                exports.export(
                                    &format!("__watt_{kind}_{offset}"),
                                    enc::ExportKind::Global,
                                    n,
                                );
                                n
                            };
                            let n = counter("hits");
                            f.instruction(&GlobalGet(n))
                                .instruction(&I64Const(1))
                                .instruction(&I64Add)
                                .instruction(&GlobalSet(n));
                            let grow = matches!(op, MemoryGrow(0));
                            if grow {
                                // Account for actual growth, including failed requests.
                                let pages = counter("pages");
                                f.instruction(&GlobalGet(pages))
                                    .instruction(&MemorySize(0))
                                    .instruction(&I64ExtendI32U)
                                    .instruction(&I64Sub)
                                    .instruction(&GlobalSet(pages));
                                f.instruction(&op);
                                f.instruction(&GlobalGet(pages))
                                    .instruction(&MemorySize(0))
                                    .instruction(&I64ExtendI32U)
                                    .instruction(&I64Add)
                                    .instruction(&GlobalSet(pages));
                            } else {
                                f.instruction(&op);
                            }
                            sites.push(Site {
                                file: origin.file.clone(),
                                name: origin.name.clone(),
                                function,
                                line,
                                column,
                                offset,
                                hits: 0,
                                growth_pages: grow.then_some(0),
                                exclusive: 0,
                                inclusive: 0,
                            });
                        }
                        // Function end has no corresponding source expression.
                        f.instruction(&r.parse_instruction(&mut ops)?);
                        ensure!(ops.eof(), "invalid profile source map");
                    } else {
                        // Synthesized guard wrappers have no source instruction.
                        while !ops.eof() {
                            f.instruction(&r.parse_instruction(&mut ops)?);
                        }
                    }
                    code.function(&f);
                }
                _ => {}
            }
        }
        let mut module = enc::Module::new();
        for payload in wasmparser::Parser::new(0).parse_all(bytes) {
            if let Some((id, range)) = payload?.as_section() {
                match id {
                    6 => continue,
                    7 => module.section(&globals).section(&exports),
                    10 => module.section(&code),
                    _ => module.section(&enc::RawSection {
                        id,
                        data: &bytes[range],
                    }),
                };
            }
        }
        let output = module.finish();
        compiler::validate(&output)?;
        Ok((output, sites))
    }
}
