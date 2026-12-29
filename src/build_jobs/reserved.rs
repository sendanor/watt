//! Host-only reservation lifecycle for the fixed local build/test worker.
//! No wire request constructs this policy. The service narrows the launcher
//! thread's affinity before it starts readers or the CLI. Keep independent
//! operator containment and the legacy host lock during migration.
use super::{admission, digest, directory, Project, Scratch};
use anyhow::{ensure, Context, Result};
use std::collections::BTreeSet;
use std::fs::{self, DirBuilder};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// The trusted operator chooses conservative resource reservations, captures
/// current physical-host availability separately, and retains profile files.
/// None of these parameters are deserialized from a project or MCP request.
pub struct Policy {
    pool: admission::Pool,
    cpus: BTreeSet<u32>,
    memory: u64,
    tasks: u64,
    enforce: bool,
    disk: u64,
    profile_root: PathBuf,
    profile_identity: (u64, u64),
}
impl Policy {
    pub fn new(
        pool: admission::Pool,
        cpus: BTreeSet<u32>,
        memory: u64,
        disk: u64,
        profile_root: PathBuf,
    ) -> Result<Self> {
        ensure!(
            !cpus.is_empty() && memory > 0 && disk > 0,
            "missing host reservation policy"
        );
        let profile_identity = admission::checked_private_root(&profile_root)?;
        Ok(Self {
            pool,
            cpus,
            memory,
            tasks: 1,
            enforce: false,
            disk,
            profile_root,
            profile_identity,
        })
    }
    pub(super) fn enforce(mut self) -> Result<Self> {
        ensure!(
            self.tasks >= 4,
            "a reserved job requires a launcher, two readers and a child"
        );
        let allowed = rustix::thread::sched_getaffinity(None)?;
        ensure!(
            self.cpus
                .iter()
                .all(|&cpu| (cpu as usize) < rustix::thread::CpuSet::MAX_CPU
                    && allowed.is_set(cpu as usize)),
            "worker CPU unavailable to this host"
        );
        self.enforce = true;
        Ok(self)
    }

    pub(super) fn require_enforced(&self) -> Result<()> {
        ensure!(self.enforce, "worker requires an enforced host reservation");
        Ok(())
    }

    pub(super) fn tasks(mut self, count: u64) -> Self {
        self.tasks = count;
        self
    }
    pub(super) fn pool(&self) -> &admission::Pool {
        &self.pool
    }
    pub(super) fn check(&self, project: &Project) -> Result<()> {
        ensure!(
            project.reserved_compiler,
            "project has no reviewed sealed compiler"
        );
        ensure!(
            admission::checked_private_root(&self.profile_root)? == self.profile_identity,
            "profile root changed"
        );
        ensure!(
            admission::checked_private_root(&project.storage)? == project.storage_id,
            "private job storage changed"
        );
        for (root, id) in [
            (&project.root, project.root_id),
            (&project.storage, project.storage_id),
            (&project.output, project.output_id),
        ] {
            ensure!(
                directory(root)? == id
                    && id != self.profile_identity
                    && !root.starts_with(&self.profile_root)
                    && !self.profile_root.starts_with(root),
                "profile root overlaps project directory"
            );
        }
        Ok(())
    }
    pub(super) fn prepare(
        &self,
        project: &Project,
        name: &str,
        mut scratch: Scratch,
        saved: bool,
        rust: Option<&super::compiler_features::BoundRust>,
    ) -> Result<Reservation> {
        self.check(project)?;
        let profiles = self.profile_root.join(name);
        DirBuilder::new().mode(0o700).create(&profiles)?;
        let mut profile_guard = Scratch(profiles.clone());
        let audit_dir = admission::pin_path(&profiles)?;
        let suite = project.root.join(super::snapshot::SUITE);
        let target = project.root.join(super::snapshot::TARGET);
        let mut sealed = vec![(project.compiler.as_path(), project.pin.as_str())];
        if saved {
            let pair = project.saved.as_ref().context("missing saved test grant")?;
            sealed.push((&suite, &pair.pins[0]));
            sealed.push((&target, &pair.pins[1]));
        }
        if let Some(program) = rust {
            // Reserve the launcher, two pipe readers, libtest and its single
            // test thread. Tasks are accounted alongside the WATT workers.
            ensure!(
                self.enforce && self.tasks >= 5 && !saved,
                "insufficient compiler worker reservation"
            );
            sealed.extend(program.claims());
        }
        let claim = admission::Claim::isolated(
            self.cpus.clone(),
            self.memory,
            self.disk,
            &sealed,
            &scratch.0,
            &profiles,
        )?
        .with_tasks(self.tasks)?;
        // Metadata/seal checks precede the digest read; the reviewed exact
        // immutable toolchain is also rechecked before and after execution.
        ensure!(
            fs::symlink_metadata(&project.compiler)?.mode() & 0o111 != 0
                && digest(&project.compiler)? == project.pin,
            "sealed compiler identity changed or not executable"
        );
        let ticket = match self.pool.submit(claim) {
            Ok(ticket) => ticket,
            Err(error) => {
                // A failed post-rename directory sync can leave a pending
                // ticket committed without a returned token. Keep its exact
                // roots for verified operator recovery, never reset it.
                if admission::may_be_published(&error) {
                    scratch.0.clear();
                    profile_guard.0.clear();
                }
                return Err(error).context("submit host reservation");
            }
        };
        profile_guard.0.clear();
        Ok(Reservation {
            state: State::Pending {
                pool: self.pool.clone(),
                ticket,
            },
            scratch,
            resources: self.enforce.then(|| Placement {
                audit_dir,
                cpus: self.cpus.clone(),
                limit: super::execute::Resources {
                    memory: self.memory,
                    disk: self.disk,
                    // Account for the launcher and both pipe reader threads.
                    tasks: self.tasks - 3,
                },
            }),
            profiles,
            safe: Arc::new(AtomicBool::new(true)),
            launched: false,
            released: false,
        })
    }
}

pub(super) struct Placement {
    pub(super) audit_dir: fs::File,
    cpus: BTreeSet<u32>,
    pub(super) limit: super::execute::Resources,
}
impl Placement {
    // Set the affinity of this disposable worker thread only. Linux
    // inherits its mask on thread creation and across exec. Intersect
    // with the current grant again in case the service lost CPUs.
    pub(super) fn bind(&self) -> Result<()> {
        use rustix::thread::{sched_getaffinity, sched_setaffinity, CpuSet};
        let inherited = sched_getaffinity(None)?;
        let mut mask = CpuSet::new();
        for &cpu in &self.cpus {
            let index = cpu as usize;
            ensure!(
                index < CpuSet::MAX_CPU && inherited.is_set(index),
                "worker CPU grant changed"
            );
            mask.set(index);
        }
        sched_setaffinity(None, &mask)?;
        ensure!(
            sched_getaffinity(None)? == mask,
            "worker CPU affinity differs from reservation"
        );
        Ok(())
    }
}

enum State {
    Pending {
        pool: admission::Pool,
        ticket: admission::Ticket,
    },
    Active(admission::Lease),
}
/// Retained in the Project, not moved into the spawn closure. A lost or
/// failed worker cannot lose its token or allow cleanup of live private files.
pub(super) struct Reservation {
    pub(super) resources: Option<Placement>,
    state: State,
    scratch: Scratch,
    pub(super) profiles: PathBuf,
    pub(super) safe: Arc<AtomicBool>,
    launched: bool,
    released: bool,
}
impl Reservation {
    pub(super) fn start(&mut self, available: &admission::Available) -> Result<bool> {
        let State::Pending { pool, ticket } = &self.state else {
            anyhow::bail!("reservation already started")
        };
        let Some(lease) = pool.try_start(*ticket, available)? else {
            return Ok(false);
        };
        self.state = State::Active(lease);
        Ok(true)
    }
    pub(super) fn start_now(&mut self, available: &admission::Available) -> std::io::Result<bool> {
        let State::Pending { pool, ticket } = &self.state else {
            return Err(std::io::Error::other("reservation already started"));
        };
        let Some(lease) = pool.try_start_now(*ticket, available)? else {
            return Ok(false);
        };
        self.state = State::Active(lease);
        Ok(true)
    }
    pub(super) fn before_spawn(&mut self) {
        self.safe.store(false, Ordering::Release);
    }
    pub(super) fn spawned(&mut self) {
        self.launched = true;
    }
    pub(super) fn spawn_failed(&mut self) {
        self.safe.store(true, Ordering::Release);
    }
    pub(super) fn settle(&mut self) -> Result<()> {
        self.settle_with(true)
    }
    pub(super) fn settle_now(&mut self) -> Result<()> {
        self.settle_with(false)
    }
    fn settle_with(&mut self, wait: bool) -> Result<()> {
        ensure!(
            self.safe.load(Ordering::Acquire),
            "reserved worker not confirmed stopped and reaped"
        );
        if self.released {
            return Ok(());
        }
        match &mut self.state {
            State::Pending { pool, ticket } => {
                let result = if wait {
                    pool.cancel(*ticket)
                } else {
                    pool.cancel_now(*ticket)
                };
                result.context("cancel pending host admission")?;
            }
            State::Active(lease) => {
                let result = if wait {
                    lease.release()
                } else {
                    lease.release_now()
                };
                result.context("release host admission")?;
            }
        }
        self.released = true;
        // The actual process and all output readers are done and the durable
        // reservation has retired. Scratch is now safe to delete. Keep actual
        // raw profiles for the operator; a never-launched empty directory has
        // no result to retain.
        if !self.launched {
            let _ = fs::remove_dir(&self.profiles);
        }
        Ok(())
    }
}
impl Drop for Reservation {
    fn drop(&mut self) {
        if !self.released {
            // Durable ledger still reserves these exact roots. Preserve the
            // private evidence rather than invalidating a possible active job.
            self.scratch.0.clear();
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/build_reserved.rs"]
mod tests;
