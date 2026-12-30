//! Shared, revisioned source model for the CLI, editor and offline tools.
use super::{
    expand, identifier_key, lex, same_identifier, single_form, Form, Input, Positions, Span, Token,
    TokenKind,
};
use crate::{compiler, disk::Disk, host};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::{
    fs,
    io::{self, Read},
};

mod doc;
mod duplicates;
mod edit;
mod hints;
mod server;
mod tool;

const SOURCE_BYTES: usize = 4 << 20;

#[derive(Clone, Serialize)]
struct Diagnostic {
    code: String,
    message: String,
    span: Span,
    file: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    related: Option<(String, Span)>,
}

#[derive(Clone, Serialize)]
struct Field {
    id: String,
    #[serde(skip)]
    parameter: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    file: Option<String>,
    kind: &'static str,
    value: String,
    span: Span,
    ty: String,
}

#[derive(Clone, Serialize)]
struct Symbol {
    name: String,
    #[serde(skip)]
    named: bool,
    #[serde(skip)]
    index: Option<usize>,
    exports: Vec<String>,
    span: Span,
    params: Vec<(String, String)>,
    results: Vec<String>,
    fields: Vec<Field>,
}

impl Symbol {
    fn matches(&self, name: &str) -> bool {
        self.name == name
            || name.strip_prefix('$') == Some(self.name.as_str())
            || self.exports.iter().any(|e| e == name)
    }
    fn field(
        &mut self,
        kind: &'static str,
        key: &str,
        text: &str,
        span: Span,
        ty: &str,
    ) -> &mut Field {
        let index = self.fields.len();
        self.fields.push(Field {
            file: None,
            id: format!("{}/{kind}/{key}", self.name),
            parameter: None,
            kind,
            value: text.into(),
            span,
            ty: ty.into(),
        });
        &mut self.fields[index]
    }
}

#[derive(Clone, Serialize)]
struct Snapshot {
    revision: String,
    file: String,
    module: String,
    symbols: Vec<Symbol>,
    diagnostics: Vec<Diagnostic>,
    tasks: Vec<(String, String, Span, String)>,
}

struct Tree<'a> {
    text: &'a str,
    tokens: Vec<Token>,
    root: Form<'a>,
    positions: Positions<'a>,
    scalar_names: OnceCell<BTreeSet<Cow<'a, str>>>,
}

// WAT references may use either a numeric slot or a decoded identifier.
// Keep the namespaces separate even for a quoted name such as $"0".
#[derive(Eq, Ord, PartialEq, PartialOrd)]
enum Binding<'a> {
    Slot(usize),
    Name(Cow<'a, str>),
    Incomplete(&'a str),
}

impl<'a> Binding<'a> {
    fn parse(token: &'a str) -> Option<Self> {
        match token {
            "" => None,
            // A draft may contain just a dollar sign. As in same_identifier,
            // keep matching identical unquoted spellings until it is complete.
            name if name.starts_with('$') => identifier_key(name)
                .map(Self::Name)
                .or_else(|| (!name.starts_with("$\"")).then_some(Self::Incomplete(name))),
            number => super::index(number).map(Self::Slot),
        }
    }
}

// Decode each separate export and type declaration once. Scanning every
// declaration for every function repeatedly parsed the same WAT indices.
#[derive(Default)]
struct ModuleIndex<'a> {
    exports: BTreeMap<Binding<'a>, Vec<&'a Form<'a>>>,
    types: BTreeMap<Binding<'a>, &'a Form<'a>>,
}

impl<'a> ModuleIndex<'a> {
    fn new(root: &'a Form<'a>) -> Self {
        let mut index = Self::default();
        let mut slot = 0;
        for field in &root.children {
            let declarations = match (field.head(), field.children.as_slice()) {
                ("export", [_, name, target]) if target.head() == "func" => {
                    if let Some(key) = target
                        .children
                        .get(1)
                        .and_then(|id| Binding::parse(id.text))
                    {
                        index.exports.entry(key).or_default().push(name);
                    }
                    continue;
                }
                ("type", _) => std::slice::from_ref(field),
                ("import-source", [_, _, _, ty, ..]) => std::slice::from_ref(ty),
                // Each direct member has a type index. The group has none.
                ("rec", [_, members @ ..]) => members,
                _ => continue,
            };
            for ty in declarations {
                if ty.head() != "type" {
                    continue;
                }
                index.types.insert(Binding::Slot(slot), ty);
                slot += 1;
                if let Some(name) = Binding::parse(ty.identifier()) {
                    // A draft with duplicate names still describes the first declaration.
                    index.types.entry(name).or_insert(ty);
                }
            }
        }
        index
    }

    fn append_exports(
        &self,
        func: &Form<'_>,
        slot: usize,
        exports: &mut Vec<String>,
    ) -> Result<()> {
        if self.exports.is_empty() {
            return Ok(());
        }
        let numbered = self.exports.get(&Binding::Slot(slot));
        let named = Binding::parse(func.identifier()).and_then(|id| self.exports.get(&id));
        // Inline exports come first. Interleave both kinds of separate
        // exports by source offset, including on ambiguous drafts.
        let mut aliases: Vec<_> = numbered.into_iter().chain(named).flatten().collect();
        aliases.sort_unstable_by_key(|name| name.start);
        for name in aliases {
            exports.push(name.string()?);
        }
        Ok(())
    }
}

impl<'a> Tree<'a> {
    fn parse_parts<const FULL: bool>(text: &'a str) -> Result<(Vec<Token>, Form<'a>)> {
        ensure!(text.len() <= SOURCE_BYTES, "source exceeds 4 MiB");
        let tokens = lex(text)?;
        let root = if super::spec::is_suite_tokens(text, &tokens) {
            // Even raw output checks the interface and the suite's target.
            let [interface, _] = super::spec::parse_declarations(text, &tokens)?;
            interface
        } else {
            single_form::<FULL>(text, &tokens, "module")?
        };
        Ok((tokens, root))
    }

    fn parse(text: &'a str) -> Result<Self> {
        let (tokens, root) = Self::parse_parts::<true>(text)?;
        Ok(Self {
            text,
            tokens,
            root,
            positions: Positions::new(text),
            scalar_names: OnceCell::new(),
        })
    }

    fn input(&self) -> Input<'_> {
        Input {
            text: self.text,
            // A standalone suite has an interface here, not a module.
            root: (self.root.head() == "module").then_some(&self.root),
            editor: Some((&self.tokens, &self.positions)),
        }
    }

    fn span(&self, start: usize, len: usize) -> Span {
        self.positions.span(start, len)
    }

    fn form_span(&self, form: &Form<'_>) -> Span {
        self.positions.form_span(form)
    }

    fn formatted(&self) -> String {
        Self::format_tokens(self.text, &self.tokens)
    }

    fn format_tokens(text: &str, tokens: &[Token]) -> String {
        // Only change trivia between tokens. Preserve comment bodies,
        // string escapes, flat instructions, line endings and blank lines.
        let mut out = String::new();
        let mut depth = 0usize;
        // A flat block adds indentation inside its enclosing form. Restore
        // the parent's depth even when editing a block with a missing end.
        let mut parents = Vec::new();
        let mut form_head = false;
        let mut last = None;
        let mut line = true;
        for t in tokens {
            let raw = t.src(text);
            // Unknown WAT annotations are trivia with an opaque spelling.
            if t.kind == TokenKind::Whitespace && !raw.starts_with("(@") {
                let mut bare_cr = false;
                for (index, ending) in raw.match_indices(['\r', '\n']) {
                    // Dropping all horizontal space here would turn two line
                    // endings into a single CRLF and remove a blank line.
                    if bare_cr && ending == "\n" {
                        out.push(' ');
                    }
                    out.push_str(ending);
                    bare_cr = ending == "\r" && super::newline_at(raw.as_bytes(), index);
                    line = true;
                }
                continue;
            }
            let flat = !form_head && matches!(raw, "block" | "loop" | "if" | "else" | "end");
            if t.kind == TokenKind::RParen {
                depth = parents.pop().expect("balanced source tree");
            } else if flat && matches!(raw, "else" | "end") {
                depth = depth
                    .saturating_sub(1)
                    .max(parents.last().copied().unwrap_or(0) + 1);
            }
            if line {
                // Flat sequences do not pass through the parser's nesting limit.
                out.push_str(&"  ".repeat(depth.min(256)));
            } else if t.kind == TokenKind::LineComment
                || (last != Some(TokenKind::LParen) && t.kind != TokenKind::RParen)
            {
                // Joining '(' and ';;' would start a block comment. A
                // later ';)' in the line could expose new instructions.
                out.push(' ');
            }
            out.push_str(raw);
            line = false;
            last = Some(t.kind);
            if !matches!(
                t.kind,
                TokenKind::LineComment | TokenKind::BlockComment | TokenKind::Whitespace
            ) {
                form_head = t.kind == TokenKind::LParen;
            }
            if t.kind == TokenKind::LParen {
                parents.push(depth);
                depth += 1;
            } else if flat && raw != "end" {
                depth += 1;
            }
        }
        out
    }

    // Index module types on first use. Scanning every declaration for
    // each parameter and local made even plain WAT queries quadratic.
    fn scalar_type(&self, name: &str) -> bool {
        let names = self.scalar_names.get_or_init(|| {
            self.root
                .children
                .iter()
                .filter(|f| matches!(f.head(), "alias" | "distinct"))
                .filter_map(|f| identifier_key(f.children.get(1)?.text))
                .collect()
        });
        !names.is_empty() && identifier_key(name).is_some_and(|key| names.contains(&key))
    }

    // A type can start an unnamed group, including (local $T $T)
    // inside a generic. Template parameters stay local to their declaration.
    fn named_binding(&self, form: &Form<'_>, top: &Form<'_>) -> bool {
        let name = form.identifier();
        form.children.len() == 3
            && !name.is_empty()
            && !self.scalar_type(name)
            && !(top.head() == "generic"
                && top
                    .children
                    .iter()
                    .any(|def| def.head() == "param" && same_identifier(def.identifier(), name)))
    }

    fn function_declarations(&self) -> impl Iterator<Item = (&Form<'a>, &Form<'a>)> {
        self.root
            .children
            .iter()
            .filter_map(|top| Some((top, top.declared_function()?)))
    }

    fn analyze(&self, file: &str) -> Result<Snapshot> {
        let src = self.text;
        let mut view = Snapshot {
            file: file.into(),
            module: self.root.identifier().to_owned(),
            revision: format!("{:x}", Sha256::digest(src)),
            symbols: vec![],
            diagnostics: vec![],
            tasks: vec![],
        };
        let declarations: Vec<_> = self.function_declarations().collect();
        let module = ModuleIndex::new(&self.root);
        let mut names: BTreeSet<_> = declarations
            .iter()
            .filter_map(|(_, func)| func.identifier().strip_prefix('$').map(str::to_owned))
            .collect();
        let mut specialized_functions = self.root.specialized_functions().peekable();
        let mut next_index = 0;
        for (ordinal, (top, func)) in declarations.iter().enumerate() {
            // Every function specialization reserves a source index,
            // including aliases of an already compiled body. It has no
            // independently editable function declaration in this source.
            while specialized_functions
                .next_if(|specialization| specialization.start < top.start)
                .is_some()
            {
                next_index += 1;
            }
            let index = (top.head() != "generic").then(|| {
                let i = next_index;
                next_index += 1;
                i
            });
            let mut exports = vec![];
            for alias in func.function_header().filter(|f| f.head() == "export") {
                exports.push(
                    alias
                        .children
                        .get(1)
                        .context("missing export name")?
                        .string()?,
                );
            }
            if let Some(index) = index {
                module.append_exports(func, index, &mut exports)?;
            }
            let name = if func.identifier().is_empty() {
                let index = index.unwrap_or(ordinal);
                let mut key = exports
                    .first()
                    .cloned()
                    .unwrap_or_else(|| format!("#{index}"));
                // Keep anonymous field IDs stable and distinct from named functions.
                while !names.insert(key.clone()) {
                    key.push_str(&format!("#{index}"));
                }
                key
            } else {
                func.identifier()[1..].into()
            };
            let mut symbol = Symbol {
                name,
                named: !func.identifier().is_empty(),
                index,
                exports,
                span: self.form_span(func),
                params: vec![],
                results: vec![],
                fields: vec![],
            };
            let signature = func
                .function_header()
                .find(|f| f.head() == "type")
                .and_then(|f| f.children.get(1))
                .and_then(|id| module.types.get(&Binding::parse(id.text)?))
                .and_then(|ty| ty.children.last())
                .and_then(|body| match body.head() {
                    "sub" => body.children.last(),
                    _ => Some(body),
                })
                .filter(|body| {
                    body.head() == "func"
                        && !func
                            .function_header()
                            .any(|f| matches!(f.head(), "param" | "result"))
                })
                .unwrap_or(func);
            for f in signature.function_header() {
                if f.head() == "param" {
                    let named = self.named_binding(f, top);
                    for item in &f.children[1 + usize::from(named)..] {
                        let param = if named && signature.start == func.start {
                            f.identifier()[1..].to_owned()
                        } else {
                            String::new()
                        };
                        symbol.params.push((param, item.text.into()));
                    }
                } else if f.head() == "result" {
                    symbol
                        .results
                        .extend(f.children[1..].iter().map(|n| n.text.to_owned()));
                }
            }
            doc::bind(self, top, func, &mut symbol, &mut view);
            edit::fields(self, func, &mut symbol);
            view.symbols.push(symbol);
        }
        doc::tasks(self, &mut view);
        Ok(view)
    }
}

impl Form<'_> {
    pub(super) fn identifier(&self) -> &str {
        self.children
            .get(1)
            .map(|id| id.text)
            .filter(|id| id.starts_with('$'))
            .unwrap_or("")
    }
}

impl Snapshot {
    fn warn(&mut self, code: &str, message: String, span: Span) {
        self.diagnostics.push(Diagnostic {
            code: code.into(),
            message,
            span,
            file: self.file.clone(),
            related: None,
        });
    }

    fn symbol(&self, name: &str) -> Result<&Symbol> {
        let mut matches = self.symbols.iter().filter(|s| s.matches(name));
        let one = matches.next().context("unknown symbol")?;
        ensure!(matches.next().is_none(), "ambiguous symbol");
        Ok(one)
    }

    // Opt-in text and JSON share the original byte interval.
    fn lint(&mut self, tree: &Tree<'_>) {
        for top in &tree.root.children {
            let Some(f) = top.function_body() else {
                continue;
            };
            let mut locals = f
                .function_header()
                .filter(|n| n.head() == "local")
                .peekable();
            let has_locals = locals.peek().is_some();
            let mut uses = BTreeSet::new();
            let mut blocks = vec![f];
            while let Some(block) = blocks.pop() {
                blocks.extend(block.children.iter().filter(|n| !n.children.is_empty()));
                // Flat and folded local instructions both have their index
                // in the next child. Resolve it once during the lint walk.
                if has_locals {
                    uses.extend(
                        block
                            .children
                            .windows(2)
                            .filter_map(|pair| match pair[0].text {
                                "local.get" | "local.set" | "local.tee" => {
                                    Binding::parse(pair[1].text)
                                }
                                _ => None,
                            }),
                    );
                }
                for seq in block.children.windows(3) {
                    if seq[0].text == "i32.const" && seq[1].text == "0" && seq[2].text == "i32.add"
                    {
                        let span = tree.span(
                            seq[0].start,
                            seq[2].start + seq[2].text.len() - seq[0].start,
                        );
                        self.warn(
                            "REDUNDANT_ADD_ZERO",
                            "Remove the zero and addition".into(),
                            span,
                        );
                    }
                }
            }
            if !has_locals {
                continue;
            }
            // Symbols follow declaration order, including imports and generics.
            let mut index = self
                .symbols
                .binary_search_by_key(&f.start, |s| s.span.start)
                .map_or(0, |i| self.symbols[i].params.len());
            for loc in locals {
                if !tree.named_binding(loc, top) {
                    index += loc.children.len() - 1;
                    continue;
                }
                let name = loc.identifier();
                let used = uses.contains(&Binding::Slot(index))
                    || Binding::parse(name).is_some_and(|id| uses.contains(&id));
                index += 1;
                if !used {
                    self.warn(
                        "UNUSED_LOCAL",
                        format!("Unused local {name}"),
                        tree.form_span(&loc.children[1]),
                    );
                }
            }
        }
    }
}

fn flag(args: &mut Vec<String>, name: &str) -> bool {
    if let Some(i) = args.iter().position(|a| a == name) {
        args.remove(i);
        true
    } else {
        false
    }
}
fn option(args: &mut Vec<String>, name: &str) -> Result<Option<String>> {
    let Some(i) = args.iter().position(|a| a == name) else {
        return Ok(None);
    };
    args.remove(i);
    ensure!(i < args.len(), "missing value for {name}");
    Ok(Some(args.remove(i)))
}

#[derive(Default)]
struct QueryOptions {
    root: Option<String>,
    format: Option<String>,
    symbol: Option<String>,
    select: Option<String>,
    record: Option<String>,
    stdin: bool,
    parameter_hints: bool,
}

impl QueryOptions {
    fn take(args: &mut Vec<String>) -> Result<Self> {
        let mut options = Self::default();
        let mut pending = std::mem::take(args).into_iter();
        // Consume an option and its operand together. A legal symbol such as
        // --stdin must never grant a read from the caller's input stream.
        while let Some(arg) = pending.next() {
            let slot = match arg.as_str() {
                "--root" => &mut options.root,
                "--format" => &mut options.format,
                "--symbol" => &mut options.symbol,
                "--select" => &mut options.select,
                "--type" => &mut options.record,
                "--stdin" => {
                    ensure!(!options.stdin, "repeated {arg}");
                    options.stdin = true;
                    continue;
                }
                "--parameter-hints" => {
                    ensure!(!options.parameter_hints, "repeated {arg}");
                    options.parameter_hints = true;
                    continue;
                }
                _ => {
                    args.push(arg);
                    continue;
                }
            };
            ensure!(slot.is_none(), "repeated {arg}");
            let value = pending
                .next()
                .with_context(|| format!("missing value for {arg}"))?;
            if matches!(arg.as_str(), "--root" | "--format") {
                ensure!(
                    !matches!(
                        value.as_str(),
                        "--root"
                            | "--format"
                            | "--symbol"
                            | "--select"
                            | "--type"
                            | "--stdin"
                            | "--parameter-hints"
                    ),
                    "missing value for {arg}"
                );
            }
            if arg == "--type" {
                ensure!(
                    !value.is_empty() && !value.starts_with('-'),
                    "missing value for {arg}"
                );
            }
            *slot = Some(value);
        }
        if let Some(name) = options.record.as_deref() {
            for (arg, value) in [("--format", &options.format), ("--root", &options.root)] {
                ensure!(
                    value
                        .as_ref()
                        .is_none_or(|value| !value.is_empty() && !value.starts_with('-')),
                    "missing value for {arg}"
                );
            }
            host::type_query::validate_name(name)?;
        }
        ensure!(
            options
                .format
                .as_deref()
                .is_none_or(|value| matches!(value, "json" | "source")),
            "unknown query format"
        );
        Ok(options)
    }
}

fn check_source(path: &Path, file: &str, root: &Path, input: Input<'_>, stdin: bool) -> Result<()> {
    if super::spec::check_if_suite(input, file)? {
        return Ok(());
    }
    if stdin && !path.is_file() {
        compiler::isolated(input)?;
    } else {
        compiler::editor_snapshot(path, root, Some(input), None)?;
    }
    Ok(())
}

// A checked source command must authorize the entry before reading a saved file or
// accepting an editor buffer. Resolve aliases and the parent of a new draft.
fn scoped_source_path(path: &Path, root: &Path, stdin: bool) -> Result<std::path::PathBuf> {
    let root = root
        .canonicalize()
        .with_context(|| format!("source directory not found: {}", root.display()))?;
    ensure!(root.is_dir(), "source directory not found");
    let source = if stdin {
        let draft = crate::destination(path)
            .with_context(|| format!("source directory not found for {}", path.display()))?;
        ensure!(
            draft.parent().is_some_and(Path::is_dir),
            "source directory not found"
        );
        draft
    } else {
        path.canonicalize()
            .with_context(|| format!("resolve {}", path.display()))?
    };
    ensure!(source.starts_with(root), "source outside requested root");
    Ok(source)
}

// A suggestion is independent of the warning budget and strict verdict.
// Do not expose the private snapshot path in a diagnostic.
#[derive(Deserialize, Serialize)]
struct SimdHint {
    code: String,
    op: String,
    lanes: usize,
    message: String,
    span: Span,
    #[serde(skip_deserializing)]
    file: String,
}

#[derive(Deserialize, Serialize)]
struct LintIgnore {
    code: String,
    reason: String,
    status: String,
    span: Span,
    #[serde(skip_serializing_if = "Option::is_none")]
    target: Option<Span>,
    #[serde(skip_deserializing)]
    file: String,
}

#[derive(Default, Deserialize)]
struct SimdReview {
    hints: Vec<SimdHint>,
    lint_ignores: Vec<LintIgnore>,
}

struct ReportOptions {
    root: Option<String>,
    format: String,
    external: Option<String>,
    lint: bool,
    strict: bool,
    style: bool,
    simd_hints: bool,
    source_only: bool,
}

fn read_saved_source(path: &Path) -> Result<String> {
    let read = || format!("read {}", path.display());
    let file = fs::File::open(path).with_context(read)?;
    read_source(file, read)
}

fn read_source(source: impl Read, read: impl Fn() -> String) -> Result<String> {
    let mut bytes = Vec::new();
    source
        .take(SOURCE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .with_context(&read)?;
    ensure!(bytes.len() <= SOURCE_BYTES, "source exceeds 4 MiB");
    String::from_utf8(bytes)
        .map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "stream did not contain valid UTF-8",
            )
        })
        .with_context(read)
}

impl ReportOptions {
    fn run(&self, file: &str) -> Result<u8> {
        let path = Path::new(file);
        let root = Path::new(self.root.as_deref().unwrap_or("."));
        let scoped = self
            .root
            .as_ref()
            .map(|_| scoped_source_path(path, root, false))
            .transpose()?;
        let path = scoped.as_deref().unwrap_or(path);
        let text = read_saved_source(path)?;
        let json = self.format == "json";
        if self.source_only {
            return host::inspect_source(file, &text, self.strict, self.style, json);
        }

        let tree = Tree::parse(&text)?;
        if self.style {
            check_source(path, file, root, tree.input(), false)?;
            return host::inspect_source(file, &text, self.strict, true, json);
        }

        let mut view = tree.analyze(file)?;
        if let Some(external) = &self.external {
            doc::merge(&mut view, external)?;
        }
        // JSON snapshots retain parsed warnings across compiler errors,
        // as in WATTLE. Text suggestions assume a valid operand stack.
        let checked = check_source(path, file, root, tree.input(), false);
        if self.lint && (checked.is_ok() || json) {
            view.lint(&tree);
        }
        let mut review = SimdReview::default();
        if let Err(error) = checked {
            view.compile_error(tree.input(), &error);
        } else if self.lint && self.external.is_none() && self.format != "tasks" {
            review = hints::review(&tree, file, self.simd_hints)?;
        }
        let show = self.simd_hints || !review.hints.is_empty() || !review.lint_ignores.is_empty();
        doc::render(&view, &self.format, self.lint, show.then_some(&review))?;
        Ok(u8::from(
            view.diagnostics
                .iter()
                .any(|d| self.strict || d.code == "INVALID_SOURCE"),
        ))
    }
}

fn doc_format(args: &mut Vec<String>) -> Result<String> {
    let mut format = None;
    let mut index = 0;
    // Validate the value next to each selector before other options can
    // remove it or cause a following argument to shift into its place.
    while let Some(arg) = args.get(index) {
        let next = match arg.as_str() {
            "--json" => {
                args.remove(index);
                "json".into()
            }
            "--format" => {
                args.remove(index);
                ensure!(index < args.len(), "missing value for --format");
                args.remove(index)
            }
            "--root" | "--external" => {
                index += 2;
                continue;
            }
            _ => {
                index += 1;
                continue;
            }
        };
        ensure!(
            matches!(next.as_str(), "markdown" | "json" | "tasks"),
            "unknown documentation format"
        );
        ensure!(
            format.as_ref().is_none_or(|selected| selected == &next),
            "conflicting documentation formats"
        );
        format = Some(next);
    }
    Ok(format.unwrap_or_else(|| "markdown".into()))
}

fn reports(command: &str, mut args: Vec<String>, batch: Option<&[String]>) -> Result<u8> {
    let lint = command == "lint";
    let requested_doc_format = (!lint).then(|| doc_format(&mut args)).transpose()?;
    let source_only = flag(&mut args, "--source-only");
    ensure!(
        !source_only || !args.iter().any(|arg| arg == "--root"),
        "source-only checks do not resolve imports"
    );
    let root = option(&mut args, "--root")?;
    let style = lint && flag(&mut args, "--style");
    let simd_hints = lint && flag(&mut args, "--simd-hints");
    let strict = flag(&mut args, "--strict");
    let external = option(&mut args, "--external")?;
    let format = if let Some(format) = requested_doc_format {
        format
    } else {
        let format = option(&mut args, "--format")?;
        ensure!(
            !simd_hints
                || (!style
                    && !source_only
                    && external.is_none()
                    && format.as_deref().is_none_or(|value| value == "json")),
            "SIMD hints require checked local lint in text or JSON format"
        );
        if flag(&mut args, "--json") {
            "json".into()
        } else {
            format.unwrap_or_else(|| "markdown".into())
        }
    };
    let files = if let Some(files) = batch {
        ensure!(args.is_empty(), "invalid watt lint batch options");
        files
    } else {
        ensure!(args.len() == 1, "invalid watt {command} arguments");
        &args
    };
    ensure!(
        !files.is_empty() && files.iter().all(|file| !file.starts_with('-')),
        "invalid watt {command} arguments"
    );
    ensure!(
        !source_only
            || (external.is_none()
                && ((style && matches!(format.as_str(), "markdown" | "json"))
                    || (!lint && format == "tasks"))),
        "use --source-only with lint --style or doc --format tasks"
    );
    ensure!(
        !style || (matches!(format.as_str(), "markdown" | "json") && external.is_none()),
        "style checks use local text or JSON diagnostics"
    );
    ensure!(
        matches!(format.as_str(), "markdown" | "json" | "tasks"),
        "unknown documentation format"
    );
    let options = ReportOptions {
        root,
        format,
        external,
        lint,
        strict,
        style,
        simd_hints,
        source_only,
    };
    if batch.is_none() {
        return options.run(&files[0]);
    }

    // Every file uses a fresh report and guest instance. The host can reuse
    // validated Wasm code across files without carrying mutable guest state.
    let mut status = 0;
    for file in files {
        let result = options
            .run(file)
            .unwrap_or_else(|error| crate::output::command_error(&error, Some("lint")));
        status = status.max(result);
    }
    Ok(status)
}

// Linked error and parameter hint parity remain incomplete. See BACKLOG.md WATT-011 and WATT-023.
pub fn cli(command: &str, mut args: Vec<String>) -> Result<u8> {
    if command == "lint" && args.first().is_some_and(|arg| arg == "--batch") {
        let separator = args
            .iter()
            .position(|arg| arg == "--")
            .context("use -- before the lint batch paths")?;
        let files = args.split_off(separator + 1);
        args.pop();
        args.remove(0);
        return reports(command, args, Some(&files));
    }
    if command == "lint" && flag(&mut args, "--duplicates") {
        return duplicates::run(args);
    }
    if matches!(command, "lsp" | "repl") {
        ensure!(args.is_empty(), "unexpected session arguments");
        return server::session(command);
    }
    if matches!(command, "doc" | "lint") {
        return reports(command, args, None);
    }
    let query = if command == "query" {
        QueryOptions::take(&mut args)?
    } else {
        QueryOptions::default()
    };
    let root_option = if command == "query" {
        query.root
    } else {
        option(&mut args, "--root")?
    };
    let root = Path::new(root_option.as_deref().unwrap_or("."));
    let mut format = if command == "query" {
        query.format.unwrap_or_else(|| "json".into())
    } else {
        String::new()
    };
    let record = query.record;
    let symbol = query.symbol;
    let select = query.select;
    let mut write = false;
    let mut strict = false;
    let mut disk = None;
    let mut fuse = true;
    let stdin = query.stdin;
    let parameter_hints =
        query.parameter_hints || (command == "fmt" && flag(&mut args, "--parameter-hints"));
    match command {
        "query" => {}
        "fmt" | "patch" | "tool" => {
            write = flag(&mut args, "--write");
            if command == "fmt" {
                strict = flag(&mut args, "--check");
            }
            if command == "tool" {
                disk = option(&mut args, "--disk")?;
            }
        }
        _ => fuse = !flag(&mut args, "--unfused"),
    }
    if matches!(command, "expand" | "patch" | "tool") && flag(&mut args, "--json") {
        format = "json".into();
    }
    let expected = if matches!(command, "patch" | "tool") {
        2
    } else {
        1
    };
    ensure!(
        args.len() == expected && args.iter().all(|s| !s.starts_with('-')) && !(strict && write),
        "invalid watt {command} arguments"
    );
    ensure!(
        !parameter_hints || (!write && !strict && select.is_none() && format != "source"),
        "--parameter-hints requires a formatting preview or a JSON query without --select"
    );
    ensure!(
        record.is_none()
            || (format == "json" && symbol.is_none() && select.is_none() && !parameter_hints),
        "--type requires a JSON query without other selectors"
    );
    let file = &args[usize::from(command == "tool")];
    let requested_path = Path::new(file);
    let scope = root_option.is_some() && disk.is_none() && (command != "query" || format == "json");
    let scoped_path = scope
        .then(|| scoped_source_path(requested_path, root, stdin))
        .transpose()?;
    let path = scoped_path.as_deref().unwrap_or(requested_path);
    let disk = disk.map(|p| Disk::open(Path::new(&p))).transpose()?;
    let text = if stdin {
        // Match the source guest's inclusive 4 MiB limit without reading
        // an unbounded editor stream or falling back to an older disk copy.
        let mut bytes = Vec::new();
        io::stdin()
            .take(SOURCE_BYTES as u64 + 1)
            .read_to_end(&mut bytes)?;
        ensure!(bytes.len() <= SOURCE_BYTES, "query input exceeds 4 MiB");
        String::from_utf8(bytes)?
    } else {
        match &disk {
            Some(d) => std::str::from_utf8(d.get(file)?)?.to_owned(),
            None => read_saved_source(path)?,
        }
    };
    let check = |input: Input<'_>| check_source(path, file, root, input, stdin);
    match command {
        "fmt" => {
            let next = if parameter_hints {
                let tree = Tree::parse(&text)?;
                check(tree.input())?;
                let view = tree.analyze(file)?;
                tree.annotated_format(&tree.parameter_hints(&view))?
            } else {
                let (tokens, _) = Tree::parse_parts::<false>(&text)?;
                Tree::format_tokens(&text, &tokens)
            };
            if strict {
                if next != text {
                    eprintln!("Formatting would change {file}. Preview with 'watt fmt {file}' or save with --write.");
                }
                return Ok(u8::from(next != text));
            }
            if write {
                // Indentation can grow a valid input beyond the reader's limit.
                ensure!(next.len() <= SOURCE_BYTES, "formatted source exceeds 4 MiB");
                check(next.as_str().into())?;
                edit::save(requested_path, &text, &next)?;
            } else {
                print!("{next}");
            }
        }
        "expand" => {
            let expansion = expand::lower_input(Tree::parse(&text)?.input(), fuse)?;
            check(expansion.text.as_str().into()).map_err(|e| expansion.annotate(e))?;
            if format == "json" {
                println!("{}", serde_json::to_string(&expansion)?);
            } else {
                print!("{}", expansion.text);
            }
        }
        "query" => {
            if format == "source" {
                Tree::parse_parts::<false>(&text)?;
                print!("{text}");
                return Ok(0);
            }
            let tree = Tree::parse(&text)?;
            let mut view = tree.analyze(file)?;
            let checked = check(tree.input());
            let selected = symbol
                .as_deref()
                .map(|name| view.symbol(name).cloned())
                .transpose()?;
            let hints = parameter_hints
                .then(|| {
                    if checked.is_ok() {
                        // Resolve callees using every declaration, then keep
                        // only arguments inside the requested symbol.
                        let mut hints = tree.parameter_hints(&view);
                        if let Some(symbol) = &selected {
                            hints.retain(|hint| {
                                hint.start >= symbol.span.start && hint.end <= symbol.span.end
                            });
                        }
                        serde_json::to_value(hints)
                    } else {
                        Ok(json!([]))
                    }
                })
                .transpose()?;
            if let Err(e) = checked {
                view.compile_error(tree.input(), &e);
            }
            if let Some(selected) = selected {
                view.symbols = vec![selected];
            }
            if let Some(name) = record {
                let view = serde_json::to_value(view)?;
                let layout = if host::type_query::invalid(&view) {
                    serde_json::Value::Null
                } else {
                    host::record_layout(None, text.as_bytes(), &name)?
                };
                println!("{}", host::type_query::report(view, layout, &name)?);
            } else if let Some(q) = select {
                println!("{}", edit::select(&tree, &view, &q)?);
            } else if let Some(hints) = hints {
                let mut report = serde_json::to_value(view)?;
                report["parameterHints"] = hints;
                println!("{report}");
            } else {
                println!("{}", serde_json::to_string(&view)?);
            }
        }
        _ => {
            let tree = Tree::parse(&text)?;
            let view = tree.analyze(file)?;
            let patch = if command == "tool" {
                let bytes = match &disk {
                    Some(d) => d.get(&args[0])?.to_vec(),
                    None => fs::read(&args[0])?,
                };
                tool::run(&bytes, &view, &text)?
            } else {
                serde_json::from_slice(&fs::read(&args[1])?)?
            };
            let (next, diff) = edit::apply(&text, &view, patch)?;
            if let Some(mut disk) = disk {
                disk.insert(file, next.clone().into_bytes())?;
                if !super::spec::check_if_suite(next.as_str().into(), file)? {
                    let expanded = expand::lower(&next, true)?;
                    let (_, tests) =
                        super::dependency_sites(expanded.text.as_str().into(), &next, &expanded)?;
                    let mut scratch = disk.clone();
                    scratch.insert(file, expanded.text.into_bytes())?;
                    host::typed(scratch, file, host::TypedCommand::Build { tests })?;
                }
                if write {
                    disk.publish()?;
                }
            } else {
                check(next.as_str().into())?;
                if write {
                    edit::save(requested_path, &text, &next)?;
                }
            }
            if format == "json" {
                println!("{diff}");
            } else {
                print!("{}", edit::display(&diff));
            }
        }
    }
    Ok(0)
}
