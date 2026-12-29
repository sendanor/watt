//! Decode code metadata independently of Wasm validation, which ignores
//! custom sections. See https://webassembly.github.io/spec/metadata/code/binary.html.
use super::Indices;
use anyhow::{ensure, Result};
use wasm_encoder::{reencode::Reencode, CustomSection, Encode, Function, Instruction, Module};
use wasmparser::{BinaryReader, OperatorsReader};

pub(crate) mod section;
pub(crate) use section::{Section, NAME};

// Section ranges omit the id and size prefix. The previous section's
// end includes both, even for padded LEBs and code with multiple bodies.
// Never re-encode retained bytes or expose an incomplete result.
pub(crate) fn strip_custom(bytes: &[u8]) -> Result<Vec<u8>> {
    let mut output = Vec::with_capacity(bytes.len());
    let mut keep = 0;
    let mut end = 8;
    section::inspect(bytes, |payload| {
        if let Some((id, range)) = payload.as_section() {
            if id == 0 {
                output.extend_from_slice(&bytes[keep..end]);
                keep = range.end;
            }
            end = range.end;
        }
        Ok(())
    })
    .map_err(anyhow::Error::from_boxed)?;
    output.extend_from_slice(&bytes[keep..]);
    Ok(output)
}

impl Section {
    pub(crate) fn read(
        &mut self,
        data: &[u8],
        code_started: bool,
        output: &mut Self,
    ) -> Result<()> {
        self.decode(BinaryReader::new(data, 0), code_started)
            .map_err(anyhow::Error::from_boxed)?;
        output.start = self.start;
        Ok(())
    }

    pub(crate) fn body<'a>(
        &mut self,
        source: u32,
        target: u32,
        base: usize,
        output: &'a mut Self,
    ) -> Sites<'a> {
        let row: &mut [(u32, u8)] = match self.rows.remove(&source) {
            Some(row) => output.rows.entry(target).or_insert(row),
            None => &mut [],
        };
        Sites { base, row, next: 0 }
    }

    pub(crate) fn finish(self, code_started: bool) -> Result<()> {
        self.check_end(code_started)
            .map_err(anyhow::Error::from_boxed)
    }

    pub(crate) fn bytes(&self) -> Vec<u8> {
        let mut data = vec![];
        self.rows.len().encode(&mut data);
        for (index, row) in &self.rows {
            index.encode(&mut data);
            row.len().encode(&mut data);
            for (offset, value) in row {
                offset.encode(&mut data);
                data.extend([1, *value]);
            }
        }
        data
    }

    pub(crate) fn emit(&self, module: &mut Module) {
        if self.start.is_none() {
            return;
        }
        module.section(&CustomSection {
            name: NAME.into(),
            data: self.bytes().into(),
        });
    }
}

// Input offsets are relative to the locals vector. Replace a site only
// when decoding its actual opcode, after any probes and widened operands.
pub(crate) struct Sites<'a> {
    base: usize,
    row: &'a mut [(u32, u8)],
    next: usize,
}

impl Sites<'_> {
    pub(super) fn is_empty(&self) -> bool {
        self.row.is_empty()
    }

    pub(crate) fn instruction(
        &mut self,
        map: &mut Indices,
        reader: &mut OperatorsReader<'_>,
        function: &mut Function,
    ) -> Result<()> {
        let position = reader.original_position();
        let op = map.parse_instruction(reader)?;
        self.record(position, &op, function)?;
        function.instruction(&op);
        Ok(())
    }

    pub(crate) fn record(
        &mut self,
        position: usize,
        op: &Instruction<'_>,
        function: &Function,
    ) -> Result<()> {
        if let Some((offset, _)) = self.row.get_mut(self.next) {
            if position - self.base == *offset as usize {
                ensure!(
                    matches!(op, Instruction::If(_) | Instruction::BrIf(_)),
                    "branch hint offset {offset} requires if or br_if"
                );
                *offset = u32::try_from(function.byte_len())?;
                self.next += 1;
            }
        }
        Ok(())
    }

    pub(crate) fn finish(self) -> Result<()> {
        if let Some((offset, _)) = self.row.get(self.next) {
            anyhow::bail!("branch hint offset {offset} is not an instruction boundary");
        }
        Ok(())
    }
}

#[test]
fn branch_hints_follow_inserted_coverage_instructions() -> Result<()> {
    use crate::source;
    let text = r#"(module (func (export "f")
        i32.const 1
        (@metadata.code.branch_hint "\00") if end))"#;
    let expansion = source::expand::lower(text, true)?;
    let source = source::parse(text)?;
    let mut probes = source::coverage::Probes::plan(&source, text, &expansion)?;
    let mut linker = super::Linker {
        probes: Some(&mut probes),
        ..Default::default()
    };
    let mut map = Indices {
        type_base: 0,
        functions: vec![0],
    };
    let bytes = linker.encode(&source.wasm, &source.imports, &mut map, true)?;
    super::validate(&bytes)?;
    let mut hints = None;
    for payload in wasmparser::Parser::new(0).parse_all(&bytes) {
        if let wasmparser::Payload::CustomSection(section) = payload? {
            assert_eq!(section.name(), NAME);
            assert!(hints.replace(section.data()).is_none());
        }
    }
    // A four-byte probe before both the constant and the if.
    assert_eq!(hints.unwrap(), &[1, 0, 1, 3 + 4 + 4, 1, 0]);
    Ok(())
}
