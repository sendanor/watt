//! Cloned mounts share immutable backing and loaded content. A write detaches
//! only its target. Guest paths never become host paths here.
use super::*;
use std::io::{Seek, SeekFrom};
use std::sync::{Arc, OnceLock};

#[derive(Clone)]
pub(super) enum Payload {
    Owned(Arc<Vec<u8>>),
    Local(Arc<Local>),
    Indexed(Arc<indexed::Entry>),
}

pub(super) struct Local {
    root: PathBuf,
    name: String,
    len: usize,
    version: [u8; 32],
    cache: OnceLock<Vec<u8>>,
}

impl Local {
    fn open(&self) -> Result<File> {
        directory::checked_file(&self.root, &self.name)
    }
    fn check(&self, file: &File) -> Result<()> {
        ensure!(
            directory::version(file)? == self.version,
            "disk changed during execution"
        );
        Ok(())
    }
    fn read(&self, offset: usize, buf: &mut [u8]) -> Result<usize> {
        let mut file = self.open()?;
        self.check(&file)?;
        let n = buf.len().min(self.len.saturating_sub(offset));
        file.seek(SeekFrom::Start(offset as u64))?;
        file.read_exact(&mut buf[..n])?;
        #[cfg(test)]
        PAYLOAD_BYTES.set(PAYLOAD_BYTES.get() + n);
        self.check(&file)?;
        Ok(n)
    }
}

impl Payload {
    pub(super) fn local(root: &Path, name: &str, len: usize, version: [u8; 32]) -> Self {
        Self::Local(Arc::new(Local {
            root: root.into(),
            name: name.into(),
            len,
            version,
            cache: OnceLock::new(),
        }))
    }
    pub(super) fn len(&self) -> usize {
        match self {
            Self::Owned(v) => v.len(),
            Self::Local(f) => f.len,
            Self::Indexed(f) => f.len(),
        }
    }
    // Keep metadata hashes distinct from content hashes. A guest may
    // legitimately write the exact bytes of a block digest as file data.
    pub(super) fn version(&self) -> [u8; 33] {
        let (tag, hash) = match self {
            Self::Owned(v) => (0, Sha256::digest(v.as_slice()).into()),
            Self::Local(f) => (1, f.version),
            Self::Indexed(f) => (2, f.version()),
        };
        let mut version = [tag; 33];
        version[1..].copy_from_slice(&hash);
        version
    }
    pub(super) fn bytes(&self) -> Result<&[u8]> {
        match self {
            Self::Owned(v) => Ok(v),
            Self::Indexed(f) => f.bytes(),
            Self::Local(f) => {
                if f.cache.get().is_none() {
                    let mut data = vec![0; f.len];
                    f.read(0, &mut data)?;
                    let _ = f.cache.set(data);
                }
                Ok(f.cache.get().unwrap())
            }
        }
    }
    pub(super) fn read(&self, offset: usize, buf: &mut [u8]) -> Result<usize> {
        if let Self::Indexed(f) = self {
            return f.read(offset, buf);
        }
        if let Self::Local(f) = self {
            if f.cache.get().is_none() {
                return f.read(offset, buf);
            }
        }
        Ok(self.bytes()?.get(offset..).unwrap_or_default().read(buf)?)
    }
    pub(super) fn edit(&mut self) -> Result<&mut Vec<u8>> {
        let Self::Owned(data) = self else {
            // Materialize a lazy entry before exposing a mutable buffer.
            // The owned variant takes the direct path on the next call.
            *self = Self::Owned(Arc::new(self.bytes()?.to_vec()));
            return self.edit();
        };
        Ok(Arc::make_mut(data))
    }
}
