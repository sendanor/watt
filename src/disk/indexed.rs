//! Single-file indexed images. Payloads and manifests are immutable once
//! published. Alternate two independently sealed head pages so a torn head
//! write leaves the previous generation readable. Physical reclamation is an
//! explicit export to a fresh image, never part of a small transaction.
use super::*;
use serde::{Deserialize, Serialize};
use std::io::{Seek, SeekFrom};
use std::sync::{Arc, Mutex, OnceLock};

pub(super) const MAGIC: &[u8; 9] = b"WATTDISK\x02";
const PAGE: u64 = 4096;
pub(super) const START: u64 = PAGE * 3;
const BLOCK: usize = 65536;
type Hash = [u8; 32];

#[derive(Clone, Serialize, Deserialize)]
struct Record {
    offset: u64,
    size: u32,
    blocks: Vec<Hash>,
}

#[derive(Serialize, Deserialize)]
struct Index {
    files: Vec<(String, Record)>,
    dirs: Vec<String>,
}

// One verified block per mount bounds resident data even after opening
// many files. Tiny sequential WASI reads share it across descriptors.
struct Reader {
    file: File,
    key: Option<(u64, usize, Hash)>,
    block: Vec<u8>,
}

impl Reader {
    fn verified(&mut self, offset: u64, size: usize, hash: Hash) -> Result<&[u8]> {
        let key = (offset, size, hash);
        if self.key != Some(key) {
            self.key = None;
            self.block.resize(size, 0);
            self.file.seek(SeekFrom::Start(offset))?;
            self.file.read_exact(&mut self.block)?;
            #[cfg(test)]
            PAYLOAD_BYTES.set(PAYLOAD_BYTES.get() + size);
            ensure!(
                Sha256::digest(&self.block).as_slice() == hash,
                "disk block checksum mismatch"
            );
            self.key = Some(key);
        }
        Ok(&self.block)
    }
}

pub(super) struct Entry {
    file: Arc<Mutex<Reader>>,
    record: Record,
    bytes: OnceLock<Vec<u8>>,
}

impl Entry {
    pub(super) fn len(&self) -> usize {
        self.record.size as usize
    }
    pub(super) fn version(&self) -> Hash {
        digest(&self.record.blocks)
    }
    pub(super) fn read(&self, offset: usize, buf: &mut [u8]) -> Result<usize> {
        let count = buf.len().min(self.len().saturating_sub(offset));
        if count == 0 {
            return Ok(0);
        }
        let mut file = self
            .file
            .lock()
            .map_err(|_| anyhow::anyhow!("image unavailable"))?;
        let mut done = 0;
        while done < count {
            let at = offset + done;
            let number = at / BLOCK;
            let start = number * BLOCK;
            let bytes = file.verified(
                self.record.offset + start as u64,
                BLOCK.min(self.len() - start),
                self.record.blocks[number],
            )?;
            let data = &bytes[at - start..];
            let n = data.len().min(count - done);
            buf[done..done + n].copy_from_slice(&data[..n]);
            done += n;
        }
        Ok(done)
    }
    pub(super) fn bytes(&self) -> Result<&[u8]> {
        if self.bytes.get().is_none() {
            let mut data = vec![0; self.len()];
            self.read(0, &mut data)?;
            let _ = self.bytes.set(data);
        }
        Ok(self.bytes.get().unwrap())
    }
}

fn digest(blocks: &[Hash]) -> Hash {
    Sha256::digest(blocks.as_flattened()).into()
}

fn blocks(data: &[u8]) -> Vec<Hash> {
    data.chunks(BLOCK)
        .map(|part| Sha256::digest(part).into())
        .collect()
}

// The revision identifies logical contents, independent of append offsets.
pub(super) fn revision(disk: &Disk) -> Hash {
    let mut hash = Sha256::new();
    hash.update(MAGIC);
    for (name, data) in &disk.files {
        hash.update([1]);
        hash.update(name.as_bytes());
        hash.update([0]);
        hash.update((data.len() as u64).to_le_bytes());
        hash.update(match data {
            Payload::Indexed(entry) => entry.version(),
            Payload::Owned(bytes) => digest(&blocks(bytes)),
            Payload::Local(_) => unreachable!("local files must be imported before publication"),
        });
    }
    for dir in &disk.dirs {
        hash.update([2]);
        hash.update(dir.as_bytes());
        hash.update([0]);
    }
    hash.finalize().into()
}

// A valid header authenticates the manifest length before allocation.
// A damaged committed manifest is an error, never a silent rollback.
fn load(path: &Path, mut file: File) -> Result<Disk> {
    file.rewind()?;
    let mut magic = [0; 9];
    file.read_exact(&mut magic)?;
    ensure!(&magic == MAGIC, "invalid indexed disk format");
    let mut disk = Disk::new(path)?;
    let end = file.metadata()?.len();
    let mut head = None;
    for slot in 1..=2 {
        file.seek(SeekFrom::Start(slot * PAGE))?;
        let mut page = [0u8; 88];
        file.read_exact(&mut page)?;
        if Sha256::digest(&page[..56]).as_slice() != &page[56..] {
            continue;
        }
        let field = |at| u64::from_le_bytes(page[at..at + 8].try_into().unwrap());
        let candidate = (
            field(0),
            field(8),
            field(16),
            <Hash>::try_from(&page[24..56])?,
        );
        if head.is_none_or(|old| candidate > old) {
            head = Some(candidate);
        }
    }
    let (generation, offset, len, sum) = head.context("invalid indexed disk header")?;
    let q = disk.quotas;
    // JSON names can expand by six and digest bytes by four.
    let max = 1024u128
        + (q.files as u128 + q.dirs as u128) * 4096
        + (q.data.div_ceil(BLOCK) as u128) * 160;
    ensure!(
        offset >= START && offset <= end && len <= end - offset && u128::from(len) <= max,
        "invalid disk index bounds"
    );
    let mut data = Vec::new();
    let length = usize::try_from(len)?;
    data.try_reserve_exact(length)
        .context("index exceeds available memory")?;
    data.resize(length, 0);
    file.seek(SeekFrom::Start(offset))?;
    file.read_exact(&mut data)?;
    ensure!(
        Sha256::digest(&data).as_slice() == sum,
        "disk index checksum mismatch"
    );
    let index: Index = serde_json::from_slice(&data)?;
    q.check_files(index.files.len())?;
    q.check_dirs(index.dirs.len())?;
    disk.image_version = Some(image_version(&file, sum)?);
    let file = Arc::new(Mutex::new(Reader {
        file,
        key: None,
        block: Vec::new(),
    }));
    for (name, record) in index.files {
        ensure!(
            !disk.exists(&name)
                && record.offset >= START
                && record.offset <= offset
                && u64::from(record.size) <= offset - record.offset
                && record.blocks.len() == (record.size as usize).div_ceil(BLOCK),
            "invalid disk extent"
        );
        disk.attach(
            &name,
            Payload::Indexed(Arc::new(Entry {
                file: file.clone(),
                record,
                bytes: OnceLock::new(),
            })),
        )?;
    }
    for dir in index.dirs {
        ensure!(
            valid(&dir) && !disk.exists(&dir) && disk.dirs.insert(dir),
            "invalid disk directory"
        );
    }
    disk.check_parents()?;
    disk.indexed = Some(generation);
    disk.original = Some(revision(&disk));
    disk.dirty = false;
    Ok(disk)
}

pub(super) fn open(path: &Path, file: File) -> Result<Disk> {
    file.try_lock_shared().context("indexed disk busy")?;
    let disk = load(path, file.try_clone()?)?;
    file.unlock()?;
    Ok(disk)
}

// Include the exact manifest identity: two independently compacted files
// can have the same logical revision but incompatible payload offsets.
fn image_version(file: &File, sum: Hash) -> Result<Hash> {
    let mut hash = Sha256::new();
    hash.update(sum);
    hash.update(file.metadata()?.len().to_le_bytes());
    #[cfg(unix)]
    hash.update(directory::version(file)?);
    Ok(hash.finalize().into())
}

pub(super) fn publish(disk: &Disk, generation: u64) -> Result<(Hash, u64)> {
    let path = &disk.path;
    let mut options = OpenOptions::new();
    options.read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.create_new(generation == 0).open(path)?;
    file.try_lock().context("indexed disk busy")?;
    let previous = if generation == 0 {
        file.write_all(MAGIC)?;
        file.set_len(START)?;
        None
    } else {
        ensure!(
            path.symlink_metadata()?.is_file(),
            "expected regular disk image"
        );
        let current = load(path, file.try_clone()?)?;
        ensure!(
            current.indexed == Some(generation)
                && current.original == disk.original
                && current.image_version == disk.image_version,
            "disk changed during execution"
        );
        // Compare only after checking the locked generation. A stale
        // writer must fail even when its proposed output is unchanged.
        if current.original == Some(revision(disk)) {
            return Ok((current.image_version.unwrap(), generation));
        }
        Some(current)
    };
    let mut files = Vec::new();
    file.seek(SeekFrom::End(0))?;
    for (name, data) in &disk.files {
        let record = if let Payload::Indexed(entry) = data {
            entry.record.clone()
        } else {
            let bytes = data.bytes()?;
            let record = Record {
                offset: file.stream_position()?,
                size: u32::try_from(bytes.len())?,
                blocks: blocks(bytes),
            };
            // A batch may also contain unchanged compiler outputs.
            // Reuse their immutable extents in the new manifest.
            if let Some(Payload::Indexed(old)) = previous.as_ref().and_then(|d| d.files.get(name)) {
                if old.record.size == record.size && old.record.blocks == record.blocks {
                    files.push((name.clone(), old.record.clone()));
                    continue;
                }
            }
            file.write_all(bytes)?;
            record
        };
        files.push((name.clone(), record));
    }
    let offset = file.stream_position()?;
    let index = serde_json::to_vec(&Index {
        files,
        dirs: disk.dirs.iter().cloned().collect(),
    })?;
    file.write_all(&index)?;
    file.sync_all()?;
    let next = generation
        .checked_add(1)
        .context("disk generation exhausted")?;
    let mut page = Vec::new();
    page.extend(next.to_le_bytes());
    page.extend(offset.to_le_bytes());
    page.extend((index.len() as u64).to_le_bytes());
    let sum = Sha256::digest(&index);
    page.extend(sum);
    page.extend(Sha256::digest(&page));
    file.seek(SeekFrom::Start(PAGE * (1 + generation % 2)))?;
    file.write_all(&page)?;
    file.sync_all()?;
    Ok((image_version(&file, sum.into())?, next))
}

#[cfg(test)]
#[path = "../../tests/unit/indexed.rs"]
mod tests;
