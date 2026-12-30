//! Transport-independent local job routing for one owner-operated service.
//! The operator, not a wire request, registers native projects and authorizes
//! authenticated sessions. CLI and MCP adapters must retain the same Broker
//! instead of recreating a Project for each request.
use super::compiler_features as feature;
use super::{directory, Artifact, Identity, Project, Receipt, Recipe, Status};
mod mounts;
use anyhow::{ensure, Context, Result};
use mounts::Mounts;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, Weak};

/// Only for a host that owns all writers of this project. A transport
/// cannot construct this capability or pass a lock name in a request.
#[derive(Clone)]
pub struct Workspace(Weak<WorkspaceState>);

pub(super) struct WorkspaceState {
    project: String,
    root: std::path::PathBuf,
    identity: (u64, u64),
    revision: Mutex<u64>,
}

impl WorkspaceState {
    pub(super) fn lock(&self) -> Result<MutexGuard<'_, u64>> {
        let guard = self.revision.try_lock().map_err(|error| match error {
            std::sync::TryLockError::WouldBlock => anyhow::anyhow!("workspace busy"),
            std::sync::TryLockError::Poisoned(_) => anyhow::anyhow!("workspace edit interrupted"),
        })?;
        ensure!(
            directory(&self.root)? == self.identity,
            "workspace directory changed"
        );
        Ok(guard)
    }
}

impl Workspace {
    /// The host supplies its already authorized save operation. Invalidate
    /// prior generations before writing: an error can follow a partial save.
    pub fn edit<T>(&self, save: impl FnOnce(&Path) -> Result<T>) -> Result<T> {
        let state = self.0.upgrade().context("workspace closed")?;
        let mut guard = state.lock()?;
        *guard = guard
            .checked_add(1)
            .context("workspace revision exhausted")?;
        save(&state.root)
    }
}

/// Independent grants, deliberately unrelated to the virtual disk MCP
/// execute permission. An adapter may only issue these after owner approval.
#[derive(Clone, Copy)]
pub struct Grants {
    pub build: bool,
    pub test: bool,
    pub read: bool,
    pub cancel: bool,
}

struct Authorization {
    project: String,
    grants: Grants,
    install: bool,
}

/// An in-process capability, never deserialized or sent as a client token.
/// The transport owns its authenticated connection's capability and revokes
/// it when the session closes. Two authorized transports can share a project.
pub struct Session {
    broker: Arc<()>,
    id: u64,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Submit {
        recipe: Recipe,
        entry: String,
    },
    Status {
        job: String,
    },
    Cancel {
        job: String,
    },
    Result {
        job: String,
    },
    List {
        job: String,
    },
    Get {
        job: String,
        artifact: String,
        offset: u64,
        length: u32,
    },
    Pull {
        job: String,
        artifact: String,
        destination: String,
    },
}

#[derive(Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Response {
    Submit {
        identity: Identity,
    },
    Status {
        job: String,
        status: Status,
        project: String,
        worker: &'static str,
        #[serde(skip_serializing_if = "Option::is_none")]
        queued_for: Option<std::time::Duration>,
    },
    Cancel {
        job: String,
        status: Status,
    },
    Result {
        receipt: Receipt,
    },
    List {
        job: String,
        artifacts: Vec<Artifact>,
    },
    Get {
        job: String,
        artifact: Artifact,
        offset: u64,
        bytes: Vec<u8>,
    },
    Pull {
        job: String,
        artifact: Artifact,
        destination: String,
    },
}

pub(super) const CHUNK_BYTES: u32 = 64 * 1024;

// Only the host may learn about another project's cleanup failure. Keep
// the first cause and coalesce later failures until the next host tick.
#[derive(Debug)]
pub(super) struct PendingObservationFailure;

impl std::fmt::Display for PendingObservationFailure {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str("queued build host observation failed")
    }
}

struct MaintenanceFault {
    first: anyhow::Error,
    count: usize,
}

/// Lives for the service lifetime, not a request lifetime. Dropping it
/// reaps the owned jobs. Disconnect/revoke alone does not cancel jobs.
/// TODO WATT-076 Persist terminal receipts and generations across restart.
/// Connect the independently authorized SSH worker to the same job service.
/// Enforce host resource claims and the workspace mutation guard across workers.
pub struct Broker {
    identity: Arc<()>,
    projects: BTreeMap<String, Project>,
    compiler_features: BTreeMap<String, Arc<feature::Registry>>,
    rust_targets: BTreeMap<String, Arc<feature::RustTarget>>,
    sessions: BTreeMap<u64, Authorization>,
    next: u64,
    max_projects: usize,
    max_sessions: usize,
    mounts: Mounts,
    mount: Option<u64>,
    reservation_pool: Option<super::admission::Pool>,
    reap_cursor: Option<String>,
    pending_cursor: Option<String>,
    maintenance_fault: Option<MaintenanceFault>,
}

impl Broker {
    pub fn new(max_projects: usize, max_sessions: usize) -> Result<Self> {
        ensure!(
            max_projects > 0 && max_sessions > 0,
            "missing broker capacity"
        );
        Ok(Self {
            identity: Arc::new(()),
            projects: BTreeMap::new(),
            compiler_features: BTreeMap::new(),
            rust_targets: BTreeMap::new(),
            sessions: BTreeMap::new(),
            next: 1,
            max_projects,
            max_sessions,
            mounts: Mounts::read()?,
            mount: None,
            reservation_pool: None,
            reap_cursor: None,
            pending_cursor: None,
            maintenance_fault: None,
        })
    }

    /// Register a fresh local project only when every editor uses the
    /// returned guard. Drain active edits before moving the workspace to
    /// another owner. Ordinary registration keeps pull disabled.
    pub fn register_coordinated(&mut self, mut project: Project) -> Result<Workspace> {
        ensure!(
            project.current.is_none() && project.jobs.is_empty() && project.editor.is_none(),
            "workspace needs a fresh project"
        );
        let state = Arc::new(WorkspaceState {
            project: project.id.clone(),
            root: project.root.clone(),
            identity: project.root_id,
            revision: Mutex::new(0),
        });
        let editor = Workspace(Arc::downgrade(&state));
        project.editor = Some(state);
        self.register(project)?;
        Ok(editor)
    }

    /// Owner-only registration. Project::open checks canonical root,
    /// owner-private storage and output, compiler identity and host limits.
    /// No client request can register a path or supply host grants.
    pub fn register(&mut self, project: Project) -> Result<()> {
        ensure!(
            self.projects.len() < self.max_projects,
            "project capacity exhausted"
        );
        ensure!(
            !self.projects.contains_key(&project.id),
            "project already registered"
        );
        // An imported Project must not already own an unsettled worker.
        // Otherwise registration could bypass the broker admission check.
        ensure!(
            project.jobs.values().all(|job| job.worker.is_none())
                && project.reservations.is_empty(),
            "project owns an unsettled worker"
        );
        let paths = project_directories(&project);
        self.check_mounts(paths.iter().map(|directory| directory.0))?;
        for (index, a) in paths.iter().enumerate() {
            ensure!(directory(a.0)? == a.1, "project directory identity changed");
            for b in &paths[..index] {
                disjoint(*a, *b)?;
            }
        }
        // An inode check alone misses a distinct directory nested below a
        // bind alias. Until a reviewed multi-mount adapter can prove that
        // mapping, this private broker admits only one covering mount and
        // rejects nested mount points under any registered directory.
        let mut mount = self.mount;
        for (path, _) in paths {
            let covering = self.mounts.covering(path)?;
            ensure!(
                mount.is_none_or(|id| id == covering),
                "unproved cross-mount project isolation"
            );
            mount = Some(covering);
        }
        for other in self.projects.values() {
            let registered = project_directories(other);
            for b in registered {
                ensure!(
                    directory(b.0)? == b.1,
                    "registered directory identity changed"
                );
                for a in paths {
                    disjoint(a, b)?;
                }
            }
        }
        self.check_mounts(paths.iter().map(|directory| directory.0))?;
        self.projects.insert(project.id.clone(), project);
        self.mount = mount;
        Ok(())
    }

    fn check_mounts<'a>(&'a self, extra: impl Iterator<Item = &'a Path>) -> Result<()> {
        self.mounts.check_current(
            self.projects
                .values()
                .flat_map(project_directories)
                .map(|directory| directory.0)
                .chain(extra),
        )
    }

    /// Only the trusted transport calls this after authenticating the
    /// principal and checking the configured local project authorization.
    pub fn authorize(&mut self, project: &str, grants: Grants) -> Result<Session> {
        self.issue(project, grants, false)
    }

    /// The host separately authorizes file installation for this session.
    /// Read, submit and cancel grants alone never allow a workspace write.
    pub fn authorize_pull(&mut self, editor: &Workspace, grants: Grants) -> Result<Session> {
        ensure!(grants.read, "pull requires artifact read access");
        let state = editor.0.upgrade().context("workspace closed")?;
        let current = self
            .projects
            .get(&state.project)
            .and_then(|p| p.editor.as_ref())
            .context("unregistered workspace")?;
        ensure!(Arc::ptr_eq(&state, current), "foreign workspace");
        self.issue(&state.project, grants, true)
    }

    fn issue(&mut self, project: &str, grants: Grants, install: bool) -> Result<Session> {
        ensure!(self.projects.contains_key(project), "unknown project");
        ensure!(
            self.sessions.len() < self.max_sessions,
            "session capacity exhausted"
        );
        let id = self.next;
        self.next = id.checked_add(1).context("session sequence exhausted")?;
        self.sessions.insert(
            id,
            Authorization {
                project: project.into(),
                grants,
                install,
            },
        );
        Ok(Session {
            broker: self.identity.clone(),
            id,
        })
    }

    // Bind this transport to the same live authorization across ticks.
    // The marker is host-only and cannot be serialized or used to dispatch.
    pub(super) fn binding(&self, session: &Session) -> Result<(Arc<()>, u64)> {
        self.authorization(session)?;
        Ok((self.identity.clone(), session.id))
    }

    // A revoked session can no longer serve requests, but its original
    // broker must still be able to advance independent host maintenance.
    pub(super) fn live_binding(&self, session: &Session, bound: &(Arc<()>, u64)) -> Result<bool> {
        ensure!(
            Arc::ptr_eq(&self.identity, &bound.0)
                && Arc::ptr_eq(&session.broker, &bound.0)
                && session.id == bound.1,
            "build listener session changed"
        );
        Ok(self.sessions.contains_key(&session.id))
    }

    pub fn revoke(&mut self, session: &Session) -> Result<()> {
        let project = self.authorization(session)?.project.clone();
        self.sessions.remove(&session.id);
        // Detach only the submitting session's queued snapshot. The host
        // maintenance cursor can release its ticket even with no clients.
        if let Some(p) = self.projects.get_mut(&project) {
            if let Some(pending) = p.pending.as_ref().filter(|q| q.session == session.id) {
                let job = pending.id.clone();
                p.stop_pending(&job)?;
            }
        }
        Ok(())
    }

    /// Host-only registration of a compiler adapter profile registry bound to
    /// one exact sealed candidate. No wire request can register or replace it.
    pub fn register_compiler_features(
        &mut self,
        registry: super::compiler_features::Registry,
    ) -> Result<()> {
        let project = registry.project().to_owned();
        ensure!(
            self.projects.contains_key(&project),
            "compiler project not registered"
        );
        ensure!(
            !self.compiler_features.contains_key(&project),
            "compiler profiles already registered"
        );
        self.compiler_features.insert(project, Arc::new(registry));
        Ok(())
    }

    /// Register a single operator-verified libtest executable. The operator
    /// vouches for a trusted, immutable build and self-contained leaf tests.
    /// No client may register binaries, choose a path or supply arguments.
    pub fn register_rust_target(
        &mut self,
        project: &str,
        artifact: feature::RustArtifact,
        path: std::path::PathBuf,
    ) -> Result<()> {
        self.check_mounts(std::iter::empty())?;
        let owner = self
            .projects
            .get(project)
            .context("compiler project not registered")?;
        ensure!(
            !self.rust_targets.contains_key(project),
            "compiler target already registered"
        );
        let registry = self
            .compiler_features
            .get(project)
            .context("missing operator registry")?;
        let target = feature::RustTarget::register(owner, registry.clone(), artifact, path)?;
        self.rust_targets
            .insert(project.to_owned(), Arc::new(target));
        Ok(())
    }

    /// Host-only test submission. Reuse the same authenticated queue, resource
    /// reservation, cancellation and artifact publication as the WATT worker.
    pub fn submit_rust_feature(
        &mut self,
        session: &Session,
        profile: &feature::ProfileId,
        policy: &super::reserved::Policy,
    ) -> Result<Identity> {
        let auth = self.authorization(session)?;
        ensure!(auth.grants.test, "recipe denied");
        let target = self
            .rust_targets
            .get(&auth.project)
            .context("missing operator target")?
            .clone();
        self.submit_input(
            session,
            Recipe::Test,
            super::Input::Rust(target, profile),
            policy,
            None,
            |_| Ok(()),
        )
    }

    /// Admission preflight only. The host supplies independently verified
    /// immutable candidate and runtime inventories, and a fresh job ID.
    /// The client selection is only a registered name and version. This
    /// cannot reserve resources, launch work or produce a passing receipt.
    /// The eventual compiler dispatcher must recheck the sealed identities
    /// under the existing resource admission and authenticate actual results.
    pub fn prepare_compiler_feature(
        &self,
        session: &Session,
        profile: &super::compiler_features::ProfileId,
        candidate: &super::compiler_features::Identity,
        inventory_identity: &super::compiler_features::Identity,
        inventory: &[super::compiler_features::Case],
        job: [u8; 32],
    ) -> Result<super::compiler_features::Selection> {
        let auth = self.authorization(session)?;
        ensure!(auth.grants.test, "recipe denied");
        self.check_mounts(std::iter::empty())?;
        let registry = self
            .compiler_features
            .get(&auth.project)
            .context("compiler profiles unavailable")?;
        registry
            .select(profile, candidate, inventory_identity, inventory, job)
            .map_err(|error| anyhow::anyhow!("compiler feature selection rejected: {error:?}"))
    }

    fn authorization(&self, session: &Session) -> Result<&Authorization> {
        ensure!(
            Arc::ptr_eq(&self.identity, &session.broker),
            "session denied"
        );
        self.sessions.get(&session.id).context("session denied")
    }

    /// One fair host maintenance step, even without a client. Visit at most
    /// one project and one reservation; no session, result read, live worker
    /// cancellation or waiting on a contended ledger gate. An error is
    /// visible to the host but the next tick advances to another project.
    pub fn reap_finished(&mut self) -> Result<()> {
        // Even when reporting an earlier error, advance the fair cursor.
        // Never feed an aggregated error back into the pending slot.
        let current = self.reap_one();
        let Some(MaintenanceFault { first, count }) = self.maintenance_fault.take() else {
            return current;
        };
        let summary = format!("submission maintenance failures: {count}");
        match current {
            Ok(()) => Err(first.context(summary)),
            Err(error) => Err(error.context(format!("{summary}, first failure: {first:#}"))),
        }
    }

    fn maintain_on_submit(&mut self) {
        if let Err(first) = self.reap_one() {
            match &mut self.maintenance_fault {
                Some(fault) => fault.count = fault.count.saturating_add(1),
                None => self.maintenance_fault = Some(MaintenanceFault { first, count: 1 }),
            }
        }
    }

    fn reap_one(&mut self) -> Result<()> {
        use std::ops::Bound::{Excluded, Unbounded};
        let next = self
            .reap_cursor
            .as_ref()
            .and_then(|cursor| {
                self.projects
                    .range((Excluded(cursor.clone()), Unbounded))
                    .next()
                    .map(|(id, _)| id.clone())
            })
            .or_else(|| self.projects.keys().next().cloned());
        let Some(id) = next else {
            self.reap_cursor = None;
            return Ok(());
        };
        self.reap_cursor = Some(id.clone());
        self.projects
            .get_mut(&id)
            .context("maintenance project unavailable")?
            .reap_finished_now()
            .with_context(|| format!("reap project {id}"))
    }

    /// The local socket pilot requires the host's reservation policy.
    /// The operator must supply actual resource enforcement and legacy
    /// exclusion before enabling it for operational use.
    pub fn submit_reserved(
        &mut self,
        session: &Session,
        recipe: Recipe,
        entry: &Path,
        policy: &super::reserved::Policy,
        available: &super::admission::Available,
    ) -> Result<Identity> {
        self.submit_checked(session, recipe, entry, policy, Some(available), |_| Ok(()))
    }

    /// Host-only synchronous pilot. Authorization cannot be concurrently
    /// replaced while this broker is borrowed. The external owner must
    /// supply live cancellation, authority and physical quota checks.
    /// A busy claim leaves the original ticket queued and returns false.
    pub fn run_supervised_build(
        &mut self,
        session: &Session,
        job: &str,
        available: &super::admission::Available,
        owner: &mut super::SupervisedBuild<'_>,
    ) -> Result<bool> {
        let auth = self.authorization(session)?;
        let project = self
            .projects
            .get(&auth.project)
            .context("project unavailable")?;
        ensure!(auth.grants.supervised(project), "recipe denied");
        let project_id = auth.project.clone();
        self.check_mounts(std::iter::empty())?;
        ensure!(
            self.reservation_pool
                .as_ref()
                .is_some_and(|pool| pool.same_epoch(owner.policy.pool())),
            "broker reservation pool differs"
        );
        self.projects
            .get_mut(&project_id)
            .context("project unavailable")?
            .run_durable_build(session.id, job, available, owner)
    }

    pub(super) fn submit_checked(
        &mut self,
        session: &Session,
        recipe: Recipe,
        entry: &Path,
        policy: &super::reserved::Policy,
        available: Option<&super::admission::Available>,
        check: impl FnOnce(&Identity) -> Result<()>,
    ) -> Result<Identity> {
        self.submit_input(
            session,
            recipe,
            super::Input::Source(entry),
            policy,
            available,
            check,
        )
    }

    fn submit_input(
        &mut self,
        session: &Session,
        recipe: Recipe,
        entry: super::Input<'_>,
        policy: &super::reserved::Policy,
        available: Option<&super::admission::Available>,
        check: impl FnOnce(&Identity) -> Result<()>,
    ) -> Result<Identity> {
        let auth = self.authorization(session)?;
        ensure!(
            match recipe {
                Recipe::Build => auth.grants.build,
                Recipe::Test => auth.grants.test,
            },
            "recipe denied"
        );
        let project_id = auth.project.clone();
        if self
            .projects
            .get(&project_id)
            .is_some_and(|p| p.durable.is_some() && p.saved.is_some())
        {
            ensure!(
                !auth.grants.build && auth.grants.test,
                "dedicated saved test grant required"
            );
        }
        self.check_mounts(std::iter::empty())?;
        // An unrelated unreaped/orphaned reservation remains durable and is
        // checked by the actual ledger below. A maintenance error does not
        // authorize its release or turn it into a global broker admission ban.
        // The owning host observes errors through its own maintenance tick.
        self.maintain_on_submit();
        // Never mix a pilot reservation with a legacy unreserved running job.
        ensure!(
            self.projects
                .values()
                .all(|p| p.jobs.iter().all(|(id, job)| job
                    .worker
                    .as_ref()
                    .is_none_or(|w| w.is_finished())
                    || p.reservations.contains_key(id))),
            "unreserved broker worker busy"
        );
        ensure!(
            self.reservation_pool
                .as_ref()
                .is_none_or(|pool| pool.same_epoch(policy.pool())),
            "broker reservation pool differs"
        );
        for project in self.projects.values() {
            policy.check(project)?;
        }
        if self.reservation_pool.is_none() {
            self.reservation_pool = Some(policy.pool().clone());
        }
        self.projects
            .get_mut(&project_id)
            .context("project unavailable")?
            .submit_inner(
                recipe,
                entry,
                None,
                Some((
                    policy,
                    available.map_or(
                        super::AdmissionMode::Queue(session.id),
                        super::AdmissionMode::Immediate,
                    ),
                )),
                check,
            )
    }

    // A private listener owns one authenticated project. One bounded
    // pending attempt in each tick preserves cross-ledger ticket ordering.
    #[cfg(test)]
    pub(super) fn has_pending(&self, session: &Session) -> Result<bool> {
        let auth = self.authorization(session)?;
        Ok(self
            .projects
            .get(&auth.project)
            .context("project unavailable")?
            .pending
            .as_ref()
            .is_some_and(|q| q.session == session.id))
    }

    #[cfg(test)]
    pub(super) fn advance_pending(
        &mut self,
        session: &Session,
        available: &super::admission::Available,
    ) -> Result<()> {
        ensure!(self.has_pending(session)?, "no queued job for this session");
        let id = self.authorization(session)?.project.clone();
        self.projects
            .get_mut(&id)
            .context("project unavailable")?
            .advance_pending(available)
    }

    // Trusted host maintenance is independent of which client is polling.
    // Check the original session and wait deadline before any observation.
    pub(super) fn maintain_pending(
        &mut self,
        mut observe: impl FnMut() -> Result<super::admission::Available>,
    ) -> Result<()> {
        use std::ops::Bound::{Excluded, Unbounded};
        let next = self
            .pending_cursor
            .as_ref()
            .and_then(|cursor| {
                self.projects
                    .range((Excluded(cursor.clone()), Unbounded))
                    .next()
                    .map(|(id, _)| id.clone())
            })
            .or_else(|| self.projects.keys().next().cloned());
        let Some(id) = next else {
            self.pending_cursor = None;
            return Ok(());
        };
        self.pending_cursor = Some(id.clone());
        let project = self.projects.get_mut(&id).context("project unavailable")?;
        let Some(pending) = project.pending.as_ref() else {
            return Ok(());
        };
        let authorized = self
            .sessions
            .get(&pending.session)
            .is_some_and(|auth| auth.project == id);
        if !authorized {
            let job = pending.id.clone();
            project.stop_pending(&job)?;
            return project.settle_reservation_with(&job, false);
        }
        if project.expire_pending()? {
            return Ok(());
        }
        let available = observe().context(PendingObservationFailure)?;
        project.advance_pending(&available)
    }

    pub fn dispatch(&mut self, session: &Session, request: Request) -> Result<Response> {
        self.dispatch_checked(session, request, &|_| Ok(()))
    }

    pub(super) fn dispatch_checked(
        &mut self,
        session: &Session,
        request: Request,
        check: &dyn Fn(&Response) -> Result<()>,
    ) -> Result<Response> {
        let auth = self.authorization(session)?;
        let project_id = auth.project.clone();
        let grants = auth.grants;
        let install = auth.install;
        self.check_mounts(std::iter::empty())?;

        // A broker does not create multiple concurrent local native jobs.
        // Host-wide admission across cooperating processes remains external.
        if let Request::Submit { recipe, .. } = &request {
            ensure!(
                match recipe {
                    Recipe::Build => grants.build,
                    Recipe::Test => grants.test,
                },
                "recipe denied"
            );
            // Legacy jobs have no typed resource claims: they still cannot
            // start while any reservation remains, including an orphan.
            self.maintain_on_submit();
            ensure!(
                self.projects.values().all(|p| p.reservations.is_empty()
                    && p.jobs
                        .values()
                        .all(|j| j.worker.as_ref().is_none_or(|worker| worker.is_finished()))),
                "local broker worker busy"
            );
        }
        let p = self
            .projects
            .get_mut(&project_id)
            .context("project unavailable")?;
        Ok(match request {
            Request::Submit { recipe, entry } => Response::Submit {
                identity: p.submit(recipe, Path::new(&entry))?,
            },
            Request::Status { job } => {
                ensure!(grants.read, "read denied");
                let status = p.status_with(&job, false)?;
                let queued_for = p.queue_elapsed(&job)?;
                Response::Status {
                    job,
                    status,
                    project: project_id,
                    worker: "local",
                    queued_for,
                }
            }
            Request::Cancel { job } => {
                ensure!(grants.cancel, "cancel denied");
                // The worker can finish between the request and cancellation.
                // Reserve the reply for every possible terminal outcome.
                for status in [
                    Status::Cancelled,
                    Status::Failed,
                    Status::Succeeded,
                    Status::Running,
                    Status::Queued,
                ] {
                    check(&Response::Cancel {
                        job: job.clone(),
                        status,
                    })?;
                }
                let status = if p.reservations.contains_key(&job) {
                    p.cancel_inner(&job, false)?
                } else {
                    p.cancel(&job)?
                };
                Response::Cancel { job, status }
            }
            Request::Result { job } => {
                ensure!(grants.read, "read denied");
                terminal(p, &job)?;
                Response::Result {
                    receipt: p.result(&job)?.clone(),
                }
            }
            Request::List { job } => {
                ensure!(grants.read, "read denied");
                terminal(p, &job)?;
                let artifacts = p.list(&job)?.into_iter().cloned().collect();
                Response::List { job, artifacts }
            }
            Request::Get {
                job,
                artifact,
                offset,
                length,
            } => {
                ensure!(grants.read, "read denied");
                ensure!(
                    length > 0 && length <= CHUNK_BYTES,
                    "invalid artifact chunk size"
                );
                terminal(p, &job)?;
                let product = p.product(&job, &artifact)?;
                // Bound the offset against the validated manifest row before
                // triggering payload validation. The sealed product checks
                // the entire immutable payload once before any bytes escape.
                ensure!(offset < product.info().length, "invalid artifact offset");
                let bytes = product.verified()?;
                let offset_usize = usize::try_from(offset)?;
                let size = usize::min(length as usize, bytes.len() - offset_usize);
                let bytes = bytes[offset_usize..offset_usize + size].to_vec();
                Response::Get {
                    job,
                    artifact: product.info().clone(),
                    offset,
                    bytes,
                }
            }
            Request::Pull {
                job,
                artifact,
                destination,
            } => {
                // Session revocation and project replacement require exclusive
                // broker access. Installation also checks the live editor
                // revision and exact snapshot under the workspace guard.
                ensure!(
                    grants.read && install && p.editor.is_some(),
                    "artifact pull denied"
                );
                terminal(p, &job)?;
                check(&Response::Pull {
                    job: job.clone(),
                    artifact: p.product(&job, &artifact)?.info().clone(),
                    destination: destination.clone(),
                })?;
                let item = p.pull_info(&job, &artifact, &destination)?;
                Response::Pull {
                    job,
                    artifact: item,
                    destination,
                }
            }
        })
    }
}

type Directory<'a> = (&'a Path, (u64, u64));

fn project_directories(p: &Project) -> [Directory<'_>; 3] {
    [
        (&p.root, p.root_id),
        (&p.storage, p.storage_id),
        (&p.output, p.output_id),
    ]
}

fn disjoint(a: Directory<'_>, b: Directory<'_>) -> Result<()> {
    ensure!(
        a.1 != b.1 && !a.0.starts_with(b.0) && !b.0.starts_with(a.0),
        "registered project directories overlap"
    );
    Ok(())
}

/// Project::result joins running jobs; never invoke it from a status or read
/// operation until the worker has finished. The actor can then serve polling
/// requests from both clients without waiting for compilation to complete.
fn terminal(p: &mut Project, job: &str) -> Result<()> {
    ensure!(
        !matches!(p.status_with(job, false)?, Status::Queued | Status::Running),
        "job still running"
    );
    Ok(())
}

// A single socket retains the session and all previous terminal jobs.
// Only the worker gets the pending bytes, journal writer and reservation.
// Neither the phase marker nor a cancel signal proves retirement.
pub(super) struct Flight {
    session: u64,
    pub(super) identity: Identity,
    since: std::time::Instant,
    admitted: std::sync::OnceLock<std::time::Duration>,
    pub(super) cancelled: Arc<std::sync::atomic::AtomicBool>,
}

impl Flight {
    pub(super) fn attempt(
        &self,
        worker: &mut Project,
        available: &super::admission::Available,
        run: &mut super::SupervisedBuild<'_>,
    ) -> Result<bool> {
        worker.run_durable_build_with(
            self.session,
            &self.identity.job,
            available,
            run,
            &|elapsed| {
                self.admitted.get_or_init(|| elapsed);
            },
        )
    }

    pub(super) fn interrupt(&self) {
        self.cancelled
            .store(true, std::sync::atomic::Ordering::Release);
    }
}

impl Grants {
    // A dedicated saved project can only run the pinned pair. The worker
    // checks the exact recipe and entry again before activating its ticket.
    fn supervised(&self, project: &Project) -> bool {
        if project.saved.is_some() {
            self.test && !self.build
        } else {
            self.build
        }
    }
}

impl Broker {
    pub(super) fn begin_flight(
        &mut self,
        session: &Session,
        policy: &super::reserved::Policy,
    ) -> Result<Option<(Flight, Project)>> {
        let auth = self.authorization(session)?;
        let id = auth.project.clone();
        let p = self.projects.get(&id).context("project unavailable")?;
        let Some(pending) = &p.pending else {
            return Ok(None);
        };
        ensure!(
            auth.grants.supervised(p)
                && pending.session == session.id
                && pending.rust.is_none()
                && self
                    .reservation_pool
                    .as_ref()
                    .is_some_and(|pool| pool.same_epoch(policy.pool())),
            "unauthorized durable worker"
        );
        self.check_mounts(std::iter::empty())?;
        let p = self.projects.get_mut(&id).context("project unavailable")?;
        let pending = p.pending.as_ref().context("missing durable queue")?;
        let key = pending.id.clone();
        let job = p.jobs.get(&key).context("missing queued job")?;
        let durable = p.durable.as_ref().context("missing journal")?;
        let identity = &job.receipt.identity;
        p.check_supervised_recipe(identity.recipe, Path::new(&identity.entry))?;
        ensure!(
            p.reservations.len() == 1
                && p.reservations.contains_key(&key)
                && p.editor.is_none()
                && job.receipt.status == Status::Queued
                && job.worker.is_none()
                && job.receipt.identity.project == id
                && job.receipt.identity.job == key,
            "unexpected supervised build selection"
        );
        let flight = Flight {
            session: session.id,
            identity: job.receipt.identity.clone(),
            since: pending.since,
            admitted: std::sync::OnceLock::new(),
            cancelled: job.cancel.clone(),
        };
        let worker = Project {
            id: p.id.clone(),
            root: p.root.clone(),
            root_id: p.root_id,
            storage: p.storage.clone(),
            storage_id: p.storage_id,
            output: p.output.clone(),
            output_id: p.output_id,
            compiler: p.compiler.clone(),
            pin: p.pin.clone(),
            reserved_compiler: p.reserved_compiler,
            saved: p.saved.clone(),
            limits: p.limits,
            host_limits: p.host_limits.clone(),
            editor: None,
            current: p.current.clone(),
            durable: Some(durable.clone()),
            jobs: BTreeMap::from([(
                key.clone(),
                p.jobs.remove(&key).context("missing queued build")?,
            )]),
            reservations: std::mem::take(&mut p.reservations),
            pending: p.pending.take(),
            reservation_cursor: None,
        };
        Ok(Some((flight, worker)))
    }

    pub(super) fn finish_flight(&mut self, flight: &Flight, mut worker: Project) -> Result<()> {
        let p = self
            .projects
            .get_mut(&flight.identity.project)
            .context("project unavailable")?;
        let job = &flight.identity.job;
        ensure!(
            p.id == worker.id
                && p.pending.is_none()
                && p.reservations.is_empty()
                && !p.jobs.contains_key(job)
                && worker.jobs.len() == 1
                && worker
                    .jobs
                    .get(job)
                    .is_some_and(|j| Arc::ptr_eq(&j.cancel, &flight.cancelled)),
            "supervised project ownership changed"
        );
        p.pending = worker.pending.take();
        p.reservations = std::mem::take(&mut worker.reservations);
        p.jobs.append(&mut worker.jobs);
        // A cancellation before the ledger committed admission is still a
        // normal queued cancellation. Never run this path for an active leaf.
        if p.pending.is_some() && flight.cancelled.load(std::sync::atomic::Ordering::Acquire) {
            p.stop_pending(job)?;
            // The regular maintenance cursor retries a contended ledger.
            if let Err(error) = p.settle_reservation_with(job, false) {
                if !error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|e| e.kind() == std::io::ErrorKind::WouldBlock)
                {
                    return Err(error);
                }
            }
        }
        Ok(())
    }

    pub(super) fn flight_request(
        &self,
        session: &Session,
        flight: &Flight,
        request: &Request,
    ) -> Result<Option<Response>> {
        let auth = self.authorization(session)?;
        ensure!(
            session.id == flight.session && auth.project == flight.identity.project,
            "foreign supervised job"
        );
        self.check_mounts(std::iter::empty())?;
        let key = &flight.identity.job;
        match request {
            Request::Status { job } if job == key => {
                ensure!(auth.grants.read, "read denied");
                let (status, wait) = match flight.admitted.get() {
                    Some(wait) => (Status::Running, *wait),
                    None => (Status::Queued, flight.since.elapsed()),
                };
                Ok(Some(Response::Status {
                    job: job.clone(),
                    project: auth.project.clone(),
                    status,
                    worker: "local",
                    queued_for: Some(wait),
                }))
            }
            Request::Cancel { job } if job == key => {
                ensure!(auth.grants.cancel, "cancel denied");
                flight.interrupt();
                Err(super::Unconfirmed::Cancel.into())
            }
            _ => Ok(None),
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/build_broker.rs"]
mod tests;
