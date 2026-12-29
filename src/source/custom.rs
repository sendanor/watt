//! Explicit WAT @custom records only. A generated debug name section has
//! no source declaration and must never be copied by matching its name.
use super::{
    expand::{Expansion, Located},
    Form,
};
use crate::compiler::hints;
use anyhow::{bail, ensure, Context, Result};
use wasm_encoder::{CustomSection, Section as _};
use wasmparser::{Parser, Payload};
use wast::parser::{parse, ParseBuffer};

// Binary order differs from numeric section id. Slot zero is before first,
// each core section has a before/after pair and the final slot is after last.
const ANCHORS: [(&str, u8); 13] = [
    ("type", 1),
    ("import", 2),
    ("func", 3),
    ("table", 4),
    ("memory", 5),
    ("tag", 13),
    ("global", 6),
    ("export", 7),
    ("start", 8),
    ("elem", 9),
    ("datacount", 12),
    ("code", 10),
    ("data", 11),
];
const LAST: usize = ANCHORS.len() * 2 + 1;

pub(crate) struct Declaration {
    pub(super) name: String,
    data: Vec<u8>,
    slot: usize,
    at: usize,
    original: usize,
}

impl Declaration {
    pub(super) fn parse(field: &Form<'_>, origin: Option<&Expansion>) -> Result<Self> {
        let [_, name, chunks @ ..] = field.children.as_slice() else {
            bail!("expected a custom section name");
        };
        let name = name.string().context("expected a UTF-8 section name")?;
        let mut chunks = chunks;
        let mut slot = LAST;
        if let [placement, rest @ ..] = chunks {
            if placement.text.starts_with('(') {
                let [side, anchor] = placement.children.as_slice() else {
                    bail!("expected a custom section placement");
                };
                slot = match (side.text, anchor.text) {
                    ("before", "first") => 0,
                    ("after", "last") => LAST,
                    (side @ ("before" | "after"), name) => {
                        let index = ANCHORS
                            .iter()
                            .position(|&(key, _)| key == name)
                            .context("unknown custom section anchor")?;
                        1 + index * 2 + usize::from(side == "after")
                    }
                    _ => bail!("expected before or after"),
                };
                chunks = rest;
            }
        }
        let mut data = Vec::new();
        for chunk in chunks {
            let buffer = ParseBuffer::new(chunk.text)?;
            data.extend_from_slice(parse::<&[u8]>(&buffer).context("expected a byte string")?);
        }
        Ok(Self {
            name,
            data,
            slot,
            at: field.start,
            original: origin.map_or(field.start, |expansion| expansion.original(field.start)),
        })
    }
}

// In the script form (module binary "...") every section came from the
// caller. No WAT encoder created a debug name section for this module.
pub(super) fn binary(wasm: &[u8], at: usize) -> Result<Vec<Declaration>> {
    let mut slot = 0;
    let mut declarations = Vec::new();
    for payload in Parser::new(0).parse_all(wasm) {
        let payload = payload?;
        if let Payload::CustomSection(custom) = &payload {
            declarations.push(Declaration {
                name: custom.name().into(),
                data: custom.data().into(),
                slot,
                at,
                original: at,
            });
        } else if let Some((id, _)) = payload.as_section() {
            if let Some(index) = ANCHORS.iter().position(|&(_, key)| key == id) {
                slot = (index + 1) * 2;
            }
        }
    }
    Ok(declarations)
}

// For linked modules, source imports and library exports may disappear.
// Keep their boundaries in the section order without adding empty sections.
// The first raw hint declaration anchors the single merged hint section.
pub(crate) fn insert(
    wasm: Vec<u8>,
    declarations: &mut [Declaration],
    linked: Option<&hints::Section>,
) -> Result<Vec<u8>> {
    if declarations.is_empty() {
        return Ok(wasm);
    }
    let mut ends = [None; ANCHORS.len()];
    for item in Parser::new(0).parse_all(&wasm) {
        if let Some((id, range)) = item?.as_section() {
            if let Some(index) = ANCHORS.iter().position(|&(_, key)| key == id) {
                ends[index] = Some(range.end);
            }
        }
    }
    declarations.sort_by_key(|section| section.slot);
    let mut output = Vec::new();
    let mut start = 0;
    let mut emitted_hint = false;
    for section in declarations {
        let slot = section.slot;
        if linked.is_none() && slot != 0 && slot != LAST {
            let index = (slot - 1) / 2;
            let name = ANCHORS[index].0;
            let kind = if section.name == hints::NAME {
                "branch hint"
            } else {
                "custom section"
            };
            ensure!(
                ends[index].is_some(),
                Located(
                    section.at,
                    format!(
                        "missing {name} section for {kind} at byte {}",
                        section.original
                    )
                )
            );
        }
        let end = if slot == LAST {
            wasm.len()
        } else {
            ends[..slot / 2]
                .iter()
                .flatten()
                .next_back()
                .copied()
                .unwrap_or(8)
        };
        output.extend_from_slice(&wasm[start..end]);
        start = end;
        let mut data = section.data.as_slice().into();
        if let Some(hints) = linked.filter(|_| section.name == hints::NAME) {
            if emitted_hint {
                continue;
            }
            emitted_hint = true;
            data = hints.bytes().into();
        }
        CustomSection {
            name: section.name.as_str().into(),
            data,
        }
        .append_to(&mut output);
    }
    output.extend_from_slice(&wasm[start..]);
    Ok(output)
}

pub(crate) fn declares_hints(declarations: &[Declaration]) -> bool {
    declarations
        .iter()
        .any(|section| section.name == hints::NAME)
}
