//! A small, closed expression language for i32 contracts and generators.
//! Compile each expression in isolation. It has no target import, memory
//! or mutable state and can only read the declared inputs and result.
use super::{expand::Located, identifier_key, index, same_identifier, Form, Positions, Span};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use wasm_encoder::{
    reencode::{Reencode, RoundtripReencoder},
    Function, Instruction as I, ValType,
};
use wasmparser::{Operator, Parser, Payload};
use wasmtime::{Func, Instance, Store, Val};

pub type Rules = BTreeMap<String, Rule>;

#[derive(Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Contract {
    pub requires: Option<Expression>,
    pub ensures: Option<Expression>,
    pub effects: Option<BTreeSet<String>>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Rule {
    pub span: Span,
    // Keep diagnostic origins for declarations outside the entry. They are
    // local paths and must not affect saved reports or contract identity.
    #[serde(skip)]
    pub origin: Option<std::path::PathBuf>,
    pub arity: usize,
    pub contract: Contract,
    pub properties: Vec<Property>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Property {
    pub name: String,
    pub seed: u64,
    pub cases: u32,
    pub ranges: Vec<(i32, i32)>,
    pub oracle: Option<Expression>,
    pub span: Span,
}

pub type GeneratorSettings<'a> = (&'a str, u64, u32, &'a [(i32, i32)], Option<&'a Expression>);

impl Property {
    // Two files may declare the same generator at different source offsets.
    pub fn settings(&self) -> GeneratorSettings<'_> {
        (
            &self.name,
            self.seed,
            self.cases,
            &self.ranges,
            self.oracle.as_ref(),
        )
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct Expression {
    pub text: String,
    inputs: usize,
}

fn render(node: &Form<'_>, params: &[String]) -> Result<String> {
    let op = node.head();
    let operands = &node
        .children
        .get(1..)
        .context("expected a folded predicate")?;
    let arg = operands.first().context("missing operand")?;
    if op == "local.get" {
        let index = params
            .iter()
            .position(|p| same_identifier(p, arg.text))
            .or_else(|| index(arg.text))
            .context("unknown contract input")?;
        ensure!(
            index < params.len() && operands.len() == 1,
            "invalid contract input"
        );
        return Ok(format!("(local.get {index})"));
    }
    if op == "i32.const" {
        ensure!(operands.len() == 1, "expected one constant");
        let value = wast::parser::parse::<i32>(&wast::parser::ParseBuffer::new(arg.text)?)?;
        return Ok(format!("(i32.const {value})"));
    }
    ensure!(
        matches!(
            op,
            "i32.eqz"
                | "i32.add"
                | "i32.sub"
                | "i32.mul"
                | "i32.div_s"
                | "i32.div_u"
                | "i32.rem_s"
                | "i32.rem_u"
                | "i32.and"
                | "i32.or"
                | "i32.xor"
                | "i32.eq"
                | "i32.ne"
                | "i32.le_s"
                | "i32.ge_s"
                | "i32.lt_s"
                | "i32.gt_s"
                | "i32.le_u"
                | "i32.ge_u"
                | "i32.lt_u"
                | "i32.gt_u"
        ),
        "unsupported predicate operation {op}"
    );
    let nested = operands
        .iter()
        .map(|n| render(n, params))
        .collect::<Result<Vec<_>>>()?;
    Ok(format!("({op} {})", nested.join(" ")))
}

impl Expression {
    fn parse(node: &Form<'_>, params: &[String]) -> Result<Self> {
        ensure!(node.children.len() == 2, "expected one expression");
        let value = Self {
            text: render(&node.children[1], params)?,
            inputs: params.len(),
        };
        crate::compiler::validate(&value.wasm()?).context("invalid predicate")?;
        Ok(value)
    }

    pub(crate) fn wasm(&self) -> Result<Vec<u8>> {
        let params = "(param i32) ".repeat(self.inputs);
        wat::parse_str(format!(
            "(module (func (export \"eval\") {params} (result i32) {}))",
            self.text
        ))
        .map_err(Into::into)
    }

    pub fn evaluator(&self) -> Result<Evaluator> {
        // Generation and validation often evaluate the same expression.
        // Share compiled code, with separate instances and fuel per evaluator.
        let module = crate::host::pure_module(&self.wasm()?)?;
        let mut store = Store::new(module.engine(), ());
        let instance = Instance::new(&mut store, &module, &[])?;
        let func = instance
            .get_func(&mut store, "eval")
            .context("missing predicate")?;
        Ok(Evaluator { store, func })
    }

    // Wrapper inputs are already locals. In the generated suite only the
    // observed result lives in a local. Substitute literal arguments there.
    pub fn emit(&self, body: &mut Function, args: Option<&[i64]>) -> Result<()> {
        let bytes = self.wasm()?;
        for entry in Parser::new(0).parse_all(&bytes) {
            if let Payload::CodeSectionEntry(code) = entry? {
                for op in code.get_operators_reader()? {
                    let instruction = match (op?, args) {
                        (Operator::End, _) => continue,
                        (Operator::LocalGet { local_index }, Some(values)) => values
                            .get(local_index as usize)
                            .map_or(I::LocalGet(0), |v| I::I32Const(*v as i32)),
                        (op, _) => RoundtripReencoder.instruction(op)?,
                    };
                    body.instruction(&instruction);
                }
            }
        }
        Ok(())
    }

    fn guard(&self, body: &mut Function) -> Result<()> {
        self.emit(body, None)?;
        body.instruction(&I::I32Eqz)
            .instruction(&I::If(wasm_encoder::BlockType::Empty))
            .instruction(&I::Unreachable)
            .instruction(&I::End);
        Ok(())
    }
}

pub struct Evaluator {
    store: Store<()>,
    func: Func,
}

impl Evaluator {
    pub fn call(&mut self, values: &[i64]) -> Result<i32> {
        let params = values
            .iter()
            .map(|v| Val::I32(*v as i32))
            .collect::<Vec<_>>();
        let mut out = [Val::I32(0)];
        self.store.set_fuel(100_000)?;
        self.func
            .call(&mut self.store, &params, &mut out)
            .map_err(anyhow::Error::from)
            .context("predicate trapped")?;
        out[0].i32().context("invalid predicate result")
    }
}

impl Rule {
    pub fn guarded(&self) -> bool {
        self.contract.requires.is_some() || self.contract.ensures.is_some()
    }

    // A wrapper catches early returns as well as fall-through. Its parameter
    // locals retain their entry values even when the implementation mutates its own.
    pub fn wrapper(&self, index: u32) -> Result<Function> {
        let mut body = Function::new([(1, ValType::I32)]);
        if let Some(pre) = &self.contract.requires {
            pre.guard(&mut body)?;
        }
        for i in 0..self.arity {
            body.instruction(&I::LocalGet(i as u32));
        }
        body.instruction(&I::Call(index));
        if let Some(post) = &self.contract.ensures {
            body.instruction(&I::LocalTee(self.arity as u32));
            post.guard(&mut body)?;
        }
        body.instruction(&I::End);
        Ok(body)
    }

    pub fn check_type(
        &self,
        ty: &wasmparser::FuncType,
        display: impl Fn(&Span) -> Span,
    ) -> Result<()> {
        if self.guarded() || !self.properties.is_empty() {
            ensure!(
                ty.params() == vec![wasmparser::ValType::I32; self.arity]
                    && ty.results() == [wasmparser::ValType::I32],
                Located(
                    self.span.start,
                    format!(
                        "{}: executable predicates require explicit i32 parameters and one i32 result",
                        display(&self.span)
                    )
                )
            );
        }
        Ok(())
    }
}

pub(super) fn annotation(head: &str) -> bool {
    matches!(head, "requires" | "ensures" | "effects" | "property")
}

pub(super) fn parse(
    positions: &Positions<'_>,
    func: &Form<'_>,
    display: impl Fn(&Span) -> Span,
) -> Result<Option<Rule>> {
    let mut annotations = func
        .function_header()
        .filter(|n| annotation(n.head()))
        .peekable();
    let Some(first) = annotations.peek() else {
        return Ok(None);
    };
    let mut params = vec![];
    let mut names = BTreeSet::new();
    for group in func.function_header().filter(|n| n.head() == "param") {
        let name = group.identifier();
        if name.is_empty() {
            params.extend(group.children.iter().skip(1).map(|_| String::new()));
        } else {
            let token = &group.children[1];
            let parameter = |message: &str| {
                let span = positions.form_span(token);
                let shown = display(&span);
                Located(
                    span.start,
                    format!("{shown}: {message} near byte {}", shown.start),
                )
            };
            let binding =
                identifier_key(name).with_context(|| parameter("invalid contract parameter"))?;
            ensure!(
                binding != "result",
                parameter("reserved contract name $result")
            );
            ensure!(
                names.insert(binding),
                parameter(&format!("duplicate contract parameter {name}"))
            );
            params.push(name.to_owned());
        }
    }
    let mut rule = Rule {
        span: positions.form_span(first),
        origin: None,
        arity: params.len(),
        contract: Contract::default(),
        properties: vec![],
    };
    let mut post = params.clone();
    post.push("$result".into());
    let c = &mut rule.contract;
    let clause = |item: &Form<'_>, message: &str| {
        let span = positions.form_span(item);
        Located(span.start, format!("{}: {message}", display(&span)))
    };
    for item in annotations {
        match item.head() {
            "requires" if c.requires.is_none() => {
                c.requires = Some(
                    Expression::parse(item, &params)
                        .with_context(|| clause(item, "invalid requires clause"))?,
                );
            }
            "ensures" if c.ensures.is_none() => {
                c.ensures = Some(
                    Expression::parse(item, &post)
                        .with_context(|| clause(item, "invalid ensures clause"))?,
                );
            }
            "effects" if c.effects.is_none() => {
                let mut set = BTreeSet::new();
                for effect in &item.children[1..] {
                    ensure!(
                        matches!(
                            effect.text,
                            "memory.read"
                                | "memory.write"
                                | "global.read"
                                | "global.write"
                                | "table.read"
                                | "table.write"
                                | "indirect"
                        ) || effect.text.strip_prefix("host.").is_some_and(|names| {
                            // Two Wasm import names always have a separator,
                            // even if either name is empty or contains dots.
                            names.contains('.')
                        }),
                        clause(item, &format!("unknown effect {}", effect.text))
                    );
                    ensure!(
                        set.insert(effect.text.to_owned()),
                        clause(item, "duplicate effect")
                    );
                }
                c.effects = Some(set);
            }
            "property" => {
                let property = property(positions, item, &params)
                    .with_context(|| clause(item, "invalid property declaration"))?;
                rule.properties.push(property);
            }
            _ => bail!(clause(item, "duplicate contract clause")),
        }
    }
    Ok(Some(rule))
}

fn property(positions: &Positions<'_>, item: &Form<'_>, params: &[String]) -> Result<Property> {
    let name = identifier_key(item.identifier()).context("expected property name")?;
    let mut seed = None;
    let mut cases = None;
    let mut ranges = vec![];
    let mut oracle = None;
    for clause in &item.children[2..] {
        let arg = clause
            .children
            .get(1)
            .context("empty property clause")?
            .text;
        match (clause.head(), clause.children.len()) {
            ("seed", 2) if seed.is_none() => seed = Some(arg.parse()?),
            ("cases", 2) if cases.is_none() => cases = Some(arg.parse()?),
            ("range", 3) => {
                let lo = arg.parse()?;
                let hi = clause.children[2].text.parse()?;
                ensure!(lo <= hi, "unsatisfiable property range");
                ranges.push((lo, hi));
            }
            ("oracle", 2) if oracle.is_none() => oracle = Some(Expression::parse(clause, params)?),
            _ => bail!("invalid property clause {}", clause.text),
        }
    }
    ensure!(
        ranges.len() == params.len() && !ranges.is_empty(),
        "expected one range per input"
    );
    let cases = cases.context("missing generation count")?;
    ensure!(cases > 0, "invalid generation count");
    crate::suite::check_count(cases as usize)?;
    Ok(Property {
        name: name.into_owned(),
        seed: seed.context("missing seed")?,
        cases,
        ranges,
        oracle,
        span: positions.form_span(item),
    })
}
