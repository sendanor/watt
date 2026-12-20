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
    let revision = mount.disk.revision()?;
    let mut disk = Disk::new(Path::new(""));
    let selector = wat::parse_str(include_str!("../../../bootstrap/source.watt"))?;
    disk.insert("source.wasm", selector)?;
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
    let explanation = grant.explain(port, prompt, &selection)?;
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
