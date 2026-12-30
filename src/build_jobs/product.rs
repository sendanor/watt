//! A completed product owns its immutable payload and the exact manifest
//! row for that payload. Neither is accessible mutably outside this module.
//! Cache validation only on this owned object, never on a name, job ID or
//! pathname. A replacement payload is a new object with a fresh validation.
use super::Artifact;
use anyhow::Result;
use sha2::{Digest, Sha256};
use std::sync::OnceLock;

type Verdict = std::result::Result<(), String>;
#[cfg(not(test))]
type Validation = OnceLock<Verdict>;

// Count actual initializations, including failed validations, inside the
// same OnceLock boundary used for concurrent callers in production.
#[cfg(test)]
#[derive(Default)]
struct Validation {
    value: OnceLock<Verdict>,
    checks: std::sync::atomic::AtomicUsize,
}

#[cfg(test)]
impl Validation {
    fn get_or_init(&self, verify: impl FnOnce() -> Verdict) -> &Verdict {
        self.value.get_or_init(|| {
            self.checks
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            verify()
        })
    }
}

pub(super) struct Product {
    info: Artifact,
    bytes: Box<[u8]>,
    validation: Validation,
}

impl Product {
    pub(super) fn new(name: &'static str, media_type: &'static str, bytes: Vec<u8>) -> Self {
        let info = Artifact {
            name,
            media_type,
            length: bytes.len() as u64,
            sha256: format!("{:x}", Sha256::digest(&bytes)),
        };
        Self::from_manifest(info, bytes)
    }

    pub(super) fn from_manifest(info: Artifact, bytes: Vec<u8>) -> Self {
        Self {
            info,
            bytes: bytes.into_boxed_slice(),
            validation: Validation::default(),
        }
    }

    pub(super) fn info(&self) -> &Artifact {
        &self.info
    }

    /// Check the full digest, length and (for Wasm) build profile once.
    /// A failed validation remains a failure for the lifetime of these exact
    /// immutable bytes. Authorization is checked independently by each caller.
    pub(super) fn verified(&self) -> Result<&[u8]> {
        match self.validation.get_or_init(|| {
            self.info
                .verify_bytes(&self.bytes)
                .map_err(|error| error.to_string())
        }) {
            Ok(()) => Ok(&self.bytes),
            Err(error) => Err(anyhow::anyhow!(error.clone())),
        }
    }

    #[cfg(test)]
    pub(super) fn corrupted_for_test(&self) -> Self {
        let mut bytes = self.bytes.to_vec();
        bytes[0] ^= 1;
        // Construct a distinct unverified object with the original metadata;
        // do not introduce a production mutable-payload accessor.
        Self::from_manifest(self.info.clone(), bytes)
    }

    #[cfg(test)]
    pub(super) fn validation_count(&self) -> usize {
        self.validation
            .checks
            .load(std::sync::atomic::Ordering::Relaxed)
    }
}
