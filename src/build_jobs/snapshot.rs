//! Capture only the saved source graph of an operator-authorized local project.
//! The caller owns the project generation lock and the trusted mount namespace.
//! Rechecking the graph detects ordinary concurrent edits. It cannot provide an
//! atomic filesystem snapshot against writers outside that lock.

use anyhow::Result;
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Debug, Eq, PartialEq)]
pub(super) struct Snapshot {
    pub(super) entry: String,
    pub(super) files: BTreeMap<String, Vec<u8>>,
    pub(super) digest: String,
}

pub(super) const SUITE: &str = "suite.wasm";
pub(super) const TARGET: &str = "target.wasm";

// Bound by the operator at startup. Neither the worker protocol nor a tool
// argument can construct a pair or choose a replacement implementation.
pub(super) struct SavedPair {
    root: std::path::PathBuf,
    directory: (u64, u64),
    pub(super) pins: [String; 2],
    versions: [std::fs::Metadata; 2],
    budget: u64,
}

pub(super) fn capture(
    root: &Path,
    entry: &Path,
    max_files: usize,
    max_bytes: u64,
) -> Result<Snapshot> {
    #[cfg(target_os = "linux")]
    {
        local::capture(root, entry, max_files, max_bytes)
    }

    #[cfg(not(target_os = "linux"))]
    {
        let _ = (root, entry, max_files, max_bytes);
        anyhow::bail!("local build snapshots require Linux with procfs");
    }
}

#[cfg(target_os = "linux")]
mod local {
    use super::*;
    use anyhow::{ensure, Context};
    use sha2::{Digest, Sha256};
    use std::collections::BTreeSet;
    use std::fs::{File, Metadata, OpenOptions};
    use std::io::Read;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    use std::path::{Component, PathBuf};

    fn descriptor(file: &File) -> PathBuf {
        PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
    }

    fn no_follow() -> Result<i32> {
        #[cfg(target_arch = "aarch64")]
        {
            Ok(0x8000)
        }
        #[cfg(any(target_arch = "x86_64", target_arch = "x86", target_arch = "riscv64"))]
        {
            Ok(0x2_0000)
        }
        #[cfg(not(any(
            target_arch = "aarch64",
            target_arch = "x86_64",
            target_arch = "x86",
            target_arch = "riscv64"
        )))]
        {
            anyhow::bail!("unsupported Linux file flags for local build snapshots");
        }
    }

    // Open one basename at a time under a pinned directory. O_PATH avoids
    // opening a device or waiting on a FIFO. With O_NOFOLLOW a symlink is
    // pinned as a link and cannot pass either directory or regular-file checks.
    fn pin(base: &File, relative: &Path) -> Result<File> {
        const O_PATH: i32 = 0x20_0000;
        let no_follow = no_follow()?;
        let mut current = base.try_clone()?;
        for component in relative.components() {
            let Component::Normal(name) = component else {
                anyhow::bail!("invalid local build path component");
            };
            ensure!(
                current.metadata()?.is_dir(),
                "expected a directory without symlinks"
            );
            current = OpenOptions::new()
                .read(true)
                .custom_flags(O_PATH | no_follow)
                .open(descriptor(&current).join(name))?;
        }
        Ok(current)
    }

    pub(super) fn project(root: &Path) -> Result<File> {
        let relative = root
            .strip_prefix("/")
            .context("project root must be absolute")?;
        let dir = pin(&File::open("/")?, relative)?;
        ensure!(
            dir.metadata()?.is_dir(),
            "expected a project directory without symlinks"
        );
        Ok(dir)
    }

    fn source_name(name: &str, import: bool) -> Result<()> {
        // Only imports may spell a directory as ".". The resolver drops
        // that component, while snapshot entries must already be canonical.
        ensure!(
            name.split('/')
                .all(|part| (import && part == ".") || (!part.is_empty() && !part.starts_with('.')))
                && !name.contains([':', '\\']) && !name.contains(char::is_control),
            "expected a relative source path without hidden or ambiguous components"
        );
        ensure!(
            name.ends_with(".watt") || name.ends_with(".wat"),
            "expected a .watt or .wat source"
        );
        Ok(())
    }

    fn dependency(parent: &Path, module: &str) -> Result<String> {
        // Permit relative prefixes, but never erase a named directory (which
        // could be a symlink) by accepting a later parent component.
        let mut rest = module;
        while let Some(next) = rest.strip_prefix("../").or_else(|| rest.strip_prefix("./")) {
            rest = next;
        }
        source_name(rest, true)?;
        let path = crate::compiler::snapshot_import(parent, module)
            .context("source import outside project")?;
        Ok(path
            .to_str()
            .context("invalid UTF-8 source path")?
            .to_owned())
    }

    fn identity(meta: &Metadata) -> (u64, u64) {
        (meta.dev(), meta.ino())
    }

    fn unchanged(a: &Metadata, b: &Metadata) -> bool {
        identity(a) == identity(b)
            && a.len() == b.len()
            && b.nlink() == 1
            && a.mtime() == b.mtime()
            && a.mtime_nsec() == b.mtime_nsec()
            && a.ctime() == b.ctime()
            && a.ctime_nsec() == b.ctime_nsec()
    }

    fn read(root: &File, name: &str, budget: u64) -> Result<(Metadata, Vec<u8>)> {
        let pinned = pin(root, Path::new(name))?;
        let before = pinned.metadata()?;
        ensure!(
            before.is_file() && before.nlink() == 1,
            "expected a regular source without links"
        );
        ensure!(before.len() <= budget, "snapshot byte limit exceeded");
        let file = File::open(descriptor(&pinned))?;
        let mut bytes = Vec::new();
        (&file).take(before.len()).read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() as u64 == before.len() && unchanged(&before, &file.metadata()?),
            "source changed during read"
        );
        Ok((before, bytes))
    }

    impl SavedPair {
        pub(in crate::build_jobs) fn check_copy(&self, root: &Path) -> Result<()> {
            let dir = project(root)?;
            let mut remaining = self.budget;
            for (i, name) in [SUITE, TARGET].into_iter().enumerate() {
                let (meta, bytes) = read(&dir, name, remaining)?;
                ensure!(
                    format!("{:x}", Sha256::digest(&bytes)) == self.pins[i],
                    "saved test copy changed"
                );
                remaining -= meta.len();
            }
            Ok(())
        }

        pub(in crate::build_jobs) fn open(
            root: &Path,
            pins: [String; 2],
            budget: u64,
        ) -> Result<Self> {
            let dir = project(root)?;
            let versions = [
                pin(&dir, Path::new(SUITE))?.metadata()?,
                pin(&dir, Path::new(TARGET))?.metadata()?,
            ];
            let pair = Self {
                root: root.into(),
                directory: identity(&dir.metadata()?),
                pins,
                versions,
                budget,
            };
            for bytes in pair.capture()?.files.values() {
                ensure!(
                    bytes.starts_with(b"\0asm\x01\0\0\0"),
                    "expected a saved Wasm module"
                );
                crate::compiler::validate_for_build(bytes)?;
            }
            Ok(pair)
        }

        // Both path identities and both digests must match even after a
        // queue wait. The operator excludes all writes for this interval.
        pub(in crate::build_jobs) fn capture(&self) -> Result<Snapshot> {
            let dir = project(&self.root)?;
            ensure!(
                identity(&dir.metadata()?) == self.directory,
                "saved test project changed"
            );
            let mut remaining = self.budget;
            let mut files = BTreeMap::new();
            for (i, name) in [SUITE, TARGET].into_iter().enumerate() {
                let (meta, bytes) = read(&dir, name, remaining)?;
                ensure!(
                    unchanged(&self.versions[i], &meta)
                        && meta.mode() & 0o222 == 0
                        && format!("{:x}", Sha256::digest(&bytes)) == self.pins[i],
                    "saved test artifact changed or unsealed"
                );
                remaining -= meta.len();
                files.insert(name.to_string(), (meta, bytes));
            }
            let captured = seal(&dir, SUITE.to_string(), files)?;
            ensure!(
                identity(&project(&self.root)?.metadata()?) == self.directory,
                "saved test project changed"
            );
            Ok(captured)
        }
    }

    // V1 uses UTF-8 names in byte order, u64 little-endian lengths and
    // counts, and fixed-size binary SHA-256 values for the original bytes.
    pub(super) fn seal(
        dir: &File,
        entry: String,
        inputs: BTreeMap<String, (Metadata, Vec<u8>)>,
    ) -> Result<Snapshot> {
        let mut files = BTreeMap::new();
        let mut hash = Sha256::new_with_prefix(b"watt-source-snapshot-v1\0");
        crate::local_cache::field(&mut hash, entry.as_bytes());
        hash.update((inputs.len() as u64).to_le_bytes());
        for (name, (before, bytes)) in inputs {
            let (after, copy) = read(dir, &name, bytes.len() as u64)
                .with_context(|| format!("recheck source {name}"))?;
            ensure!(
                unchanged(&before, &after) && copy == bytes,
                "source changed during snapshot: {name}"
            );
            crate::local_cache::field(&mut hash, name.as_bytes());
            hash.update((bytes.len() as u64).to_le_bytes());
            hash.update(Sha256::digest(&bytes));
            files.insert(name, bytes);
        }
        Ok(Snapshot {
            entry,
            files,
            digest: format!("{:x}", hash.finalize()),
        })
    }

    pub(super) fn capture(
        root: &Path,
        entry: &Path,
        max_files: usize,
        mut remaining: u64,
    ) -> Result<Snapshot> {
        let entry = entry
            .to_str()
            .context("invalid UTF-8 source entry")?
            .to_owned();
        source_name(&entry, false)?;
        ensure!(max_files > 0, "snapshot file limit exceeded");
        let dir = project(root)?;
        let mut inputs = BTreeMap::new();
        let mut seen = BTreeSet::new();
        let mut pending = BTreeSet::from([entry.clone()]);
        while let Some(name) = pending.pop_first() {
            let (meta, bytes) =
                read(&dir, &name, remaining).with_context(|| format!("read source {name}"))?;
            ensure!(seen.insert(identity(&meta)), "source path alias: {name}");
            remaining -= meta.len();
            let text =
                std::str::from_utf8(&bytes).with_context(|| format!("invalid UTF-8 in {name}"))?;
            let (imports, _) = crate::source::dependencies(text)
                .with_context(|| format!("source dependencies of {name}"))?;
            let parent = Path::new(&name).parent().context("missing source parent")?;
            for module in imports {
                let child =
                    dependency(parent, &module).with_context(|| format!("import in {name}"))?;
                if child != name && !inputs.contains_key(&child) && pending.insert(child) {
                    ensure!(
                        inputs.len() + pending.len() < max_files,
                        "snapshot file limit exceeded"
                    );
                }
            }
            inputs.insert(name, (meta, bytes));
        }
        let result = seal(&dir, entry, inputs)?;
        ensure!(
            identity(&dir.metadata()?) == identity(&project(root)?.metadata()?),
            "project root changed during snapshot"
        );
        Ok(result)
    }
}

#[cfg(all(test, target_os = "linux"))]
#[path = "../../tests/unit/build_snapshot.rs"]
mod tests;
