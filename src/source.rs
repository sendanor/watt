//! Recognize WATT forms, leaving WAT grammar and name resolution to wat.
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use wast::lexer::{Lexer, Token, TokenKind};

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
    pub function: u32,
    pub span: Span,
    pub args: Vec<String>,
    pub expect: String,
}

pub struct Source {
    pub wasm: Vec<u8>,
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

    fn span(&self, source: &str) -> Span {
        let before = &source[..self.start];
        Span {
            line: 1 + before.bytes().filter(|&b| b == b'\n').count(),
            column: 1 + before.rsplit('\n').next().unwrap_or("").chars().count(),
            start: self.start,
            end: self.start + self.text.len(),
        }
    }

    fn parse(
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
                let t = tokens.next().context("unclosed parenthesis")?;
                if t.kind == TokenKind::RParen {
                    break &source[start..=t.offset];
                }
                children.push(Self::parse(source, tokens, t, depth + 1)?);
            },
            TokenKind::RParen => bail!("unexpected closing parenthesis at byte {start}"),
            TokenKind::Annotation => bail!("unsupported annotation at byte {start}"),
            _ => first.src(source),
        };
        Ok(Self {
            text,
            start,
            children,
        })
    }

    fn inline(&self, function: u32, span: Span) -> Result<Inline> {
        let [_, args, expect] = self.children.as_slice() else {
            bail!("{span}: expected (test (args ...) (expect integer))");
        };
        ensure!(
            args.head() == "args" && expect.head() == "expect" && expect.children.len() == 2,
            "{span}: expected (test (args ...) (expect integer))"
        );
        Ok(Inline {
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

pub fn parse(source: &str) -> Result<Source> {
    let tokens = Lexer::new(source)
        .iter(0)
        .filter(|t| {
            !matches!(
                t,
                Ok(Token {
                    kind: TokenKind::LineComment | TokenKind::BlockComment | TokenKind::Whitespace,
                    ..
                })
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
    let mut tokens = tokens.into_iter();
    let first = tokens.next().context("empty source")?;
    let module = Form::parse(source, &mut tokens, first, 0)?;
    ensure!(
        module.head() == "module" && tokens.next().is_none(),
        "expected one text (module ...)"
    );

    let mut tests = Vec::new();
    let mut imports = BTreeMap::new();
    let mut function = 0;
    let mut wat = source.as_bytes().to_vec();
    // Blank extensions in place so WAT diagnostics retain original byte offsets.
    for field in &module.children[1..] {
        match field.head() {
            "import-source" | "import" => {
                let is_func = field.children.get(3).is_some_and(|n| n.head() == "func");
                if field.head() == "import-source" {
                    let span = field.span(source);
                    ensure!(is_func, "{span}: import-source supports only functions");
                    imports.insert(function, span);
                    let pos = field.children[0].start;
                    wat[pos + 6..pos + 13].fill(b' ');
                }
                function += u32::from(is_func);
            }
            "func" => {
                for test in field.children.iter().filter(|f| f.head() == "test") {
                    let span = test.span(source);
                    for b in &mut wat[span.start..span.end] {
                        if *b != b'\n' {
                            *b = b' ';
                        }
                    }
                    tests.push(test.inline(function, span)?);
                }
                function += 1;
            }
            _ => {}
        }
    }
    let wasm = wat::parse_str(String::from_utf8(wat)?).context("invalid or unsupported WAT")?;
    Ok(Source {
        wasm,
        imports,
        tests,
    })
}
