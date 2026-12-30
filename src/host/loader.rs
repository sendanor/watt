//! Synchronous disk-only loader. A child can never grant itself a loader.
use super::{execute, Command, Disk, Mount, Role, Workspace};
use anyhow::{bail, ensure, Context, Result};
use wasmtime::{Caller, Linker, Memory};

mod author;
mod benchmark;
mod editor;
mod explain;
mod git;
mod index;
mod origin;

const ABI: &str = "watt_host_v1";

pub(super) fn allows(role: Role, module: &str, name: &str) -> bool {
    module == ABI
        && matches!(
            (role, name),
            (Role::Shell, "launch") | (Role::Child, "name")
        )
}

fn memory(caller: &mut Caller<'_, Command>) -> Result<Memory> {
    caller
        .get_export("memory")
        .and_then(|e| e.into_memory())
        .context("missing guest memory")
}

fn name(mut caller: Caller<'_, Command>, index: u32, out: u32) -> Result<u32> {
    let memory = memory(&mut caller)?;
    let (bytes, state) = memory.data_and_store_mut(&mut caller);
    let listing = &state.mount.as_ref().context("missing disk")?.listing;
    let Some(name) = listing.get(index as usize) else {
        return Ok(0);
    };
    bytes
        .get_mut(out as usize..)
        .and_then(|tail| tail.get_mut(..name.len()))
        .context("invalid name buffer")?
        .copy_from_slice(name.as_bytes());
    Ok(name.len() as u32)
}

fn arguments(bytes: &[u8], argc: u32, argv: u32) -> Result<Vec<String>> {
    ensure!((1..=64).contains(&argc), "invalid loader argument count");
    let table = bytes
        .get(argv as usize..)
        .and_then(|tail| tail.get(..argc as usize * 4))
        .context("invalid loader argument table")?;
    let mut available = 3584;
    let mut args = Vec::new();
    for word in table.as_chunks::<4>().0 {
        let start = u32::from_le_bytes(*word) as usize;
        let arg = bytes.get(start..).context("invalid argument pointer")?;
        let n = arg
            .iter()
            .take(available)
            .position(|c| *c == 0)
            .context("invalid or oversized arguments")?;
        available -= n + 1;
        args.push(std::str::from_utf8(&arg[..n])?.into());
    }
    Ok(args)
}

// Paths always stay on the mounted disk. Check each component before
// following .. so that nonexistent and file parents cannot be traversed.
fn resolve(disk: &Disk, cwd: &str, path: &str) -> Result<String> {
    let mut base = cwd.to_owned();
    let mut parts = path.split('/');
    if path.starts_with('/') {
        parts.next();
        ensure!(parts.next() == Some("home"), "only /home is mounted");
        base.clear();
    }
    for part in parts {
        ensure!(disk.is_dir(&base), "directory not found");
        match part {
            "" | "." => {}
            ".." => {
                ensure!(!base.is_empty(), "path escapes /home");
                base.truncate(base.rfind('/').unwrap_or(0));
            }
            _ => {
                if !base.is_empty() {
                    base.push('/');
                }
                base.push_str(part);
            }
        }
    }
    ensure!(base.is_empty() || disk.accepts(&base), "invalid disk path");
    Ok(base)
}

// The native linter validates and renders the real file. The shared
// detector receives only the checked bytes, with no workspace access.
pub(crate) fn simd_hint_record(text: &str) -> Result<Vec<u8>> {
    let mut disk = Disk::new(std::path::Path::new(""))?;
    disk.insert("input.watt", text.as_bytes().to_vec())?;
    let (status, record) = source_record(
        Workspace::Scoped(disk, super::bundled_source(), None),
        &["simd-review".into(), "input.watt".into()],
    )?;
    ensure!(
        status == 0,
        "source tool failed to analyze SIMD opportunities"
    );
    Ok(record)
}

// A record is uncommitted output from a disposable source tool.
// Callers choose the tool and inputs. No AI grant follows the call.
fn record(input: Disk, args: &[String]) -> Result<(u8, Vec<u8>)> {
    source_record(Workspace::Image(input), args)
}

fn source_record(workspace: Workspace<'_>, args: &[String]) -> Result<(u8, Vec<u8>)> {
    let program = "source.wasm".as_ref();
    let (status, child) = execute(program, args, workspace, Role::Record, None)?;
    let bytes = child
        .and_then(|m| m.capture)
        .context("missing source record")?;
    Ok((status, bytes))
}

fn capability(mount: &mut Mount, args: &[String]) -> Result<u32> {
    let disk = &mut mount.disk;
    match (args[0].as_str(), &args[1..]) {
        ("disk-run" | "disk-test", [selector, file, operands @ ..]) => {
            // Resolve the executable and target in one view. Neither
            // invocation receives WASI imports or a directory handle.
            let scoped;
            let view = if selector == "/home" {
                &*disk
            } else {
                scoped = disk.scoped(&resolve(disk, &mount.cwd, selector)?)?;
                &scoped
            };
            let module = view.get(crate::module_name(file.as_ref())?)?;
            if args[0] == "disk-test" {
                ensure!(operands.len() == 1, "expected one test target");
                let target = view.get(crate::module_name(operands[0].as_ref())?)?;
                return Ok(u32::from(!super::test(module, target)?));
            }
            scalar(module, operands)?;
        }
        ("pwd", []) => println!(
            "/home{}",
            if mount.cwd.is_empty() {
                String::new()
            } else {
                format!("/{}", mount.cwd)
            }
        ),
        ("cd", paths) if paths.len() <= 1 => {
            let path = resolve(
                disk,
                &mount.cwd,
                paths.first().map_or("/home", String::as_str),
            )?;
            ensure!(disk.is_dir(&path), "directory not found");
            mount.cwd = path;
        }
        ("mkdir" | "rmdir", [name]) => {
            let path = resolve(disk, &mount.cwd, name)?;
            ensure!(
                path != mount.cwd && !mount.cwd.starts_with(&format!("{path}/")),
                "cannot remove working directory"
            );
            disk.directory_change(&path, args[0] == "mkdir")?;
        }
        ("lsp", []) => return editor::lsp(disk),
        ("repl", [_]) => {} // UI mode notification. The guest owns stdin.
        ("eval", [operation, source]) if operation == "doc" => {
            let program = std::path::Path::new("source.wasm");
            let mut input = Disk::new(std::path::Path::new(""))?;
            input.insert("source.wasm", disk.get("source.wasm")?.to_vec())?;
            input.insert("repl", source.as_bytes().to_vec())?;
            let args = ["repl", "repl"].map(String::from);
            let (status, _) = execute(
                program,
                &args,
                Workspace::Image(input),
                Role::Inspector,
                None,
            )?;
            return Ok(status.into());
        }
        ("eval", [operation, source]) if matches!(operation.as_str(), "value" | "type") => {
            let result = expression(disk, source, operation == "type")
                .unwrap_or_else(super::expression::failure);
            println!("{result}");
        }
        ("index", [mode, root, selection]) => return index::run(mount, mode, root, selection),
        ("library", ops) => {
            let workspace = Workspace::Image(disk.clone());
            let module = std::path::Path::new("library.wasm");
            let (status, child) = execute(module, ops, workspace, Role::Library, None)?;
            if status == 0 {
                *disk = child.context("missing library disk")?.disk;
            }
            return Ok(status.into());
        }
        _ => bail!(
            "unsupported host capability or invalid arguments: {}",
            args[0]
        ),
    }
    Ok(0)
}

// Only the compiler and a single scratch file exist on this ephemeral disk.
// No writes or inherited provider credentials can cross the boundary.
fn expression(disk: &Disk, source: &str, check: bool) -> Result<serde_json::Value> {
    let mut input = Disk::new(std::path::Path::new(""))?;
    input.insert("compiler.wasm", disk.get("compiler.wasm")?.to_vec())?;
    input.insert("expr.watt", source.as_bytes().to_vec())?;
    let args = ["compiler.wasm", "build", "expr.watt", "-o", "result.wasm"].map(String::from);
    let outputs = compile_private(&input, &args)?;
    super::expression::run(outputs.get("result.wasm")?, check)
}

// The scalar ABI is intentionally separate from the WASI loader.
fn scalar(bytes: &[u8], args: &[String]) -> Result<()> {
    let engine = super::engine()?;
    let module = super::load(&engine, bytes)?;
    invoke_scalar(&module, args)
}

fn scalar_arguments(
    signature: &wasmtime::FuncType,
    words: &[String],
) -> Result<Vec<wasmtime::Val>> {
    ensure!(
        signature.params().len() == words.len(),
        "wrong argument count"
    );
    let mut values = Vec::with_capacity(words.len());
    for (ty, word) in signature.params().zip(words) {
        use wasmtime::{Val, ValType};
        values.push(match ty {
            ValType::I32 => Val::I32(word.parse()?),
            ValType::I64 => Val::I64(word.parse()?),
            ValType::F32 => Val::F32(word.parse::<f32>()?.to_bits()),
            ValType::F64 => Val::F64(word.parse::<f64>()?.to_bits()),
            _ => bail!("expected scalar argument"),
        });
    }
    Ok(values)
}

fn invoke_scalar(module: &wasmtime::Module, args: &[String]) -> Result<()> {
    let (mut store, fuel) = super::pure_store(module.engine(), "WATT_RUN_FUEL")?;
    let instance = wasmtime::Instance::new(&mut store, module, &[]).map_err(fuel.on_error())?;
    // Omitting the export in WATTLE selects the same scalar call as
    // --invoke main. An explicitly empty export name is still a name.
    let (name, operands) = match args {
        [] => ("main", args),
        [name, rest @ ..] => (name.as_str(), rest),
    };
    // Shell input errors abort the command without a Wasm backtrace.
    // Keep instantiation and execution traps on the normal trap path.
    let function = instance
        .get_func(&mut store, name)
        .ok_or_else(|| Rejection("function not exported".into()))?;
    let signature = function.ty(&store);
    let values = scalar_arguments(&signature, operands).map_err(Rejection::input)?;
    let mut results = vec![wasmtime::Val::I32(0); signature.results().len()];
    function
        .call(&mut store, &values, &mut results)
        .map_err(fuel.on_error())?;
    let mut output = Vec::new();
    for value in results {
        use wasmtime::Val;
        output.push(match value {
            Val::I32(n) => n.to_string(),
            Val::I64(n) => n.to_string(),
            Val::F32(n) => f32::from_bits(n).to_string(),
            Val::F64(n) => f64::from_bits(n).to_string(),
            _ => bail!("expected scalar result"),
        });
    }
    println!("{}", output.join(" "));
    Ok(())
}

// Mode bit 3 selects an untrusted compiler for this launch only. Use
// checker permissions, discard the child disk and copy out only the named
// artifacts. Never carry a provider grant or a loader into the candidate.
fn candidate(
    mount: &mut Mount,
    mut args: Vec<String>,
    temporary: bool,
    builtin: bool,
    strip: bool,
    previous: Option<origin::Product>,
    pending: &mut Option<origin::Product>,
) -> Result<u32> {
    let scoped = if let [_, verb, file, _, _, flag, root] = args.as_slice() {
        ensure!(
            (verb == "build" || temporary && verb == "check")
                && flag == "--root"
                && !root.is_empty(),
            "invalid build grant"
        );
        let (path, prefix) = match rooted_source(mount, file, root) {
            Ok(source) => source,
            Err(error) => return Ok(crate::output::command_error(&error, Some("run")).into()),
        };
        args.truncate(5);
        args[2] = path;
        Some(prefix)
    } else {
        None
    };
    let source = match args.get(1).map(String::as_str) {
        Some("build" | "cover" | "target") if args.len() == 5 => 2,
        Some("check") if temporary && args.len() == 5 => 2,
        Some("bench") if matches!(args.len(), 6 | 8) => 3,
        Some("test") if matches!(args.len(), 6 | 8 | 10 | 12) => 3,
        _ => bail!("invalid compiler request"),
    };
    if !builtin {
        args[0] = resolve(&mount.disk, &mount.cwd, &args[0])?;
    }
    crate::module_name(args[0].as_ref())?;
    // The rooted entry is already resolved against the mount's current directory.
    let first = source + 2 * usize::from(scoped.is_some());
    for index in (first..args.len()).step_by(2) {
        args[index] = resolve(&mount.disk, &mount.cwd, &args[index])?;
    }
    let out = &args[source + 2];
    let mut extra = &args[source + 3..];
    // A suite is a read-only source in the candidate snapshot. It never
    // becomes an output grant, even when both modules and a report follow.
    if let [options @ .., flag, path] = extra {
        if flag == "--suite" {
            ensure!(
                path.ends_with(".watt") || path.ends_with(".wat"),
                "expected suite source"
            );
            extra = options;
        }
    }
    let implementation = if extra.first().is_some_and(|s| s == "--module") {
        let name = &extra[1];
        extra = &extra[2..];
        Some(name)
    } else {
        None
    };
    let report = match extra {
        [] => None,
        [flag, name] if flag == "--report" && name.ends_with(".json") => Some(name),
        _ => bail!("expected --report FILE.json"),
    };
    ensure!(
        implementation != Some(out) && out != &args[source],
        "choose distinct module and suite paths"
    );
    const RESERVED: &[&str] = &[
        "compiler.wasm",
        "tools.wasm",
        "source.wasm",
        "shell.wasm",
        "watt.wasm",
        "seed.wasm",
        "c2.wasm",
        "library.wasm",
    ];
    let binaries = std::iter::once(out).chain(implementation);
    for path in binaries.clone() {
        ensure!(path.ends_with(".wasm"), "expected .wasm output");
        ensure!(
            path != &args[0] && !RESERVED.contains(&path.as_str()),
            "choose a separate output for the candidate"
        );
    }
    if temporary
        && (matches!(args[1].as_str(), "build" | "check" | "target") || implementation.is_some())
    {
        mount.scratch = Some(mount.disk.clone());
    }
    let disk = if temporary {
        mount.scratch.as_mut().context("missing temporary build")?
    } else {
        &mut mount.disk
    };
    let outputs = compile_under(disk, &args, scoped.as_deref().unwrap_or(""))?;
    let product = origin::Product::after(previous, &args, temporary, disk, &outputs);
    for path in binaries {
        let bytes = outputs.get(path)?;
        // The compiler ran under the checker grant. Its build and check
        // products are data, even when the target needs another runtime.
        // A later run still validates the module under its own grant.
        if matches!(args[1].as_str(), "build" | "check") {
            crate::compiler::validate_for_build(bytes)?;
        } else {
            super::validate(bytes)?;
        }
        let output = if strip {
            crate::compiler::hints::strip_custom(bytes).map_err(Rejection::input)?
        } else {
            bytes.to_vec()
        };
        save_output(disk, path, output)?;
    }
    if let Some(name) = report {
        save_output(disk, name, outputs.get(name)?.to_vec())?;
    }
    *pending = product;
    Ok(0)
}

// The compiler's disposable view can accept an output that conflicts
// with the full mount. Reject the entire command, including earlier
// outputs, without attributing the disk error to a guest trap.
fn save_output(disk: &mut Disk, path: &str, bytes: Vec<u8>) -> Result<()> {
    disk.insert(path, bytes)
        .map_err(|error| Rejection(format!("write {path:?}: {error}")).into())
}

// Only named outputs may leave this compiler's source-only snapshot.
fn compile_private(disk: &Disk, args: &[String]) -> Result<Disk> {
    compile_under(disk, args, "")
}

// Ordinary compiler rejection and input errors use this marker. An actual
// Wasm trap must retain its execution context across the shell boundary.
#[derive(Debug)]
pub(crate) struct Rejection(pub(crate) String);

impl Rejection {
    pub(super) fn input(error: anyhow::Error) -> Self {
        Self(error.to_string())
    }
}

impl std::fmt::Display for Rejection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Rejection {}

const SHELL_LAUNCH_SETTING: &str = "WATT_SHELL_LAUNCHES";

pub(super) struct LaunchBudget {
    used: u32,
    limit: u32,
    pending: Option<origin::Product>,
}

impl LaunchBudget {
    pub(super) fn from_host() -> Result<Self> {
        let limit =
            u32::try_from(super::allowance(SHELL_LAUNCH_SETTING, 32)?).with_context(|| {
                format!("{SHELL_LAUNCH_SETTING} exceeds the unsigned 32-bit launch count")
            })?;
        Ok(Self {
            used: 0,
            limit,
            pending: None,
        })
    }

    fn charge(&mut self) -> Result<()> {
        // Abort the shell even if a custom guest would ignore a nonzero
        // child status. Earlier writes must not publish after exhaustion.
        if self.used == self.limit {
            let attempted = u64::from(self.used) + 1;
            bail!(Rejection(format!(
                "shell launch {attempted} exceeds limit {} (set {SHELL_LAUNCH_SETTING} on the host)",
                self.limit
            )));
        }
        self.used += 1;
        Ok(())
    }
}

fn compile_under(disk: &Disk, args: &[String], prefix: &str) -> Result<Disk> {
    let copy = disk.compiler_snapshot(&args[0], prefix)?;
    let program = args[0].as_ref();
    let workspace = Workspace::Image(copy);
    let (status, child) = execute(program, &args[1..], workspace, Role::Checker, None)?;
    let child = child.context("missing candidate disk")?;
    if status != 0 {
        let bytes = child.diagnostics.unwrap_or_default();
        let detail = String::from_utf8_lossy(&bytes);
        bail!(Rejection(format!(
            "candidate failed: {}",
            detail.trim_end().escape_default()
        )));
    }
    Ok(child.disk)
}

// A scoped copy exposes only the input and previous destination to the
// guest. Check the real mount revision before staging either storage format.
fn mounted_copy(parent: &mut Disk, root: &str, source: &str, args: &[String]) -> Result<u32> {
    let mut disk = parent.scoped(root)?;
    let revision = disk.revision()?;
    ensure!(
        args[4].is_empty() || args[4] == revision,
        "stale or invalid disk revision"
    );
    let target = args[3].strip_prefix("/home/").unwrap_or(&args[3]);
    ensure!(
        disk.accepts(target) && !disk.conflicts(target),
        "invalid disk destination"
    );
    let bytes = parent.get(source)?;
    let old = disk.get(target).ok();
    let same = old == Some(bytes);
    let mut stage = Disk::new(std::path::Path::new(""))?;
    // A flat temporary input must never shadow the requested path.
    let input = if target.starts_with("input") {
        "source"
    } else {
        "input"
    };
    stage.insert(input, bytes.to_vec())?;
    if let Some(data) = old {
        stage.insert(target, data.to_vec())?;
    }
    let mut next = parent.clone();
    if parent.exists(root) {
        disk.insert(target, bytes.to_vec())?;
        next.insert(root, disk.encode()?)?;
    } else {
        next.insert(&format!("{root}/files/{target}"), bytes.to_vec())?;
    }
    let workspace = Workspace::Scoped(stage, parent.get("tools.wasm")?, Some(&revision));
    let command = [
        args[1].clone(),
        input.into(),
        target.into(),
        args[4].clone(),
    ];
    let (status, child) = execute(
        "tools.wasm".as_ref(),
        &command,
        workspace,
        Role::Child,
        None,
    )?;
    if status == 0 {
        let staged = child.context("missing staged copy")?;
        ensure!(
            staged.disk.get(target)? == bytes,
            "disk copy changed the source bytes"
        );
        if args[1] == "put" && !same {
            *parent = next;
        }
    }
    Ok(status.into())
}

// Keep the original file name for relative imports and diagnostics.
fn source_prefix(mount: &Mount, path: &str, root: &str) -> Result<String> {
    let mut prefix = String::new();
    if !root.is_empty() {
        let folder = resolve(&mount.disk, &mount.cwd, root)?;
        ensure!(mount.disk.is_dir(&folder), "source directory not found");
        if !folder.is_empty() {
            prefix = format!("{folder}/");
        }
    }
    ensure!(path.starts_with(&prefix), "source outside requested root");
    Ok(prefix)
}

fn rooted_source(mount: &Mount, file: &str, root: &str) -> Result<(String, String)> {
    let path = resolve(&mount.disk, &mount.cwd, file)?;
    let prefix = source_prefix(mount, &path, root)?;
    Ok((path, prefix))
}

// WATT owns the field grammar, revision checks and diff. Stage only
// the requested file after a successful check on an isolated overlay.
fn patch(mount: &mut Mount, args: &[String]) -> Result<u32> {
    use std::io::Write;
    // Keep compiler and field engine on the trusted parent. Resolve both
    // operands and all source imports exclusively inside the selected disk.
    let selected = if let Some(selector) = args.get(6) {
        let root = resolve(&mount.disk, &mount.cwd, selector)?;
        ensure!(!root.is_empty(), "expected a named disk");
        let child = mount.disk.scoped(&root)?;
        Some((root, child))
    } else {
        None
    };
    let (disk, cwd) = match &selected {
        Some((_, child)) => (child, ""),
        None => (&mount.disk, mount.cwd.as_str()),
    };
    let path = resolve(disk, cwd, &args[2])?;
    let request = resolve(disk, cwd, &args[3])?;
    ensure!(
        path.ends_with(".watt") || path.ends_with(".wat"),
        "expected WATT or WAT source"
    );
    ensure!(
        path != request
            && matches!(args[4].as_str(), "" | "--write")
            && matches!(args[5].as_str(), "" | "--json"),
        "invalid patch request"
    );
    let source = mount.disk.get("source.wasm")?;
    let mut input = Disk::new(std::path::Path::new(""))?;
    input.insert(&path, disk.get(&path)?.to_vec())?;
    let data = disk.get(&request)?;
    let (request, bytes) = if args[1] == "tool" {
        ensure!(request.ends_with(".wasm"), "expected a Wasm editor");
        (
            "proposal.patch.json".to_string(),
            editor::propose(input.get(&path)?, source, &path, data)?,
        )
    } else {
        (request, data.to_vec())
    };
    input.insert(&request, bytes)?;
    let mut plan = vec!["patch-plan".to_owned(), path.clone(), request];
    if !args[5].is_empty() {
        plan.push(args[5].clone());
    }
    let (status, record) = source_record(Workspace::Scoped(input, source, None), &plan)?;
    if status != 0 {
        return Ok(status.into());
    }
    let end = record
        .iter()
        .position(|&b| b == b'\n')
        .context("missing patch candidate")?;
    let candidate: String = serde_json::from_slice(&record[..end])?;
    let mut view = Disk::new(std::path::Path::new(""))?;
    view.insert(&path, candidate.as_bytes().to_vec())?;
    let (status, prepared) = source_record(
        Workspace::Scoped(view, source, None),
        &["query-input".into(), path.clone()],
    )?;
    if status != 0 {
        return Ok(status.into());
    }
    let (edges, body) = query_record(&prepared)?;
    // The expander can reject a candidate before it reaches the compiler.
    // Both are ordinary diagnostics. An execution trap propagates via execute.
    let code = match body {
        [] => candidate.as_bytes(),
        [b'T', text @ ..] => text,
        [b'E', detail @ ..] => bail!(Rejection(format!(
            "invalid patch: {path}: {}",
            compiler_message(detail)
        ))),
        _ => bail!("invalid patch expansion"),
    };
    let message = check_prepared(mount, "check", &path, "", Some(disk), code.to_vec(), edges)?;
    if !message.is_empty() {
        bail!(Rejection(format!("invalid patch: {message}")));
    }
    if args[4] == "--write" {
        if let Some((root, mut child)) = selected {
            child.insert(&path, candidate.into_bytes())?;
            mount.disk.commit_scoped(&root, child)?;
        } else {
            mount.disk.insert(&path, candidate.into_bytes())?;
        }
    }
    crate::output::Stdout.write_all(&record[end + 1..])?;
    Ok(0)
}

// Only the selected file reaches the expander. Validate the returned text
// in a disposable compiler snapshot before releasing either output format.
fn expand(mount: &Mount, verb: &str, file: &str, root: &str, format: &str) -> Result<u32> {
    use std::io::Write;
    let path = resolve(&mount.disk, &mount.cwd, file)?;
    ensure!(
        path.ends_with(".watt") || path.ends_with(".wat"),
        "expected WATT or WAT source"
    );
    let prefix = source_prefix(mount, &path, root)?;
    let mut view = Disk::new(std::path::Path::new(""))?;
    view.insert(&path, mount.disk.get(&path)?.to_vec())?;
    view.insert("source.wasm", mount.disk.get("source.wasm")?.to_vec())?;
    let (status, report) = record(view.clone(), &[verb.into(), path.clone()])?;
    if status != 0 {
        return Ok(status.into());
    }
    let (edges, report) = query_record(&report)?;
    let data: serde_json::Value = serde_json::from_slice(report)?;
    let text = data["text"]
        .as_str()
        .context("missing expanded text")?
        .as_bytes();
    let message = check_prepared(
        mount,
        "build",
        &path,
        &prefix,
        Some(&mount.disk),
        text.to_vec(),
        edges,
    )?;
    if !message.is_empty() {
        let (_, diagnostic) = record(view, &[verb.into(), path, message])?;
        bail!(Rejection(format!(
            "invalid expansion: {}",
            String::from_utf8_lossy(&diagnostic).escape_default()
        )));
    }
    crate::output::Stdout.write_all(if format.is_empty() { text } else { report })?;
    Ok(0)
}

// Reserve argument space for the path and options even with a custom compiler.
pub(super) fn compiler_message(log: &[u8]) -> String {
    let detail = String::from_utf8_lossy(log).trim().to_owned();
    if detail.is_empty() || detail.len() > 1024 || detail.contains('\0') {
        "Compiler rejected source".into()
    } else {
        detail
    }
}

// Compile a disposable overlay. The renderer gets only the inspected
// bytes and a bounded diagnostic, never compiler writes or import files.
fn inspect(
    mount: &Mount,
    lower: bool,
    file: &str,
    root: &str,
    stream: &str,
    flags: &[String],
) -> Result<u32> {
    use std::io::{Read, Write};
    let (path, prefix) = rooted_source(mount, file, root)
        .map_err(|error| Rejection(error.to_string().escape_default().to_string()))?;
    ensure!(
        path.ends_with(".watt") || path.ends_with(".wat"),
        "expected WATT or WAT source"
    );
    let mut flags = flags.to_vec();
    // The WATT shell allows only the optional JSON format alongside a
    // record selector. A literal symbol name may also be "--type".
    let record_option = match flags.as_slice() {
        [key, ..] if key == "--type" => Some(0),
        [format, json, key, ..] if format == "--format" && json == "json" && key == "--type" => {
            Some(2)
        }
        _ => None,
    };
    let record = if let Some(i) = record_option {
        let name = flags.get(i + 1).context("missing record name")?.clone();
        super::type_query::validate_name(&name)?;
        flags.drain(i..=i + 1);
        ensure!(
            flags.is_empty() || flags == ["--format", "json"],
            "--type requires a JSON query without other selectors"
        );
        Some(name)
    } else {
        None
    };
    let mut external = None;
    let stub_index = flags
        .first()
        .filter(|command| command.as_str() == "doc")
        .and_then(|_| flags.iter().position(|flag| flag == "--external"));
    if let Some(index) = stub_index {
        let stub = flags
            .get_mut(index + 1)
            .context("missing documentation path")?;
        *stub = resolve(&mount.disk, &mount.cwd, stub)
            .map_err(|error| Rejection(error.to_string().escape_default().to_string()))?;
        let bytes = mount
            .disk
            .get(stub)
            .map_err(|error| Rejection(error.to_string().escape_default().to_string()))?;
        external = Some((stub.clone(), bytes));
    }
    let bytes = if stream == "--stdin" {
        let mut bytes = Vec::new();
        std::io::stdin().take(4_194_305).read_to_end(&mut bytes)?;
        bytes
    } else {
        mount
            .disk
            .get(&path)
            .map_err(|error| Rejection(error.to_string().escape_default().to_string()))?
            .to_vec()
    };
    let mut view = Disk::new(std::path::Path::new(""))?;
    view.insert(&path, bytes.clone())?;
    // A new draft has no established workspace. Do not copy any saved
    // dependency into its compilation, even if the draft names a root.
    let isolated = !mount.disk.exists(&path);
    let source = mount.disk.get("source.wasm")?;
    // Existing developer disks may still pin the original inspect ABI.
    let prepared = if lower {
        let prepare = if isolated {
            "isolated-input"
        } else {
            "query-input"
        };
        let workspace = Workspace::Scoped(view.clone(), source, None);
        let request = [prepare.into(), path.clone()];
        let (status, prepared) = source_record(workspace, &request)?;
        if status != 0 {
            return Ok(status.into());
        }
        prepared
    } else {
        Vec::new()
    };
    let (edges, prepared) = query_record(&prepared)?;
    let (verb, detail) = match prepared {
        [b'E', diagnostic @ ..] => ("rejected-query", compiler_message(diagnostic)),
        [] | [b'T', ..] => {
            let code = prepared.strip_prefix(b"T").map_or(bytes, <[u8]>::to_vec);
            // All three reports can inspect a standalone suite. Only the
            // validation result is used, including for a module body.
            let detail = check_prepared(
                mount,
                "check",
                &path,
                &prefix,
                (!isolated).then_some(&mount.disk),
                code,
                edges,
            )?;
            let verb = if !prepared.is_empty() && !detail.is_empty() {
                "mapped-query"
            } else if isolated {
                "isolated-query"
            } else {
                "checked-query"
            };
            (verb, detail)
        }
        _ => bail!("invalid query preparation record"),
    };
    // The declaration file belongs to the report. It grants no imports to
    // the compiler and never reaches the preparation pass.
    if let Some((stub, bytes)) = external {
        view.insert(&stub, bytes.to_vec())?;
    }
    let record = record
        .map(|name| -> Result<_> {
            let layout = if detail.is_empty() {
                super::record_layout(
                    Some(mount.disk.get("compiler.wasm")?),
                    view.get(&path)?,
                    &name,
                )
                .map_err(|error| Rejection(error.to_string()))?
            } else {
                serde_json::Value::Null
            };
            Ok((name, layout))
        })
        .transpose()?;
    let mut request = vec![verb.into(), path, detail];
    request.extend(flags);
    if let Some((name, layout)) = record {
        let workspace = Workspace::Scoped(view, source, None);
        let (status, report) = source_record(workspace, &request)?;
        if status != 0 {
            return Ok(status.into());
        }
        let report = super::type_query::report(serde_json::from_slice(&report)?, layout, &name)
            .map_err(|error| Rejection(error.to_string()))?;
        writeln!(crate::output::Stdout, "{report}")?;
        return Ok(0);
    }
    let workspace = Workspace::Scoped(view, source, None);
    let (status, _) = execute(
        "source.wasm".as_ref(),
        &request,
        workspace,
        Role::Child,
        None,
    )?;
    Ok(status.into())
}

// A WATT import header precedes the optional expansion or diagnostic.
// The remaining bytes are source, so only split at the first newline.
fn query_record(record: &[u8]) -> Result<(Vec<String>, &[u8])> {
    let Some(header) = record.strip_prefix(b"D") else {
        return Ok((Vec::new(), record));
    };
    let end = header
        .iter()
        .position(|&b| b == b'\n')
        .context("missing import list terminator")?;
    let edges: Vec<String> = serde_json::from_slice(&header[..end])?;
    Ok((edges, &header[end + 1..]))
}

// Resolve only paths present on the granted source snapshot. Missing
// files, invalid paths and cycles remain the compiler's responsibility.
// One private guest invocation sees one file. Match the linker limit
// even if a replacement guest returns an arbitrary dependency graph.
fn prepare_imports(
    disk: &mut Disk,
    source: &[u8],
    entry: &str,
    edges: Vec<String>,
) -> Result<Option<String>> {
    let mut seen = std::collections::BTreeSet::from([entry.to_owned()]);
    let mut queue = std::collections::VecDeque::from([(entry.to_owned(), edges, None)]);
    while let Some((file, edges, origin)) = queue.pop_front() {
        let parent = file.rsplit_once('/').map_or("", |(dir, _)| dir);
        for (index, edge) in edges.into_iter().enumerate() {
            // Preserve the entry edge across every level of this traversal.
            let via = origin.unwrap_or(index + 1);
            if edge.starts_with('/') || !edge.ends_with(".wat") && !edge.ends_with(".watt") {
                continue;
            }
            let Ok(path) = resolve(disk, parent, &edge) else {
                continue;
            };
            if !disk.exists(&path) || !seen.insert(path.clone()) {
                continue;
            }
            ensure!(seen.len() <= 64, "query source limit exceeded");
            let mut view = Disk::new(std::path::Path::new(""))?;
            view.insert(&path, disk.get(&path)?.to_vec())?;
            let workspace = Workspace::Scoped(view, source, None);
            let request = ["dependency-input".into(), path.clone()];
            let (status, record) = source_record(workspace, &request)?;
            ensure!(status == 0, "source preparation failed for {path}");
            let (children, body) = query_record(&record)?;
            match body {
                [b'E', detail @ ..] => {
                    return Ok(Some(format!(
                        "{path}: {}\nvia import-source #{via}",
                        compiler_message(detail)
                    )));
                }
                [b'T', text @ ..] => disk.insert(&path, text.to_vec())?,
                _ => ensure!(body.is_empty(), "invalid query preparation record"),
            }
            queue.push_back((path, children, Some(via)));
        }
    }
    Ok(None)
}

// A compiler sees precisely the granted sources and a disposable entry
// overlay. No compiler output becomes a workspace file.
fn check_prepared(
    mount: &Mount,
    command: &str,
    path: &str,
    prefix: &str,
    sources: Option<&Disk>,
    bytes: Vec<u8>,
    edges: Vec<String>,
) -> Result<String> {
    let mut copy = match sources {
        Some(disk) => disk.source_view(prefix)?,
        None => Disk::new(std::path::Path::new(""))?,
    };
    copy.insert(path, bytes)?;
    let source = mount.disk.get("source.wasm")?;
    if let Some(detail) = prepare_imports(&mut copy, source, path, edges)? {
        return Ok(compiler_message(detail.as_bytes()));
    }
    let args = [
        command.into(),
        path.to_owned(),
        "-o".into(),
        "out.wasm".into(),
    ];
    let (status, child) = execute(
        "compiler.wasm".as_ref(),
        &args,
        Workspace::Scoped(copy, mount.disk.get("compiler.wasm")?, None),
        Role::Checker,
        None,
    )?;
    let mut detail = String::new();
    if status != 0 {
        let log = child
            .context("missing validation disk")?
            .diagnostics
            .unwrap_or_default();
        detail = compiler_message(&log);
    }
    Ok(detail)
}

fn launch(mut caller: Caller<'_, Command>, mode: u32, argc: u32, argv: u32) -> Result<u32> {
    let memory = memory(&mut caller)?;
    let mut args = arguments(memory.data(&caller), argc, argv)?;
    let state = caller.data_mut();
    let mount = state.mount.as_mut().context("missing disk")?;
    let launches = state
        .launches
        .as_mut()
        .context("missing shell launch budget")?;
    launches.charge()?;
    // Consume on every launch, including unrelated or rejected requests.
    // Only successful compiler steps may pass evidence to the next call.
    let mut previous = launches.pending.take();
    // A standalone source suite may be the first temporary command.
    // Always use the current disk, even after another command's check.
    let mode = if matches!(mode, 20 | 28) {
        mount.scratch = Some(mount.disk.clone());
        previous = previous.and_then(origin::Product::into_scratch);
        mode & !16
    } else {
        mode
    };
    if mode == 11 {
        ensure!(
            args.len() >= 2 && !args[0].is_empty(),
            "missing WASI root or command"
        );
        let root = resolve(&mount.disk, &mount.cwd, &args[0])?;
        let path = resolve(&mount.disk, &mount.cwd, &args[1])?;
        let bytes = mount.disk.get(crate::module_name(path.as_ref())?)?;
        // The executable comes from the caller. Only the selected directory
        // becomes a preopen, even when the binary lives outside that tree.
        let view = if root.is_empty() {
            mount.disk.clone()
        } else {
            mount.disk.subtree(&root)?
        };
        let (status, child) = execute(
            path.as_ref(),
            &args[2..],
            Workspace::Scoped(view, bytes, None),
            Role::Plain,
            None,
        )?;
        if status == 0 {
            let child = child.context("missing WASI root")?.disk;
            if root.is_empty() {
                mount.disk = child;
            } else {
                mount.disk.commit_subtree(&root, child)?;
            }
        }
        return Ok(status.into());
    }
    if mode == 10 {
        ensure!(args.len() >= 2, "missing WASI command");
        let root = resolve(&mount.disk, &mount.cwd, &args[0])?;
        let current = args[0] == "/home";
        let disk = if current {
            mount.disk.clone()
        } else {
            mount.disk.scoped(&root)?
        };
        let path = crate::module_name(args[1].as_ref())?;
        // A disk grant supplies the program itself. No outer executable,
        // AI grant, directory listing extension or nested loader is inherited.
        let (status, child) = execute(
            path.as_ref(),
            &args[2..],
            Workspace::Image(disk),
            Role::Plain,
            None,
        )?;
        if status == 0 {
            let child = child.context("missing WASI disk")?.disk;
            if current {
                mount.disk = child;
            } else {
                mount.disk.commit_scoped(&root, child)?;
            }
        }
        return Ok(status.into());
    }
    if mode == 9 {
        let path = resolve(&mount.disk, &mount.cwd, &args[0])?;
        let name = crate::module_name(path.as_ref())?;
        let bytes = mount.disk.get(name)?;
        // Unlike exec, this grant carries only stdio and the argument vector.
        let (status, _) = execute(
            name.as_ref(),
            &args[1..],
            Workspace::Isolated(bytes),
            Role::Plain,
            None,
        )?;
        return Ok(status.into());
    }
    if mode == 0
        && (args.len() == 6 || (args.len() == 7 && args[1] == "tool"))
        && args[0] == "source.wasm"
        && matches!(args[1].as_str(), "patch" | "tool")
    {
        return patch(mount, &args);
    }
    if mode == 0
        && args.len() == 5
        && args[0] == "source.wasm"
        && matches!(args[1].as_str(), "expand" | "staged")
    {
        return expand(mount, &args[1], &args[2], &args[3], &args[4]);
    }
    if mode == 0
        && args.len() >= 5
        && args[0] == "source.wasm"
        && matches!(args[1].as_str(), "inspect" | "inspect2")
    {
        let result = inspect(
            mount,
            args[1] == "inspect2",
            &args[2],
            &args[3],
            &args[4],
            &args[5..],
        );
        // A rejected report input is an ordinary command failure. Keep the
        // diagnostic and give the shell its status so a lint batch can continue.
        return match result {
            Err(error)
                if matches!(args.get(5).map(String::as_str), Some("doc" | "lint"))
                    && error.is::<Rejection>() =>
            {
                Ok(crate::output::command_error(&error, Some("run")).into())
            }
            result => result,
        };
    }
    // The final marker belongs to the host. Even an older or explicitly
    // selected compiler must first supply a complete, validated module.
    let strip = matches!(mode, 0 | 8)
        && matches!(args.len(), 6 | 8)
        && args[1] == "build"
        && args[3] == "-o"
        && args[args.len() - 1] == "--strip-custom";
    let builtin = matches!(mode, 0 | 4)
        && (args.len() == 7 || strip)
        && args[0] == "compiler.wasm"
        && (args[1] == "build" || mode == 4 && args[1] == "check");
    if builtin || matches!(mode, 8 | 12) {
        if strip {
            args.pop();
        }
        return candidate(
            mount,
            args,
            mode & 4 != 0,
            builtin,
            strip,
            previous,
            &mut launches.pending,
        );
    }
    if mode == 3 {
        if args[0] == "git" {
            return git::run(mount, &args[1..]).or_else(|error| {
                eprintln!("git: {error}");
                Ok(2)
            });
        }
        if matches!(args[0].as_str(), "profile" | "profile2") {
            return benchmark::profile(mount, &args);
        }
        if args[0] == "bench" {
            return benchmark::run(mount, &args);
        }
        if matches!(args[0].as_str(), "generate" | "optimize") {
            return author::run(mount, state.ai.as_ref(), &args);
        }
        if args[0] == "architecture" {
            return explain::architecture(mount, state.ai.as_ref(), &args[1..]);
        }
        if args[0] == "explain" {
            return explain::run(mount, state.ai.as_ref(), &args[1..]);
        }
        return capability(mount, &args);
    }
    ensure!(matches!(mode,0..=2|4..=6), "invalid loader request");
    let temporary = mode >= 4;
    let kind = mode & 3;
    let directory = &mount.cwd;
    let local = |s: &str| resolve(&mount.disk, directory, s);
    // Keep tool binaries rooted at /home, even after cd. Explicit exec
    // arguments belong to the child, except for the known tool ABIs.
    match (kind, args[0].as_str()) {
        (0, "tools.wasm") if args.len() >= 2 => {
            if args[1] == "mount" {
                ensure!(
                    args.len() >= 4 && matches!(args[3].as_str(), "list" | "cat" | "snapshot"),
                    "invalid disk read"
                );
                let root = local(&args[2])?;
                let disk = if root.is_empty() && args[2] == "/home" {
                    mount.disk.clone()
                } else {
                    mount.disk.scoped(&root)?
                };
                if args[3] == "cat" {
                    let file = args.get_mut(4).context("missing disk file")?;
                    *file = file.strip_prefix("/home/").unwrap_or(file).to_owned();
                    ensure!(crate::disk::valid(file), "invalid disk file");
                }
                let workspace = Workspace::Scoped(disk, mount.disk.get("tools.wasm")?, None);
                let (status, _) = execute(
                    "tools.wasm".as_ref(),
                    &args[3..],
                    workspace,
                    Role::Child,
                    None,
                )?;
                return Ok(status.into());
            }
            if args.get(1).is_some_and(|s| s == "ls") {
                let dir = local(args.get(2).map_or(".", String::as_str))?;
                ensure!(mount.disk.is_dir(&dir), "directory not found");
                if args.len() == 2 {
                    args.push(dir);
                } else {
                    args[2] = dir;
                }
            } else if matches!(args[1].as_str(), "put" | "preview") {
                if args.len() == 6 {
                    let source = local(&args[2])?;
                    let root = local(&args[5])?;
                    return mounted_copy(&mut mount.disk, &root, &source, &args);
                }
                ensure!(args.len() == 5, "expected source, destination and revision");
                args[2] = local(&args[2])?;
                args[3] = local(&args[3])?;
            } else if args[1] != "list" {
                // A whole-mount listing has no path operands to resolve.
                for input in &mut args[2..] {
                    *input = local(input)?;
                }
            }
        }
        (0, "source.wasm") if args.len() >= 3 => {
            args[2] = local(&args[2])?;
            if matches!(args[1].as_str(), "doc" | "lint") {
                if let Some(i) = args[3..].iter().position(|a| a == "--external") {
                    let path = args.get_mut(i + 4).context("missing documentation path")?;
                    *path = local(path)?;
                }
            }
        }
        (0, "compiler.wasm") => {
            let source = if matches!(args.get(1).map(String::as_str), Some("test" | "bench")) {
                3
            } else {
                2
            };
            for index in (source..args.len()).step_by(2) {
                args[index] = local(&args[index])?;
            }
        }
        _ => {
            args[0] = local(&args[0])?;
            if kind == 2 && args.len() == 7 {
                args[1] = local(&args[1])?;
                args[2] = if args[2].is_empty() {
                    "compiler.wasm".into()
                } else {
                    local(&args[2])?
                };
                args[4] = local(&args[4])?;
                args[6] = local(&args[6])?;
            } else if kind == 2 {
                for file in &mut args[1..] {
                    *file = local(file)?;
                }
            }
        }
    }
    // Paired test extraction is the first child of a temporary transaction.
    // Older shells launch a build followed by a suite-only extraction.
    if temporary
        && kind == 0
        && (args
            .get(1)
            .is_some_and(|s| matches!(s.as_str(), "build" | "check" | "target"))
            || (args[0] == "compiler.wasm" && args.get(6).is_some_and(|s| s == "--module")))
    {
        mount.scratch = Some(mount.disk.clone());
    }
    let disk = if temporary {
        mount.scratch.as_mut().context("missing temporary build")?
    } else {
        &mut mount.disk
    };
    let module = std::path::Path::new(&args[0]);
    let path = crate::module_name(module)?;
    match (kind, &args[1..]) {
        (0, child_args) => {
            let transfer = match child_args {
                [op, source, target, pin]
                    if path == "tools.wasm" && matches!(op.as_str(), "put" | "preview") =>
                {
                    ensure!(
                        pin.is_empty() || pin == &disk.revision()?,
                        "stale or invalid disk revision"
                    );
                    Some((op, source, target))
                }
                _ => None,
            };
            let image = match child_args {
                [op, target, ..]
                    if path == "tools.wasm" && matches!(op.as_str(), "create" | "tree") =>
                {
                    ensure!(
                        !disk.exists(target) && !disk.is_dir(target),
                        "disk destination exists"
                    );
                    Some((op.as_str(), target))
                }
                _ => None,
            };
            let grant = if transfer.is_some() || image.is_some() {
                None
            } else {
                state.ai.as_ref().and_then(|g| g.for_child(path, disk))
            };
            let (status, child) = execute(
                module,
                child_args,
                Workspace::Image(disk.clone()),
                Role::Child,
                grant,
            )?;
            if status == 0 {
                let staged = child.context("missing child disk")?.disk;
                if let Some(("tree", root)) = image {
                    disk.import_tree(root, &child_args[2..], &staged)?;
                } else if let Some((_, target)) = image {
                    // Seal only the requested output. Discard all other child writes.
                    use sha2::{Digest, Sha256};
                    let mut bytes = staged.get(target)?.to_vec();
                    bytes.extend(Sha256::digest(&bytes));
                    disk.insert(target, bytes)?;
                } else if let Some((op, source, target)) = transfer {
                    // A private tool can only publish the requested copy.
                    // Never propagate unrelated writes or a preview's disk.
                    let bytes = staged.get(target)?;
                    ensure!(
                        bytes == disk.get(source)?,
                        "disk copy changed the source bytes"
                    );
                    if op == "put" && disk.get(target).ok() != Some(bytes) {
                        disk.insert(target, bytes.to_vec())?;
                    }
                } else {
                    launches.pending =
                        origin::Product::after(previous, &args, temporary, disk, &staged);
                    *disk = staged;
                }
            }
            Ok(status.into())
        }
        (1, call) => {
            scalar(disk.get(path)?, call)?;
            Ok(0)
        }
        (2, [target, request @ ..]) => {
            let suite = disk.get(path)?;
            let implementation = crate::module_name(target.as_ref())?;
            let target = disk.get(implementation)?;
            let snapshot;
            // A cover request alone proves nothing about the implementation.
            let minimum =
                || origin::minimum(previous, disk, temporary, path, implementation, request);
            let (minimum, copy) = match request {
                [] => return Ok(u32::from(!super::test(suite, target)?)),
                [copy] if temporary => (minimum()?, disk.get(crate::module_name(copy.as_ref())?)?),
                [compiler, verb, _, option, out]
                    if verb == "cover" && option == "-o" && compiler != out =>
                {
                    let minimum = minimum()?;
                    if minimum.is_none() && super::metadata(suite)?.minimum.is_none() {
                        return Ok(u32::from(
                            !super::measure(suite, target, None, None, &[])?.passed,
                        ));
                    }
                    crate::module_name(compiler.as_ref())?;
                    snapshot = compile_private(disk, request)?;
                    (minimum, snapshot.get(crate::module_name(out.as_ref())?)?)
                }
                _ => bail!("invalid loader request"),
            };
            let probes = crate::source::coverage::Instrumented::guest(target, copy)?;
            let run = super::measure(suite, target, Some(&probes), minimum, &[])?;
            Ok(u32::from(!run.passed))
        }
        _ => bail!("invalid loader request"),
    }
}

pub(super) fn install(linker: &mut Linker<Command>, role: Role) -> Result<()> {
    match role {
        Role::Plain | Role::Checker | Role::Inspector | Role::Record | Role::Library => {}
        Role::Shell => {
            // Store-local counter, shared by every launch from this shell.
            let launch_host = |caller: Caller<'_, Command>, mode, argc, argv| {
                launch(caller, mode, argc, argv).map_err(wasmtime::Error::from_anyhow)
            };
            linker.func_wrap(ABI, "launch", launch_host)?;
        }
        Role::Child => {
            let name_host = |caller: Caller<'_, Command>, index, out| {
                name(caller, index, out).map_err(wasmtime::Error::from_anyhow)
            };
            linker.func_wrap(ABI, "name", name_host)?;
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "../../tests/unit/loader.rs"]
mod tests;
