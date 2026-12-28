//! Keep source targets through the WAT parser's folded-instruction expansion.
use super::{
    blank,
    expand::{Expansion, Located},
    Form, Token, TokenKind,
};
use anyhow::{bail, ensure, Result};
use std::collections::BTreeMap;
use wast::core::{BranchHint, FuncKind, ModuleField, ModuleKind};

const HINT: &str = "@metadata.code.branch_hint";

// Only the known section is supported here. Other @custom payloads still
// need the separate opaque-section placement and provenance rules.
pub(super) fn annotation(
    token: Token,
    source: &str,
    depth: usize,
    next: Option<Token>,
) -> Result<&'static str> {
    let at = token.offset;
    if source[..at].ends_with('(') {
        match token.annotation(source)?.as_ref() {
            "metadata.code.branch_hint" => return Ok(HINT),
            "custom"
                if depth == 2
                    && next.is_some_and(|t| {
                        t.kind == TokenKind::String
                            && t.string(source).as_ref() == &HINT.as_bytes()[1..]
                    }) =>
            {
                return Ok("@custom")
            }
            _ => {}
        }
    }
    bail!("unsupported annotation at byte {at}")
}

#[derive(Default)]
pub(super) struct Annotations {
    first: Option<usize>,
    raw: bool,
    // Source byte of the target opcode -> (annotation byte, payload).
    targets: BTreeMap<usize, (usize, u32)>,
}

impl Annotations {
    pub(super) fn site(&self) -> Option<usize> {
        self.first
    }

    pub(super) fn has_targets(&self) -> bool {
        !self.targets.is_empty()
    }

    pub(super) fn collect(
        module: &Form<'_>,
        wat: &mut [u8],
        origin: Option<&Expansion>,
    ) -> Result<Self> {
        let mut annotations = Self::default();
        if module.text.contains("(@") {
            annotations.visit(module, wat, origin)?;
        }
        Ok(annotations)
    }

    fn visit(
        &mut self,
        parent: &Form<'_>,
        wat: &mut [u8],
        origin: Option<&Expansion>,
    ) -> Result<()> {
        for (i, form) in parent.children.iter().enumerate() {
            let at = form.start;
            let invalid = |reason: &str| {
                let byte = origin.map_or(at, |expansion| expansion.original(at));
                Located(at, format!("invalid branch hint at byte {byte}: {reason}"))
            };
            match form.head() {
                "@custom" => {
                    ensure!(self.first.is_none(), invalid("duplicate section"));
                    ensure!(
                        form.children.get(2).is_some_and(|place| {
                            place.head() == "before"
                                && place.children.len() == 2
                                && place.children[1].text == "code"
                        }),
                        invalid("expected (before code)")
                    );
                    self.first = Some(at);
                    self.raw = true;
                }
                HINT => {
                    ensure!(!self.raw, invalid("duplicate section"));
                    self.first.get_or_insert(at);
                    let [_, data] = form.children.as_slice() else {
                        bail!(invalid("expected one byte string"));
                    };
                    let value = match data.string().ok().as_deref() {
                        Some("\0") => 0,
                        Some("\x01") => 1,
                        _ => bail!(invalid("expected a single 00 or 01 byte")),
                    };
                    let target = parent
                        .children
                        .get(i + 1)
                        .ok_or_else(|| invalid("missing instruction"))?;
                    let opcode = target.children.first().unwrap_or(target);
                    ensure!(
                        matches!(opcode.text, "if" | "br_if"),
                        invalid("expected if or br_if")
                    );
                    self.targets.insert(opcode.start, (at, value));
                    blank(&mut wat[at..at + form.text.len()]);
                }
                _ => self.visit(form, wat, origin)?,
            }
        }
        Ok(())
    }

    pub(super) fn attach(mut self, module: &mut wast::Wat<'_>) -> Result<(), wast::Error> {
        if self.targets.is_empty() {
            return Ok(());
        }
        // wast 217 records the next *emitted* instruction, which can be
        // a folded operand. Bind to the operator's own source token instead.
        if let wast::Wat::Module(wast::core::Module {
            kind: ModuleKind::Text(fields),
            ..
        }) = module
        {
            for field in fields {
                if let ModuleField::Func(wast::core::Func {
                    kind: FuncKind::Inline { expression, .. },
                    ..
                }) = field
                {
                    let mut hints = Vec::new();
                    for (instr_index, span) in expression
                        .instr_spans
                        .as_deref()
                        .unwrap_or_default()
                        .iter()
                        .enumerate()
                    {
                        if let Some((_, value)) = self.targets.remove(&span.offset()) {
                            hints.push(BranchHint { instr_index, value });
                        }
                    }
                    expression.branch_hints = hints.into();
                }
            }
        }
        if let Some((at, _)) = self.targets.into_values().next() {
            return Err(wast::Error::new(
                wast::token::Span::from_offset(at),
                "branch hint outside a function body".into(),
            ));
        }
        Ok(())
    }
}
