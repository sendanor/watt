//! Decode code metadata independently of Wasm validation, which ignores
//! custom sections. See https://webassembly.github.io/spec/metadata/code/binary.html.
use super::Indices;
use anyhow::{ensure, Result};
use std::collections::BTreeMap;
use wasm_encoder::{reencode::Reencode, CustomSection, Encode, Function, Instruction, Module};
use wasmparser::{BinaryReader, OperatorsReader};

pub(crate) const NAME: &str = "metadata.code.branch_hint";

#[derive(Default)]
pub(crate) struct Section {
    present: bool,
    rows: BTreeMap<u32, Vec<(u32, u8)>>,
}

impl Section {
    pub(crate) fn read(
        &mut self,
        data: &[u8],
        code_started: bool,
        output: &mut Self,
    ) -> Result<()> {
        ensure!(
            !code_started && !self.present,
            "expected one branch hint section before code"
        );
        // The size in each record is a u32. wasmparser 0.217's typed
        // reader takes just one byte and rejects legal padded sizes.
        let mut reader = BinaryReader::new(data, 0);
        for _ in 0..reader.read_var_u32()? {
            let function = reader.read_var_u32()?;
            ensure!(
                self.rows.keys().next_back() < Some(&function),
                "unordered branch hint function {function}"
            );
            let mut sites = Vec::new();
            for _ in 0..reader.read_var_u32()? {
                let offset = reader.read_var_u32()?;
                ensure!(
                    sites.last().map(|&(at, _)| at) < Some(offset),
                    "unordered branch hint offset {offset}"
                );
                ensure!(reader.read_var_u32()? == 1, "expected one branch hint byte");
                let value = reader.read_u8()?;
                ensure!(value <= 1, "invalid branch hint value {value}");
                sites.push((offset, value));
            }
            self.rows.insert(function, sites);
        }
        ensure!(reader.eof(), "trailing branch hint bytes");
        self.present = true;
        output.present = true;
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
        ensure!(
            !self.present || code_started,
            "branch hint section requires code"
        );
        if let Some((index, _)) = self.rows.first_key_value() {
            anyhow::bail!("branch hint for missing or imported function {index}");
        }
        Ok(())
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
        if !self.present {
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
