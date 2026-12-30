//! Recognize WATT forms, leaving WAT grammar and name resolution to wat.
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use wast::lexer::{Lexer, Token, TokenKind};

pub mod contract;
pub mod coverage;
pub(crate) mod custom;
pub mod effects;
pub mod expand;
mod hints;
mod positions;
pub(crate) use positions::Positions;
pub mod spec;
pub mod tools;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Span {
    pub line: usize,
    pub column: usize,
    pub start: usize,
    pub end: usize,
}

impl fmt::Display for Span {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{}:{}", self.line, self.column)
    }
}

pub struct Inline {
    pub label: Option<String>,
    pub trap: Option<String>,
    pub function: u32,
    pub span: Span,
    pub args: Vec<String>,
    pub expect: String,
}

pub struct TypeImport {
    pub module: String,
    pub name: String,
    pub type_index: u32,
    pub span: Span,
}

pub struct Source {
    pub(crate) customs: Vec<custom::Declaration>,
    pub hint_site: Option<usize>,
    pub benchmarks: Vec<(u32, Span, crate::measure::Declaration)>,
    pub rules: BTreeMap<u32, contract::Rule>,
    pub type_imports: Vec<TypeImport>,
    pub wasm: Vec<u8>,
    pub wat: String,
    pub imports: BTreeMap<u32, Span>,
    pub tests: Vec<Inline>,
}

struct Form<'a> {
    text: &'a str,
    start: usize,
    children: Vec<Form<'a>>,
}

impl<'a> Form<'a> {
    fn head(&self) -> &'a str {
        self.children.first().map_or("", |n| n.text)
    }

    // The WAT encoder expands inline declarations in module field order.
    // Only descend into their actual owners. An annotation may contain
    // similar-looking lists that never receive a binary index.
    fn declaration(&self, name: &str, owners: &[&str], ordinal: usize) -> Option<&Self> {
        self.children
            .iter()
            .filter(|field| field.head() == name || owners.contains(&field.head()))
            .flat_map(|field| std::iter::once(field).chain(&field.children))
            .filter(|form| form.head() == name)
            .nth(ordinal)
    }

    // Both forms own a body in the source. Only an ordinary function takes
    // a function index here. Templates are instantiated by the typed compiler.
    fn function_body(&self) -> Option<&Self> {
        match self.head() {
            "func" => Some(self),
            "generic" => self.children.iter().find(|f| f.head() == "func"),
            _ => None,
        }
    }

    fn declared_function(&self) -> Option<&Self> {
        self.function_body().or_else(|| {
            self.children.get(3).filter(|child| {
                child.head() == "func" && matches!(self.head(), "import" | "import-source")
            })
        })
    }

    // Flat instructions can have a type use and parameter or result groups
    // of their own. Function declarations end before the first instruction.
    fn function_header(&self) -> impl Iterator<Item = &Self> {
        self.children
            .iter()
            .skip(1 + usize::from(!self.identifier().is_empty()))
            .take_while(|form| {
                matches!(
                    form.head(),
                    "export"
                        | "import"
                        | "type"
                        | "param"
                        | "result"
                        | "local"
                        | "test"
                        | "benchmark"
                ) || contract::annotation(form.head())
            })
    }

    // Explicit function specializations each reserve a source index,
    // even when the compiler reuses the body for equivalent type arguments.
    fn specialized_functions(&self) -> impl Iterator<Item = &Self> {
        let templates: std::collections::BTreeSet<_> = self
            .children
            .iter()
            .filter(|form| form.head() == "generic" && form.function_body().is_some())
            .filter_map(|form| identifier_key(form.identifier()))
            .collect();
        self.children.iter().filter(move |form| {
            form.head() == "specialize"
                && form
                    .children
                    .get(2)
                    .and_then(|template| identifier_key(template.text))
                    .is_some_and(|template| templates.contains(&template))
        })
    }

    // Keep this set in sync with $semantics in the guest compiler. Every
    // registered name affects how the first item of a local group is read.
    fn semantic_declaration(&self) -> bool {
        matches!(
            self.head(),
            "alias" | "distinct" | "interface" | "record" | "generic" | "specialize"
        )
    }

    fn span(&self, source: &str) -> Span {
        Span::at(source, self.start, self.text.len())
    }
}

// CRLF contributes one line break, at LF, including across saved checkpoints.
pub(crate) fn newline_at(bytes: &[u8], index: usize) -> bool {
    bytes[index] == b'\n' || (bytes[index] == b'\r' && bytes.get(index + 1) != Some(&b'\n'))
}

pub(crate) fn line_starts(text: &str) -> Vec<usize> {
    std::iter::once(0)
        .chain(
            text.match_indices(['\r', '\n'])
                .filter(|&(at, _)| newline_at(text.as_bytes(), at))
                .map(|(at, _)| at + 1),
        )
        .collect()
}

pub(crate) fn line_prefix(text: &str, at: usize) -> (usize, &str) {
    let mut line = 0;
    let mut start = 0;
    for (index, _) in text[..at].match_indices(['\r', '\n']) {
        if newline_at(text.as_bytes(), index) {
            line += 1;
            start = index + 1;
        }
    }
    (line, &text[start..at])
}

impl Span {
    pub(crate) fn at(source: &str, start: usize, len: usize) -> Self {
        let (line, prefix) = line_prefix(source, start);
        Span {
            line: line + 1,
            column: prefix.chars().count() + 1,
            start,
            end: start + len,
        }
    }
}

// Keep the opening span available to editors without having to parse
// the line, column and byte range displayed by the command line.
#[derive(Debug)]
struct Unclosed(Span);

impl fmt::Display for Unclosed {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self(span) = self;
        write!(
            out,
            "{span}: unclosed parenthesis (bytes [{},{}))",
            span.start, span.end
        )
    }
}

impl<'a> Form<'a> {
    fn parse<const FULL: bool>(
        source: &'a str,
        tokens: &mut impl Iterator<Item = Token>,
        first: Token,
        depth: usize,
    ) -> Result<Self> {
        ensure!(depth <= 256, "source nesting exceeds 256 levels");
        let start = first.offset;
        let mut children = Vec::new();
        let text = match first.kind {
            TokenKind::LParen => loop {
                let t = tokens
                    .next()
                    .with_context(|| Unclosed(Span::at(source, start, 1)))?;
                if t.kind == TokenKind::RParen {
                    break &source[start..=t.offset];
                }
                let child = Self::parse::<FULL>(source, tokens, t, depth + 1)?;
                // Text-only commands need the top-level head and the same
                // syntax checks, but no allocations for nested child lists.
                if FULL || (depth == 0 && children.is_empty()) {
                    children.push(child);
                }
            },
            TokenKind::RParen => bail!("unexpected closing parenthesis at byte {start}"),
            TokenKind::Annotation => hints::annotation(first, source, depth)?,
            _ => first.src(source),
        };
        Ok(Self {
            text,
            start,
            children,
        })
    }

    fn string(&self) -> std::result::Result<String, wast::Error> {
        let buffer = wast::parser::ParseBuffer::new(self.text)?;
        Ok(wast::parser::parse::<&str>(&buffer)?.to_owned())
    }

    fn import_path(&self, display: impl Fn(usize) -> Span) -> Result<String> {
        self.import_component(1, "path", display)
    }

    fn import_component(
        &self,
        index: usize,
        part: &str,
        display: impl Fn(usize) -> Span,
    ) -> Result<String> {
        // The string parser sees just one token. Its offsets must not
        // be interpreted as positions in the containing document.
        let invalid = |reason: &str| {
            expand::Located(self.start, format!("{}: {reason}", display(self.start)))
        };
        let token = self
            .children
            .get(index)
            .ok_or_else(|| invalid(&format!("missing import {part}")))?;
        Ok(token.string().map_err(|error| {
            invalid(&format!(
                "invalid import-source {part}: {}",
                error.message()
            ))
        })?)
    }

    fn type_import(&self, span: Span, type_index: u32) -> Result<TypeImport> {
        let [_, module, name, decl] = self.children.as_slice() else {
            bail!("malformed type import");
        };
        ensure!(
            matches!(decl.children.as_slice(), [_, id, func] if id.text.starts_with('$') && func.head() == "func"),
            "import-source supports only functions or explicit function types"
        );
        // Keep syntax errors at the import. Resolving names here would
        // discard the module's type namespace, including earlier imports.
        let text = format!("(module {})", decl.text);
        let buffer = wast::parser::ParseBuffer::new(&text)?;
        wast::parser::parse::<wast::Wat>(&buffer)?;
        Ok(TypeImport {
            span,
            module: module.string()?,
            name: name.string()?,
            type_index,
        })
    }

    fn isolated_signature(&self) -> Result<wasmparser::FuncType> {
        // Parse the declaration in isolation so implicit WAT type indices and
        // earlier declarations cannot change the signature being checked.
        let bytes = wat::parse_str(format!("(module {})", self.text))?;
        let mut signature = None;
        for payload in wasmparser::Parser::new(0).parse_all(&bytes) {
            if let wasmparser::Payload::TypeSection(types) = payload? {
                signature = types.into_iter_err_on_gc_types().next().transpose()?;
            }
        }
        signature.context("missing function type")
    }

    fn inline_from(
        &self,
        function: u32,
        span: Span,
        first: usize,
        display: impl Fn(&Span) -> Span,
    ) -> Result<Inline> {
        let location = || display(&span);
        let mut items = &self.children[first..];
        let label = if items.first().is_some_and(|t| t.text.starts_with('$')) {
            let token = &items[0];
            let name = identifier_key(token.text)
                .with_context(|| {
                    let name = display(&Span {
                        start: token.start,
                        ..span.clone()
                    });
                    format!("{}: invalid test name near byte {}", location(), name.start)
                })?
                .into_owned();
            items = &items[1..];
            Some(name)
        } else {
            None
        };
        let [args, expect] = items else {
            bail!(
                "{}: expected (test (args ...) (expect number)) or (expect (trap kind))",
                location()
            );
        };
        ensure!(
            args.head() == "args" && expect.head() == "expect" && expect.children.len() == 2,
            "{}: expected (test (args ...) (expect number)) or (expect (trap kind))",
            location()
        );
        let value = &expect.children[1];
        let trap = if value.head() == "trap" {
            ensure!(
                value.children.len() == 2,
                "{}: expected a trap kind",
                location()
            );
            Some(value.children[1].text.to_owned())
        } else {
            None
        };
        Ok(Inline {
            label,
            trap,
            function,
            span,
            args: args.children[1..]
                .iter()
                .map(|n| n.text.to_owned())
                .collect(),
            expect: expect.children[1].text.to_owned(),
        })
    }
}

fn blank(bytes: &mut [u8]) {
    for b in bytes {
        if !matches!(*b, b'\r' | b'\n') {
            *b = b' ';
        }
    }
}

// wast counts LF when displaying an error. For display only, replace
// each bare CR with one LF so the original byte span still applies.
fn render_wast_error(error: wast::Error, source: &str, restore_text: bool) -> wast::Error {
    // Resolution errors interpolate decoded WAT names. Keep the error's
    // span and escape only the message, before wast adds its own lines.
    let message = error.message();
    let rendered = crate::output::single_line(&message);
    let error = match rendered {
        std::borrow::Cow::Borrowed(_) => error,
        std::borrow::Cow::Owned(text) => wast::Error::new(error.span(), text),
    };
    let mut breaks = source
        .match_indices('\r')
        .filter(|&(offset, _)| newline_at(source.as_bytes(), offset))
        .peekable();
    let mut display;
    let text = if breaks.peek().is_some() {
        display = String::with_capacity(source.len());
        let mut start = 0;
        for (offset, _) in breaks {
            display.push_str(&source[start..offset]);
            display.push('\n');
            start = offset + 1;
        }
        display.push_str(&source[start..]);
        &display
    } else if restore_text {
        source
    } else {
        return error;
    };
    let mut original = wast::Error::new(error.span(), error.message());
    original.set_text(text);
    original
}

// Keep every token in source order. The compiler and source tools share
// the same form parser. Tools can also inspect the gaps between forms.
fn lex(source: &str) -> Result<Vec<Token>> {
    let mut tokens = Lexer::new(source)
        .iter(0)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| render_wast_error(error, source, false))?;
    if source.contains("(@") {
        hints::trivia(source, &mut tokens)?;
    }
    Ok(tokens)
}

// Compare the binding without losing the source spelling used for field IDs
// and edits. The WAT lexer defines which escapes form an identifier.
fn same_identifier(a: &str, b: &str) -> bool {
    if !a.starts_with("$\"") && !b.starts_with("$\"") {
        return a == b;
    }
    identifier_key(a)
        .zip(identifier_key(b))
        .is_some_and(|(a, b)| a == b)
}

fn identifier_key(text: &str) -> Option<std::borrow::Cow<'_, str>> {
    let mut end = 0;
    let token = Lexer::new(text).parse(&mut end).ok()??;
    if token.kind != TokenKind::Id || end != text.len() {
        return None;
    }
    token.id(text).ok()
}

// Match WAT unsigned indices, including hex and digit separators.
fn index(text: &str) -> Option<usize> {
    let buf = wast::parser::ParseBuffer::new(text).ok()?;
    wast::parser::parse::<u32>(&buf).ok().map(|n| n as usize)
}

fn module(source: &str) -> Result<Form<'_>> {
    tree(source, &lex(source)?, "module")
}

// An editor already has a full syntax tree. Borrow it only for this check
// and only while every byte, including leading trivia, is unchanged. The
// standalone suite parser and syntax-only requests do not supply a module.
#[derive(Clone, Copy)]
pub(crate) struct Input<'a> {
    text: &'a str,
    root: Option<&'a Form<'a>>,
    // Only the editor keeps the lexer output and position index alive.
    // A compiler-only tree releases the tokens before linking.
    editor: Option<(&'a [Token], &'a Positions<'a>)>,
}

impl<'a> From<&'a str> for Input<'a> {
    fn from(text: &'a str) -> Self {
        Self {
            text,
            root: None,
            editor: None,
        }
    }
}

impl<'a> Input<'a> {
    pub(crate) fn text(self) -> &'a str {
        self.text
    }

    // The editor retains the tokens of this exact revision, including
    // comments. Fresh inputs (including changed expansions) lex themselves.
    fn tokens(self) -> Result<std::borrow::Cow<'a, [Token]>> {
        match self.editor {
            Some((tokens, _)) => Ok(std::borrow::Cow::Borrowed(tokens)),
            None => Ok(std::borrow::Cow::Owned(lex(self.text)?)),
        }
    }

    pub(crate) fn expanded(self, text: &'a str) -> Self {
        if self.root.is_some() && text == self.text {
            Self { text, ..self }
        } else {
            text.into()
        }
    }

    // Keep an entry tree alive through frontend selection. Callers may
    // inspect it again in the callback, but cannot retain it for another
    // revision or hold it during execution of the guest compiler.
    pub(crate) fn with_tree<T>(self, read: impl FnOnce(Input<'_>) -> Result<T>) -> Result<T> {
        self.with_module(|root| {
            read(Input {
                root: Some(root),
                ..self
            })
        })
    }

    fn with_module<T>(self, read: impl FnOnce(&Form<'_>) -> Result<T>) -> Result<T> {
        match self.root {
            Some(root) => read(root),
            None => read(&module(self.text)?),
        }
    }
}

fn tree<'a>(source: &'a str, tokens: &[Token], head: &str) -> Result<Form<'a>> {
    single_form::<true>(source, tokens, head)
}

fn single_form<'a, const FULL: bool>(
    source: &'a str,
    tokens: &[Token],
    head: &str,
) -> Result<Form<'a>> {
    let mut tokens = tokens.iter().copied().filter(|t| {
        !matches!(
            t.kind,
            TokenKind::LineComment | TokenKind::BlockComment | TokenKind::Whitespace
        )
    });
    let first = tokens.next().context("empty source")?;
    let module = Form::parse::<FULL>(source, &mut tokens, first, 0)?;
    ensure!(
        module.head() == head && tokens.next().is_none(),
        "expected one text ({head} ...)"
    );

    Ok(module)
}

// A semantic signature must survive until all source imports have been
// resolved. Restart at the entry if a dependency requests the typed frontend.
#[derive(Debug)]
pub struct Typed;

impl fmt::Display for Typed {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("checking typed WATT sources")
    }
}

pub fn dependencies(source: &str) -> Result<(Vec<String>, bool)> {
    collect_dependencies(
        &module(source)?,
        |path, _| path,
        |at| Span::at(source, at, 1),
    )
}

pub(crate) fn dependency_sites(
    input: Input<'_>,
    raw: &str,
    expanded: &expand::Expansion,
) -> Result<(Vec<(String, usize)>, bool)> {
    debug_assert_eq!(input.text(), expanded.text);
    input.with_module(|root| {
        collect_dependencies(
            root,
            |path, start| (path, start),
            |at| Span::at(raw, expanded.original(at), 1),
        )
    })
}

fn collect_dependencies<T>(
    module: &Form<'_>,
    import: impl Fn(String, usize) -> T,
    display: impl Fn(usize) -> Span,
) -> Result<(Vec<T>, bool)> {
    let mut paths = Vec::new();
    let mut tests = false;
    // This decides whether to request cases as well as production bytes
    // from the guest. Match the same decoded template IDs as the compiler.
    let specializations = module
        .children
        .iter()
        .filter(|f| f.head() == "specialize")
        .filter_map(|f| identifier_key(f.children.get(2)?.text))
        .collect::<std::collections::BTreeSet<_>>();
    for field in &module.children {
        if field.head() == "import-source" {
            paths.push(import(field.import_path(&display)?, field.start));
        }
        let has_tests = |f: &Form<'_>| {
            f.head() == "func" && f.children.iter().any(|item| item.head() == "test")
        };
        tests |= has_tests(field)
            || field.head() == "generic"
                && identifier_key(field.identifier())
                    .is_some_and(|id| specializations.contains(&id))
                && field.children.iter().any(has_tests);
    }
    Ok((paths, tests))
}

// Keep the seed's ordinary Wasm encoding for modules with only constant
// assertions. The shared guest checks these small, isolated expressions.
// A dynamic condition uses the guest's function stack and code lowering.
fn check_assertions(module: &Form<'_>, wat: &mut [u8]) -> Result<Vec<usize>> {
    let mut assertions = Vec::new();
    let mut instructions = Vec::new();
    for field in &module.children {
        if field.head() == "assert" {
            assertions.push(field);
        }
        if field.head() != "func" {
            continue;
        }
        let mut pending = field.children.iter().rev().collect::<Vec<_>>();
        while let Some(form) = pending.pop() {
            match form.head() {
                "assert" => {
                    assertions.push(form);
                    instructions.push(form.start);
                }
                "test" | "benchmark" => {}
                _ => pending.extend(form.children.iter().rev()),
            }
        }
    }
    if assertions.is_empty() {
        return Ok(Vec::new());
    }
    let mut guest = String::from("(module\n");
    let mut origins = Vec::new();
    for field in assertions {
        let start = guest.len();
        guest.push_str(field.text);
        origins.push((start..guest.len(), field.start));
        guest.push('\n');
    }
    guest.push(')');
    let plan = crate::host::assertion_plan(guest.as_bytes()).map_err(|error| {
        let Some(located) = error.downcast_ref::<expand::Located>() else {
            return error;
        };
        let original = origins
            .iter()
            .find(|(range, _)| range.contains(&located.0))
            .map_or_else(
                || origins.last().unwrap().1,
                |(range, start)| start + located.0 - range.start,
            );
        let detail = located.1.replace("input.watt: ", "");
        let message = detail.rsplit_once(" near byte ").map_or_else(
            || detail.clone(),
            |(text, _)| format!("{text} near byte {original}"),
        );
        anyhow::Error::new(expand::Located(original, message))
    })?;
    ensure!(
        plan.len() == origins.len() && plan.iter().all(|byte| matches!(byte, b'C' | b'D')),
        "invalid assertion plan"
    );
    if plan.contains(&b'D') {
        return Err(anyhow::anyhow!(Typed));
    }
    for (range, start) in origins {
        blank(&mut wat[start..start + range.len()]);
    }
    Ok(instructions)
}

// Erasure alone would accept e.g. i32.const (assert ...) 17. Check the
// surrounding WAT grammar with one stack-neutral instruction per site.
// Each blanked assertion has room for (nop) without shifting any bytes.
// The probe is only parsed, never encoded or used for source mapping.
fn check_assertion_sites(wat: &str, sites: &[usize]) -> std::result::Result<(), wast::Error> {
    let mut probe = wat.to_owned();
    for &start in sites {
        probe.replace_range(start..start + "(nop)".len(), "(nop)");
    }
    let buf = wast::parser::ParseBuffer::new(&probe)?;
    wast::parser::parse::<wast::Wat>(&buf).map(drop)
}

// wast 217 parses memarg values with from_str_radix, which rejects WAT's
// digit separators and accepts a leading plus. Repair only matching atoms
// in the private C0 assembly buffer. Let wast determine whether a token is
// used by an instruction, and keep subsequent byte offsets unchanged.
fn normalize_memory_immediates(form: &Form<'_>, wat: &mut [u8]) -> bool {
    if !form.children.is_empty() {
        let mut changed = false;
        for child in &form.children {
            changed |= normalize_memory_immediates(child, wat);
        }
        return changed;
    }
    let Some(value) = form
        .text
        .strip_prefix("offset=")
        .or_else(|| form.text.strip_prefix("align="))
    else {
        return false;
    };
    let hex = value.strip_prefix("0x");
    let digits = hex.unwrap_or(value);
    if !digits.starts_with('+') && !digits.contains('_') {
        return false;
    }
    let start = form.start + form.text.len() - value.len();
    let bytes = &mut wat[start..start + value.len()];
    if bytes != value.as_bytes() {
        // WATT declarations already blanked for C0 are not instructions.
        return false;
    }
    if digits.starts_with('+') {
        // Keep this a keyword so ignored annotations remain ignored.
        bytes[value.len() - digits.len()] = b'?';
        return true;
    }
    if !digits.split('_').all(|part| {
        !part.is_empty()
            && part.bytes().all(|byte| {
                if hex.is_some() {
                    byte.is_ascii_hexdigit()
                } else {
                    byte.is_ascii_digit()
                }
            })
    }) {
        return false;
    }
    let mut end = 0;
    for byte in value.bytes().filter(|&byte| byte != b'_') {
        bytes[end] = byte;
        end += 1;
    }
    bytes[end..].fill(b' ');
    true
}

pub fn parse(source: &str) -> Result<Source> {
    parse_with_location(source.into(), None)
}

pub(crate) fn display_span(span: &Span, origin: Option<(&str, &expand::Expansion)>) -> Span {
    origin.map_or_else(
        || span.clone(),
        |(raw, expansion)| Span::at(raw, expansion.original(span.start), 1),
    )
}

pub(crate) fn parse_with_location(
    input: Input<'_>,
    origin: Option<(&str, &expand::Expansion)>,
) -> Result<Source> {
    input.with_module(|root| parse_module(input, root, origin))
}

// Group lengths are host-sized, but both the group count and the next
// type index must fit the binary format. Preserve the two distinct errors.
fn add_declared_types(declared: u32, members: usize) -> Result<u32> {
    let count = u32::try_from(members)?;
    declared
        .checked_add(count)
        .context("declared type index overflow")
}

fn parse_module(
    input: Input<'_>,
    module: &Form<'_>,
    origin: Option<(&str, &expand::Expansion)>,
) -> Result<Source> {
    let source = input.text;
    let display = |span: &Span| display_span(span, origin);
    if module.children.iter().any(|field| {
        field.semantic_declaration()
            || matches!(field.head(), "implements" | "runtime-assertions")
            || field.head() == "func"
                && field
                    .children
                    .iter()
                    .any(|f| matches!(f.head(), "value" | "append"))
    }) {
        return Err(anyhow::anyhow!(Typed));
    }
    let mut wat = source.as_bytes().to_vec();
    // Exclude the same trivia from wast's private input. In particular,
    // wast has its own registered annotations that can emit debug sections.
    // Keep byte positions and physical line endings for source diagnostics.
    let mut ignored = false;
    if source.contains("(@") {
        for token in input.tokens()?.iter() {
            if token.kind == TokenKind::Whitespace && token.src(source).starts_with("(@") {
                blank(&mut wat[token.offset..token.offset + token.len as usize]);
                ignored = true;
            }
        }
    }
    let assertion_sites = if source.contains("assert") {
        check_assertions(module, &mut wat)?
    } else {
        Vec::new()
    };
    let mut benchmarks = vec![];
    let mut tests = Vec::new();
    let mut rules = BTreeMap::new();
    let mut imports = BTreeMap::new();
    let mut type_imports = Vec::new();
    // wast appends synthesized signatures after explicit type declarations.
    // Each type-only import leaves its inner type in the same index space.
    let mut declared_types = 0u32;
    let mut function = 0;
    let positions = Positions::new(source);
    // Blank extensions in place so WAT diagnostics retain original byte offsets.
    for field in &module.children[1..] {
        match field.head() {
            "type" | "rec" => {
                // The binary type index counts members, not recursion-group
                // entries. Invalid group syntax still belongs to the WAT
                // parser; only direct type declarations reserve raw slots.
                let members = if field.head() == "rec" {
                    field
                        .children
                        .iter()
                        .filter(|child| child.head() == "type")
                        .count()
                } else {
                    1
                };
                declared_types = add_declared_types(declared_types, members)?;
            }
            "import-source" | "import" => {
                let is_func = field.children.get(3).is_some_and(|n| n.head() == "func");
                if field.head() == "import-source" {
                    let span = positions.form_span(field);
                    if let Some(decl) = field.children.get(3).filter(|n| n.head() == "type") {
                        // Signature parsing uses a synthetic module. Its offsets do
                        // not belong to this file, so keep the enclosing import.
                        type_imports.push(
                            field
                                .type_import(span.clone(), declared_types)
                                .with_context(|| {
                                    expand::Located(span.start, display(&span).to_string())
                                })?,
                        );
                        declared_types = declared_types
                            .checked_add(1)
                            .context("declared type index overflow")?;
                        // Preserve the inner WAT type and its original offsets.
                        blank(&mut wat[span.start..decl.start]);
                        blank(&mut wat[decl.start + decl.text.len()..span.end]);
                        continue;
                    }
                    ensure!(
                        is_func,
                        expand::Located(
                            span.start,
                            format!("{}: import-source supports only functions", display(&span))
                        )
                    );
                    // Escaped bytes can spell invalid UTF-8. Diagnose them
                    // before rewriting this as a WAT import, whose parser
                    // reports the byte after the string. Unescaped strings
                    // already borrow valid UTF-8 from the document.
                    for (index, part) in [(1, "path"), (2, "name")] {
                        let text = field.children[index].text;
                        if !text.starts_with('"') || text.contains('\\') {
                            field.import_component(index, part, |_| display(&span))?;
                        }
                    }
                    imports.insert(function, span);
                    let pos = field.children[0].start;
                    wat[pos + 6..pos + 13].fill(b' ');
                }
                function += u32::from(is_func);
            }
            "func" => {
                // Only declarations in the header can be removed. Leave any
                // later ones in place so the assembler rejects them, including
                // declarations between a flat opcode and its immediate.
                if let Some(rule) = contract::parse(&positions, field, display)? {
                    rules.insert(function, rule);
                    for clause in field
                        .function_header()
                        .filter(|n| contract::annotation(n.head()))
                    {
                        blank(&mut wat[clause.start..clause.start + clause.text.len()]);
                    }
                }
                for bench in field.function_header().filter(|f| f.head() == "benchmark") {
                    let span = positions.form_span(bench);
                    let case = spec::benchmark(bench, 1).with_context(|| {
                        expand::Located(
                            span.start,
                            format!("{}: invalid inline benchmark", display(&span)),
                        )
                    })?;
                    blank(&mut wat[span.start..span.end]);
                    benchmarks.push((function, span, case));
                }
                for test in field.function_header().filter(|f| f.head() == "test") {
                    let span = positions.form_span(test);
                    let start = span.start;
                    blank(&mut wat[start..span.end]);
                    let case = test
                        .inline_from(function, span, 1, display)
                        .with_context(|| expand::Located(start, "invalid inline test".into()))?;
                    tests.push(case);
                }
                function += 1;
            }
            _ => {}
        }
    }
    let mut hints =
        hints::Annotations::collect(module, &mut wat, origin.map(|(_, expansion)| expansion))?;
    let mut customs = std::mem::take(&mut hints.customs);
    let mut normalized = false;
    for field in &module.children {
        if field.head() == "func"
            && (field.text.contains("offset=") || field.text.contains("align="))
        {
            normalized |= normalize_memory_immediates(field, &mut wat);
        }
    }
    let wat = String::from_utf8(wat)?;
    let wat_error = |error: wast::Error, restore_text| {
        let Some((raw, expansion)) = origin.filter(|(_, e)| !e.origins.is_empty()) else {
            return anyhow::Error::new(render_wast_error(error, source, restore_text))
                .context("invalid or unsupported WAT");
        };
        // Even equal-length replacements may change the displayed column.
        // Render against the original buffer, retaining the generated byte
        // for the editor's mapping to the caller and related definition.
        let at = error.span().offset();
        let span = wast::token::Span::from_offset(expansion.original(at));
        let mapped = wast::Error::new(span, error.message());
        anyhow::Error::new(render_wast_error(mapped, raw, restore_text))
            .context(expand::Located(at, "invalid or unsupported WAT".into()))
    };
    if !assertion_sites.is_empty() {
        check_assertion_sites(&wat, &assertion_sites).map_err(|error| wat_error(error, true))?;
    }
    let mut hint_site = hints.site();
    let wasm = encode(&wat, hints).map_err(|error| {
        wat_error(
            error,
            normalized
                || ignored
                || !imports.is_empty()
                || hint_site.is_some()
                || !customs.is_empty(),
        )
    })?;
    let wasm = if let Some(binary) = module.children.iter().find(|f| f.text == "binary") {
        ensure!(
            customs.is_empty(),
            "a binary module cannot declare text custom sections"
        );
        customs = custom::binary(&wasm, binary.start)?;
        if custom::declares_hints(&customs) {
            hint_site = Some(binary.start);
        }
        wasm
    } else {
        custom::insert(wasm, &mut customs, None)?
    };
    Ok(Source {
        customs,
        hint_site,
        benchmarks,
        rules,
        wat,
        type_imports,
        wasm,
        imports,
        tests,
    })
}

// Validate and attach hints before any requested production section filtering.
fn encode(text: &str, hints: hints::Annotations) -> std::result::Result<Vec<u8>, wast::Error> {
    let mut buf = wast::parser::ParseBuffer::new(text)?;
    buf.track_instr_spans(hints.has_targets());
    let mut module = wast::parser::parse::<wast::Wat>(&buf)?;
    hints.attach(&mut module)?;
    module.encode()
}

// Within a section, each item owns the bytes up to the start of the
// next one. This includes the implicit end of a constant expression.
fn section_item<T>(
    items: impl Iterator<Item = wasmparser::Result<(usize, T)>>,
    offset: usize,
) -> Option<(usize, T)> {
    items
        .map_while(Result::ok)
        .take_while(|(start, _)| *start <= offset)
        .enumerate()
        .last()
        .map(|(ordinal, (_, item))| (ordinal, item))
}

fn type_operand<'a>(groups: impl Iterator<Item = &'a Form<'a>>, operand: usize) -> Option<usize> {
    // Parameter and local names occupy no type slot.
    groups
        .flat_map(|f| {
            f.children
                .iter()
                .skip(1 + usize::from(!f.identifier().is_empty()))
        })
        .nth(operand)
        .map(|ty| ty.start)
}

fn header_type_location(function: &Form<'_>, groups: &[&str], operand: usize) -> Option<usize> {
    type_operand(
        function
            .function_header()
            .filter(|f| groups.contains(&f.head())),
        operand,
    )
}

// For both flat and folded instructions the signature is a sequence of
// siblings following the opcode, after an optional label or table index.
fn instruction_type_location(mut form: &Form<'_>, opcode: usize, operand: usize) -> Option<usize> {
    loop {
        let next = form.children.partition_point(|child| child.start <= opcode);
        let child = form.children.get(next.checked_sub(1)?)?;
        if child.start == opcode {
            let mut rest = &form.children[next..];
            if rest.first().is_some_and(|f| !f.text.starts_with('(')) {
                rest = &rest[1..];
            }
            let signature = rest
                .iter()
                .skip_while(|f| f.head() == "type")
                .take_while(|f| matches!(f.head(), "param" | "result"));
            return type_operand(signature, operand);
        }
        form = child;
    }
}

fn local_type_location(
    wat: &str,
    function: usize,
    body: &wasmparser::FunctionBody<'_>,
    offset: usize,
) -> Option<usize> {
    // The encoder packs consecutive locals of one type into a single
    // run, even across named and unnamed groups. The validator points
    // at its count. Count the preceding locals, excluding parameters.
    let mut runs = body.get_locals_reader().ok()?;
    let mut ordinal = 0;
    for _ in 0..runs.get_count() {
        if runs.original_position() == offset {
            let root = module(wat).ok()?;
            let field = root
                .children
                .iter()
                .find(|f| f.head() == "func" && f.children[0].start == function)?;
            return header_type_location(field, &["local"], ordinal);
        }
        ordinal += runs.read().ok()?.0 as usize;
    }
    None
}

// Source locations follow the build profile, including exception references.
// A suite still needs scalar values for every argument and result.
fn unsupported_reference(ty: wasmparser::RefType) -> bool {
    // Shared abstract references belong to Shared-Everything Threads.
    // Standard GC, including non-null and bottom types, needs no such grant.
    matches!(
        ty.heap_type(),
        wasmparser::HeapType::Abstract { shared: true, .. }
    )
}

// Parameter slots precede results in the binary and the source declaration.
fn unsupported_signature_operand(
    signature: &wasmparser::FuncType,
    scalar_only: bool,
) -> Option<(usize, &wasmparser::ValType)> {
    use wasmparser::ValType;
    signature
        .params()
        .iter()
        .chain(signature.results())
        .enumerate()
        .find(|(_, ty)| match ty {
            ValType::Ref(reference) => scalar_only || unsupported_reference(*reference),
            ValType::V128 => scalar_only,
            _ => false,
        })
}

// Group ordinals locate explicit WAT fields. Type indices count each member
// instead, including all previous recursion groups. A validator diagnostic
// may point to a group header or a member inside it; keep that distinction.
struct TypeSite {
    group_ordinal: usize,
    member_base: usize,
    offset: usize,
    group: wasmparser::RecGroup,
}

fn type_section_item(reader: wasmparser::TypeSectionReader<'_>, offset: usize) -> Option<TypeSite> {
    let mut member_base = 0usize;
    let mut site = None;
    for (group_ordinal, item) in reader.into_iter_with_offsets().enumerate() {
        // Preserve the existing last decoded item on a later decode error.
        let Ok((start, group)) = item else { break };
        if start > offset {
            break;
        }
        let members = group.types().len();
        site = Some(TypeSite {
            group_ordinal,
            member_base,
            offset,
            group,
        });
        member_base = member_base.checked_add(members)?;
    }
    site
}

fn signature_location<'a>(
    wat: &str,
    site: TypeSite,
    mut sections: impl Iterator<Item = wasmparser::Result<wasmparser::Payload<'a>>>,
) -> Option<usize> {
    use wasmparser::{CompositeInnerType, Payload, TypeRef};
    let root = module(wat).ok()?;
    let index = site.member_base;
    let declared = root
        .children
        .iter()
        .filter(|f| matches!(f.head(), "type" | "rec"))
        .nth(site.group_ordinal);
    // A diagnostic addressing a decoded member belongs to its own
    // declaration, even when the group also contains a function type.
    if site.group.is_explicit_rec_group() {
        let group = declared.filter(|f| f.head() == "rec")?;
        // The group header precedes every member. Consume the selected
        // group directly so a diagnostic never clones its type graph.
        let member = site
            .group
            .into_types_and_offsets()
            .take_while(|(start, _)| *start <= site.offset)
            .count()
            .checked_sub(1);
        return match member {
            Some(member) => group
                .children
                .iter()
                .filter(|f| f.head() == "type")
                .nth(member)
                .map(|f| f.start),
            None => Some(group.start),
        };
    }
    // Explicit types precede synthesized types, including declarations
    // written after their first use. Unsupported type forms have no
    // individual function operand to highlight.
    let declared = declared.filter(|f| f.head() == "type");
    let operand = match &site.group.types().next()?.composite_type.inner {
        CompositeInnerType::Func(signature) => unsupported_signature_operand(signature, false),
        _ => None,
    };
    let Some((operand, _)) = operand else {
        return declared.map(|decl| decl.start);
    };
    let locate_operand = |f: &Form<'_>| header_type_location(f, &["param", "result"], operand);
    if let Some(decl) = declared {
        return decl
            .children
            .iter()
            .find(|c| c.head() == "func")
            .and_then(locate_operand)
            .or(Some(decl.start));
    }

    // A synthesized type has no span. Follow its actual binary uses until
    // the operand is written: an earlier (type N) can omit the signature.
    let mut functions = root.children.iter().filter_map(Form::declared_function);
    let mut tag_index = 0;
    let mut locate = |ty| match ty {
        TypeRef::Func(ty) => {
            let function = functions.next()?;
            if ty as usize == index {
                locate_operand(function)
            } else {
                None
            }
        }
        // Imported tags have their own ordinal even when they share a function type.
        TypeRef::Tag(tag) => {
            let ordinal = tag_index;
            tag_index += 1;
            if tag.func_type_idx as usize == index {
                Some(root.declaration("tag", &["import"], ordinal)?.start)
            } else {
                None
            }
        }
        _ => None,
    };
    let mut first = None;
    while let Some(section) = sections.next() {
        match section.ok()? {
            Payload::ImportSection(imports) => {
                for import in imports {
                    if let Some(at) = locate(import.ok()?.ty) {
                        return Some(at);
                    }
                }
            }
            Payload::FunctionSection(types) => {
                first = types
                    .into_iter()
                    .map_while(Result::ok)
                    .find_map(|ty| locate(TypeRef::Func(ty)));
            }
            Payload::TagSection(tags) => {
                // Tags and functions can share a synthesized signature.
                // Their binary section order need not match source order.
                for tag in tags {
                    if let Some(at) = locate(TypeRef::Tag(tag.ok()?)) {
                        first = Some(first.map_or(at, |previous| at.min(previous)));
                        break;
                    }
                }
            }
            Payload::CodeSectionStart { .. } => {
                // Multi-value blocks and indirect calls can introduce
                // function types even if no function has that signature.
                return first.or_else(|| {
                    code_location(
                        wat,
                        sections,
                        CodeSite::Signature {
                            root: &root,
                            index,
                            operand,
                        },
                    )
                });
            }
            _ => {}
        }
    }
    first
}

// A validator offset addresses an encoded instruction, not a byte in the WAT.
// Resolve the ordinal within just this initializer, including its implicit end.
fn initializer_instruction(expr: &wasmparser::ConstExpr<'_>, offset: usize) -> Option<usize> {
    expr.get_operators_reader()
        .into_iter_with_offsets()
        .position(|op| matches!(op, Ok((_, at)) if at == offset))
}

// Parse only the original expression on the error path. WAST visits folded
// operands before their parent, in the same order as the binary. The implicit
// end has no spelling, so keep the expression start for a final type error.
fn initializer_site(wat: &str, start: usize, end: usize, index: usize) -> Option<usize> {
    let mut buffer = wast::parser::ParseBuffer::new(wat.get(start..end)?).ok()?;
    buffer.track_instr_spans(true);
    let expr = wast::parser::parse::<wast::core::Expression>(&buffer).ok()?;
    Some(
        expr.instr_spans?
            .get(index)
            .map_or(start, |span| start + span.offset()),
    )
}

fn global_location(wat: &str, ordinal: usize, instruction: Option<usize>) -> Option<usize> {
    let root = module(wat).ok()?;
    let field = root
        .children
        .iter()
        .filter(|f| f.head() == "global" && !f.children.iter().any(|c| c.head() == "import"))
        .nth(ordinal)?;
    let start = global_operand(field, instruction.is_some());
    match instruction {
        Some(i) => initializer_site(wat, start, field.start + field.text.len() - 1, i),
        None => Some(start),
    }
}

fn global_operand(field: &Form<'_>, in_initializer: bool) -> usize {
    // Both import forms and definitions put the type after the name and
    // inline declarations. A mutable type occupies one form, but the
    // value type inside it owns any unsupported-type diagnostic.
    let token = field
        .children
        .iter()
        .skip(1)
        .skip_while(|c| c.text.starts_with('$') || matches!(c.head(), "import" | "export"))
        .nth(usize::from(in_initializer))
        .unwrap_or(field);
    if !in_initializer && token.head() == "mut" {
        return token.children.get(1).unwrap_or(token).start;
    }
    token.start
}

// Validation reports a resource type at its first binary byte, including
// when the error is in its maximum. Use the decoded limits so that hex
// spellings, comments and repeated numbers cannot affect the source lookup.
fn resource_location(field: &Form<'_>, ty: wasmparser::TypeRef) -> usize {
    use wasmparser::TypeRef;
    let mut operands = field.children.iter().skip(1).skip_while(|c| {
        c.text.starts_with('$')
            || matches!(c.head(), "import" | "export")
            || matches!(c.text, "i32" | "i64" | "shared")
    });
    let index = match ty {
        TypeRef::Memory(memory) => {
            // WATT-065 Check the same page ceilings and mixed widths on every supported host.
            // Memory64 uses the whole unsigned 64-bit byte address space;
            // its core maximum is 2^48 standard 64 KiB pages.
            let max_pages = if memory.memory64 {
                1u64 << 48
            } else {
                1u64 << 16
            };
            match memory.maximum {
                Some(max) if max < memory.initial => 1,
                _ if memory.initial > max_pages => 0,
                Some(max) if max > max_pages => 1,
                _ => return field.start,
            }
        }
        TypeRef::Table(table) => {
            if unsupported_reference(table.element_type) {
                1 + usize::from(table.maximum.is_some())
            } else if table.maximum.is_some_and(|max| max < table.initial) {
                1
            } else {
                return field.start;
            }
        }
        _ => return field.start,
    };
    operands.nth(index).unwrap_or(field).start
}

fn import_location(wat: &str, ordinal: usize, ty: wasmparser::TypeRef) -> Option<usize> {
    // Import indices count all kinds, in the order of the original fields.
    let root = module(wat).ok()?;
    let field = root
        .children
        .iter()
        .filter_map(|field| {
            if field.head() == "import" {
                field.children.get(3)
            } else {
                field
                    .children
                    .iter()
                    .any(|c| c.head() == "import")
                    .then_some(field)
            }
        })
        .nth(ordinal)?;
    Some(match ty {
        wasmparser::TypeRef::Global(_) => global_operand(field, false),
        _ => resource_location(field, ty),
    })
}

fn defined_resource_location<'a, T: wasmparser::FromReader<'a>>(
    wat: &str,
    kind: &str,
    limit: usize,
    section: wasmparser::SectionLimited<'a, T>,
    offset: usize,
    ty: impl FnOnce(T) -> wasmparser::TypeRef,
) -> Option<usize> {
    let root = module(wat).ok()?;
    // Excess definitions fail at the section count, before any item.
    // Include imports. The pinned validator allows 100 memories and tables
    // each and 1,000,000 tags, independently of the runtime store grant.
    if offset < section.original_position() {
        return Some(root.declaration(kind, &["import"], limit)?.start);
    }
    let (ordinal, item) = section_item(section.into_iter_with_offsets(), offset)?;
    // Inline imports have the same head as definitions in WAT,
    // but their slots belong to the binary import section.
    let field = root
        .children
        .iter()
        .filter(|f| f.head() == kind && !f.children.iter().any(|child| child.head() == "import"))
        .nth(ordinal)?;
    Some(resource_location(field, ty(item)))
}

fn segment_location(
    wat: &str,
    kind: &str,
    owner: &str,
    ordinal: usize,
    instruction: Option<usize>,
) -> Option<usize> {
    let root = module(wat).ok()?;
    // Both passive segments and inline memory/table contents have binary
    // segment indices, even though neither has a written offset.
    let field = root.declaration(kind, &[owner], ordinal)?;
    if let Some(i) = instruction {
        let expr = field
            .children
            .iter()
            .find(|c| c.text.starts_with('(') && c.head() != owner)?;
        let end = expr.start + expr.text.len();
        if expr.head() == "offset" {
            return initializer_site(wat, expr.children.get(1)?.start, end - 1, i);
        }
        return initializer_site(wat, expr.start, end, i);
    }
    Some(field.start)
}

// Decode locations only on errors. Binary section order differs from
// source order, and the data section follows the function bodies.
pub fn binary_location(wat: &str, wasm: &[u8], offset: usize) -> Option<usize> {
    use wasmparser::{Payload, TypeRef};
    let mut sections = wasmparser::Parser::new(0).parse_all(wasm);
    while let Some(section) = sections.next() {
        match section.ok()? {
            Payload::TypeSection(types) if types.range().contains(&offset) => {
                let site = type_section_item(types, offset)?;
                return signature_location(wat, site, sections);
            }
            Payload::ImportSection(imports) if imports.range().contains(&offset) => {
                let (ordinal, import) = section_item(imports.into_iter_with_offsets(), offset)?;
                return import_location(wat, ordinal, import.ty);
            }
            Payload::MemorySection(memories) if memories.range().contains(&offset) => {
                return defined_resource_location(
                    wat,
                    "memory",
                    100,
                    memories,
                    offset,
                    TypeRef::Memory,
                );
            }
            Payload::TableSection(tables) if tables.range().contains(&offset) => {
                return defined_resource_location(wat, "table", 100, tables, offset, |t| {
                    TypeRef::Table(t.ty)
                });
            }
            Payload::TagSection(tags) if tags.range().contains(&offset) => {
                return defined_resource_location(
                    wat,
                    "tag",
                    1_000_000,
                    tags,
                    offset,
                    TypeRef::Tag,
                );
            }
            Payload::StartSection { range, .. } if range.contains(&offset) => {
                return Some(module(wat).ok()?.declaration("start", &[], 0)?.start);
            }
            Payload::GlobalSection(globals) if globals.range().contains(&offset) => {
                let (ordinal, global) = section_item(globals.into_iter_with_offsets(), offset)?;
                let instruction = initializer_instruction(&global.init_expr, offset);
                return global_location(wat, ordinal, instruction);
            }
            Payload::DataSection(data) if data.range().contains(&offset) => {
                let (ordinal, segment) = section_item(data.into_iter_with_offsets(), offset)?;
                let instruction = match segment.kind {
                    wasmparser::DataKind::Active { offset_expr, .. } => {
                        initializer_instruction(&offset_expr, offset)
                    }
                    _ => None,
                };
                return segment_location(wat, "data", "memory", ordinal, instruction);
            }
            Payload::ElementSection(elements) if elements.range().contains(&offset) => {
                let (ordinal, segment) = section_item(elements.into_iter_with_offsets(), offset)?;
                let instruction = match segment.kind {
                    wasmparser::ElementKind::Active { offset_expr, .. } => {
                        initializer_instruction(&offset_expr, offset)
                    }
                    _ => None,
                };
                return segment_location(wat, "elem", "table", ordinal, instruction);
            }
            Payload::ExportSection(exports) if exports.range().contains(&offset) => {
                // The encoder expands inline exports in module field order.
                // Match by ordinal: even the name and target can both repeat.
                let (ordinal, _) = section_item(exports.into_iter_with_offsets(), offset)?;
                let owners = ["func", "table", "memory", "global", "tag"];
                return Some(
                    module(wat)
                        .ok()?
                        .declaration("export", &owners, ordinal)?
                        .start,
                );
            }
            Payload::CodeSectionStart { range, .. } if range.contains(&offset) => {
                return code_location(wat, sections, CodeSite::Offset(offset));
            }
            _ => {}
        }
    }
    None
}

enum CodeSite<'a> {
    Offset(usize),
    Signature {
        root: &'a Form<'a>,
        index: usize,
        operand: usize,
    },
}

// Start at the failing instruction's WAST span, even when its operands
// precede it in the binary. Only a memory lane can have an earlier index.
// The lane follows that index and any offset= or align= attributes.
fn invalid_lane_location(
    wat: &str,
    opcode: usize,
    instruction: &wast::core::Instruction<'_>,
) -> Option<usize> {
    let lexer = Lexer::new(wat);
    let mut indices = lexer
        .iter(opcode)
        .skip(1)
        .map_while(Result::ok)
        .take_while(|t| match t.kind {
            TokenKind::LParen | TokenKind::RParen => false,
            TokenKind::Keyword => {
                t.src(wat).starts_with("offset=") || t.src(wat).starts_with("align=")
            }
            _ => true,
        })
        .filter(|t| matches!(t.kind, TokenKind::Integer(_)));
    let lane = match instruction {
        wast::core::Instruction::I8x16Shuffle(s) => {
            indices.nth(s.lanes.iter().position(|&n| n >= 32)?)
        }
        _ => indices.last(),
    };
    lane.map(|t| t.offset)
}

fn code_location<'a>(
    wat: &str,
    sections: impl Iterator<Item = wasmparser::Result<wasmparser::Payload<'a>>>,
    site: CodeSite<'_>,
) -> Option<usize> {
    use wasmparser::{BlockType, Operator, Payload, ValType};
    use wast::core::{FuncKind, ModuleField, ModuleKind};
    // The reader visits folded and flat operations in the encoder's order.
    // The implicit final end has no token, so use the function declaration.
    let mut buf = wast::parser::ParseBuffer::new(wat).ok()?;
    buf.track_instr_spans(true);
    let wast::Wat::Module(wast::core::Module {
        kind: ModuleKind::Text(fields),
        ..
    }) = wast::parser::parse::<wast::Wat>(&buf).ok()?
    else {
        return None;
    };
    let mut bodies = sections.filter_map(|p| match p {
        Ok(Payload::CodeSectionEntry(b)) => Some(b),
        _ => None,
    });
    for field in fields {
        let ModuleField::Func(wast::core::Func {
            span,
            kind: FuncKind::Inline { expression, .. },
            ..
        }) = field
        else {
            continue;
        };
        let body = bodies.next()?;
        if matches!(site, CodeSite::Offset(at) if !body.range().contains(&at)) {
            continue;
        }
        let ops = body.get_operators_reader().ok()?;
        if let CodeSite::Offset(offset) = site {
            if offset < ops.original_position() {
                return local_type_location(wat, span.offset(), &body, offset)
                    .or(Some(span.offset()));
            }
        }
        for (i, op) in ops.into_iter_with_offsets().enumerate() {
            let token = || expression.instr_spans.as_ref()?.get(i).map(|s| s.offset());
            // wasmparser rejects a bad lane while decoding its immediate,
            // before returning an operator and its usual opcode offset.
            if let (Err(error), CodeSite::Offset(at)) = (&op, &site) {
                if error.offset() == *at && error.message() == "invalid lane index" {
                    return invalid_lane_location(wat, token()?, expression.instrs.get(i)?);
                }
            }
            let (op, pos) = op.ok()?;
            let ty = match op {
                Operator::Block { blockty }
                | Operator::Loop { blockty }
                | Operator::If { blockty } => blockty,
                Operator::TryTable { try_table } => try_table.ty,
                Operator::CallIndirect { type_index, .. }
                | Operator::ReturnCallIndirect { type_index, .. } => {
                    BlockType::FuncType(type_index)
                }
                _ => BlockType::Empty,
            };
            match site {
                CodeSite::Offset(at) if at == pos => {
                    let opcode = token().unwrap_or(span.offset());
                    // A single result is encoded directly on the opcode.
                    // A stack mismatch at a supported type still belongs to
                    // the instruction, not its signature.
                    if matches!(ty, BlockType::Type(ValType::Ref(reference)) if unsupported_reference(reference))
                    {
                        return instruction_type_location(&module(wat).ok()?, opcode, 0)
                            .or(Some(opcode));
                    }
                    return Some(opcode);
                }
                CodeSite::Signature {
                    root,
                    index,
                    operand,
                } if ty == BlockType::FuncType(index as u32) => {
                    if let Some(at) = instruction_type_location(root, token()?, operand) {
                        return Some(at);
                    }
                }
                _ => {}
            }
        }
        if matches!(site, CodeSite::Offset(_)) {
            return Some(span.offset());
        }
    }
    None
}

// Check every source buffer before expansion. In particular, constant
// assertions would otherwise invoke a guest compiler during parsing.
// Inspect complete tokens so quoted names, comments and data stay opaque.
#[cfg(all(target_os = "linux", any(test, feature = "native-operator-profiles")))]
pub(crate) fn check_gc_operator_source(text: &str) -> Result<()> {
    for token in lex(text)? {
        let word = token.src(text);
        if contract::annotation(word) || word == "assert" {
            bail!("GC_EFFECTS_UNSUPPORTED: GC operator does not support contracts or effects near byte {}", token.offset);
        }
        if matches!(word, "binary" | "quote") {
            bail!(
                "GC operator requires text source near byte {}",
                token.offset
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod recursive_type_site_tests {
    use super::*;

    #[test]
    fn recursive_type_locations_distinguish_groups_members_and_synthesized_signatures() -> Result<()>
    {
        let wat = "(module (type $before (func (param i32)))
            (rec (type $node (struct)) (type $items (array i32)))
            (type $after (func (param (ref null $node) (ref null (shared any)))))
            (func $implicit (param (ref null $items) (ref null (shared eq)))))";
        // Check the final representable index and both overflow paths
        // without allocating a multi-billion-member source buffer.
        assert_eq!(add_declared_types(0, u32::MAX as usize)?, u32::MAX);
        assert_eq!(add_declared_types(u32::MAX - 2, 2)?, u32::MAX);
        let overflow = add_declared_types(u32::MAX - 1, 2).unwrap_err();
        assert_eq!(overflow.to_string(), "declared type index overflow");
        #[cfg(target_pointer_width = "64")]
        {
            let too_many = u32::MAX as usize + 1;
            let error = add_declared_types(0, too_many).unwrap_err();
            assert!(error.is::<std::num::TryFromIntError>());
        }

        // The group reserves two member indices even though it occupies
        // just one entry in the type section.
        let source = parse(
            r#"(module
            (type $before (func))
            (rec (type $node (struct)) (type $items (array i32)))
            (import-source "provider.watt" "value" (type $value (func (result i32)))))"#,
        )
        .expect("parse a signature after a recursion group");
        assert_eq!(source.type_imports.len(), 1);
        assert_eq!(source.type_imports[0].type_index, 3);

        let bytes = wat::parse_str(wat)?;
        let mut sections = 0;
        for item in wasmparser::Parser::new(0).parse_all(&bytes) {
            if let wasmparser::Payload::TypeSection(reader) = item? {
                let groups = reader
                    .clone()
                    .into_iter_with_offsets()
                    .collect::<Result<Vec<_>, _>>()?;
                assert_eq!(groups.len(), 4);
                assert_eq!(
                    binary_location(wat, &bytes, groups[0].0),
                    wat.find("(type $before")
                );
                assert_eq!(binary_location(wat, &bytes, groups[1].0), wat.find("(rec"));
                for ((offset, _), spelling) in groups[1]
                    .1
                    .clone()
                    .into_types_and_offsets()
                    .zip(["(type $node", "(type $items"])
                {
                    assert_eq!(binary_location(wat, &bytes, offset), wat.find(spelling));
                }
                assert_eq!(
                    binary_location(wat, &bytes, groups[2].0),
                    wat.find("(ref null (shared any))")
                );
                assert_eq!(
                    binary_location(wat, &bytes, groups[3].0),
                    wat.find("(ref null (shared eq))")
                );
                let site = type_section_item(reader, groups[3].0)
                    .context("missing synthesized type site")?;
                assert_eq!(site.group_ordinal, 3);
                assert_eq!(site.member_base, 4);
                sections += 1;
            }
        }
        assert_eq!(sections, 1, "expected exactly one type section");
        // An implicit singleton group containing a struct has no function
        // operand. Its diagnostic belongs to the explicit type declaration.
        let record = "(module (type $record (struct (field i32))))";
        let image = wat::parse_str(record)?;
        let mut location = None;
        for section in wasmparser::Parser::new(0).parse_all(&image) {
            if let wasmparser::Payload::TypeSection(types) = section? {
                let (offset, _) = types.into_iter_with_offsets().next().unwrap()?;
                location = binary_location(record, &image, offset);
            }
        }
        assert_eq!(location, Some(record.find("(type $record").unwrap()));

        // A synthesized signature after a recursion group must still point
        // to the first written operand or the owning tag. The memory import
        // consumes neither a function index nor a tag ordinal.
        for (fields, marker) in [
            (
                r#"(import "m" "bad" (func (param (ref null (shared any)))))"#,
                "(ref null (shared any))",
            ),
            (
                r#"(import "m" "bad" (tag $bad (param (ref null (shared any)))))"#,
                "(tag $bad",
            ),
            ("(tag $bad (param (ref null (shared any))))", "(tag $bad"),
            (
                "(tag $other (param i64)) (tag $bad (param (ref null (shared any))))",
                "(tag $bad",
            ),
            (
                "(tag $bad (param (ref null (shared any)))) (func (param (ref null (shared any))))",
                "(tag $bad",
            ),
            (
                "(func (param (ref null (shared any)))) (tag $bad (param (ref null (shared any))))",
                "(ref null (shared any))",
            ),
            (
                "(func block (result i32 (ref null (shared any))) unreachable end drop drop)",
                "(ref null (shared any))",
            ),
        ] {
            let text = format!(
                r#"(module
                (rec (type $node (struct)) (type $items (array i32)))
                (import "m" "memory" (memory 1))
                (import "m" "notice" (tag (param i32)))
                {fields})"#
            );
            let image = wat::parse_str(&text)?;
            let expected = text.find(marker).expect("missing signature marker");
            let mut found = 0;
            for section in wasmparser::Parser::new(0).parse_all(&image) {
                let wasmparser::Payload::TypeSection(types) = section? else {
                    continue;
                };
                for group in types.into_iter_with_offsets() {
                    let (offset, group) = group?;
                    for ty in group.types() {
                        let wasmparser::CompositeInnerType::Func(sig) = &ty.composite_type.inner
                        else {
                            continue;
                        };
                        if sig
                            .params()
                            .iter()
                            .chain(sig.results())
                            .any(|ty| matches!(ty, wasmparser::ValType::Ref(_)))
                        {
                            assert_eq!(
                                binary_location(&text, &image, offset),
                                Some(expected),
                                "{text}"
                            );
                            found += 1;
                        }
                    }
                }
            }
            assert_eq!(found, 1, "{text}");
        }
        Ok(())
    }
}
