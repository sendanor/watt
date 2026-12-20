//! Shared parsing of standalone suites and source acceptance policies.
use super::{contract, lex, Form, Span, TokenKind};
use crate::suite::Case;
use anyhow::{bail, ensure, Context, Result};
use std::collections::BTreeMap;
use wasmparser::{FuncType, Parser, Payload};

pub fn minimum(text: &str) -> Result<Option<u8>> {
    let mut value = None;
    if text.contains("@coverage") {
        for t in lex(text)? {
            if t.kind != TokenKind::LineComment {
                continue;
            }
            let raw = t.src(text)[2..].trim();
            let Some(rest) = raw.strip_prefix("@coverage") else {
                continue;
            };
            let span = Span::at(text, t.offset, raw.len());
            ensure!(
                text[..t.offset]
                    .rsplit('\n')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .is_empty(),
                "{span}: coverage requires a standalone comment"
            );
            ensure!(value.is_none(), "{span}: duplicate coverage minimum");
            let parts = rest.split_whitespace().collect::<Vec<_>>();
            let ["lines", ">=", percent] = parts.as_slice() else {
                bail!("{span}: expected @coverage lines >= N%")
            };
            let n = percent
                .strip_suffix('%')
                .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|s| s.parse::<u8>().ok())
                .filter(|n| *n <= 100)
                .with_context(|| format!("{span}: invalid coverage minimum"))?;
            value = Some(n);
        }
    }
    Ok(value)
}

fn signature(func: &Form<'_>) -> Result<FuncType> {
    let mut wat = String::from("(module (type (func");
    for item in &func.children[2..] {
        if contract::annotation(item.head()) {
            continue;
        }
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

pub struct External {
    pub rules: contract::Rules,
    pub tests: Vec<Case>,
    pub functions: BTreeMap<String, FuncType>,
}

pub(super) fn declarations(text: &str) -> Result<[Form<'_>; 2]> {
    let mut tokens = lex(text)?.into_iter().filter(|t| {
        !matches!(
            t.kind,
            TokenKind::Whitespace | TokenKind::LineComment | TokenKind::BlockComment
        )
    });
    let mut forms = Vec::new();
    while let Some(first) = tokens.next() {
        forms.push(Form::parse(text, &mut tokens, first, 0)?);
    }
    let Ok([interface, suite]) = <[Form; 2]>::try_from(forms) else {
        bail!("expected an interface and test-suite")
    };
    ensure!(
        interface.head() == "interface"
            && !interface.identifier().is_empty()
            && suite.head() == "test-suite"
            && !suite.identifier().is_empty(),
        "invalid test-suite declaration"
    );
    let target = suite.children.get(2).context("missing suite target")?;
    ensure!(
        target.head() == "target"
            && target.children.len() == 2
            && target.identifier() == interface.identifier(),
        "unresolved suite interface"
    );
    Ok([interface, suite])
}

pub fn external(text: &str, file: &str) -> Result<External> {
    let [interface, suite] = declarations(text)?;
    let mut functions = BTreeMap::new();
    let mut rules = contract::Rules::new();
    for func in &interface.children[2..] {
        ensure!(
            func.head() == "func" && !func.identifier().is_empty(),
            "expected named function"
        );
        if let Some(rule) = contract::parse(text, func)? {
            rules.insert(func.identifier()[1..].into(), rule);
        }
        ensure!(
            functions
                .insert(func.identifier()[1..].to_string(), signature(func)?)
                .is_none(),
            "duplicate interface function"
        );
    }
    let mut tests = vec![];
    let mut counts = BTreeMap::new();
    for entry in &suite.children[3..] {
        let span = entry.span(text);
        ensure!(
            entry.head() == "test" && !entry.identifier().is_empty(),
            "{span}: expected a named test target"
        );
        let name = &entry.identifier()[1..];
        let ty = functions
            .get(name)
            .with_context(|| format!("{span}: unknown interface member {name}"))?;
        let ordinal = counts.entry(name).or_insert(0);
        let mut case = Case::new(name, *ordinal, ty, entry.inline_from(0, span, 2)?)?;
        case.file = Some(file.to_owned());
        tests.push(case);
        *ordinal += 1;
    }
    for (name, rule) in &rules {
        crate::suite::generate::apply(name, &functions[name], rule, &mut tests)?;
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

pub fn is_suite(text: &str) -> Result<bool> {
    Ok(text.contains("test-suite")
        && lex(text)?
            .iter()
            .find(|t| t.kind == TokenKind::Keyword)
            .is_some_and(|t| t.src(text) == "interface"))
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
    for root in &roots {
        for (index, member) in root.children.iter().enumerate() {
            if member.head() == "test" {
                tests.push(serde_json::json!([root.identifier(), member.text]));
            }
            if member.head() != "func" {
                continue;
            }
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
                    _ => {}
                }
            }
        }
    }
    Ok(serde_json::json!({"coverage":minimum(text)?,"tests":tests,"contracts":contracts}))
}
