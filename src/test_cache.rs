//! Reuse a passing result for a closed, deterministic native test run.
use crate::local_cache::{field, Cache, Key};
use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use wasmparser::{ExternalKind, Operator, Parser, Payload, TypeRef, Validator, WasmFeatures};

const DIRECTORY: &str = "watt-test-v1";
const PASSED: &[u8] = b"pass";

pub(crate) struct Options {
    base: Option<PathBuf>,
    budget: u64,
    verify: bool,
    bypass: bool,
}

impl Options {
    pub(crate) fn from_host(no_cache: bool, verify: bool) -> Result<Self> {
        let base = std::env::var_os("WATT_TEST_CACHE_DIR")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from);
        let budget = if no_cache {
            0
        } else if let Some(base) = &base {
            ensure!(base.is_absolute(), "WATT_TEST_CACHE_DIR must be absolute");
            crate::host::allowance("WATT_TEST_CACHE_BYTES", 4 << 20)?
        } else {
            ensure!(!verify, "--verify-cache requires WATT_TEST_CACHE_DIR");
            0
        };
        Ok(Self {
            base,
            budget,
            verify,
            bypass: no_cache,
        })
    }

    pub(crate) fn bypass(&self, reason: &str) {
        if self.base.is_some() || self.bypass {
            eprintln!("test cache: bypass ({reason})");
        }
    }

    pub(crate) fn directory(&self) -> Option<&Path> {
        self.base.as_deref().filter(|_| !self.bypass)
    }

    pub(crate) fn run(
        &self,
        base: &Path,
        workspace: &Path,
        suite: &[u8],
        target: &[u8],
    ) -> Result<u8> {
        let fresh = || crate::host::test(suite, target).map(|passed| u8::from(!passed));
        let Some(names) = deterministic_suite(suite, target) else {
            self.bypass("suite or target is outside the deterministic profile");
            return fresh();
        };
        let key = key(suite, target);
        let lookup = || -> Result<_> {
            let workspace = workspace.canonicalize().context("open test workspace")?;
            let cache = Cache::open(base, &workspace, self.budget, DIRECTORY)?;
            let hit = cache.load(&key)?.as_deref() == Some(PASSED);
            Ok((cache, hit))
        };
        let (cache, hit) = match lookup() {
            Ok(result) => result,
            Err(error) => {
                eprintln!("test cache: bypass ({error:#})");
                return fresh();
            }
        };
        if hit && !self.verify {
            if let Err(error) = cache.check_writable(&key) {
                eprintln!("test cache: bypass ({error:#})");
                return fresh();
            }
            let metadata = crate::host::metadata(suite)?;
            crate::source::effects::check(target, &metadata.effects)?;
            crate::suite::check_count(names.len())?;
            eprintln!("test cache: hit");
            for name in names {
                crate::host::print_test_result(name, 1);
            }
            return Ok(0);
        }
        if !hit {
            eprintln!("test cache: miss");
        }
        let status = fresh();
        if hit {
            if status.as_ref().is_ok_and(|status| *status == 0) {
                eprintln!("test cache: verified");
            } else {
                match cache.discard(&key) {
                    Ok(()) => eprintln!("test cache: verification mismatch; cached pass discarded"),
                    Err(error) => eprintln!(
                        "test cache: verification mismatch; could not discard cached pass ({error:#}); use --no-cache and clear the cache before enabling hits"
                    ),
                }
            }
        } else if status.as_ref().is_ok_and(|status| *status == 0) {
            if let Err(error) = cache.store(&key, PASSED) {
                eprintln!("test cache: bypass ({error:#})");
            }
        }
        status
    }
}

fn key(suite: &[u8], target: &[u8]) -> Key {
    let mut hash = Sha256::new();
    for bytes in [
        DIRECTORY.as_bytes(),
        env!("CARGO_PKG_VERSION").as_bytes(),
        std::env::consts::OS.as_bytes(),
        std::env::consts::ARCH.as_bytes(),
        include_bytes!("../Cargo.lock").as_slice(),
        include_bytes!("host.rs").as_slice(),
        include_bytes!("host/cache.rs").as_slice(),
        include_bytes!("suite.rs").as_slice(),
        include_bytes!("suite/command.rs").as_slice(),
        include_bytes!("source/effects.rs").as_slice(),
        suite,
        target,
    ] {
        field(&mut hash, bytes);
    }
    for name in [
        "WATT_TEST_FUEL",
        "WATT_MEMORY_BYTES",
        "WATT_TABLE_ELEMENTS",
        "WATT_TEST_CASES",
    ] {
        field(&mut hash, name.as_bytes());
        let value = std::env::var_os(name);
        field(&mut hash, &[u8::from(value.is_some())]);
        if let Some(value) = value {
            field(&mut hash, value.as_encoded_bytes());
        }
    }
    hash.finalize().into()
}

// The runner instantiates a fresh target and suite per case. Local memory
// writes are deterministic, but growth can observe host resource pressure.
// Keep the reuse policy narrower than the compiler profile. Exclude both
// floats and vectors so NaN payload choices cannot change an assertion result.
fn deterministic_suite<'a>(suite: &'a [u8], target: &[u8]) -> Option<Vec<&'a str>> {
    fn inspect<'a>(bytes: &'a [u8], suite: bool, names: &mut Vec<&'a str>) -> Option<()> {
        let features = WasmFeatures::WASM2
            // TODO WATT-068 Never admit an opt-in execution profile to result reuse.
            - WasmFeatures::RELAXED_SIMD
            - WasmFeatures::SIMD
            - WasmFeatures::REFERENCE_TYPES
            - WasmFeatures::FLOATS;
        Validator::new_with_features(features)
            .validate_all(bytes)
            .ok()?;
        for payload in Parser::new(0).parse_all(bytes) {
            match payload.ok()? {
                Payload::ImportSection(imports) => {
                    for import in imports {
                        let import = import.ok()?;
                        if !suite
                            || import.module != "target"
                            || !matches!(import.ty, TypeRef::Func(_))
                        {
                            return None;
                        }
                    }
                }
                Payload::CodeSectionEntry(code) => {
                    for operator in code.get_operators_reader().ok()? {
                        if matches!(
                            operator.ok()?,
                            Operator::MemoryGrow { .. } | Operator::TableGrow { .. }
                        ) {
                            return None;
                        }
                    }
                }
                Payload::ExportSection(exports) if suite => {
                    for export in exports {
                        let export = export.ok()?;
                        if export.kind != ExternalKind::Func
                            || !export.name.starts_with("test_")
                            || export.name.len() > crate::suite::MAX_NAME
                        {
                            return None;
                        }
                        names.push(export.name);
                    }
                }
                _ => {}
            }
        }
        Some(())
    }

    inspect(target, false, &mut Vec::new())?;
    let mut names = Vec::new();
    inspect(suite, true, &mut names)?;
    (!names.is_empty()).then_some(names)
}

#[cfg(test)]
#[path = "../tests/unit/test_cache.rs"]
mod tests;
