#![forbid(unsafe_code)]

mod compiler;
mod disk;
mod disk_wasi;
mod help;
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

fn read(path: &Path) -> Result<Vec<u8>> {
    fs::read(path).with_context(|| format!("read {}", path.display()))
}

fn write(path: &Path, bytes: &[u8]) -> Result<()> {
    fs::write(path, bytes).with_context(|| format!("write {}", path.display()))
}

// Resolve existing aliases and normalize the parent of a new output file.
fn destination(path: &Path) -> Result<PathBuf> {
    // TODO: Compare existing file identities too. A hard link to the entry
    // passes the canonical path check and build -o replaces both names.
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
    let args: Vec<_> = env::args().skip(1).collect();
    if help::show(&args)? {
        return Ok(0);
    }
    let mut args = args.into_iter();
    let command = args.next().context("missing command")?;
    if matches!(
        command.as_str(),
        "doc" | "lint" | "fmt" | "query" | "patch" | "tool" | "expand" | "repl" | "lsp"
    ) {
        return source::tools::cli(&command, args.collect());
    }
    if matches!(
        command.as_str(),
        "index" | "generate" | "optimize" | "explain"
    ) {
        // Bundle the trusted adapter. Never resolve a script from the project.
        // Ordinary builds and guest programs never start this optional host.
        let status = std::process::Command::new("node")
            .env_remove("NODE_OPTIONS")
            .arg("-e")
            .arg(concat!(
                "const bundledAI = (() => { const module = {};\n",
                include_str!("../scripts/ai.cjs"),
                "\nreturn module.exports; })();\n",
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
    let mut ai = None;
    let mut ai_command = None;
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
            "--allow-ai" if command == "run" && ai.is_none() => ai = Some(value()?),
            "--ai-command" if command == "run" && ai_command.is_none() => {
                ai_command = Some(value()?)
            }
            "--shell" if command == "run" && !wasi => {
                shell = true;
                wasi = true;
            }
            "--" if wasi => {
                guest_args.extend(args);
                break;
            }
            // TODO: Reject repeated single-value options consistently. Two -o paths
            // silently use the last, as do --invoke missing --invoke main.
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
            _ => bail!("unexpected argument {arg:?} for watt {command}"),
        }
    }
    let path = input.context("missing input file")?;
    ensure!(
        ai_command.is_none() || (shell && ai.is_some()),
        "--ai-command requires --shell and --allow-ai"
    );
    ensure!(
        ai.is_none() || (wasi && root.is_none()),
        "--allow-ai requires --wasi or --shell without --root"
    );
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
        return host::command(&path, &guest_args, workspace, shell, ai, ai_command);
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
        // TODO: Protect transitive sources too. In a copy of examples/link,
        // build src/main.watt -o lib/math.watt replaces the imported library.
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
        _ => {
            ensure!(command == "test", "unknown command {command:?}");
            return suite::command::Options {
                emit,
                output,
                report,
                compare,
                external,
                coverage,
                target,
            }
            .run(&path, &root);
        }
    }
    Ok(0)
}

fn main() -> ExitCode {
    match cli() {
        Ok(status) => ExitCode::from(status),
        Err(error) => {
            eprintln!("error: {error:#}");
            if let Some(command) = env::args().nth(1).filter(|s| help::known(s)) {
                eprintln!("Try 'watt {command} --help' for usage and an example.");
            }
            ExitCode::from(2)
        }
    }
}
