//! Project-scoped local WATT builds. The host supplies the authorized roots,
//! resource policy and compiler. Requests select a source and a typed recipe.
//! No request can choose an executable, environment, argument vector or grant.
//!
//! The first adapter keeps receipts for the lifetime of one local session.
//! The caller serializes project writes with submission and publication.

mod execute;
mod snapshot;
pub mod wire;

use anyhow::{ensure, Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, serde::Deserialize)]
pub enum Recipe {
    Build,
    Test,
}

/// Limits are host policy. The per-job limits and the number of retained
/// jobs bound both the live input closure and the session's output storage.
#[derive(Clone, Copy, Debug, Serialize)]
pub struct Limits {
    pub files: usize,
    pub input_bytes: u64,
    pub output_bytes: u64,
    pub time: Duration,
    pub jobs: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct Identity {
    pub version: u8,
    pub project: String,
    pub job: String,
    pub generation: u64,
    pub recipe: Recipe,
    pub entry: String,
    pub snapshot: String,
    pub compiler_sha256: String,
    pub os: &'static str,
    pub arch: &'static str,
    pub limits: Limits,
}

#[derive(Debug, Serialize)]
pub struct Artifact {
    pub name: &'static str,
    pub media_type: &'static str,
    pub length: u64,
    pub sha256: String,
}

struct Product {
    info: Artifact,
    bytes: Vec<u8>,
}

impl Product {
    fn new(name: &'static str, media_type: &'static str, bytes: Vec<u8>) -> Self {
        let info = Artifact {
            name,
            media_type,
            length: bytes.len() as u64,
            sha256: format!("{:x}", Sha256::digest(&bytes)),
        };
        Self { info, bytes }
    }

    fn verified(&self) -> Result<&[u8]> {
        ensure!(
            self.info.length == self.bytes.len() as u64
                && self.info.sha256 == format!("{:x}", Sha256::digest(&self.bytes)),
            "artifact length or digest mismatch"
        );
        Ok(&self.bytes)
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize)]
pub enum Status {
    Running,
    Cancelled,
    Failed,
    Succeeded,
}

#[derive(Debug, Serialize)]
pub struct Receipt {
    pub identity: Identity,
    pub status: Status,
    pub exit_code: Option<i32>,
    pub elapsed: Duration,
    pub error: Option<String>,
}

type Completion = (Duration, Result<execute::Execution>);

struct Job {
    receipt: Receipt,
    cancel: Arc<AtomicBool>,
    worker: Option<JoinHandle<Completion>>,
    products: Vec<Product>,
}

impl Job {
    // A terminal receipt always includes reaping the child and closing its pipes.
    fn finish(&mut self, cancel: bool) {
        let Some(worker) = self.worker.take() else {
            return;
        };
        let cancelled = cancel && !worker.is_finished();
        if cancelled {
            self.cancel.store(true, Ordering::Release);
        }
        let receipt = &mut self.receipt;
        let (elapsed, outcome) = worker.join().unwrap_or_else(|_| {
            (
                Duration::ZERO,
                Err(anyhow::anyhow!("local build worker stopped unexpectedly")),
            )
        });
        receipt.elapsed = elapsed;
        if cancelled
            && outcome
                .as_ref()
                .err()
                .is_none_or(|e| e.is::<execute::Cancelled>())
        {
            receipt.status = Status::Cancelled;
            return;
        }
        let execution = match outcome {
            Ok(value) => value,
            Err(err) => {
                receipt.status = Status::Failed;
                receipt.error = Some(err.to_string());
                return;
            }
        };
        receipt.exit_code = Some(execution.status);
        receipt.status = if execution.status == 0 {
            Status::Succeeded
        } else {
            Status::Failed
        };
        for (name, bytes) in [("stdout", execution.stdout), ("stderr", execution.stderr)] {
            if !bytes.is_empty() {
                self.products
                    .push(Product::new(name, "application/octet-stream", bytes));
            }
        }
        if let Some(wasm) = execution.wasm {
            self.products
                .push(Product::new("module.wasm", "application/wasm", wasm));
        }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.finish(true);
    }
}

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        if !self.0.as_os_str().is_empty() {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

fn digest(file: &Path) -> Result<String> {
    let mut sha = Sha256::new();
    io::copy(&mut File::open(file)?, &mut sha)?;
    Ok(format!("{:x}", sha.finalize()))
}

fn materialize(work: &Path, snapshot: &snapshot::Snapshot) -> Result<()> {
    let input = work.join("input");
    fs::create_dir(&input)?;
    for (name, bytes) in &snapshot.files {
        let destination = input.join(name);
        fs::create_dir_all(destination.parent().context("missing input parent")?)?;
        let mut f = File::create_new(destination)?;
        f.write_all(bytes)?;
    }
    Ok(())
}

/// Each authenticated host session owns its project handle and its job table.
/// Looking up a job ID can never switch projects or select another session.
pub struct Project {
    id: String,
    root: PathBuf,
    root_id: (u64, u64),
    storage: PathBuf,
    storage_id: (u64, u64),
    output: PathBuf,
    output_id: (u64, u64),
    compiler: PathBuf,
    pin: String,
    limits: Limits,
    generation: u64,
    jobs: BTreeMap<String, Job>,
}

fn directory(path: &Path) -> Result<(u64, u64)> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        meta.is_dir() && path.canonicalize()? == path && path.is_absolute(),
        "expected a canonical directory"
    );
    Ok((meta.dev(), meta.ino()))
}

impl Project {
    /// The two private, operator-owned directories must live outside the
    /// source tree. Output paths are single new names under the second one.
    pub fn open(
        id: String,
        root: PathBuf,
        storage: PathBuf,
        output: PathBuf,
        limits: Limits,
    ) -> Result<Self> {
        Self::with_compiler(id, root, storage, output, limits, std::env::current_exe()?)
    }

    fn with_compiler(
        id: String,
        root: PathBuf,
        storage: PathBuf,
        output: PathBuf,
        limits: Limits,
        compiler: PathBuf,
    ) -> Result<Self> {
        ensure!(!id.is_empty(), "missing project ID");
        let root_id = directory(&root)?;
        let storage_id = directory(&storage)?;
        let output_id = directory(&output)?;
        let uid = fs::metadata("/proc/self")?.uid();
        for path in [&storage, &output] {
            let meta = fs::metadata(path)?;
            ensure!(
                meta.uid() == uid && meta.mode() & 0o777 == 0o700,
                "expected private host directory"
            );
            ensure!(
                !path.starts_with(&root) && !root.starts_with(path),
                "project overlaps host storage"
            );
        }
        ensure!(
            !storage.starts_with(&output) && !output.starts_with(&storage),
            "overlapping host directories"
        );
        let pin = digest(&compiler)?;
        Ok(Self {
            id,
            root,
            root_id,
            storage,
            storage_id,
            output,
            output_id,
            compiler,
            pin,
            limits,
            generation: 0,
            jobs: BTreeMap::new(),
        })
    }

    fn capture(&self, entry: &Path) -> Result<snapshot::Snapshot> {
        ensure!(
            directory(&self.root)? == self.root_id,
            "project root changed"
        );
        let captured = snapshot::capture(
            &self.root,
            entry,
            self.limits.files,
            self.limits.input_bytes,
        )?;
        ensure!(
            directory(&self.root)? == self.root_id,
            "project root changed"
        );
        Ok(captured)
    }

    /// The local adapter admits one active worker per project. The external
    /// host also applies its aggregate admission limit before submission.
    pub fn submit(&mut self, recipe: Recipe, entry: &Path) -> Result<Identity> {
        self.submit_expected(recipe, entry, None)
    }

    fn submit_expected(
        &mut self,
        recipe: Recipe,
        entry: &Path,
        expected: Option<&str>,
    ) -> Result<Identity> {
        ensure!(
            self.jobs.len() < self.limits.jobs,
            "project job budget exhausted"
        );
        ensure!(
            self.jobs
                .values()
                .all(|j| j.worker.as_ref().is_none_or(JoinHandle::is_finished)),
            "project worker busy"
        );
        let snapshot = self.capture(entry)?;
        ensure!(
            expected.is_none_or(|value| snapshot.digest == value),
            "source differs from authorized snapshot"
        );
        // Generation identifies consecutive observations of an input, not a
        // particular request. A test of the just-built source can precede
        // pull, but A -> B -> A never reauthorizes A's old receipts.
        let same_input = self.jobs.values().any(|job| {
            let previous = &job.receipt.identity;
            previous.generation == self.generation
                && previous.entry == snapshot.entry
                && previous.snapshot == snapshot.digest
        });
        let generation = if same_input {
            self.generation
        } else {
            self.generation
                .checked_add(1)
                .context("generation exhausted")?
        };
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let name = format!("{}-{now}-{}", std::process::id(), self.jobs.len());
        ensure!(
            directory(&self.storage)? == self.storage_id
                && fs::metadata(&self.storage)?.mode() & 0o777 == 0o700,
            "private storage changed"
        );
        let dir = self.storage.join(&name);
        DirBuilder::new().mode(0o700).create(&dir)?;
        let mut scratch = Scratch(dir);
        let identity = Identity {
            version: 1,
            project: self.id.clone(),
            job: name.clone(),
            generation,
            recipe,
            entry: snapshot.entry.clone(),
            snapshot: snapshot.digest.clone(),
            compiler_sha256: self.pin.clone(),
            os: std::env::consts::OS,
            arch: std::env::consts::ARCH,
            limits: self.limits,
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let compiler = self.compiler.clone();
        let pin = self.pin.clone();
        let start = Instant::now();
        let deadline = start
            .checked_add(self.limits.time)
            .context("invalid job deadline")?;
        let max_output = self.limits.output_bytes;
        let worker = thread::Builder::new().spawn(move || {
            let outcome = (|| {
                ensure!(digest(&compiler)? == pin, "compiler identity changed");
                materialize(&scratch.0, &snapshot)?;
                let execution = execute::run(
                    &compiler,
                    &scratch.0,
                    &snapshot.entry,
                    recipe,
                    max_output,
                    deadline,
                    &flag,
                )?;
                ensure!(digest(&compiler)? == pin, "compiler identity changed");
                ensure!(Instant::now() < deadline, "WATT job timed out");
                Ok(execution)
            })();
            let cleaned = fs::remove_dir_all(&scratch.0).context("remove private job inputs");
            // Keep the drop guard for panic and failed cleanup paths.
            if cleaned.is_ok() {
                scratch.0.clear();
            }
            drop(scratch);
            (start.elapsed(), cleaned.and(outcome))
        })?;
        let job = Job {
            receipt: Receipt {
                identity: identity.clone(),
                status: Status::Running,
                exit_code: None,
                elapsed: Duration::ZERO,
                error: None,
            },
            cancel,
            worker: Some(worker),
            products: Vec::new(),
        };
        self.generation = generation;
        self.jobs.insert(name, job);
        Ok(identity)
    }

    pub fn status(&mut self, id: &str) -> Result<Status> {
        let job = self.jobs.get_mut(id).context("unknown build job")?;
        if job.worker.as_ref().is_some_and(JoinHandle::is_finished) {
            job.finish(false);
        }
        Ok(job.receipt.status)
    }

    pub fn cancel(&mut self, id: &str) -> Result<Status> {
        let job = self.jobs.get_mut(id).context("unknown build job")?;
        job.finish(true);
        Ok(job.receipt.status)
    }

    pub fn result(&mut self, id: &str) -> Result<&Receipt> {
        let job = self.jobs.get_mut(id).context("unknown build job")?;
        job.finish(false);
        Ok(&job.receipt)
    }

    fn completed(&self, id: &str) -> Result<&Job> {
        let job = self.jobs.get(id).context("unknown build job")?;
        ensure!(job.worker.is_none(), "read the completed job result first");
        Ok(job)
    }

    pub fn list(&self, id: &str) -> Result<Vec<&Artifact>> {
        Ok(self
            .completed(id)?
            .products
            .iter()
            .map(|p| &p.info)
            .collect())
    }

    fn product(&self, id: &str, name: &str) -> Result<&Product> {
        self.completed(id)?
            .products
            .iter()
            .find(|p| p.info.name == name)
            .context("unknown build artifact")
    }

    pub fn get(&self, id: &str, name: &str) -> Result<&[u8]> {
        self.product(id, name)?.verified()
    }
}

struct Staged(PathBuf);

impl Drop for Staged {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

impl Project {
    // The operator owns this private output directory and serializes
    // project edits through the same host lock. Pin the directory handle
    // even during staging. Link installs a fresh, verified file atomically
    // and fails if anything, including a symlink, already occupies the name.
    pub fn pull(&mut self, id: &str, name: &str, destination: &str) -> Result<()> {
        use std::os::fd::AsRawFd;
        ensure!(
            !destination.is_empty()
                && !destination.starts_with('.')
                && !destination.contains(['/', '\\', ':'])
                && !destination.contains(char::is_control),
            "expected one output file name"
        );
        let job = self.completed(id)?;
        let identity = &job.receipt.identity;
        ensure!(
            identity.generation == self.generation,
            "stale build generation"
        );
        let product = self.product(id, name)?;
        let bytes = product.verified()?;
        ensure!(
            directory(&self.output)? == self.output_id,
            "project output directory changed"
        );
        let parent = File::open(&self.output)?;
        let meta = parent.metadata()?;
        ensure!(
            (meta.dev(), meta.ino()) == self.output_id && meta.mode() & 0o777 == 0o700,
            "untrusted output directory"
        );
        let pinned = PathBuf::from(format!("/proc/self/fd/{}", parent.as_raw_fd()));
        let tmp = pinned.join(format!(".watt-{id}.part"));
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&tmp)?;
        let staged = Staged(tmp);
        file.write_all(bytes)?;
        file.sync_all()?;
        ensure!(
            file.metadata()?.len() == product.info.length
                && digest(&staged.0)? == product.info.sha256,
            "staged artifact mismatch"
        );
        let live = self.capture(Path::new(&identity.entry))?;
        ensure!(
            live.digest == identity.snapshot,
            "project changed since submission"
        );
        ensure!(
            directory(&self.output)? == self.output_id,
            "project output directory changed"
        );
        fs::hard_link(&staged.0, pinned.join(destination))
            .context("install new artifact without replacing an existing path")?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "../tests/unit/build_jobs.rs"]
mod tests;
