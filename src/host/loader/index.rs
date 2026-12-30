//! Grant the checker just the selected files. Give each index worker a
//! single source, no stdin and a private stdout until all checks pass.
use super::{compile_private, execute, resolve, Disk, Mount, Role, Workspace};
use anyhow::{ensure, Result};
use std::io::Write;
use std::path::Path;

fn select(selection: &str) -> Result<Vec<(&str, &str)>> {
    let mut files: Vec<(&str, &str)> = Vec::new();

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

// Only selected saved sources enter the read-only analysis guest.
fn duplicate_input(disk: &Disk, prefix: &str, selection: &str) -> Result<Disk> {
    let mut input = Disk::new(Path::new(""))?;
    input.insert("source.wasm", disk.get("source.wasm")?.to_vec())?;
    let files = select(selection)?;
    ensure!(
        files.len() == selection.split('\n').count(),
        "repeated duplicate analysis input"
    );
    for (file, pin) in files {
        ensure!(pin.is_empty(), "expected an unpinned source path");
        input.insert(file, disk.get(&format!("{prefix}{file}"))?.to_vec())?;
    }
    // A byte prefilter avoids launching a compiler for standalone files.
    // Only the guest linker interprets imports. Its snapshot contains
    // selected sources only, even when other libraries exist on disk.
    let mut snapshot = Disk::new(Path::new(""))?;
    for file in selection.split('\n') {
        let bytes = input.get(file)?;
        if !bytes.windows(13).any(|s| s == b"import-source") {
            continue;
        }
        if snapshot.get("compiler.wasm").is_err() {
            snapshot.insert("compiler.wasm", disk.get("compiler.wasm")?.to_vec())?;
            for path in selection.split('\n') {
                snapshot.insert(path, input.get(path)?.to_vec())?;
            }
        }
        let args = ["compiler.wasm", "bound", file, "-o", "result.wasm"].map(String::from);
        let output = match compile_private(&snapshot, &args) {
            Err(error) if error.is::<super::Rejection>() => continue,
            result => result?,
        };
        let bound = output.get("result.wasm")?;
        // The inspector reads binding metadata without instantiating the target.
        crate::compiler::validate_for_build(bound)?;
        input.insert(&format!("{file}.bound"), bound.to_vec())?;
    }
    Ok(input)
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
    if mode == "duplicates" {
        // A bad selection is a command error. Preserve actual guest traps
        // from execute below, including their execution context.
        let input = match duplicate_input(disk, &prefix, selection) {
            Ok(input) => input,
            Err(error) => {
                eprintln!("lint: {error}");
                return Ok(2);
            }
        };
        let args = [mode, selection].map(String::from);
        let (status, _) = execute(
            "source.wasm".as_ref(),
            &args,
            Workspace::Image(input),
            Role::Inspector,
            None,
        )?;
        return Ok(status.into());
    }
    let names;
    let files = if mode == "list" {
        ensure!(selection.is_empty(), "unexpected index inputs");
        names = disk.sources(&prefix);
        names.iter().map(|name| (name.as_str(), "")).collect()
    } else {
        ensure!(matches!(mode, "text" | "json"), "invalid index mode");
        ensure!(selection.split('\n').count() <= 66, "too many index inputs");
        select(selection)?
    };
    let mut snapshot = Disk::new(Path::new(""))?;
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
        let mut input = Disk::new(Path::new(""))?;
        input.insert("source.wasm", disk.get("source.wasm")?.to_vec())?;
        input.insert(file, bytes.to_vec())?;
        let (status, record) = super::record(input, &args)?;
        if status != 0 {
            return Ok(status.into());
        }
        ensure!(parts.len() + record.len() <= 4 << 20, "index exceeds 4 MiB");
        parts.extend(record);
        if mode != "list" {
            let check = ["compiler.wasm", "check", file, "-o", "result.wasm"].map(String::from);
            let output = compile_private(&snapshot, &check)?;
            crate::compiler::validate_for_build(output.get("result.wasm")?)?;
        }
    }
    if mode == "json" {
        let mut input = Disk::new(Path::new(""))?;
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
    crate::output::Stdout.write_all(&parts)?;
    Ok(0)
}
