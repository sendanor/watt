//! Grant the checker just the selected files. Give each index worker a
//! single source, no stdin and a private stdout until all checks pass.
use super::{compile_private, execute, resolve, Disk, Mount, Role, Workspace};
use anyhow::{ensure, Context, Result};
use std::io::{self, Write};
use std::path::Path;

fn select(selection: &str) -> Result<Vec<(&str, &str)>> {
    let mut files: Vec<(&str, &str)> = Vec::new();
    ensure!(selection.split('\n').count() <= 66, "too many index inputs");
    for spec in selection.split('\n') {
        let (file, pin) = spec.split_once('@').unwrap_or((spec, ""));
        ensure!(file == spec || !pin.is_empty(), "PIN_MISMATCH");
        ensure!(
            (file.ends_with(".watt") || file.ends_with(".wat"))
                && file.split('/').all(|part| {
                    !part.is_empty()
                        && part.bytes().enumerate().all(|(i, b)| {
                            b.is_ascii_alphanumeric()
                                || b == b'_'
                                || (i > 0 && matches!(b, b'.' | b'-'))
                        })
                }),
            "invalid index path"
        );
        if let Some((_, old)) = files.iter_mut().find(|(name, _)| *name == file) {
            if !pin.is_empty() {
                ensure!(old.is_empty() || *old == pin, "PIN_MISMATCH");
                *old = pin;
            }
        } else {
            files.push((file, pin));
        }
    }
    Ok(files)
}

pub(super) fn run(mount: &Mount, mode: &str, root: &str, selection: &str) -> Result<u32> {
    let disk = &mount.disk;
    let root = resolve(disk, &mount.cwd, root)?;
    ensure!(disk.is_dir(&root), "directory not found");
    let prefix = if root.is_empty() {
        root
    } else {
        format!("{root}/")
    };
    let names;
    let files = if mode == "list" {
        ensure!(selection.is_empty(), "unexpected index inputs");
        names = disk.sources(&prefix);
        names.iter().map(|name| (name.as_str(), "")).collect()
    } else {
        ensure!(matches!(mode, "text" | "json"), "invalid index mode");
        select(selection)?
    };
    let mut snapshot = Disk::new(Path::new(""));
    let mut size = 0;
    if mode != "list" {
        snapshot.insert("compiler.wasm", disk.get("compiler.wasm")?.to_vec())?;
        for &(file, _) in &files {
            let bytes = disk.get(&format!("{prefix}{file}"))?;
            size += bytes.len();
            ensure!(size <= 1 << 20, "workspace exceeds 1 MiB");
            snapshot.insert(file, bytes.to_vec())?;
        }
    }
    let mut parts = Vec::new();
    for (file, pin) in files {
        let bytes = disk.get(&format!("{prefix}{file}"))?;
        let args = ["index-entry", file, mode, pin].map(String::from);
        let mut input = Disk::new(Path::new(""));
        input.insert("source.wasm", disk.get("source.wasm")?.to_vec())?;
        input.insert(file, bytes.to_vec())?;
        let (status, child) = execute(
            "source.wasm".as_ref(),
            &args,
            Workspace::Image(input),
            Role::Record,
            None,
        )?;
        if status != 0 {
            return Ok(status.into());
        }
        let record = child
            .and_then(|m| m.capture)
            .context("missing index record")?;
        ensure!(parts.len() + record.len() <= 4 << 20, "index exceeds 4 MiB");
        parts.extend(record);
        if mode != "list" {
            let check = ["compiler.wasm", "check", file, "-o", "result.wasm"].map(String::from);
            let output = compile_private(&snapshot, &check)?;
            super::super::validate(output.get("result.wasm")?)?;
        }
    }
    if mode == "json" {
        let mut input = Disk::new(Path::new(""));
        input.insert("source.wasm", disk.get("source.wasm")?.to_vec())?;
        input.insert("parts", parts)?;
        let args = ["index-join", "parts"].map(String::from);
        let (status, _) = execute(
            "source.wasm".as_ref(),
            &args,
            Workspace::Image(input),
            Role::Inspector,
            None,
        )?;
        return Ok(status.into());
    }
    io::stdout().write_all(&parts)?;
    Ok(0)
}
