// The standard printing macros panic on a closed stream. Route CLI text
// through the same checked writer as raw output and protocol replies.
macro_rules! print {
    ($($arg:tt)*) => { crate::output::print(format_args!($($arg)*)) };
}
macro_rules! println {
    ($($arg:tt)*) => { print!("{}\n", format_args!($($arg)*)) };
}
macro_rules! eprintln {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr().lock(), $($arg)*);
    }};
}

mod build_cache;
mod compiler;
mod disk;
mod disk_wasi;
mod help;
mod host;
mod library;
mod local_cache;
mod measure;
#[cfg(feature = "native-operator-profiles")]
mod native_operator;
mod output;
mod proof;
mod source;
mod suite;
mod test_cache;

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

// Do not consume a following option as the file to overwrite. A literal
// dash-leading filename can be written as ./-name. Export names and guest
// arguments are separate operands and can start with a dash.
fn output_path(flag: &str, value: String) -> Result<PathBuf> {
    ensure!(
        !value.is_empty() && !value.starts_with('-'),
        "missing value for {flag}"
    );
    Ok(value.into())
}

// Path::file_name ignores trailing separators and "." components. Keep
// the distinction between a filename and a path requiring a directory.
fn terminal_file_name(path: &Path) -> Option<&std::ffi::OsStr> {
    path.file_name().filter(|name| {
        path.as_os_str()
            .as_encoded_bytes()
            .ends_with(name.as_encoded_bytes())
    })
}

// Only absence allows creating a new output. Permission or I/O errors
// while reading the link must still stop the entire output batch.
fn output_link(target: std::io::Result<PathBuf>) -> std::io::Result<Option<PathBuf>> {
    match target {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        other => other.map(Some),
    }
}

// Resolve aliases before creating an output. A dangling symlink may
// become an alias as soon as another output is written.
fn destination(path: &Path) -> Result<PathBuf> {
    let mut current = env::current_dir()?.join(path);
    loop {
        if current.try_exists()? {
            return Ok(current.canonicalize()?);
        }
        let parent = current.parent().context("missing output directory")?;
        let Some(target) = output_link(fs::read_link(&current))? else {
            let name = terminal_file_name(&current)
                .with_context(|| format!("write {}: expected a file path", path.display()))?;
            return Ok(parent.canonicalize()?.join(name));
        };
        current = parent.join(target);
    }
}

#[test]
fn an_unreadable_link_is_not_a_free_destination() -> Result<()> {
    use std::io::ErrorKind;
    let name = PathBuf::from("output.wasm");
    assert_eq!(output_link(Ok(name.clone()))?, Some(name));
    assert_eq!(output_link(Err(ErrorKind::NotFound.into()))?, None);
    for kind in [ErrorKind::PermissionDenied, ErrorKind::Interrupted] {
        assert_eq!(output_link(Err(kind.into())).unwrap_err().kind(), kind);
    }
    Ok(())
}

// Reject unusable destinations before any output is written. Keep the
// caller's spelling in diagnostics, even if it resolves through a link.
fn protect_output(path: &Path, resolved: &Path) -> Result<()> {
    ensure!(
        terminal_file_name(path).is_some() && !resolved.is_dir(),
        "write {}: expected a file path",
        path.display()
    );
    // Canonicalization alone cannot tell whether two names share an inode.
    #[cfg(unix)]
    if resolved.is_file() {
        use std::os::unix::fs::MetadataExt;
        ensure!(
            resolved.metadata()?.nlink() <= 1,
            "refusing to overwrite input through a hard link"
        );
    }
    Ok(())
}

fn binary(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == "wasm")
}

// Resolve before reading inline cases. An atomic save can change what
// the entry path points to before the original file reaches EOF.
// Distinct source paths with identical text can link differently.
fn inline_target<'a>(entry: &Path, target: Option<&'a Path>) -> Option<&'a Path> {
    let target = target?;
    if binary(target) {
        return Some(target);
    }
    // Path equality alone also matches "file/" and "file/.", which
    // cannot be opened when "file" is an ordinary source file.
    let same = entry.as_os_str() == target.as_os_str()
        || entry
            .canonicalize()
            .ok()
            .zip(target.canonicalize().ok())
            .is_some_and(|(entry, other)| entry == other);
    (!same).then_some(target)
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
// Selecting a profile is a request, never host authorization. This closed
// transport type is intentionally separate from the trusted execution profile.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RequestedWasmProfile {
    Deterministic,
    RelaxedSimd,
    Exceptions,
    Memory64,
    Gc,
}

impl RequestedWasmProfile {
    fn parse(value: &str) -> Result<Self> {
        match value {
            "deterministic" => Ok(Self::Deterministic),
            "relaxed-simd" => Ok(Self::RelaxedSimd),
            "exceptions" => Ok(Self::Exceptions),
            "memory64" => Ok(Self::Memory64),
            "gc" => Ok(Self::Gc),
            _ => {
                bail!("expected --wasm-profile deterministic, relaxed-simd, exceptions, memory64 or gc")
            }
        }
    }
}

// The embedded adapter exceeds CreateProcessW's entire command line budget.
// Pass its two fixed pieces in the child's Unicode environment. Keep stdin,
// argv and exit handling unchanged, and never load JS from the workspace.
fn agent_command() -> std::process::Command {
    use sha2::{Digest, Sha256};

    const AI: &str = concat!(
        "const bundledAI = (() => { const module = {};\n",
        include_str!("../scripts/ai.cjs"),
        "\nreturn module.exports; })();\n",
    );
    const AGENT: &str = concat!(
        include_str!("../scripts/agent.cjs"),
        "\nmain(process.argv.slice(1)).then(code=>{process.exitCode=code;});",
    );
    // UTF-8 byte length bounds UTF-16 units. Leave room for the variable names.
    const _: () = assert!(AI.len() < 32_000 && AGENT.len() < 32_000);
    let digest = Sha256::new()
        .chain_update(AI)
        .chain_update(AGENT)
        .finalize();
    // Only the digest comes from the executable's command line. Verify the
    // exact embedded source and remove both values before running any adapter.
    let loader = format!(
        r#"const code = process.env.WATT_INTERNAL_AI + process.env.WATT_INTERNAL_AGENT;
delete process.env.WATT_INTERNAL_AI;
delete process.env.WATT_INTERNAL_AGENT;
if (require('node:crypto').createHash('sha256').update(code).digest('hex') !== '{digest:x}')
    throw new Error('Invalid bundled agent');
Function('require', 'module', code)(require, module);"#
    );
    let mut node = std::process::Command::new("node");
    node.env_remove("NODE_OPTIONS")
        .env("WATT_INTERNAL_AI", AI)
        .env("WATT_INTERNAL_AGENT", AGENT)
        .args(["-e", &loader, "--"]);
    node
}

// Dispatch the internal generation gate before ordinary CLI option parsing.
fn cli(args: Vec<String>) -> Result<u8> {
    #[cfg(target_os = "linux")]
    if args
        .first()
        .is_some_and(|arg| arg == "--watt-generation-gate")
    {
        ensure!(args.len() == 1, "operator gate takes no arguments");
        build_jobs::generation_supervisor::serve_self()?;
        return Ok(0);
    }
    #[cfg(target_os = "linux")]
    if let Some(action) = build_jobs::cli::select(&args)? {
        return build_jobs::cli::execute(action);
    }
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
    // Proposal retries and session history still differ. See BACKLOG.md WATT-038 and WATT-039.
    if matches!(
        command.as_str(),
        "index" | "generate" | "optimize" | "explain"
    ) || (command == "review"
        && args
            .as_slice()
            .first()
            .is_some_and(|s| s == "--architecture"))
    {
        // Bundle the trusted adapter. Never resolve a script from the project.
        // Ordinary builds and guest programs never start this optional host.
        let status = agent_command()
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
    if command == "library" {
        library::cli(&args.collect::<Vec<_>>())?;
        return Ok(0);
    }
    if command == "disk" {
        disk::cli(&args.collect::<Vec<_>>())?;
        return Ok(0);
    }
    // Job options have already been dispatched. Ordinary file names remain valid here.
    let mut proof = proof::Options::default();
    let can_verify = matches!(command.as_str(), "prove" | "verify" | "build");
    let mut verifying = matches!(command.as_str(), "prove" | "verify");
    let mut no_cache = false;
    let mut verify_cache = false;
    let mut strip_custom = false;
    let mut interleave = None;
    let mut image = None;
    let mut input = None;
    let mut root = None;
    let mut wasm_profile = RequestedWasmProfile::Deterministic;
    let mut wasi = false;
    let mut shell = false;
    let mut git = false;
    let mut ai = None;
    let mut ai_command = None;
    let mut requests = None;
    let mut guest_args = Vec::new();
    let mut output = None;
    let mut target = None;
    let mut report = None;
    let mut compare = None;
    let mut invoke = None;
    let mut emit = false;
    let mut external = None;
    let mut coverage = false;
    let mut flags = std::collections::BTreeSet::new();
    while let Some(arg) = args.next() {
        ensure!(
            !arg.starts_with('-') || flags.insert(arg.clone()),
            "duplicate argument {arg}"
        );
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
            flag if command == "build" && flag.starts_with("--interleave=") => {
                ensure!(interleave.is_none(), "duplicate --interleave policy");
                interleave = Some(compiler::interleave::Policy::parse(
                    &flag["--interleave=".len()..],
                )?);
            }
            "--strip-custom" if command == "build" => strip_custom = true,
            "--no-cache" if matches!(command.as_str(), "build" | "test") => no_cache = true,
            "--verify-cache" if matches!(command.as_str(), "build" | "test") => verify_cache = true,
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
            "--wasm-profile" if command == "run" => {
                wasm_profile = RequestedWasmProfile::parse(&value()?)?;
            }
            "--wasi" if command == "run" && !wasi => wasi = true,
            "--allow-git" if command == "run" => git = true,
            "--allow-ai" if command == "run" && ai.is_none() => ai = Some(value()?),
            "--ai-requests" if command == "run" => {
                let limit: u8 = value()?.parse().context("expected --ai-requests 1..32")?;
                ensure!((1..=32).contains(&limit), "expected --ai-requests 1..32");
                requests = Some(limit);
            }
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
            "-o" if matches!(command.as_str(), "build" | "test" | "prove") => {
                output = Some(output_path(&arg, value()?)?)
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
            "--report" if command == "test" || can_verify => {
                report = Some(output_path(&arg, value()?)?)
            }
            "--compare" if command == "test" || can_verify => {
                compare = Some(PathBuf::from(value()?))
            }
            _ if !arg.starts_with('-') && input.is_none() => input = Some(PathBuf::from(arg)),
            _ => bail!("unexpected argument {arg:?} for watt {command}"),
        }
    }
    ensure!(
        !(no_cache && verify_cache),
        "cannot combine --no-cache and --verify-cache"
    );
    ensure!(
        !verifying || !verify_cache,
        "--verify-cache is for ordinary builds"
    );
    ensure!(
        !verifying || !strip_custom,
        "--strip-custom cannot change the final Wasm covered by a certificate"
    );
    ensure!(
        !verify_cache || image.is_none(),
        "--verify-cache requires native files"
    );
    let interleave = interleave.unwrap_or_default();
    ensure!(
        !verifying || !interleave.enabled(),
        "--interleave cannot change the final Wasm covered by a certificate"
    );
    let path = input.context("missing input file")?;
    // The ordinary CLI has no operator capability.
    // The separately built operator executable uses its own closed entrypoint.
    // Reject incompatible routes and missing authority before reading input,
    // creating a disk, compiling, or entering any deterministic cache.
    if wasm_profile == RequestedWasmProfile::RelaxedSimd {
        ensure!(
            binary(&path)
                && image.is_none()
                && root.is_none()
                && !wasi
                && !shell
                && !git
                && ai.is_none()
                && ai_command.is_none()
                && requests.is_none(),
            "relaxed-simd requires a pure native .wasm run without host or disk grants"
        );
        bail!("relaxed-simd is not authorized by the native host operator");
    }
    if wasm_profile == RequestedWasmProfile::Gc {
        // Only the private companion can mint a raw GC grant. Never pass
        // an ordinary request through to the compiler or a host adapter.
        bail!("gc is not authorized by the native host operator");
    }
    if wasm_profile == RequestedWasmProfile::Memory64 {
        ensure!(
            binary(&path)
                && image.is_none()
                && root.is_none()
                && !wasi
                && !shell
                && !git
                && ai.is_none()
                && ai_command.is_none()
                && requests.is_none(),
            "memory64 requires a pure native .wasm run without host or disk grants"
        );
        bail!("memory64 is not authorized by the native host operator");
    }
    if wasm_profile == RequestedWasmProfile::Exceptions {
        ensure!(
            image.is_none() && root.is_none() && !shell && !git && ai.is_none()
                && ai_command.is_none() && requests.is_none()
                && (!wasi || (binary(&path) && invoke.is_none())),
            "exceptions require a native pure run or direct WASI command without host or disk grants"
        );
        bail!("exceptions are not authorized by the native host operator");
    }
    ensure!(
        requests.is_none() || matches!(ai_command.as_deref(), Some("generate" | "optimize")),
        "--ai-requests requires --ai-command generate or optimize"
    );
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
    ensure!(!git || shell, "--allow-git requires --shell");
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
        return host::command(
            &path,
            &guest_args,
            workspace,
            shell,
            host::CommandGrants {
                provider: ai,
                child: ai_command,
                requests: requests.unwrap_or(1),
                git,
            },
        );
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
    let explicit_root = root.is_some();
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
        protect_output(file, &dest)?;
        destinations.push(dest);
    }
    let workspace = compiler::Workspace {
        root: &root,
        outputs: &destinations,
    };
    if verifying {
        return proof.run(
            &command,
            &path,
            workspace,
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
            let (entry, root) = compiler::scoped_entry(&path, &root)?;
            let text =
                fs::read_to_string(&entry).with_context(|| format!("source {}", path.display()))?;
            if !source::spec::check_if_suite(text.as_str().into(), &path.to_string_lossy())? {
                compiler::snapshot(&entry, &root, Some(&text))?;
            }
        }
        "check" => compiler::validate_for_build(&load(&path, &root)?)?,
        "build" => {
            let output = output.context("build requires -o")?;
            let cache = build_cache::Options::from_host(no_cache, verify_cache)?;
            // Cache and compare the complete artifact, even for stripped output.
            let mut bytes = compiler::build_artifact(&path, workspace, cache)?;
            if strip_custom {
                compiler::validate_for_build(&bytes)?;
                bytes = compiler::hints::strip_custom(&bytes)?;
            }
            if interleave.enabled() {
                if strip_custom {
                    compiler::validate_for_build(&bytes)?;
                }
                bytes = compiler::interleave::apply_validated(bytes, &interleave)?;
            }
            write(&output, &bytes)?;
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
                explicit_root,
                target,
                no_cache,
                verify_cache,
            }
            .run(&path, workspace);
        }
    }
    Ok(0)
}

fn main() -> ExitCode {
    #[cfg(feature = "native-operator-profiles")]
    if env!("CARGO_BIN_NAME") == "watt-native-profile" {
        return native_operator::main();
    }
    let mut args = env::args_os().skip(1).peekable();
    let hint = args
        .peek()
        .and_then(|arg| arg.to_str())
        .filter(|s| help::known(s))
        .map(str::to_owned);
    let parsed = args
        .map(|arg| {
            arg.into_string()
                .ok()
                .context("expected UTF-8 command arguments")
        })
        .collect::<Result<Vec<_>>>();
    match output::finish(parsed.and_then(cli)) {
        Ok(status) => ExitCode::from(status),
        Err(error) => ExitCode::from(output::command_error(&error, hint.as_deref())),
    }
}

#[cfg(target_os = "linux")]
pub mod build_jobs;

#[cfg(all(feature = "native-threads", test, target_os = "linux"))]
#[path = "thread_pair/main.rs"]
mod thread_pair;
