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
enum Integer {
    I32,
    I64,
}

impl Integer {
    fn from_type(ty: &wasmparser::ValType) -> Result<Self> {
        match ty {
            wasmparser::ValType::I32 => Ok(Self::I32),
            wasmparser::ValType::I64 => Ok(Self::I64),
            _ => bail!("tests support only i32 and i64, found {ty}"),
        }
    }

    fn wasm(self) -> ValType {
        match self {
            Self::I32 => ValType::I32,
            Self::I64 => ValType::I64,
        }
    }

    fn literal(self, value: &str) -> Result<i64> {
        let buf = ParseBuffer::new(value)?;
        Ok(match self {
            Self::I32 => i64::from(parse::<i32>(&buf)?),
            Self::I64 => parse::<i64>(&buf)?,
        })
    }

    fn constant(self, value: i64) -> Instruction<'static> {
        match self {
            Self::I32 => Instruction::I32Const(value as i32),
            Self::I64 => Instruction::I64Const(value),
        }
    }
}

#[derive(Serialize, Deserialize)]
pub struct Case {
    id: String,
    pub(crate) span: Span,
    target: String,
    params: Vec<Integer>,
    result: Integer,
    args: Vec<i64>,
    expect: i64,
}

impl Case {
    pub fn new(name: &str, ordinal: usize, ty: &FuncType, test: Inline) -> Result<Self> {
        let span = test.span;
        ensure!(
            ty.results().len() == 1,
            "{span}: tests require exactly one result"
        );
        ensure!(
            ty.params().len() == test.args.len(),
            "{span}: expected {} arguments",
            ty.params().len()
        );
        let params = ty
            .params()
            .iter()
            .map(Integer::from_type)
            .collect::<Result<Vec<_>>>()
            .with_context(|| span.to_string())?;
        let result = Integer::from_type(&ty.results()[0]).with_context(|| span.to_string())?;
        let args = params
            .iter()
            .zip(&test.args)
            .map(|(ty, arg)| ty.literal(arg))
            .collect::<Result<Vec<_>>>()
            .with_context(|| format!("{span}: invalid argument"))?;
        let expect = result
            .literal(&test.expect)
            .with_context(|| format!("{span}: invalid expectation"))?;
        // Reserve '#' for the ordinal. Escape it in export names so IDs stay unique.
        let mut id = format!("test_{}", name.replace('%', "%25").replace('#', "%23"));
        if ordinal > 0 {
            id.push_str(&format!("#{}", ordinal + 1));
        }
        Ok(Self {
            id,
            span,
            target: name.into(),
            params,
            result,
            args,
            expect,
        })
    }
}

pub fn emit(cases: &[Case]) -> Result<Vec<u8>> {
    ensure!(!cases.is_empty(), "no inline tests in entry module");
    let mut types = TypeSection::new();
    types.function([], [ValType::I32]);
    let mut imports = ImportSection::new();
    let mut targets = BTreeMap::new();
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
        let mut body = Function::new([]);
        for (ty, value) in case.params.iter().zip(&case.args) {
            body.instruction(&ty.constant(*value));
        }
        body.instruction(&Instruction::Call(index))
            .instruction(&case.result.constant(case.expect))
            .instruction(&match case.result {
                Integer::I32 => Instruction::I32Eq,
                Integer::I64 => Instruction::I64Eq,
            })
            .instruction(&Instruction::End);
        code.function(&body);
    }
    for (i, case) in cases.iter().enumerate() {
        exports.export(&case.id, ExportKind::Func, imports.len() + i as u32);
    }
    let mut module = Module::new();
    module
        .section(&types)
        .section(&imports)
        .section(&functions)
        .section(&exports)
        .section(&code);
    let bytes = module.finish();
    crate::compiler::validate(&bytes)?;
    Ok(bytes)
}

#[derive(Serialize, Deserialize)]
pub struct Report {
    generator: String,
    suite_sha256: String,
    implementation_sha256: String,
    pub(crate) tests: Vec<Case>,
}

impl Report {
    pub fn new(tests: Vec<Case>, suite: &[u8], implementation: &[u8]) -> Self {
        Self {
            generator: concat!("watt-c0/", env!("CARGO_PKG_VERSION")).into(),
            suite_sha256: format!("{:x}", Sha256::digest(suite)),
            implementation_sha256: format!("{:x}", Sha256::digest(implementation)),
            tests,
        }
    }

    pub fn compare(&self, old: &Self) {
        if self.implementation_sha256 != old.implementation_sha256 {
            println!("implementation changed");
        }
        if self.suite_sha256 != old.suite_sha256 {
            println!("suite changed");
        }
        let mut previous: BTreeMap<_, _> = old.tests.iter().map(|t| (&t.id, t)).collect();
        for test in &self.tests {
            let id = &test.id;
            if let Some(before) = previous.remove(id) {
                if before.expect != test.expect {
                    println!(
                        "{id}: expectation changed from {} to {}",
                        before.expect, test.expect
                    );
                }
                if before.args != test.args {
                    println!("{id}: arguments changed");
                }
                if before.target != test.target
                    || before.params != test.params
                    || before.result != test.result
                {
                    println!("{id}: target ABI changed");
                }
            } else {
                println!("{id}: added");
            }
        }
        for id in previous.keys() {
            println!("{id}: removed");
        }
    }
}
