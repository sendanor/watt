//! One operator-selected local project and session per private socket.
//! The operator controls the invocation, private configuration, fixed mounts,
//! sealed CLI and shared ledger. Neither a request nor a workspace file can
//! change the policy. Configuration changes require restarting the service.
mod activation;

use super::admission::observations::{HostView, Pressure, UnitLimits};
use super::admission::{
    checked_private_root, descriptor, fd_mount_id, pin_path, Available, Budget, Pool,
};
use super::broker::{Broker, Grants, PendingObservationFailure, Session};
use super::local::{Endpoint, Settings};
use super::reserved::{Policy, ServiceMinimum, ServiceUnit, StorageGrant};
use super::{snapshot, Limits, Project};
use anyhow::{ensure, Context, Result};
use serde::de::{value::MapAccessDeserializer, MapAccess, Visitor};
use serde::{Deserialize, Deserializer};
use std::collections::BTreeSet;
use std::fs::{self, File, Metadata};
use std::io::{self, BufReader, Read};
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

// Serde's struct visitor also accepts positional arrays. Operator policy
// requires named fields. Keep streaming map decoding so duplicate keys
// reach the existing derive checks instead of being overwritten in a map.
pub(super) fn object<'de, D, T>(input: D) -> std::result::Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct Named<T>(std::marker::PhantomData<T>);

    impl<'de, T: Deserialize<'de>> Visitor<'de> for Named<T> {
        type Value = T;

        fn expecting(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            out.write_str("a JSON object")
        }

        fn visit_map<M: MapAccess<'de>>(self, map: M) -> std::result::Result<T, M::Error> {
            T::deserialize(MapAccessDeserializer::new(map))
        }
    }

    input.deserialize_map(Named(std::marker::PhantomData))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    project: String,
    source: PathBuf,
    scratch: PathBuf,
    output: PathBuf,
    profiles: PathBuf,
    socket: PathBuf,
    compiler_sha256: String,
    immutable_source: bool,
    #[serde(default, deserialize_with = "saved_grant")]
    saved_test: Option<SavedGrant>,
    #[serde(deserialize_with = "object")]
    grants: Permissions,
    #[serde(deserialize_with = "object")]
    limits: JobLimits,
    #[serde(deserialize_with = "object")]
    transport: Transport,
    #[serde(deserialize_with = "object")]
    admission: Admission,
    #[serde(default, deserialize_with = "activation::settings")]
    durable: Option<activation::Settings>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SavedGrant {
    suite: String,
    suite_sha256: String,
    target: String,
    target_sha256: String,
}

fn saved_grant<'de, D: Deserializer<'de>>(
    input: D,
) -> std::result::Result<Option<SavedGrant>, D::Error> {
    object(input).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Permissions {
    build: bool,
    test: bool,
    read: bool,
    cancel: bool,
    pull: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct JobLimits {
    files: usize,
    input_bytes: u64,
    output_bytes: u64,
    time_ms: u64,
    jobs: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Transport {
    message_bytes: usize,
    clients: usize,
    timeout_ms: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Admission {
    ledger: PathBuf,
    epoch: String,
    #[serde(deserialize_with = "object")]
    budget: HostBudget,
    #[serde(deserialize_with = "object")]
    worker: Worker,
    #[serde(deserialize_with = "object")]
    host: Host,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HostBudget {
    tasks: u64,
    cpus: Vec<u32>,
    memory_bytes: u64,
    disk_bytes: u64,
    jobs: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Worker {
    cpus: Vec<u32>,
    memory_bytes: u64,
    disk_bytes: u64,
}

fn id(meta: &Metadata) -> (u64, u64) {
    (meta.dev(), meta.ino())
}

fn config(path: &Path) -> Result<Config> {
    with_config(path, |input| {
        let mut json = serde_json::Deserializer::from_reader(BufReader::new(input));
        let config = object(&mut json).context("invalid build service configuration")?;
        json.end().context("invalid build service configuration")?;
        Ok(config)
    })
}

/// The v1 handshake pins the exact permit bytes including whitespace.
/// Local service configuration continues to be decoded directly as a stream.
pub(super) fn private_config_bytes(path: &Path) -> Result<Vec<u8>> {
    with_config(path, |input| {
        let mut bytes = Vec::new();
        input.read_to_end(&mut bytes)?;
        Ok(bytes)
    })
}

fn with_config<T>(path: &Path, read: impl FnOnce(&mut io::Take<File>) -> Result<T>) -> Result<T> {
    let dir = path
        .parent()
        .context("missing build configuration directory")?;
    let owner = checked_private_root(dir)?;
    ensure!(
        dir.join(path.file_name().context("missing configuration filename")?)
            .as_os_str()
            == path.as_os_str(),
        "expected a configuration filename"
    );
    // Inspect an O_PATH handle before opening for data. Do not follow a
    // replacement, wait on a FIFO or open a device to discover its type.
    let pin = pin_path(path)?;
    let before = pin.metadata()?;
    ensure!(
        before.is_file()
            && before.uid() == fs::metadata("/proc/self")?.uid()
            && before.nlink() == 1
            && before.mode() & 0o7777 == 0o600,
        "expected private mode 0600 build configuration"
    );
    // Bound this read to the approved file size, even if a writer appends.
    let mut input = File::open(descriptor(&pin))?.take(before.len());
    let config = read(&mut input)?;
    let after = pin_path(path)?.metadata()?;
    ensure!(
        input.limit() == 0
            && checked_private_root(dir)? == owner
            && id(&after) == id(&before)
            && after.len() == before.len()
            && after.mode() == before.mode()
            && after.nlink() == before.nlink()
            && after.uid() == before.uid()
            && after.mtime() == before.mtime()
            && after.mtime_nsec() == before.mtime_nsec()
            && after.ctime() == before.ctime()
            && after.ctime_nsec() == before.ctime_nsec(),
        "build configuration changed during read"
    );
    Ok(config)
}

fn cpus(values: &[u32]) -> Result<BTreeSet<u32>> {
    let cpus: BTreeSet<_> = values.iter().copied().collect();
    ensure!(
        !cpus.is_empty() && values.len() == cpus.len(),
        "invalid build CPU set"
    );
    Ok(cpus)
}

impl Admission {
    fn policy(&self, profiles: &Path) -> Result<(Policy, Budget)> {
        let budget = Budget {
            tasks: self.budget.tasks,
            cpus: cpus(&self.budget.cpus)?,
            memory: self.budget.memory_bytes,
            disk: self.budget.disk_bytes,
            jobs: self.budget.jobs,
        };
        let worker = cpus(&self.worker.cpus)?;
        ensure!(
            worker.is_subset(&budget.cpus)
                && self.host.tasks >= 4
                && self.host.tasks <= budget.tasks
                && self.worker.memory_bytes <= budget.memory
                && self.worker.disk_bytes <= budget.disk,
            "worker reservation exceeds host budget"
        );
        if let Some(unit) = &self.host.service_unit {
            unit.check(&self.host, &self.worker, &budget)?;
        }
        // Never bootstrap a private replacement for a missing shared ledger.
        let pool = Pool::open(&self.ledger, budget.clone())?;
        pool.check_epoch(&self.epoch)?;
        Ok((
            Policy::new(
                pool,
                worker,
                self.worker.memory_bytes,
                self.worker.disk_bytes,
                profiles.to_owned(),
            )?
            .tasks(self.host.tasks),
            budget,
        ))
    }
}

impl Config {
    fn limits(&self) -> Result<Limits> {
        let limits = &self.limits;
        let time = Duration::from_millis(limits.time_ms);
        ensure!(
            limits.jobs > 0
                && limits.files > 0
                && limits.input_bytes > 0
                && limits.output_bytes > 0
                && !time.is_zero()
                && Instant::now().checked_add(time).is_some(),
            "invalid build service limits"
        );
        Ok(Limits {
            files: limits.files,
            input_bytes: limits.input_bytes,
            output_bytes: limits.output_bytes,
            jobs: limits.jobs,
            time,
        })
    }

    fn settings(&self) -> Settings {
        Settings {
            message_bytes: self.transport.message_bytes,
            clients: self.transport.clients,
            timeout: Duration::from_millis(self.transport.timeout_ms),
        }
    }

    fn paths(&self, config: &Path, compiler: &Path) -> Result<()> {
        let roots: [&Path; 5] = [
            &self.source,
            &self.scratch,
            &self.output,
            &self.profiles,
            &self.admission.ledger,
        ];
        let anchor = pin_path(&self.scratch)?;
        let mount = fd_mount_id(&anchor)?;
        let device = anchor.metadata()?.dev();
        // The broker and ledger already require one mount for recorded
        // resources. Apply this proof before any scratch or profile write.
        for (i, root) in roots.iter().copied().enumerate() {
            ensure!(
                fd_mount_id(&pin_path(root)?)? == mount,
                "build roots cross mounts"
            );
            for other in roots[..i]
                .iter()
                .copied()
                .chain([config, compiler, self.socket.as_path()])
            {
                ensure!(
                    !root.starts_with(other) && !other.starts_with(root),
                    "overlapping build service paths"
                );
            }
        }
        ensure!(
            fd_mount_id(&pin_path(compiler)?)? == mount,
            "compiler crosses admission mount"
        );
        let socket_dir = self
            .socket
            .parent()
            .context("missing build socket directory")?;
        for path in [config, socket_dir] {
            let pin = pin_path(path)?;
            ensure!(
                pin.metadata()?.dev() != device || fd_mount_id(&pin)? == mount,
                "unproved build control mount alias"
            );
        }
        Ok(())
    }

    fn saved_pair(&self) -> Result<Option<snapshot::SavedPair>> {
        let Some(pair) = &self.saved_test else {
            return Ok(None);
        };
        ensure!(
            self.immutable_source
                && (self.grants.test
                    || self
                        .durable
                        .as_ref()
                        .is_some_and(|settings| settings.read_only_open(&self.grants))),
            "saved tests require immutable inputs and test access"
        );
        ensure!(self.limits.files >= 2, "saved test exceeds file limit");
        ensure!(
            pair.suite == snapshot::SUITE && pair.target == snapshot::TARGET,
            "expected suite.wasm and target.wasm"
        );
        if self.durable.is_some() {
            // Both initialization and read-only reopen must be able to
            // reconstruct the exact 0400 inputs required by lease recovery.
            // Direct tests keep their existing read-only module contract.
            for (name, pin) in [
                (snapshot::SUITE, &pair.suite_sha256),
                (snapshot::TARGET, &pair.target_sha256),
            ] {
                super::admission::sealed_input(&self.source.join(name), pin, false)?;
            }
        }
        snapshot::SavedPair::open(
            &self.source,
            [pair.suite_sha256.clone(), pair.target_sha256.clone()],
            self.limits.input_bytes,
        )
        .map(Some)
    }

    fn project(&self, compiler: PathBuf) -> Result<Project> {
        ensure!(
            id(&pin_path(&compiler)?.metadata()?) == id(&fs::metadata("/proc/self/exe")?),
            "build executable changed"
        );
        let project = self.reserved_project(compiler)?;
        ensure!(
            id(&pin_path(&project.compiler)?.metadata()?) == id(&fs::metadata("/proc/self/exe")?),
            "build executable changed during startup"
        );
        Ok(project)
    }

    // Both adapters pin a reviewed artifact. Each caller also checks
    // its particular executable inode before and after this shared setup.
    fn reserved_project(&self, compiler: PathBuf) -> Result<Project> {
        let mut project = Project::open_reserved(
            self.project.clone(),
            self.source.clone(),
            self.scratch.clone(),
            self.output.clone(),
            self.limits()?,
            compiler,
            &self.compiler_sha256,
        )?;
        project.saved = self.saved_pair()?.map(std::sync::Arc::new);
        Ok(project)
    }
}

// The controller attests the complete host cgroup hierarchy, a reserved
// scratch allowance and PID headroom including competing reservations.
// HostView samples kernel limits at each submission. This cannot set an OS
// quota or prove the operator's external allowance from a local free count.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Host {
    cgroup_root: PathBuf,
    memory_floor: u64,
    pid_floor: u64,
    pid_headroom: u64,
    scratch_available_bytes: u64,
    tasks: u64,
    #[serde(deserialize_with = "object")]
    pressure: Thresholds,
    #[serde(default, deserialize_with = "service_unit_config")]
    service_unit: Option<ServiceUnitConfig>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ServiceUnitConfig {
    path: PathBuf,
    cpu_quota_us: u64,
    cpu_period_us: u64,
    memory_bytes: u64,
    swap_bytes: u64,
    tasks: u64,
    #[serde(default, deserialize_with = "storage_mode")]
    storage: StorageMode,
    #[serde(default, deserialize_with = "byte_grant")]
    volume_bytes: Option<u64>,
    #[serde(default, deserialize_with = "byte_grant")]
    free_floor_bytes: Option<u64>,
}

#[derive(Clone, Copy, Default, Eq, PartialEq)]
enum StorageMode {
    #[default]
    Quota,
    TrustedCooperative,
}

// Only a named, explicit operator selection can relax the physical cap.
// Reject null and alternate enum encodings instead of treating them as absent.
fn storage_mode<'de, D: Deserializer<'de>>(input: D) -> std::result::Result<StorageMode, D::Error> {
    match String::deserialize(input)?.as_str() {
        "quota" => Ok(StorageMode::Quota),
        "trusted-cooperative" => Ok(StorageMode::TrustedCooperative),
        _ => Err(serde::de::Error::custom("unknown worker storage policy")),
    }
}

fn byte_grant<'de, D: Deserializer<'de>>(input: D) -> std::result::Result<Option<u64>, D::Error> {
    u64::deserialize(input).map(Some)
}

fn service_unit_config<'de, D: Deserializer<'de>>(
    input: D,
) -> std::result::Result<Option<ServiceUnitConfig>, D::Error> {
    object(input).map(Some)
}

impl ServiceUnitConfig {
    fn storage_grant(&self, host: &Host, budget: &Budget) -> Result<StorageGrant> {
        match (self.storage, self.volume_bytes, self.free_floor_bytes) {
            (StorageMode::Quota, Some(cap), None) if cap > 0 && cap <= budget.disk => {
                Ok(StorageGrant::Quota(cap))
            }
            (StorageMode::TrustedCooperative, None, Some(free_floor))
                if free_floor > 0
                    && budget.disk > 0
                    && host.scratch_available_bytes >= budget.disk
                    && free_floor.checked_add(budget.disk).is_some() =>
            {
                Ok(StorageGrant::TrustedCooperative {
                    free_floor,
                    aggregate: budget.disk,
                })
            }
            _ => anyhow::bail!("missing or conflicting operator storage grant"),
        }
    }

    fn check(&self, host: &Host, worker: &Worker, budget: &Budget) -> Result<()> {
        ensure!(
            host.cgroup_root.is_absolute()
                && self.path.starts_with(&host.cgroup_root)
                && self.path != host.cgroup_root
                && self.path.components().all(|part| matches!(
                    part,
                    std::path::Component::RootDir | std::path::Component::Normal(_)
                )),
            "invalid build service unit path"
        );
        ensure!(
            self.cpu_quota_us > 0
                && self.cpu_period_us > 0
                && u128::from(self.cpu_quota_us)
                    <= budget.cpus.len() as u128 * u128::from(self.cpu_period_us)
                && self.swap_bytes == 0
                && self.memory_bytes <= budget.memory
                && self.tasks <= budget.tasks,
            "build service unit ceilings exceed host budget or cannot fit the worker"
        );
        host.service_minimum(worker)?.check(
            self.memory_bytes,
            self.tasks,
            self.storage_grant(host, budget)?.allowance(),
        )
    }

    fn capture(
        &self,
        host: &Host,
        worker: &Worker,
        scratch: &Path,
        profiles: &Path,
        budget: &Budget,
    ) -> Result<ServiceUnit> {
        let unit = self.capture_for_stop(host, worker, scratch, profiles, budget)?;
        unit.verify(&pin_path(scratch)?, &pin_path(profiles)?)?;
        Ok(unit)
    }

    // A recovery-only controller reconstructs the original grant without
    // requesting a new admission or checking dispatch headroom.
    fn capture_for_stop(
        &self,
        host: &Host,
        worker: &Worker,
        scratch: &Path,
        profiles: &Path,
        budget: &Budget,
    ) -> Result<ServiceUnit> {
        self.check(host, worker, budget)?;
        ServiceUnit::capture(
            &host.cgroup_root,
            &self.path,
            UnitLimits {
                cpu_quota_us: self.cpu_quota_us,
                cpu_period_us: self.cpu_period_us,
                memory_bytes: self.memory_bytes,
                swap_bytes: self.swap_bytes,
                tasks: self.tasks,
            },
            self.storage_grant(host, budget)?,
            scratch,
            profiles,
            &host.service_minimum(worker)?,
        )
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Thresholds {
    cpu: u16,
    memory: u16,
    io: u16,
}

impl Host {
    fn service_minimum(&self, worker: &Worker) -> Result<ServiceMinimum> {
        let memory = worker
            .memory_bytes
            .checked_add(self.memory_floor)
            .context("service memory floor overflow")?;
        let worker_tasks = self
            .tasks
            .checked_add(self.pid_floor)
            .context("service PID floor overflow")?;
        // At least the supervisor is present while a job runs. Configured
        // PID headroom already describes available slots, so do not debit it
        // twice. Live headroom below the static minimum is still queueable.
        let tasks = worker_tasks
            .checked_add(1)
            .context("service task minimum overflow")?;
        ensure!(
            self.pid_headroom >= worker_tasks,
            "host PID headroom cannot fit worker and floor"
        );
        ensure!(
            self.scratch_available_bytes >= worker.disk_bytes,
            "host scratch allowance cannot fit worker"
        );
        Ok(ServiceMinimum {
            memory,
            tasks,
            disk: worker.disk_bytes,
        })
    }

    fn available(&self, budget: &Budget, scratch: &Path) -> Result<Available> {
        let volume = rustix::fs::fstatvfs(File::open(descriptor(&pin_path(scratch)?))?)?;
        let free = volume
            .f_bavail
            .checked_mul(volume.f_frsize)
            .context("scratch free space overflow")?;
        let free = match self
            .service_unit
            .as_ref()
            .map(|u| u.storage_grant(self, budget))
            .transpose()?
        {
            Some(StorageGrant::TrustedCooperative {
                free_floor,
                aggregate,
            }) => {
                let usable = free
                    .checked_sub(free_floor)
                    .context("cooperative free floor exhausted")?;
                ensure!(
                    volume.f_bavail <= volume.f_blocks && usable >= aggregate,
                    "cooperative storage below aggregate reservation"
                );
                usable
            }
            _ => free,
        };
        let observation = HostView {
            budget,
            cgroup_root: &self.cgroup_root,
            memory_floor: self.memory_floor,
            pid_floor: self.pid_floor,
            pid_headroom: self.pid_headroom,
            scratch_available_bytes: self.scratch_available_bytes.min(free),
        }
        .observe()?;
        let pressure = Pressure {
            cpu: self.pressure.cpu,
            memory: self.pressure.memory,
            io: self.pressure.io,
        };
        Ok(observation
            .for_start(self.tasks, pressure)?
            .cloned()
            .unwrap_or(Available {
                tasks: 0,
                cpus: BTreeSet::new(),
                memory: 0,
                disk: 0,
            }))
    }
}

// Pull relies on a stronger contract than checking current bytes. In this
// mode the operator excludes *all* source writers for the service lifetime,
// including an edit followed by a byte-identical restore.
fn session(broker: &mut Broker, config: &Config, project: Project) -> Result<Session> {
    let p = &config.grants;
    let grants = Grants {
        build: p.build,
        test: p.test,
        read: p.read,
        cancel: p.cancel,
    };
    if p.pull {
        ensure!(
            config.immutable_source && p.read,
            "pull requires immutable sources and read access"
        );
        let editor = broker.register_coordinated(project)?;
        broker.authorize_pull(&editor, grants)
    } else {
        broker.register(project)?;
        broker.authorize(&config.project, grants)
    }
}

pub(super) fn claim_scratch(path: &Path) -> Result<File> {
    let expected = checked_private_root(path)?;
    let pinned = pin_path(path)?;
    ensure!(
        id(&pinned.metadata()?) == expected,
        "build scratch changed during startup"
    );
    let dir = File::open(descriptor(&pinned))?;
    dir.try_lock().context("claim private build scratch")?;
    check_empty(&dir, path)?;
    Ok(dir)
}

pub(super) fn check_empty(dir: &File, path: &Path) -> Result<()> {
    ensure!(
        checked_private_root(path)? == id(&dir.metadata()?)
            && fs::read_dir(descriptor(dir))?.next().is_none(),
        "private build scratch changed or contains unsettled work"
    );
    Ok(())
}

fn run(
    config: &Config,
    project: Project,
    policy: &Policy,
    mut observe: impl FnMut() -> Result<Available>,
    mut connected: impl FnMut() -> Result<bool>,
) -> Result<()> {
    let scratch = claim_scratch(&config.scratch)?;
    policy.check(&project)?;
    let mut broker = Broker::new(1, 1)?;
    let session = session(&mut broker, config, project)?;
    let mut endpoint = Endpoint::bind(&config.socket, config.settings())?;
    let result = (|| -> Result<()> {
        let mut last_observation_error = None;
        while connected()? {
            // One fair maintenance turn even when no client connects. A
            // contended ledger only defers maintenance, never replays an RPC.
            match endpoint.tick(&mut broker, &session, policy, &mut observe) {
                Ok(()) => last_observation_error = None,
                Err(error) if error.is::<PendingObservationFailure>() => {
                    // This is an operator diagnostic, never a client error or
                    // a reason to block polling/cancellation. Coalesce repeats.
                    let detail = format!("{error:#}");
                    if last_observation_error.as_ref() != Some(&detail) {
                        eprintln!("{detail}");
                        last_observation_error = Some(detail);
                    }
                }
                Err(error)
                    if error
                        .downcast_ref::<io::Error>()
                        .is_some_and(|e| e.kind() == io::ErrorKind::WouldBlock) => {}
                Err(error) => return Err(error),
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        Ok(())
    })();
    // Stop acceptance before revoking grants. Project::drop cancels and
    // joins workers before final ledger settlement. On uncertainty the
    // reservation keeps its scratch for recovery. Never sweep that state.
    drop(endpoint);
    let revoked = broker.revoke(&session);
    drop(broker);
    check_empty(&scratch, &config.scratch).context("cannot confirm build worker cleanup")?;
    ensure!(
        matches!(fs::symlink_metadata(&config.socket), Err(e) if e.kind() == io::ErrorKind::NotFound),
        "cannot confirm build socket removal"
    );
    revoked?;
    result
}

// The supervisor keeps the write end of a dedicated pipe open. Do not
// change any inherited file status flags or leave a blocking reader thread
// behind on failure. Client sockets instead carry one RPC per connection.
fn supervisor(input: impl std::os::fd::AsFd) -> Result<File> {
    use std::os::fd::AsRawFd;
    let pin = File::from(input.as_fd().try_clone_to_owned()?);
    let meta = pin.metadata()?;
    let info = fs::read_to_string(format!("/proc/self/fdinfo/{}", pin.as_raw_fd()))?;
    let flags = info
        .lines()
        .find_map(|line| line.strip_prefix("flags:"))
        .context("missing build supervisor flags")?;
    let flags = u32::from_str_radix(flags.trim(), 8)?;
    const O_PATH: u32 = 0x20_0000;
    const O_NONBLOCK: i32 = 0x800;
    ensure!(
        meta.file_type().is_fifo() && flags & (O_PATH | 3) == 0,
        "expected the read end of a supervisor pipe on stdin"
    );
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(O_NONBLOCK)
        .open(descriptor(&pin))?;
    ensure!(
        id(&file.metadata()?) == id(&meta),
        "build supervisor changed"
    );
    Ok(file)
}

fn connected(file: &mut File) -> Result<bool> {
    match file.read(&mut [0]) {
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(true),
        Ok(0) => Ok(false),
        Ok(_) => anyhow::bail!("unexpected input on build supervisor pipe"),
        Err(e) => Err(e.into()),
    }
}

/// Serve one explicitly configured local project until supervisor EOF.
/// RPC peers inherit only the grant set on this private Unix socket.
pub fn serve(path: &Path) -> Result<()> {
    let config = config(path)?;
    if config.durable.is_some() {
        return activation::serve(path);
    }
    let compiler = std::env::current_exe()?;
    config.paths(path, &compiler)?;
    let project = config.project(compiler)?;
    direct_startup(&config, project, io::stdin())
}

fn direct_startup(config: &Config, project: Project, input: impl std::os::fd::AsFd) -> Result<()> {
    let (mut policy, budget) = config.admission.policy(&config.profiles)?;
    let host = &config.admission.host;
    if let Some(unit) = &host.service_unit {
        // The socket adapter runs direct jobs without the authenticated
        // per-generation monitor. Only the gated adapter may opt in.
        ensure!(
            unit.storage == StorageMode::Quota,
            "cooperative storage requires the supervised build adapter"
        );
        policy = policy.service_unit(unit.capture(
            host,
            &config.admission.worker,
            &config.scratch,
            &config.profiles,
            &budget,
        )?)?;
    }
    let policy = policy.enforce()?;
    let mut pipe = supervisor(input)?;
    ensure!(
        connected(&mut pipe)?,
        "build supervisor disconnected at startup"
    );
    host.available(&budget, &config.scratch)
        .context("check build host admission")?;
    listen_direct(config, project, &policy, &budget, pipe)
}

// A startup observation cannot admit a later job. Sample the live
// host again on every pending turn, including after a failed sample.
fn listen_direct(
    config: &Config,
    project: Project,
    policy: &Policy,
    budget: &Budget,
    mut pipe: File,
) -> Result<()> {
    run(
        config,
        project,
        policy,
        || config.admission.host.available(budget, &config.scratch),
        || connected(&mut pipe),
    )
}

#[cfg(test)]
#[path = "../../tests/unit/build_server.rs"]
mod tests;

// Shared test helper. The only entry point lives in a separate, explicitly
// selected operator test. No production binary includes this module.
#[cfg(test)]
#[path = "../../tests/build-service/containment/broker_fixture.rs"]
pub mod broker_fixture;
