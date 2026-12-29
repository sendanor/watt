//! The bundled WATT tools prepare the request and handle the reply.
//! Only the named inputs are mounted, even when compiling model output.
use super::{compile_private, record, resolve, Disk, Mount};
use crate::host::{ai::Grant, bundled_compiler, bundled_source, measure, metadata};
use crate::source::coverage::Instrumented;
use anyhow::{bail, ensure, Context, Result};
use std::path::Path;

fn source(args: &[&str], files: &[(&str, &[u8])]) -> Result<Vec<u8>> {
    let mut disk = Disk::new(Path::new(""))?;
    disk.insert("source.wasm", bundled_source().to_vec())?;
    for (name, bytes) in files {
        disk.insert(name, bytes.to_vec())?;
    }
    let args = args.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let (status, data) = record(disk, &args)?;
    ensure!(status == 0, "source tool rejected authoring input");
    Ok(data)
}

fn compile(disk: &Disk, op: &str, path: &str) -> Result<Vec<u8>> {
    let mut args = vec!["compiler.wasm", op];
    if op == "test" {
        args.push("--emit-wasm");
    }
    args.extend([path, "-o", "result.wasm"]);
    let output = compile_private(
        disk,
        &args.into_iter().map(String::from).collect::<Vec<_>>(),
    )?;
    Ok(output.get("result.wasm")?.to_vec())
}

// The model can change its own inline expectations. Preserve the
// original suite and any independent checks before requesting a draft.
pub(super) fn run(mount: &mut Mount, grant: Option<&Grant>, args: &[String]) -> Result<u32> {
    let [verb, file, task, checks, limit, session, operation, libraries @ ..] = args else {
        bail!("invalid authoring request");
    };
    let grant = grant.with_context(|| format!("use --allow-ai PROVIDER --ai-command {verb}"))?;
    let identity = grant.identity(verb)?;
    ensure!(libraries.len() <= 8, "too many libraries");
    let path_of = |name: &str| -> Result<String> {
        let path = resolve(&mount.disk, &mount.cwd, name)?;
        ensure!(
            path.ends_with(".watt") || path.ends_with(".wat"),
            "expected WAT or WATT source"
        );
        Ok(path)
    };
    let optimize = verb == "optimize";
    let path = path_of(file)?;
    ensure!(
        optimize || !(mount.disk.exists(&path) || mount.disk.is_dir(&path)),
        "choose a new output file"
    );
    let mut disk = Disk::new(Path::new(""))?;
    disk.insert("compiler.wasm", bundled_compiler().to_vec())?;
    let mut parts = Vec::new();
    let mut select = |name: &str, pin: &str| -> Result<()> {
        ensure!(!disk.exists(name), "repeated source file");
        let text = mount.disk.get(name)?;
        let entry = source(&["index-entry", name, "json", pin], &[(name, text)])?;
        ensure!(
            parts.len() + entry.len() <= 8192,
            "agent input exceeds 8 KiB"
        );
        parts.extend(entry);
        disk.insert(name, text.to_vec())
    };
    if optimize {
        select(&path, "")?;
    }
    for spec in libraries {
        let (file, pin) = spec.split_once('@').unwrap_or((spec, ""));
        ensure!(file == spec || !pin.is_empty(), "PIN_MISMATCH");
        select(&path_of(file)?, pin)?;
    }
    let mut suite = String::new();
    if !checks.is_empty() {
        suite = path_of(checks)?;
        select(&suite, "")?;
    }
    let prompt = source(
        &["author", "parts", verb, &path, &suite, "task"],
        &[("parts", &parts), ("task", task.as_bytes())],
    )?;
    let mut tests = Vec::new();
    let mut before = String::new();
    if optimize {
        tests.push(compile(&disk, "test", &path)?);
        before = format!("{} → ", compile(&disk, "build", &path)?.len());
    }
    if !suite.is_empty() {
        tests.push(compile(&disk, "test", &suite)?);
    }
    let resume = operation == "resume";
    ensure!(resume || operation == "start", "invalid session operation");
    ensure!(!resume || !session.is_empty(), "missing session file");
    let mut state = Vec::new();
    let checkpoint = if session.is_empty() {
        None
    } else {
        let name = resolve(&mount.disk, &mount.cwd, session)?;
        ensure!(
            name.ends_with(".json") && !mount.disk.is_dir(&name),
            "expected .json session file"
        );
        ensure!(
            mount.disk.exists(&name) == resume,
            "choose a new session or use --resume with an existing file"
        );
        if resume {
            state = mount.disk.get(&name)?.to_vec();
        }
        Some(name)
    };
    let mut save = |bytes: &[u8]| -> Result<()> {
        if let Some(name) = &checkpoint {
            mount.disk.checkpoint(name, bytes)?;
        }
        Ok(())
    };
    // Only the trusted WATT program reads the saved state. No checkpoint
    // bytes or error messages become part of a provider request.
    let turn = |action: &str, state: &[u8], reply: &str| {
        let args = ["turn", "prompt", &identity, limit, action];
        let files = [
            ("prompt", prompt.as_slice()),
            ("state", state),
            ("reply", reply.as_bytes()),
        ];
        source(&args, &files)
    };
    let mut action = operation.as_str();
    let mut previous = String::new();
    let mut failure = anyhow::anyhow!("BUDGET_EXHAUSTED: increase --iterations to resume");
    loop {
        let frame = turn(action, &state, &previous)?;
        let (next, request) = std::str::from_utf8(&frame)?
            .split_once('\n')
            .context("missing turn record")?;
        if request.is_empty() {
            return Err(failure);
        }
        // A transport failure may already have incurred a charge.
        // Retry only when a response was received and the draft failed.
        let Some(reply) = grant.preview(request, || save(next.as_bytes()))? else {
            return Ok(0);
        };
        state = next.as_bytes().to_vec();
        match check(disk.clone(), &path, &reply, tests.clone()) {
            Ok((text, size)) => {
                let done = turn("pass", &state, "")?;
                let record = done
                    .strip_suffix(b"\n")
                    .context("invalid final checkpoint")?;
                save(record)?;
                println!("Wasm bytes: {before}{size}\nPreview only. Review before saving.\n{text}");
                return Ok(0);
            }
            Err(error) => {
                failure = error;
                previous = reply;
                action = "retry";
            }
        }
    }
}

fn check(
    mut disk: Disk,
    path: &str,
    reply: &str,
    mut tests: Vec<Vec<u8>>,
) -> Result<(String, usize)> {
    let draft = source(&["draft", "reply"], &[("reply", reply.as_bytes())])?;
    let text = std::str::from_utf8(&draft)?;
    ensure!(
        text.chars()
            .all(|c| !c.is_control() || matches!(c, '\n' | '\t' | '\r')),
        "invalid control character in draft"
    );
    disk.insert(path, draft.clone())?;
    let independent = !tests.is_empty();
    if !independent {
        tests.push(compile(&disk, "test", path)?);
    }
    let target = compile(&disk, if independent { "target" } else { "build" }, path)?;
    // Only the bundled compiler's disposable target carries policy.
    // A build preserves arbitrary user sections, even under the same name.
    let policy = if independent {
        crate::host::policy::compiled_minimum(&target)?
    } else {
        None
    };
    let mut probes = None;
    for test in tests {
        if probes.is_none() && policy.or(metadata(&test)?.minimum).is_some() {
            let bytes = compile(&disk, "cover", path)?;
            probes = Some(Instrumented::guest(&target, &bytes)?);
        }
        let result = measure(&test, &target, probes.as_ref(), policy, &[])?;
        ensure!(result.passed, "draft rejected by tests");
    }
    let size = if independent && policy.is_some() {
        compile(&disk, "build", path)?.len()
    } else {
        target.len()
    };
    Ok((text.to_owned(), size))
}
