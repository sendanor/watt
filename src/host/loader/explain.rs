//! Explanations use the bundled excerpt selector. No disk executable
//! receives credentials, a provider grant or access to the parent stdin.
use super::{record, resolve, Disk, Mount};
use crate::host::ai::Grant;
use anyhow::{bail, ensure, Context, Result};
use std::path::Path;

pub(super) fn run(mount: &Mount, grant: Option<&Grant>, args: &[String]) -> Result<u32> {
    let [file, range, question, format, port] = args else {
        bail!("invalid explain request");
    };
    let grant = grant.context("use --allow-ai PROVIDER --ai-command explain")?;
    ensure!(
        matches!(format.as_str(), "text" | "json"),
        "invalid explain format"
    );
    let path = resolve(&mount.disk, &mount.cwd, file)?;
    ensure!(
        path.ends_with(".watt") || path.ends_with(".wat"),
        "expected WAT or WATT source"
    );
    if let Err(error) = crate::host::explain_limit() {
        eprintln!("explain: {error}");
        return Ok(2);
    }
    let revision = mount.disk.revision()?;
    let mut disk = Disk::new(Path::new(""))?;
    disk.insert("source.wasm", crate::host::bundled_source().to_vec())?;
    disk.insert("input", mount.disk.get(&path)?.to_vec())?;
    disk.insert("question", question.as_bytes().to_vec())?;
    let args = ["explain", "input", range, "question"].map(String::from);
    let (status, bytes) = record(disk, &args)?;
    if status != 0 {
        return Ok(status.into());
    }
    let (lines, prompt) = std::str::from_utf8(&bytes)?
        .split_once('\n')
        .context("missing range")?;
    let selection =
        serde_json::json!({"path":path,"revision":revision,"lines":lines,"question":question});
    let explanation = match grant.explain(port, prompt, &selection) {
        Ok(value) => value,
        Err(error) => {
            eprintln!("explain: {error}");
            return Ok(2);
        }
    };
    if format == "json" {
        println!(
            "{}",
            serde_json::json!({"path":path,"revision":revision,"lines":lines,"explanation":explanation})
        );
    } else {
        // Model text must not be able to issue terminal control sequences.
        let safe = explanation.replace(
            |c: char| c.is_control() && !matches!(c, '\n' | '\t' | '\r'),
            "",
        );
        println!("{safe}");
    }
    Ok(0)
}

// Resolve only the WATT-selected paths on the mounted disk. The server
// rechecks this snapshot before preparing evidence or contacting a model.
pub(super) fn architecture(mount: &Mount, grant: Option<&Grant>, args: &[String]) -> Result<u32> {
    let [files, approval, port] = args else {
        bail!("invalid architecture request");
    };
    let grant = grant.context("use --allow-ai mcp --ai-command architecture")?;
    let mut paths = Vec::new();
    for file in files.split('\n') {
        let path = resolve(&mount.disk, &mount.cwd, file)?;
        ensure!(
            path.ends_with(".watt") || path.ends_with(".wat"),
            "expected WAT or WATT source"
        );
        mount.disk.get(&path)?;
        ensure!(!paths.contains(&path), "repeated architecture source");
        paths.push(path);
    }
    ensure!(paths.len() >= 2, "select at least two modules");
    let mut selection = serde_json::json!({"paths":paths,"diskRevision":mount.disk.revision()?});
    if !approval.is_empty() {
        selection["approve"] = approval.as_str().into();
    }
    println!("{}", grant.architecture(port, &selection)?);
    Ok(0)
}
