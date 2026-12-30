//! Client for the restricted V1 worker. The operator owns the authenticated
//! stream, its deadlines, and all pins. Nothing is selected by a source file.
use super::{
    check_manifest, Artifact, HostLimits, Identity, Limits, Project, Receipt, Recipe,
    RemoteSubmission, Status,
};
use anyhow::{bail, ensure, Context, Result};
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::{BufRead, Read, Write};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

/// Independent operator pins for one installed permit. The project supplies
/// the expected source closure, resource limits and numeric host policy.
#[derive(Clone, Copy)]
pub struct WorkerPins<'a> {
    pub permit_sha256: &'a str,
    pub compiler_sha256: &'a str,
    pub toolchain_sha256: &'a str,
    pub os: &'static str,
    pub arch: &'static str,
    pub build: bool,
    pub test: bool,
}

struct Job {
    identity: Identity,
    status: Status,
    receipt: Option<Receipt>,
    manifest: Option<Vec<Artifact>>,
}

pub struct Client<'a, R, W> {
    input: R,
    output: W,
    pins: WorkerPins<'a>,
    project: String,
    entry: String,
    snapshot: String,
    limits: Limits,
    host_limits: HostLimits,
    connection: Arc<()>,
    next: Option<u32>,
    jobs: BTreeMap<String, Job>,
}

/// The caller can inspect the bytes. Only this module can attest to the
/// complete receipt, manifest, and connection that supplied those bytes.
pub struct VerifiedArtifact {
    connection: Arc<()>,
    receipt: Receipt,
    manifest: Vec<Artifact>,
    info: Artifact,
    bytes: Vec<u8>,
}

impl VerifiedArtifact {
    pub(super) fn connection(&self) -> &Arc<()> {
        &self.connection
    }
    pub fn receipt(&self) -> &Receipt {
        &self.receipt
    }
    pub fn manifest(&self) -> &[Artifact] {
        &self.manifest
    }
    pub fn info(&self) -> &Artifact {
        &self.info
    }
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply<T> {
    protocol: u8,
    permit: String,
    sequence: u32,
    response: Answer<T>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Answer<T> {
    ok: bool,
    data: Option<T>,
    error: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct State {
    job: String,
    status: Status,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Outcome {
    identity: Value,
    status: Status,
    exit_code: Option<i32>,
    elapsed: Duration,
    error: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Item {
    name: String,
    media_type: String,
    length: u64,
    sha256: String,
}

impl Item {
    pub(super) fn checked(self) -> Result<Artifact> {
        Artifact::checked(&self.name, &self.media_type, self.length, self.sha256)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    job: String,
    artifacts: Vec<Item>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Transfer {
    job: String,
    artifact: Item,
    bytes: Vec<u8>,
}

fn frame(input: &mut impl BufRead, bound: u64) -> Result<Vec<u8>> {
    let mut line = Vec::new();
    (&mut *input)
        .take(bound.checked_add(1).context("invalid reply bound")?)
        .read_until(b'\n', &mut line)?;
    ensure!(
        line.len() as u64 <= bound && line.pop() == Some(b'\n') && line.starts_with(b"{"),
        "invalid worker reply frame"
    );
    Ok(line)
}

// Stage a whole request before the size check and the first transport write.
fn write_request(out: &mut dyn Write, permit: &str, sequence: u32, request: Value) -> Result<()> {
    serde_json::to_writer(
        &mut *out,
        &json!({"protocol":1,"permit":permit,"sequence":sequence,"request":request}),
    )?;
    out.write_all(b"\n")?;
    Ok(())
}

impl<'a, R: BufRead, W: Write> Client<'a, R, W> {
    pub fn connect(
        mut input: R,
        output: W,
        project: &Project,
        entry: &Path,
        pins: WorkerPins<'a>,
    ) -> Result<Self> {
        for pin in [
            pins.permit_sha256,
            pins.compiler_sha256,
            pins.toolchain_sha256,
        ] {
            ensure!(
                pin.len() == 64 && pin.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
                "invalid worker digest pin"
            );
        }
        ensure!(
            !pins.arch.is_empty() && !pins.os.is_empty(),
            "missing worker platform"
        );
        let source = project.capture(entry)?;
        let members: Vec<_> = source
            .files
            .iter()
            .map(|(name, data)| {
                json!({
                    "name":name,"length":data.len(),"sha256":format!("{:x}",Sha256::digest(data))
                })
            })
            .collect();
        let hello = serde_json::to_vec(&json!({
            "protocol":1,"permit":pins.permit_sha256,"project":project.id,"arch":pins.arch,
            "os":pins.os,"toolchain":pins.toolchain_sha256,"compiler":pins.compiler_sha256,
            "snapshot":source.digest,"members":members,"limits":project.limits,
            "host_limits":project.host_limits,"recipes":{"build":pins.build,"test":pins.test}
        }))?;
        // wire::emit writes compact JSON. The local manifest fixes both the
        // exact expected handshake and its maximum length before reading.
        ensure!(
            frame(&mut input, hello.len() as u64 + 1)? == hello,
            "worker hello mismatch"
        );
        Ok(Self {
            input,
            output,
            pins,
            project: project.id.clone(),
            entry: source.entry,
            snapshot: source.digest,
            limits: project.limits,
            host_limits: project.host_limits.clone(),
            connection: Arc::new(()),
            next: Some(1),
            jobs: BTreeMap::new(),
        })
    }

    fn exchange<T: DeserializeOwned, U>(
        &mut self,
        request: Value,
        artifact_len: u64,
        verify: impl FnOnce(&Self, T) -> Result<U>,
    ) -> Result<U> {
        // Only a valid response (including a well-framed denial) advances
        // the connection. A partial write or malformed reply ends it.
        let sequence = self.next.take().context("closed worker session")?;
        let permit = self.pins.permit_sha256;
        let mut bytes = Vec::new();
        write_request(&mut bytes, permit, sequence, request)?;
        ensure!(bytes.len() <= 4096, "worker request too large");
        // Up to three decimal digits and a comma per byte. Never read an
        // arbitrary length supplied in a get reply, or buffer bytes as Values.
        let bound = artifact_len
            .checked_mul(4)
            .and_then(|n| n.checked_add(65536))
            .context("invalid artifact bound")?;
        self.output.write_all(&bytes)?;
        self.output.flush()?;
        let raw = frame(&mut self.input, bound)?;
        let reply: Reply<T> = if artifact_len == 0 {
            // Metadata echoes include nested policy maps. Reject duplicate
            // keys before comparing them to the operator's typed identity.
            let value: Value = serde_json::from_slice(&raw)?;
            ensure!(
                value["response"].as_object().is_some_and(|v| v.len() == 2)
                    && serde_json::to_vec(&value)? == raw,
                "unexpected worker metadata encoding"
            );
            serde_json::from_value(value)?
        } else {
            serde_json::from_slice(&raw)?
        };
        ensure!(
            reply.protocol == 1 && reply.permit == permit && reply.sequence == sequence,
            "worker reply binding mismatch"
        );
        let next = sequence.checked_add(1);
        let ans = reply.response;
        match (ans.ok, ans.data, ans.error) {
            (true, Some(data), None) => {
                let value = verify(self, data)?;
                self.next = next;
                Ok(value)
            }
            (false, None, Some(error)) => {
                self.next = next;
                bail!("worker rejected request: {error:?}")
            }
            _ => bail!("invalid worker reply"),
        }
    }

    pub fn submit(&mut self, submission: &mut RemoteSubmission) -> Result<Identity> {
        let recipe = submission.recipe();
        ensure!(
            !submission.is_bound()
                && submission.project() == self.project
                && submission.entry() == self.entry
                && submission.snapshot() == self.snapshot,
            "submission differs from worker inputs"
        );
        ensure!(
            match recipe {
                Recipe::Build => self.pins.build,
                Recipe::Test => self.pins.test,
            },
            "recipe not authorized"
        );
        ensure!(
            self.jobs.len() < self.limits.jobs,
            "project job budget exhausted"
        );
        let identity = self.exchange(
            json!({"op":"submit","recipe":recipe}),
            0,
            |client, data: Value| {
                let job = data["job"].as_str().context("missing worker job")?;
                // The V1 worker numbers accepted jobs from zero. Denials do not
                // consume a slot. The timestamp is an identifier, not a local clock.
                let mut fields = job.split('-');
                let pid = fields
                    .next()
                    .and_then(|n| n.parse::<u32>().ok())
                    .context("invalid worker process id")?;
                let time = fields
                    .next()
                    .and_then(|n| n.parse::<u128>().ok())
                    .context("invalid worker job time")?;
                ensure!(
                    pid > 0
                        && job == format!("{pid}-{time}-{}", client.jobs.len())
                        && !client.jobs.contains_key(job),
                    "invalid or repeated worker job"
                );
                // Each connection accepts one fixed snapshot. Its generation is
                // independent of the current editing project's local generation.
                let identity = Identity {
                    version: 1,
                    project: client.project.clone(),
                    job: job.into(),
                    generation: 1,
                    recipe,
                    entry: client.entry.clone(),
                    snapshot: client.snapshot.clone(),
                    compiler_sha256: client.pins.compiler_sha256.into(),
                    os: client.pins.os,
                    arch: client.pins.arch,
                    limits: client.limits,
                    host_limits: client.host_limits.clone(),
                };
                ensure!(
                    data == json!(identity),
                    "worker submission identity mismatch"
                );
                submission.bind(&identity, &client.connection)?;
                Ok(identity)
            },
        )?;
        self.jobs.insert(
            identity.job.clone(),
            Job {
                identity: identity.clone(),
                status: Status::Running,
                receipt: None,
                manifest: None,
            },
        );
        Ok(identity)
    }

    fn job(&self, id: &str) -> Result<&Job> {
        self.jobs.get(id).context("unknown worker job")
    }

    fn job_mut(&mut self, id: &str) -> Result<&mut Job> {
        self.jobs.get_mut(id).context("unknown worker job")
    }

    fn state(&mut self, id: &str, cancel: bool) -> Result<Status> {
        let old = self.job(id)?.status;
        let op = if cancel { "cancel" } else { "status" };
        let status = self.exchange(json!({"op":op,"job":id}), 0, |_, s: State| {
            ensure!(
                s.job == id
                    && s.status != Status::Queued
                    && (old == Status::Running || old == s.status)
                    && (!cancel || s.status != Status::Running),
                "invalid worker job state"
            );
            Ok(s.status)
        })?;
        self.job_mut(id)?.status = status;
        Ok(status)
    }

    pub fn status(&mut self, id: &str) -> Result<Status> {
        self.state(id, false)
    }
    pub fn cancel(&mut self, id: &str) -> Result<Status> {
        self.state(id, true)
    }

    /// A valid refusal while the job runs is retryable. Once observed, the
    /// terminal receipt and its first manifest are immutable in this session.
    pub fn result(&mut self, id: &str) -> Result<&Receipt> {
        if self.job(id)?.receipt.is_none() {
            let receipt =
                self.exchange(json!({"op":"result","job":id}), 0, |client, r: Outcome| {
                    let job = client.job(id)?;
                    ensure!(
                        r.identity == json!(job.identity)
                            && (job.status == Status::Running || job.status == r.status),
                        "worker receipt mismatch"
                    );
                    let valid = match (r.status, r.exit_code, r.error.as_deref()) {
                        (Status::Succeeded, Some(0), None)
                        | (Status::Cancelled, None, None)
                        | (Status::Failed, Some(1..=255), None) => true,
                        (Status::Failed, None, Some(e)) => !e.is_empty(),
                        _ => false,
                    };
                    ensure!(valid, "inconsistent worker result");
                    Ok(Receipt {
                        identity: job.identity.clone(),
                        status: r.status,
                        exit_code: r.exit_code,
                        elapsed: r.elapsed,
                        queued_for: None,
                        error: r.error,
                    })
                })?;
            let job = self.job_mut(id)?;
            job.status = receipt.status;
            job.receipt = Some(receipt);
        }
        self.job(id)?
            .receipt
            .as_ref()
            .context("missing worker receipt")
    }

    pub fn list(&mut self, id: &str) -> Result<&[Artifact]> {
        let job = self.job(id)?;
        ensure!(job.receipt.is_some(), "read the completed job result first");
        if job.manifest.is_none() {
            let manifest =
                self.exchange(json!({"op":"list","job":id}), 0, |client, m: Manifest| {
                    ensure!(m.job == id, "worker artifact list mismatch");
                    let list = m
                        .artifacts
                        .into_iter()
                        .map(Item::checked)
                        .collect::<Result<Vec<_>>>()?;
                    check_manifest(
                        client
                            .job(id)?
                            .receipt
                            .as_ref()
                            .context("missing worker receipt")?,
                        &list,
                        client.limits.output_bytes,
                    )?;
                    Ok(list)
                })?;
            self.job_mut(id)?.manifest = Some(manifest);
        }
        self.job(id)?
            .manifest
            .as_deref()
            .context("missing worker manifest")
    }

    pub fn get(&mut self, id: &str, name: &str) -> Result<VerifiedArtifact> {
        let job = self.job(id)?;
        let manifest = job
            .manifest
            .as_ref()
            .context("list the artifacts first")?
            .clone();
        let info = manifest
            .iter()
            .find(|i| i.name == name)
            .context("unknown worker artifact")?
            .clone();
        self.exchange(
            json!({"op":"get","job":id,"artifact":name}),
            info.length,
            |client, t: Transfer| {
                ensure!(
                    t.job == id && t.artifact.checked()? == info,
                    "worker artifact mismatch"
                );
                info.verify_bytes(&t.bytes)?;
                Ok(VerifiedArtifact {
                    connection: client.connection.clone(),
                    receipt: client
                        .job(id)?
                        .receipt
                        .clone()
                        .context("missing worker receipt")?,
                    manifest,
                    info,
                    bytes: t.bytes,
                })
            },
        )
    }
}

#[cfg(test)]
#[path = "../../tests/unit/build_client.rs"]
mod tests;
