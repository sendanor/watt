//! A checkout is authoritative. Only an unfinished batch needs a journal.
//! The dedicated root and its parent must be trusted local directories.
//! Never run Git or another external writer during a WATT operation.
use super::{read_limited, Disk, Payload};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::Write;
use std::path::Path;

pub(super) const MARKER: &[u8] = b"WATT files 1\n";
const STAGE: &str = ".watt-stage";

pub(super) fn allowed(name: &str) -> bool {
    name.split('/').all(|part| {
        part.len() <= 255
            && !matches!(
                part.to_ascii_lowercase().as_str(),
                ".git" | ".gitignore" | ".gitmodules" | ".gitattributes"
            )
    })
}

fn regular(path: &Path) -> Result<()> {
    regular_metadata(path, &path.symlink_metadata()?)
}

fn regular_metadata(path: &Path, meta: &fs::Metadata) -> Result<()> {
    ensure!(meta.is_file(), "expected plain file {}", path.display());
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(meta.nlink() == 1, "hard link in disk");
    }
    Ok(())
}

fn directory(path: &Path) -> Result<()> {
    ensure!(
        path.symlink_metadata()?.is_dir(),
        "expected directory {}",
        path.display()
    );
    Ok(())
}

fn write_new(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = File::create_new(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

fn sync(path: &Path) -> Result<()> {
    #[cfg(unix)]
    File::open(path)?.sync_all()?;
    Ok(())
}

fn lock(root: &Path) -> Result<File> {
    directory(root)?;
    let path = root.join(".watt-disk");
    regular(&path)?;
    let mut options = File::options();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Other readers can still contend for the lock. Deny writes and
        // replacement of the marker while its handle is open.
        const FILE_SHARE_READ: u32 = 1;
        options.share_mode(FILE_SHARE_READ);
    }
    let file = options.open(&path)?;
    file.try_lock().context("directory disk busy")?;
    let current = path.symlink_metadata()?;
    regular_metadata(&path, &current)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let held = file.metadata()?;
        ensure!(
            (held.dev(), held.ino()) == (current.dev(), current.ino()),
            "directory disk marker changed"
        );
    }
    // Windows enforces the byte-range lock even against another handle
    // opened by this process. Validate using the handle that owns the lock.
    ensure!(
        super::read_open_limited(&file, MARKER.len())? == MARKER,
        "unknown directory disk format"
    );
    Ok(file)
}

// A descriptor version must also detect same-size writes with restored mtime.
// On hosts without Unix change times keep the full content check.
#[cfg(unix)]
fn stamp(meta: &fs::Metadata) -> [u8; 32] {
    use std::os::unix::fs::MetadataExt;
    let mut h = Sha256::new();
    for field in [
        meta.dev(),
        meta.ino(),
        meta.len(),
        meta.ctime() as u64,
        meta.ctime_nsec() as u64,
        meta.mtime() as u64,
        meta.mtime_nsec() as u64,
    ] {
        h.update(field.to_le_bytes());
    }
    h.finalize().into()
}

pub(super) fn version(file: &File) -> Result<[u8; 32]> {
    #[cfg(unix)]
    return Ok(stamp(&file.metadata()?));
    #[cfg(not(unix))]
    {
        let _ = file;
        anyhow::bail!("unsupported local descriptor")
    }
}

pub(super) fn checked_file(root: &Path, name: &str) -> Result<File> {
    directory(root)?;
    let base = root.join("files");
    directory(&base)?;
    for (end, _) in name.match_indices('/') {
        directory(&base.join(&name[..end]))?;
    }
    let path = base.join(name);
    regular(&path)?;
    File::open(path).map_err(Into::into)
}

fn scan(root: &Path) -> Result<Disk> {
    let mut disk = Disk::new(root)?;
    disk.directory = true;
    let base = root.join("files");
    // Empty directories are absent from Git checkouts.
    if !base.try_exists()? {
        fs::create_dir(&base)?;
    }
    directory(&base)?;
    let mut dirs = vec![base.clone()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir)? {
            let path = entry?.path();
            let name = path
                .strip_prefix(&base)?
                .to_str()
                .context("non-UTF-8 disk path")?;
            #[cfg(windows)]
            let normalized = name.replace('\\', "/");
            #[cfg(windows)]
            let name = normalized.as_str();
            ensure!(disk.accepts(name), "invalid directory disk path {name:?}");
            let meta = path.symlink_metadata()?;
            if meta.is_dir() {
                disk.quotas.check_dirs(disk.dirs.len() + 1)?;
                disk.dirs.insert(name.to_owned());
                dirs.push(path);
            } else {
                regular_metadata(&path, &meta)?;
                #[cfg(unix)]
                {
                    disk.attach(
                        name,
                        Payload::local(root, name, usize::try_from(meta.len())?, stamp(&meta)),
                    )?;
                }
                #[cfg(not(unix))]
                disk.insert(name, disk.quotas.read_file(&path)?)?;
            }
        }
    }
    Ok(disk)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    name: String,
    before: Option<[u8; 32]>,
    after: [u8; 32],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    directory: Option<bool>,
}

fn hash(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

// A staged file has no final inode yet. Bind the preview token to the
// resulting metadata after publication. A missing binding (old checkout,
// external edit or crash) invalidates the preview conservatively.
const BINDING: &str = ".watt-revision";
pub(super) fn revision(disk: &Disk) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(b"WATT directory revision 2");
    let mut dirs = disk.dirs.clone();
    for (name, data) in &disk.files {
        for (i, _) in name.match_indices('/') {
            dirs.insert(name[..i].into());
        }
        h.update([1]);
        h.update(name.as_bytes());
        h.update([0]);
        h.update(data.version());
    }
    for dir in dirs {
        h.update([2]);
        h.update(dir.as_bytes());
        h.update([0]);
    }
    h.finalize().into()
}

// A pending plan commits the batch. Verify the entire set before resuming
// any renames. A missing staged file is valid only at its final digest.
fn recover(disk: &mut Disk) -> Result<()> {
    let root = disk.path.clone();
    let stage = root.join(STAGE);
    if !stage.try_exists()? {
        return Ok(());
    }
    directory(&stage)?;
    let plan = stage.join("pending");
    if plan.try_exists()? {
        regular(&plan)?;
        // A transaction can replace every file and remove and recreate
        // all directories. Escaped paths and two digest arrays fit in
        // 2048 bytes per record, independently of the payload quota.
        let records = disk.quotas.files + 2 * disk.quotas.dirs;
        let changes: Vec<Change> = serde_json::from_slice(&read_limited(
            &plan,
            records.saturating_mul(2048).min(isize::MAX as usize),
        )?)?;
        ensure!(changes.len() <= records, "oversized disk journal");
        let mut names = BTreeSet::new();
        let mut moves = Vec::new();
        let mut folders = Vec::new();
        for (i, change) in changes.iter().enumerate() {
            let name = &change.name;
            ensure!(
                disk.accepts(name) && names.insert(name),
                "invalid disk journal path"
            );
            if let Some(create) = change.directory {
                ensure!(!disk.exists(name), "file at directory path");
                if disk.dirs.contains(name) != create {
                    // A staged file may already imply its parent in memory.
                    if create {
                        disk.quotas.check_dirs(disk.dirs.len() + 1)?;
                        disk.dirs.insert(name.clone());
                    } else {
                        disk.directory_change(name, false)?;
                    }
                    folders.push((root.join("files").join(name), create));
                }
                continue;
            }
            let current = disk
                .files
                .get(name)
                .map(|v| v.bytes().map(hash))
                .transpose()?;
            if current == Some(change.after) {
                continue;
            }
            ensure!(
                current == change.before,
                "file changed during recovery: {name}"
            );
            let from = stage.join(i.to_string());
            regular(&from)?;
            let bytes = disk.quotas.read_file(&from)?;
            ensure!(hash(&bytes) == change.after, "damaged staged file");
            disk.insert(name, bytes)?;
            moves.push((from, root.join("files").join(name)));
        }
        disk.check_parents()?;
        for (path, create) in folders {
            if create {
                fs::create_dir_all(&path)?;
            } else {
                fs::remove_dir(&path)?;
            }
            sync(path.parent().unwrap())?;
        }
        for (from, to) in moves {
            let parent = to.parent().context("missing disk parent")?;
            fs::create_dir_all(parent)?;
            fs::rename(from, &to)?;
            sync(parent)?;
        }
        fs::remove_file(plan)?;
        sync(&stage)?;
    }
    // A preparation without a committed plan was interrupted before publication.
    for entry in fs::read_dir(&stage)? {
        let path = entry?.path();
        regular(&path)?;
        let name = path.file_name().unwrap().to_string_lossy();
        ensure!(
            name == "plan" || name.parse::<usize>().is_ok(),
            "unexpected staging file"
        );
        fs::remove_file(path)?;
    }
    fs::remove_dir(stage)?;
    sync(&root)
}

fn snapshot(root: &Path) -> Result<Disk> {
    let mut disk = scan(root)?;
    recover(&mut disk).context("cannot finish directory disk publication")?;
    if disk.dirty && disk.files.values().any(|f| matches!(f, Payload::Owned(_))) {
        #[cfg(unix)]
        {
            disk = scan(root)?;
        }
    }
    let raw = revision(&disk);
    let mut token = raw;
    let binding = root.join(BINDING);
    if binding.try_exists()? {
        regular(&binding)?;
        let bytes = read_limited(&binding, 64)?;
        if bytes.len() == 64 && bytes[..32] == raw {
            token.copy_from_slice(&bytes[32..]);
        }
    }
    disk.original = Some(token);
    disk.dirty = false;
    Ok(disk)
}

pub(super) fn open(root: &Path) -> Result<Disk> {
    let _lock = lock(root)?;
    snapshot(root)
}

pub(crate) fn with_current_directory<T>(
    disk: &Disk,
    run: impl FnOnce(&Path) -> Result<T>,
) -> Result<T> {
    ensure!(disk.directory, "Git requires a directory disk");
    ensure!(!disk.dirty, "Save pending shell edits before running Git");
    let _lock = lock(&disk.path)?;
    let current = snapshot(&disk.path)?;
    ensure!(
        current.original == disk.original,
        "disk changed during execution"
    );
    run(&disk.path)
}

pub(super) fn publish(disk: &Disk) -> Result<()> {
    let root = &disk.path;
    if disk.original.is_none() {
        fs::create_dir(root).context("directory disk needs a new path")?;
        write_new(
            &root.join(".gitignore"),
            b"/.watt-stage/\n/.watt-revision\n!/files/**\n",
        )?;
        write_new(&root.join(".gitattributes"), b"files/** -text\n")?;
        write_new(&root.join(".watt-disk"), MARKER)?;
    }
    let _lock = lock(root)?;
    let mut current = snapshot(root)?;
    ensure!(
        disk.original.is_none() || current.original == disk.original,
        "disk changed during execution"
    );
    let mut changed: Vec<_> = disk
        .files
        .iter()
        .filter(|(name, bytes)| {
            current.files.get(*name).map(Payload::version) != Some(bytes.version())
        })
        .collect();
    if changed.is_empty() && disk.dirs == current.dirs {
        return Ok(());
    }
    // Shrink files first so even an interrupted batch fits the total quota.
    changed.sort_by_key(|(name, bytes)| {
        bytes
            .len()
            .saturating_sub(current.files.get(*name).map_or(0, Payload::len))
    });
    let stage = root.join(STAGE);
    fs::create_dir(&stage)?;
    let mut changes = Vec::new();
    for (i, (name, data)) in changed.into_iter().enumerate() {
        ensure!(
            !root.join("files").join(name).is_dir(),
            "directory at file path {name}"
        );
        let data = data.bytes()?;
        write_new(&stage.join(i.to_string()), data)?;
        changes.push(Change {
            name: name.clone(),
            before: current
                .files
                .get(name)
                .map(|v| v.bytes().map(hash))
                .transpose()?,
            after: hash(data),
            directory: None,
        });
    }
    // Remove children before parents. Creation uses parent-first order.
    for name in current
        .dirs
        .iter()
        .rev()
        .filter(|n| !disk.dirs.contains(*n))
        .chain(disk.dirs.difference(&current.dirs))
    {
        changes.push(Change {
            name: name.clone(),
            before: None,
            after: [0; 32],
            directory: Some(disk.dirs.contains(name)),
        });
    }
    let plan = stage.join("plan");
    write_new(&plan, &serde_json::to_vec(&changes)?)?;
    fs::rename(plan, stage.join("pending"))?;
    sync(&stage)?;
    sync(root)?;
    let token = revision(disk);
    recover(&mut current).context("publication pending, reopen the directory disk to recover")?;
    #[cfg(unix)]
    for (name, data) in &mut current.files {
        if matches!(data, Payload::Owned(_)) {
            let meta = root.join("files").join(name).symlink_metadata()?;
            *data = Payload::local(root, name, data.len(), stamp(&meta));
        }
    }
    let raw = revision(&current);
    fs::create_dir(&stage)?;
    let temp = stage.join("plan");
    write_new(&temp, &[raw, token].concat())?;
    fs::rename(temp, root.join(BINDING))?;
    fs::remove_dir(stage)?;
    sync(root)
}
