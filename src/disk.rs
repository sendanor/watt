//! Single-workspace disk. The guest sees only relative UTF-8 names and bytes.
//! Only the host adapters see native paths.

mod directory;
mod indexed;
mod payload;
use anyhow::{bail, ensure, Context, Result};
use payload::Payload;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

#[cfg(test)]
thread_local! { static PAYLOAD_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }

const MAGIC: &[u8] = b"WATTDISK\x01";
const MAX_FILES: usize = 1024;
pub const MAX_PATH: usize = 512;
const MAX_FILE: usize = 4 << 20;
const MAX_DATA: usize = 16 << 20;
// Counts and individual file lengths are u32 fields in the image.
// Host settings never travel in snapshots, revisions or guest arguments.
#[derive(Clone, Copy)]
struct Quotas {
    files: usize,
    dirs: usize,
    file: usize,
    data: usize,
    image: usize,
}

impl Quotas {
    fn load() -> Result<Self> {
        let field = |key, default| -> Result<usize> {
            let value = crate::host::allowance(key, default as u64)?;
            ensure!(
                value <= u32::MAX as u64,
                "{key} exceeds the u32 disk format"
            );
            Ok(value as usize)
        };
        let files = field("WATT_DISK_FILES", MAX_FILES)?;
        let dirs = field("WATT_DISK_DIRECTORIES", MAX_FILES)?;
        let file = field("WATT_DISK_FILE_BYTES", MAX_FILE)?;
        let data = crate::host::allowance("WATT_DISK_BYTES", MAX_DATA as u64)?;
        // Include all metadata and checksum bytes. Use wide arithmetic
        // before conversion so a huge grant cannot wrap the read bound.
        let overhead = (MAGIC.len() + 12 + 32) as u128
            + files as u128 * (6 + MAX_PATH) as u128
            + dirs as u128 * (2 + MAX_PATH) as u128;
        let image = overhead + data as u128;
        ensure!(
            image < isize::MAX as u128,
            "WATT_DISK_BYTES and disk metadata exceed host address space"
        );
        Ok(Self {
            files,
            dirs,
            file,
            data: data as usize,
            image: image as usize,
        })
    }

    fn check_files(self, count: usize) -> Result<()> {
        ensure!(
            count <= self.files,
            "disk entry limit exceeded: too many files ({count}) (WATT_DISK_FILES limit {})",
            self.files
        );
        Ok(())
    }

    fn check_dirs(self, count: usize) -> Result<()> {
        ensure!(
            count <= self.dirs,
            "too many directories: {count} (WATT_DISK_DIRECTORIES limit {})",
            self.dirs
        );
        Ok(())
    }

    fn check_bytes(self, size: usize, total: usize) -> Result<()> {
        ensure!(
            size <= self.file,
            "disk quota exceeded: {size} bytes (WATT_DISK_FILE_BYTES limit {})",
            self.file
        );
        ensure!(
            total <= self.data,
            "disk quota exceeded: {total} bytes (WATT_DISK_BYTES limit {})",
            self.data
        );
        Ok(())
    }

    fn read_file(self, path: &Path) -> Result<Vec<u8>> {
        let size = usize::try_from(fs::metadata(path)?.len())?;
        self.check_bytes(size, size)?;
        read_limited(path, self.file.min(self.data))
    }
}

#[derive(Clone)]
pub struct Disk {
    quotas: Quotas,
    path: PathBuf,
    original: Option<[u8; 32]>,
    directory: bool,
    indexed: Option<u64>,
    image_version: Option<[u8; 32]>,
    files: BTreeMap<String, Payload>,
    dirs: BTreeSet<String>,
    used: usize,
    dirty: bool,
}

pub fn valid(name: &str) -> bool {
    name.len() <= MAX_PATH
        && !name.contains(['\\', ':'])
        && !name.chars().any(char::is_control)
        && name.split('/').all(|part| !matches!(part, "" | "." | ".."))
}

fn relative(name: &str) -> Result<&str> {
    let path = name.strip_prefix("/home/").unwrap_or(name);
    ensure!(valid(path), "invalid virtual path {name:?}");
    Ok(path)
}

fn read_limited(path: &Path, max: usize) -> Result<Vec<u8>> {
    let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
    read_open_limited(&file, max)
}

fn read_open_limited(file: &File, max: usize) -> Result<Vec<u8>> {
    ensure!(file.metadata()?.is_file(), "expected a regular file");
    let mut bytes = Vec::new();
    file.take(max as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= max, "file exceeds {max} bytes");
    Ok(bytes)
}

fn take<'a>(input: &mut &'a [u8], len: usize) -> Result<&'a [u8]> {
    input.split_off(..len).context("truncated disk image")
}

fn u32_field(input: &mut &[u8]) -> Result<usize> {
    Ok(u32::from_le_bytes(take(input, 4)?.try_into()?) as usize)
}

fn dependency(entry: &str, path: &str) -> Option<String> {
    if path.starts_with('/') || !(path.ends_with(".wat") || path.ends_with(".watt")) {
        return None;
    }
    let mut parts = entry.split('/').collect::<Vec<_>>();
    parts.pop();
    for part in path.split('/') {
        match part {
            "." | "" => (),
            ".." => {
                parts.pop()?;
            }
            leaf => parts.push(leaf),
        }
    }
    let name = parts.join("/");
    valid(&name).then_some(name)
}

pub(crate) fn directory_file_name(path: &str) -> bool {
    directory::allowed(path)
}

impl Disk {
    pub(crate) fn with_current_directory<T>(
        &self,
        run: impl FnOnce(&Path) -> Result<T>,
    ) -> Result<T> {
        directory::with_current_directory(self, run)
    }

    pub(crate) fn new(path: &Path) -> Result<Self> {
        Ok(Self {
            quotas: Quotas::load()?,
            path: path.into(),
            original: None,
            directory: false,
            indexed: None,
            image_version: None,
            files: BTreeMap::new(),
            dirs: BTreeSet::new(),
            used: 0,
            dirty: true,
        })
    }

    pub fn open(path: &Path) -> Result<Self> {
        if path.is_dir() {
            return directory::open(path);
        }
        let mut file = File::open(path).with_context(|| format!("open {}", path.display()))?;
        ensure!(file.metadata()?.is_file(), "expected a regular file");
        let mut magic = [0; 9];
        if file.read_exact(&mut magic).is_ok()
            && &magic == indexed::MAGIC
            && file.metadata()?.len() >= indexed::START
        {
            return indexed::open(path, file);
        }
        Self::from_image(path, &read_limited(path, Quotas::load()?.image)?)
    }

    // Only the parent disk can supply a mount. Never interpret a guest
    // selector as a host path, even if it happens to name a local file.
    pub(crate) fn scoped(&self, root: &str) -> Result<Self> {
        if self.exists(root) {
            return Self::from_image(Path::new(""), self.get(root)?);
        }
        ensure!(
            self.get(&format!("{root}/.watt-disk"))? == directory::MARKER,
            "invalid directory disk marker"
        );
        let base = format!("{root}/files");
        ensure!(self.is_dir(&base), "missing directory disk files");
        self.subtree(&base)
    }

    pub(crate) fn subtree(&self, base: &str) -> Result<Self> {
        ensure!(self.is_dir(base), "directory not found");
        let prefix = format!("{base}/");
        let mut disk = Self::new(Path::new(""))?;
        disk.directory = true;
        for (path, data) in &self.files {
            if let Some(name) = path.strip_prefix(&prefix) {
                disk.attach(name, data.clone())?;
                for (i, _) in name.match_indices('/') {
                    disk.dirs.insert(name[..i].into());
                }
            }
        }
        for path in &self.dirs {
            if let Some(name) = path.strip_prefix(&prefix) {
                disk.dirs.insert(name.into());
            }
        }
        Ok(disk)
    }

    // WASI can create and rewrite files, but cannot unlink or rename.
    // Publish only the final byte changes after all quota checks succeed.
    pub(crate) fn commit_scoped(&mut self, root: &str, child: Self) -> Result<()> {
        if self.exists(root) {
            let bytes = child.encode()?;
            if self.get(root)? != bytes {
                self.insert(root, bytes)?;
            }
        } else {
            self.commit_subtree(&format!("{root}/files"), child)?;
        }
        Ok(())
    }

    pub(crate) fn commit_subtree(&mut self, base: &str, child: Self) -> Result<()> {
        let mut next = self.clone();
        for (name, data) in child.files {
            let target = format!("{base}/{name}");
            if self.files.get(&target).map(Payload::version) != Some(data.version()) {
                // Only edited bytes cross a mount boundary. Never transfer
                // a backing image offset from an independent disk.
                next.insert(&target, data.bytes()?.to_vec())?;
            }
        }
        *self = next;
        Ok(())
    }

    fn from_image(path: &Path, bytes: &[u8]) -> Result<Self> {
        let mut disk = Self::new(path)?;
        let end = bytes
            .len()
            .checked_sub(32)
            .context("truncated disk image")?;
        let (mut input, checksum) = bytes.split_at(end);
        ensure!(
            Sha256::digest(input).as_slice() == checksum,
            "disk checksum mismatch"
        );
        disk.original = Some(checksum.try_into()?);
        ensure!(
            take(&mut input, MAGIC.len())? == MAGIC,
            "unsupported disk format"
        );
        let count = u32_field(&mut input)?;
        disk.quotas.check_files(count)?;
        for _ in 0..count {
            let n = u16::from_le_bytes(take(&mut input, 2)?.try_into()?) as usize;
            let size = u32_field(&mut input)?;
            let name = std::str::from_utf8(take(&mut input, n)?)?;
            ensure!(
                disk.files
                    .last_key_value()
                    .is_none_or(|(last, _)| last.as_str() < name),
                "duplicate or unordered disk entry"
            );
            disk.quotas
                .check_bytes(size, disk.used.saturating_add(size))?;
            disk.insert(name, take(&mut input, size)?.to_vec())?;
        }
        // Old images end after the file table. Only explicit directories
        // need extra records. File parents still work without metadata.
        if let Some(tail) = input.strip_prefix(b"DIRS") {
            input = tail;
            let count = u32_field(&mut input)?;
            disk.quotas.check_dirs(count)?;
            for _ in 0..count {
                let n = u16::from_le_bytes(take(&mut input, 2)?.try_into()?) as usize;
                let path = std::str::from_utf8(take(&mut input, n)?)?;
                ensure!(
                    disk.accepts(path)
                        && !disk.exists(path)
                        && !path
                            .match_indices('/')
                            .any(|(i, _)| disk.exists(&path[..i]))
                        && disk.dirs.insert(path.to_owned()),
                    "invalid disk directory"
                );
            }
        }
        ensure!(input.is_empty(), "trailing disk content");
        disk.check_parents()?;
        disk.dirty = false;
        Ok(disk)
    }

    // Use the entire disk as the compare-and-swap boundary. Changing a
    // dependency invalidates a preview even if the entry itself is unchanged.
    pub(crate) fn revision(&self) -> Result<String> {
        // A shell may have unsaved edits. Identify exactly the bytes
        // selected for the request, even before the batch is published.
        let digest = if self.dirty && self.indexed.is_some() {
            indexed::revision(self)
        } else if self.dirty && self.directory {
            directory::revision(self)
        } else if self.dirty {
            *self
                .encode()?
                .last_chunk::<32>()
                .context("missing disk digest")?
        } else {
            self.original.context("unpublished disk")?
        };
        Ok(format!("{:x}", Sha256::digest(digest)))
    }

    pub fn get(&self, name: &str) -> Result<&[u8]> {
        let name = relative(name)?;
        self.files
            .get(name)
            .with_context(|| format!("missing disk file /home/{name}"))?
            .bytes()
    }

    pub(crate) fn read_at(&self, name: &str, offset: usize, buffer: &mut [u8]) -> Result<usize> {
        self.files
            .get(relative(name)?)
            .context("missing open file")?
            .read(offset, buffer)
    }

    pub fn accepts(&self, name: &str) -> bool {
        valid(name) && (!self.directory || directory::allowed(name))
    }

    // A user-built compiler receives source text and its own executable.
    // Keep stale artifacts, unrelated files and publication metadata out.
    pub(crate) fn source_view(&self, prefix: &str) -> Result<Self> {
        let mut copy = Self::new(Path::new(""))?;
        for (name, bytes) in &self.files {
            if name.starts_with(prefix) && (name.ends_with(".watt") || name.ends_with(".wat")) {
                copy.attach(name, bytes.clone())?;
            }
        }
        Ok(copy)
    }

    pub(crate) fn compiler_snapshot(&self, program: &str, prefix: &str) -> Result<Self> {
        let mut copy = self.source_view(prefix)?;
        copy.insert(program, self.get(program)?.to_vec())?;
        Ok(copy)
    }

    pub(crate) fn sources(&self, prefix: &str) -> Vec<String> {
        self.files
            .keys()
            .filter_map(|path| path.strip_prefix(prefix))
            .filter(|file| file.ends_with(".watt") || file.ends_with(".wat"))
            .map(String::from)
            .collect()
    }

    // A flat listing covers only files in this mount, in UTF-8 byte order.
    pub(crate) fn file_names(&self) -> Vec<String> {
        self.files.keys().cloned().collect()
    }

    // Reject malformed source before either frontend can emit partial JSON.
    pub(crate) fn snapshot_sources(&self) -> Result<Vec<(&str, &str)>> {
        let mut files = vec![];
        for (name, data) in &self.files {
            if name.ends_with(".watt") || name.ends_with(".wat") {
                files.push((name.as_str(), std::str::from_utf8(data.bytes()?)?));
            }
        }
        Ok(files)
    }

    // Project dependencies use virtual paths only. The compiler remains
    // responsible for diagnostics on missing, escaping or malformed imports.
    fn select_sources(&self, roots: &[String], project: bool) -> Result<BTreeMap<String, &str>> {
        let mut files = BTreeMap::new();
        let mut pending = roots.to_vec();
        while let Some(name) = pending.pop() {
            ensure!(
                valid(&name) && (name.ends_with(".watt") || name.ends_with(".wat")),
                "invalid source selection"
            );
            if files.contains_key(&name) || !self.exists(&name) {
                continue;
            }
            let text = std::str::from_utf8(self.get(&name)?)?;
            if project {
                if let Ok((imports, _)) = crate::source::dependencies(text) {
                    for path in imports {
                        if let Some(dep) = dependency(&name, &path) {
                            pending.push(dep);
                        }
                    }
                }
            }
            files.insert(name, text);
        }
        Ok(files)
    }

    pub fn entries(&self, dir: &str) -> Vec<String> {
        let prefix = if dir.is_empty() {
            String::new()
        } else {
            format!("{dir}/")
        };
        let mut names = BTreeSet::new();
        for (file, is_dir) in self
            .files
            .keys()
            .map(|n| (n, false))
            .chain(self.dirs.iter().map(|n| (n, true)))
        {
            if let Some(rest) = file.strip_prefix(&prefix) {
                if let Some((child, _)) = rest.split_once('/') {
                    names.insert(format!("{child}/"));
                } else if is_dir {
                    names.insert(format!("{rest}/"));
                } else {
                    names.insert(rest.to_string());
                }
            }
        }
        names.into_iter().collect()
    }

    pub fn is_dir(&self, path: &str) -> bool {
        path.is_empty() || self.dirs.contains(path) || self.has_children(path)
    }

    fn has_children(&self, path: &str) -> bool {
        let prefix = format!("{path}/");
        self.files
            .range(prefix.clone()..)
            .next()
            .is_some_and(|(key, _)| key.starts_with(&prefix))
            || self
                .dirs
                .range(prefix.clone()..)
                .next()
                .is_some_and(|key| key.starts_with(&prefix))
    }

    // A guest may propose a tree but may only publish the directory marker
    // and exact copies of the requested files. Never grant Git control files.
    pub(crate) fn import_tree(
        &mut self,
        root: &str,
        sources: &[String],
        staged: &Self,
    ) -> Result<()> {
        let marker = format!("{root}/.watt-disk");
        ensure!(
            staged.get(&marker)? == directory::MARKER,
            "invalid directory disk marker"
        );
        let base = format!("{root}/files");
        let mut next = self.clone();
        next.directory_change(root, true)?;
        next.directory_change(&base, true)?;
        next.insert(&marker, directory::MARKER.to_vec())?;
        for source in sources {
            let leaf = source.rsplit('/').next().unwrap_or_default();
            let target = format!("{base}/{leaf}");
            ensure!(
                directory::allowed(leaf) && !next.exists(&target),
                "invalid directory disk entry"
            );
            let data = staged.get(&target)?;
            ensure!(
                data == self.get(source)?,
                "directory copy changed the source bytes"
            );
            next.insert(&target, data.to_vec())?;
        }
        *self = next;
        Ok(())
    }

    // A file can introduce many parents in one operation. Check the
    // resulting tree before committing, including implicit image paths.
    fn check_parents(&self) -> Result<()> {
        let mut dirs: BTreeSet<_> = self.dirs.iter().map(String::as_str).collect();
        for path in self.files.keys().chain(self.dirs.iter()) {
            for (end, _) in path.match_indices('/') {
                ensure!(!self.exists(&path[..end]), "file blocks directory");
                dirs.insert(&path[..end]);
                self.quotas.check_dirs(dirs.len())?;
            }
        }
        Ok(())
    }

    pub fn directory_change(&mut self, path: &str, create: bool) -> Result<()> {
        ensure!(
            self.accepts(path) && !self.exists(path),
            "invalid directory path"
        );
        if create {
            ensure!(!self.is_dir(path), "directory already exists");
            self.quotas.check_dirs(self.dirs.len() + 1)?;
            self.dirs.insert(path.into());
        } else {
            ensure!(
                !self.has_children(path) && self.dirs.remove(path),
                "directory missing or not empty"
            );
        }
        self.dirty = true;
        Ok(())
    }

    pub fn exists(&self, name: &str) -> bool {
        self.files.contains_key(name)
    }

    // A file cannot hide a directory or have a file as an ancestor.
    pub fn conflicts(&self, name: &str) -> bool {
        self.is_dir(name)
            || name
                .match_indices('/')
                .any(|(i, _)| self.exists(&name[..i]))
    }

    // Bound a streamed replacement before materializing it. The final
    // insert still checks the path, entry count and both byte quotas.
    pub(crate) fn replacement_budget(&self, name: &str) -> usize {
        let retained = self.used - self.files.get(name).map_or(0, Payload::len);
        self.quotas.file.min(self.quotas.data - retained)
    }

    pub fn insert(&mut self, name: &str, data: Vec<u8>) -> Result<()> {
        self.attach(name, Payload::Owned(std::sync::Arc::new(data)))
    }

    fn attach(&mut self, name: &str, data: Payload) -> Result<()> {
        ensure!(
            self.accepts(name) && !self.conflicts(name),
            "invalid or conflicting disk path {name:?}"
        );
        let old = self.files.get(name);
        self.quotas
            .check_files(self.files.len() + usize::from(old.is_none()))?;
        let used = (self.used - old.map_or(0, Payload::len)).saturating_add(data.len());
        self.quotas.check_bytes(data.len(), used)?;
        self.used = used;
        self.files.insert(name.into(), data);
        self.dirty = true;
        Ok(())
    }

    pub fn write(&mut self, name: &str, offset: usize, data: &[u8]) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let bytes = self.files.get_mut(name).context("missing open file")?;
        let end = offset.checked_add(data.len()).context("file too large")?;
        let growth = end.saturating_sub(bytes.len());
        self.quotas
            .check_bytes(end, self.used.saturating_add(growth))?;
        let bytes = bytes.edit()?;
        self.used += growth;
        bytes.resize(bytes.len() + growth, 0);
        bytes[offset..end].copy_from_slice(data);
        self.dirty = true;
        Ok(())
    }

    pub(crate) fn encode(&self) -> Result<Vec<u8>> {
        let mut bytes = Vec::with_capacity(self.used + self.files.len() * 24 + 45);
        bytes.extend(MAGIC);
        bytes.extend((self.files.len() as u32).to_le_bytes());
        for (name, data) in &self.files {
            bytes.extend((name.len() as u16).to_le_bytes());
            bytes.extend((data.len() as u32).to_le_bytes());
            bytes.extend(name.as_bytes());
            bytes.extend(data.bytes()?);
        }
        if !self.dirs.is_empty() {
            bytes.extend(b"DIRS");
            bytes.extend((self.dirs.len() as u32).to_le_bytes());
            for path in &self.dirs {
                bytes.extend((path.len() as u16).to_le_bytes());
                bytes.extend(path.as_bytes());
            }
        }
        bytes.extend(Sha256::digest(&bytes));
        Ok(bytes)
    }

    // A provider call cannot roll back with the shell. Commit its session
    // separately, never carrying unrelated edits from an unfinished batch.
    // Advance the expected digest to exactly what we wrote. A later
    // concurrent writer must still trigger the normal stale-disk check.
    pub(crate) fn checkpoint(&mut self, name: &str, data: &[u8]) -> Result<()> {
        ensure!(
            !self.dirty,
            "save pending disk edits before starting a session"
        );
        self.insert(name, data.to_vec())?;
        if let Some(generation) = self.indexed {
            let (version, committed) = indexed::publish(self, generation)?;
            self.image_version = Some(version);
            self.indexed = Some(committed);
            self.original = Some(indexed::revision(self));
        } else if self.directory {
            directory::publish(self)?;
            self.original = Some(directory::revision(self));
        } else {
            self.clone().publish()?;
            self.original = self.encode()?.last_chunk::<32>().copied();
        }
        self.dirty = false;
        Ok(())
    }

    pub fn publish(self) -> Result<()> {
        if !self.dirty {
            return Ok(());
        }
        self.check_parents()?;
        if let Some(generation) = self.indexed {
            return indexed::publish(&self, generation).map(drop);
        }
        if self.directory {
            return directory::publish(&self);
        }
        let bytes = self.encode()?;
        // One exclusive sibling doubles as the writer lock. Recheck the
        // snapshot while holding it so a slow command cannot lose an update.
        let mut temp = self.path.as_os_str().to_owned();
        temp.push(".writing");
        let temp = PathBuf::from(temp);
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(&temp)
            .with_context(|| format!("cannot reserve {}", temp.display()))?;
        let result = (|| -> Result<()> {
            let old = self.path.symlink_metadata();
            if let Some(expected) = self.original {
                ensure!(old?.is_file(), "expected a regular disk image");
                let current = read_limited(&self.path, self.quotas.image)?;
                ensure!(
                    current.len() >= 32
                        && Sha256::digest(&current[..current.len() - 32]).as_slice() == expected
                        && current.ends_with(&expected),
                    "disk changed during execution"
                );
                if current == bytes {
                    drop(file);
                    fs::remove_file(&temp)?;
                    return Ok(());
                }
            } else {
                ensure!(
                    matches!(old, Err(e) if e.kind()==io::ErrorKind::NotFound),
                    "disk already exists"
                );
            }
            file.write_all(&bytes)?;
            file.sync_all()?;
            drop(file);
            fs::rename(&temp, &self.path)?;
            Ok(())
        })();
        // Never unlink the path after a successful rename. A different writer
        // may already have reserved the same name.
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        result
    }
}

// Disk administration still relies on the host. See BACKLOG.md WATT-035.
pub fn cli(args: &[String]) -> Result<()> {
    match args {
        [op, source, dest] if op == "migrate" => {
            let from = Disk::open(Path::new(source))?;
            let mut disk = Disk::new(Path::new(dest))?;
            disk.indexed = Some(0);
            for name in from.files.keys() {
                disk.insert(name, from.get(name)?.to_vec())?;
            }
            disk.dirs = from.dirs.clone();
            disk.publish()
        }
        [op, rest @ ..] if op == "create" => {
            let directory = rest.first().is_some_and(|s| s == "--dir");
            let indexed = rest.first().is_some_and(|s| s == "--indexed");
            let (path, files) = rest[usize::from(directory || indexed)..]
                .split_first()
                .context("missing disk path")?;
            ensure!(!path.starts_with("--"), "unknown disk option {path}");
            let mut disk = Disk::new(Path::new(path))?;
            disk.directory = directory;
            disk.indexed = indexed.then_some(0);
            for file in files {
                let name = Path::new(file)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .context("missing file name")?;
                ensure!(!disk.exists(name), "duplicate disk file {name:?}");
                disk.insert(name, disk.quotas.read_file(Path::new(file))?)?;
            }
            disk.publish()
        }
        [op, path, mode, roots @ ..] if op == "snapshot" => {
            let disk = Disk::open(Path::new(path))?;
            let revision = disk.revision()?;
            let result = match mode.as_str() {
                "--paths" if roots.is_empty() => {
                    serde_json::json!({"revision":revision,"paths":disk.sources("")})
                }
                "--preview" if roots.len() == 2 => {
                    let text = String::from_utf8(disk.quotas.read_file(Path::new(&roots[1]))?)?;
                    let mut files = disk.select_sources(&roots[..1], false)?;
                    if let Ok((imports, _)) = crate::source::dependencies(&text) {
                        let names = imports
                            .iter()
                            .filter_map(|path| dependency(&roots[0], path))
                            .collect::<Vec<_>>();
                        files.extend(disk.select_sources(&names, true)?);
                    }
                    let files = files.into_iter().collect::<Vec<_>>();
                    serde_json::json!({"revision":revision,"files":files})
                }
                "--select" | "--project" if !roots.is_empty() => {
                    let files = disk
                        .select_sources(roots, mode == "--project")?
                        .into_iter()
                        .collect::<Vec<_>>();
                    serde_json::json!({"revision":revision,"files":files})
                }
                _ => bail!("expected --paths, --select SOURCE... or --project SOURCE..."),
            };
            serde_json::to_writer(crate::output::Stdout, &result).context("write disk snapshot")
        }
        [op, path] if op == "snapshot" => {
            let disk = Disk::open(Path::new(path))?;
            let files = disk.snapshot_sources()?;
            let snapshot = serde_json::json!({"revision": disk.revision()?, "files":files});
            serde_json::to_writer(crate::output::Stdout, &snapshot).context("write disk snapshot")
        }
        [op, path, name, file, options @ ..] if op == "put" => {
            ensure!(!file.starts_with("--"), "missing host file before {file}");
            let mut disk = Disk::open(Path::new(path))?;
            let mut preview = false;
            let mut revision = None;
            let mut args = options.iter();
            while let Some(flag) = args.next() {
                match flag.as_str() {
                    "--dry-run" if !preview => preview = true,
                    "--revision" if revision.is_none() => {
                        revision = Some(args.next().context("expected --revision SHA256")?);
                    }
                    _ => bail!("expected --revision SHA256 or --dry-run"),
                }
            }
            let current = disk.revision()?;
            ensure!(
                revision.is_none_or(|r| *r == current),
                "stale or invalid disk revision"
            );
            let name = relative(name)?;
            let data = disk.quotas.read_file(Path::new(file))?;
            let old = disk.files.get(name);
            let action = match old {
                None => "Create",
                Some(bytes) if bytes.bytes()? == data => "Unchanged",
                Some(_) => "Replace",
            };
            let before = old.map_or(0, Payload::len);
            let after = data.len();
            disk.insert(name, data)?;
            if preview {
                disk.check_parents()?;
                println!("{action} /home/{name}  {before} -> {after} bytes\nNo changes saved. Recheck with --revision {current}");
                return Ok(());
            }
            disk.publish()
        }
        [op, path, options @ ..] if op == "list" => {
            ensure!(
                options.is_empty() || options == ["--json"],
                "expected watt disk list DISK [--json]"
            );
            let disk = Disk::open(Path::new(path))?;
            let paths = disk.files.keys().map(|name| format!("/home/{name}"));
            if options.is_empty() {
                for path in paths {
                    println!("{path}");
                }
            } else {
                println!("{}", serde_json::to_string(&paths.collect::<Vec<_>>())?);
            }
            Ok(())
        }
        [op, path, name] if op == "cat" => {
            crate::output::Stdout.write_all(Disk::open(Path::new(path))?.get(name)?)?;
            Ok(())
        }
        _ => bail!(
            "expected disk create, migrate, put, list, snapshot or cat (see watt disk --help)"
        ),
    }
}

#[cfg(test)]
#[path = "../tests/unit/disk.rs"]
mod tests;
