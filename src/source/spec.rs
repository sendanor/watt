//! Shared parsing of standalone suites and source acceptance policies.
use super::{
    contract, expand::Located, identifier_key, lex, Form, Input, Positions, Span, Token, TokenKind,
};
use crate::{output::single_line, suite::Case};
use anyhow::{bail, ensure, Context, Result};
use std::collections::BTreeMap;
use wasmparser::{FuncType, Parser, Payload};

// Coverage comments are checked on the original text, before macro lowering.
#[derive(Debug)]
pub(super) struct CoverageError(pub Span, &'static str);

impl std::error::Error for CoverageError {}

impl std::fmt::Display for CoverageError {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(out, "{}: {}", self.0, self.1)
    }
}

pub fn minimum(text: &str) -> Result<Option<u8>> {
    minimum_input(text.into())
}

pub(crate) fn minimum_input(input: Input<'_>) -> Result<Option<u8>> {
    let text = input.text();
    if !text.contains("@coverage") {
        return Ok(None);
    }
    read_minimum(text, &input.tokens()?)
}

fn read_minimum(text: &str, tokens: &[Token]) -> Result<Option<u8>> {
    let mut value = None;
    for t in tokens {
        if t.kind != TokenKind::LineComment {
            continue;
        }
        let raw = t.src(text)[2..].trim();
        let Some(rest) = raw.strip_prefix("@coverage") else {
            continue;
        };
        if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
            continue;
        }
        let span = Span::at(text, t.offset, raw.len());
        let located = |message| CoverageError(span.clone(), message);
        ensure!(
            super::line_prefix(text, t.offset).1.trim().is_empty(),
            located("coverage requires a standalone comment")
        );
        ensure!(value.is_none(), located("duplicate coverage minimum"));
        let parts = rest.split_whitespace().collect::<Vec<_>>();
        let ["lines", ">=", percent] = parts.as_slice() else {
            bail!(located("expected @coverage lines >= N%"))
        };
        let n = percent
            .strip_suffix('%')
            .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|s| s.parse::<u8>().ok())
            .filter(|n| *n <= 100)
            .with_context(|| located("invalid coverage minimum"))?;
        value = Some(n);
    }
    Ok(value)
}

fn signature<'a>(items: impl IntoIterator<Item = &'a Form<'a>>) -> Result<FuncType> {
    let mut wat = String::from("(module (type (func");
    for item in items {
        ensure!(
            matches!(item.head(), "param" | "result"),
            "expected a function signature"
        );
        wat.push_str(item.text);
    }
    wat.push_str(")))");
    let bytes = wat::parse_str(wat)?;
    let mut types = Parser::new(0).parse_all(&bytes).filter_map(|p| match p {
        Ok(Payload::TypeSection(types)) => Some(types),
        _ => None,
    });
    let ty = types
        .next()
        .context("missing signature")?
        .into_iter_err_on_gc_types()
        .next()
        .context("missing function")??;
    Ok(ty)
}

fn interface_error(text: &str, member: &Form<'_>, message: &str) -> Located {
    let span = member.span(text);
    Located(span.start, format!("{span}: {message}"))
}

fn interface_signature<'a>(
    text: &str,
    member: &Form<'_>,
    fields: impl IntoIterator<Item = &'a Form<'a>>,
    vector_target: bool,
) -> Result<FuncType> {
    let ty = signature(fields)
        .with_context(|| interface_error(text, member, "invalid interface signature"))?;
    // Decoding a type does not check the compiler profile. An unused
    // member may disappear before the harness itself is validated.
    let invalid = if vector_target {
        ty.params()
            .iter()
            .chain(ty.results())
            .enumerate()
            .find(|(_, ty)| matches!(ty, wasmparser::ValType::Ref(_)))
    } else {
        super::unsupported_signature_operand(&ty, true)
    };
    if let Some((operand, unsupported)) = invalid {
        let start = super::header_type_location(member, &["param", "result"], operand)
            .unwrap_or(member.start);
        let span = Span::at(text, start, 1);
        bail!(Located(
            start,
            format!("{span}: interface signatures require numeric types, found {unsupported}")
        ));
    }
    Ok(ty)
}

pub struct External {
    pub rules: contract::Rules,
    pub tests: Vec<Case>,
    pub functions: BTreeMap<String, FuncType>,
}

fn declarations(text: &str) -> Result<[Form<'_>; 2]> {
    parse_declarations(text, &lex(text)?)
}

pub(super) fn parse_declarations<'a>(text: &'a str, tokens: &[Token]) -> Result<[Form<'a>; 2]> {
    let mut tokens = tokens.iter().copied().filter(|t| {
        !matches!(
            t.kind,
            TokenKind::Whitespace | TokenKind::LineComment | TokenKind::BlockComment
        )
    });
    let mut forms = Vec::new();
    while let Some(first) = tokens.next() {
        forms.push(Form::parse::<true>(text, &mut tokens, first, 0)?);
    }
    let Ok([interface, suite]) = <[Form; 2]>::try_from(forms) else {
        bail!("expected an interface and test-suite")
    };
    ensure!(
        interface.head() == "interface"
            && !interface.identifier().is_empty()
            && matches!(suite.head(), "test-suite" | "benchmark-suite")
            && !suite.identifier().is_empty(),
        "invalid test-suite declaration"
    );
    // Both names disappear during extraction. Validate them even when
    // the interface and target use the very same spelling.
    let invalid_name = |name| interface_error(text, name, "expected a nonempty UTF-8 identifier");
    let key = identifier_key(interface.identifier())
        .with_context(|| invalid_name(&interface.children[1]))?;
    identifier_key(suite.identifier()).with_context(|| invalid_name(&suite.children[1]))?;
    let target = suite.children.get(2).context("missing suite target")?;
    ensure!(
        target.head() == "target"
            && target.children.len() == 2
            && identifier_key(target.identifier()).is_some_and(|name| name == key),
        interface_error(text, target, "unresolved suite interface")
    );
    Ok([interface, suite])
}

pub fn external(text: &str, file: &str) -> Result<External> {
    external_cases(text, file, declarations(text)?)
}

fn external_cases(text: &str, file: &str, [interface, suite]: [Form<'_>; 2]) -> Result<External> {
    ensure!(suite.head() == "test-suite", "expected test-suite");
    let positions = Positions::new(text);
    let mut functions = BTreeMap::new();
    let mut declarations = Vec::new();
    for func in &interface.children[2..] {
        let located = |message| interface_error(text, func, message);
        ensure!(func.head() == "func", located("expected named function"));
        let name = identifier_key(func.identifier())
            .with_context(|| located("expected named function"))?;
        if let Some(rule) = contract::parse(&positions, func, Span::clone)? {
            declarations.push((name.to_string(), rule));
        }
        // Only test suites validate and retain contract declarations. A
        // benchmark harness carries signatures and cannot enforce a contract.
        let fields = func.children[2..]
            .iter()
            .filter(|item| !contract::annotation(item.head()));
        let ty = interface_signature(text, func, fields, false)?;
        ensure!(
            functions.insert(name.into_owned(), ty).is_none(),
            located("duplicate interface function")
        );
    }
    let mut tests = vec![];
    let mut counts = BTreeMap::new();
    for entry in &suite.children[3..] {
        let span = positions.form_span(entry);
        let invalid =
            || super::expand::Located(span.start, format!("{span}: expected a named test target"));
        ensure!(
            entry.head() == "test" && !entry.identifier().is_empty(),
            invalid()
        );
        let target = identifier_key(entry.identifier()).with_context(invalid)?;
        let (name, ty) = functions.get_key_value(target.as_ref()).ok_or_else(|| {
            super::expand::Located(
                span.start,
                format!("{span}: unknown interface member {}", single_line(&target)),
            )
        })?;
        let ordinal = counts.entry(name).or_insert(0);
        let start = span.start;
        let mut case = entry
            .inline_from(0, span, 2, Span::clone)
            .and_then(|test| Case::new(name, *ordinal, ty, test))
            .with_context(|| {
                super::expand::Located(
                    start,
                    format!("invalid standalone test for ${}", single_line(name)),
                )
            })?;
        case.file = Some(file.to_owned());
        tests.push(case);
        *ordinal += 1;
    }
    // The suite exports generated tests in declaration order. Keep the
    // lookup map separate so sorting by name cannot change the first trap.
    let mut rules = contract::Rules::new();
    for (name, rule) in declarations {
        crate::suite::generate::apply(&name, &functions[&name], &rule, &mut tests, Span::clone)?;
        rules.insert(name, rule);
    }
    for case in &mut tests {
        case.file = Some(file.to_owned());
    }
    Case::normalize(&mut tests)?;
    Ok(External {
        tests,
        functions,
        rules,
    })
}

fn has_suite_keyword(text: &str) -> bool {
    text.contains("test-suite") || text.contains("benchmark-suite")
}

fn starts_with_interface(text: &str, tokens: &[Token]) -> bool {
    tokens
        .iter()
        .find(|t| t.kind == TokenKind::Keyword)
        .is_some_and(|t| t.src(text) == "interface")
}

pub fn is_suite(text: &str) -> Result<bool> {
    Ok(has_suite_keyword(text) && starts_with_interface(text, &lex(text)?))
}

// For an editor buffer the first keyword is already known. Avoid scanning
// a whole module just because a comment or a string mentions a suite.
pub(super) fn is_suite_tokens(text: &str, tokens: &[Token]) -> bool {
    starts_with_interface(text, tokens) && has_suite_keyword(text)
}

// Keep review independent of code execution. Parse forms so comments and
// string literals cannot hide or impersonate a test or a contract.
pub fn review(text: &str) -> Result<serde_json::Value> {
    let roots = if is_suite(text)? {
        Vec::from(declarations(text)?)
    } else {
        vec![super::module(text)?]
    };
    let mut tests = vec![];
    let mut contracts = vec![];
    let mut workloads = vec![];
    let mut dependencies = vec![];
    let mut code = text.as_bytes().to_owned();
    for root in &roots {
        for (index, member) in root.children.iter().enumerate() {
            if member.head() == "import-source" {
                dependencies.push(member.import_path(|at| Span::at(text, at, 1))?);
            }
            if member.head() == "benchmark" {
                workloads.push(serde_json::json!([root.identifier(), member.text]));
            }
            if matches!(member.head(), "test" | "benchmark") {
                super::blank(&mut code[member.start..member.start + member.text.len()]);
            }
            if member.head() == "test" {
                tests.push(serde_json::json!([root.identifier(), member.text]));
            }
            let Some(member) = member.function_body() else {
                continue;
            };
            let mut owner = vec![member.identifier()];
            for item in &member.children {
                if item.head() == "export" {
                    owner.push(item.text);
                }
            }
            for item in &member.children {
                match item.head() {
                    "test" | "property" => tests.push(serde_json::json!([index, owner, item.text])),
                    head if contract::annotation(head) => {
                        contracts.push(serde_json::json!([index, owner, item.text]))
                    }
                    "benchmark" => workloads.push(serde_json::json!([index, owner, item.text])),
                    _ => continue,
                }
                super::blank(&mut code[item.start..item.start + item.text.len()]);
            }
        }
    }
    // A changed expectation or limit alone must not count as a code edit.
    // Hash length-delimited tokens so whitespace and comments do not matter.
    use sha2::{Digest, Sha256};
    let mut implementation = Sha256::new();
    let code = std::str::from_utf8(&code)?;
    for token in lex(code)? {
        if !matches!(
            token.kind,
            TokenKind::Whitespace | TokenKind::LineComment | TokenKind::BlockComment
        ) {
            let t = token.src(code);
            implementation.update((t.len() as u64).to_le_bytes());
            implementation.update(t);
        }
    }
    Ok(
        serde_json::json!({"coverage":minimum(text)?,"tests":tests,"contracts":contracts,
       "workloads":workloads,"dependencies":dependencies,"implementation":format!("{:x}",implementation.finalize())}),
    )
}

// A vector form retains its original source between lanes. Hide only
// annotations the source lexer classified as trivia before the strict
// argument parser sees them. CLI --arg values bypass source parsing.
fn benchmark_operand(operand: &Form<'_>) -> Result<String> {
    let text = operand.text;
    if operand.head() != "v128.const" || !text.contains("(@") {
        return Ok(text.to_owned());
    }
    let mut bytes = text.as_bytes().to_vec();
    for token in lex(text)? {
        if token.kind == TokenKind::Whitespace && token.src(text).starts_with("(@") {
            super::blank(&mut bytes[token.offset..token.offset + token.len as usize]);
        }
    }
    Ok(String::from_utf8(bytes)?)
}

pub(super) fn benchmark(form: &Form<'_>, at: usize) -> Result<crate::measure::Declaration> {
    let name = form
        .children
        .get(at)
        .context("missing benchmark name")?
        .string()?;
    let mut args = None;
    let mut expected = None;
    let mut range = None;
    for field in &form.children[at + 1..] {
        let number = |i: usize| -> Result<i32> {
            let token = field.children[i].text;
            Ok(wast::parser::parse::<i32>(
                &wast::parser::ParseBuffer::new(token)?,
            )?)
        };
        // Preserve each child as one operand, including a complete v128.const.
        // Its type comes from the function, which may use a named signature.
        let words = || {
            field.children[1..]
                .iter()
                .map(benchmark_operand)
                .collect::<Result<Vec<_>>>()
        };
        match (field.head(), field.children.len()) {
            ("args", _) if args.is_none() => args = Some(words()?),
            ("expect", _) if expected.is_none() => expected = Some(words()?),
            ("range", 3) if range.is_none() => range = Some([number(1)?, number(2)?]),
            _ => bail!("invalid benchmark clause {}", field.text),
        }
    }
    Ok(crate::measure::Declaration {
        name,
        args: args.context("missing benchmark args")?,
        expected,
        range,
    })
}

pub fn benchmarks(text: &str) -> Result<Vec<crate::measure::Case>> {
    minimum(text)?;
    benchmark_cases(text, declarations(text)?)
}

fn benchmark_cases(
    text: &str,
    [interface, suite]: [Form<'_>; 2],
) -> Result<Vec<crate::measure::Case>> {
    ensure!(
        suite.head() == "benchmark-suite",
        "expected benchmark-suite"
    );
    // Only the fixed-input benchmark ABI can bind vectors. Preserve the
    // scalar check for unused interface declarations and standalone tests.
    let targets: std::collections::BTreeSet<_> = suite.children[3..]
        .iter()
        .filter_map(|entry| identifier_key(entry.identifier()))
        .collect();
    let mut types = BTreeMap::new();
    for func in &interface.children[2..] {
        let located = |message| interface_error(text, func, message);
        ensure!(func.head() == "func", located("expected named function"));
        let name = identifier_key(func.identifier())
            .with_context(|| located("expected named function"))?;
        let ty = interface_signature(text, func, &func.children[2..], targets.contains(&name))?;
        ensure!(
            types.insert(name, ty).is_none(),
            located("duplicate benchmark target")
        );
    }
    let mut cases = vec![];
    for entry in &suite.children[3..] {
        let case = (|| -> Result<_> {
            ensure!(entry.head() == "benchmark", "expected benchmark");
            let target =
                identifier_key(entry.identifier()).context("expected a named benchmark target")?;
            let ty = types
                .get(target.as_ref())
                .context("unknown benchmark target")?;
            benchmark(entry, 2)?.bind(target.as_ref(), ty)
        })()
        .with_context(|| {
            let span = entry.span(text);
            super::expand::Located(span.start, format!("{span}: invalid benchmark case"))
        })?;
        cases.push(case);
    }
    ensure!(!cases.is_empty(), "empty benchmark suite");
    crate::measure::validate_cases(cases.iter(), |index, message| {
        let span = suite.children[3 + index].span(text);
        super::expand::Located(span.start, format!("{span}: {message}")).into()
    })?;
    Ok(cases)
}

pub fn check_if_suite(input: Input<'_>, file: &str) -> Result<bool> {
    let text = input.text();
    if input.root.is_some() || !has_suite_keyword(text) {
        return Ok(false);
    }
    let tokens = input.tokens()?;
    if !starts_with_interface(text, &tokens) {
        return Ok(false);
    }
    read_minimum(text, &tokens)?;
    let forms = parse_declarations(text, &tokens)?;
    if forms[1].head() == "benchmark-suite" {
        benchmark_cases(text, forms)?;
    } else {
        external_cases(text, file, forms)?;
    }
    Ok(true)
}
