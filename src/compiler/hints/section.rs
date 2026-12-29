//! Branch metadata and final output filtering shared by the CLI and Studio.
//! Both hosts validate the complete core module before calling this reader.
use std::collections::BTreeMap;
use wasmparser::{BinaryReader, FunctionBody, Operator, Parser, Payload, TypeRef};

// Shared with the interpreter, which does not depend on anyhow.
type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

macro_rules! require {
    ($condition:expr, $($message:tt)*) => {
        if !$condition {
            return Err(format!($($message)*).into());
        }
    };
}

pub(crate) const NAME: &str = "metadata.code.branch_hint";

#[derive(Default)]
pub(crate) struct Section {
    pub(super) start: Option<usize>,
    pub(super) rows: BTreeMap<u32, Vec<(u32, u8)>>,
}

impl Section {
    // A saved binary supplies absolute positions. Linking instead reports
    // the original annotation and positions relative to its payload.
    pub(super) fn decode(
        &mut self,
        mut reader: BinaryReader<'_>,
        code_started: bool,
    ) -> Result<()> {
        let start = reader.original_position();
        require!(
            !code_started && self.start.is_none(),
            "expected one branch hint section before code at byte {start}"
        );
        // The size in each record is a u32. wasmparser 0.217's typed
        // reader takes just one byte and rejects legal padded sizes.
        for _ in 0..reader.read_var_u32()? {
            let at = reader.original_position();
            let function = reader.read_var_u32()?;
            require!(
                self.rows.keys().next_back() < Some(&function),
                "unordered branch hint function {function} at byte {at}"
            );
            let mut sites = Vec::new();
            for _ in 0..reader.read_var_u32()? {
                let at = reader.original_position();
                let offset = reader.read_var_u32()?;
                require!(
                    sites.last().map(|&(at, _)| at) < Some(offset),
                    "unordered branch hint offset {offset} in function {function} at byte {at}"
                );
                let at = reader.original_position();
                require!(
                    reader.read_var_u32()? == 1,
                    "expected one branch hint byte in function {function} offset {offset} at byte {at}"
                );
                let at = reader.original_position();
                let value = reader.read_u8()?;
                require!(
                    value <= 1,
                    "invalid branch hint value {value} in function {function} offset {offset} at byte {at}"
                );
                sites.push((offset, value));
            }
            self.rows.insert(function, sites);
        }
        require!(
            reader.eof(),
            "trailing branch hint bytes at byte {}",
            reader.original_position()
        );
        self.start = Some(start);
        Ok(())
    }

    // Check only referenced bodies before the profiling host runs the
    // original module. A byte that looks like an opcode inside an immediate
    // is never a valid target. Offsets start at the locals vector.
    fn check_body(&mut self, function: u32, body: &FunctionBody<'_>) -> Result<()> {
        let Some(row) = self.rows.remove(&function) else {
            return Ok(());
        };
        let range = body.range();
        let mut ops = body.get_operators_reader()?;
        for (offset, _) in row {
            require!(
                (offset as usize) < range.len(),
                "branch hint function {function} offset {offset} outside body at byte {}",
                range.start
            );
            let at = range.start + offset as usize;
            while !ops.eof() && ops.original_position() < at {
                ops.read()?;
            }
            require!(
                !ops.eof() && ops.original_position() == at,
                "branch hint function {function} offset {offset} at byte {at} is not an instruction boundary"
            );
            require!(
                matches!(ops.read()?, Operator::If { .. } | Operator::BrIf { .. }),
                "branch hint function {function} offset {offset} at byte {at} requires if or br_if"
            );
        }
        Ok(())
    }

    pub(super) fn check_end(self, code_started: bool) -> Result<()> {
        let Some(start) = self.start else {
            return Ok(());
        };
        require!(
            code_started,
            "branch hint section requires code (payload at byte {start})"
        );
        if let Some((index, _)) = self.rows.first_key_value() {
            return Err(format!(
                "branch hint for missing or imported function {index} in section at byte {start}"
            )
            .into());
        }
        Ok(())
    }
}

// Profiling rejects start sections. A build may include them, but cannot
// discard a malformed hint even if it came from an external compiler.
pub(crate) fn inspect(
    bytes: &[u8],
    mut visit: impl FnMut(&Payload<'_>) -> Result<()>,
) -> Result<()> {
    let mut hints = Section::default();
    let mut code = false;
    let mut function = 0;
    for payload in Parser::new(0).parse_all(bytes) {
        let payload = payload?;
        visit(&payload)?;
        match payload {
            Payload::ImportSection(imports) => {
                for import in imports {
                    if matches!(import?.ty, TypeRef::Func(_)) {
                        function += 1;
                    }
                }
            }
            Payload::CustomSection(section) if section.name() == NAME => {
                let reader = BinaryReader::new(section.data(), section.data_offset());
                hints.decode(reader, code).map_err(|error| {
                    if let Some(reason) = error.downcast_ref::<wasmparser::BinaryReaderError>() {
                        return format!(
                            "invalid branch hint at byte {}: {}",
                            reason.offset(),
                            reason.message()
                        )
                        .into();
                    }
                    error
                })?;
            }
            Payload::CodeSectionStart { .. } => code = true,
            Payload::CodeSectionEntry(body) => {
                hints.check_body(function, &body)?;
                function += 1;
            }
            _ => {}
        }
    }
    hints.check_end(code)
}
