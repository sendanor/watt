//! Conservative Linux mount boundary for the private broker prototype.
//! The operator must supply a trusted, fixed mount namespace: a privileged
//! actor able to remount concurrently is outside this boundary. Do not rely
//! on a lexical path or st_dev/st_ino alone to infer nested alias isolation.
//! Future multi-mount registration needs a separately reviewed proof.
use anyhow::{ensure, Context, Result};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

struct Mount {
    id: u64,
    point: PathBuf,
    record: Vec<u8>,
}

pub(super) struct Mounts {
    namespace: (u64, u64),
    table: Vec<Mount>,
}

fn namespace() -> Result<(u64, u64)> {
    let meta = fs::metadata("/proc/self/ns/mnt")?;
    Ok((meta.dev(), meta.ino()))
}

fn path(bytes: &[u8]) -> Result<PathBuf> {
    let mut decoded = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            let escape = bytes
                .get(i + 1..i + 4)
                .context("invalid mount path escape")?;
            decoded.push(match escape {
                b"040" => b' ',
                b"011" => b'\t',
                b"012" => b'\n',
                b"134" => b'\\',
                _ => anyhow::bail!("unknown mount path escape"),
            });
            i += 4;
        } else {
            decoded.push(bytes[i]);
            i += 1;
        }
    }
    let path = PathBuf::from(OsString::from_vec(decoded));
    ensure!(path.is_absolute(), "invalid mount point");
    Ok(path)
}

fn parse(bytes: &[u8]) -> Result<Vec<Mount>> {
    ensure!(bytes.ends_with(b"\n"), "incomplete mount table");
    let mut table = Vec::new();
    let mut ids = BTreeSet::new();
    for line in bytes.strip_suffix(b"\n").unwrap().split(|b| *b == b'\n') {
        let fields: Vec<_> = line.split(|b| *b == b' ').collect();
        let sep = fields
            .iter()
            .position(|f| *f == b"-")
            .context("invalid mount table")?;
        ensure!(
            sep >= 6 && fields.len() == sep + 4,
            "invalid mount table fields"
        );
        let id = std::str::from_utf8(fields[0])?.parse::<u64>()?;
        ensure!(id > 0 && ids.insert(id), "ambiguous mount ID");
        table.push(Mount {
            id,
            point: path(fields[4])?,
            record: line.to_vec(),
        });
    }
    ensure!(!table.is_empty(), "empty mount table");
    Ok(table)
}

fn covering(table: &[Mount], directory: &Path) -> Result<u64> {
    ensure!(directory.is_absolute(), "unproved relative directory");
    // Mounted descendants are not proven part of the same isolated tree.
    ensure!(
        table
            .iter()
            .all(|m| m.point == directory || !m.point.starts_with(directory)),
        "registered directory contains a nested mount"
    );
    let candidates = table.iter().filter(|m| directory.starts_with(&m.point));
    let depth = candidates
        .clone()
        .map(|m| m.point.components().count())
        .max()
        .context("no covering mount")?;
    let mut deepest = candidates.filter(|m| m.point.components().count() == depth);
    let id = deepest.next().context("no covering mount")?.id;
    ensure!(deepest.next().is_none(), "ambiguous covering mount");
    Ok(id)
}

// Compare complete records of the registered path's mount ancestry and
// descendants. Unrelated mount changes do not invalidate this broker.
fn relevant<'a>(table: &'a [Mount], directory: &Path) -> BTreeMap<u64, &'a [u8]> {
    table
        .iter()
        .filter(|m| directory.starts_with(&m.point) || m.point.starts_with(directory))
        .map(|m| (m.id, m.record.as_slice()))
        .collect()
}

impl Mounts {
    pub(super) fn read() -> Result<Self> {
        let namespace_id = namespace()?;
        let bytes = fs::read("/proc/self/mountinfo")?;
        let table = parse(&bytes)?;
        ensure!(
            namespace()? == namespace_id,
            "trusted mount namespace changed"
        );
        Ok(Self {
            namespace: namespace_id,
            table,
        })
    }

    pub(super) fn check_current<'a>(
        &self,
        directories: impl IntoIterator<Item = &'a Path>,
    ) -> Result<()> {
        ensure!(
            namespace()? == self.namespace,
            "trusted mount namespace changed"
        );
        let current = parse(&fs::read("/proc/self/mountinfo")?)?;
        ensure!(
            namespace()? == self.namespace,
            "trusted mount namespace changed"
        );
        for directory in directories {
            ensure!(
                relevant(&self.table, directory) == relevant(&current, directory),
                "registered directory mount mapping changed"
            );
        }
        Ok(())
    }

    pub(super) fn covering(&self, directory: &Path) -> Result<u64> {
        covering(&self.table, directory)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mount_scope_refuses_nested_aliases_and_ambiguous_mappings() -> Result<()> {
        assert_eq!(
            path(br"/tab\011line\012slash\134")?,
            Path::new("/tab\tline\nslash\\")
        );
        assert!(path(br"/incomplete\01").is_err());
        // Synthetic mountinfo only: never mount, bind or change the real host.
        let table = parse(b"1 0 8:1 / / rw - ext4 /dev/x rw\n2 1 8:1 /same /alias rw - ext4 /dev/x rw\n3 1 8:1 /other /a/child rw - ext4 /dev/x rw\n4 1 8:1 /space /a\\040b rw - ext4 /dev/x rw\n")?;
        assert_eq!(covering(&table, Path::new("/different"))?, 1);
        assert_eq!(covering(&table, Path::new("/alias/nested"))?, 2);
        // Same underlying filesystem is not a proof of disjoint mounts.
        assert_ne!(
            covering(&table, Path::new("/same"))?,
            covering(&table, Path::new("/alias/nested"))?
        );
        assert!(covering(&table, Path::new("/a")).is_err());
        assert_eq!(covering(&table, Path::new("/a b/nested"))?, 4);
        let stacked = parse(b"1 0 8:1 / / rw - ext4 /dev/x rw\n2 1 8:1 /one /target rw - ext4 /dev/x rw\n3 1 8:1 /two /target rw - ext4 /dev/x rw\n")?;
        assert!(covering(&stacked, Path::new("/target/dir")).is_err());
        assert!(parse(b"1 0 8:1 / /bad\\777 rw - ext4 /dev/x rw\n").is_err());
        assert!(parse(b"1 0 8:1 / / rw - ext4 /dev/x rw").is_err());
        let before = parse(b"1 0 8:1 / / rw - ext4 /dev/x rw\n")?;
        let unrelated =
            parse(b"1 0 8:1 / / rw - ext4 /dev/x rw\n2 1 8:1 /alias /other rw - ext4 /dev/x rw\n")?;
        let child =
            b"1 0 8:1 / / rw - ext4 /dev/x rw\n2 1 8:1 /alias /project/child rw - ext4 /dev/x rw\n";
        let related = parse(child)?;
        // A truncated update is not an unrelated mount change.
        let error = parse(&child[..child.len() - 1]).err().unwrap();
        assert_eq!(error.to_string(), "incomplete mount table");
        assert_eq!(
            relevant(&before, Path::new("/project")),
            relevant(&unrelated, Path::new("/project"))
        );
        assert_ne!(
            relevant(&before, Path::new("/project")),
            relevant(&related, Path::new("/project"))
        );
        Ok(())
    }
}
