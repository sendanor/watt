//! Private, bounded cache for successful native typed builds.
use crate::disk::Disk;
use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

const DIRECTORY: &str = "watt-build-v1";
const MIN_ENTRY_CHARGE: u64 = 4096;
const HEADER: u64 = 64;
type Key = [u8; 32];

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

    pub(crate) fn build(
        self,
        workspace: &Path,
        key: Key,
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
        let cache = match Cache::open(&base, workspace, budget) {
            Ok(cache) => cache,
            Err(error) => {
                unavailable(&error);
                return compile();
            }
        };
        let previous = match cache.load(&key) {
            Ok(Some(bytes)) if !verify => {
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
            if let Err(error) = cache.store(&key, &bytes) {
                unavailable(&error);
            }
            anyhow::bail!("build cache: verification mismatch; rebuilt artifact differs");
        }
        if let Err(error) = cache.store(&key, &bytes) {
            unavailable(&error);
        }
        Ok(bytes)
    }
}

fn unavailable(error: &anyhow::Error) {
    eprintln!("build cache: bypass ({error:#})");
}

pub(crate) fn key(
    raw: &str,
    disk: &Disk,
    entry: &str,
    tests: bool,
    compiler: &[u8],
) -> Result<Key> {
    let mut hash = Sha256::new();
    for bytes in [
        DIRECTORY.as_bytes(),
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

fn field(hash: &mut Sha256, bytes: &[u8]) {
    hash.update((bytes.len() as u64).to_le_bytes());
    hash.update(bytes);
}

struct Cache {
    directory: PathBuf,
    budget: u64,
}

impl Cache {
    fn open(base: &Path, workspace: &Path, budget: u64) -> Result<Self> {
        let base = base.canonicalize().context("open WATT_BUILD_CACHE_DIR")?;
        let directory = base.join(DIRECTORY);
        ensure!(
            !directory.starts_with(workspace) && !workspace.starts_with(&directory),
            "cache and source workspace directories overlap"
        );
        let mut builder = DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        match builder.create(&directory) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error).context("create build cache directory"),
        }
        let metadata = directory.symlink_metadata()?;
        ensure!(
            metadata.is_dir(),
            "expected a private build cache directory"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            ensure!(
                metadata.permissions().mode() & 0o077 == 0,
                "build cache directory is accessible to other users"
            );
        }
        Ok(Self { directory, budget })
    }

    fn lock(&self) -> Result<File> {
        let path = self.directory.join("lock");
        let file = match private_file(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                ensure!(
                    path.symlink_metadata()?.is_file(),
                    "invalid build cache lock"
                );
                OpenOptions::new().read(true).write(true).open(&path)?
            }
            Err(error) => return Err(error.into()),
        };
        file.lock()?;
        Ok(file)
    }

    fn path(&self, key: &Key) -> PathBuf {
        let key = sha2::digest::Output::<Sha256>::from(*key);
        self.directory.join(format!("{key:x}.entry"))
    }

    fn load(&self, key: &Key) -> Result<Option<Vec<u8>>> {
        let _lock = self.lock()?;
        let path = self.path(key);
        let metadata = match path.symlink_metadata() {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        if !metadata.is_file()
            || metadata.len() < HEADER
            || metadata.len().max(MIN_ENTRY_CHARGE) > self.budget
        {
            return Ok(None);
        }
        let mut file = File::open(path)?;
        let mut header = [0; HEADER as usize];
        file.read_exact(&mut header)?;
        let mut wasm = Vec::new();
        file.take(metadata.len() - HEADER).read_to_end(&mut wasm)?;
        if header[..32] != *key
            || header[32..] != Sha256::digest(&wasm)[..]
            || crate::compiler::validate(&wasm).is_err()
        {
            return Ok(None);
        }
        Ok(Some(wasm))
    }

    fn store(&self, key: &Key, wasm: &[u8]) -> Result<()> {
        let charge = (HEADER + wasm.len() as u64).max(MIN_ENTRY_CHARGE);
        if charge > self.budget {
            return Ok(());
        }
        let _lock = self.lock()?;
        let path = self.path(key);
        let pending = self.directory.join("pending");
        // A crash can leave only this unpublished slot. The OS releases
        // the lock and the next writer reclaims it before making room.
        remove_file(&pending)?;
        self.evict(self.budget - charge)?;
        let result = (|| -> Result<()> {
            let mut file = private_file(&pending)?;
            file.write_all(key)?;
            file.write_all(&Sha256::digest(wasm))?;
            file.write_all(wasm)?;
            file.sync_all()?;
            drop(file);
            fs::rename(&pending, &path)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = remove_file(&pending);
        }
        result
    }

    fn evict(&self, ceiling: u64) -> Result<()> {
        let mut entries = Vec::new();
        let mut total = 0u128;
        for entry in self.directory.read_dir()? {
            let entry = entry?;
            let name = entry.file_name();
            if !name.to_str().is_some_and(entry_name) {
                continue;
            }
            let metadata = entry.path().symlink_metadata()?;
            if !metadata.is_file() {
                continue;
            }
            let size = metadata.len().max(MIN_ENTRY_CHARGE);
            total += u128::from(size);
            entries.push((metadata.modified().ok(), entry.path(), size));
        }
        entries.sort_unstable();
        for (_, path, size) in entries {
            if total <= u128::from(ceiling) {
                break;
            }
            remove_file(&path)?;
            total -= u128::from(size);
        }
        Ok(())
    }
}

fn entry_name(name: &str) -> bool {
    name.strip_suffix(".entry").is_some_and(|key| {
        key.len() == 64
            && key
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

fn private_file(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

fn remove_file(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}
