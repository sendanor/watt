//! Single-connection worker adapter for a private directory prepared by the
//! operator. The transport authenticates the peer. Neither paths nor grants
//! come from the client. A disconnect drops the job table and reaps children.
use super::admission::{self, Available};
use super::broker::{self, Broker, Grants, Request as BrokerRequest, Response, Session};
use super::reserved::Policy;
use super::{Limits, Project, Recipe, Status, Unconfirmed};
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};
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

impl Permit {
    fn open_reserved(
        &self,
        source: PathBuf,
        storage: PathBuf,
        output: PathBuf,
        limits: Limits,
        compiler: PathBuf,
    ) -> Result<Project> {
        Project::open_reserved(
            self.project.clone(),
            source,
            storage,
            output,
            limits,
            compiler,
            &self.compiler,
        )
    }

    fn authorize(&self, broker: &mut Broker) -> Result<Session> {
        broker.authorize(
            &self.project,
            Grants {
                build: self.build,
                test: self.test,
                read: true,
                cancel: true,
            },
        )
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Frame {
    protocol: u8,
    permit: String,
    sequence: u32,
    #[serde(deserialize_with = "super::server::object")]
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

pub fn serve(base: &Path, input: impl BufRead, mut out: impl Write) -> Result<()> {
    let bytes = std::fs::read(base.join("permit.json"))?;
    let (permit, grant, limits) = parse_permit(&bytes)?;
    let mut p = Project::with_compiler(
        grant.project.clone(),
        base.join("input"),
        base.join("work"),
        base.join("output"),
        limits,
        base.join("watt"),
    )?;
    emit(&mut out, greeting(&p, &grant, &permit, limits)?)?;
    frames(input, out, &permit, |request| {
        dispatch(&mut p, &grant, request)
    })
}

/// Serve an already authenticated, deadline-bounded stream for an
/// operator-approved permit and the worker host's enforced reservation policy.
pub fn serve_reserved(
    base: &Path,
    input: impl BufRead,
    mut out: impl Write,
    policy: &Policy,
    mut observe: impl FnMut() -> Result<Available>,
) -> Result<()> {
    policy.require_enforced()?;
    admission::checked_private_root(base)?;
    let bytes = super::server::private_config_bytes(&base.join("permit.json"))?;
    let (permit, grant, limits) = parse_permit(&bytes)?;
    ensure!(
        grant.toolchain.len() == 64
            && grant
                .toolchain
                .bytes()
                .all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
            && (grant.build || grant.test)
            && limits.jobs > 0
            && limits.files > 0
            && limits.input_bytes > 0
            && limits.output_bytes > 0
            && !limits.time.is_zero()
            && std::time::Instant::now().checked_add(limits.time).is_some(),
        "invalid reserved worker permit"
    );
    let source = base.join("input");
    let storage = base.join("work");
    let compiler = base.join("watt");
    admission::checked_private_root(&source)?;
    let _compiler = admission::sealed_input(&compiler, &grant.compiler, true)?;
    let project = grant.open_reserved(
        source,
        storage.clone(),
        base.join("output"),
        limits,
        compiler,
    )?;
    let scratch = super::server::claim_scratch(&storage)?;
    policy.check(&project)?;
    let greeting = greeting(&project, &grant, &permit, limits)?;
    let mut broker = Broker::new(1, 1)?;
    broker.register(project)?;
    let session = grant.authorize(&mut broker)?;
    let result = {
        // The authenticated transport may wait for input or a reader until
        // its own deadline. Never hold a finished job's lease for that wait.
        // The supervisor budgets this control thread for the whole session.
        let shared = std::sync::Mutex::new(&mut broker);
        std::thread::scope(|scope| -> Result<()> {
            let (stop, wake) = std::sync::mpsc::channel::<()>();
            let shared = &shared;
            let maintenance = std::thread::Builder::new()
                .spawn_scoped(scope, move || maintain_until_stopped(shared, wake))?;
            let result = emit(&mut out, greeting).and_then(|()| {
                frames(input, out, &permit, |request| {
                    let mut owner = lock_worker(shared)?;
                    dispatch_reserved(&mut owner, &session, &grant, policy, &mut observe, request)
                        .map_err(|error| {
                            if error.is::<Unconfirmed>() {
                                anyhow::anyhow!("worker cancellation unconfirmed; check status")
                            } else {
                                anyhow::anyhow!("worker request declined")
                            }
                        })
                })
            });
            drop(stop);
            join_maintenance(maintenance)?;
            result
        })
    };
    let revoked = broker.revoke(&session);
    // Project::drop cancels and joins its children before settling reservations.
    // On uncertain reaping or lease release, the reservation retains scratch.
    drop(broker);
    super::server::check_empty(&scratch, &storage).context("cannot confirm worker cleanup")?;
    revoked?;
    result
}

fn maintain_until_stopped(
    shared: &std::sync::Mutex<&mut Broker>,
    wake: std::sync::mpsc::Receiver<()>,
) -> Option<anyhow::Error> {
    let mut first = None;
    while matches!(
        wake.recv_timeout(Duration::from_millis(2)),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout)
    ) {
        if let Ok(mut broker) = shared.try_lock() {
            if let Err(error) = broker.reap_finished() {
                if !error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|e| e.kind() == std::io::ErrorKind::WouldBlock)
                {
                    first.get_or_insert(error);
                }
            }
        }
    }
    first
}

fn lock_worker<'a, 'b>(
    shared: &'a std::sync::Mutex<&'b mut Broker>,
) -> Result<std::sync::MutexGuard<'a, &'b mut Broker>> {
    shared
        .lock()
        .map_err(|_| anyhow::anyhow!("worker unavailable"))
}

fn join_maintenance(
    maintenance: std::thread::ScopedJoinHandle<'_, Option<anyhow::Error>>,
) -> Result<()> {
    if let Some(error) = maintenance
        .join()
        .map_err(|_| anyhow::anyhow!("worker maintenance failed"))?
    {
        return Err(error.context("reserved worker maintenance failed"));
    }
    Ok(())
}

fn dispatch_reserved(
    broker: &mut Broker,
    session: &Session,
    grant: &Permit,
    policy: &Policy,
    observe: &mut impl FnMut() -> Result<Available>,
    request: Request,
) -> Result<Value> {
    let request = match request {
        Request::Submit { recipe } => {
            ensure!(
                match recipe {
                    Recipe::Build => grant.build,
                    Recipe::Test => grant.test,
                },
                "recipe not authorized"
            );
            let available = observe()?;
            // Immediate admission preserves the V1 state model. The checked
            // identity describes the retained snapshot that the worker uses.
            let identity = broker.submit_checked(
                session,
                recipe,
                Path::new(&grant.entry),
                policy,
                Some(&available),
                |identity| {
                    ensure!(
                        identity.entry == grant.entry
                            && identity.snapshot == grant.snapshot
                            && identity.compiler_sha256 == grant.compiler
                            && identity.generation == 1,
                        "worker inputs differ from permit"
                    );
                    Ok(())
                },
            )?;
            return Ok(json!(identity));
        }
        Request::Status { job } => BrokerRequest::Status { job },
        Request::Cancel { job } => BrokerRequest::Cancel { job },
        Request::Result { job } => BrokerRequest::Result { job },
        Request::List { job } => BrokerRequest::List { job },
        Request::Get { job, artifact } => return reserved_product(broker, session, job, artifact),
    };
    reserved_reply(broker.dispatch(session, request)?)
}

fn reserved_reply(reply: Response) -> Result<Value> {
    Ok(match reply {
        Response::Status { job, status, .. } | Response::Cancel { job, status } => {
            ensure!(status != Status::Queued, "unexpected queued worker job");
            json!({"job":job,"status":status})
        }
        Response::Result { mut receipt } => {
            ensure!(
                receipt.queued_for.is_none(),
                "unexpected queued worker receipt"
            );
            if receipt.error.is_some() {
                receipt.error = Some("build worker failure".into());
            }
            json!(receipt)
        }
        Response::List { job, artifacts } => json!({"job":job,"artifacts":artifacts}),
        _ => anyhow::bail!("unexpected worker response"),
    })
}

fn artifact_chunk(reply: Response) -> Result<(super::Artifact, Vec<u8>)> {
    match reply {
        Response::Get {
            artifact, bytes, ..
        } => Ok((artifact, bytes)),
        _ => anyhow::bail!("unexpected worker artifact response"),
    }
}

fn reserved_product(
    broker: &mut Broker,
    session: &Session,
    job: String,
    name: String,
) -> Result<Value> {
    let get = |broker: &mut Broker, offset| {
        broker.dispatch(
            session,
            BrokerRequest::Get {
                job: job.clone(),
                artifact: name.clone(),
                offset,
                length: broker::CHUNK_BYTES,
            },
        )
    };
    let (artifact, mut bytes) = artifact_chunk(get(broker, 0)?)?;
    let length = usize::try_from(artifact.length)?;
    ensure!(
        !bytes.is_empty() && bytes.len() <= length,
        "unexpected worker artifact length"
    );
    bytes.try_reserve_exact(length - bytes.len())?;
    // V1 sends one complete artifact. Internally the broker still authorizes
    // and validates length, job identity and content for each bounded read.
    while bytes.len() < length {
        let (item, chunk) = artifact_chunk(get(broker, bytes.len() as u64)?)?;
        ensure!(
            item == artifact && !chunk.is_empty() && chunk.len() <= length - bytes.len(),
            "worker artifact changed"
        );
        bytes.extend_from_slice(&chunk);
    }
    Ok(json!({"job":job,"artifact":artifact,"bytes":bytes}))
}

fn parse_permit(bytes: &[u8]) -> Result<(String, Permit, Limits)> {
    let permit = format!("{:x}", <sha2::Sha256 as sha2::Digest>::digest(bytes));
    let mut json = serde_json::Deserializer::from_slice(bytes);
    let grant: Permit = super::server::object(&mut json)?;
    json.end()?;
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
    Ok((permit, grant, limits))
}

fn greeting(p: &Project, grant: &Permit, permit: &str, limits: Limits) -> Result<Value> {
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
    Ok(json!({
            "protocol":1,"permit":permit,"project":grant.project,"arch":std::env::consts::ARCH,
            "os":std::env::consts::OS,"toolchain":grant.toolchain,"compiler":p.pin,
            "snapshot":source.digest,"members":members,"limits":limits,
            "host_limits":p.host_limits,
            "recipes":{"build":grant.build,"test":grant.test}
    }))
}

fn frames(
    mut input: impl BufRead,
    mut out: impl Write,
    permit: &str,
    mut dispatch: impl FnMut(Request) -> Result<Value>,
) -> Result<()> {
    process_frames(&mut input, &mut out, permit, &mut dispatch)
}

fn process_frames(
    mut input: &mut dyn BufRead,
    mut out: &mut dyn Write,
    permit: &str,
    dispatch: &mut dyn FnMut(Request) -> Result<Value>,
) -> Result<()> {
    // Length bounds apply before allocation. An invalid envelope ends the
    // session, while a denied operation leaves the original job available.
    let mut sequence = 1;
    loop {
        let mut line = Vec::new();
        if Read::take(&mut input, 4097).read_until(b'\n', &mut line)? == 0 {
            return Ok(());
        }
        ensure!(
            line.len() <= 4096 && line.ends_with(b"\n"),
            "invalid worker frame"
        );
        // Both levels require named fields. Stream them through the typed
        // visitors so duplicate keys cannot disappear in an intermediate map.
        let mut json = serde_json::Deserializer::from_slice(&line);
        let frame: Frame = super::server::object(&mut json).context("invalid worker request")?;
        json.end().context("invalid worker request")?;
        ensure!(
            frame.sequence == sequence && frame.protocol == 1 && frame.permit == permit,
            "worker binding mismatch"
        );
        let result = match dispatch(frame.request) {
            Ok(data) => json!({"ok":true,"data":data}),
            Err(err) => json!({"ok":false,"error":err.to_string()}),
        };
        emit(
            &mut out,
            json!({"protocol":1,"permit":permit,"sequence":sequence,"response":result}),
        )?;
        sequence = next_sequence(sequence)?;
    }
}

fn next_sequence(current: u32) -> Result<u32> {
    current.checked_add(1).context("worker sequence exhausted")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maintenance_panic_denies_further_worker_access() -> Result<()> {
        let mut broker = Broker::new(1, 1)?;
        let permit = json!({
            "protocol": 1, "project": "absent", "entry": "main.watt",
            "snapshot": "a".repeat(64), "compiler": "b".repeat(64),
            "toolchain": "c".repeat(64), "build": true, "test": false,
            "max_files": 1, "max_input": 4096, "max_output": 4096, "max_ms": 1000, "jobs": 1
        });
        let (_, grant, _) = parse_permit(&serde_json::to_vec(&permit)?)?;
        let denial = grant
            .authorize(&mut broker)
            .err()
            .context("unexpected session")?;
        assert_eq!(denial.to_string(), "unknown project");
        let shared = std::sync::Mutex::new(&mut broker);
        std::thread::scope(|scope| {
            let worker = scope.spawn(|| {
                let _guard = shared.lock().unwrap();
                panic!("private maintenance detail");
            });
            assert_eq!(
                join_maintenance(worker).unwrap_err().to_string(),
                "worker maintenance failed"
            );
        });
        assert_eq!(
            lock_worker(&shared).err().unwrap().to_string(),
            "worker unavailable"
        );
        Ok(())
    }

    #[test]
    fn reserved_replies_reject_crossed_control_and_artifact_messages() -> Result<()> {
        let list = || Response::List {
            job: "one".into(),
            artifacts: Vec::new(),
        };
        assert_eq!(reserved_reply(list())?, json!({"job":"one","artifacts":[]}));
        assert_eq!(
            artifact_chunk(list()).unwrap_err().to_string(),
            "unexpected worker artifact response"
        );
        let chunk = || Response::Get {
            job: "one".into(),
            artifact: super::super::Artifact::checked(
                "stdout",
                "application/octet-stream",
                1,
                format!("{:x}", <sha2::Sha256 as sha2::Digest>::digest([42u8])),
            )
            .unwrap(),
            offset: 0,
            bytes: vec![42],
        };
        assert_eq!(artifact_chunk(chunk())?.1, [42]);
        assert_eq!(
            reserved_reply(chunk()).unwrap_err().to_string(),
            "unexpected worker response"
        );
        assert_eq!(
            reserved_reply(Response::Cancel {
                job: "one".into(),
                status: Status::Queued
            })
            .unwrap_err()
            .to_string(),
            "unexpected queued worker job"
        );
        Ok(())
    }

    #[test]
    fn last_worker_sequence_cannot_wrap_to_zero() -> Result<()> {
        let request =
            br#"{"protocol":1,"permit":"p","sequence":1,"request":{"op":"list","job":"one"}}
"#;
        let mut output = [0; 1];
        let error = frames(&request[..], &mut output[..], "p", |_| Ok(json!([]))).unwrap_err();
        assert!(error.downcast_ref::<serde_json::Error>().unwrap().is_io());
        assert_eq!(output, [b'{']);
        assert_eq!(next_sequence(u32::MAX - 1)?, u32::MAX);
        assert_eq!(
            next_sequence(u32::MAX).unwrap_err().to_string(),
            "worker sequence exhausted"
        );
        Ok(())
    }
}
