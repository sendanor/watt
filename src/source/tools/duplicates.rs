//! Offline structural comparison. Never resolve a path outside the selection.
use super::{flag, Form, Tree};
use crate::source::index;
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "camelCase")]
struct Location {
    path: String,
    start: usize,
    end: usize,
    start_line: usize,
    end_line: usize,
    symbol: String,
}

#[derive(Serialize)]
struct Group {
    kind: &'static str,
    unit: &'static str,
    occurrences: Vec<Location>,
}

// Keep structural delimiters distinct from every possible source token.
// Bindings and constants have separate namespaces even for numeric operands.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Atom {
    Open,
    Close,
    Token(String),
    Local(usize),
    Label(usize),
    Literal(String),
}

// Group first by the instruction tree, then by the ordered literal values.
// The second key distinguishes exact copies within a family of variants.
type Variants = BTreeMap<Vec<String>, BTreeSet<Location>>;

#[derive(Default)]
struct Matches {
    shapes: BTreeMap<(&'static str, Vec<Atom>), Variants>,
}

impl Matches {
    fn record(&mut self, unit: &'static str, mut shape: Vec<Atom>, occurrence: Location) {
        let mut values = Vec::new();
        for atom in &mut shape {
            if let Atom::Literal(value) = atom {
                values.push(std::mem::take(value));
            }
        }
        self.shapes
            .entry((unit, shape))
            .or_default()
            .entry(values)
            .or_default()
            .insert(occurrence);
    }

    fn groups(self) -> Vec<Group> {
        let mut groups = Vec::new();
        for ((unit, _), variants) in self.shapes {
            if variants.len() > 1 {
                let mut occurrences: Vec<_> = variants.values().flatten().cloned().collect();
                occurrences.sort();
                occurrences.dedup();
                if occurrences.len() > 1 {
                    groups.push(Group {
                        kind: "parameterizable",
                        unit,
                        occurrences,
                    });
                }
            }
            for copies in variants.into_values().filter(|v| v.len() > 1) {
                groups.push(Group {
                    kind: "exact",
                    unit,
                    occurrences: copies.into_iter().collect(),
                });
            }
        }
        groups.sort_by(|a, b| a.occurrences.cmp(&b.occurrences));
        groups
    }
}

#[derive(Default)]
struct Function<'a> {
    locals: BTreeMap<&'a str, usize>,
    count: usize,
    signature: Vec<Atom>,
    labels: Vec<Option<&'a str>>,
    blocks: Vec<(usize, usize, Vec<Atom>)>,
}

impl<'a> Function<'a> {
    // Conservatively skip nominal and inherited signatures until their
    // declaration origin can be proven. Equal spelling is insufficient.
    fn declare(&mut self, form: &Form<'a>, named: bool) -> Option<()> {
        let mut types = &form.children[1..];
        if named {
            if self.locals.insert(types[0].text, self.count).is_some() {
                return None;
            }
            types = &types[1..];
        }
        for ty in types {
            if !matches!(ty.text, "i32" | "i64" | "f32" | "f64") {
                return None;
            }
            self.signature.push(Atom::Token(form.head().into()));
            self.signature.push(Atom::Token(ty.text.into()));
            self.count += usize::from(form.head() != "result");
        }
        Some(())
    }

    fn sequence<'b>(
        &mut self,
        nodes: impl Iterator<Item = &'b Form<'a>>,
        out: &mut Vec<Atom>,
    ) -> Option<()>
    where
        'a: 'b,
    {
        let mut iter = nodes;
        while let Some(node) = iter.next() {
            if !node.children.is_empty() {
                let start = out.len();
                out.push(Atom::Open);
                let mut body = &node.children[..];
                let scoped = matches!(node.head(), "block" | "loop" | "if");
                if scoped {
                    out.push(Atom::Token(node.head().into()));
                    let label = body.get(1).map(|n| n.text).filter(|s| s.starts_with('$'));
                    self.labels.push(label);
                    body = &body[1 + usize::from(label.is_some())..];
                }
                self.sequence(body.iter(), out)?;
                out.push(Atom::Close);
                if scoped {
                    self.labels.pop();
                    // A nested region may branch to a different enclosing
                    // target. Only group independent outer regions.
                    if self.labels.is_empty() {
                        self.blocks.push((
                            node.start,
                            node.start + node.text.len(),
                            out[start..].to_vec(),
                        ));
                    }
                }
                continue;
            }
            let op = node.text;
            out.push(Atom::Token(op.into()));
            match op {
                "local.get" | "local.set" | "local.tee" => {
                    let operand = iter.next()?.text;
                    let index = if operand.starts_with('$') {
                        *self.locals.get(operand)?
                    } else {
                        index(operand)?
                    };
                    if index >= self.count {
                        return None;
                    }
                    out.push(Atom::Local(index));
                }
                "br" | "br_if" => {
                    let target = iter.next()?.text;
                    let depth = if target.starts_with('$') {
                        self.labels
                            .iter()
                            .rev()
                            .position(|label| *label == Some(target))?
                    } else {
                        index(target)?
                    };
                    if depth >= self.labels.len() {
                        return None;
                    }
                    out.push(Atom::Label(depth));
                }
                "i32.const" | "i64.const" | "f32.const" | "f64.const" => {
                    let value = iter.next()?.text;
                    if value.starts_with('$') {
                        return None;
                    }
                    out.push(Atom::Literal(value.into()));
                }
                // A free call, memory or global operand has module identity.
                // Never compare it as an unqualified index or identifier.
                "then" | "else" | "return" | "drop" | "select" | "unreachable" | "nop"
                | "result" | "i32" | "i64" | "f32" | "f64" => {}
                _ if ["i32.", "i64.", "f32.", "f64."]
                    .iter()
                    .any(|prefix| op.starts_with(prefix))
                    && !op.contains("load")
                    && !op.contains("store")
                    && !op.contains("atomic") => {}
                _ => return None,
            }
        }
        Some(())
    }
}

fn collect(tree: &Tree<'_>, path: &str, matches: &mut Matches) {
    let lines: Vec<_> = tree.text.match_indices('\n').map(|(i, _)| i).collect();
    let line = |offset| 1 + lines.partition_point(|&i| i < offset);
    for (ordinal, f) in tree
        .root
        .children
        .iter()
        .filter(|n| n.head() == "func")
        .enumerate()
    {
        let name = f
            .children
            .get(1)
            .map(|n| n.text)
            .filter(|s| s.starts_with('$'));
        let mut function = Function::default();
        let mut body = Vec::new();
        let mut valid = true;
        for node in &f.children[1 + usize::from(name.is_some())..] {
            match node.head() {
                "test" | "export" => continue,
                "param" | "local" | "result" => {
                    valid &= function
                        .declare(node, tree.named_binding(node, f))
                        .is_some()
                }
                _ => body.push(node),
            }
        }
        let mut shape = function.signature.clone();
        if !valid || body.is_empty() || function.sequence(body.into_iter(), &mut shape).is_none() {
            continue;
        }
        let location = |start, end| Location {
            path: path.into(),
            symbol: name.map_or_else(|| format!("#{ordinal}"), String::from),
            start,
            end,
            start_line: line(start),
            end_line: line(end - 1),
        };
        matches.record("function", shape, location(f.start, f.start + f.text.len()));
        for (start, end, block) in function.blocks {
            let mut shape = function.signature.clone();
            shape.extend(block);
            matches.record("block", shape, location(start, end));
        }
    }
}

pub(super) fn run(mut args: Vec<String>) -> Result<u8> {
    ensure!(
        flag(&mut args, "--json") && args.len() >= 2 && args.iter().all(|s| !s.starts_with('-')),
        "expected lint --duplicates FILE FILE... --json"
    );
    args.sort();
    let mut identities = BTreeSet::new();
    let mut revision = Sha256::new();
    let mut matches = Matches::default();
    for path in args {
        use std::io::Read;
        // Check the open descriptor, so a second spelling or hard link
        // cannot turn one definition into two independent occurrences.
        let mut file = std::fs::File::open(&path).with_context(|| format!("read {path}"))?;
        #[cfg(unix)]
        let identity = {
            use std::os::unix::fs::MetadataExt;
            let meta = file.metadata()?;
            (meta.dev(), meta.ino())
        };
        #[cfg(not(unix))]
        let identity = std::fs::canonicalize(&path)?;
        ensure!(
            identities.insert(identity),
            "repeated duplicate analysis input: {path}"
        );
        let mut text = String::new();
        file.read_to_string(&mut text)?;
        for value in [&path, &text] {
            revision.update((value.len() as u64).to_le_bytes());
            revision.update(value.as_bytes());
        }
        collect(&Tree::parse(&text)?, &path, &mut matches);
    }
    println!(
        "{}",
        serde_json::json!({"revision":format!("{:x}",revision.finalize()),"groups":matches.groups()})
    );
    Ok(0)
}
