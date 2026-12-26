//! Local records published atomically under one OS lock per namespace.
use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

const MIN_ENTRY_CHARGE: u64 = 4096;
const HEADER: u64 = 64;
pub(crate) type Key = [u8; 32];

pub(crate) fn field(hash: &mut Sha256, bytes: &[u8]) {
    hash.update((bytes.len() as u64).to_le_bytes());
    hash.update(bytes);
}

pub(crate) struct Cache {
    directory: PathBuf,
    budget: u64,
}

impl Cache {
    pub(crate) fn open(
        base: &Path,
        workspace: &Path,
        budget: u64,
        namespace: &str,
    ) -> Result<Self> {
        let base = base
            .canonicalize()
            .context("open configured cache directory")?;
        let directory = base.join(namespace);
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
            Err(error) => return Err(error).context("create private cache directory"),
        }
        let metadata = directory.symlink_metadata()?;
        ensure!(metadata.is_dir(), "expected a private cache directory");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            ensure!(
                metadata.permissions().mode() & 0o077 == 0,
                "cache directory is accessible to other users"
            );
        }
        Ok(Self { directory, budget })
    }

    fn lock(&self) -> Result<File> {
        let path = self.directory.join("lock");
        let file = match private_file(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                ensure!(path.symlink_metadata()?.is_file(), "invalid cache lock");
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

    pub(crate) fn load(&self, key: &Key) -> Result<Option<Vec<u8>>> {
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
        let mut payload = Vec::new();
        file.take(metadata.len() - HEADER)
            .read_to_end(&mut payload)?;
        if header[..32] != *key || header[32..] != Sha256::digest(&payload)[..] {
            return Ok(None);
        }
        Ok(Some(payload))
    }

    pub(crate) fn store(&self, key: &Key, payload: &[u8]) -> Result<()> {
        let charge = (HEADER + payload.len() as u64).max(MIN_ENTRY_CHARGE);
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
            file.write_all(&Sha256::digest(payload))?;
            file.write_all(payload)?;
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

    pub(crate) fn check_writable(&self, key: &Key) -> Result<()> {
        let _lock = self.lock()?;
        let record = self.path(key);
        let metadata = record.symlink_metadata()?;
        ensure!(
            metadata.is_file() && !metadata.permissions().readonly(),
            "cache record is read-only"
        );
        OpenOptions::new().write(true).open(record)?;
        let probe = self.directory.join("access");
        // A previous process may have stopped between creating and removing
        // this empty probe. A read-only cache must not serve unchecked hits.
        remove_file(&probe)?;
        drop(private_file(&probe).context("check cache write access")?);
        Ok(fs::remove_file(probe)?)
    }

    pub(crate) fn discard(&self, key: &Key) -> Result<()> {
        let _lock = self.lock()?;
        let path = self.path(key);
        match remove_file(&path) {
            Ok(()) => Ok(()),
            #[cfg(unix)]
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                // A directory can be read-only while its private records
                // remain writable. Invalidate the record in place without
                // following a replacement or truncating a hard link.
                use std::os::unix::fs::MetadataExt;
                let before = path.symlink_metadata()?;
                ensure!(
                    before.is_file() && before.nlink() == 1,
                    "cannot invalidate cache record"
                );
                let record = OpenOptions::new().write(true).open(&path)?;
                let opened = record.metadata()?;
                ensure!(
                    opened.nlink() == 1
                        && opened.dev() == before.dev()
                        && opened.ino() == before.ino(),
                    "cache record changed before invalidation"
                );
                record.set_len(0)?;
                record.sync_all()?;
                Ok(())
            }
            Err(error) => Err(error.into()),
        }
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
