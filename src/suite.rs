pub(crate) mod artifact;
pub mod command;
pub mod generate;
pub(crate) const DEFAULT_CASE_LIMIT: u64 = 1024;

// The compiler grant and the Wasm export vector length are unsigned i32.
pub fn case_limit() -> Result<usize> {
    let n = crate::host::allowance("WATT_TEST_CASES", DEFAULT_CASE_LIMIT)?;
    ensure!(
        n <= u32::MAX as u64,
        "WATT_TEST_CASES exceeds the unsigned 32-bit case count"
    );
    Ok(n as usize)
}

pub fn check_count(count: usize) -> Result<()> {
    let limit = case_limit()?;
    ensure!(
        count <= limit,
        "test limit exceeded: {count} cases (limit {limit}, WATT_TEST_CASES)"
    );
    Ok(())
}

pub const MAX_NAME: usize = 512;
use crate::source::{
    contract::{Expression, GeneratorSettings, Rule, Rules},
    effects,
};
use crate::source::{Inline, Span};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use wasm_encoder::{
    CodeSection, EntityType, ExportKind, ExportSection, Function, FunctionSection, ImportSection,
    Instruction, Module, TypeSection, ValType,
};
use wasmparser::FuncType;
use wast::parser::{parse, ParseBuffer};

#[derive(Serialize, Deserialize, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "lowercase")]
enum Scalar {
    I32,
    I64,
    F32,
    F64,
}

impl Scalar {
    fn from_type(ty: &wasmparser::ValType) -> Result<Self> {
        match ty {
            wasmparser::ValType::I32 => Ok(Self::I32),
            wasmparser::ValType::I64 => Ok(Self::I64),
            wasmparser::ValType::F32 => Ok(Self::F32),
            wasmparser::ValType::F64 => Ok(Self::F64),
            _ => bail!("tests require numeric types, found {ty}"),
        }
    }

    fn wasm(self) -> ValType {
        match self {
            Self::I32 => ValType::I32,
            Self::I64 => ValType::I64,
            Self::F32 => ValType::F32,
            Self::F64 => ValType::F64,
        }
    }

    fn literal(self, value: &str) -> Result<i64> {
        let buf = ParseBuffer::new(value)?;
        Ok(match self {
            Self::I32 => i64::from(parse::<i32>(&buf)?),
            Self::I64 => parse::<i64>(&buf)?,
            Self::F32 => i64::from(parse::<wast::token::F32>(&buf)?.bits),
            Self::F64 => parse::<wast::token::F64>(&buf)?.bits as i64,
        })
    }

    fn constant(self, value: i64) -> Instruction<'static> {
        match self {
            Self::I32 => Instruction::I32Const(value as i32),
            Self::I64 => Instruction::I64Const(value),
            Self::F32 => Instruction::F32Const(f32::from_bits(value as u32)),
            Self::F64 => Instruction::F64Const(f64::from_bits(value as u64)),
        }
    }
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Case {
    // The guest ABI uses positional export names. Stable IDs are the
    // identity used for review and matching across revisions.
    #[serde(default)]
    pub(crate) export: String,
    pub(crate) id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) trap: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) generated: Option<Sample>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    predicate: Option<Expression>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) file: Option<String>,
    pub(crate) span: Span,
    pub(crate) target: String,
    params: Vec<Scalar>,
    result: Scalar,
    pub(crate) args: Vec<i64>,
    expect: Option<i64>,
}

impl Case {
    pub fn new(name: &str, ordinal: usize, ty: &FuncType, test: Inline) -> Result<Self> {
        Self::new_with_location(name, ordinal, ty, test, Span::clone)
    }

    pub(crate) fn new_with_location(
        name: &str,
        ordinal: usize,
        ty: &FuncType,
        test: Inline,
        display: impl Fn(&Span) -> Span,
    ) -> Result<Self> {
        let span = test.span;
        let location = || display(&span);
        ensure!(
            ty.results().len() == 1,
            "{}: tests require exactly one result",
            location(),
        );
        ensure!(
            ty.params().len() == test.args.len(),
            "{}: expected {} arguments",
            location(),
            ty.params().len()
        );
        let params = ty
            .params()
            .iter()
            .map(Scalar::from_type)
            .collect::<Result<Vec<_>>>()
            .with_context(|| location().to_string())?;
        let result = Scalar::from_type(&ty.results()[0]).with_context(|| location().to_string())?;
        let args = params
            .iter()
            .zip(&test.args)
            .map(|(ty, arg)| ty.literal(arg))
            .collect::<Result<Vec<_>>>()
            .with_context(|| format!("{}: invalid argument", location()))?;
        let expect = if let Some(trap) = &test.trap {
            expected_trap(trap).with_context(|| location().to_string())?;
            None
        } else {
            Some(
                result
                    .literal(&test.expect)
                    .with_context(|| format!("{}: invalid expectation", location()))?,
            )
        };
        // Reserve '#' for ordinals and '@' for explicit labels.
        let mut export = format!(
            "test_{}",
            name.replace('%', "%25")
                .replace('#', "%23")
                .replace('@', "%40")
        );
        let id = if let Some(label) = test.label {
            let explicit = format!(
                "{}@{}",
                export,
                label.replace('%', "%25").replace('@', "%40")
            );
            export = explicit.clone();
            explicit
        } else {
            if ordinal > 0 {
                export.push_str(&format!("#{}", ordinal + 1));
            }
            automatic_id(name, &args)
        };
        Ok(Self {
            export,
            id,
            trap: test.trap,
            generated: None,
            predicate: None,
            file: None,
            span,
            target: name.into(),
            params,
            result,
            args,
            expect,
        })
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Sample {
    pub seed: u64,
    pub index: u32,
    pub version: u32,
    pub property: String,
}

pub fn expected_trap(name: &str) -> Result<wasmtime::Trap> {
    use wasmtime::Trap;
    Ok(match name {
        "integer-divide-by-zero" => Trap::IntegerDivisionByZero,
        "integer-overflow" => Trap::IntegerOverflow,
        "invalid-conversion" => Trap::BadConversionToInteger,
        "out-of-bounds" => Trap::MemoryOutOfBounds,
        "unreachable" => Trap::UnreachableCodeReached,
        _ => bail!(
            "unsupported expected trap {}",
            crate::output::single_line(name)
        ),
    })
}

fn automatic_id(name: &str, args: &[i64]) -> String {
    let mut hash = Sha256::new();
    hash.update((name.len() as u64).to_le_bytes());
    hash.update(name.as_bytes());
    for value in args {
        hash.update(value.to_le_bytes());
    }
    format!("case_{:x}", hash.finalize())
}

impl Case {
    pub fn failure(
        &self,
        store: &mut wasmtime::Store<crate::host::StoreLimits>,
        instance: wasmtime::Instance,
    ) -> Result<serde_json::Value> {
        use wasmtime::Val;
        let function = instance
            .get_func(&mut *store, &self.target)
            .context("missing failed target")?;
        let inputs = self
            .params
            .iter()
            .zip(&self.args)
            .map(|(ty, &value)| match ty {
                Scalar::I32 => Val::I32(value as i32),
                Scalar::I64 => Val::I64(value),
                Scalar::F32 => Val::F32(value as u32),
                Scalar::F64 => Val::F64(value as u64),
            })
            .collect::<Vec<_>>();
        let mut results = [Val::I32(0)];
        function.call(store, &inputs, &mut results)?;
        let actual = match self.result {
            Scalar::I32 => results[0].i32().map(i64::from),
            Scalar::I64 => results[0].i64(),
            Scalar::F32 => results[0].f32().map(f32::to_bits).map(i64::from),
            Scalar::F64 => results[0].f64().map(|value| value.to_bits() as i64),
        }
        .context("unexpected result type")?;
        Ok(serde_json::json!({
            "id":self.id, "target":self.target, "file":self.file, "span":self.span,
            "args":self.args, "expected":self.expect, "trap":self.trap,
            "predicate":self.predicate, "actual":actual, "result":self.result,
        }))
    }

    pub fn compatible(&self, other: &Self) -> bool {
        self.params == other.params && self.result == other.result
    }

    fn matches_signature(&self, ty: &FuncType) -> bool {
        let matches = |types: &[wasmparser::ValType], expected: &[Scalar]| {
            types.len() == expected.len()
                && types
                    .iter()
                    .zip(expected)
                    .all(|(ty, &value)| Scalar::from_type(ty).ok() == Some(value))
        };
        matches(ty.params(), &self.params) && matches(ty.results(), &[self.result])
    }

    pub fn normalize(cases: &mut [Self]) -> Result<()> {
        Self::normalize_with_location(cases, Span::clone)
    }

    pub(crate) fn normalize_with_location(
        cases: &mut [Self],
        display: impl Fn(&Span) -> Span,
    ) -> Result<()> {
        let limit = case_limit()?;
        if let Some(first) = cases.get(limit) {
            bail!(crate::source::expand::Located(
                first.span.start,
                format!(
                    "{}: test limit exceeded: {} cases (limit {limit}, WATT_TEST_CASES)",
                    display(&first.span),
                    cases.len()
                ),
            ));
        }
        Self::normalize_identities(cases, display)
    }

    pub(crate) fn normalize_identities(
        cases: &mut [Self],
        display: impl Fn(&Span) -> Span,
    ) -> Result<()> {
        let mut names = std::collections::BTreeSet::new();
        let mut ids = std::collections::BTreeSet::new();
        for case in cases {
            if case.export.is_empty() {
                // Older reports, including the guest profile, put the ABI
                // export name in id. Migrate once before matching cases.
                case.export = std::mem::take(&mut case.id);
                case.id = automatic_id(&case.target, &case.args);
            }
            let located = |message| {
                crate::source::expand::Located(
                    case.span.start,
                    format!("{}: {message}", display(&case.span)),
                )
            };
            ensure!(
                case.export.len() <= MAX_NAME,
                located("test name too long".to_owned())
            );
            ensure!(
                ids.insert(case.id.clone()),
                located(format!(
                    "duplicate case identity for {}, add distinct test names",
                    crate::output::single_line(&case.target)
                ))
            );
            ensure!(
                names.insert(case.export.clone()),
                located(format!(
                    "duplicate suite export {}",
                    crate::output::single_line(&case.export)
                ))
            );
        }
        Ok(())
    }
}

pub const META: &str = "watt.tests.v1";

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Metadata {
    #[serde(deserialize_with = "unique_policy_map")]
    pub effects: effects::Limits,
    #[serde(deserialize_with = "unique_policy_map")]
    pub traps: BTreeMap<String, String>,
    #[serde(deserialize_with = "unique_policy_map")]
    pub samples: BTreeMap<String, (Sample, Vec<i64>)>,
    pub minimum: Option<u8>,
}

// Binding policy and reported samples cannot depend on which JSON key was read last.
fn unique_policy_map<'de, D, V>(input: D) -> Result<BTreeMap<String, V>, D::Error>
where
    D: serde::Deserializer<'de>,
    V: Deserialize<'de>,
{
    use serde::de::{Error, MapAccess, Visitor};

    struct PolicyMap<V>(std::marker::PhantomData<V>);

    impl<'de, V: Deserialize<'de>> Visitor<'de> for PolicyMap<V> {
        type Value = BTreeMap<String, V>;

        fn expecting(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            out.write_str("a suite policy map with unique names")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut values = BTreeMap::new();
            while let Some((name, value)) = map.next_entry()? {
                if values.insert(name, value).is_some() {
                    return Err(A::Error::custom("duplicate suite metadata key"));
                }
            }
            Ok(values)
        }
    }

    input.deserialize_map(PolicyMap(std::marker::PhantomData))
}

pub fn emit(
    cases: &[Case],
    minimum: Option<u8>,
    interface: &BTreeMap<String, FuncType>,
    rules: &Rules,
) -> Result<Vec<u8>> {
    let mut meta = Metadata {
        effects: effects::limits(rules),
        minimum,
        ..Default::default()
    };
    ensure!(!cases.is_empty(), "no inline tests in entry module");
    let mut types = TypeSection::new();
    types.function([], [ValType::I32]);
    let mut imports = ImportSection::new();
    let mut targets = BTreeMap::new();
    for (name, ty) in interface {
        targets.insert(name, imports.len());
        imports.import("target", name, EntityType::Function(types.len()));
        let numeric = |types: &[wasmparser::ValType]| {
            types
                .iter()
                .map(|t| Scalar::from_type(t).map(Scalar::wasm))
                .collect::<Result<Vec<_>>>()
        };
        types.function(numeric(ty.params())?, numeric(ty.results())?);
    }
    let mut code = CodeSection::new();
    let mut functions = FunctionSection::new();
    let mut exports = ExportSection::new();
    for case in cases {
        let index = *targets.entry(&case.target).or_insert_with(|| {
            let index = imports.len();
            imports.import("target", &case.target, EntityType::Function(types.len()));
            types.function(case.params.iter().map(|t| t.wasm()), [case.result.wasm()]);
            index
        });
        functions.function(0);
        let mut body = if case.predicate.is_some() {
            Function::new([(1, ValType::I32)])
        } else {
            Function::new([])
        };
        for (ty, value) in case.params.iter().zip(&case.args) {
            body.instruction(&ty.constant(*value));
        }
        body.instruction(&Instruction::Call(index));
        if let Some(predicate) = &case.predicate {
            body.instruction(&Instruction::LocalSet(0));
            predicate.emit(&mut body, Some(&case.args))?;
            body.instruction(&Instruction::I32Eqz)
                .instruction(&Instruction::I32Eqz);
        } else if let Some(trap) = &case.trap {
            meta.traps.insert(case.export.clone(), trap.clone());
            body.instruction(&Instruction::Drop)
                .instruction(&Instruction::I32Const(0));
        } else {
            use Instruction::*;
            let expected = case.expect.context("missing literal expectation")?;
            // Compare floats by representation (including the sign of zero).
            // A NaN expectation accepts any payload and either sign.
            match case.result {
                Scalar::I32 | Scalar::I64 => {
                    body.instruction(&case.result.constant(expected))
                        .instruction(&if case.result == Scalar::I32 {
                            I32Eq
                        } else {
                            I64Eq
                        });
                }
                Scalar::F32 => {
                    let bits = expected as u32;
                    body.instruction(&I32ReinterpretF32);
                    if f32::from_bits(bits).is_nan() {
                        body.instruction(&I32Const(i32::MAX))
                            .instruction(&I32And)
                            .instruction(&I32Const(0x7f800000))
                            .instruction(&I32GtU);
                    } else {
                        body.instruction(&I32Const(bits as i32)).instruction(&I32Eq);
                    }
                }
                Scalar::F64 => {
                    let bits = expected;
                    body.instruction(&I64ReinterpretF64);
                    if f64::from_bits(bits as u64).is_nan() {
                        body.instruction(&I64Const(i64::MAX))
                            .instruction(&I64And)
                            .instruction(&I64Const(0x7ff0000000000000))
                            .instruction(&I64GtU);
                    } else {
                        body.instruction(&I64Const(bits)).instruction(&I64Eq);
                    }
                }
            }
        }
        if let Some(sample) = &case.generated {
            meta.samples
                .insert(case.export.clone(), (sample.clone(), case.args.clone()));
        }
        body.instruction(&Instruction::End);
        code.function(&body);
    }
    // Effect promises in a saved suite apply to its target imports.
    // Other implementation exports are unrelated to this suite.
    meta.effects.retain(|name, _| targets.contains_key(name));
    for (i, case) in cases.iter().enumerate() {
        exports.export(&case.export, ExportKind::Func, imports.len() + i as u32);
    }
    let mut module = Module::new();
    module
        .section(&types)
        .section(&imports)
        .section(&functions)
        .section(&exports)
        .section(&code);
    if !meta.effects.is_empty()
        || !meta.traps.is_empty()
        || !meta.samples.is_empty()
        || minimum.is_some()
    {
        module.section(&wasm_encoder::CustomSection {
            name: META.into(),
            data: serde_json::to_vec(&meta)?.into(),
        });
    }
    let bytes = module.finish();
    crate::compiler::validate(&bytes)?;
    Ok(bytes)
}

#[derive(Serialize, Deserialize)]
pub struct Report {
    #[serde(default)]
    contracts: Rules,
    generator: String,
    suite_sha256: String,
    implementation_sha256: String,
    #[serde(default)]
    code_sha256: Option<String>,
    #[serde(default)]
    minimum: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    run: Option<serde_json::Value>,
    #[serde(default)]
    changes: Vec<String>,
    pub(crate) tests: Vec<Case>,
}

impl Report {
    pub fn new(
        tests: Vec<Case>,
        suite: &[u8],
        implementation: &[u8],
        minimum: Option<u8>,
        contracts: Rules,
        code_sha256: Option<String>,
    ) -> Self {
        Self {
            minimum,
            run: None,
            changes: vec![],
            contracts,
            code_sha256,
            generator: concat!("watt-c0/", env!("CARGO_PKG_VERSION")).into(),
            suite_sha256: format!("{:x}", Sha256::digest(suite)),
            implementation_sha256: format!("{:x}", Sha256::digest(implementation)),
            tests,
        }
    }

    pub fn compare(&mut self, mut old: Self) -> Result<()> {
        // Historical cases are metadata. Check their identities, but charge
        // only the cases compiled or run now against WATT_TEST_CASES.
        Case::normalize_identities(&mut old.tests, Span::clone)?;
        let changes = &mut self.changes;
        let binary_changed = self.implementation_sha256 != old.implementation_sha256;
        let code_changed = match (&old.code_sha256, &self.code_sha256) {
            (Some(before), Some(after)) => before != after,
            _ => binary_changed,
        };
        if code_changed {
            changes.push("implementation changed".into());
        } else if binary_changed {
            changes.push("production Wasm changed with unchanged implementation bodies".into());
        }
        if self.suite_sha256 != old.suite_sha256 {
            changes.push("suite changed".into());
        }
        if self.minimum != old.minimum {
            changes.push(format!(
                "coverage minimum changed from {:?} to {:?}",
                old.minimum, self.minimum
            ));
        }
        let old_has_cases = !old.tests.is_empty();
        let has_cases = !self.tests.is_empty();
        // Reports combine suite and implementation rules. Compare when
        // both sides describe the same kinds of source declarations so
        // absent metadata cannot be mistaken for a removed rule.
        if old_has_cases == has_cases && old.code_sha256.is_some() == self.code_sha256.is_some() {
            Self::compare_contracts(&old.contracts, &self.contracts, changes)?;
        }
        if old_has_cases && has_cases {
            Self::compare_cases(&old.tests, &self.tests, changes);
        }
        for change in changes {
            println!("{}", crate::output::single_line(change));
        }
        Ok(())
    }

    fn compare_contracts(before: &Rules, after: &Rules, changes: &mut Vec<String>) -> Result<()> {
        let names = before
            .keys()
            .chain(after.keys())
            .collect::<std::collections::BTreeSet<_>>();
        for name in names {
            let before = before.get(name);
            let after = after.get(name);
            let empty = crate::source::contract::Contract::default();
            if before.map_or(&empty, |r| &r.contract) != after.map_or(&empty, |r| &r.contract) {
                let describe =
                    |rule: Option<&Rule>| serde_json::to_value(rule.map(|r| &r.contract));
                changes.push(format!(
                    "{name}: contract changed from {} to {} (implication unknown)",
                    describe(before)?,
                    describe(after)?
                ));
            }
            fn properties(r: Option<&Rule>) -> impl Iterator<Item = GeneratorSettings<'_>> {
                // Older combined reports may list an identical generator once
                // per source. Compare settings in first-declaration order.
                let mut seen = std::collections::BTreeSet::new();
                r.into_iter()
                    .flat_map(|r| &r.properties)
                    .map(|p| p.settings())
                    .filter(move |&key| seen.insert(key))
            }
            if !properties(before).eq(properties(after)) {
                changes.push(format!("{name}: generator changed"));
            }
        }
        Ok(())
    }

    fn compare_cases(before: &[Case], after: &[Case], changes: &mut Vec<String>) {
        let mut previous: BTreeMap<_, _> = before.iter().map(|c| (&c.id, c)).collect();
        // Reserve every stable identity first. An insertion must not take
        // the positional export of a case that moved later in the suite.
        let mut matched = Vec::with_capacity(after.len());
        let mut unmatched = BTreeMap::new();
        for (index, test) in after.iter().enumerate() {
            let prior = previous.remove(&test.id);
            if prior.is_none() {
                unmatched.insert(&test.export, index);
            }
            matched.push(prior);
        }
        // Both reports have unique exports. Scan the historical cases once
        // for changed inputs and keep removals in their original ID order.
        if !unmatched.is_empty() {
            previous.retain(|_, case| {
                if let Some(index) = unmatched.remove(&case.export) {
                    matched[index] = Some(*case);
                    return false;
                }
                true
            });
        }
        for (test, prior) in after.iter().zip(matched) {
            let export = &test.export;
            if let Some(before) = prior {
                if before.expect != test.expect
                    || before.trap != test.trap
                    || before.predicate != test.predicate
                {
                    let expected = |c: &Case| {
                        c.trap
                            .clone()
                            .or_else(|| c.predicate.as_ref().map(|p| p.text.clone()))
                            .unwrap_or_else(|| c.expect.unwrap_or_default().to_string())
                    };
                    changes.push(format!(
                        "{export}: expectation changed from {} to {}",
                        expected(before),
                        expected(test)
                    ));
                }
                if before.args != test.args {
                    changes.push(format!("{export}: arguments changed"));
                }
                if before.target != test.target || !before.compatible(test) {
                    changes.push(format!("{export}: target ABI changed"));
                }
            } else {
                changes.push(format!("{export}: added"));
            }
        }
        for case in previous.values() {
            changes.push(format!("{}: removed", case.export));
        }
    }
}
