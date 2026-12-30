//! Project-scoped local WATT builds. The host supplies the authorized roots,
//! resource policy and compiler. Requests select a source and a typed recipe.
//! No request can choose an executable, environment, argument vector or grant.
//!
//! The first adapter keeps receipts for the lifetime of one local session.
//! The caller serializes project writes with submission and publication.

pub mod admission;
pub mod broker;
pub mod cli;
pub mod client;
mod commands;
pub mod compiler_features;
mod durable_queue;
mod execute;
pub mod frontend;
pub mod generation_supervisor;
pub mod journal;
pub mod local;
mod product;
pub mod profile_manifest;
pub mod reserved;
pub mod retained_products;
mod rpc;
pub mod server;
mod snapshot;
mod tools;
pub mod wire;

use anyhow::{ensure, Context, Result};
pub use durable_queue::{RecoveryStop, SupervisedBuild};
pub use execute::HostLimits;
use product::Product;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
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
    pub host_limits: HostLimits,
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize)]
pub struct Artifact {
    pub name: &'static str,
    pub media_type: &'static str,
    pub length: u64,
    pub sha256: String,
}

impl Artifact {
    // Match the fixed products of Job::finish. Keep received names out of
    // file paths and avoid interning arbitrary worker strings.
    fn checked(name: &str, media_type: &str, length: u64, sha256: String) -> Result<Self> {
        let (name, media_type) = Self::shape(name, media_type, length, &sha256)?;
        Ok(Self {
            name,
            media_type,
            length,
            sha256,
        })
    }

    fn shape(
        name: &str,
        media_type: &str,
        length: u64,
        sha256: &str,
    ) -> Result<(&'static str, &'static str)> {
        let shape = match name {
            "module.wasm" => ("module.wasm", "application/wasm"),
            "stdout" => ("stdout", "application/octet-stream"),
            "profile-manifest" => ("profile-manifest", "application/json"),
            "stderr" => ("stderr", "application/octet-stream"),
            _ => anyhow::bail!("unknown build artifact"),
        };
        ensure!(
            media_type == shape.1
                && length > 0
                && (name != "module.wasm" || length >= 8)
                && sha256.len() == 64
                && sha256
                    .bytes()
                    .all(|c| c.is_ascii_digit() || matches!(c, b'a'..=b'f')),
            "invalid artifact metadata"
        );
        Ok(shape)
    }

    fn check_listing(&self, name: &str, manifest: &[Artifact]) -> Result<()> {
        let item = manifest
            .iter()
            .find(|item| item.name == name)
            .context("missing build artifact")?;
        ensure!(item == self, "artifact differs from manifest");
        Ok(())
    }

    fn verify_bytes(&self, bytes: &[u8]) -> Result<()> {
        ensure!(
            self.length == bytes.len() as u64
                && self.sha256 == format!("{:x}", Sha256::digest(bytes)),
            "artifact length or digest mismatch"
        );
        if self.name == "module.wasm" {
            // Validate the entire build product before exposing or installing
            // it. A correct digest can still describe a malformed module.
            // Use the build profile so a compile-only feature stays portable.
            ensure!(
                bytes.starts_with(b"\0asm\x01\0\0\0"),
                "expected a WebAssembly module"
            );
            crate::compiler::validate_for_build(bytes)?;
        }
        Ok(())
    }
}

fn check_manifest(receipt: &Receipt, manifest: &[Artifact], max_bytes: u64) -> Result<()> {
    match (receipt.status, receipt.exit_code) {
        (Status::Succeeded, Some(0)) => {}
        (Status::Failed, Some(code)) if code != 0 => {}
        (Status::Failed | Status::Cancelled, None) => {
            ensure!(
                manifest.is_empty(),
                "unexpected products without a completed command"
            );
            return Ok(());
        }
        _ => anyhow::bail!("invalid artifact receipt"),
    }
    let mut remaining = max_bytes.min(receipt.identity.limits.output_bytes);
    let mut names = std::collections::BTreeSet::new();
    for item in manifest {
        Artifact::shape(item.name, item.media_type, item.length, &item.sha256)?;
        ensure!(names.insert(item.name), "duplicate build artifact");
        remaining = remaining
            .checked_sub(item.length)
            .context("artifact manifest exceeds output limit")?;
    }
    let built = receipt.identity.recipe == Recipe::Build && receipt.status == Status::Succeeded;
    ensure!(
        names.contains("module.wasm") == built,
        "unexpected build artifact manifest"
    );
    let profiled = receipt.identity.recipe == Recipe::Test
        && receipt.identity.entry.starts_with("rust-llvm:")
        && receipt.status == Status::Succeeded;
    ensure!(
        names.contains("profile-manifest") == profiled && (!profiled || !names.contains("stderr")),
        "unexpected Rust profile manifest"
    );
    // The test recipe emits at least one result line on success. A
    // diagnostic stream alone cannot stand in for the test report.
    if receipt.identity.recipe == Recipe::Test && receipt.status == Status::Succeeded {
        ensure!(names.contains("stdout"), "missing test output");
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, serde::Deserialize)]
pub enum Status {
    Queued,
    Running,
    Cancelled,
    Failed,
    Succeeded,
}

// This marker crosses the local transport without exposing the underlying
// host error. An operation may have taken effect before settlement failed.
#[derive(Debug, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum Unconfirmed {
    Cancel,
}

impl std::fmt::Display for Unconfirmed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancel => f.write_str(
                "Cancellation outcome uncertain. Host reservation release unconfirmed. Check job status.",
            ),
        }
    }
}

impl std::error::Error for Unconfirmed {}

#[derive(Debug, Clone, Serialize)]
pub struct Receipt {
    pub identity: Identity,
    pub status: Status,
    pub exit_code: Option<i32>,
    pub elapsed: Duration,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queued_for: Option<Duration>,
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
        if cancel && !worker.is_finished() {
            self.cancel.store(true, Ordering::Release);
        }
        // A reserved socket request may have signalled asynchronously.
        // Preserve the same cancelled-vs-failed classification on reap.
        let cancelled = self.cancel.load(Ordering::Acquire);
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
        if let Some(manifest) = execution.profile_manifest {
            self.products.push(Product::new(
                "profile-manifest",
                "application/json",
                manifest,
            ));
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

fn materialize(
    work: &Path,
    snapshot: &snapshot::Snapshot,
    input_bytes: u64,
    deadline: Instant,
    cancelled: &AtomicBool,
) -> Result<()> {
    let check = || -> Result<()> {
        ensure!(!cancelled.load(Ordering::Acquire), execute::Cancelled);
        ensure!(Instant::now() < deadline, "WATT job timed out");
        Ok(())
    };
    check()?;
    // Check the whole sealed snapshot before creating even the first path.
    // Preparation must stay within the same byte grant as capture.
    let mut remaining = input_bytes;
    for bytes in snapshot.files.values() {
        remaining = remaining
            .checked_sub(bytes.len() as u64)
            .with_context(|| format!("WATT job input exceeds {input_bytes} bytes"))?;
    }
    check()?;
    let input = work.join("input");
    fs::create_dir(&input)?;
    for (name, bytes) in &snapshot.files {
        check()?;
        let destination = input.join(name);
        fs::create_dir_all(destination.parent().context("missing input parent")?)?;
        let mut f = File::create_new(destination)?;
        // Limit the work between cancellation and deadline checks without
        // allocating an additional copy or changing the input byte grant.
        for chunk in bytes.chunks(8192) {
            check()?;
            f.write_all(chunk)?;
        }
        // Seal both private copies on their original descriptors. The gate
        // checks the mode as well as the bytes before launching a saved test.
        if snapshot.entry == snapshot::SUITE {
            f.set_permissions(fs::Permissions::from_mode(0o400))?;
        }
    }
    check()
}

// A generation belongs to one local project session. Equal numbers on
// different workers or a later return to identical bytes grant no access.
struct Generation {
    number: u64,
    edit: u64,
    entry: String,
    snapshot: String,
}

struct RemoteJob {
    connection: Arc<()>,
    job: String,
    generation: u64,
}

/// Created before submission and bound once by the authenticated client.
/// A peer cannot supply or reconstruct the local generation handle.
pub struct RemoteSubmission {
    project: String,
    recipe: Recipe,
    local: Arc<Generation>,
    bound: Option<RemoteJob>,
}

impl RemoteSubmission {
    pub fn project(&self) -> &str {
        &self.project
    }

    pub fn entry(&self) -> &str {
        &self.local.entry
    }

    pub fn recipe(&self) -> Recipe {
        self.recipe
    }

    pub fn snapshot(&self) -> &str {
        &self.local.snapshot
    }

    pub fn is_bound(&self) -> bool {
        self.bound.is_some()
    }

    fn check_input(&self, identity: &Identity) -> Result<()> {
        ensure!(
            identity.version == 1
                && identity.project == self.project
                && identity.recipe == self.recipe
                && identity.entry == self.local.entry
                && identity.snapshot == self.local.snapshot,
            "remote submission input mismatch"
        );
        Ok(())
    }

    fn bind(&mut self, identity: &Identity, connection: &Arc<()>) -> Result<()> {
        ensure!(!self.is_bound(), "remote submission already bound");
        self.check_input(identity)?;
        ensure!(
            !identity.job.is_empty() && identity.generation > 0,
            "missing remote job identity"
        );
        self.bound = Some(RemoteJob {
            connection: connection.clone(),
            job: identity.job.clone(),
            generation: identity.generation,
        });
        Ok(())
    }

    fn check_job(&self, identity: &Identity, connection: &Arc<()>) -> Result<()> {
        let submitted = self.bound.as_ref().context("missing remote submission")?;
        self.check_input(identity)?;
        ensure!(
            Arc::ptr_eq(&submitted.connection, connection)
                && identity.job == submitted.job
                && identity.generation == submitted.generation,
            "remote artifact belongs to another job"
        );
        Ok(())
    }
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
    reserved_compiler: bool,
    saved: Option<Arc<snapshot::SavedPair>>,
    limits: Limits,
    host_limits: HostLimits,
    editor: Option<Arc<broker::WorkspaceState>>,
    current: Option<Arc<Generation>>,
    durable: Option<durable_queue::DurableQueue>,
    jobs: BTreeMap<String, Job>,
    reservations: BTreeMap<String, reserved::Reservation>,
    pending: Option<PendingAdmission>,
    reservation_cursor: Option<String>,
}

#[derive(Clone, Copy)]
enum AdmissionMode<'a> {
    Immediate(&'a admission::Available),
    Queue(u64),
}

enum Input<'a> {
    Source(&'a Path),
    Rust(
        Arc<compiler_features::RustTarget>,
        &'a compiler_features::ProfileId,
    ),
}

struct PendingAdmission {
    rust: Option<Box<compiler_features::BoundRust>>,
    session: u64,
    id: String,
    snapshot: snapshot::Snapshot,
    since: Instant,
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

    /// Host-only constructor for an explicitly reviewed, sealed native CLI.
    /// A reserved submission separately verifies the immutable artifact claim.
    pub fn open_reserved(
        id: String,
        root: PathBuf,
        storage: PathBuf,
        output: PathBuf,
        limits: Limits,
        compiler: PathBuf,
        expected_sha256: &str,
    ) -> Result<Self> {
        admission::checked_sealed_artifact(&compiler, expected_sha256)?;
        let mut project = Self::with_compiler(id, root, storage, output, limits, compiler)?;
        ensure!(
            project.pin == expected_sha256,
            "compiler does not match reviewed artifact digest"
        );
        project.reserved_compiler = true;
        Ok(project)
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
            reserved_compiler: false,
            saved: None,
            limits,
            host_limits: HostLimits::read()?,
            editor: None,
            current: None,
            durable: None,
            jobs: BTreeMap::new(),
            reservations: BTreeMap::new(),
            pending: None,
            reservation_cursor: None,
        })
    }

    fn capture(&self, entry: &Path) -> Result<snapshot::Snapshot> {
        ensure!(
            directory(&self.root)? == self.root_id,
            "project root changed"
        );
        if entry.as_os_str() == snapshot::SUITE {
            return self
                .saved
                .as_ref()
                .context("no saved test authorized")?
                .capture();
        }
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

    // Local and remote observations advance the same sequence. A test of
    // the just-built source can precede pull, but A -> B -> A cannot
    // reauthorize an earlier receipt, even with an identical digest.
    fn observe(&self, entry: &Path) -> Result<(snapshot::Snapshot, Arc<Generation>)> {
        // The editor and the installer acquire the same nonblocking guard.
        // Never hold it while waiting for a worker or a host reservation.
        let guard = self
            .editor
            .as_deref()
            .map(broker::WorkspaceState::lock)
            .transpose()?;
        let edit = guard.as_deref().copied().unwrap_or(0);
        let snapshot = self.capture(entry)?;
        let local = self.generation_for(&snapshot, edit)?;
        Ok((snapshot, local))
    }

    fn generation_for(&self, snapshot: &snapshot::Snapshot, edit: u64) -> Result<Arc<Generation>> {
        let mut number = 1;
        if let Some(current) = &self.current {
            if current.edit == edit
                && current.entry == snapshot.entry
                && current.snapshot == snapshot.digest
            {
                return Ok(current.clone());
            }
            number = current
                .number
                .checked_add(1)
                .context("generation exhausted")?;
        }
        if let Some(durable) = &self.durable {
            number = durable.allocate()?;
        }
        Ok(Arc::new(Generation {
            number,
            edit,
            entry: snapshot.entry.clone(),
            snapshot: snapshot.digest.clone(),
        }))
    }

    /// Observe the authorized local sources before asking the remote worker
    /// to submit a job. This neither starts work nor materializes an output.
    pub fn prepare_remote(&mut self, recipe: Recipe, entry: &Path) -> Result<RemoteSubmission> {
        ensure!(
            self.durable.is_none(),
            "durable queue remote launch requires a verified supervisor"
        );
        ensure!(
            entry.as_os_str() != snapshot::SUITE,
            "saved tests require a reserved local worker"
        );
        let (_, local) = self.observe(entry)?;
        self.current = Some(local.clone());
        Ok(RemoteSubmission {
            project: self.id.clone(),
            recipe,
            local,
            bound: None,
        })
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
        self.submit_inner(recipe, Input::Source(entry), expected, None, |_| Ok(()))
    }

    /// Coordinated host-only pilot. The caller owns actual CPU/resource
    /// enforcement and the shared legacy exclusion policy. This is not a wire
    /// command or a production-admission enable switch.
    pub fn submit_reserved(
        &mut self,
        recipe: Recipe,
        entry: &Path,
        policy: &reserved::Policy,
        available: &admission::Available,
    ) -> Result<Identity> {
        self.submit_inner(
            recipe,
            Input::Source(entry),
            None,
            Some((policy, AdmissionMode::Immediate(available))),
            |_| Ok(()),
        )
    }

    fn settle_reservation(&mut self, id: &str) -> Result<()> {
        self.settle_reservation_with(id, true)
    }
    fn settle_reservation_with(&mut self, id: &str, wait: bool) -> Result<()> {
        if self.durable.is_some() {
            return self.settle_durable_queue(id, wait);
        }
        if let Some(reservation) = self.reservations.get_mut(id) {
            if wait {
                reservation.settle()?;
            } else {
                reservation.settle_now()?;
            }
            self.reservations.remove(id);
        }
        Ok(())
    }
    // Advance a fair cursor before attempting exactly one reservation. Do not
    // join a running worker, and do not release without separate reap proof.
    // Even an orphan or repeated ledger error cannot monopolize later ticks.
    fn retry_one_settled_reservation(&mut self, wait: bool) -> Result<()> {
        use std::ops::Bound::{Excluded, Unbounded};
        let next = self
            .reservation_cursor
            .as_ref()
            .and_then(|cursor| {
                self.reservations
                    .range((Excluded(cursor.clone()), Unbounded))
                    .next()
                    .map(|(id, _)| id.clone())
            })
            .or_else(|| self.reservations.keys().next().cloned());
        let Some(id) = next else {
            self.reservation_cursor = None;
            return Ok(());
        };
        self.reservation_cursor = Some(id.clone());
        if let Some(job) = self.jobs.get_mut(&id) {
            if job.receipt.status == Status::Queued {
                return Ok(());
            }
            if job
                .worker
                .as_ref()
                .is_some_and(|worker| !worker.is_finished())
            {
                return Ok(());
            }
            job.finish(false);
        }
        let result = self.settle_reservation_with(&id, wait);
        if wait {
            result
        } else {
            result.with_context(|| format!("release reservation {id}"))
        }
    }
    // The host maintenance path is nonblocking on the shared ledger. An
    // explicit local submission keeps the original bounded wait for its own
    // previously completed job; actual status/result/cancel are unchanged.
    fn retry_settled_reservations(&mut self) -> Result<()> {
        self.retry_one_settled_reservation(true)
    }
    fn reap_finished_now(&mut self) -> Result<()> {
        self.retry_one_settled_reservation(false)
    }

    fn submit_inner(
        &mut self,
        recipe: Recipe,
        entry: Input<'_>,
        expected: Option<&str>,
        admit: Option<(&reserved::Policy, AdmissionMode<'_>)>,
        check_reply: impl FnOnce(&Identity) -> Result<()>,
    ) -> Result<Identity> {
        self.retry_settled_reservations()?;
        if let Some(durable) = &self.durable {
            let Some((policy, AdmissionMode::Queue(_))) = admit else {
                anyhow::bail!("durable jobs require queued reserved admission");
            };
            durable.check_policy(self, policy)?;
            // A queue-only journal can still record never-started source
            // tests. A supervised project must be dispatchable as submitted.
            if self.saved.is_some() || policy.supervised() {
                if let Input::Source(path) = &entry {
                    self.check_supervised_recipe(recipe, path)?;
                }
            }
            durable.ready()?;
        }
        ensure!(
            self.reservations.is_empty(),
            "project has an unsettled reserved job"
        );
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
        let saved = matches!(entry, Input::Source(path) if path.as_os_str() == snapshot::SUITE);
        if saved {
            ensure!(
                recipe == Recipe::Test && admit.is_some() && self.reserved_compiler,
                "saved tests require a reserved test worker"
            );
        }
        let (snapshot, local) = match &entry {
            Input::Source(path) => self.observe(path)?,
            Input::Rust(target, profile) => {
                ensure!(
                    recipe == Recipe::Test
                        && self.reserved_compiler
                        && matches!(admit, Some((policy, AdmissionMode::Queue(_)))
                            if self.durable.is_none() || (self.saved.is_none() && !policy.supervised())),
                    "compiler tests require queued admission"
                );
                let snapshot = target.snapshot(profile)?;
                let edit = self
                    .editor
                    .as_deref()
                    .map(|editor| editor.lock().map(|revision| *revision))
                    .transpose()?
                    .unwrap_or_default();
                let generation = self.generation_for(&snapshot, edit)?;
                (snapshot, generation)
            }
        };
        ensure!(
            expected.is_none_or(|value| snapshot.digest == value),
            "source differs from authorized snapshot"
        );
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let name = format!("{}-{now}-{}", std::process::id(), self.jobs.len());
        self.check_submission_storage(admit.map(|(policy, _)| policy))?;
        let identity = Identity {
            version: 1,
            project: self.id.clone(),
            job: name,
            generation: local.number,
            recipe,
            entry: snapshot.entry.clone(),
            snapshot: snapshot.digest.clone(),
            compiler_sha256: self.pin.clone(),
            os: std::env::consts::OS,
            arch: std::env::consts::ARCH,
            limits: self.limits,
            host_limits: self.host_limits.clone(),
        };
        // The socket must be able to acknowledge this exact identity before
        // allocating worker scratch, reserving resources or launching a job.
        let rust = match entry {
            Input::Source(_) => None,
            Input::Rust(target, profile) => Some(Box::new(target.bind(profile, &identity)?)),
        };
        if saved && self.durable.is_some() {
            // Validate the sealed inventory before issuing a durable ticket.
            // The reaped worker must independently satisfy it at publication.
            compiler_features::SavedFeature::prepare(&identity, &snapshot)?;
        }
        check_reply(&identity)?;
        self.admit_submission(identity, local, snapshot, rust, saved, admit)
    }

    fn check_submission_storage(&self, policy: Option<&reserved::Policy>) -> Result<()> {
        ensure!(
            directory(&self.storage)? == self.storage_id
                && fs::metadata(&self.storage)?.mode() & 0o777 == 0o700,
            "private storage changed"
        );
        if let Some(policy) = policy {
            policy.check(self)?;
        }
        Ok(())
    }

    fn admit_submission(
        &mut self,
        identity: Identity,
        local: Arc<Generation>,
        snapshot: snapshot::Snapshot,
        mut rust: Option<Box<compiler_features::BoundRust>>,
        saved: bool,
        admit: Option<(&reserved::Policy, AdmissionMode<'_>)>,
    ) -> Result<Identity> {
        let name = identity.job.clone();
        let dir = self.storage.join(&name);
        DirBuilder::new().mode(0o700).create(&dir)?;
        let mut scratch = Some(Scratch(dir.clone()));
        if let Some((policy, available)) = admit {
            let reservation = policy.prepare(
                self,
                &name,
                scratch.take().context("missing job scratch")?,
                saved,
                rust.as_deref(),
            )?;
            if let Some(program) = &mut rust {
                program.ticket = Some(reservation.journal_ticket()?);
            }
            self.reservations.insert(name.clone(), reservation);
            if let Some(durable) = &self.durable {
                let reservation = self
                    .reservations
                    .get_mut(&name)
                    .context("missing durable reservation")?;
                if let Err(error) = durable.queue(&identity, reservation) {
                    if error
                        .downcast_ref::<io::Error>()
                        .is_some_and(journal::rejected_before_write)
                    {
                        // This exact ticket has no published journal record
                        // and cannot have started. Keep it if ledger
                        // cancellation itself has an uncertain outcome.
                        ensure!(
                            reservation.never_started(),
                            "durable reservation may have started"
                        );
                        reservation
                            .settle()
                            .context("retain unsettled rejected durable reservation")?;
                        self.reservations.remove(&name);
                    }
                    // An uncertain or inconsistent journal retains the
                    // untouched ticket and scratch for operator recovery.
                    return Err(error);
                }
            }
            let available = match available {
                AdmissionMode::Immediate(free) => free,
                AdmissionMode::Queue(session) => {
                    // Acknowledged jobs keep this exact pending ticket across ticks.
                    // Bounded to one unsettled job per project; no worker exists yet.
                    self.pending = Some(PendingAdmission {
                        rust,
                        session,
                        id: name.clone(),
                        snapshot,
                        since: Instant::now(),
                    });
                    self.jobs.insert(
                        name,
                        Job {
                            receipt: Receipt {
                                identity: identity.clone(),
                                status: Status::Queued,
                                exit_code: None,
                                elapsed: Duration::ZERO,
                                queued_for: Some(Duration::ZERO),
                                error: None,
                            },
                            cancel: Arc::new(AtomicBool::new(false)),
                            worker: None,
                            products: Vec::new(),
                        },
                    );
                    self.current = Some(local);
                    return Ok(identity);
                }
            };
            let start_result = self.reservations.get_mut(&name).unwrap().start(available);
            match start_result {
                Ok(true) => {}
                Ok(false) => {
                    self.settle_reservation(&name)?;
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::WouldBlock,
                        "host admission busy; retry submission",
                    )
                    .into());
                }
                Err(error) => {
                    self.settle_reservation(&name)
                        .context("retain unsettled host admission")?;
                    return Err(error);
                }
            }
        }
        let job = self.launch(&identity, snapshot, scratch, None, None)?;
        self.current = Some(local);
        self.jobs.insert(name, job);
        Ok(identity)
    }

    fn launch(
        &mut self,
        identity: &Identity,
        snapshot: snapshot::Snapshot,
        mut scratch: Option<Scratch>,
        queued_for: Option<Duration>,
        rust: Option<Box<compiler_features::BoundRust>>,
    ) -> Result<Job> {
        // Current launcher is inside the service-wide unit, not an external
        // per-generation supervisor. Never set Running or spawn here for a
        // durable queue. Future launcher must durably mark the exact binding
        // Running before launch and prove retirement before terminal output.
        ensure!(
            self.durable.is_none(),
            "durable active launch requires a verified generation supervisor"
        );
        let name = identity.job.clone();
        let dir = self.storage.join(&name);
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let compiler = self.compiler.clone();
        let pin = self.pin.clone();
        let start = Instant::now();
        let deadline = start
            .checked_add(self.limits.time)
            .context("invalid job deadline")?;
        let saved = if identity.entry == snapshot::SUITE {
            Some(self.saved.clone().context("missing saved test binding")?)
        } else {
            None
        };
        let (profiles, proof, placement) =
            if let Some(reservation) = self.reservations.get_mut(&name) {
                reservation.before_spawn();
                (
                    Some(reservation.profiles.clone()),
                    Some(reservation.safe.clone()),
                    reservation.resources.take(),
                )
            } else {
                (None, None, None)
            };
        let request = identity.clone();
        let worker = thread::Builder::new().spawn(move || {
            let mut child_safe = true;
            let outcome = (|| {
                if let Some(policy) = &placement {
                    policy.bind(
                        &dir,
                        profiles.as_deref().context("missing reserved profiles")?,
                    )?;
                }
                ensure!(digest(&compiler)? == pin, "compiler identity changed");
                // The logical input must fit the worker's allocation even
                // before creating files. The disk monitor also checks the
                // actual allocated blocks, including directory overhead.
                let input_budget = placement
                    .as_ref()
                    .map_or(request.limits.input_bytes, |policy| {
                        request.limits.input_bytes.min(policy.limit.disk)
                    });
                materialize(&dir, &snapshot, input_budget, deadline, &flag)?;
                let feature = if let Some(pair) = &saved {
                    // The queued bytes, original pinned sources and private
                    // files must still describe the identical test pair.
                    ensure!(pair.capture()? == snapshot, "stale saved test");
                    pair.check_copy(&dir.join("input"))?;
                    Some(compiler_features::SavedFeature::prepare(
                        &request, &snapshot,
                    )?)
                } else {
                    None
                };
                let execution = if let Some(program) = rust {
                    let profiles = profiles
                        .as_deref()
                        .context("missing reserved Rust profile directory")?;
                    let placement = placement
                        .as_ref()
                        .context("missing compiler worker placement")?;
                    execute::run_rust(
                        &program,
                        &dir,
                        &request,
                        deadline,
                        &flag,
                        (profiles, placement),
                        &mut child_safe,
                    )?
                } else {
                    execute::run(
                        &compiler,
                        &dir,
                        &request,
                        deadline,
                        &flag,
                        profiles
                            .as_deref()
                            .map(|dir| (dir, placement.as_ref().map(|p| &p.limit))),
                        &mut child_safe,
                    )?
                };
                ensure!(digest(&compiler)? == pin, "compiler identity changed");
                // Never translate a failed run to success via its text. For
                // exit zero verify the entire stdout of this reaped child
                // before exposing a successful receipt or any products.
                if let Some(bound) = feature {
                    if execution.status == 0 {
                        bound.verify(&request, &execution.stdout)?;
                    }
                }
                ensure!(Instant::now() < deadline, "WATT job timed out");
                Ok(execution)
            })();
            let cleaned = if let Some(mut legacy) = scratch.take() {
                let cleaned = fs::remove_dir_all(&legacy.0).context("remove private job inputs");
                if cleaned.is_ok() {
                    legacy.0.clear();
                }
                cleaned
            } else {
                Ok(())
            };
            // Publish only after all worker operations; panic or failed wait
            // cannot make the owner release a potentially live reservation.
            if let Some(proof) = proof {
                proof.store(child_safe, Ordering::Release);
            }
            let result = cleaned.and(outcome);
            if let (Some(placement), Some(profiles), Err(cause)) = (&placement, &profiles, &result)
            {
                let record = serde_json::json!({
                    "event": "worker_failure",
                    "job": request.job,
                    "reaped_or_not_started": child_safe,
                    "causes": cause.chain().map(ToString::to_string).collect::<Vec<_>>(),
                });
                let _ = execute::audit(placement, &dir, profiles, record.to_string().as_bytes());
            }
            (start.elapsed(), result)
        });
        let worker = self.record_spawn(&name, worker)?;
        Ok(Job {
            receipt: Receipt {
                identity: identity.clone(),
                status: Status::Running,
                exit_code: None,
                elapsed: Duration::ZERO,
                queued_for,
                error: None,
            },
            cancel,
            worker: Some(worker),
            products: Vec::new(),
        })
    }

    fn record_spawn(
        &mut self,
        name: &str,
        worker: std::io::Result<JoinHandle<Completion>>,
    ) -> Result<JoinHandle<Completion>> {
        match worker {
            Ok(worker) => {
                if let Some(r) = self.reservations.get_mut(name) {
                    r.spawned();
                }
                Ok(worker)
            }
            Err(error) => {
                if let Some(r) = self.reservations.get_mut(name) {
                    r.spawn_failed();
                    self.settle_reservation(name)
                        .context("retain unsettled host admission after spawn failure")?;
                }
                Err(error.into())
            }
        }
    }

    // Expiry never depends on a valid resource observation. Detach the
    // snapshot first, using the same invariant as cancellation/revocation.
    fn expire_pending(&mut self) -> Result<bool> {
        let Some(pending) = self.pending.as_ref() else {
            return Ok(false);
        };
        if pending.since.elapsed() < self.limits.time {
            return Ok(false);
        }
        let id = pending.id.clone();
        self.stop_pending(&id)?;
        let job = self.jobs.get_mut(&id).context("missing queued job")?;
        job.receipt.status = Status::Failed;
        job.receipt.error = Some("host admission wait deadline exceeded".into());
        self.settle_reservation_with(&id, false)?;
        Ok(true)
    }

    // One bounded attempt per tick. No retry constructs another ticket or
    // captures changed source. A valid low-headroom observation simply waits.
    fn advance_pending(&mut self, available: &admission::Available) -> Result<()> {
        if self.expire_pending()? {
            return Ok(());
        }
        let Some(pending) = self.pending.as_ref() else {
            return Ok(());
        };
        let id = pending.id.clone();
        let waited = pending.since.elapsed();
        if let Some(durable) = &self.durable {
            let job = self.jobs.get(&id).context("missing durable queued job")?;
            let reservation = self
                .reservations
                .get(&id)
                .context("missing durable queued reservation")?;
            durable.check_queued(&job.receipt.identity, reservation)?;
            // Keep the original queued ticket without acquiring an active
            // lease. Explicit cancellation and the existing queue deadline
            // remain available while the external launcher is absent.
            return Ok(());
        }
        self.jobs
            .get_mut(&id)
            .context("missing queued job")?
            .receipt
            .queued_for = Some(waited);
        let reservation = self
            .reservations
            .get_mut(&id)
            .context("missing queued reservation")?;
        match reservation.start_now(available) {
            Ok(false) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return Ok(()),
            Err(e) if !admission::may_be_published(&e) => {
                // In particular a queued input may have changed. No start
                // was committed. Cancel this exact pending ticket, retaining
                // its guards if the durable cancellation must be retried.
                self.pending = None;
                let job = self.jobs.get_mut(&id).context("missing queued job")?;
                job.receipt.status = Status::Failed;
                job.receipt.error = Some("host admission rejected before launch".into());
                return self.settle_reservation_with(&id, false);
            }
            Err(e) => {
                // A durable commit may have taken effect before an I/O error.
                // Never retry/spawn or discard scratch on an uncertain ticket.
                reservation.before_spawn();
                self.pending = None;
                let job = self.jobs.get_mut(&id).context("missing queued job")?;
                job.receipt.status = Status::Failed;
                job.receipt.error = Some("host admission outcome uncertain".into());
                return Err(e.into());
            }
            Ok(true) => {}
        }
        let pending = self.pending.take().context("missing queued snapshot")?;
        self.launch_admitted(id, pending)
    }

    fn launch_admitted(&mut self, id: String, pending: PendingAdmission) -> Result<()> {
        let waited = pending.since.elapsed();
        if waited >= self.limits.time {
            // The durable start transaction may itself cross the wait bound.
            // Retire that active lease without launching anything.
            let job = self.jobs.get_mut(&id).context("missing queued job")?;
            job.receipt.queued_for = Some(waited);
            job.receipt.status = Status::Failed;
            job.receipt.error = Some("host admission wait deadline exceeded".into());
            return self.settle_reservation_with(&id, false);
        }
        let identity = self
            .jobs
            .get(&id)
            .context("missing queued job")?
            .receipt
            .identity
            .clone();
        match self.launch(
            &identity,
            pending.snapshot,
            None,
            Some(waited),
            pending.rust,
        ) {
            Ok(job) => {
                self.jobs.insert(id, job);
            }
            Err(error) => {
                let job = self.jobs.get_mut(&id).context("missing queued job")?;
                job.receipt.status = Status::Failed;
                job.receipt.error = Some("could not launch admitted job".into());
                return Err(error);
            }
        }
        Ok(())
    }

    fn queue_elapsed(&self, id: &str) -> Result<Option<Duration>> {
        let job = self.jobs.get(id).context("unknown build job")?;
        Ok(self
            .pending
            .as_ref()
            .filter(|pending| pending.id == id)
            .map(|pending| pending.since.elapsed())
            .or(job.receipt.queued_for))
    }

    pub fn status(&mut self, id: &str) -> Result<Status> {
        self.status_with(id, true)
    }

    // Socket status/terminal reads must not wait on another controller's gate.
    fn status_with(&mut self, id: &str, wait: bool) -> Result<Status> {
        let job = self.jobs.get_mut(id).context("unknown build job")?;
        if job.worker.as_ref().is_some_and(JoinHandle::is_finished) {
            job.finish(false);
        }
        let status = job.receipt.status;
        // A supervised launch owns the broker synchronously. A Running
        // record observable after it returns means its evidence is unsettled.
        ensure!(
            self.durable.is_none() || status != Status::Running,
            "durable generation remains unresolved"
        );
        if status == Status::Queued {
            if let Some(durable) = &self.durable {
                durable.check_queued(
                    &job.receipt.identity,
                    self.reservations
                        .get(id)
                        .context("missing durable queued reservation")?,
                )?;
            }
        }
        if job.worker.is_none() && !matches!(status, Status::Queued | Status::Running) {
            self.settle_reservation_with(id, wait)?;
        }
        Ok(status)
    }

    pub fn cancel(&mut self, id: &str) -> Result<Status> {
        self.cancel_inner(id, true)
    }

    // Consume the pending snapshot before attempting ledger I/O. If the
    // gate is busy, maintenance may only retire this ticket, never start it.
    fn stop_pending(&mut self, id: &str) -> Result<()> {
        ensure!(
            self.pending.as_ref().is_some_and(|p| p.id == id),
            "queued identity mismatch"
        );
        let job = self.jobs.get_mut(id).context("unknown build job")?;
        ensure!(
            job.receipt.status == Status::Queued && job.worker.is_none(),
            "expected queued job"
        );
        let pending = self.pending.take().context("missing queued snapshot")?;
        job.receipt.queued_for = Some(pending.since.elapsed());
        job.receipt.status = Status::Cancelled;
        Ok(())
    }

    // Never join a live reserved child on the socket event loop. An early
    // cancellation request stays unconfirmed until reap and release.
    fn cancel_inner(&mut self, id: &str, wait: bool) -> Result<Status> {
        let job = self.jobs.get_mut(id).context("unknown build job")?;
        let status = if job.receipt.status == Status::Queued {
            self.stop_pending(id)?;
            Status::Cancelled
        } else {
            if !wait
                && job
                    .worker
                    .as_ref()
                    .is_some_and(|worker| !worker.is_finished())
            {
                job.cancel.store(true, Ordering::Release);
                return Err(Unconfirmed::Cancel.into());
            }
            job.finish(wait);
            job.receipt.status
        };
        self.settle_reservation_with(id, wait)
            .context(Unconfirmed::Cancel)?;
        Ok(status)
    }

    pub fn result(&mut self, id: &str) -> Result<&Receipt> {
        let job = self.jobs.get_mut(id).context("unknown build job")?;
        ensure!(job.receipt.status != Status::Queued, "job still queued");
        job.finish(false);
        self.settle_reservation(id)?;
        Ok(&self.completed(id)?.receipt)
    }

    fn completed(&self, id: &str) -> Result<&Job> {
        let job = self.jobs.get(id).context("unknown build job")?;
        ensure!(
            job.receipt.status != Status::Queued && job.worker.is_none(),
            "read the completed job result first"
        );
        ensure!(
            job.receipt.identity.project == self.id && job.receipt.identity.job == id,
            "job identity mismatch"
        );
        ensure!(
            !self.reservations.contains_key(id),
            "host admission not confirmed released"
        );
        // Apply the same manifest contract as the worker client before a
        // local reader sees a receipt, list or product. Only copy metadata.
        let manifest: Vec<_> = job.products.iter().map(|p| p.info().clone()).collect();
        check_manifest(&job.receipt, &manifest, self.limits.output_bytes)?;
        if let Some(durable) = &self.durable {
            durable.verified_terminal(job)?;
        }
        Ok(job)
    }

    pub fn list(&self, id: &str) -> Result<Vec<&Artifact>> {
        Ok(self
            .completed(id)?
            .products
            .iter()
            .map(Product::info)
            .collect())
    }

    fn product(&self, id: &str, name: &str) -> Result<&Product> {
        self.completed(id)?
            .products
            .iter()
            .find(|p| p.info().name == name)
            .context("unknown build artifact")
    }

    pub fn get(&self, id: &str, name: &str) -> Result<&[u8]> {
        self.product(id, name)?.verified()
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        if self.durable.is_some() {
            if let Some(id) = self.pending.as_ref().map(|pending| pending.id.clone()) {
                let _ = self.stop_pending(&id);
            }
        }
        for job in self.jobs.values_mut() {
            job.finish(true);
        }
        let ids = self.reservations.keys().cloned().collect::<Vec<_>>();
        for id in ids {
            let _ = self.settle_reservation(&id);
        }
    }
}

// Keep the opened inode pinned through cleanup. Only the broker writes
// this private directory. Never unlink a replacement observed on failure.
struct Staged {
    path: PathBuf,
    file: File,
}

impl Drop for Staged {
    fn drop(&mut self) {
        if let (Ok(path), Ok(open)) = (fs::symlink_metadata(&self.path), self.file.metadata()) {
            if (path.dev(), path.ino()) == (open.dev(), open.ino()) {
                let _ = fs::remove_file(&self.path);
            }
        }
    }
}

impl Project {
    pub fn pull(&mut self, id: &str, name: &str, destination: &str) -> Result<()> {
        self.pull_info(id, name, destination).map(|_| ())
    }

    fn pull_info(&self, id: &str, name: &str, destination: &str) -> Result<Artifact> {
        let job = self.completed(id)?;
        let identity = &job.receipt.identity;
        let local = self
            .current
            .as_ref()
            .filter(|input| {
                input.number == identity.generation
                    && input.entry == identity.entry
                    && input.snapshot == identity.snapshot
            })
            .context("stale build generation")?;
        let product = job
            .products
            .iter()
            .find(|p| p.info().name == name)
            .context("unknown build artifact")?;
        self.install(id, local, product.info(), product.verified()?, destination)?;
        Ok(product.info().clone())
    }

    /// Install one explicitly requested artifact. Listing or retrieving it
    /// does not grant the worker a destination on this host.
    pub fn pull_remote(
        &mut self,
        submission: &RemoteSubmission,
        name: &str,
        returned: &client::VerifiedArtifact,
        destination: &str,
    ) -> Result<()> {
        let receipt = returned.receipt();
        submission.check_job(&receipt.identity, returned.connection())?;
        let manifest = returned.manifest();
        check_manifest(receipt, manifest, self.limits.output_bytes)?;
        let item = returned.info();
        item.check_listing(name, manifest)?;
        // Even a verified peer's job ID is never part of a local path.
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let id = format!("remote-{}-{now}", std::process::id());
        self.install(&id, &submission.local, item, returned.bytes(), destination)
    }

    // The operator owns this private output directory and serializes
    // project edits through the same host lock. Pin the directory handle
    // even during staging. Link installs a fresh, verified file atomically
    // and fails if anything, including a symlink, already occupies the name.
    fn install(
        &self,
        id: &str,
        local: &Arc<Generation>,
        info: &Artifact,
        bytes: &[u8],
        destination: &str,
    ) -> Result<()> {
        use std::os::fd::AsRawFd;
        ensure!(
            !destination.is_empty()
                && !destination.starts_with('.')
                && !destination.contains(['/', '\\', ':'])
                && !destination.contains(char::is_control),
            "expected one output file name"
        );
        ensure!(
            self.current
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, local)),
            "stale build generation"
        );
        info.verify_bytes(bytes)?;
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
        let file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&tmp)?;
        let mut staged = Staged { path: tmp, file };
        staged.file.write_all(bytes)?;
        staged.file.sync_all()?;
        ensure!(
            staged.file.metadata()?.len() == info.length && digest(&staged.path)? == info.sha256,
            "staged artifact mismatch"
        );
        // A registered editor can save while the artifact is staging.
        // Hold the final guard until no-replace publication has completed.
        let guard = self
            .editor
            .as_deref()
            .map(broker::WorkspaceState::lock)
            .transpose()?;
        ensure!(
            guard.as_deref().is_none_or(|edit| *edit == local.edit),
            "project edited since submission"
        );
        let live = self.capture(Path::new(&local.entry))?;
        ensure!(
            live.digest == local.snapshot,
            "project changed since submission"
        );
        ensure!(
            directory(&self.output)? == self.output_id,
            "project output directory changed"
        );
        let current = fs::symlink_metadata(&staged.path)?;
        let created = staged.file.metadata()?;
        ensure!(
            current.is_file()
                && current.nlink() == 1
                && current.mode() & 0o777 == 0o600
                && current.len() == info.length
                && (current.dev(), current.ino()) == (created.dev(), created.ino())
                && parent.metadata()?.mode() & 0o777 == 0o700,
            "artifact staging or output directory changed"
        );
        fs::hard_link(&staged.path, pinned.join(destination))
            .context("install new artifact without replacing an existing path")?;
        Ok(())
    }
}

// Reuse the pinned reads and second graph check for a local operator.
// No queued job, artifact, cache or worker policy is involved here.
#[cfg(any(test, feature = "native-operator-profiles"))]
pub(crate) fn operator_source_files(
    root: &Path,
    entry: &Path,
) -> Result<BTreeMap<String, Vec<u8>>> {
    Ok(snapshot::capture(root, entry, usize::MAX, isize::MAX as u64)?.files)
}

#[cfg(test)]
#[path = "../tests/unit/build_jobs.rs"]
mod tests;

#[cfg(test)]
#[path = "../tests/unit/build_pull.rs"]
mod pull_tests;
