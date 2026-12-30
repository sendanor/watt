//! Host-only reservation lifecycle for the fixed local build/test worker.
//! No wire request constructs this policy. The service narrows the launcher
//! thread's affinity before it starts readers or the CLI. Keep independent
//! operator containment and the legacy host lock during migration.
use super::admission::observations::{unit_seal, UnitLimits, UnitSeal};
use super::admission::{descriptor, fd_mount_id, pin_path};
use super::{admission, digest, directory, Project, Scratch};
use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs::{self, DirBuilder, File};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// Only an explicit operator grant for a cooperative sealed job may
/// replace the physical cap. Leave the entire ledger budget free over the
/// floor, even if another worker has already spent some of its share.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum StorageGrant {
    Quota(u64),
    TrustedCooperative { free_floor: u64, aggregate: u64 },
}

impl StorageGrant {
    // Select the sampler only after service verification. This records
    // allocations, not evidence that a physical cap was enforced.
    fn watch(
        self,
        work: &Path,
        profiles: &Path,
        disk: u64,
    ) -> Result<super::generation_supervisor::VolumeWatch> {
        use super::generation_supervisor::VolumeWatch;
        let watch = match self {
            StorageGrant::Quota(_) => VolumeWatch::quota(work, profiles, disk)?,
            StorageGrant::TrustedCooperative {
                free_floor,
                aggregate,
            } => VolumeWatch::open(work, profiles, disk, free_floor, aggregate)?,
        };
        watch.observe()?;
        Ok(watch)
    }

    pub(super) fn allowance(self) -> u64 {
        match self {
            Self::Quota(cap) => cap,
            Self::TrustedCooperative { aggregate, .. } => aggregate,
        }
    }

    fn observe(self, blocks: u64, available: u64, fragment: u64) -> Result<u64> {
        match self {
            Self::Quota(cap) => volume_total(blocks, fragment, cap),
            Self::TrustedCooperative {
                free_floor,
                aggregate,
            } => {
                let required = free_floor
                    .checked_add(aggregate)
                    .context("cooperative disk reservation overflow")?;
                let free = available
                    .checked_mul(fragment)
                    .context("cooperative disk observation overflow")?;
                ensure!(
                    free_floor > 0 && aggregate > 0 && available <= blocks && free >= required,
                    "cooperative storage cannot cover all reservations and free floor"
                );
                // Shared filesystems can change their advertised total.
                // Only the pinned mount and this grant are stable identities.
                Ok(aggregate)
            }
        }
    }
}

/// Evidence from a dedicated operator-provisioned service unit. Neither
/// storage policy changes the required cgroup identity or kernel limits.
pub(super) struct ServiceUnit {
    root: PathBuf,
    path: PathBuf,
    limits: UnitLimits,
    unit: UnitSeal,
    storage: StorageGrant,
    volume: (u64, u64),
}

pub(super) struct ServiceMinimum {
    pub(super) memory: u64,
    pub(super) tasks: u64,
    pub(super) disk: u64,
}

impl ServiceMinimum {
    pub(super) fn check(&self, memory: u64, tasks: u64, disk: u64) -> Result<()> {
        ensure!(
            memory >= self.memory,
            "service memory cannot fit worker and memory floor"
        );
        ensure!(
            tasks >= self.tasks,
            "service tasks cannot fit supervisor, worker and PID floor"
        );
        ensure!(
            disk >= self.disk,
            "service volume cannot fit worker disk reservation"
        );
        Ok(())
    }
}

fn volume_total(blocks: u64, fragment_bytes: u64, cap: u64) -> Result<u64> {
    let bytes = blocks
        .checked_mul(fragment_bytes)
        .context("service volume capacity overflow")?;
    ensure!(
        bytes != 0 && bytes <= cap,
        "service volume exceeds cap or reports no capacity"
    );
    Ok(bytes)
}

impl ServiceUnit {
    // A unit must be strictly below its hierarchy. Using the root itself
    // forces a refusal before any cgroup read or storage grant can succeed.
    #[cfg(test)]
    pub(super) fn invalidated_for_test(root: &Path, aggregate: u64) -> Result<Self> {
        let limits = UnitLimits {
            cpu_quota_us: 100000,
            cpu_period_us: 100000,
            memory_bytes: 1,
            swap_bytes: 0,
            tasks: 1,
        };
        Ok(Self {
            root: root.into(),
            path: root.into(),
            limits,
            unit: UnitSeal::invalidated_unit_seal(limits),
            storage: StorageGrant::TrustedCooperative {
                free_floor: 1,
                aggregate,
            },
            volume: (fd_mount_id(&pin_path(root)?)?, aggregate),
        })
    }

    pub(super) fn capture(
        root: &Path,
        path: &Path,
        limits: UnitLimits,
        storage: StorageGrant,
        scratch: &Path,
        profiles: &Path,
        minimum: &ServiceMinimum,
    ) -> Result<Self> {
        let unit = unit_seal(root, path, limits)?;
        let volume = Self::volume_identity(&pin_path(scratch)?, &pin_path(profiles)?, storage)?;
        let (memory, tasks) = unit.capacities();
        minimum.check(memory, tasks, volume.1)?;
        Ok(Self {
            root: root.into(),
            path: path.into(),
            limits,
            unit,
            storage,
            volume,
        })
    }

    // Reconstruct identity without charging a new execution. In particular,
    // a full shared filesystem must not prevent an authenticated stop.
    fn volume_identity(
        scratch: &File,
        profiles: &File,
        storage: StorageGrant,
    ) -> Result<(u64, u64)> {
        if let StorageGrant::TrustedCooperative { aggregate, .. } = storage {
            let mount = fd_mount_id(scratch)?;
            ensure!(
                fd_mount_id(profiles)? == mount,
                "service roots cross mounts"
            );
            Ok((mount, aggregate))
        } else {
            Self::volume(scratch, profiles, storage)
        }
    }

    fn volume(scratch: &File, profiles: &File, storage: StorageGrant) -> Result<(u64, u64)> {
        let mount = fd_mount_id(scratch)?;
        ensure!(
            fd_mount_id(profiles)? == mount,
            "service scratch and profiles cross mounts"
        );
        let bytes = |root: &File| {
            let volume = rustix::fs::fstatvfs(File::open(descriptor(root))?)?;
            storage.observe(volume.f_blocks, volume.f_bavail, volume.f_frsize)
        };
        let total = bytes(scratch)?;
        ensure!(bytes(profiles)? == total, "service volume capacity differs");
        Ok((mount, total))
    }

    fn verify_identity(&self, scratch: &File, profiles: &File) -> Result<()> {
        ensure!(
            unit_seal(&self.root, &self.path, self.limits)? == self.unit
                && Self::volume_identity(scratch, profiles, self.storage)? == self.volume,
            "service cgroup controls or identity changed"
        );
        Ok(())
    }

    pub(super) fn verify(&self, scratch: &File, profiles: &File) -> Result<()> {
        self.verify_identity(scratch, profiles)?;
        ensure!(
            Self::volume(scratch, profiles, self.storage)? == self.volume,
            "service volume mount or capacity changed"
        );
        Ok(())
    }

    fn verify_paths(&self, scratch: &Path, profiles: &Path) -> Result<()> {
        self.verify(&pin_path(scratch)?, &pin_path(profiles)?)
    }
}

#[derive(Clone, Copy)]
enum StoreAccess {
    Enroll,
    Reopen,
}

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
    retained: Option<(PathBuf, File, StoreAccess)>,
    service_unit: Option<Arc<ServiceUnit>>,
    activation: Option<[u8; 32]>,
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
            retained: None,
            service_unit: None,
            activation: None,
        })
    }
    /// Bind the independently reviewed manager, gate and execution settings
    /// to this service. A recovered project must use the same activation.
    pub fn bind_activation(mut self, digest: [u8; 32]) -> Result<Self> {
        ensure!(self.activation.is_none(), "activation already bound");
        self.activation = Some(digest);
        Ok(self)
    }

    /// One owner-provisioned store per supervised project. Keep its lock
    /// separate from scratch, which must be empty at every clean restart.
    pub fn retained_products(self, root: PathBuf) -> Result<Self> {
        self.pin_products(root, StoreAccess::Enroll)
    }

    /// Reconstruct an existing store without enrolling any new path or
    /// adopting an incomplete initialization, even for an empty journal.
    pub fn open_retained_products(self, root: PathBuf) -> Result<Self> {
        self.pin_products(root, StoreAccess::Reopen)
    }

    fn pin_products(mut self, root: PathBuf, access: StoreAccess) -> Result<Self> {
        ensure!(self.retained.is_none(), "product store already assigned");
        self.journal_separate(&root)?;
        let expected = self.pool.retention_identity(&root)?;
        let file = File::open(descriptor(&pin_path(&root)?))?;
        let meta = file.metadata()?;
        ensure!(
            (meta.dev(), meta.ino()) == expected && fd_mount_id(&file)? == self.pool.mount_id(),
            "retained store changed"
        );
        file.try_lock().context("claim retained build products")?;
        match access {
            StoreAccess::Enroll => self.pool.protect_store(&root)?,
            StoreAccess::Reopen => {
                self.pool.bound_store(&root)?;
            }
        }
        self.retained = Some((root, file, access));
        self.retained_root()?;
        Ok(self)
    }

    pub(super) fn bind_store(&self, journal: &super::journal::Journal) -> Result<()> {
        if let Some((_, _, access)) = &self.retained {
            let root = self.retained_root()?;
            let owner = journal.binding();
            let bytes = journal.retained_bytes()?;
            match access {
                StoreAccess::Enroll => self.pool.bind_store(root, owner, bytes)?,
                StoreAccess::Reopen => ensure!(
                    self.pool.bound_store(root)? == (owner, bytes),
                    "retained store owner or charge differs from journal"
                ),
            }
        }
        Ok(())
    }

    pub(super) fn supervised(&self) -> bool {
        self.retained.is_some()
    }

    pub(super) fn retained_root(&self) -> Result<&Path> {
        let (root, pin, _) = self
            .retained
            .as_ref()
            .context("missing separate retained product store")?;
        let meta = pin.metadata()?;
        ensure!(
            self.pool.retention_identity(root)? == (meta.dev(), meta.ino()),
            "retained store replaced"
        );
        Ok(root)
    }

    pub(super) fn service_unit(mut self, unit: ServiceUnit) -> Result<Self> {
        ensure!(
            unit.volume.0 == self.pool.mount_id(),
            "service volume crosses admission mount"
        );
        ensure!(
            self.service_unit.is_none(),
            "service grant already assigned"
        );
        if let StorageGrant::TrustedCooperative { aggregate, .. } = unit.storage {
            ensure!(
                aggregate == self.pool.disk_budget(),
                "cooperative disk grant differs from ledger"
            );
        }
        self.service_unit = Some(Arc::new(unit));
        Ok(self)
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
        if self.retained.is_some() {
            let store = self.retained_root()?;
            ensure!(
                [
                    &project.root,
                    &project.storage,
                    &project.output,
                    &project.compiler
                ]
                .iter()
                .all(|path| !store.starts_with(path) && !path.starts_with(store)),
                "retained store overlaps project resources"
            );
        }
        if let Some(unit) = &self.service_unit {
            unit.verify_identity(&pin_path(&project.storage)?, &pin_path(&self.profile_root)?)?;
            for path in [&project.root, &project.output, &project.compiler] {
                ensure!(
                    fd_mount_id(&pin_path(path)?)? == unit.volume.0,
                    "service project resources cross the admission mount"
                );
            }
        }
        Ok(())
    }
    /// Bind one operator journal to the exact project, ledger epoch and
    /// configured reservation policy. No caller-supplied path or request
    /// acquires a journal capability.
    pub fn journal_binding(&self, project: &Project) -> Result<super::journal::Binding> {
        self.check(project)?;
        let unit = self.service_unit.as_ref().map(|u| {
            (
                &u.root,
                &u.path,
                format!("{:?}", u.unit),
                [
                    u.limits.cpu_quota_us,
                    u.limits.cpu_period_us,
                    u.limits.memory_bytes,
                    u.limits.swap_bytes,
                    u.limits.tasks,
                ],
                u.storage.allowance(),
                u.volume,
            )
        });
        let project_config = (
            &project.id,
            &project.root,
            project.root_id,
            &project.storage,
            project.storage_id,
            &project.output,
            project.output_id,
            &project.compiler,
            &project.pin,
            project.limits,
            &project.host_limits,
            project.saved.as_ref().map(|pair| &pair.pins),
        );
        let policy_config = (
            self.pool.journal_epoch_bytes()?.to_vec(),
            self.pool.journal_root(),
            &self.cpus,
            self.memory,
            self.disk,
            self.tasks,
            self.enforce,
            &self.profile_root,
            self.profile_identity,
            unit,
        );
        let binding = Sha256::new_with_prefix(b"watt-durable-queue-binding-v1\0")
            .chain_update(serde_json::to_vec(&(project_config, policy_config))?)
            .finalize();
        // Preserve existing quota journals byte for byte. Never import a
        // cooperative receipt using another floor or a different trust mode.
        let binding = match self.service_unit.as_ref().map(|unit| unit.storage) {
            Some(StorageGrant::TrustedCooperative {
                free_floor,
                aggregate,
            }) => Sha256::new_with_prefix(b"watt-trusted-cooperative-storage-v1\0")
                .chain_update(binding)
                .chain_update(free_floor.to_le_bytes())
                .chain_update(aggregate.to_le_bytes())
                .finalize(),
            _ => binding,
        };
        let binding = match self.activation {
            Some(digest) => Sha256::new_with_prefix(b"watt-service-activation-v1\0")
                .chain_update(binding)
                .chain_update(digest)
                .finalize(),
            None => binding,
        };
        // Keep queue-only journals compatible. Product-capable journals
        // also require this exact retained root, even before the first job.
        let Some((path, pin, _)) = &self.retained else {
            return Ok(binding.into());
        };
        let metadata = pin.metadata()?;
        Ok(Sha256::new_with_prefix(b"watt-retained-policy-v1\0")
            .chain_update(binding)
            .chain_update(serde_json::to_vec(&(
                path,
                metadata.dev(),
                metadata.ino(),
                fd_mount_id(pin)?,
            ))?)
            .finalize()
            .into())
    }
    pub(super) fn storage_watch(
        &self,
        work: &Path,
        profiles: &Path,
    ) -> Result<super::generation_supervisor::VolumeWatch> {
        let unit = self
            .service_unit
            .as_ref()
            .context("missing supervised service and storage grant")?;
        unit.verify_paths(work, profiles)?;
        unit.storage.watch(work, profiles, self.disk)
    }

    pub(super) fn check_worker_limits(
        &self,
        prepared: &super::generation_supervisor::Prepared,
        time: std::time::Duration,
    ) -> Result<()> {
        self.check_placement(prepared.limits(), prepared.affinity(), time)
    }

    pub(super) fn check_placement(
        &self,
        limits: super::generation_supervisor::Limits,
        affinity: &str,
        time: std::time::Duration,
    ) -> Result<()> {
        self.require_enforced()?;
        ensure!(
            limits.memory_bytes <= self.memory
                && limits.tasks <= self.tasks
                && limits.runtime <= time
                && u64::from(limits.cpu_percent) <= u64::try_from(self.cpus.len())? * 100,
            "worker exceeds the host reservation"
        );
        let mut allowed = self.cpus.iter().copied();
        for group in affinity.split(',') {
            let (low, high) = group.split_once('-').unwrap_or((group, group));
            let (low, high) = (low.parse::<u32>()?, high.parse::<u32>()?);
            ensure!(
                low <= high && (low..=high).all(|cpu| allowed.next() == Some(cpu)),
                "worker CPU placement differs"
            );
        }
        ensure!(allowed.next().is_none(), "worker CPU placement incomplete");
        Ok(())
    }

    pub(super) fn recovery_profiles(&self, job: &str) -> PathBuf {
        self.profile_root.join(job)
    }

    pub(super) fn confirm_build_claim(
        &self,
        project: &Project,
        job: &str,
        ticket: [u8; 32],
    ) -> Result<()> {
        let claim = self.recovery_claim(project, job)?;
        self.pool.confirm_active(ticket, &claim)?;
        Ok(())
    }

    pub(super) fn recovery_claim(&self, project: &Project, job: &str) -> Result<admission::Claim> {
        self.require_enforced()?;
        self.retained_root()?;
        self.check(project)?;
        self.dispatch_compiler(project)?;
        // The journal binds the dedicated project's pair, including both
        // digests. Never infer the read set from an untrusted ledger entry.
        self.claim(
            project,
            project.saved.is_some(),
            None,
            &project.storage.join(job),
            &self.recovery_profiles(job),
        )
    }

    pub(super) fn disk_bytes(&self) -> u64 {
        self.disk
    }

    pub(super) fn journal_separate(&self, root: &Path) -> Result<()> {
        if self.service_unit.is_some() {
            self.pool.retention_identity(root)?;
        }
        ensure!(
            [self.profile_root.as_path(), self.pool.journal_root()]
                .into_iter()
                .chain(self.retained.as_ref().map(|(root, _, _)| root.as_path()))
                .all(|other| !root.starts_with(other) && !other.starts_with(root)),
            "journal overlaps reservation roots"
        );
        Ok(())
    }

    // Loss reconciliation pins this exact private CLI. A read-only
    // shared executable accepted by the legacy project constructor must
    // never become a supervised reservation we cannot later settle.
    pub(super) fn dispatch_compiler(&self, project: &Project) -> Result<()> {
        if self.retained.is_some() {
            admission::sealed_input(&project.compiler, &project.pin, true)?;
        }
        Ok(())
    }

    fn claim(
        &self,
        project: &Project,
        saved: bool,
        rust: Option<&super::compiler_features::BoundRust>,
        work: &Path,
        profiles: &Path,
    ) -> Result<admission::Claim> {
        let suite = project.root.join(super::snapshot::SUITE);
        let target = project.root.join(super::snapshot::TARGET);
        let mut sealed = vec![(project.compiler.as_path(), project.pin.as_str())];
        if saved {
            let pair = project.saved.as_ref().context("missing saved test grant")?;
            if self.retained.is_some() {
                // Require recovery-compatible permissions before submission.
                // The direct quota adapter retains its read-only contract.
                admission::sealed_input(&suite, &pair.pins[0], false)?;
                admission::sealed_input(&target, &pair.pins[1], false)?;
            }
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
        Ok(admission::Claim::isolated(
            self.cpus.clone(),
            self.memory,
            self.disk,
            &sealed,
            work,
            profiles,
        )?
        .with_tasks(self.tasks)?)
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
        self.dispatch_compiler(project)?;
        if let Some(unit) = &self.service_unit {
            unit.verify_paths(&project.storage, &self.profile_root)?;
        }
        if matches!(
            self.service_unit.as_ref().map(|u| u.storage),
            Some(StorageGrant::TrustedCooperative { .. })
        ) {
            ensure!(
                project.durable.is_some()
                    && self.retained.is_some()
                    && rust.is_none()
                    && saved == project.saved.is_some()
                    && (!saved || self.enforce && project.editor.is_none()),
                "cooperative storage requires a durable supervised build or sealed saved test"
            );
        }
        let profiles = self.profile_root.join(name);
        DirBuilder::new().mode(0o700).create(&profiles)?;
        let mut profile_guard = Scratch(profiles.clone());
        let audit_dir = admission::pin_path(&profiles)?;
        let claim = self.claim(project, saved, rust, &scratch.0, &profiles)?;
        // Metadata/seal checks precede the digest read; the reviewed exact
        // immutable toolchain is also rechecked before and after execution.
        ensure!(
            fs::symlink_metadata(&project.compiler)?.mode() & 0o111 != 0
                && digest(&project.compiler)? == project.pin,
            "sealed compiler identity changed or not executable"
        );
        let ticket = match self.pool.submit(claim.clone()) {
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
            claim,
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
                    service_unit: self.service_unit.clone(),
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
    pub(super) fn bind(&self, work: &Path, profiles: &Path) -> Result<()> {
        if let Some(unit) = &self.limit.service_unit {
            unit.verify_paths(work, profiles)?;
        }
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
    claim: admission::Claim,
    pub(super) resources: Option<Placement>,
    state: State,
    scratch: Scratch,
    pub(super) profiles: PathBuf,
    pub(super) safe: Arc<AtomicBool>,
    launched: bool,
    released: bool,
}
fn remove_empty_profiles(path: &Path, pinned: &File) -> Result<()> {
    let meta = pinned.metadata()?;
    ensure!(
        admission::checked_private_root(path)? == (meta.dev(), meta.ino())
            && fd_mount_id(&pin_path(path)?)? == fd_mount_id(pinned)?,
        "worker profile directory replaced"
    );
    fs::remove_dir(path)?;
    Ok(())
}

impl Reservation {
    fn active_worker(&self) -> Result<&admission::Lease> {
        let State::Active(lease) = &self.state else {
            anyhow::bail!("missing active generation lease")
        };
        ensure!(
            !self.released && !self.safe.load(Ordering::Acquire),
            "unprotected generation lease"
        );
        Ok(lease)
    }

    pub(super) fn check_worker(&self, ticket: [u8; 32]) -> Result<()> {
        self.active_worker()?
            .with_worker(ticket, &self.claim, || Ok(false))?;
        Ok(())
    }

    // Keep ownership of the receipt until both the journal callback and
    // ledger settlement succeed. A failed publication must not expose it.
    pub(super) fn publish_worker(
        &self,
        retired: &super::generation_supervisor::Retired,
        retention: admission::Retention<'_>,
        receipt: super::Receipt,
        publish: impl FnOnce(&super::Receipt) -> std::io::Result<()>,
    ) -> Result<super::Receipt> {
        let ticket = retired.identity().binding.ticket;
        self.active_worker()?
            .with_retention(ticket, &self.claim, Some(retention), || {
                publish(&receipt)?;
                Ok(true)
            })?;
        Ok(receipt)
    }

    // A non-instrumented gate must leave its own empty directory only.
    // Never recursively delete a replaced directory or unexpected raw data.
    pub(super) fn worker_published(&mut self) -> Result<()> {
        let pinned = &self
            .resources
            .as_ref()
            .context("missing profile pin")?
            .audit_dir;
        remove_empty_profiles(&self.profiles, pinned)?;
        self.released = true;
        Ok(())
    }

    pub(super) fn journal_ticket(&self) -> Result<super::journal::Binding> {
        let State::Pending { ticket, .. } = &self.state else {
            anyhow::bail!("expected a pending journal reservation")
        };
        Ok(ticket.journal_digest())
    }
    pub(super) fn never_started(&self) -> bool {
        matches!(self.state, State::Pending { .. })
            && !self.launched
            && self.safe.load(Ordering::Acquire)
    }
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
        let (pool, ticket) = self.pending_ticket()?;
        let lease = pool.try_start_now(ticket, available)?;
        Ok(self.activate(lease))
    }
    pub(super) fn start_recorded(
        &mut self,
        available: &admission::Available,
        record: impl FnOnce() -> std::io::Result<()>,
    ) -> std::io::Result<bool> {
        let (pool, ticket) = self.pending_ticket()?;
        let lease = pool.try_start_with(ticket, available, std::time::Duration::ZERO, record)?;
        Ok(self.activate(lease))
    }
    fn pending_ticket(&self) -> std::io::Result<(&admission::Pool, admission::Ticket)> {
        let State::Pending { pool, ticket } = &self.state else {
            return Err(std::io::Error::other("reservation already started"));
        };
        Ok((pool, *ticket))
    }
    fn activate(&mut self, lease: Option<admission::Lease>) -> bool {
        let Some(lease) = lease else {
            return false;
        };
        self.state = State::Active(lease);
        true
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
