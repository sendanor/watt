//! Map original instruction offsets before inserting counters in a private copy.
use super::*;
use crate::compiler::hints;
use wasm_encoder::{
    self as enc,
    reencode::{Reencode, RoundtripReencoder},
    Instruction::*,
};
use wasmparser::Payload;
use wast::core::{FuncKind, ModuleField, ModuleKind};
// A defined function can have no counted sites.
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
        let starts = crate::source::line_starts(raw);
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

    pub(super) fn instrument(self, bytes: &[u8], prefix: &str) -> Result<(Vec<u8>, Vec<Site>)> {
        let (output, sites) = self.rewrite(bytes, prefix)?;
        compiler::validate(&output)?;
        Ok((output, sites))
    }

    // Keep the production validation gate above. Compile-only tests can
    // inspect a private copy without authorizing the ordinary runtime.
    fn rewrite(self, bytes: &[u8], prefix: &str) -> Result<(Vec<u8>, Vec<Site>)> {
        let mut globals = enc::GlobalSection::new();
        let mut exports = enc::ExportSection::new();
        let mut code = enc::CodeSection::new();
        let mut memory_widths = Vec::new();
        let mut sites = vec![];
        let mut r = RoundtripReencoder;
        let mut input_hints = hints::Section::default();
        let mut output_hints = hints::Section::default();
        let mut code_started = false;
        for payload in wasmparser::Parser::new(0).parse_all(bytes) {
            match payload? {
                Payload::ImportSection(reader) => {
                    ensure!(reader.count() == 0, "profile requires a closed module")
                }
                Payload::MemorySection(reader) => {
                    for memory in reader {
                        memory_widths.push(memory?.memory64);
                    }
                }
                Payload::GlobalSection(reader) => r.parse_global_section(&mut globals, reader)?,
                Payload::ExportSection(reader) => r.parse_export_section(&mut exports, reader)?,
                Payload::CodeSectionStart { .. } => code_started = true,
                Payload::CustomSection(section) if section.name() == hints::NAME => {
                    input_hints.read(section.data(), code_started, &mut output_hints)?;
                }
                Payload::CodeSectionEntry(body) => {
                    let function = code.len();
                    let mut branches =
                        input_hints.body(function, function, body.range().start, &mut output_hints);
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
                                exports.export(
                                    &format!("{prefix}{kind}_{offset}"),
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
                            // Reports use the original offset. Hints point past
                            // the hit counter to the instruction in this copy.
                            branches.record(offset, &op, &f)?;
                            let growth_pages = if let MemoryGrow(memory) = op {
                                // Sample the selected memory on both sides. A failed grow adds zero.
                                let pages = counter("pages");
                                let wide = *memory_widths
                                    .get(memory as usize)
                                    .context("profile memory index is missing")?;
                                f.instruction(&GlobalGet(pages))
                                    .instruction(&MemorySize(memory));
                                if !wide {
                                    f.instruction(&I64ExtendI32U);
                                }
                                f.instruction(&I64Sub).instruction(&GlobalSet(pages));
                                f.instruction(&op);
                                f.instruction(&GlobalGet(pages))
                                    .instruction(&MemorySize(memory));
                                if !wide {
                                    f.instruction(&I64ExtendI32U);
                                }
                                f.instruction(&I64Add).instruction(&GlobalSet(pages));
                                Some(0)
                            } else {
                                f.instruction(&op);
                                None
                            };
                            sites.push(Site {
                                file: origin.file.clone(),
                                name: origin.name.clone(),
                                function,
                                line,
                                column,
                                offset,
                                hits: 0,
                                growth_pages,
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
                            let offset = ops.original_position();
                            let op = r.parse_instruction(&mut ops)?;
                            branches.record(offset, &op, &f)?;
                            f.instruction(&op);
                        }
                    }
                    branches.finish()?;
                    code.function(&f);
                }
                _ => {}
            }
        }
        input_hints.finish(code_started)?;
        let mut module = enc::Module::new();
        let mut wrote_globals = false;
        for payload in wasmparser::Parser::new(0).parse_all(bytes) {
            let payload = payload?;
            if matches!(&payload, Payload::CustomSection(section) if section.name() == hints::NAME)
            {
                output_hints.emit(&mut module);
            } else if let Some((id, range)) = payload.as_section() {
                match id {
                    // Keep intervening custom sections on the same side
                    // of an existing global section.
                    6 => {
                        wrote_globals = true;
                        module.section(&globals)
                    }
                    7 => {
                        if !wrote_globals {
                            module.section(&globals);
                        }
                        module.section(&exports)
                    }
                    10 => module.section(&code),
                    _ => module.section(&enc::RawSection {
                        id,
                        data: &bytes[range],
                    }),
                };
            }
        }
        Ok((module.finish(), sites))
    }
}

#[test]
fn branch_hints_follow_profile_counters_and_opaque_payloads_stay_intact() -> Result<()> {
    let source = r#"(module (global i32 (i32.const 0)) (@custom "vendor" (after global) "\80\ff")
        (func (export "f") i32.const 1 (@metadata.code.branch_hint "\01") if end)
        (@custom "vendor" (after code) "\00"))"#;
    let bytes = wat::parse_str(source)?;
    let expansion = crate::source::expand::lower(source, true)?;
    let mut locations = Locations::default();
    locations.record(0, Path::new("input.wat"), source, source, &expansion)?;
    let (copy, sites) = locations.instrument(&bytes, "__test_")?;
    let mut sections = Vec::new();
    let mut ids = Vec::new();
    for payload in wasmparser::Parser::new(0).parse_all(&copy) {
        let payload = payload?;
        if let Some((id, _)) = payload.as_section() {
            ids.push(id);
        }
        match payload {
            Payload::CustomSection(section) => sections.push((section.name(), section.data())),
            Payload::CodeSectionEntry(body) => {
                // A seven-byte hit counter before both the constant and the if.
                assert_eq!(body.as_bytes()[17], 0x04);
            }
            _ => {}
        }
    }
    assert_eq!(ids, [1, 3, 6, 0, 7, 0, 10, 0]);
    assert_eq!(
        sections,
        vec![
            ("vendor", &[0x80, 0xff][..]),
            (hints::NAME, &[1, 0, 1, 3 + 7 + 7, 1, 1][..]),
            ("vendor", &[0][..]),
        ]
    );
    assert_eq!(bytes[sites[1].offset], 0x04);
    Ok(())
}

#[test]
fn branch_hints_follow_selected_memory_growth_probes() -> Result<()> {
    use wasmparser::Operator;

    let source = r#"(module (memory 1) (memory 1 2)
        (func (export "f") i32.const 1 memory.grow 1
            (@metadata.code.branch_hint "\01") if end))"#;
    let bytes = wat::parse_str(source)?;
    let expansion = crate::source::expand::lower(source, true)?;
    let mut locations = Locations::default();
    locations.record(0, Path::new("memory.wat"), source, source, &expansion)?;
    let (copy, sites) = locations.instrument(&bytes, "__test_")?;
    assert_eq!(sites.len(), 3);
    assert_eq!(sites[1].growth_pages, Some(0));
    assert_eq!(&bytes[sites[1].offset..sites[2].offset], &[0x40, 1]);
    assert_eq!(bytes[sites[2].offset], 0x04);

    // The original if at 5 moves past three seven-byte hit counters and
    // two eight-byte page samples. Both samples must read memory one.
    let mut hint = None;
    let mut branch = None;
    let mut accesses = Vec::new();
    for payload in wasmparser::Parser::new(0).parse_all(&copy) {
        match payload? {
            Payload::CustomSection(section) if section.name() == hints::NAME => {
                assert!(hint.replace(section.data()).is_none());
            }
            Payload::CodeSectionEntry(body) => {
                for entry in body.get_operators_reader()?.into_iter_with_offsets() {
                    let (op, at) = entry?;
                    match op {
                        Operator::MemorySize { mem } => accesses.push(("size", mem)),
                        Operator::MemoryGrow { mem } => accesses.push(("grow", mem)),
                        Operator::If { .. } => branch = Some(at - body.range().start),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    assert_eq!(accesses, [("size", 1), ("grow", 1), ("size", 1)]);
    assert_eq!(branch, Some(42));
    assert_eq!(hint.unwrap(), &[1, 0, 1, 42, 1, 1]);
    Ok(())
}

#[test]
fn memory64_counted_copy_uses_the_selected_width_without_enabling_runtime() -> Result<()> {
    let source = include_str!("../../tests/memory64/profile-grow.wat.txt");
    let bytes = wat::parse_str(source)?;
    let expansion = crate::source::expand::lower(source, true)?;
    let mut locations = Locations::default();
    locations.record(0, Path::new("memory64.wat"), source, source, &expansion)?;
    let (copy, sites) = locations.rewrite(&bytes, "__test_")?;
    let profile = wasmparser::WasmFeatures::WASM2
        | wasmparser::WasmFeatures::MULTI_MEMORY
        | wasmparser::WasmFeatures::MEMORY64;
    wasmparser::Validator::new_with_features(profile).validate_all(&copy)?;
    // The usual host still refuses this validated, compile-only output.
    assert!(compiler::validate(&copy).is_err());
    let mut accesses = Vec::new();
    for payload in wasmparser::Parser::new(0).parse_all(&copy) {
        if let Payload::CodeSectionEntry(body) = payload? {
            for op in body.get_operators_reader()? {
                match op? {
                    wasmparser::Operator::MemorySize { mem } => accesses.push(("size", mem)),
                    wasmparser::Operator::MemoryGrow { mem } => accesses.push(("grow", mem)),
                    wasmparser::Operator::I64ExtendI32U => accesses.push(("extend", 0)),
                    _ => {}
                }
            }
        }
    }
    assert_eq!(
        accesses,
        [
            ("size", 0),
            ("extend", 0),
            ("grow", 0),
            ("size", 0),
            ("extend", 0),
            ("size", 1),
            ("grow", 1),
            ("size", 1),
        ]
    );
    let growth: Vec<_> = sites
        .iter()
        .filter(|site| site.growth_pages.is_some())
        .collect();
    assert_eq!(growth.len(), 2);
    assert_eq!(&bytes[growth[0].offset..growth[0].offset + 2], &[0x40, 0]);
    assert_eq!(&bytes[growth[1].offset..growth[1].offset + 2], &[0x40, 1]);
    Ok(())
}
