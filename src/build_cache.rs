//! Private, bounded cache for successful native typed builds.
use crate::disk::Disk;
use crate::local_cache::{field, Cache, Key};
use anyhow::{ensure, Result};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

const DIRECTORY: &str = "watt-build-v1";

pub(crate) enum Options {
    Disabled {
        explicit: bool,
    },
    Enabled {
        base: PathBuf,
        budget: u64,
        verify: bool,
    },
}

impl Options {
    pub(crate) fn from_host(no_cache: bool, verify: bool) -> Result<Self> {
        if no_cache {
            return Ok(Self::Disabled { explicit: true });
        }
        let Some(base) = std::env::var_os("WATT_BUILD_CACHE_DIR").filter(|dir| !dir.is_empty())
        else {
            ensure!(!verify, "--verify-cache requires WATT_BUILD_CACHE_DIR");
            return Ok(Self::Disabled { explicit: false });
        };
        let base = PathBuf::from(base);
        ensure!(base.is_absolute(), "WATT_BUILD_CACHE_DIR must be absolute");
        let budget = crate::host::allowance("WATT_BUILD_CACHE_BYTES", 64 << 20)?;
        Ok(Self::Enabled {
            base,
            budget,
            verify,
        })
    }

    pub(crate) fn bypass(&self, reason: &str) {
        if !matches!(self, Self::Disabled { explicit: false }) {
            eprintln!("build cache: bypass ({reason})");
        }
    }

    pub(crate) fn enabled(&self) -> bool {
        matches!(self, Self::Enabled { .. })
    }

    pub(crate) fn record(
        self,
        workspace: &Path,
        key: Key,
        eligible: impl Fn(&[u8]) -> bool,
        compile: impl FnOnce() -> Result<Vec<u8>>,
    ) -> Result<Vec<u8>> {
        let Self::Enabled {
            base,
            budget,
            verify,
        } = self
        else {
            return compile();
        };
        let cache = match Cache::open(&base, workspace, budget, DIRECTORY) {
            Ok(cache) => cache,
            Err(error) => {
                unavailable(&error);
                return compile();
            }
        };
        let previous = match cache
            .load(&key)
            .map(|artifact| artifact.filter(|bytes| eligible(bytes)))
        {
            Ok(Some(bytes)) if !verify => {
                if let Err(error) = cache.check_writable(&key) {
                    unavailable(&error);
                    return compile();
                }
                eprintln!("build cache: hit");
                return Ok(bytes);
            }
            Ok(previous) => previous,
            Err(error) => {
                unavailable(&error);
                return compile();
            }
        };
        if previous.is_none() {
            eprintln!("build cache: miss");
        }

        // Do not hold the file lock while executing the compiler.
        let bytes = compile()?;
        if let Some(previous) = previous {
            if previous == bytes {
                eprintln!("build cache: verified");
                return Ok(bytes);
            }
            // Invalidate the bad entry even if there is no space to repair it.
            match cache.discard(&key) {
                Ok(()) => store_eligible(&cache, &key, &bytes, eligible),
                Err(error) => eprintln!(
                    "build cache: could not discard the invalid entry ({error:#}); use --no-cache and clear the cache before enabling hits"
                ),
            }
            anyhow::bail!("build cache: verification mismatch; rebuilt artifact differs");
        }
        store_eligible(&cache, &key, &bytes, eligible);
        Ok(bytes)
    }
}

fn store_eligible(cache: &Cache, key: &Key, bytes: &[u8], eligible: impl Fn(&[u8]) -> bool) {
    if !eligible(bytes) {
        eprintln!("build cache: bypass (artifact is outside the cache profile)");
    } else if let Err(error) = cache.store(key, bytes) {
        unavailable(&error);
    }
}

fn unavailable(error: &anyhow::Error) {
    eprintln!("build cache: bypass ({error:#})");
}

pub(crate) fn key(
    action: &[u8],
    raw: &str,
    disk: &Disk,
    entry: &str,
    tests: bool,
    compiler: &[u8],
) -> Result<Key> {
    let mut hash = Sha256::new();
    for bytes in [
        DIRECTORY.as_bytes(),
        action,
        // A production hit must belong to this exact target feature set.
        // Runtime permissions are checked separately when loading the bytes.
        &crate::compiler::build_features().bits().to_le_bytes(),
        env!("CARGO_PKG_VERSION").as_bytes(),
        std::env::consts::OS.as_bytes(),
        std::env::consts::ARCH.as_bytes(),
        // Changes to the native adapter can affect validation even when
        // the embedded compiler and package version stay the same.
        include_bytes!("../Cargo.lock").as_slice(),
        include_bytes!("compiler.rs").as_slice(),
        include_bytes!("host.rs").as_slice(),
        include_bytes!("disk.rs").as_slice(),
        include_bytes!("disk_wasi.rs").as_slice(),
        include_bytes!("source.rs").as_slice(),
        include_bytes!("source/expand.rs").as_slice(),
        include_bytes!("source/spec.rs").as_slice(),
        include_bytes!("suite.rs").as_slice(),
        include_bytes!("suite/artifact.rs").as_slice(),
        compiler,
        entry.as_bytes(),
        &[u8::from(tests)],
        raw.as_bytes(),
    ] {
        field(&mut hash, bytes);
    }
    // Paths are normalized virtual paths in byte order. The source bytes
    // also carry the import edges, so no host paths or mtimes enter the key.
    let files = disk.file_names();
    field(&mut hash, &(files.len() as u64).to_le_bytes());
    for name in files {
        field(&mut hash, name.as_bytes());
        field(&mut hash, disk.get(&name)?);
    }
    // Separate grants that can reject the same source. Keep invalid and
    // unset values distinct so only real compilation reports their errors.
    for name in [
        "WATT_COMMAND_FUEL",
        "WATT_COMMAND_TIMEOUT_MS",
        "WATT_COMPILER_FUEL",
        "WATT_COMPILER_TIMEOUT_MS",
        "WATT_MEMORY_BYTES",
        "WATT_TABLE_ELEMENTS",
        "WATT_TEST_CASES",
        "WATT_DISK_FILES",
        "WATT_DISK_DIRECTORIES",
        "WATT_DISK_FILE_BYTES",
        "WATT_DISK_BYTES",
    ] {
        field(&mut hash, name.as_bytes());
        let value = std::env::var_os(name);
        field(&mut hash, &[u8::from(value.is_some())]);
        if let Some(value) = value {
            field(&mut hash, value.as_encoded_bytes());
        }
    }
    Ok(hash.finalize().into())
}
