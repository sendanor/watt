//! Bind source operands to their actual inline or interface function type.
use super::abi::{NumericType, Signature, Value};
use super::{native, Case, Fixed, Scalar};
use anyhow::{ensure, Context, Result};
use wasmparser::FuncType;

pub(crate) struct Declaration {
    pub(crate) name: String,
    pub(crate) args: Vec<String>,
    pub(crate) expected: Option<Vec<String>>,
    pub(crate) range: Option<[i32; 2]>,
}

// Retain the signature even when no expected results were supplied. A
// missing check and an explicit check for zero results are different.
struct Fixture {
    signature: Signature,
    args: Vec<Value>,
    expected: Option<Vec<Value>>,
}

fn values(clause: &str, types: &[NumericType], words: &[String]) -> Result<Vec<Value>> {
    ensure!(
        types.len() == words.len(),
        "invalid benchmark clause ({clause} ...): expected {} values, got {}",
        types.len(),
        words.len()
    );
    types
        .iter()
        .zip(words)
        .enumerate()
        .map(|(index, (&ty, word))| {
            native::immediate(ty, word)
                .and_then(|literal| ty.literal(literal))
                .with_context(|| {
                    format!(
                        "invalid benchmark clause ({clause} ...): value {} must be {ty:?}",
                        index + 1
                    )
                })
        })
        .collect()
}

impl Declaration {
    fn resolve(&self, ty: &FuncType) -> Result<Fixture> {
        let signature = Signature::from_wasm(ty, true)?;
        let args = values("args", signature.params(), &self.args)?;
        let expected = self
            .expected
            .as_ref()
            .map(|words| values("expect", signature.results(), words))
            .transpose()?;
        ensure!(
            self.range.is_none()
                || (signature.params() == [NumericType::I32]
                    && signature.results() == [NumericType::I32]),
            "benchmark requires (i32) -> i32 for range"
        );
        Ok(Fixture {
            signature,
            args,
            expected,
        })
    }

    pub(crate) fn bind(self, target: &str, ty: &FuncType) -> Result<Case> {
        let fixture = self.resolve(ty)?;
        if let ([Value::I32(input)], [NumericType::I32]) =
            (fixture.args.as_slice(), fixture.signature.results())
        {
            // The checked fixture has exactly one i32 when present.
            let expected = match fixture.expected.as_deref() {
                Some([Value::I32(bits)]) => Some(*bits as i32),
                _ => None,
            };
            return Ok(Case::Scalar(Scalar {
                name: self.name,
                target: target.to_owned(),
                input: *input as i32,
                expected,
                range: self.range.unwrap_or([0, 255]),
            }));
        }
        Ok(Case::Fixed(Fixed {
            target: target.to_owned(),
            name: self.name,
            signature: fixture.signature,
            args: native::bits(&fixture.args),
            expected: fixture.expected.as_deref().map(native::bits),
        }))
    }
}

#[cfg(test)]
#[path = "../../tests/unit/benchmark_values.rs"]
mod tests;
