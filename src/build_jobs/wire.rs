//! Single-connection worker adapter for a private directory prepared by the
//! operator. The transport authenticates the peer. Neither paths nor grants
//! come from the client. A disconnect drops the job table and reaps children.
use super::{Limits, Project, Recipe};
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use std::io::{BufRead, Read, Write};
use std::path::Path;
use std::time::Duration;

/// This experimental adapter serves just one approved source closure.
/// A host installing the permit verifies the compiler, worker and toolchain
/// package first. Each request must echo the digest of that permit.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Permit {
    protocol: u8,
    project: String,
    entry: String,
    snapshot: String,
    compiler: String,
    toolchain: String,
    build: bool,
    test: bool,
    max_files: usize,
    max_input: u64,
    max_output: u64,
    max_ms: u64,
    jobs: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Frame {
    protocol: u8,
    permit: String,
    sequence: u32,
    request: Request,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Submit { recipe: Recipe },
    Status { job: String },
    Cancel { job: String },
    Result { job: String },
    List { job: String },
    Get { job: String, artifact: String },
}

fn dispatch(p: &mut Project, grant: &Permit, request: Request) -> Result<Value> {
    Ok(match request {
        Request::Submit { recipe } => {
            ensure!(
                match recipe {
                    Recipe::Build => grant.build,
                    Recipe::Test => grant.test,
                },
                "recipe not authorized"
            );
            json!(p.submit_expected(recipe, Path::new(&grant.entry), Some(&grant.snapshot))?)
        }
        Request::Status { job } => json!({"job":job,"status":p.status(&job)?}),
        Request::Cancel { job } => json!({"job":job,"status":p.cancel(&job)?}),
        Request::Result { job } => {
            ensure!(
                !matches!(
                    p.status(&job)?,
                    super::Status::Queued | super::Status::Running
                ),
                "job still running"
            );
            json!(p.result(&job)?)
        }
        Request::List { job } => json!({"job":job,"artifacts":p.list(&job)?}),
        Request::Get { job, artifact } => {
            let product = p.product(&job, &artifact)?;
            json!({"job":job,"artifact":product.info(),"bytes":product.verified()?})
        }
    })
}

fn emit(out: &mut impl Write, response: Value) -> Result<()> {
    serde_json::to_writer(&mut *out, &response)?;
    out.write_all(b"\n")?;
    out.flush()?;
    Ok(())
}

pub fn serve(base: &Path, mut input: impl BufRead, mut out: impl Write) -> Result<()> {
    let path = base.join("permit.json");
    let bytes = std::fs::read(path)?;
    let permit = format!("{:x}", <sha2::Sha256 as sha2::Digest>::digest(&bytes));
    let grant: Permit = serde_json::from_slice(&bytes)?;
    ensure!(
        grant.protocol == 1 && !grant.toolchain.is_empty(),
        "unsupported worker permit"
    );
    let limits = Limits {
        files: grant.max_files,
        input_bytes: grant.max_input,
        output_bytes: grant.max_output,
        time: Duration::from_millis(grant.max_ms),
        jobs: grant.jobs,
    };
    let mut p = Project::with_compiler(
        grant.project.clone(),
        base.join("input"),
        base.join("work"),
        base.join("output"),
        limits,
        base.join("watt"),
    )?;
    ensure!(
        p.pin == grant.compiler,
        "worker compiler differs from permit"
    );
    let source = p.capture(Path::new(&grant.entry))?;
    ensure!(
        source.digest == grant.snapshot,
        "worker inputs differ from permit"
    );
    let members:Vec<_>=source.files.iter().map(|(name,data)|json!({
        "name":name,"length":data.len(),"sha256":format!("{:x}",<sha2::Sha256 as sha2::Digest>::digest(data))
    })).collect();
    emit(
        &mut out,
        json!({
            "protocol":1,"permit":permit,"project":grant.project,"arch":std::env::consts::ARCH,
            "os":std::env::consts::OS,"toolchain":grant.toolchain,"compiler":p.pin,
            "snapshot":source.digest,"members":members,"limits":limits,
            "host_limits":p.host_limits,
            "recipes":{"build":grant.build,"test":grant.test}
        }),
    )?;
    drop(source);
    // Length bounds apply before allocation. An invalid envelope ends the
    // session, while a denied operation leaves the original job available.
    for sequence in 1..=u32::MAX {
        let mut line = Vec::new();
        if input.by_ref().take(4097).read_until(b'\n', &mut line)? == 0 {
            return Ok(());
        }
        ensure!(
            line.len() <= 4096 && line.ends_with(b"\n"),
            "invalid worker frame"
        );
        let frame: Frame = serde_json::from_slice(&line).context("invalid worker request")?;
        ensure!(
            frame.sequence == sequence && frame.protocol == 1 && frame.permit == permit,
            "worker binding mismatch"
        );
        let result = match dispatch(&mut p, &grant, frame.request) {
            Ok(data) => json!({"ok":true,"data":data}),
            Err(err) => json!({"ok":false,"error":err.to_string()}),
        };
        emit(
            &mut out,
            json!({"protocol":1,"permit":permit,"sequence":sequence,"response":result}),
        )?;
    }
    anyhow::bail!("worker sequence exhausted")
}
