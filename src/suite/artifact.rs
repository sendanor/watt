//! An atomically cached inline test bundle contains binaries and case metadata.
use super::{emit, Case};
use crate::{compiler, host};
use anyhow::{Context, Result};
use std::collections::BTreeMap;
use wasmparser::{Parser, Payload};

pub(crate) struct CompiledTests {
    suite: Vec<u8>,
    target: Vec<u8>,
    cases: Vec<Case>,
}

impl CompiledTests {
    pub(crate) fn from_build(mut build: compiler::Build) -> Result<Self> {
        Case::normalize(&mut build.tests)?;
        let suite = emit(&build.tests, None, &BTreeMap::new(), &build.rules)?;
        Ok(Self {
            suite,
            target: build.wasm,
            cases: build.tests,
        })
    }

    pub(crate) fn encode(&self) -> Result<Vec<u8>> {
        let cases = serde_json::to_vec(&self.cases)?;
        let mut record = Vec::new();
        for bytes in [&self.suite, &self.target] {
            record.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
            record.extend_from_slice(bytes);
        }
        record.extend_from_slice(&cases);
        Ok(record)
    }

    pub(crate) fn decode(record: &[u8]) -> Result<Self> {
        let (suite, target, cases) = sections(record)?;
        Ok(Self {
            suite: suite.to_vec(),
            target: target.to_vec(),
            cases: serde_json::from_slice(cases)?,
        })
    }

    pub(crate) fn eligible(record: &[u8]) -> bool {
        let Ok((suite, target, cases)) = sections(record) else {
            return false;
        };
        compiler::validate(suite).is_ok()
            && compiler::validate(target).is_ok()
            && import_free(target)
            && serde_json::from_slice::<Vec<Case>>(cases).is_ok()
    }

    pub(crate) fn run(self) -> Result<u8> {
        let result = host::measure(&self.suite, &self.target, None, None, &self.cases)?;
        Ok(u8::from(!result.passed))
    }
}

fn import_free(target: &[u8]) -> bool {
    Parser::new(0).parse_all(target).all(|item| match item {
        Ok(Payload::ImportSection(imports)) => imports.count() == 0,
        Ok(_) => true,
        Err(_) => false,
    })
}

#[test]
fn cached_targets_must_have_a_complete_import_scan() -> Result<()> {
    let mut clean = wat::parse_str("(module (func))")?;
    assert!(import_free(&clean));
    // Losing the final byte must invalidate even an otherwise empty scan.
    clean.pop();
    assert!(!import_free(&clean));
    let linked = wat::parse_str(r#"(module (import "device" "read" (func)))"#)?;
    assert!(!import_free(&linked));
    Ok(())
}

fn sections(record: &[u8]) -> Result<(&[u8], &[u8], &[u8])> {
    let (suite, record) = part(record)?;
    let (target, cases) = part(record)?;
    Ok((suite, target, cases))
}

fn part(record: &[u8]) -> Result<(&[u8], &[u8])> {
    let (length, rest) = record
        .split_first_chunk()
        .context("missing test artifact size")?;
    let size = usize::try_from(u64::from_le_bytes(*length))?;
    rest.split_at_checked(size)
        .context("truncated test artifact")
}
