//! Resolve only the inputs named by the shell. Keep compiler writes in
//! disposable snapshots, including when a user selects a private compiler.
use super::{compile_private, resolve, Disk, Mount};
use anyhow::{bail, ensure, Result};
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

pub(super) fn run(mount: &mut Mount, args: &[String]) -> Result<u32> {
    let [_, program, file, implementation, external, iterations, samples, seed, limit, format, report] =
        args
    else {
        bail!("invalid measurement request")
    };
    let local = |s: &str| resolve(&mount.disk, &mount.cwd, s);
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
    let output = if report.is_empty() {
        None
    } else {
        let name = local(report)?;
        ensure!(name.ends_with(".json"), "expected JSON report");
        Some(name)
    };
    let suite = artifact(&mount.disk, &compiler, &file, true, &extra)?;
    let start = Instant::now();
    let bytes = artifact(&mount.disk, &compiler, &target, false, "")?;
    let build = (!target.ends_with(".wasm")).then(|| start.elapsed().as_nanos() as u64);
    let (status, json) = crate::measure::measure_guest(
        &bytes,
        &suite,
        build,
        [iterations, samples, seed, limit, format],
    )?;
    if let Some(path) = output {
        if status == 0 {
            mount.disk.insert(&path, json)?;
        }
    }
    Ok(status)
}
