//! A checkout is authoritative. Only an unfinished batch needs a journal.
//! The dedicated root and its parent must be trusted local directories.
//! Never run Git or another external writer during a WATT operation.
use super::{read_limited, Disk};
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
    let meta = path.symlink_metadata()?;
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
    let file = File::open(&path)?;
    file.try_lock().context("directory disk busy")?;
    ensure!(
        read_limited(&path, MARKER.len())? == MARKER,
        "unknown directory disk format"
    );
    Ok(file)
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
            ensure!(disk.accepts(name), "invalid directory disk path {name:?}");
            if path.symlink_metadata()?.is_dir() {
                disk.quotas.check_dirs(disk.dirs.len() + 1)?;
                disk.dirs.insert(name.to_owned());
                dirs.push(path);
            } else {
                regular(&path)?;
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

fn revision(disk: &Disk) -> [u8; 32] {
    // Reuse the canonical image digest. The image never goes to disk.
    *disk.encode().last_chunk::<32>().unwrap()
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
            let current = disk.files.get(name).map(|v| hash(v));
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
    disk.original = Some(revision(&disk));
    disk.dirty = false;
    Ok(disk)
}

pub(super) fn open(root: &Path) -> Result<Disk> {
    let _lock = lock(root)?;
    snapshot(root)
}

pub(super) fn publish(disk: &Disk) -> Result<()> {
    let root = &disk.path;
    if disk.original.is_none() {
        fs::create_dir(root).context("directory disk needs a new path")?;
        write_new(&root.join(".gitignore"), b"/.watt-stage/\n!/files/**\n")?;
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
        .filter(|(name, bytes)| current.files.get(*name) != Some(*bytes))
        .collect();
    if changed.is_empty() && disk.dirs == current.dirs {
        return Ok(());
    }
    // Shrink files first so even an interrupted batch fits the total quota.
    changed.sort_by_key(|(name, bytes)| {
        bytes
            .len()
            .saturating_sub(current.files.get(*name).map_or(0, Vec::len))
    });
    let stage = root.join(STAGE);
    fs::create_dir(&stage)?;
    let mut changes = Vec::new();
    for (i, (name, data)) in changed.into_iter().enumerate() {
        ensure!(
            !root.join("files").join(name).is_dir(),
            "directory at file path {name}"
        );
        write_new(&stage.join(i.to_string()), data)?;
        changes.push(Change {
            name: name.clone(),
            before: current.files.get(name).map(|v| hash(v)),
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
    recover(&mut current).context("publication pending, reopen the directory disk to recover")
}
