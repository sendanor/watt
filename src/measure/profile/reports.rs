//! Stage paired profile artifacts or a streamed benchmark report before publication.
//! The caller has already checked the resolved destinations against every input.
use super::{write, Options};
use anyhow::{ensure, Context, Result};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

pub(super) fn save(options: &Options, outputs: &[PathBuf], pb: &[u8], json: &str) -> Result<()> {
    // Match the reservation order in measure::run. Use its resolved targets
    // so replacing a report through a symlink leaves the link intact.
    if let (Some(pb_name), Some(json_name), [binary, text]) =
        (&options.pprof, &options.report, outputs)
    {
        let first =
            Pending::stage(binary, pb).with_context(|| format!("write {}", pb_name.display()))?;
        let second = Pending::stage(text, json.as_bytes())
            .with_context(|| format!("write {}", json_name.display()))?;
        first.publish(&second)?;
    } else if let Some(file) = &options.pprof {
        write(file, pb)?;
    } else if let Some(file) = &options.report {
        write(file, json.as_bytes())?;
    }
    Ok(())
}

// V2 observations can be much larger than the packed run. Stream directly
// to the staged file and propagate the final flush before the single rename.
pub(in crate::measure) fn stream(
    path: &Path,
    encode: impl FnOnce(&mut dyn Write) -> Result<()>,
) -> Result<()> {
    Pending::stage_with(path, |file| {
        let mut writer = std::io::BufWriter::new(file);
        encode(&mut writer)?;
        writer.flush()?;
        Ok(())
    })?
    .install()
}

struct Pending<'a> {
    path: &'a Path,
    directory: PathBuf,
    file: PathBuf,
    replace: bool,
}

impl<'a> Pending<'a> {
    fn stage(path: &'a Path, bytes: &[u8]) -> Result<Self> {
        Self::stage_with(path, |file| {
            file.write_all(bytes)?;
            Ok(())
        })
    }

    fn stage_with(path: &'a Path, fill: impl FnOnce(&mut File) -> Result<()>) -> Result<Self> {
        let prior = if path.try_exists()? {
            ensure!(
                path.symlink_metadata()?.is_file(),
                "expected a regular report file"
            );
            crate::protect_output(path, path)?;
            // A writable parent alone must never authorize replacing a
            // read-only report. Check the file without truncating it.
            Some(File::options().write(true).open(path)?.metadata()?)
        } else {
            None
        };
        // The destination may already use every available filename byte.
        // Reserve an independent, bounded sibling for this resolved path.
        let key = crate::measure::sha(path.as_os_str().as_encoded_bytes());
        let directory = path.with_file_name(format!(".watt-{key}.writing"));
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder
            .create(&directory)
            .with_context(|| format!("reserve {}", path.display()))?;
        let pending = Self {
            path,
            file: directory.join("new"),
            directory,
            replace: prior.is_some(),
        };
        let mut staged = File::create_new(&pending.file)?;
        fill(&mut staged)?;
        #[cfg(unix)]
        if let Some(metadata) = prior {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            // Replacements retain read/write bits even under a stricter
            // umask. Do not transfer an existing grant to another group.
            let new = staged.metadata()?;
            ensure!(
                new.uid() == metadata.uid() && new.gid() == metadata.gid(),
                "report ownership would change"
            );
            staged.set_permissions(fs::Permissions::from_mode(metadata.mode() & 0o666))?;
        }
        staged.sync_all()?;
        Ok(pending)
    }

    fn publish(&self, second: &Self) -> Result<()> {
        // Keep the exact old inode until both renames succeed. This also
        // allows rollback on a full disk without copying the old report.
        let prior = self.directory.join("previous");
        if self.replace {
            fs::hard_link(self.path, &prior)
                .with_context(|| format!("preserve {}", self.path.display()))?;
        }
        let installed = self.install();
        if installed.is_ok() {
            if let Err(error) = second.install() {
                let undo = if self.replace {
                    fs::rename(&prior, self.path)
                } else {
                    fs::remove_file(self.path)
                };
                undo.with_context(|| {
                    format!(
                        "{error:#}, restore {} from {}",
                        self.path.display(),
                        self.directory.display()
                    )
                })?;
                return Err(error);
            }
        }
        if self.replace {
            let _ = fs::remove_file(prior);
        }
        installed
    }

    fn install(&self) -> Result<()> {
        fs::rename(&self.file, self.path).with_context(|| format!("write {}", self.path.display()))
    }
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        // Only remove our staging file. Leave a failed rollback available
        // for recovery and never traverse an unrelated directory.
        let _ = fs::remove_file(&self.file);
        let _ = fs::remove_dir(&self.directory);
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/profile_reports.rs"]
mod tests;
