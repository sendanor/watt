//! Present verified parameter names at explicit argument positions.
use super::{identifier_key, Serialize, Snapshot, TokenKind, Tree};
use anyhow::Result;
use std::collections::BTreeMap;

#[derive(Serialize)]
pub(super) struct ParameterHint<'a> {
    callee: &'a str,
    parameter: &'a str,
    argument: usize,
    pub(super) start: usize,
    pub(super) end: usize,
}

impl<'a> Tree<'a> {
    // TODO WATT-023 Port native parameter hints to guest queries, formatter previews and bounded language-server sessions.
    pub(super) fn parameter_hints<'b>(&self, view: &'b Snapshot) -> Vec<ParameterHint<'b>> {
        // The analyzed view follows declaration order. Export display names
        // and synthetic names for anonymous functions are not WAT bindings.
        let parameters: BTreeMap<_, _> = self
            .function_declarations()
            .zip(&view.symbols)
            .filter_map(|((_, function), symbol)| {
                symbol.index?;
                Some((identifier_key(function.identifier())?, symbol))
            })
            .collect();
        let mut pending: Vec<_> = self
            .root
            .children
            .iter()
            .filter(|form| form.head() == "func")
            .collect();
        let mut hints = Vec::new();
        while let Some(form) = pending.pop() {
            pending.extend(
                form.children
                    .iter()
                    .filter(|child| !child.children.is_empty()),
            );
            let [operator, target, args @ ..] = form.children.as_slice() else {
                continue;
            };
            if operator.text != "call" {
                continue;
            }
            let Some(name) = identifier_key(target.text) else {
                continue;
            };
            let Some(symbol) = parameters.get(name.as_ref()) else {
                continue;
            };
            let params = &symbol.params;

            // A folded numeric literal produces exactly one value. A shorter
            // call may consume stack operands, and a nested call may produce
            // several results. Neither permits positional hints here.
            if args.len() != params.len()
                || !args.iter().all(|arg| {
                    arg.children.len() == 2
                        && matches!(
                            arg.head(),
                            "i32.const" | "i64.const" | "f32.const" | "f64.const"
                        )
                })
            {
                continue;
            }
            for (index, (arg, (parameter, _))) in args.iter().zip(params.iter()).enumerate() {
                if !parameter.is_empty() {
                    hints.push(ParameterHint {
                        callee: &symbol.name,
                        parameter,
                        argument: index + 1,
                        start: arg.start,
                        end: arg.start + arg.text.len(),
                    });
                }
            }
        }
        hints.sort_unstable_by_key(|hint| hint.start);
        hints
    }

    pub(super) fn annotated_format(&self, hints: &[ParameterHint<'_>]) -> Result<String> {
        if hints.is_empty() {
            return Ok(self.formatted());
        }
        let mut annotated = String::with_capacity(self.text.len());
        let mut copied = 0;
        for hint in hints {
            if hint.parameter.contains("(;")
                || hint.parameter.contains(";)")
                || hint.parameter.contains(['\n', '\r'])
            {
                continue;
            }
            let comment = format!("(; {}: ;)", hint.parameter);
            annotated.push_str(&self.text[copied..hint.start]);
            let previous = self
                .tokens
                .partition_point(|token| token.offset < hint.start);
            let existing = self.tokens[..previous]
                .iter()
                .rfind(|token| token.kind != TokenKind::Whitespace)
                .is_some_and(|token| {
                    token.kind == TokenKind::BlockComment && token.src(self.text) == comment
                });
            if !existing {
                annotated.push_str(&comment);
                annotated.push(' ');
            }
            copied = hint.start;
        }
        annotated.push_str(&self.text[copied..]);
        Ok(Tree::parse(&annotated)?.formatted())
    }
}

pub(super) fn lsp_position(value: &serde_json::Value) -> Result<(u64, u64)> {
    use anyhow::Context;
    Ok((
        value["line"].as_u64().context("missing line")?,
        value["character"].as_u64().context("missing character")?,
    ))
}

pub(super) fn lsp_hints(
    text: &str,
    hints: &[ParameterHint<'_>],
    selection: &serde_json::Value,
) -> Result<Vec<serde_json::Value>> {
    let start = lsp_position(&selection["start"])?;
    let end = lsp_position(&selection["end"])?;
    anyhow::ensure!(start <= end, "invalid hint range");
    let mut line = 0;
    let mut character = 0;
    let mut previous = 0;
    let mut result = Vec::new();
    for hint in hints {
        // The hints are in byte order. Count UTF-16 units once, including
        // text between arguments, and stop at the end of the visible range.
        for (offset, ch) in text[previous..hint.start].char_indices() {
            if crate::source::newline_at(text.as_bytes(), previous + offset) {
                line += 1;
                character = 0;
            } else {
                character += ch.len_utf16() as u64;
            }
        }
        previous = hint.start;
        if (line, character) >= end {
            break;
        }
        if (line, character) >= start {
            result.push(serde_json::json!({
                "position": {"line":line,"character":character},
                "label": format!("{}:", hint.parameter),
                "kind": 2,
                "paddingRight": true,
            }));
        }
    }
    Ok(result)
}
