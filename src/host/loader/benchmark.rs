//! Resolve only the inputs named by the shell. Keep compiler writes in
//! disposable snapshots, including when a user selects a private compiler.
use super::{compile_private, resolve, Disk, Mount, Rejection};
use anyhow::{bail, ensure, Context, Result};
use std::time::Instant;

fn artifact(disk: &Disk, compiler: &str, path: &str, bench: bool, suite: &str) -> Result<Vec<u8>> {
    if path.ends_with(".wasm") && suite.is_empty() {
        return Ok(disk.get(path)?.to_vec());
    }
    let out = if compiler == "work.wasm" {
        "result.wasm"
    } else {
        "work.wasm"
    };
    let mut args = vec![compiler];
    if bench {
        args.extend(["bench", "--emit-wasm"]);
    } else {
        args.push("build");
    }
    args.extend([path, "-o", out]);
    if !suite.is_empty() {
        args.extend(["--suite", suite]);
    }
    let args = args.into_iter().map(String::from).collect::<Vec<_>>();
    Ok(compile_private(disk, &args)?.get(out)?.to_vec())
}

// Filtering the source snapshot confines even an alternative compiler to
// the requested tree. Keep virtual names intact for relative imports.
fn scoped(disk: &Disk, compiler: &str, prefix: &str) -> Result<Disk> {
    disk.compiler_snapshot(compiler, prefix)
}

fn save(disk: &mut Disk, path: &str, bytes: Vec<u8>) -> Result<()> {
    disk.insert(path, bytes)
        .map_err(|error| Rejection(format!("write {path:?}: {error}")).into())
}

pub(super) fn run(mount: &mut Mount, args: &[String]) -> Result<u32> {
    // Pre-comparison shells have no optional report or root fields.
    let mut fields = args.to_vec();
    if fields.len() == 11 {
        fields.resize(15, String::new());
    }
    let [_, program, file, implementation, external, iterations, samples, seed, limit, format, report, baseline, previous, recheck, root] =
        fields.as_slice()
    else {
        bail!("invalid measurement request")
    };
    let local = |s: &str| resolve(&mount.disk, &mount.cwd, s);
    let prefix = if root.is_empty() {
        String::new()
    } else {
        local(root)?
    };
    ensure!(mount.disk.is_dir(&prefix), "directory not found");
    let prefix = if prefix.is_empty() {
        prefix
    } else {
        format!("{prefix}/")
    };
    let json_path = |path: &str| -> Result<String> {
        let path = local(path)?;
        ensure!(path.ends_with(".json"), "expected JSON report");
        Ok(path)
    };
    let emit = format == "emit";
    let output = if report.is_empty() {
        None
    } else if emit {
        Some(local(report)?)
    } else {
        Some(json_path(report)?)
    };
    let read = |name: &str| -> Result<&[u8]> {
        let path = json_path(name)?;
        ensure!(
            output.as_ref() != Some(&path),
            "refusing to overwrite input"
        );
        mount.disk.get(&path)
    };
    let result = if !recheck.is_empty() {
        ensure!(
            !emit && file.is_empty() && baseline.is_empty() && previous.is_empty(),
            "invalid recheck request"
        );
        crate::measure::recheck_guest(read(recheck)?, limit)?
    } else {
        let compiler = if program.is_empty() {
            "compiler.wasm".into()
        } else {
            local(program)?
        };
        crate::module_name(compiler.as_ref())?;
        let source = |s: &str| -> Result<String> {
            let name = local(s)?;
            ensure!(
                name.ends_with(".wat") || name.ends_with(".watt") || name.ends_with(".wasm"),
                "expected source or Wasm"
            );
            ensure!(
                name.ends_with(".wasm") || name.starts_with(&prefix),
                "source outside benchmark root"
            );
            Ok(name)
        };
        let file = source(file)?;
        let target = if implementation.is_empty() {
            file.clone()
        } else {
            source(implementation)?
        };
        let extra = if external.is_empty() {
            String::new()
        } else {
            source(external)?
        };
        ensure!(
            extra.is_empty() || (implementation.is_empty() && !extra.ends_with(".wasm")),
            "expected independent benchmark source"
        );
        let filtered;
        let disk = if prefix.is_empty() {
            &mount.disk
        } else {
            filtered = scoped(&mount.disk, &compiler, &prefix)?;
            &filtered
        };
        let build = |path: &str, bench: bool, suite: &str| {
            let inputs = if path.ends_with(".wasm") && suite.is_empty() {
                &mount.disk
            } else {
                disk
            };
            artifact(inputs, &compiler, path, bench, suite)
        };
        let suite = build(&file, true, &extra)?;
        if emit {
            let out = output.as_ref().context("missing benchmark output")?;
            ensure!(
                out.ends_with(".wasm")
                    && out != &compiler
                    && out != &file
                    && (!file.ends_with(".wasm") || !extra.is_empty()),
                "invalid benchmark output"
            );
            save(&mut mount.disk, out, suite)?;
            return Ok(0);
        }
        let base = (!baseline.is_empty()).then(|| read(baseline)).transpose()?;
        ensure!(
            previous.is_empty() || base.is_some(),
            "--baseline-target requires --baseline"
        );
        let before = if previous.is_empty() {
            None
        } else {
            Some(build(&source(previous)?, false, "")?)
        };
        let start = Instant::now();
        let bytes = build(&target, false, "")?;
        let elapsed = (!target.ends_with(".wasm")).then(|| start.elapsed().as_nanos() as u64);
        crate::measure::measure_guest(
            &bytes,
            &suite,
            elapsed,
            [iterations, samples, seed, limit],
            base,
            before.as_deref(),
        )?
    };
    result.publish_guest(format == "json", |bytes| {
        if let Some(path) = output {
            save(&mut mount.disk, &path, bytes.to_vec())?;
        }
        Ok(())
    })
}

pub(super) fn profile(mount: &mut Mount, args: &[String]) -> Result<u32> {
    // Older disk shells only requested counters. Preserve their execution budget.
    let mut fields = args.to_vec();
    if matches!(fields.len(), 6 | 8) {
        fields.resize(9, String::new());
    }
    if fields.len() == 9 {
        fields.push("--no-sampling".into());
    }
    let [_, program, file, name, count, format, root, report, pprof, sampling] = fields.as_slice()
    else {
        bail!("invalid profile request")
    };
    let local = |s: &str| resolve(&mount.disk, &mount.cwd, s);
    let destination =
        |name: &str, suffixes: &[&str], description: &str| -> Result<Option<String>> {
            if name.is_empty() {
                return Ok(None);
            }
            let reject = |reason| Rejection(format!("write {name:?}: {reason}"));
            let path =
                local(name).map_err(|error| Rejection(format!("write {name:?}: {error}")))?;
            ensure!(
                suffixes.iter().any(|suffix| path.ends_with(suffix)),
                reject(description)
            );
            ensure!(!mount.disk.conflicts(&path), reject("expected a file path"));
            Ok(Some(path))
        };
    let output = destination(report, &[".json"], "expected JSON report")?;
    let profile = destination(pprof, &[".pb", ".pprof"], "expected pprof output")?;
    let compiler = if program.is_empty() {
        "compiler.wasm".into()
    } else {
        local(program)?
    };
    crate::module_name(compiler.as_ref())?;
    let file = local(file)?;
    ensure!(
        file.ends_with(".watt") || file.ends_with(".wat") || file.ends_with(".wasm"),
        "expected source or Wasm"
    );
    let folder = if root.is_empty() {
        String::new()
    } else {
        local(root)?
    };
    ensure!(mount.disk.is_dir(&folder), "directory not found");
    let filtered;
    let disk = if folder.is_empty() || file.ends_with(".wasm") {
        &mount.disk
    } else {
        let prefix = format!("{folder}/");
        ensure!(file.starts_with(&prefix), "source outside profile root");
        filtered = scoped(&mount.disk, &compiler, &prefix)?;
        &filtered
    };
    let mapped = !file.ends_with(".wasm") && args.len() >= 9;
    let bytes = if mapped {
        let out = if compiler == "work.wasm" {
            "result.wasm"
        } else {
            "work.wasm"
        };
        let request = [compiler.as_str(), "mapped", &file, "-o", out].map(String::from);
        compile_private(disk, &request)?.get(out)?.to_vec()
    } else {
        artifact(disk, &compiler, &file, false, "")?
    };
    let mut result = crate::measure::profile_guest(
        &bytes,
        name,
        count.parse()?,
        format,
        profile.is_some(),
        mapped.then_some(&Default::default()),
        sampling.is_empty(),
    )?;
    // The shell publishes its disk only on success. Stage both artifacts
    // before showing the report, including when a quota rejects a write.
    if let Some(path) = profile {
        save(&mut mount.disk, &path, std::mem::take(&mut result.pprof))?;
    }
    if let Some(path) = output {
        save(&mut mount.disk, &path, result.json.as_bytes().to_vec())?;
    }
    result.print();
    Ok(0)
}
