//! Operator-selected durable local source builds. No client can create or
//! reopen a journal, choose a tool or authorize a different generation.
use super::*;
use crate::build_jobs::{
    broker::Flight, generation_supervisor as manager, journal, local::Connection, Identity,
    SupervisedBuild,
};
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct Tool {
    path: PathBuf,
    sha256: String,
}

fn hash(text: &str) -> Result<[u8; 32]> {
    ensure!(
        text.len() == 64
            && text
                .bytes()
                .all(|v| v.is_ascii_digit() || matches!(v, b'a'..=b'f')),
        "expected lowercase SHA-256"
    );
    let mut out = [0; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[i * 2..i * 2 + 2], 16)?;
    }
    Ok(out)
}

impl Tool {
    fn open(&self) -> Result<manager::Tool> {
        Ok(manager::Tool::open(&self.path, hash(&self.sha256)?)?)
    }
}

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Settings {
    // Changing initialize to open does not change the authorized worker.
    #[serde(skip_serializing)]
    action: String,
    journal: PathBuf,
    journal_bytes: u64,
    products: PathBuf,
    #[serde(deserialize_with = "object")]
    systemctl: Tool,
    #[serde(deserialize_with = "object")]
    systemd_run: Tool,
    cpu_percent: u32,
    control_ms: u64,
    stop_ms: u64,
    trust: String,
}

pub(super) fn settings<'de, D: Deserializer<'de>>(
    input: D,
) -> std::result::Result<Option<Settings>, D::Error> {
    object(input).map(Some)
}

impl Settings {
    fn limits(&self, config: &Config) -> Result<manager::Limits> {
        let grants = &config.grants;
        ensure!(
            self.trust == "cooperative-user-manager"
                && matches!(self.action.as_str(), "initialize" | "open")
                && config.immutable_source
                && config.saved_test.is_none()
                && !grants.test
                && !grants.pull
                && grants.read
                && grants.build == grants.cancel
                && (grants.build || self.action == "open"),
            "expected explicit supervised source-build or read-only restart authority"
        );
        let time = config.limits.time_ms;
        // The single GO frame carries the remaining runtime in nanoseconds.
        let runtime = Duration::from_millis(time);
        ensure!(
            u64::try_from(runtime.as_nanos()).is_ok(),
            "supervised runtime exceeds the dispatch clock"
        );
        let worker = &config.admission.worker;
        let cpus = cpus(&worker.cpus)?;
        ensure!(
            self.stop_ms > 0
                && self.stop_ms <= time
                && self.control_ms > 0
                && self.control_ms <= time
                && self.cpu_percent > 0
                && u64::from(self.cpu_percent) <= u64::try_from(cpus.len())? * 100
                && self.journal_bytes > 0,
            "invalid supervised worker or journal budget"
        );
        Ok(manager::Limits {
            cpu_percent: self.cpu_percent,
            memory_bytes: worker.memory_bytes,
            tasks: config.admission.host.tasks,
            runtime,
            stop: Duration::from_millis(self.stop_ms),
        })
    }

    fn binding(&self) -> Result<journal::Binding> {
        Ok(Sha256::new_with_prefix(b"watt-local-generation-gate-v1\0")
            .chain_update(serde_json::to_vec(self)?)
            .finalize()
            .into())
    }

    fn separate(&self, config: &Config, path: &Path, compiler: &Path) -> Result<()> {
        let mount = fd_mount_id(&pin_path(&config.scratch)?)?;
        let roots = [&self.journal, &self.products];
        let tools = [&self.systemctl.path, &self.systemd_run.path];
        for (i, root) in roots.iter().enumerate() {
            checked_private_root(root)?;
            ensure!(
                fd_mount_id(&pin_path(root)?)? == mount,
                "durable storage crosses the admission mount"
            );
            for other in roots[..i].iter().copied().chain([
                &config.scratch,
                &config.output,
                &config.profiles,
                &config.source,
                &config.admission.ledger,
                &config.socket,
                &self.systemctl.path,
                &self.systemd_run.path,
            ]) {
                disjoint(root, other)?;
            }
            disjoint(root, path)?;
            disjoint(root, compiler)?;
        }
        for tool in tools {
            for root in [
                &config.scratch,
                &config.output,
                &config.profiles,
                &config.source,
                &config.admission.ledger,
            ] {
                disjoint(root, tool)?;
            }
        }
        Ok(())
    }

    fn products_policy(&self, policy: Policy) -> Result<Policy> {
        let policy = match self.action.as_str() {
            "initialize" => policy.retained_products(self.products.clone())?,
            "open" => policy.open_retained_products(self.products.clone())?,
            _ => anyhow::bail!("unknown durable action"),
        };
        policy.bind_activation(self.binding()?)
    }

    fn attach(&self, project: &mut Project, policy: &Policy) -> Result<()> {
        let binding = policy.journal_binding(project)?;
        let budget = journal::Budget {
            bytes: self.journal_bytes,
            jobs: project.limits.jobs,
        };
        let products = policy.retained_root()?;
        let store = match self.action.as_str() {
            "initialize" => {
                ensure!(
                    fs::read_dir(products)?.next().is_none(),
                    "retained store must be empty"
                );
                journal::Journal::initialize(&self.journal, binding, budget)?
            }
            "open" => journal::Journal::open(&self.journal, binding, budget)?,
            _ => anyhow::bail!("unknown durable action"),
        };
        let expected = store
            .records()?
            .iter()
            .filter(|record| matches!(record.state, journal::State::WorkerTerminal { .. }))
            .map(|record| std::ffi::OsString::from(format!("receipt-{}", record.job)))
            .collect::<BTreeSet<_>>();
        let actual = fs::read_dir(products)?
            .map(|item| item.map(|entry| entry.file_name()))
            .collect::<io::Result<BTreeSet<_>>>()?;
        ensure!(actual == expected, "retained store differs from journal");
        // Attach verifies retirement against the original ledger. Never
        // replay, release or synthesize a receipt on unresolved history.
        project.attach_durable_queue(policy, store)?;
        project.restore_durable_history(policy)
    }
}

fn disjoint(left: &Path, right: &Path) -> Result<()> {
    ensure!(
        !left.starts_with(right) && !right.starts_with(left),
        "overlapping durable service paths"
    );
    Ok(())
}

// The file must keep both its contents and inode throughout this service
// lifetime. A restart gets an independently authorized session.
struct Authority<'a> {
    path: &'a Path,
    pin: File,
    original: Vec<u8>,
    changed: (i64, i64),
}

impl<'a> Authority<'a> {
    fn open(path: &'a Path) -> Result<(Self, Config)> {
        let pin = pin_path(path)?;
        let meta = pin.metadata()?;
        let original = private_config_bytes(path)?;
        let mut json = serde_json::Deserializer::from_slice(&original);
        let config = object(&mut json)?;
        json.end()?;
        let this = Self {
            path,
            pin,
            original,
            changed: (meta.ctime(), meta.ctime_nsec()),
        };
        this.check()?;
        Ok((this, config))
    }
    fn connect_manager(
        &self,
        settings: &Settings,
        ctl: manager::Tool,
        launcher: manager::Tool,
    ) -> Result<manager::Supervisor> {
        self.check()?;
        Ok(manager::Supervisor::connect(
            manager::Trust::CooperativeUserManager,
            ctl,
            launcher,
            Duration::from_millis(settings.control_ms),
        )?)
    }
    fn check(&self) -> Result<()> {
        let metadata = pin_path(self.path)?.metadata()?;
        ensure!(
            id(&metadata) == id(&self.pin.metadata()?)
                && (metadata.ctime(), metadata.ctime_nsec()) == self.changed
                && private_config_bytes(self.path)? == self.original,
            "durable build authority changed"
        );
        Ok(())
    }
}

struct Controller<'a> {
    config: &'a Config,
    authority: Authority<'a>,
    policy: Policy,
    budget: Budget,
    worker: manager::Tool,
    manager: Option<manager::Supervisor>,
    limits: manager::Limits,
    socket: Connection,
}

// A read-only restart has no job to dispatch. It may inspect retained
// evidence even when a fresh execution would consume protected headroom.
fn dispatch_capacity(config: &Config, budget: &Budget) -> Result<Option<Available>> {
    config
        .grants
        .build
        .then(|| config.admission.host.available(budget, &config.scratch))
        .transpose()
}

impl Controller<'_> {
    fn observe(&self) -> Result<Available> {
        dispatch_capacity(self.config, &self.budget)?.context("read-only service cannot admit work")
    }

    fn authorize(&self, flight: &Flight, identity: &Identity, pipe: &mut File) -> Result<()> {
        self.authority.check()?;
        self.socket.check()?;
        ensure!(
            self.config.grants.build
                && serde_json::to_vec(identity)? == serde_json::to_vec(&flight.identity)?,
            "supervised build identity changed"
        );
        let input = snapshot::capture(
            &self.config.source,
            Path::new(&identity.entry),
            identity.limits.files,
            identity.limits.input_bytes,
        )?;
        ensure!(
            input.entry == identity.entry && input.digest == identity.snapshot,
            "supervised source changed"
        );
        // Policy checks the service limits and quota. Recheck free space
        // for cooperative storage without touching the locked journal.
        self.observe()?;
        self.confirm_supervisor(flight, pipe)
    }

    fn confirm_supervisor(&self, flight: &Flight, pipe: &mut File) -> Result<()> {
        self.authority.check()?;
        self.socket.check()?;
        // This thread may see EOF before the endpoint loop does. Signal
        // withdrawal before declining the grant, never authorize a new GO.
        if !connected(pipe)? {
            flight.interrupt();
            anyhow::bail!("service supervisor disconnected");
        }
        Ok(())
    }

    fn attempt(&self, worker: &mut Project, flight: &Flight, mut pipe: File) -> Result<bool> {
        let available = self.observe()?;
        let mut grant = |identity: &Identity| self.authorize(flight, identity, &mut pipe);
        let mut run = SupervisedBuild {
            policy: &self.policy,
            supervisor: self
                .manager
                .as_ref()
                .context("missing supervised launch grant")?,
            worker: &self.worker,
            gate: &self.worker,
            limits: self.limits,
            cancelled: &flight.cancelled,
            check_grant_and_quota: &mut grant,
        };
        flight.attempt(worker, &available, &mut run)
    }

    fn tick(
        &self,
        endpoint: &mut Endpoint,
        broker: &mut Broker,
        session: &Session,
        flight: Option<&Flight>,
    ) -> Result<()> {
        endpoint.tick_with(broker, session, &self.policy, || self.observe(), flight)
    }

    // Interrupt before joining, even when the endpoint failed. Keep the
    // service decision separate from the worker retirement result.
    fn supervise(
        &self,
        pipe: &mut File,
        endpoint: &mut Endpoint,
        broker: &mut Broker,
        session: &Session,
        flight: &Flight,
        task: thread::ScopedJoinHandle<'_, Result<bool>>,
    ) -> Result<(bool, Result<bool>)> {
        let serving = (|| -> Result<bool> {
            while !task.is_finished() {
                if !connected(pipe)? {
                    return Ok(false);
                }
                self.authority.check()?;
                self.tick(endpoint, broker, session, Some(flight))?;
                pause();
            }
            Ok(true)
        })();
        if !matches!(serving, Ok(true)) {
            flight.interrupt();
        }
        let outcome = task
            .join()
            .map_err(|_| anyhow::anyhow!("supervised build thread failed"))?;
        Ok((serving?, outcome))
    }

    fn poll(
        &self,
        pipe: &mut File,
        endpoint: &mut Endpoint,
        broker: &mut Broker,
        session: &Session,
    ) -> Result<()> {
        let mut ready = connected(pipe)?;
        while ready {
            self.authority.check()?;
            match self.tick(endpoint, broker, session, None) {
                Ok(()) => {}
                Err(error) if busy(&error) => {
                    ready = finish_turn(pipe, true)?;
                    continue;
                }
                Err(error) => return Err(error),
            }
            let serving =
                if let Some((flight, mut worker)) = broker.begin_flight(session, &self.policy)? {
                    let pending = thread::scope(|scope| -> Result<_> {
                        let control = pipe.try_clone()?;
                        let task = thread::Builder::new()
                            .spawn_scoped(scope, || self.attempt(&mut worker, &flight, control))?;
                        self.supervise(pipe, endpoint, broker, session, &flight, task)
                    });
                    let queued = worker.pending.is_some();
                    broker.finish_flight(&flight, worker)?;
                    let (serving, outcome) = pending?;
                    continue_serving(serving, queued, &flight.cancelled, outcome)?
                } else {
                    true
                };
            ready = finish_turn(pipe, serving)?;
        }
        Ok(())
    }
}

// A supervisor disconnect observed during a flight ends polling immediately.
// Only a continuing service waits for the next turn and checks the pipe again.
fn finish_turn(pipe: &mut File, serving: bool) -> Result<bool> {
    if !serving {
        return Ok(false);
    }
    pause();
    connected(pipe)
}

// EOF is a request to stop, never evidence of a retired worker. Only
// a still-queued attempt can defer to the broker's ticket settlement.
fn continue_serving(
    serving: bool,
    queued: bool,
    cancelled: &AtomicBool,
    outcome: Result<bool>,
) -> Result<bool> {
    match outcome {
        Ok(_) => Ok(serving),
        Err(error) if queued && (busy(&error) || cancelled.load(Ordering::Acquire)) => Ok(serving),
        Err(error) => Err(error),
    }
}

fn busy(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<io::Error>()
        .is_some_and(|e| e.kind() == io::ErrorKind::WouldBlock)
}
fn pause() {
    thread::sleep(Duration::from_millis(2));
}

pub(super) fn serve(path: &Path) -> Result<()> {
    let (authority, config) = Authority::open(path)?;
    let (settings, limits, pipe) = startup(&config, io::stdin())?;
    let compiler = std::env::current_exe()?;
    let worker = open_worker(path, &config, settings, &compiler)?;
    let project = config.project(compiler)?;
    run_controller(authority, &config, settings, limits, pipe, worker, project)
}

// Only the operator test runs an instrumented controller with a separate
// sealed compiler. Production must keep both executable checks in Config::project.
#[cfg(test)]
pub(super) fn serve_dispatch(path: &Path, reviewed: &manager::Tool) -> Result<()> {
    dispatch_with_input(path, reviewed, io::stdin())
}

#[cfg(test)]
fn dispatch_with_input(
    path: &Path,
    reviewed: &manager::Tool,
    input: impl std::os::fd::AsFd,
) -> Result<()> {
    let (authority, config) = Authority::open(path)?;
    let (settings, limits, pipe) = startup(&config, input)?;
    ensure!(
        hash(&config.compiler_sha256)? == reviewed.digest(),
        "dispatch compiler differs from reviewed CLI"
    );
    let compiler = reviewed.path();
    let pinned =
        crate::build_jobs::admission::sealed_input(compiler, &config.compiler_sha256, true)?;
    ensure!(
        id(&pinned.metadata()?) != id(&fs::metadata("/proc/self/exe")?),
        "dispatch requires a separate compiler"
    );
    let worker = open_worker(path, &config, settings, compiler)?;
    let project = config.reserved_project(compiler.to_owned())?;
    ensure!(
        id(&pin_path(&project.compiler)?.metadata()?) == id(&pinned.metadata()?),
        "dispatch compiler changed during startup"
    );
    run_controller(authority, &config, settings, limits, pipe, worker, project)
}

fn startup(
    config: &Config,
    input: impl std::os::fd::AsFd,
) -> Result<(&Settings, manager::Limits, File)> {
    let settings = config.durable.as_ref().context("missing durable grant")?;
    let limits = settings.limits(config)?;
    config.settings().check()?;
    let mut pipe = supervisor(input)?;
    ensure!(
        connected(&mut pipe)?,
        "build supervisor disconnected at startup"
    );
    Ok((settings, limits, pipe))
}

fn open_worker(
    path: &Path,
    config: &Config,
    settings: &Settings,
    compiler: &Path,
) -> Result<manager::Tool> {
    config.paths(path, compiler)?;
    settings.separate(config, path, compiler)?;
    // A generation inherits this exact affinity. Decline an impossible
    // service before a client can leave a ticket in its journal.
    let affinity = rustix::thread::sched_getaffinity(None)?;
    let actual = (0..rustix::thread::CpuSet::MAX_CPU)
        .filter(|&cpu| affinity.is_set(cpu))
        .map(u32::try_from)
        .collect::<std::result::Result<BTreeSet<_>, _>>()?;
    ensure!(
        actual == cpus(&config.admission.worker.cpus)?,
        "service affinity differs from the supervised reservation"
    );
    if config.grants.build {
        crate::build_jobs::admission::sealed_input(compiler, &config.compiler_sha256, true)?;
    }
    Ok(manager::Tool::open(
        compiler,
        hash(&config.compiler_sha256)?,
    )?)
}

fn run_controller(
    authority: Authority<'_>,
    config: &Config,
    settings: &Settings,
    limits: manager::Limits,
    mut pipe: File,
    worker: manager::Tool,
    mut project: Project,
) -> Result<()> {
    let (policy, budget) = config.admission.policy(&config.profiles)?;
    let host = &config.admission.host;
    let unit = host
        .service_unit
        .as_ref()
        .context("durable service requires a capped controller")?;
    // Reading retired products still requires the exact original cgroup,
    // grant and mount. Only a dispatcher needs headroom for another build.
    let unit = unit.capture_for_stop(
        host,
        &config.admission.worker,
        &config.scratch,
        &config.profiles,
        &budget,
    )?;
    if dispatch_capacity(config, &budget)?.is_some() {
        unit.verify(&pin_path(&config.scratch)?, &pin_path(&config.profiles)?)?;
    }
    let policy = policy.service_unit(unit)?.enforce()?;
    let scratch = claim_scratch(&config.scratch)?;
    let profiles = claim_scratch(&config.profiles)?;
    let ctl = settings.systemctl.open()?;
    let launcher = settings.systemd_run.open()?;
    let manager = if config.grants.build {
        Some(authority.connect_manager(settings, ctl, launcher)?)
    } else {
        None
    };
    authority.check()?;
    ensure!(
        connected(&mut pipe)?,
        "build supervisor disconnected before activation"
    );
    let policy = settings.products_policy(policy)?;
    settings.attach(&mut project, &policy)?;
    let mut broker = Broker::new(1, 1)?;
    let session = session(&mut broker, config, project)?;
    let mut endpoint = Endpoint::bind(&config.socket, config.settings())?;
    let controller = Controller {
        config,
        authority,
        policy,
        budget,
        worker,
        manager,
        limits,
        socket: endpoint.witness()?,
    };
    let result = controller.poll(&mut pipe, &mut endpoint, &mut broker, &session);
    drop(endpoint);
    let revoked = broker.revoke(&session);
    // This adapter owns one project and at most one reservation. Surface
    // any pending release failure before the best-effort Drop fallback.
    let settled = broker.reap_finished();
    drop(broker);
    result?;
    revoked?;
    settled?;
    check_empty(&scratch, &config.scratch)?;
    check_empty(&profiles, &config.profiles)?;
    ensure!(
        matches!(fs::symlink_metadata(&config.socket), Err(e) if e.kind() == io::ErrorKind::NotFound),
        "cannot confirm build socket removal"
    );
    Ok(())
}

#[cfg(test)]
#[path = "../../../tests/unit/build_activation.rs"]
mod tests;
