//! Offline structural comparison. Never resolve a path outside the selection.
use super::{flag, identifier_key, read_source, same_identifier, Form, Tree};
use crate::source::index;
use anyhow::{ensure, Context, Result};
use serde::{ser::SerializeStruct, Serialize, Serializer};
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

// Occurrences sort by path and source position. The wire format uses
// alphabetical keys, independent of the order used for comparison.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Location {
    path: String,
    start: usize,
    end: usize,
    start_line: usize,
    end_line: usize,
    symbol: String,
}

impl Serialize for Location {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut row = serializer.serialize_struct("Location", 6)?;
        row.serialize_field("end", &self.end)?;
        row.serialize_field("endLine", &self.end_line)?;
        row.serialize_field("path", &self.path)?;
        row.serialize_field("start", &self.start)?;
        row.serialize_field("startLine", &self.start_line)?;
        row.serialize_field("symbol", &self.symbol)?;
        row.end()
    }
}

#[derive(Serialize)]
struct Group {
    kind: &'static str,
    occurrences: Vec<Location>,
    unit: &'static str,
}

#[derive(Serialize)]
struct Report {
    groups: Vec<Group>,
    revision: String,
}

// Keep structural delimiters distinct from every possible source token.
// Bindings and constants have separate namespaces even for numeric operands.
// The selected source strings outlive grouping. Borrow their tokens so
// recording a block never has to allocate another copy of each opcode.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Atom<'a> {
    Open,
    Close,
    Token(&'a str),
    MemoryArg(&'static str, usize),
    // The preceding opcode identifies the namespace. The file ordinal
    // distinguishes separate instances even when import names match.
    Binding(usize, usize),
    Shared(usize, u32),
    Nominal(usize, usize),
    Local(usize),
    Label(usize),
    Literal(&'a str),
}

// Group first by the instruction tree, then by the ordered literal values.
// The second key distinguishes exact copies within a family of variants.
type Variants<'a> = BTreeMap<Vec<&'a str>, BTreeSet<Location>>;

#[derive(Default)]
struct Matches<'a> {
    shapes: BTreeMap<(&'static str, Vec<Atom<'a>>), Variants<'a>>,
}

impl<'a> Matches<'a> {
    fn record(&mut self, unit: &'static str, mut shape: Vec<Atom<'a>>, occurrence: Location) {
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
struct Namespace<'a> {
    count: usize,
    names: BTreeMap<Cow<'a, str>, Option<usize>>,
}

impl<'a> Namespace<'a> {
    fn add(&mut self, form: &Form<'a>) {
        if let Some(name) = form.children.get(1).and_then(|n| identifier_key(n.text)) {
            // Duplicate declarations make named references ambiguous.
            self.names
                .entry(name)
                .and_modify(|slot| *slot = None)
                .or_insert(Some(self.count));
        }
        self.count += 1;
    }

    fn resolve(&self, operand: &str) -> Option<usize> {
        if operand.starts_with('$') {
            return *self.names.get(identifier_key(operand)?.as_ref())?;
        }
        index(operand).filter(|&i| i < self.count)
    }
}

type Exports = BTreeMap<String, (wasmparser::FuncType, u32)>;

#[derive(Default)]
struct Selection<'a> {
    files: BTreeMap<PathBuf, &'a str>,
    libraries: BTreeMap<PathBuf, (usize, Exports)>,
}

impl<'a> Selection<'a> {
    // Resolve against the selected paths only. File identity is part of
    // the key because independent links can assign the same function index.
    fn binding(&mut self, parent: &Path, import: &Form<'_>) -> Option<Atom<'a>> {
        let [_, path, name, decl] = import.children.as_slice() else {
            return None;
        };
        let file = crate::compiler::snapshot_import(parent, &path.string().ok()?)?;
        let source = self.files.get_key_value(&file)?.0;
        let ordinal = self.libraries.len();
        let (owner, exports) = self.libraries.entry(source.clone()).or_insert_with(|| {
            (
                ordinal,
                crate::compiler::selected_library(source, &self.files).unwrap_or_default(),
            )
        });
        let (signature, index) = exports.get(&name.string().ok()?)?;
        // A type use depends on the caller's type table. Never guess its
        // ABI by interpreting an index as an inline declaration.
        if decl.children.iter().any(|field| field.head() == "type")
            || &decl.isolated_signature().ok()? != signature
        {
            return None;
        }
        Some(Atom::Shared(*owner, *index))
    }
}

#[derive(Default)]
struct Module<'a> {
    owner: usize,
    globals: Namespace<'a>,
    functions: Namespace<'a>,
    imported: BTreeMap<usize, Option<Atom<'a>>>,
    memories: Namespace<'a>,
    types: BTreeMap<Cow<'a, str>, Option<Atom<'a>>>,
}

impl<'a> Module<'a> {
    fn scalar(&self, name: &'a str) -> Option<Atom<'a>> {
        match name {
            "i32" | "i64" | "f32" | "f64" => Some(Atom::Token(name)),
            _ => *self.types.get(identifier_key(name)?.as_ref())?,
        }
    }

    // Imports occupy slots in the same index space as definitions. Never
    // open a dependency to infer whether separate instances share state.
    fn read(tree: &Tree<'a>, owner: usize, parent: &Path, selection: &mut Selection<'a>) -> Self {
        let mut module = Self {
            owner,
            ..Self::default()
        };
        let mut specializations = tree.root.specialized_functions().peekable();
        for top in &tree.root.children {
            let item = if matches!(top.head(), "import" | "import-source") {
                top.children.get(3).unwrap_or(top)
            } else {
                top
            };
            match item.head() {
                "alias" | "distinct" => {
                    // Resolve aliases in declaration order. Distinct identities
                    // belong to one selected file and one declaration.
                    if let [_, name, base] = item.children.as_slice() {
                        let Some(name) = identifier_key(name.text) else {
                            continue;
                        };
                        let ty = module.scalar(base.text).map(|base| {
                            if item.head() == "alias" {
                                base
                            } else {
                                Atom::Nominal(owner, item.start)
                            }
                        });
                        module
                            .types
                            .entry(name)
                            .and_modify(|slot| *slot = None)
                            .or_insert(ty);
                    }
                }
                "global" => module.globals.add(item),
                "memory" => module.memories.add(item),
                "specialize"
                    if specializations
                        .next_if(|form| form.start == item.start)
                        .is_some() =>
                {
                    // The specialization owns a callable slot, but no
                    // independent source body for duplicate analysis.
                    module.functions.add(item);
                }
                "func" => {
                    if top.head() == "import-source" {
                        module
                            .imported
                            .insert(module.functions.count, selection.binding(parent, top));
                    }
                    module.functions.add(item);
                }
                _ => {}
            }
        }
        module
    }
}

// Decode only scalar memory instructions. Preserve the access width and
// sign in the opcode, and retain alignment and offset as immediates.
fn access(op: &str) -> bool {
    matches!(
        op,
        "i32.load"
            | "i64.load"
            | "f32.load"
            | "f64.load"
            | "i32.store"
            | "i64.store"
            | "f32.store"
            | "f64.store"
            | "i32.load8_s"
            | "i32.load8_u"
            | "i32.load16_s"
            | "i32.load16_u"
            | "i64.load8_s"
            | "i64.load8_u"
            | "i64.load16_s"
            | "i64.load16_u"
            | "i64.load32_s"
            | "i64.load32_u"
            | "i32.store8"
            | "i32.store16"
            | "i64.store8"
            | "i64.store16"
            | "i64.store32"
    )
}

#[derive(Clone, Copy)]
enum Sequence {
    Function,
    Folded,
    Condition,
}

#[derive(Default)]
struct Function<'a> {
    locals: BTreeMap<Cow<'a, str>, usize>,
    count: usize,
    signature: Vec<Atom<'a>>,
    labels: Vec<Option<&'a str>>,
    blocks: Vec<(usize, usize, Vec<Atom<'a>>)>,
}

impl<'a> Function<'a> {
    // Keep declaration order for both named and grouped index slots.
    fn declare(&mut self, module: &Module<'a>, form: &Form<'a>, named: bool) -> Option<()> {
        let mut types = &form.children[1..];
        if named {
            let name = identifier_key(types[0].text)?;
            if self.locals.insert(name, self.count).is_some() {
                return None;
            }
            types = &types[1..];
        }
        for ty in types {
            self.signature.push(Atom::Token(form.head()));
            self.signature.push(module.scalar(ty.text)?);
            self.count += usize::from(form.head() != "result");
        }
        Some(())
    }

    fn sequence(
        &mut self,
        module: &Module<'a>,
        nodes: &[Form<'a>],
        out: &mut Vec<Atom<'a>>,
        context: Sequence,
    ) -> Option<()> {
        // Walk the original slice even on incomplete drafts with intervening
        // headers. A folded result group belongs to the instruction itself.
        let mut iter = nodes
            .iter()
            .filter(|node| {
                !matches!(context, Sequence::Function)
                    || !matches!(
                        node.head(),
                        "param" | "local" | "result" | "test" | "benchmark" | "export"
                    )
            })
            .peekable();
        let nested = match context {
            Sequence::Condition => Sequence::Condition,
            _ => Sequence::Folded,
        };
        while let Some(node) = iter.next() {
            if !node.children.is_empty() {
                let start = out.len();
                out.push(Atom::Open);
                let mut body = &node.children[..];
                let scoped = matches!(node.head(), "block" | "loop" | "if");
                if scoped {
                    out.push(Atom::Token(node.head()));
                    let label = body.get(1).map(|n| n.text).filter(|s| s.starts_with('$'));
                    body = &body[1 + usize::from(label.is_some())..];
                    if node.head() == "if" {
                        // Folded operands run before the if's label enters scope.
                        let arms = body.iter().position(|child| child.head() == "then")?;
                        self.sequence(module, &body[..arms], out, Sequence::Condition)?;
                        body = &body[arms..];
                    }
                    self.labels.push(label);
                }
                self.sequence(module, body, out, nested)?;
                out.push(Atom::Close);
                if scoped {
                    self.labels.pop();
                    // A nested region may branch to a different enclosing
                    // target. Only group independent outer regions.
                    if !matches!(context, Sequence::Condition) && self.labels.is_empty() {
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
            out.push(Atom::Token(op));
            match op {
                "local.get" | "local.set" | "local.tee" => {
                    let operand = iter.next()?.text;
                    let index = if operand.starts_with('$') {
                        *self.locals.get(identifier_key(operand)?.as_ref())?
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
                        self.labels.iter().rev().position(|label| {
                            label.is_some_and(|name| same_identifier(name, target))
                        })?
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
                    out.push(Atom::Literal(value));
                }
                "wrap" | "unwrap" => {
                    let ty = module.scalar(iter.next()?.text)?;
                    if !matches!(ty, Atom::Nominal(..)) {
                        return None;
                    }
                    out.push(ty);
                }
                "global.get" | "global.set" | "call" => {
                    let namespace = if op == "call" {
                        &module.functions
                    } else {
                        &module.globals
                    };
                    let slot = namespace.resolve(iter.next()?.text)?;
                    let binding = if op == "call" {
                        module
                            .imported
                            .get(&slot)
                            .copied()
                            .unwrap_or(Some(Atom::Binding(module.owner, slot)))?
                    } else {
                        Atom::Binding(module.owner, slot)
                    };
                    out.push(binding);
                }
                _ if access(op) => {
                    let memory = iter
                        .next_if(|n| {
                            n.text.starts_with('$')
                                || n.text.as_bytes().first().is_some_and(u8::is_ascii_digit)
                        })
                        .map_or("0", |n| n.text);
                    out.push(Atom::Binding(
                        module.owner,
                        module.memories.resolve(memory)?,
                    ));
                    for prefix in ["offset=", "align="] {
                        if let Some(arg) = iter.next_if(|n| n.text.starts_with(prefix)) {
                            let value = index(&arg.text[prefix.len()..])?;
                            out.push(Atom::MemoryArg(prefix, value));
                        }
                    }
                }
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

fn collect<'a>(tree: &Tree<'a>, path: &str, module: &Module<'a>, matches: &mut Matches<'a>) {
    let lines: Vec<_> = tree
        .text
        .match_indices(['\r', '\n'])
        .filter(|&(i, _)| crate::source::newline_at(tree.text.as_bytes(), i))
        .map(|(i, _)| i)
        .collect();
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
        let body = &f.children[1 + usize::from(name.is_some())..];
        let valid = body.iter().all(|node| {
            !matches!(node.head(), "param" | "local" | "result")
                || function
                    .declare(module, node, tree.named_binding(node, f))
                    .is_some()
        });
        let mut shape = function.signature.clone();
        if !valid
            || function
                .sequence(module, body, &mut shape, Sequence::Function)
                .is_none()
            || shape.len() == function.signature.len()
        {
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
    let mut inputs = Vec::new();
    for path in args {
        // Check the open descriptor, so a second spelling or hard link
        // cannot turn one definition into two independent occurrences.
        let file = std::fs::File::open(&path).with_context(|| format!("read {path}"))?;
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
        let text = read_source(file, || format!("read {path}"))?;
        for value in [&path, &text] {
            revision.update((value.len() as u64).to_le_bytes());
            revision.update(value.as_bytes());
        }
        inputs.push((std::fs::canonicalize(&path)?, path, text));
    }
    let mut selection = Selection {
        files: inputs
            .iter()
            .map(|(key, _, text)| (key.clone(), text.as_str()))
            .collect(),
        ..Default::default()
    };
    for (owner, (key, path, text)) in inputs.iter().enumerate() {
        let tree = Tree::parse(text)?;
        let module = Module::read(
            &tree,
            owner,
            key.parent().context("missing source directory")?,
            &mut selection,
        );
        collect(&tree, path, &module, &mut matches);
    }
    // Serialize once. Building a JSON value first would copy every path
    // and symbol and allocate a sorted map for each occurrence.
    let report = Report {
        groups: matches.groups(),
        revision: format!("{:x}", revision.finalize()),
    };
    println!("{}", serde_json::to_string(&report)?);
    Ok(0)
}
