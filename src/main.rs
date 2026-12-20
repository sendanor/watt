#![forbid(unsafe_code)]

mod compiler;
mod disk;
mod disk_wasi;
mod host;
mod measure;
mod proof;
mod source;
mod suite;

use anyhow::{bail, ensure, Context, Result};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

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
  watt review SOURCE
  watt index FILE... [--root DIR] [--json]
  watt generate TASK --output FILE --suite CHECKS [--use LIB] [--claims SPEC]
  watt optimize FILE --suite CHECKS --benchmark SUITE [--claims SPEC]
  Both accept --mock FILE or --openai MODEL, --write, --root DIR and --json.
  watt optimize --target cpu --baseline REPORT --mock-candidates FILE
  watt bench SOURCE [--suite FILE] [--iterations N] [--samples N] [--seed N]
  watt bench SOURCE --emit-wasm -o HARNESS.wasm
  watt bench SUITE --target MODULE [--max-ns N] [--baseline REPORT] [--baseline-target MODULE]
  watt bench --recheck REPORT --max-ns N
  watt profile SOURCE [--invoke main] [--iterations N] [--pprof FILE] [--no-sampling]
  Measurement commands also accept --json, --report FILE and --root DIR.
  watt check SOURCE
  watt prove SOURCE|MODULE [--claims SPEC] [--scope ir|wasm] -o CERTIFICATE
  watt verify SOURCE|MODULE [--claims SPEC] [--certificate FILE] [--scope ir|wasm]
  watt build SOURCE -o MODULE.wasm [--require-verified --certificate FILE [--claims SPEC]]
  Proof commands also accept --json, --report FILE and --compare REPORT.
  watt run [--disk DISK] MODULE [--invoke main]
  watt run --shell --disk DISK SHELL.wasm -- [ARGS...]
  watt run --wasi [--root DIR | --disk DISK] COMMAND.wasm -- [ARGS...]
  watt test SOURCE [--suite FILE] [--coverage] [--target MODULE] [--report FILE]
  watt test TESTS.watt --impl MODULE
  watt test --emit-wasm SOURCE -o SUITE.wasm [--report FILE] [--compare OLD]
  watt test [--disk DISK] SUITE.wasm --target MODULE
  watt disk create [--dir] DISK [HOST_FILE...]
  watt disk snapshot DISK
  watt disk put DISK GUEST_PATH HOST_FILE [--revision SHA256]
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
    if matches!(command.as_str(), "index" | "generate" | "optimize") {
        // Bundle the trusted adapter. Never resolve a script from the project.
        // Ordinary builds and guest programs never start this optional host.
        let status = std::process::Command::new("node")
            .env_remove("NODE_OPTIONS")
            .arg("-e")
            .arg(concat!(
                include_str!("../scripts/agent.cjs"),
                "\nmain(process.argv.slice(1)).then(code=>{process.exitCode=code;});"
            ))
            .arg("--")
            .arg(env::current_exe()?)
            .arg(command)
            .args(args)
            .status()
            .context("start Node.js 24 agent host")?;
        return Ok(status.code().unwrap_or(2) as u8);
    }
    if matches!(command.as_str(), "bench" | "profile") {
        return measure::cli(&command, args.collect());
    }
    if command == "disk" {
        disk::cli(&args.collect::<Vec<_>>())?;
        return Ok(0);
    }
    let mut proof = proof::Options::default();
    let can_verify = matches!(command.as_str(), "prove" | "verify" | "build");
    let mut verifying = matches!(command.as_str(), "prove" | "verify");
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
    let mut external = None;
    let mut coverage = false;
    while let Some(arg) = args.next() {
        let mut value = || {
            args.next()
                .with_context(|| format!("missing value for {arg}"))
        };
        if can_verify
            && matches!(
                arg.as_str(),
                "--require-verified"
                    | "--claims"
                    | "--scope"
                    | "--json"
                    | "--certificate"
                    | "--report"
                    | "--compare"
            )
        {
            verifying = true;
        }
        match arg.as_str() {
            "--require-verified" if command == "build" => proof.require = true,
            "--claims" if can_verify && proof.claims.is_none() => {
                proof.claims = Some(PathBuf::from(value()?))
            }
            "--certificate" if can_verify && proof.certificate.is_none() => {
                proof.certificate = Some(PathBuf::from(value()?))
            }
            "--json" if can_verify => proof.json = true,
            "--scope" if can_verify && proof.scope.is_none() => {
                proof.scope = Some(match value()?.as_str() {
                    "wasm" => proof::Scope::Wasm,
                    "ir" => proof::Scope::Ir,
                    _ => bail!("expected --scope ir or wasm"),
                })
            }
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
            "-o" if matches!(command.as_str(), "build" | "test" | "prove") => {
                output = Some(PathBuf::from(value()?))
            }
            "--invoke" if command == "run" => invoke = Some(value()?),
            "--emit-wasm" if command == "test" => emit = true,
            "--suite" if command == "test" && external.is_none() => {
                external = Some(PathBuf::from(value()?))
            }
            "--coverage" if command == "test" => coverage = true,
            "--target" | "--impl" if command == "test" && target.is_none() => {
                target = Some(PathBuf::from(value()?))
            }
            "--report" if command == "test" || can_verify => report = Some(PathBuf::from(value()?)),
            "--compare" if command == "test" || can_verify => {
                compare = Some(PathBuf::from(value()?))
            }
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
            !emit
                && !coverage
                && external.is_none()
                && output.is_none()
                && report.is_none()
                && compare.is_none(),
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
        for input in std::iter::once(&path)
            .chain(&external)
            .chain(&target)
            .chain(&proof.claims)
            .chain(&proof.certificate)
            .chain(&compare)
        {
            ensure!(dest != destination(input)?, "refusing to overwrite input");
        }
        ensure!(
            !destinations.contains(&dest),
            "report and suite need different output files"
        );
        destinations.push(dest);
    }
    if verifying {
        return proof.run(
            &command,
            &path,
            &root,
            output.as_deref(),
            report.as_deref(),
            compare.as_deref(),
        );
    }
    match command.as_str() {
        "review" => {
            let reviewed = source::spec::review(&fs::read_to_string(&path)?)?;
            println!("{reviewed}");
        }
        "check" if !binary(&path) => {
            let text =
                fs::read_to_string(&path).with_context(|| format!("source {}", path.display()))?;
            if source::spec::is_suite(&text)? {
                source::spec::check(&text, &path.to_string_lossy())?;
            } else {
                compiler::snapshot(&path, &root, Some(&text))?;
            }
        }
        "check" => compiler::validate(&load(&path, &root)?)?,
        "build" => {
            let output = output.context("build requires -o")?;
            write(&output, &compiler::build(&path, &root)?.wasm)?;
        }
        "run" => println!(
            "{}",
            host::run(&load(&path, &root)?, invoke.as_deref().unwrap_or("main"))?
        ),
        "test" => {
            return suite::command::Options {
                emit,
                output,
                report,
                compare,
                external,
                coverage,
                target,
            }
            .run(&path, &root)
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
