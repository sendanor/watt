//! Resolve only the inputs named by the shell. Keep compiler writes in
//! disposable snapshots, including when a user selects a private compiler.
use super::{compile_under, resolve, save_output, Disk, Mount, Rejection};
use anyhow::{bail, ensure, Context, Result};
use std::time::Instant;

// A bad root is an input error, even for an already assembled workload.
// Only source files are confined by the prefix. Keep real execution traps
// distinct from directory lookup failures.
fn measurement_prefix(mount: &Mount, root: &str) -> Result<String> {
    if root.is_empty() {
        return Ok(String::new());
    }
    let mut folder =
        resolve(&mount.disk, &mount.cwd, root).map_err(|error| Rejection(error.to_string()))?;
    ensure!(
        mount.disk.is_dir(&folder),
        Rejection("directory not found".into())
    );
    if !folder.is_empty() {
        folder.push('/');
    }
    Ok(folder)
}

fn artifact(
    disk: &Disk,
    compiler: &str,
    prefix: &str,
    path: &str,
    bench: bool,
    suite: &str,
) -> Result<Vec<u8>> {
    // A root scopes compiler inputs. A saved module needs neither a
    // source snapshot nor a compiler on disk, even under a nonempty root.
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
    Ok(compile_under(disk, &args, prefix)?.get(out)?.to_vec())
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
    let prefix = measurement_prefix(mount, root)?;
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
    // Keep the reservation and its destination together. A display-only
    // request must never receive a writer that silently drops a report.
    let destination = output
        .as_deref()
        .map(|path| (path, mount.disk.replacement_budget(path)));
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
                Rejection("source outside benchmark root".into())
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
        let build = |path: &str, bench: bool, suite: &str| {
            artifact(&mount.disk, &compiler, &prefix, path, bench, suite)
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
            save_output(&mut mount.disk, out, suite)?;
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
            (destination.map(|(_, room)| room), format == "json"),
        )?
    };
    let save = destination.map(|(path, room)| {
        let write = move |bytes| save_output(&mut mount.disk, path, bytes);
        (room, write)
    });
    result.publish_guest(format == "json", save)
}

pub(super) fn profile(mount: &mut Mount, args: &[String]) -> Result<u32> {
    // A profile2 header without operands is incomplete. Never interpret
    // extra words of the unversioned operation as arguments.
    let (header, literals) = if args[0] == "profile2" {
        ensure!(args.len() > 10, "invalid profile2 request");
        let (header, words) = args.split_at(10);
        (header, Some(words))
    } else {
        (args, (args.len() == 10).then_some(&[][..]))
    };
    // Older disk shells only requested counters. Preserve their execution budget.
    let mut fields = header.to_vec();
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
    ensure!(
        matches!(sampling.as_str(), "" | "--no-sampling"),
        Rejection("invalid profile sampling option".into())
    );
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
    let prefix = measurement_prefix(mount, root)?;
    ensure!(
        file.ends_with(".wasm") || file.starts_with(&prefix),
        Rejection("source outside profile root".into())
    );
    let mapped = !file.ends_with(".wasm") && args.len() >= 9;
    let bytes = if mapped {
        let out = if compiler == "work.wasm" {
            "result.wasm"
        } else {
            "work.wasm"
        };
        let request = [compiler.as_str(), "mapped", &file, "-o", out].map(String::from);
        compile_under(&mount.disk, &request, &prefix)?
            .get(out)?
            .to_vec()
    } else {
        artifact(&mount.disk, &compiler, &prefix, &file, false, "")?
    };
    let mut result = crate::measure::profile_guest(
        &bytes,
        (name, literals),
        count.parse()?,
        format,
        profile.is_some(),
        mapped.then_some(&Default::default()),
        sampling.is_empty(),
    )?;
    // The shell publishes its disk only on success. Stage both artifacts
    // before showing the report, including when a quota rejects a write.
    if let Some(path) = profile {
        save_output(&mut mount.disk, &path, std::mem::take(&mut result.pprof))?;
    }
    if let Some(path) = output {
        save_output(&mut mount.disk, &path, result.json.as_bytes().to_vec())?;
    }
    result.print();
    Ok(0)
}
