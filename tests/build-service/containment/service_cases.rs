//! Explicit, disposable controller peers. The normal worker always uses the
//! uninstrumented CLI. Never run these roles in an ordinary unit invocation.
use super::*;
use crate::build_jobs::{Identity, RecoveryStop};
use std::io::Write;
use std::os::unix::fs::DirBuilderExt;
use std::sync::atomic::Ordering;
use std::sync::Arc;

pub(super) fn authorize() -> Result<()> {
    opt_in()?;
    let parent = env::var("WATT_BROKER_PARENT")?.parse::<u32>()?;
    let status = fs::read_to_string("/proc/self/status")?;
    let owner = parent.to_string();
    ensure!(
        env::var("WATT_BROKER_SERVICE_CASES")? == "withdraw-loss-recover"
            && parent > 1
            && status
                .lines()
                .any(|row| row.strip_prefix("PPid:").is_some_and(|p| p.trim() == owner)),
        "missing service-case owner"
    );
    Ok(())
}

pub(super) fn claim_unsettled(path: &Path) -> Result<File> {
    let identity = checked_private_root(path)?;
    let dir = File::open(descriptor(&pin_path(path)?))?;
    dir.try_lock()?;
    ensure!(id(&dir.metadata()?) == identity, "unsettled root changed");
    Ok(dir)
}

fn exact(dir: &Path, names: &[&str]) -> Result<()> {
    checked_private_root(dir)?;
    let entries = fs::read_dir(dir)?
        .map(|e| e.map(|e| e.file_name()))
        .collect::<io::Result<BTreeSet<_>>>()?;
    let expected = names
        .iter()
        .copied()
        .map(std::ffi::OsString::from)
        .collect::<BTreeSet<_>>();
    ensure!(
        entries == expected && entries.len() == names.len(),
        "unexpected contents of {}",
        dir.display()
    );
    Ok(())
}

fn save(path: &Path, data: &[u8]) -> Result<()> {
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    f.write_all(data)?;
    f.sync_all()?;
    File::open(path.parent().context("missing evidence parent")?)?.sync_all()?;
    Ok(())
}

fn evidence(path: &Path, mount: u64) -> Result<Vec<u8>> {
    let pin = pin_path(path)?;
    let meta = pin.metadata()?;
    ensure!(
        meta.is_file()
            && meta.nlink() == 1
            && meta.len() <= 1 << 20
            && meta.uid() == fs::metadata("/proc/self")?.uid()
            && fd_mount_id(&pin)? == mount,
        "untrusted case file"
    );
    let bytes = fs::read(descriptor(&pin))?;
    ensure!(
        bytes.len() as u64 == meta.len() && id(&pin_path(path)?.metadata()?) == id(&meta),
        "case file changed"
    );
    Ok(bytes)
}

pub(super) struct Case<'a> {
    pub config: &'a Config,
    pub policy: &'a Policy,
    pub gate: &'a Tool,
    pub worker: &'a Tool,
    pub limits: manager::Limits,
    pub journal: &'a Path,
    pub capacity: journal::Budget,
    pub reference: &'a str,
    pub verify: &'a dyn Fn() -> Result<()>,
    pub budget: &'a Budget,
}

impl Case<'_> {
    fn check(&self) -> Result<()> {
        authorize()?;
        (self.verify)()
    }

    pub(super) fn run(&self, role: &str, mut project: Project) -> Result<()> {
        self.check()?;
        let root = env::current_dir()?;
        let c = self.config;
        ensure!(
            c.scratch == root.join("scratch")
                && c.profiles == root.join("profiles")
                && c.source == root.join("source")
                && self.journal == root.join("journal")
                && self.policy.retained_root()? == root.join("products")
                && self.policy.pool().journal_root() == root.join("ledger")
                && self.gate.path() == self.worker.path()
                && self.gate.digest() == self.worker.digest(),
            "service case must use its own original roots and CLI"
        );
        exact(self.policy.retained_root()?, &[])?;
        let manager = Supervisor::connect(
            manager::Trust::CooperativeUserManager,
            tool("WATT_SYSTEMCTL")?,
            tool("WATT_SYSTEMD_RUN")?,
            Duration::from_secs(6),
        )?;
        let binding = self.policy.journal_binding(&project)?;
        let journal = if role == "withdraw" {
            Journal::initialize(self.journal, binding, self.capacity)?
        } else {
            Journal::open(self.journal, binding, self.capacity)?
        };
        if role == "recover" {
            self.policy.bind_store(&journal)?;
            self.recover(&manager, &project, journal)?;
            let journal = Journal::open(self.journal, binding, self.capacity)?;
            let records = journal.records()?;
            ensure!(
                records.len() == 2
                    && records[0].binding.generation == 1
                    && records[1].binding.generation == 2
                    && matches!(records[0].state, State::WorkerCancelled { .. })
                    && matches!(records[1].state, State::WorkerLost { .. }),
                "terminal history missing"
            );
            let jobs = [records[0].job.clone(), records[1].job.clone()];
            project.attach_durable_queue(self.policy, journal)?;
            project.restore_durable_history(self.policy)?;
            let mut broker = Broker::new(1, 1)?;
            broker.register(project)?;
            let reader = broker.authorize(
                &c.project,
                Grants {
                    read: true,
                    cancel: false,
                    test: false,
                    build: false,
                },
            )?;
            for (id, status, reason) in [
                (&jobs[0], Status::Cancelled, None),
                (&jobs[1], Status::Failed, Some(journal::NO_CAPTURE)),
            ] {
                let (receipt, live) = read_all(&mut broker, &reader, id)?;
                ensure!(
                    receipt.status == status
                        && receipt.exit_code.is_none()
                        && receipt.queued_for.is_none() == (status == Status::Failed)
                        && receipt.error.as_deref() == reason
                        && live.products.is_empty(),
                    "wrong recovery result"
                );
                println!("\nWATT_CASE_RESTORED {}", serde_json::to_string(&receipt)?);
            }
            return self.check();
        }
        let old = journal.records()?;
        ensure!(
            if role == "abandon" {
                old.len() == 1 && matches!(old[0].state, State::WorkerCancelled { .. })
            } else {
                role == "withdraw" && old.is_empty()
            },
            "wrong original history"
        );
        project.attach_durable_queue(self.policy, journal)?;
        project.restore_durable_history(self.policy)?;
        let mut broker = Broker::new(1, 2)?;
        let session = session(&mut broker, c, project)?;
        let entry = Path::new("accept.watt");
        let captured = snapshot::capture(&c.source, entry, c.limits.files, c.limits.input_bytes)?;
        let identity =
            broker.submit_checked(&session, Recipe::Build, entry, self.policy, None, |id| {
                ensure!(
                    id.snapshot == captured.digest && id.entry == captured.entry,
                    "changed job"
                );
                self.check()
            })?;
        ensure!(
            identity.generation == if role == "withdraw" { 1 } else { 2 },
            "wrong generation"
        );
        let job = &identity.job;
        let cancelled = Arc::new(AtomicBool::new(false));
        let mut authorize = |observed: &Identity| {
            ensure!(
                serde_json::to_vec(observed)? == serde_json::to_vec(&identity)?
                    && snapshot::capture(&c.source, entry, c.limits.files, c.limits.input_bytes)?
                        == captured,
                "changed live submission"
            );
            self.check()
        };
        let mut run = SupervisedBuild {
            policy: self.policy,
            supervisor: &manager,
            worker: self.worker,
            gate: self.gate,
            limits: self.limits,
            cancelled: &cancelled,
            check_grant_and_quota: &mut authorize,
        };
        let available = c.admission.host.available(self.budget, &c.scratch)?;
        let result = c.scratch.join(job).join("result.wasm");
        let expected = self.reference;
        let mount = self.policy.pool().mount_id();
        let reference = evidence(&root.join("reference/reference.wasm"), mount)?;
        ensure!(
            format!("{:x}", Sha256::digest(&reference)) == expected,
            "changed reference"
        );
        let finished = AtomicBool::new(false);
        // Only a freshly published module from this submission can trigger
        // withdrawal or loss. The real worker is already past its GO.
        std::thread::scope(|scope| -> Result<()> {
            let watcher = scope.spawn(|| -> Result<()> {
                while !finished.load(Ordering::Acquire) {
                    // fs::write creates the destination before its first write.
                    if result.try_exists()?
                        && fs::symlink_metadata(&result)?.len() >= reference.len() as u64
                    {
                        let bytes = evidence(&result, mount)?;
                        ensure!(bytes == reference, "different post-GO module");
                        let witness =
                            serde_json::to_vec(&(std::process::id(), &identity, expected))?;
                        if role == "abandon" {
                            save(&root.join("owner.json"), &witness)?;
                            // This owner never returns a test verdict. The
                            // parent must wait and retain its separate status.
                            std::process::exit(76);
                        }
                        cancelled.store(true, Ordering::Release);
                        save(&root.join("withdraw-witness.json"), &witness)?;
                        return Ok(());
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
                anyhow::bail!("missed the active module witness")
            });
            let outcome = broker.run_supervised_build(&session, job, &available, &mut run);
            finished.store(true, Ordering::Release);
            let observed = watcher
                .join()
                .map_err(|_| anyhow::anyhow!("module observer failed"))?;
            ensure!(outcome?, "worker did not receive the reservation");
            observed
        })?;
        ensure!(role == "withdraw", "loss owner unexpectedly returned");
        let (receipt, live) = read_all(&mut broker, &session, job)?;
        ensure!(
            receipt.status == Status::Cancelled
                && receipt.exit_code.is_none()
                && receipt.error.is_none()
                && receipt.queued_for.is_some()
                && live.products.is_empty(),
            "wrong active withdrawal"
        );
        drop(broker);
        let reopened = Journal::open(self.journal, binding, self.capacity)?;
        let rows = reopened.records()?;
        let State::WorkerCancelled { leaf, evidence, .. } = &rows[0].state else {
            anyhow::bail!("missing post-dispatch cancellation")
        };
        ensure!(
            rows.len() == 1
                && rows[0].job == *job
                && leaf.binding == rows[0].binding
                && evidence.cancelled
                && evidence.worker.seal.binding == leaf.binding
                && Some(evidence.worker.seal.plan) == leaf.plan
                && !Path::new(&format!("/proc/{}", leaf.main_pid)).try_exists()?
                && !leaf.cgroup.try_exists()?,
            "unverified withdrawal retirement"
        );
        self.policy
            .pool()
            .check_retired(&[leaf.binding.ticket].into_iter().collect())?;
        println!("\nWATT_CASE_CANCELLED {}", serde_json::to_string(leaf)?);
        self.check()
    }

    fn recover(
        &self,
        supervisor: &Supervisor,
        project: &Project,
        mut journal: Journal,
    ) -> Result<()> {
        let root = env::current_dir()?;
        let mount = self.policy.pool().mount_id();
        let rows = journal.records()?;
        ensure!(
            rows.len() == 2 && matches!(rows[0].state, State::WorkerCancelled { .. }),
            "unexpected loss history"
        );
        let (job, binding) = (rows[1].job.clone(), rows[1].binding);
        let (worker, observed) = journal.bound_worker(&job, binding)?;
        let leaf = observed.clone();
        let expected = worker.identity.clone();
        let owner = env::var("WATT_BROKER_LOSS_PID")?.parse::<u32>()?;
        ensure!(
            owner != std::process::id()
                && owner > 1
                && !Path::new(&format!("/proc/{owner}")).try_exists()?,
            "lost owner still present"
        );
        let approval = evidence(&root.join("owner.json"), mount)?;
        let work = self.config.scratch.join(&job);
        let raw = self.config.profiles.join(&job);
        exact(&self.config.scratch, &[&job])?;
        exact(&self.config.profiles, &[&job])?;
        exact(&raw, &[])?;
        let roots = (checked_private_root(&work)?, checked_private_root(&raw)?);
        self.policy
            .confirm_build_claim(project, &job, binding.ticket)?;
        let charged = evidence(&root.join("ledger/ledger"), mount)?;
        let bound = evidence(&self.journal.join("journal"), mount)?;
        let mut approvals = 0;
        let mut authorize = |identity: &Identity| -> Result<()> {
            self.check()?;
            ensure!(
                serde_json::to_vec(identity)? == expected
                    && serde_json::to_vec(&(owner, identity, self.reference))? == approval
                    && evidence(&root.join("owner.json"), mount)? == approval,
                "different loss owner"
            );
            approvals += 1;
            Ok(())
        };
        let retired = project.retire_bound_build(
            &mut journal,
            &job,
            binding,
            &mut RecoveryStop {
                policy: self.policy,
                supervisor,
                gate: self.gate,
                worker: self.worker,
                limits: self.limits,
                authorize_retirement: &mut authorize,
            },
        )?;
        ensure!(
            approvals == 2
                && retired.identity() == &leaf
                && !leaf.cgroup.try_exists()?
                && !Path::new(&format!("/proc/{}", leaf.main_pid)).try_exists()?,
            "unconfirmed generation retirement"
        );
        let stop = journal.stopped_worker(&job, &retired)?;
        ensure!(
            !stop.cancelled && stop.captured.is_none(),
            "unexpected terminal capture"
        );
        self.policy
            .confirm_build_claim(project, &job, binding.ticket)?;
        ensure!(
            evidence(&root.join("ledger/ledger"), mount)? == charged,
            "stop changed reservation"
        );
        let stopped = evidence(&self.journal.join("journal"), mount)?;
        let archive = root.join("loss-archive");
        // Reserve headroom for the private evidence separately from the workload.
        let volume = rustix::fs::fstatvfs(File::open(&root)?)?;
        let floor = self
            .config
            .admission
            .host
            .service_unit
            .as_ref()
            .and_then(|u| u.free_floor_bytes)
            .context("missing cooperative floor")?;
        let needed = floor
            .checked_add(self.budget.disk)
            .and_then(|n| n.checked_add(8 << 20))
            .context("archive headroom overflow")?;
        ensure!(
            volume
                .f_bavail
                .checked_mul(volume.f_frsize)
                .is_some_and(|n| n >= needed),
            "missing separate archive headroom"
        );
        fs::DirBuilder::new().mode(0o700).create(&archive)?;
        let archive_id = checked_private_root(&archive)?;
        let input_id = checked_private_root(&work.join("input"))?;
        let data = [
            ("bound.journal", bound),
            ("stopped.journal", stopped),
            ("charged.ledger", charged),
            ("owner.json", approval),
        ];
        for (name, bytes) in &data {
            save(&archive.join(name), bytes)?;
        }
        self.check()?;
        exact(&work, &["input", "result.wasm"])?;
        exact(&work.join("input"), &["accept.watt"])?;
        exact(&raw, &[])?;
        let source = evidence(&work.join("input/accept.watt"), mount)?;
        let module = evidence(&work.join("result.wasm"), mount)?;
        ensure!(
            source == evidence(&self.config.source.join("accept.watt"), mount)?
                && format!("{:x}", Sha256::digest(&module)) == self.reference,
            "unverified worker files"
        );
        let digest = |bytes: &[u8]| format!("{:x}", Sha256::digest(bytes));
        let manifest = serde_json::to_vec(&serde_json::json!({
            "job":job, "leaf":leaf, "roots":roots, "archive":archive_id, "input":input_id,
            "records":data.each_ref().map(|(name, bytes)| (name, digest(bytes))),
            "accept.watt":digest(&source), "result.wasm":digest(&module)
        }))?;
        ensure!(
            (checked_private_root(&work)?, checked_private_root(&raw)?) == roots,
            "work roots changed"
        );
        // Retain the exact source and module in the private evidence
        // directory. The two empty admission roots must keep their inodes.
        for name in ["input", "result.wasm"] {
            fs::rename(work.join(name), archive.join(name))?;
        }
        for path in [
            archive.join("input/accept.watt"),
            archive.join("result.wasm"),
            archive.join("input"),
            work.clone(),
            archive.clone(),
            root.clone(),
        ] {
            File::open(path)?.sync_all()?;
        }
        save(&archive.join("manifest.json"), &manifest)?;
        let seal: [u8; 32] = Sha256::digest(&manifest).into();
        let check = |identity: &Identity| -> Result<[u8; 32]> {
            self.check()?;
            ensure!(
                serde_json::to_vec(identity)? == expected
                    && checked_private_root(&archive)? == archive_id
                    && checked_private_root(&archive.join("input"))? == input_id
                    && (checked_private_root(&work)?, checked_private_root(&raw)?) == roots,
                "changed recovery identity"
            );
            exact(&work, &[])?;
            exact(&raw, &[])?;
            exact(
                &archive,
                &[
                    "input",
                    "result.wasm",
                    "manifest.json",
                    "owner.json",
                    "bound.journal",
                    "stopped.journal",
                    "charged.ledger",
                ],
            )?;
            exact(&archive.join("input"), &["accept.watt"])?;
            for (name, bytes) in &data {
                ensure!(
                    &evidence(&archive.join(name), mount)? == bytes,
                    "loss record changed"
                );
            }
            ensure!(
                evidence(&archive.join("input/accept.watt"), mount)? == source
                    && evidence(&archive.join("result.wasm"), mount)? == module
                    && evidence(&archive.join("manifest.json"), mount)? == manifest,
                "archive changed"
            );
            Ok(seal)
        };
        let denied = project
            .settle_retired_build(
                &mut journal,
                &job,
                &retired,
                self.policy,
                seal,
                |identity| {
                    let mut wrong = check(identity)?;
                    wrong[0] ^= 1;
                    Ok(wrong)
                },
            )
            .err()
            .context("unexpected release with wrong archive")?;
        ensure!(
            denied.to_string() == "recovery archive differs",
            "wrong archive denial: {denied}"
        );
        self.policy
            .confirm_build_claim(project, &job, binding.ticket)?;
        let mut grants = 0;
        let result = project.settle_retired_build(
            &mut journal,
            &job,
            &retired,
            self.policy,
            seal,
            |identity| {
                grants += 1;
                check(identity)
            },
        )?;
        ensure!(
            grants == 2
                && result.status == Status::Failed
                && result.exit_code.is_none()
                && result.queued_for.is_none()
                && result.error.as_deref() == Some(journal::NO_CAPTURE),
            "unexpected loss receipt"
        );
        ensure!(
            project
                .settle_retired_build(&mut journal, &job, &retired, self.policy, seal, check)
                .is_err(),
            "loss replay accepted"
        );
        self.policy
            .pool()
            .check_retired(&[binding.ticket].into_iter().collect())?;
        let State::WorkerLost {
            leaf: saved,
            archive: hash,
            ..
        } = &journal.record(&job, binding)?.state
        else {
            anyhow::bail!("no durable loss terminal")
        };
        ensure!(
            saved.as_ref() == &leaf && *hash == seal,
            "wrong generation or archive"
        );
        ensure!(
            (checked_private_root(&work)?, checked_private_root(&raw)?) == roots,
            "changed cleanup roots"
        );
        fs::remove_dir(&work)?;
        fs::remove_dir(&raw)?;
        println!(
            "\nWATT_CASE_RECOVERED {}",
            serde_json::json!({
                "owner":owner,"reader":std::process::id(),"leaf":leaf,
                "archive":digest(&manifest),"approvals":approvals,"grants":grants
            })
        );
        self.check()
    }
}
