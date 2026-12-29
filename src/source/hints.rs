//! Keep source targets through the WAT parser's folded-instruction expansion.
use super::{
    blank, custom,
    expand::{Expansion, Located},
    Form, Token, TokenKind,
};
use anyhow::{bail, ensure, Context, Result};
use std::collections::BTreeMap;
use wast::core::{BranchHint, FuncKind, ModuleField, ModuleKind};

const HINT: &str = "@metadata.code.branch_hint";

// https://webassembly.github.io/spec/core/text/lexical.html#annotations
// Compact unknown annotations to single whitespace tokens, keeping the
// original range for editors. The lexer already checked strings, escapes and
// comments. Only parentheses in the token stream can affect the depth.
pub(super) fn trivia(source: &str, tokens: &mut Vec<Token>) -> Result<()> {
    let mut depth = 0usize;
    let mut start = 0;
    let mut kept = 0;
    for i in 0..tokens.len() {
        let mut token = tokens[i];
        if token.kind == TokenKind::LParen {
            let at = token.offset + 1;
            if source.as_bytes().get(at) == Some(&b'@') {
                let invalid = || Located(at, format!("invalid annotation ID at byte {at}"));
                let id = tokens
                    .get(i + 1)
                    .filter(|id| id.kind == TokenKind::Annotation)
                    .ok_or_else(invalid)?;
                // wast 217 rejects an empty quoted name. The core grammar
                // permits that spelling. A bare ID must be nonempty.
                let known = id.src(source) != "@\"\""
                    && matches!(
                        id.annotation(source).map_err(|_| invalid())?.as_ref(),
                        "custom" | "metadata.code.branch_hint"
                    );
                if depth == 0 && !known {
                    start = token.offset;
                    depth = 1;
                    continue;
                }
            }
        }
        if depth != 0 {
            match token.kind {
                TokenKind::LParen => depth += 1,
                TokenKind::RParen => depth -= 1,
                _ => {}
            }
            if depth != 0 {
                continue;
            }
            token = Token {
                kind: TokenKind::Whitespace,
                offset: start,
                len: u32::try_from(token.offset + 1 - start)?,
            };
        }
        tokens[kept] = token;
        kept += 1;
    }
    ensure!(
        depth == 0,
        Located(start, format!("unclosed annotation at byte {start}"))
    );
    tokens.truncate(kept);
    Ok(())
}

pub(super) fn annotation(token: Token, source: &str, depth: usize) -> Result<&'static str> {
    let at = token.offset;
    if !source[..at].ends_with('(') {
        bail!(Located(
            at,
            format!("annotation ID must immediately follow '(' at byte {at}")
        ));
    }
    match token.annotation(source)?.as_ref() {
        "metadata.code.branch_hint" => return Ok(HINT),
        "custom" if depth == 2 => return Ok("@custom"),
        _ => {}
    }
    bail!("unsupported annotation at byte {at}")
}

#[derive(Default)]
pub(super) struct Annotations {
    pub(super) customs: Vec<custom::Declaration>,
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
                    let section = custom::Declaration::parse(form, origin).with_context(|| {
                        let byte = origin.map_or(at, |e| e.original(at));
                        Located(at, format!("invalid custom section at byte {byte}"))
                    })?;
                    if section.name == crate::compiler::hints::NAME {
                        ensure!(self.first.is_none(), invalid("duplicate section"));
                        self.first = Some(at);
                        self.raw = true;
                    }
                    self.customs.push(section);
                    blank(&mut wat[at..at + form.text.len()]);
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
