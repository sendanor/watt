//! Only included by explicitly instrumented native coverage builds. Never
//! compiled into the shipping pair or its ordinary integration tests.
use anyhow::{ensure, Context, Result};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::process::Command;

fn private_directory(path: &std::path::Path, uid: u32) -> Result<()> {
    let info = fs::symlink_metadata(path)?;
    ensure!(
        path.is_absolute()
            && path.canonicalize()? == path
            && info.is_dir()
            && info.uid() == uid
            && info.mode() & 0o777 == 0o700,
        "expected private coverage directory"
    );
    Ok(())
}

pub(super) fn forward(command: &mut Command) -> Result<()> {
    // The test runner creates a private nested profile directory and owns
    // the same fd9 lease as the existing ordinary/JIT gate. No ambient
    // arbitrary environment is forwarded, even in this instrumented build.
    let root = PathBuf::from(
        std::env::var_os("WATT_COVERAGE_LEASE_ROOT").context("missing coverage lease root")?,
    );
    let profile = PathBuf::from(
        std::env::var_os("LLVM_PROFILE_FILE").context("missing coverage profile destination")?,
    );
    let uid = fs::metadata("/proc/self")?.uid();
    private_directory(&root, uid)?;
    let parent = profile
        .parent()
        .context("missing coverage profile directory")?;
    ensure!(
        profile.file_name().and_then(|part| part.to_str()) == Some("%m-%p.profraw")
            && parent.starts_with(&root)
            && parent != root,
        "unexpected coverage profile destination"
    );
    private_directory(parent, uid)?;
    let lock = fs::symlink_metadata(root.join(".watt-test-lock"))?;
    let fd = fs::metadata("/proc/self/fd/9")?;
    ensure!(
        lock.is_file()
            && lock.uid() == uid
            && lock.nlink() == 1
            && lock.mode() & 0o777 == 0o600
            && (lock.dev(), lock.ino()) == (fd.dev(), fd.ino())
            && fs::read_to_string(root.join(".watt-test-owner"))? == "watt-sharded-retained-v1\n",
        "coverage lease identity differs"
    );
    ensure!(
        fs::read_to_string("/proc/self/fdinfo/9")?
            .lines()
            .any(|line| line.starts_with("lock:")
                && line.contains("FLOCK")
                && line.contains("WRITE")),
        "coverage lease not held"
    );
    command.env("LLVM_PROFILE_FILE", profile);
    command.env("WATT_COVERAGE_LEASE_ROOT", root);
    Ok(())
}
