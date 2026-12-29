//! Parameter names at explicit arguments and advisory SIMD scheduling.
use super::{
    identifier_key, Binding, Form, Serialize, SimdHint, SimdReview, Snapshot, TokenKind, Tree,
};
use crate::compiler::interleave::{Review, AUTO_WIDTH};
use anyhow::Result;
use std::collections::BTreeMap;
use wasmparser::Operator;

#[derive(Serialize)]
pub(super) struct ParameterHint<'a> {
    callee: &'a str,
    parameter: &'a str,
    argument: usize,
    pub(super) start: usize,
    pub(super) end: usize,
}

impl<'a> Tree<'a> {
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

const INTERLEAVE: &str = "SIMD_INTERLEAVE";

// Resolve numeric slots and decoded names to one index. Restrict review to
// direct declarations whose local namespace is complete in this source.
type Locals<'a> = BTreeMap<Binding<'a>, u32>;

fn locals<'a>(f: &'a Form<'_>) -> Option<Locals<'a>> {
    let mut ids = Locals::new();
    let mut next = 0;
    for group in f.function_header() {
        match group.head() {
            "export" => continue,
            "param" | "local" | "result" => {}
            _ => return None,
        }
        let name = group.identifier();
        let types = &group.children[1 + usize::from(!name.is_empty())..];
        if !name.is_empty() {
            ids.insert(Binding::parse(name)?, next);
        }
        for ty in types {
            if !matches!(ty.text, "i32" | "i64" | "v128") {
                return None;
            }
            if group.head() != "result" {
                ids.insert(Binding::Slot(next as usize), next);
                next += 1;
            }
        }
    }
    Some(ids)
}

fn slot(ids: &Locals<'_>, name: &Form<'_>) -> Option<u32> {
    ids.get(&Binding::parse(name.text)?).copied()
}

// Keep each immediate with its instruction. The input is already checked,
// so signedness, lane values and shuffle masks need no second parser.
fn immediates(op: &str, rest: &[Form<'_>]) -> Option<usize> {
    Some(match op {
        "local.get" | "local.set" | "local.tee" | "i32.const" | "i64.const"
        | "i32x4.extract_lane" | "br_if" => 1,
        "i8x16.shuffle" => 16,
        "v128.const" => match rest.first()?.text {
            "i8x16" => 17,
            "i16x8" => 9,
            "i32x4" | "f32x4" => 5,
            "i64x2" | "f64x2" => 3,
            _ => return None,
        },
        _ => 0,
    })
}

// None means the encoding is uncertain. Only a proven binary barrier may
// cut a window. An unrecognized spelling could instead lengthen a chain,
// so the caller discards the entire function in that case.
fn operation(review: &mut Review, op: &str) -> Option<bool> {
    use Operator::*;
    Some(review.push(match op {
        "i32.add" => I32Add,
        "i32.sub" => I32Sub,
        "i32.mul" => I32Mul,
        "i32.and" => I32And,
        "i32.or" => I32Or,
        "i32.xor" => I32Xor,
        "i32.shl" => I32Shl,
        "i32.shr_u" => I32ShrU,
        "i32.shr_s" => I32ShrS,
        "i32.rotl" => I32Rotl,
        "i32.rotr" => I32Rotr,
        "i64.add" => I64Add,
        "i64.sub" => I64Sub,
        "i64.mul" => I64Mul,
        "i64.and" => I64And,
        "i64.or" => I64Or,
        "i64.xor" => I64Xor,
        "i64.shl" => I64Shl,
        "i64.shr_u" => I64ShrU,
        "i64.shr_s" => I64ShrS,
        "i64.rotl" => I64Rotl,
        "i64.rotr" => I64Rotr,
        "i32x4.splat" => I32x4Splat,
        "v128.not" => V128Not,
        "v128.and" => V128And,
        "v128.or" => V128Or,
        "v128.xor" => V128Xor,
        "i32x4.add" => I32x4Add,
        "i32x4.sub" => I32x4Sub,
        "i32x4.mul" => I32x4Mul,
        "i32x4.shl" => I32x4Shl,
        "i32x4.shr_u" => I32x4ShrU,
        "i32x4.shr_s" => I32x4ShrS,
        _ => return None,
    }))
}

struct Scanner<'a, 's> {
    tree: &'a Tree<'s>,
    ids: &'a Locals<'a>,
    hints: &'a mut Vec<SimdHint>,
    review: Review,
    start: Option<usize>,
}

impl Scanner<'_, '_> {
    fn barrier(&mut self) {
        self.start = None;
        if let Some(range) = self.review.finish() {
            self.hints.push(SimdHint {
                code: INTERLEAVE.into(),
                op: "local.set".into(),
                lanes: AUTO_WIDTH,
                message: "Possible independent SIMD chains. Try --interleave=auto and compare with --interleave=off.".into(),
                span: self.tree.span(range.start, range.len()),
                file: String::new(),
            });
        }
    }

    fn emit(&mut self, op: &str, args: &[Form<'_>], first: usize, end: usize) -> Option<()> {
        let start = *self.start.get_or_insert(first);
        let keep = match op {
            "local.get" => self.review.push(Operator::LocalGet {
                local_index: slot(self.ids, args.first()?)?,
            }),
            "local.set" => {
                self.start = None;
                self.review.set(slot(self.ids, args.first()?)?, start..end)
            }
            "i32.const" | "i64.const" => self.review.literal(false),
            "v128.const" => self.review.literal(true),
            "i8x16.shuffle" => self.review.shuffle(),
            "i32x4.extract_lane" | "v128.load" | "v128.store" | "v128.any_true" | "drop"
            | "nop" | "select" | "local.tee" | "br_if" | "unreachable" | "i32.div_s"
            | "i32.load" => false,
            _ => operation(&mut self.review, op)?,
        };
        if !keep {
            self.barrier();
        }
        Some(())
    }

    // Visit folded operands in the same postorder as WAT emission. A nested
    // write has no disjoint source interval, so refuse that function.
    fn folded(&mut self, node: &Form<'_>, root: &Form<'_>) -> Option<()> {
        let (op, rest) = node.children.split_first()?;
        if op.text == "local.set" && node.start != root.start {
            return None;
        }
        let (args, operands) = rest.split_at_checked(immediates(op.text, rest)?)?;
        for child in operands {
            self.folded(child, root)?;
        }
        self.emit(op.text, args, root.start, root.start + root.text.len())
    }

    fn sequence(&mut self, mut body: &[Form<'_>]) -> Option<()> {
        while let Some((node, rest)) = body.split_first() {
            body = rest;
            if matches!(node.head(), "block" | "loop") {
                self.barrier();
                let inner = &node.children[1 + usize::from(!node.identifier().is_empty())..];
                self.sequence(inner)?;
                self.barrier();
            } else if !node.children.is_empty() {
                if self.start.is_some() {
                    return None;
                }
                self.folded(node, node)?;
            } else {
                let (args, tail) = body.split_at_checked(immediates(node.text, body)?)?;
                let last = args.last().unwrap_or(node);
                self.emit(node.text, args, node.start, last.start + last.text.len())?;
                body = tail;
            }
        }
        Some(())
    }
}

fn adjacent(text: &str, from: usize, to: usize) -> bool {
    text.get(from..to)
        .is_some_and(|gap| gap.trim_matches([' ', '\t', '\r', '\n']).is_empty())
}

pub(super) fn review(tree: &Tree<'_>, file: &str, extra: bool) -> Result<SimdReview> {
    // Reuse the bundled parser for directive grammar, UTF-8 safety and
    // reason visibility. Plain unannotated lint needs no guest review.
    let annotated = tree.tokens.iter().any(|token| {
        if token.kind != TokenKind::LineComment {
            return false;
        }
        let mut words = token.src(tree.text)[2..].split_ascii_whitespace();
        words.next() == Some("@lint-ignore")
            && words.next().and_then(|word| word.split(':').next()) == Some(INTERLEAVE)
    });
    let mut result = SimdReview::default();
    if extra || annotated {
        result = serde_json::from_slice(&crate::host::simd_hint_record(tree.text)?)?;
        if !extra {
            result.hints.clear();
        }
    }
    let mut found = Vec::new();
    if tree.root.head() == "module"
        && tree.text.contains("v128")
        && !tree
            .tokens
            .iter()
            .any(|token| token.kind == TokenKind::Annotation)
        && !tree
            .root
            .children
            .iter()
            .any(|f| f.semantic_declaration() || f.head() == "import-source")
    {
        for f in tree.root.children.iter().filter(|f| f.head() == "func") {
            if let Some(ids) = locals(f) {
                let header =
                    1 + usize::from(!f.identifier().is_empty()) + f.function_header().count();
                let before = found.len();
                let mut scanner = Scanner {
                    tree,
                    ids: &ids,
                    hints: &mut found,
                    review: Review::default(),
                    start: None,
                };
                if scanner.sequence(&f.children[header..]).is_some() {
                    scanner.barrier();
                } else {
                    found.truncate(before);
                }
            }
        }
    }

    // The guest recognizes the spelling as an unknown rule. Only native
    // review can associate that directive with an actual source window.
    let mut previous = None;
    let mut entries = result.lint_ignores.iter_mut().peekable();
    while let Some(ignore) = entries.next() {
        ignore.file = file.to_owned();
        if ignore.code == INTERLEAVE && ignore.status == "unknown" {
            let end = ignore.span.end;
            let index = found.partition_point(|hint| hint.span.start < end);
            let duplicate = previous.is_some_and(|at| adjacent(tree.text, at, ignore.span.start))
                || entries
                    .peek()
                    .is_some_and(|next| adjacent(tree.text, end, next.span.start));
            if duplicate {
                ignore.status = "duplicate".into();
            } else if let Some(hint) = found
                .get_mut(index)
                .filter(|hint| adjacent(tree.text, end, hint.span.start))
            {
                ignore.status = "suppressed".into();
                ignore.target = Some(hint.span.clone());
                hint.code.clear();
            } else {
                ignore.status = "unmatched".into();
            }
        }
        previous = Some(ignore.span.end);
    }
    if !extra {
        result.lint_ignores.retain(|entry| entry.code == INTERLEAVE);
    }
    result
        .hints
        .extend(found.into_iter().filter(|hint| !hint.code.is_empty()));
    if extra && result.hints.iter().any(|hint| hint.code == INTERLEAVE) {
        result.hints.sort_by_key(|hint| hint.span.start);
    }
    for hint in &mut result.hints {
        hint.file = file.to_owned();
    }
    Ok(result)
}
