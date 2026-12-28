//! Only the suite reader and the disposable compiler target have a policy
//! role. Production custom sections, even with the same name, are opaque.
use crate::suite::{self, Metadata};
use anyhow::{ensure, Context, Result};
use std::collections::BTreeSet;
use wasmparser::{types::EntityType, Parser, Payload, ValType, Validator};

fn section<'a>(bytes: &'a [u8], role: &str) -> Result<Option<&'a [u8]>> {
    let mut found = None;
    for item in Parser::new(0).parse_all(bytes) {
        if let Payload::CustomSection(custom) = item? {
            if custom.name() == suite::META {
                ensure!(
                    found.replace(custom.data()).is_none(),
                    "ambiguous {} in {role}: duplicate suite metadata",
                    suite::META
                );
            }
        }
    }
    Ok(found)
}

// A saved target can also be a disposable guest artifact with a minimum.
// Never infer that privilege from the name or accept a cached PASS instead.
pub(crate) fn saved_target(bytes: &[u8]) -> Result<()> {
    ensure!(
        section(bytes, "saved target")?.is_none(),
        "ambiguous {} in saved target, required coverage unavailable: provide source",
        suite::META
    );
    Ok(())
}

fn decode(data: &[u8]) -> Result<Metadata> {
    ensure!(
        data.iter().find(|byte| !byte.is_ascii_whitespace()) == Some(&b'{'),
        "expected a policy object"
    );
    let meta: Metadata = serde_json::from_slice(data)
        .map_err(|error| anyhow::anyhow!("{}", crate::output::single_line(&error.to_string())))?;
    ensure!(meta.minimum <= Some(100), "invalid coverage minimum");
    Ok(meta)
}

// The guest's target operation can only supply a coverage threshold.
// Ordinary source implementations get theirs from the source snapshot.
pub(super) fn compiled_minimum(bytes: &[u8]) -> Result<Option<u8>> {
    let Some(data) = section(bytes, "compiler target")? else {
        return Ok(None);
    };
    let meta = decode(data).context("invalid watt.tests.v1 in compiler target")?;
    ensure!(
        meta.minimum.is_some()
            && meta.traps.is_empty()
            && meta.samples.is_empty()
            && meta.effects.is_empty(),
        "ambiguous {} in compiler target",
        suite::META
    );
    Ok(meta.minimum)
}

pub(crate) fn metadata(bytes: &[u8]) -> Result<Metadata> {
    let Some(data) = section(bytes, "test suite")? else {
        return Ok(Metadata::default());
    };
    suite_policy(bytes, data).context("invalid or ambiguous watt.tests.v1 in test suite")
}

fn suite_policy(bytes: &[u8], data: &[u8]) -> Result<Metadata> {
    // Check the requested module's ABI before decoding any of its policy.
    // The test runner still checks each binding against the actual target.
    let types = Validator::new().validate_all(bytes)?;
    let module = types.as_ref();
    let mut imports = BTreeSet::new();
    for (module, name, ty) in module.core_imports().context("expected a core suite")? {
        ensure!(
            module == "target" && matches!(ty, EntityType::Func(_)),
            "expected only target function imports"
        );
        imports.insert(name);
    }
    let mut tests = BTreeSet::new();
    for (name, ty) in module.core_exports().context("expected a core suite")? {
        let EntityType::Func(id) = ty else {
            anyhow::bail!("expected only test function exports");
        };
        let ty = module[id].unwrap_func();
        ensure!(
            name.starts_with("test_") && ty.params().is_empty() && ty.results() == [ValType::I32],
            "expected only test_ exports of type () -> i32"
        );
        tests.insert(name);
    }
    ensure!(!tests.is_empty(), "suite has no tests");
    let meta = decode(data)?;
    for (name, trap) in &meta.traps {
        suite::expected_trap(trap)?;
        ensure!(
            tests.contains(name.as_str()),
            "unknown trap test {}",
            crate::output::single_line(name)
        );
    }
    for name in meta.samples.keys() {
        ensure!(
            tests.contains(name.as_str()),
            "unknown sample test {}",
            crate::output::single_line(name)
        );
    }
    for name in meta.effects.keys() {
        ensure!(
            imports.contains(name.as_str()),
            "unknown effect binding {}",
            crate::output::single_line(name)
        );
    }
    Ok(meta)
}
