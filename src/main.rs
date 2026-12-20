#![forbid(unsafe_code)]

mod compiler;
mod disk;
mod disk_wasi;
mod host;
mod source;
mod suite;

use anyhow::{bail, ensure, Context, Result};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use suite::Report;

const HELP: &str = "WATT seed compiler (C0)

  watt doc SOURCE [--format markdown|json|tasks] [--external FILE] [--strict]
  watt lint SOURCE [--json] [--strict]
  watt fmt SOURCE [--check | --write]
  watt query SOURCE [--symbol NAME] [--select QUERY]
  watt patch SOURCE PATCH.json [--write] [--json]
  watt tool PROGRAM.wasm SOURCE [--disk DISK] [--write]
  watt expand SOURCE [--unfused] [--json]
  watt repl
  watt lsp
  watt check SOURCE
  watt build SOURCE -o MODULE.wasm
  watt run [--disk DISK] MODULE [--invoke main]
  watt run --shell --disk DISK SHELL.wasm -- [ARGS...]
  watt run --wasi [--root DIR | --disk DISK] COMMAND.wasm -- [ARGS...]
  watt test SOURCE [--target MODULE]
  watt test --emit-wasm SOURCE -o SUITE.wasm [--report FILE] [--compare OLD]
  watt test [--disk DISK] SUITE.wasm --target MODULE
  watt disk create [--dir] DISK [HOST_FILE...]
  watt disk put DISK GUEST_PATH HOST_FILE
  watt disk list DISK
  watt disk cat DISK GUEST_PATH

DISK is an image or a directory initialized with disk create --dir.
Directory disks store /home paths as ordinary files under DISK/files/.
MODULE accepts .wat, .watt or .wasm. Use --root DIR to set the workspace
for source imports (default: current directory). WASI has no filesystem
access unless --root or --disk grants /home. With --disk, modules must
be .wasm files on the disk. WASI returns the guest
exit status. For other commands, exit 1 means a failed
expectation. Exit 2 means a build, setup or execution error.";

fn read(path: &Path) -> Result<Vec<u8>> {
    fs::read(path).with_context(|| format!("read {}", path.display()))
}

fn write(path: &Path, bytes: &[u8]) -> Result<()> {
    fs::write(path, bytes).with_context(|| format!("write {}", path.display()))
}

// Resolve existing aliases and normalize the parent of a new output file.
fn destination(path: &Path) -> Result<PathBuf> {
    if path.try_exists()? {
        return Ok(path.canonicalize()?);
    }
    let path = env::current_dir()?.join(path);
    let parent = path.parent().context("missing output directory")?;
    Ok(parent
        .canonicalize()?
        .join(path.file_name().context("missing output name")?))
}

fn binary(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == "wasm")
}

fn load(path: &Path, root: &Path) -> Result<Vec<u8>> {
    if binary(path) {
        read(path)
    } else {
        Ok(compiler::build(path, root)?.wasm)
    }
}

fn module_name(path: &Path) -> Result<&str> {
    ensure!(binary(path), "disk execution requires a .wasm module");
    path.to_str().context("invalid module path")
}

fn cli() -> Result<u8> {
    let mut args = env::args().skip(1);
    let command = args.next().unwrap_or_default();
    if matches!(command.as_str(), "" | "-h" | "--help") {
        println!("{HELP}");
        return Ok(0);
    }
    if matches!(
        command.as_str(),
        "doc" | "lint" | "fmt" | "query" | "patch" | "tool" | "expand" | "repl" | "lsp"
    ) {
        return source::tools::cli(&command, args.collect());
    }
    if command == "disk" {
        disk::cli(&args.collect::<Vec<_>>())?;
        return Ok(0);
    }
    let mut image = None;
    let mut input = None;
    let mut root = None;
    let mut wasi = false;
    let mut shell = false;
    let mut guest_args = Vec::new();
    let mut output = None;
    let mut target = None;
    let mut report = None;
    let mut compare = None;
    let mut invoke = None;
    let mut emit = false;
    while let Some(arg) = args.next() {
        let mut value = || {
            args.next()
                .with_context(|| format!("missing value for {arg}"))
        };
        match arg.as_str() {
            "--disk" if command == "run" || command == "test" => {
                image = Some(PathBuf::from(value()?))
            }
            "--root" => root = Some(PathBuf::from(value()?)),
            "--wasi" if command == "run" && !wasi => wasi = true,
            "--shell" if command == "run" && !wasi => {
                shell = true;
                wasi = true;
            }
            "--" if wasi => {
                guest_args.extend(args);
                break;
            }
            "-o" if command == "build" || command == "test" => {
                output = Some(PathBuf::from(value()?))
            }
            "--invoke" if command == "run" => invoke = Some(value()?),
            "--emit-wasm" if command == "test" => emit = true,
            "--target" if command == "test" => target = Some(PathBuf::from(value()?)),
            "--report" if command == "test" => report = Some(PathBuf::from(value()?)),
            "--compare" if command == "test" => compare = Some(PathBuf::from(value()?)),
            _ if !arg.starts_with('-') && input.is_none() => input = Some(PathBuf::from(arg)),
            _ => bail!("unexpected argument {arg:?}\n{HELP}"),
        }
    }
    let path = input.context("missing input file")?;
    ensure!(
        image.is_none() || root.is_none(),
        "cannot combine --root and --disk"
    );
    if wasi {
        ensure!(
            invoke.is_none() && binary(&path),
            "WASI requires a .wasm command with _start"
        );
        ensure!(!shell || image.is_some(), "--shell requires --disk");
        let workspace = match image {
            Some(image) => host::Workspace::Image(disk::Disk::open(&image)?),
            None => host::Workspace::Host(root.as_deref()),
        };
        return host::command(&path, &guest_args, workspace, shell);
    }
    if let Some(image) = image {
        ensure!(
            !emit && output.is_none() && report.is_none() && compare.is_none(),
            "run the guest compiler to emit a suite on a disk"
        );
        let disk = disk::Disk::open(&image)?;
        let module = disk.get(module_name(&path)?)?;
        if command == "test" {
            let target = target.context("a compiled suite requires --target")?;
            return Ok(u8::from(!host::test(
                module,
                disk.get(module_name(&target)?)?,
            )?));
        }
        println!(
            "{}",
            host::run(module, invoke.as_deref().unwrap_or("main"))?
        );
        return Ok(0);
    }
    let root = root.unwrap_or_else(|| PathBuf::from("."));
    let mut destinations = Vec::new();
    for file in output.iter().chain(&report) {
        let dest = destination(file).with_context(|| format!("output {}", file.display()))?;
        ensure!(dest != destination(&path)?, "refusing to overwrite input");
        ensure!(
            !destinations.contains(&dest),
            "report and suite need different output files"
        );
        destinations.push(dest);
    }
    match command.as_str() {
        "check" => compiler::validate(&load(&path, &root)?)?,
        "build" => {
            let output = output.context("build requires -o")?;
            write(&output, &compiler::build(&path, &root)?.wasm)?;
        }
        "run" => println!(
            "{}",
            host::run(&load(&path, &root)?, invoke.as_deref().unwrap_or("main"))?
        ),
        "test" if emit => {
            ensure!(target.is_none(), "cannot combine --emit-wasm with --target");
            let output = output.context("--emit-wasm requires -o")?;
            let build = compiler::build(&path, &root)?;
            let bytes = suite::emit(&build.tests)?;
            let current = Report::new(build.tests, &bytes, &build.wasm);
            if let Some(old) = compare {
                current.compare(&serde_json::from_slice(&read(&old)?)?);
            }
            write(&output, &bytes)?;
            if let Some(report) = report {
                write(&report, &serde_json::to_vec_pretty(&current)?)?;
            }
        }
        "test" => {
            ensure!(
                output.is_none() && report.is_none() && compare.is_none(),
                "use --emit-wasm for suite output or comparison"
            );
            let (suite, implementation) = if binary(&path) {
                (read(&path)?, None)
            } else {
                let build = compiler::build(&path, &root)?;
                (suite::emit(&build.tests)?, Some(build.wasm))
            };
            let implementation = match target {
                Some(file) => load(&file, &root)?,
                None => implementation.context("a compiled suite requires --target")?,
            };
            return Ok(u8::from(!host::test(&suite, &implementation)?));
        }
        _ => bail!("unknown command {command:?}\n{HELP}"),
    }
    Ok(0)
}

fn main() -> ExitCode {
    match cli() {
        Ok(status) => ExitCode::from(status),
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::from(2)
        }
    }
}
