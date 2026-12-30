//! Operator-registered compiler feature selection. No command execution.
//!
//! The trusted operator registers these typed profiles; a client selects only
//! the name/version. Runtime inventories and result receipts must come from
//! independently authenticated, sealed adapter objects, not from the client.
use super::profile_manifest as coverage;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Phase {
    Rust,
    Watt,
    Wattle,
    Studio,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Case {
    pub phase: Phase,
    pub target: String,
    pub name: String,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum ArtifactKind {
    Report,
    Module,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct ArtifactId {
    pub phase: Phase,
    pub kind: ArtifactKind,
    pub name: String,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct ProfileId {
    pub name: String,
    pub version: u32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Profile {
    pub id: ProfileId,
    pub cases: Vec<Case>,
    pub artifacts: Vec<ArtifactId>,
}

/// Digests are supplied by the existing snapshot/build/adapter verifier.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Identity {
    pub snapshot: [u8; 32],
    pub build: [u8; 32],
    pub toolchain: [u8; 32],
    pub adapter: [u8; 32],
}

#[derive(Debug, Eq, PartialEq)]
pub enum Error {
    InvalidProfile,
    DuplicateProfile,
    UnknownProfile,
    InvalidCase,
    DuplicateCase,
    InvalidArtifact,
    DuplicateArtifact,
    MissingReport,
    IdentityMismatch,
    MissingCase,
    UnexpectedCase,
    FailedCase,
    MissingArtifact,
    UnexpectedArtifact,
    UnsupportedPhase,
    MissingTarget,
    UnexpectedTarget,
    DuplicateTarget,
}

fn token(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
}

fn rust_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && (value.as_bytes()[0].is_ascii_alphabetic() || value.as_bytes()[0] == b'_')
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

fn label(value: &str) -> bool {
    !value.is_empty() && value.len() <= 512 && !value.chars().any(char::is_control)
}

// Adapter IDs are not filesystem paths or command arguments. Native target
// and case names are Cargo/libtest identifiers. WATT/WATTLE and Studio may
// use a relative fixture identifier, never traversal or an absolute path.
fn target(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 256
        && value.split('/').all(|part| {
            !part.is_empty()
                && !part.starts_with('.')
                && part
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.'))
        })
}

fn case_valid(case: &Case) -> bool {
    if case.phase == Phase::Rust {
        token(&case.target) && label(&case.name) && case.name.split("::").all(rust_name)
    } else {
        target(&case.target) && label(&case.name)
    }
}

fn artifact_valid(artifact: &ArtifactId) -> bool {
    // Logical artifact ID only. The existing artifact service owns all paths.
    token(&artifact.name)
}

fn exact_set<T: Ord + Clone>(items: &[T], duplicate: Error) -> Result<BTreeSet<T>, Error> {
    let set = items.iter().cloned().collect::<BTreeSet<_>>();
    if set.len() != items.len() {
        return Err(duplicate);
    }
    Ok(set)
}

#[derive(Debug)]
pub struct Registry {
    project: String,
    candidate: Identity,
    profiles: BTreeMap<ProfileId, Profile>,
}

impl Registry {
    /// Call only from the trusted operator's registration path.
    pub fn new(
        project: String,
        candidate: Identity,
        profiles: Vec<Profile>,
    ) -> Result<Self, Error> {
        if project.is_empty() || project.chars().any(char::is_control) || profiles.is_empty() {
            return Err(Error::InvalidProfile);
        }
        let mut registry = BTreeMap::new();
        for mut profile in profiles {
            if !token(&profile.id.name) || profile.id.version == 0 || profile.cases.is_empty() {
                return Err(Error::InvalidProfile);
            }
            if !profile.cases.iter().all(case_valid) {
                return Err(Error::InvalidCase);
            }
            if !profile.artifacts.iter().all(artifact_valid) {
                return Err(Error::InvalidArtifact);
            }
            let cases = exact_set(&profile.cases, Error::DuplicateCase)?;
            let artifacts = exact_set(&profile.artifacts, Error::DuplicateArtifact)?;
            let phases = cases.iter().map(|case| case.phase).collect::<BTreeSet<_>>();
            if artifacts.iter().any(|id| !phases.contains(&id.phase)) {
                return Err(Error::UnexpectedArtifact);
            }
            if phases.iter().any(|phase| {
                !artifacts
                    .iter()
                    .any(|a| a.phase == *phase && a.kind == ArtifactKind::Report)
            }) {
                return Err(Error::MissingReport);
            }
            profile.cases = cases.into_iter().collect();
            profile.artifacts = artifacts.into_iter().collect();
            if registry.insert(profile.id.clone(), profile).is_some() {
                return Err(Error::DuplicateProfile);
            }
        }
        Ok(Self {
            project,
            candidate,
            profiles: registry,
        })
    }

    pub fn project(&self) -> &str {
        &self.project
    }

    // Field order and string encoding are part of the v1 snapshot digest.
    fn write_rust_snapshot(
        &self,
        out: &mut dyn Write,
        entry: &str,
        artifact: &RustArtifact,
        pins: [&str; 2],
        profile: &Profile,
    ) -> serde_json::Result<()> {
        serde_json::to_writer(
            out,
            &(
                entry,
                &artifact.target,
                &artifact.inventory,
                &self.project,
                pins[0],
                pins[1],
                self.candidate.toolchain,
                self.candidate.adapter,
                profile
                    .cases
                    .iter()
                    .map(|case| &case.name)
                    .collect::<Vec<_>>(),
            ),
        )
    }

    /// Select against the actual independently verified runtime inventory.
    /// Unrelated available cases are allowed; zero/missing selected cases are not.
    pub fn select(
        &self,
        id: &ProfileId,
        expected: &Identity,
        inventory_identity: &Identity,
        inventory: &[Case],
        job: [u8; 32],
    ) -> Result<Selection, Error> {
        let profile = self.profiles.get(id).ok_or(Error::UnknownProfile)?;
        if expected != &self.candidate || expected != inventory_identity {
            return Err(Error::IdentityMismatch);
        }
        if !inventory.iter().all(case_valid) {
            return Err(Error::InvalidCase);
        }
        let available = exact_set(inventory, Error::DuplicateCase)?;
        if profile.cases.iter().any(|case| !available.contains(case)) {
            return Err(Error::MissingCase);
        }
        Ok(Selection {
            profile: profile.clone(),
            identity: expected.clone(),
            project: self.project.clone(),
            job,
        })
    }
}

#[derive(Debug)]
pub struct Selection {
    profile: Profile,
    identity: Identity,
    project: String,
    job: [u8; 32],
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CaseResult {
    pub case: Case,
    pub status: CaseStatus,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CaseStatus {
    Passed,
    Failed,
    Cancelled,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ArtifactResult {
    pub id: ArtifactId,
    pub bytes: u64,
    pub sha256: [u8; 32],
}

/// Operator-verified Cargo/libtest object, never a path or client command.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RustArtifact {
    pub target: String,
    pub sha256: [u8; 32],
    pub inventory: Vec<String>,
}

/// The executor resolves the immutable artifact by digest in its trusted
/// object store, checks the bytes, and supplies the usual sealed Cargo runtime
/// environment. It must reserve resources and isolate/reap all descendants.
/// No path, environment or shell words originate from a request.
#[derive(Debug, Eq, PartialEq)]
pub struct RustInvocation {
    target: String,
    artifact_sha256: [u8; 32],
    cases: Vec<String>,
}

impl RustInvocation {
    pub fn target(&self) -> &str {
        &self.target
    }
    pub fn artifact_sha256(&self) -> &[u8; 32] {
        &self.artifact_sha256
    }
    pub fn cases(&self) -> &[String] {
        &self.cases
    }
    pub fn arguments(&self) -> Vec<String> {
        let mut result = ["--show-output", "--format", "pretty", "--exact"]
            .map(str::to_owned)
            .to_vec();
        result.extend(self.cases.iter().cloned());
        result.extend(["--test-threads=1", "--color", "never"].map(str::to_owned));
        result
    }

    /// Verify the complete, separately captured pretty listing of the same
    /// sealed executable. Listing does not distinguish ignored tests.
    pub fn verify_inventory(&self, stdout: &[u8], expected: &[String]) -> io::Result<()> {
        let inventory = rust_test_names(expected)?;
        let selected = rust_test_names(&self.cases)?;
        if !selected.is_subset(&inventory) {
            return Err(invalid("selected Rust test absent from inventory"));
        }
        let mut listing = Vec::new();
        for name in &inventory {
            writeln!(listing, "{name}: test")?;
        }
        writeln!(listing, "\n{}, 0 benchmarks", pretty_count(inventory.len()))?;
        if stdout != listing {
            return Err(invalid("Rust test inventory mismatch"));
        }
        Ok(())
    }

    /// Check only a successful, reaped run of trusted quiet leaf tests.
    /// Use the verified listing count, never one inferred from the result.
    /// Pretty libtest sorts names. Its first successes block must be empty:
    /// captured test output can itself contain a convincing terminal banner.
    pub fn verify_passed(&self, stdout: &[u8], total: usize) -> io::Result<Vec<CaseResult>> {
        let names = rust_test_names(&self.cases)?;
        let count = names.len();
        let filtered = total
            .checked_sub(count)
            .ok_or_else(|| invalid("invalid Rust test count"))?;
        let mut prefix = Vec::new();
        writeln!(prefix, "\nrunning {}", pretty_count(count))?;
        for name in &names {
            writeln!(prefix, "test {name} ... ok")?;
        }
        writeln!(prefix, "\nsuccesses:\n\nsuccesses:")?;
        for name in &names {
            writeln!(prefix, "    {name}")?;
        }
        write!(prefix, "\ntest result: ok. {count} passed; 0 failed; 0 ignored; 0 measured; {filtered} filtered out; finished in ")?;
        if !stdout
            .strip_prefix(prefix.as_slice())
            .is_some_and(pretty_elapsed)
        {
            return Err(invalid("Rust test result mismatch"));
        }
        Ok(names
            .into_iter()
            .map(|name| CaseResult {
                case: Case {
                    phase: Phase::Rust,
                    target: self.target.clone(),
                    name: name.into(),
                },
                status: CaseStatus::Passed,
            })
            .collect())
    }
}

fn rust_test_names(names: &[String]) -> io::Result<BTreeSet<&str>> {
    let mut set = BTreeSet::new();
    for name in names {
        if !label(name) || !name.split("::").all(rust_name) || !set.insert(name.as_str()) {
            return Err(invalid("invalid or duplicate Rust test name"));
        }
    }
    if set.is_empty() {
        return Err(invalid("empty Rust test selection"));
    }
    Ok(set)
}

fn pretty_count(n: usize) -> String {
    format!("{n} test{}", if n == 1 { "" } else { "s" })
}

// The sole variable field is libtest's unsigned seconds with two decimals.
fn pretty_elapsed(tail: &[u8]) -> bool {
    let Some((whole, fraction)) = std::str::from_utf8(tail)
        .ok()
        .and_then(|text| text.strip_suffix("s\n\n"))
        .and_then(|text| text.split_once('.'))
    else {
        return false;
    };
    whole.parse::<u64>().is_ok_and(|n| n.to_string() == whole)
        && fraction.len() == 2
        && fraction.bytes().all(|b| b.is_ascii_digit())
}

impl Selection {
    pub fn profile(&self) -> &Profile {
        &self.profile
    }
    pub fn project(&self) -> &str {
        &self.project
    }
    pub fn identity(&self) -> &Identity {
        &self.identity
    }

    /// Prepare a fixed Rust-only feature dispatch from the exact trusted build
    /// inventory. Mixed-phase profiles fail closed until their adapters exist;
    /// the Rust subset is never silently accepted as the complete feature.
    /// This constructs plans, not a process or a passing result.
    pub fn rust_dispatch(
        &self,
        verified_identity: &Identity,
        artifacts: &[RustArtifact],
    ) -> Result<Vec<RustInvocation>, Error> {
        if verified_identity != &self.identity {
            return Err(Error::IdentityMismatch);
        }
        if self
            .profile
            .cases
            .iter()
            .any(|case| case.phase != Phase::Rust)
        {
            return Err(Error::UnsupportedPhase);
        }
        let mut needed = BTreeMap::<String, Vec<String>>::new();
        for case in &self.profile.cases {
            needed
                .entry(case.target.clone())
                .or_default()
                .push(case.name.clone());
        }
        let mut objects = BTreeMap::new();
        for artifact in artifacts {
            if !token(&artifact.target)
                || artifact
                    .inventory
                    .iter()
                    .any(|name| !label(name) || !name.split("::").all(rust_name))
            {
                return Err(Error::InvalidCase);
            }
            let available = exact_set(&artifact.inventory, Error::DuplicateCase)?;
            if objects
                .insert(artifact.target.clone(), (artifact.sha256, available))
                .is_some()
            {
                return Err(Error::DuplicateTarget);
            }
        }
        if objects.keys().any(|target| !needed.contains_key(target)) {
            return Err(Error::UnexpectedTarget);
        }
        let mut result = Vec::new();
        for (target, cases) in needed {
            let (artifact_sha256, available) =
                objects.remove(&target).ok_or(Error::MissingTarget)?;
            if cases.iter().any(|name| !available.contains(name)) {
                return Err(Error::MissingCase);
            }
            result.push(RustInvocation {
                target,
                artifact_sha256,
                cases,
            });
        }
        Ok(result)
    }

    // The local worker can run exactly one target, even though a
    // registered compiler feature may select several Cargo objects.
    fn single_rust_dispatch(
        &self,
        candidate: &Identity,
        artifacts: &[RustArtifact],
    ) -> io::Result<RustInvocation> {
        let [invocation]: [RustInvocation; 1] = self
            .rust_dispatch(candidate, artifacts)
            .map_err(|_| invalid("compiler feature object mismatch"))?
            .try_into()
            .map_err(|_| invalid("expected one Rust target"))?;
        Ok(invocation)
    }

    /// Verify the selected feature's *complete* result, not a full coverage gate.
    /// The caller verifies actual artifact bytes/digests and receipt provenance.
    pub fn verify_result(
        &self,
        project: &str,
        id: &ProfileId,
        identity: &Identity,
        job: &[u8; 32],
        results: &[CaseResult],
        artifacts: &[ArtifactResult],
    ) -> Result<(), Error> {
        if project != self.project
            || id != &self.profile.id
            || identity != &self.identity
            || job != &self.job
        {
            return Err(Error::IdentityMismatch);
        }
        let actual = exact_set(
            &results.iter().map(|r| r.case.clone()).collect::<Vec<_>>(),
            Error::DuplicateCase,
        )?;
        let expected = self.profile.cases.iter().cloned().collect::<BTreeSet<_>>();
        if !actual.is_subset(&expected) {
            return Err(Error::UnexpectedCase);
        }
        if actual != expected {
            return Err(Error::MissingCase);
        }
        if results.iter().any(|r| r.status != CaseStatus::Passed) {
            return Err(Error::FailedCase);
        }
        let actual = exact_set(
            &artifacts.iter().map(|a| a.id.clone()).collect::<Vec<_>>(),
            Error::DuplicateArtifact,
        )?;
        let expected = self
            .profile
            .artifacts
            .iter()
            .cloned()
            .collect::<BTreeSet<_>>();
        if !actual.is_subset(&expected) {
            return Err(Error::UnexpectedArtifact);
        }
        if actual != expected {
            return Err(Error::MissingArtifact);
        }
        if artifacts.iter().any(|a| a.bytes == 0) {
            return Err(Error::InvalidArtifact);
        }
        Ok(())
    }
}

// The operator owns the immutable source/build manifest, compiler and
// executable. Only reviewed, quiet, self-contained leaf tests are eligible.
// Neither registration nor process launch is part of the client protocol.
pub fn rust_adapter_id() -> [u8; 32] {
    Sha256::digest(b"watt-rust-libtest-pretty-leaf-v1").into()
}

/// Separate operator pin: the build manifest must attest the exact
/// instrumented object, rustc and LLVM settings. No client can opt in.
pub fn rust_llvm_adapter_id() -> [u8; 32] {
    Sha256::digest(b"watt-rust-libtest-pretty-leaf-llvm-v1").into()
}

struct SealedInput {
    path: std::path::PathBuf,
    pin: String,
    executable: bool,
    fd: std::fs::File,
}

impl SealedInput {
    fn new(path: std::path::PathBuf, sha: [u8; 32], executable: bool) -> anyhow::Result<Self> {
        let pin = format!("{:x}", sha2::digest::Output::<Sha256>::from(sha));
        let fd = super::admission::sealed_input(&path, &pin, executable)?;
        let input = Self {
            path,
            pin,
            executable,
            fd,
        };
        input.verify(&|| Ok(()))?;
        Ok(input)
    }

    fn check(&self) -> io::Result<()> {
        use std::os::unix::fs::MetadataExt;
        let current =
            super::admission::sealed_input(&self.path, &self.pin, self.executable)?.metadata()?;
        let original = self.fd.metadata()?;
        if original.nlink() != 1
            || (original.dev(), original.ino()) != (current.dev(), current.ino())
        {
            return Err(invalid("sealed compiler input changed"));
        }
        Ok(())
    }

    fn verify(&self, check: &impl Fn() -> anyhow::Result<()>) -> anyhow::Result<()> {
        use std::io::Read;
        use std::os::fd::AsRawFd;
        check()?;
        self.check()?;
        let mut file = std::fs::File::open(format!("/proc/self/fd/{}", self.fd.as_raw_fd()))?;
        let mut sha = Sha256::new();
        // Keep the entire hash within the operator's cancellation and time
        // budget even for a large debug test executable.
        let mut buffer = [0u8; 65536];
        loop {
            check()?;
            let n = file.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            sha.update(&buffer[..n]);
        }
        check()?;
        anyhow::ensure!(
            file.metadata()?.len() > 0 && format!("{:x}", sha.finalize()) == self.pin,
            "compiler input digest mismatch"
        );
        Ok(self.check()?)
    }

    fn claim(&self) -> (&std::path::Path, &str) {
        (&self.path, &self.pin)
    }
}

pub(super) struct RustTarget {
    registry: std::sync::Arc<Registry>,
    artifact: RustArtifact,
    executable: SealedInput,
    manifest: SealedInput,
}

pub(super) struct BoundRust {
    target: std::sync::Arc<RustTarget>,
    selection: Selection,
    invocation: RustInvocation,
    job: [u8; 32],
    pub(super) ticket: Option<coverage::Pin>,
}

fn rust_stdout() -> ArtifactId {
    ArtifactId {
        phase: Phase::Rust,
        kind: ArtifactKind::Report,
        name: "stdout".into(),
    }
}

fn rust_manifest() -> ArtifactId {
    ArtifactId {
        name: "profile-manifest".into(),
        ..rust_stdout()
    }
}

impl RustTarget {
    pub(super) fn register(
        project: &super::Project,
        registry: std::sync::Arc<Registry>,
        artifact: RustArtifact,
        path: std::path::PathBuf,
    ) -> anyhow::Result<Self> {
        let pinned = &registry.candidate;
        if !project.reserved_compiler
            || project.id != registry.project
            || project.pin
                != format!(
                    "{:x}",
                    sha2::digest::Output::<Sha256>::from(pinned.toolchain)
                )
            || (pinned.adapter != rust_adapter_id() && pinned.adapter != rust_llvm_adapter_id())
            || pinned.build != artifact.sha256
            || !token(&artifact.target)
            || [&project.storage, &project.output]
                .iter()
                .any(|dir| path.starts_with(dir))
        {
            anyhow::bail!("compiler project or build identity mismatch");
        }
        rust_test_names(&artifact.inventory)?;
        let executable = SealedInput::new(path, pinned.build, true)?;
        let manifest = SealedInput::new(
            project.root.join("compiler.snapshot"),
            pinned.snapshot,
            false,
        )?;
        Ok(Self {
            registry,
            artifact,
            executable,
            manifest,
        })
    }

    // One opaque snapshot binds the independently authenticated manifest,
    // target, adapter version, CLI, inventory and the entire requested subset.
    // None of these are source names understood by WATT or the SSH protocol.
    pub(super) fn snapshot(&self, id: &ProfileId) -> io::Result<super::snapshot::Snapshot> {
        self.executable.check()?;
        self.manifest.check()?;
        let profile = self
            .registry
            .profiles
            .get(id)
            .ok_or_else(|| invalid("unknown compiler feature"))?;
        let (prefix, reports) = if self.registry.candidate.adapter == rust_llvm_adapter_id() {
            ("rust-llvm", vec![rust_manifest(), rust_stdout()])
        } else {
            ("rust", vec![rust_stdout()])
        };
        if profile.artifacts != reports
            || !profile
                .cases
                .iter()
                .all(|case| case.phase == Phase::Rust && case.target == self.artifact.target)
        {
            return Err(invalid(
                "expected a single Rust target and its exact adapter reports",
            ));
        }
        let entry = format!("{prefix}:{}@{}", id.name, id.version);
        let mut h = Sha256::new_with_prefix(b"watt-rust-feature-snapshot-v1\0");
        let pins = [self.executable.pin.as_str(), self.manifest.pin.as_str()];
        let mut bytes = Vec::new();
        self.registry
            .write_rust_snapshot(&mut bytes, &entry, &self.artifact, pins, profile)?;
        h.update(bytes);
        Ok(super::snapshot::Snapshot {
            entry,
            files: BTreeMap::new(),
            digest: format!("{:x}", h.finalize()),
        })
    }

    pub(super) fn bind(
        self: &std::sync::Arc<Self>,
        id: &ProfileId,
        identity: &super::Identity,
    ) -> io::Result<BoundRust> {
        let job = Sha256::digest(serde_json::to_vec(identity)?).into();
        let candidate = &self.registry.candidate;
        let inventory = self
            .artifact
            .inventory
            .iter()
            .map(|name| Case {
                phase: Phase::Rust,
                name: name.clone(),
                target: self.artifact.target.clone(),
            })
            .collect::<Vec<_>>();
        let selection = self
            .registry
            .select(id, candidate, candidate, &inventory, job)
            .map_err(|_| invalid("unavailable compiler feature cases"))?;
        let invocation =
            selection.single_rust_dispatch(candidate, std::slice::from_ref(&self.artifact))?;
        Ok(BoundRust {
            target: self.clone(),
            selection,
            invocation,
            job,
            ticket: None,
        })
    }
}

impl BoundRust {
    pub(super) fn path(&self) -> &std::path::Path {
        &self.target.executable.path
    }
    pub(super) fn invocation(&self) -> &RustInvocation {
        &self.invocation
    }
    pub(super) fn inventory(&self) -> &[String] {
        &self.target.artifact.inventory
    }
    pub(super) fn claims(&self) -> [(&std::path::Path, &str); 2] {
        [self.target.manifest.claim(), self.target.executable.claim()]
    }
    pub(super) fn verify_file(&self, check: impl Fn() -> anyhow::Result<()>) -> anyhow::Result<()> {
        self.target.manifest.verify(&check)?;
        self.target.executable.verify(&check)
    }

    pub(super) fn profiles(
        &self,
        identity: &super::Identity,
        root: &std::path::Path,
        placement: &super::reserved::Placement,
    ) -> io::Result<Option<RustProfiles>> {
        let pins = self.selection.identity();
        if pins.adapter != rust_llvm_adapter_id() {
            return Ok(None);
        }
        let ticket = self
            .ticket
            .ok_or_else(|| invalid("missing Rust admission ticket"))?;
        if self.job != <coverage::Pin>::from(Sha256::digest(serde_json::to_vec(identity)?)) {
            return Err(invalid("Rust worker submission changed"));
        }
        // The ticket commits to the fresh ledger epoch and gate. Bind its
        // admitted output directory and limits too, before either launch.
        use std::os::unix::fs::MetadataExt;
        let directory = coverage::ProfileDirectory::for_worker(root, &placement.audit_dir)?;
        let meta = placement.audit_dir.metadata()?;
        let limit = &placement.limit;
        let worker = Sha256::new_with_prefix(b"watt-rust-worker-v1\0")
            .chain_update(ticket)
            .chain_update(serde_json::to_vec(&(
                meta.dev(),
                meta.ino(),
                limit.memory,
                limit.disk,
                limit.tasks,
            ))?)
            .finalize()
            .into();
        let job = coverage::Job {
            project: identity.project.clone(),
            job: identity.job.clone(),
            generation: identity.generation,
            submission: self.job,
            worker,
            snapshot: pins.snapshot,
            build: pins.build,
            toolchain: pins.toolchain,
            adapter: pins.adapter,
            instrumentation: Sha256::new_with_prefix(b"watt-rust-instrument-coverage-v1\0")
                .chain_update(pins.snapshot)
                .chain_update(pins.build)
                .finalize()
                .into(),
        };
        let cases: Vec<_> = self
            .selection
            .profile()
            .cases
            .iter()
            .map(coverage_case)
            .collect();
        let producer = |role: coverage::Role, cases| -> io::Result<coverage::Producer> {
            let process: coverage::Pin = Sha256::new_with_prefix(b"watt-rust-leaf-process-v1\0")
                .chain_update(serde_json::to_vec(&(&job, role))?)
                .finalize()
                .into();
            Ok(coverage::Producer {
                id: Sha256::new_with_prefix(b"watt-rust-leaf-slot-v1\0")
                    .chain_update(process)
                    .finalize()
                    .into(),
                process,
                object: *self.invocation.artifact_sha256(),
                role,
                format: coverage::Format::LlvmRaw,
                expected_exit: 0,
                cases,
            })
        };
        let listing = producer(coverage::Role::Discovery, vec![])?;
        let execution = producer(coverage::Role::Execution, cases.clone())?;
        let expected = coverage::Expected::new(
            job,
            &cases,
            vec![listing.clone(), execution.clone()],
            limit.disk,
        )?;
        Ok(Some(RustProfiles {
            directory,
            expected,
            listing,
            execution,
            observed: Vec::new(),
        }))
    }

    pub(super) fn verify_result(
        &self,
        cases: &[CaseResult],
        stdout: &[u8],
        manifest: Option<&[u8]>,
    ) -> io::Result<()> {
        let report = |id, bytes: &[u8]| ArtifactResult {
            id,
            bytes: bytes.len() as u64,
            sha256: Sha256::digest(bytes).into(),
        };
        let mut artifacts = vec![report(rust_stdout(), stdout)];
        if let Some(bytes) = manifest {
            artifacts.push(report(rust_manifest(), bytes));
        }
        self.selection
            .verify_result(
                self.target.registry.project(),
                &self.selection.profile.id,
                &self.target.registry.candidate,
                &self.job,
                cases,
                &artifacts,
            )
            .map_err(|_| invalid("compiler feature result mismatch"))
    }
}

fn coverage_result(result: &CaseResult) -> coverage::CaseResult {
    coverage::CaseResult {
        case: coverage_case(&result.case),
        outcome: match result.status {
            CaseStatus::Passed => coverage::Outcome::Passed,
            CaseStatus::Failed => coverage::Outcome::Failed,
            CaseStatus::Cancelled => coverage::Outcome::Cancelled,
        },
    }
}

fn coverage_case(case: &Case) -> coverage::Case {
    coverage::Case {
        phase: coverage::Phase::Rust,
        target: case.target.clone(),
        name: case.name.clone(),
    }
}

/// Exactly two direct children of the reviewed quiet leaf adapter. Neither
/// user input nor the observed directory can extend this roster.
pub(super) struct RustProfiles {
    directory: coverage::ProfileDirectory,
    expected: coverage::Expected,
    listing: coverage::Producer,
    execution: coverage::Producer,
    observed: Vec<coverage::Observed>,
}

impl RustProfiles {
    pub(super) fn slots(&self) -> [String; 2] {
        [&self.listing, &self.execution].map(|p| coverage::slot_name(p.id, p.format))
    }

    pub(super) fn listed(
        &mut self,
        completion: coverage::Completion,
        check: &dyn Fn() -> io::Result<()>,
    ) -> io::Result<()> {
        let listing = self.directory.capture(
            &self.expected,
            &self.listing,
            &[],
            completion,
            vec![],
            check,
        )?;
        self.observed.push(listing);
        Ok(())
    }

    pub(super) fn finish(
        mut self,
        completion: coverage::Completion,
        results: &[CaseResult],
        check: &dyn Fn() -> io::Result<()>,
    ) -> io::Result<coverage::Verified> {
        let results = results.iter().map(coverage_result).collect();
        let execution = self.directory.capture(
            &self.expected,
            &self.execution,
            &self.observed,
            completion,
            results,
            check,
        )?;
        self.observed.push(execution);
        self.directory
            .verify_monitored(&self.expected, self.observed, check)
    }
}

// This adapter covers one operator-sealed suite, never a request-selected
// command, a test subset or an arbitrary compiler project profile.
pub(super) struct SavedFeature {
    registry: Registry,
    order: std::sync::Arc<[(Case, String)]>,
}

pub(super) struct BoundSavedFeature {
    selection: Selection,
    order: std::sync::Arc<[(Case, String)]>,
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn saved_id() -> ProfileId {
    ProfileId {
        name: "saved-suite".into(),
        version: 1,
    }
}

fn saved_stdout() -> ArtifactId {
    ArtifactId {
        phase: Phase::Watt,
        kind: ArtifactKind::Report,
        name: "stdout".into(),
    }
}

// Match snapshot::seal for exactly these two files in UTF-8 path order.
// A pin supplied for a different suite or target cannot authenticate this run.
fn saved_digest(suite: &[u8], target: &[u8]) -> [u8; 32] {
    use super::snapshot::{SUITE, TARGET};
    let mut hash = Sha256::new_with_prefix(b"watt-source-snapshot-v1\0");
    crate::local_cache::field(&mut hash, SUITE.as_bytes());
    hash.update(2u64.to_le_bytes());
    for (name, bytes) in [(SUITE, suite), (TARGET, target)] {
        crate::local_cache::field(&mut hash, name.as_bytes());
        hash.update((bytes.len() as u64).to_le_bytes());
        hash.update(Sha256::digest(bytes));
    }
    hash.finalize().into()
}

// Only internal v1 receipts. Include the service-issued job, generation,
// project, ABI, entry, byte pins, platform and both sets of operator limits.
// Bind the expected report digest at admission and recompute it from
// the actual bytes at completion. Generic registry IDs alone do not pin data.
fn saved_job(identity: &super::Identity, report: [u8; 32]) -> io::Result<[u8; 32]> {
    let mut hash = Sha256::new_with_prefix(b"watt-saved-suite-job-v1\0");
    hash.update(report);
    hash.update(serde_json::to_vec(identity)?);
    Ok(hash.finalize().into())
}

fn saved_inventory(bytes: &[u8], limit: u64) -> io::Result<Vec<(Case, String)>> {
    use wasmparser::{ExternalKind, Parser, Payload, TypeRef, ValType};
    if limit == 0 || limit > u64::from(u32::MAX) {
        return Err(invalid("invalid saved suite test case limit"));
    }
    let malformed = |_| invalid("invalid saved suite inventory");
    let mut signatures = Vec::new();
    let mut functions = Vec::new();
    let mut order = Vec::new();
    let mut printed = BTreeSet::new();
    for payload in Parser::new(0).parse_all(bytes) {
        match payload.map_err(malformed)? {
            Payload::TypeSection(types) => {
                for ty in types.into_iter_err_on_gc_types() {
                    let ty = ty.map_err(malformed)?;
                    signatures.push(ty.params().is_empty() && ty.results() == [ValType::I32]);
                }
            }
            Payload::ImportSection(imports) => {
                for import in imports {
                    let import = import.map_err(malformed)?;
                    match import.ty {
                        TypeRef::Func(ty) if import.module == "target" => functions.push(ty),
                        _ => return Err(invalid("invalid saved suite import")),
                    }
                }
            }
            Payload::FunctionSection(types) => {
                for ty in types {
                    functions.push(ty.map_err(malformed)?);
                }
            }
            Payload::ExportSection(exports) => {
                if u64::from(exports.count()) > limit {
                    return Err(invalid("saved suite exceeds test case limit"));
                }
                for export in exports {
                    let export = export.map_err(malformed)?;
                    let name = export.name;
                    let signature = functions
                        .get(export.index as usize)
                        .and_then(|ty| signatures.get(*ty as usize));
                    if export.kind != ExternalKind::Func
                        || signature != Some(&true)
                        || !name.starts_with("test_")
                        || name.len() > crate::suite::MAX_NAME
                    {
                        return Err(invalid("invalid saved suite test export"));
                    }
                    // host::print_test_result renders controls before printing.
                    // Distinct exports with the same spelling cannot be audited.
                    let rendered = crate::output::single_line(name);
                    if !printed.insert(rendered.clone()) {
                        return Err(invalid("ambiguous saved suite test output"));
                    }
                    // Registry labels exclude controls. Keep the original key
                    // for ordinary names and a disjoint byte pin for controls.
                    let key = if label(name) {
                        name.to_owned()
                    } else {
                        format!("escaped-{:x}", Sha256::digest(name.as_bytes()))
                    };
                    let case = Case {
                        phase: Phase::Watt,
                        target: super::snapshot::SUITE.into(),
                        name: key,
                    };
                    order.push((case, format!("PASS {rendered} (1)\n")));
                }
            }
            _ => {}
        }
    }
    if order.is_empty() {
        return Err(invalid("empty saved suite inventory"));
    }
    Ok(order)
}

impl SavedFeature {
    /// Called only on the reserved worker, after rechecking the operator's
    /// original pair and both private copies. The service supplied the job
    /// and limits. Neither the inventory nor a profile is a client field.
    pub(super) fn prepare(
        identity: &super::Identity,
        snapshot: &super::snapshot::Snapshot,
    ) -> io::Result<BoundSavedFeature> {
        fn pin(hex: &str) -> io::Result<[u8; 32]> {
            if hex.len() != 64 || !hex.is_ascii() {
                return Err(invalid("invalid saved suite pin"));
            }
            let mut out = [0; 32];
            for (i, byte) in out.iter_mut().enumerate() {
                *byte = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16)
                    .map_err(|_| invalid("invalid saved suite pin"))?;
            }
            Ok(out)
        }
        use super::snapshot::{SUITE, TARGET};
        if snapshot.files.len() != 2 || snapshot.entry != SUITE {
            return Err(invalid("expected only the registered suite and target"));
        }
        let input = |name: &str| {
            snapshot
                .files
                .get(name)
                .ok_or_else(|| invalid("missing saved suite input"))
        };
        Self::discover(
            &identity.project,
            pin(&identity.compiler_sha256)?,
            pin(&snapshot.digest)?,
            input(SUITE)?,
            input(TARGET)?,
            identity.host_limits.case_limit(),
        )?
        .bind(identity)
    }

    // SavedPair has already validated both Wasm modules and their file seals.
    pub(super) fn discover(
        project: &str,
        compiler: [u8; 32],
        snapshot: [u8; 32],
        suite: &[u8],
        target: &[u8],
        case_limit: u64,
    ) -> io::Result<Self> {
        if saved_digest(suite, target) != snapshot {
            return Err(invalid("saved pair snapshot mismatch"));
        }
        let order = saved_inventory(suite, case_limit)?;
        let adapter: [u8; 32] = Sha256::digest(b"watt-saved-suite-v1\0").into();
        let mut build = Sha256::new_with_prefix(b"watt-saved-suite-build-v1\0");
        build.update(snapshot);
        build.update(compiler);
        build.update(adapter);
        let identity = Identity {
            snapshot,
            toolchain: compiler,
            adapter,
            build: build.finalize().into(),
        };
        let profile = Profile {
            id: saved_id(),
            cases: order.iter().map(|(case, _)| case.clone()).collect(),
            artifacts: vec![saved_stdout()],
        };
        let registry = Registry::new(project.into(), identity, vec![profile])
            .map_err(|_| invalid("invalid saved suite profile"))?;
        Ok(Self {
            registry,
            order: order.into(),
        })
    }

    pub(super) fn bind(&self, identity: &super::Identity) -> io::Result<BoundSavedFeature> {
        let candidate = &self.registry.candidate;
        let hex = |bytes: [u8; 32]| format!("{:x}", sha2::digest::Output::<Sha256>::from(bytes));
        if identity.version != 1
            || identity.project != self.registry.project()
            || identity.recipe != super::Recipe::Test
            || identity.entry != super::snapshot::SUITE
            || identity.job.is_empty()
            || identity.generation == 0
            || identity.snapshot != hex(candidate.snapshot)
            || identity.compiler_sha256 != hex(candidate.toolchain)
        {
            return Err(invalid("saved suite job identity mismatch"));
        }
        let selection = self.select_inventory(identity, &self.order)?;
        Ok(BoundSavedFeature {
            selection,
            order: self.order.clone(),
        })
    }

    // Bind the report bytes in export order, but check the full set of
    // exported cases against the registered suite before accepting it.
    fn select_inventory(
        &self,
        identity: &super::Identity,
        order: &[(Case, String)],
    ) -> io::Result<Selection> {
        let candidate = &self.registry.candidate;
        let mut report = Sha256::new();
        let mut inventory = Vec::with_capacity(order.len());
        for (case, line) in order {
            report.update(line.as_bytes());
            inventory.push(case.clone());
        }
        self.registry
            .select(
                &saved_id(),
                candidate,
                candidate,
                &inventory,
                saved_job(identity, report.finalize().into())?,
            )
            .map_err(|_| invalid("saved suite selection mismatch"))
    }
}

impl BoundSavedFeature {
    // Call only for the reaped, successful child and its own bounded stdout.
    // Wasm export order, unlike the registry's sorted order, is significant.
    pub(super) fn verify(&self, identity: &super::Identity, stdout: &[u8]) -> io::Result<()> {
        if stdout.len() as u64 > identity.limits.output_bytes {
            return Err(invalid("saved suite report exceeds output limit"));
        }
        let mut remaining = stdout;
        let mut results = Vec::with_capacity(self.order.len());
        for (case, line) in self.order.iter() {
            remaining = remaining
                .strip_prefix(line.as_bytes())
                .ok_or_else(|| invalid("saved suite result mismatch"))?;
            results.push(CaseResult {
                case: case.clone(),
                status: CaseStatus::Passed,
            });
        }
        if !remaining.is_empty() {
            return Err(invalid("unexpected saved suite result"));
        }
        let report = ArtifactResult {
            id: saved_stdout(),
            bytes: stdout.len() as u64,
            sha256: Sha256::digest(stdout).into(),
        };
        self.selection
            .verify_result(
                &identity.project,
                &saved_id(),
                self.selection.identity(),
                &saved_job(identity, report.sha256)?,
                &results,
                &[report],
            )
            .map_err(|_| invalid("saved suite result identity mismatch"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const JOB: [u8; 32] = [9; 32];
    fn registry(profiles: Vec<Profile>) -> Result<Registry, Error> {
        Registry::new("compiler-project".into(), identity(), profiles)
    }
    fn identity() -> Identity {
        Identity {
            snapshot: [1; 32],
            build: [2; 32],
            toolchain: [3; 32],
            adapter: [4; 32],
        }
    }
    fn case(phase: Phase, target: &str, name: &str) -> Case {
        Case {
            phase,
            target: target.into(),
            name: name.into(),
        }
    }
    fn fixture() -> Profile {
        Profile {
            id: ProfileId { name: "fixed-v2".into(), version: 1 },
            cases: vec![
                case(Phase::Studio, "studio/test.mjs", "Studio binds C0 fixed and mixed benchmark wrappers before invoking any case"),
                case(Phase::Rust, "measure", "benchmark_v2_roundtrips_typed_inputs_and_observations"),
                case(Phase::Wattle, "environment", "watt_benchmark_v2_runs_saved_modules_and_rolls_back_failed_reports"),
                case(Phase::Rust, "watt", "measure::bench::guest::tests::benchmark_guest_v2_checks_every_call_and_counts_empty_tuples"),
                case(Phase::Watt, "tests/feature.watt", "feature-case"),
            ],
            artifacts: [Phase::Rust, Phase::Watt, Phase::Wattle, Phase::Studio].into_iter().map(|phase| ArtifactId { phase, kind: ArtifactKind::Report, name: "report".into() }).collect(),
        }
    }
    fn results(profile: &Profile) -> (Vec<CaseResult>, Vec<ArtifactResult>) {
        (
            profile
                .cases
                .iter()
                .cloned()
                .map(|case| CaseResult {
                    case,
                    status: CaseStatus::Passed,
                })
                .collect(),
            profile
                .artifacts
                .iter()
                .cloned()
                .map(|id| ArtifactResult {
                    id,
                    bytes: 42,
                    sha256: [5; 32],
                })
                .collect(),
        )
    }
    #[test]
    fn deterministic_selection_and_all_phases() {
        let p = fixture();
        let id = identity();
        let mut q = p.clone();
        q.cases.reverse();
        q.artifacts.reverse();
        let mut available = q.cases.clone();
        available.push(case(Phase::Rust, "cli", "unrelated"));
        let a = registry(vec![p.clone()])
            .unwrap()
            .select(&p.id, &id, &id, &available, JOB)
            .unwrap();
        let b = registry(vec![q])
            .unwrap()
            .select(&p.id, &id, &id, &available, JOB)
            .unwrap();
        assert_eq!(a.profile(), b.profile());
        assert_eq!(a.identity(), &id);
        assert_eq!(a.project(), "compiler-project");
        let (r, a_result) = results(&p);
        assert_eq!(
            a.verify_result("compiler-project", &p.id, &id, &JOB, &r, &a_result),
            Ok(())
        );
        assert_eq!(
            a.verify_result("other", &p.id, &id, &JOB, &r, &a_result),
            Err(Error::IdentityMismatch)
        );
    }
    #[test]
    fn snapshot_preserves_v1_bytes_and_reports_short_output() -> io::Result<()> {
        let profile = Profile {
            id: ProfileId {
                name: "review".into(),
                version: 1,
            },
            cases: vec![case(Phase::Rust, "watt", "tests::selected")],
            artifacts: vec![rust_stdout()],
        };
        let registry = registry(vec![profile.clone()]).unwrap();
        let artifact = RustArtifact {
            target: "watt".into(),
            sha256: registry.candidate.build,
            inventory: vec!["tests::selected".into(), "tests::other".into()],
        };
        let executable = "a".repeat(64);
        let manifest = "b".repeat(64);
        let pins = [executable.as_str(), manifest.as_str()];
        let entry = "rust:review@1";
        let expected = serde_json::to_vec(&(
            entry,
            "watt",
            ["tests::selected", "tests::other"],
            "compiler-project",
            &executable,
            &manifest,
            identity().toolchain,
            identity().adapter,
            ["tests::selected"],
        ))?;
        let mut out = Vec::new();
        registry.write_rust_snapshot(&mut out, entry, &artifact, pins, &profile)?;
        assert_eq!(out, expected);
        let mut short = vec![0; expected.len() - 1];
        let error = registry
            .write_rust_snapshot(&mut short.as_mut_slice(), entry, &artifact, pins, &profile)
            .unwrap_err();
        assert_eq!(error.io_error_kind(), Some(io::ErrorKind::WriteZero));
        assert_eq!(short, &expected[..expected.len() - 1]);
        Ok(())
    }

    #[test]
    fn fixed_rust_dispatch_rejects_mixed_stale_missing_and_duplicate_objects() {
        let mut p = fixture();
        let identity = identity();
        let mixed = registry(vec![p.clone()])
            .unwrap()
            .select(&p.id, &identity, &identity, &p.cases, JOB)
            .unwrap();
        assert_eq!(
            mixed.rust_dispatch(&identity, &[]),
            Err(Error::UnsupportedPhase)
        );
        p.cases.retain(|case| case.phase == Phase::Rust);
        p.artifacts.retain(|artifact| artifact.phase == Phase::Rust);
        let selected = registry(vec![p.clone()])
            .unwrap()
            .select(&p.id, &identity, &identity, &p.cases, JOB)
            .unwrap();
        let objects = p
            .cases
            .iter()
            .map(|case| RustArtifact {
                target: case.target.clone(),
                sha256: [7; 32],
                inventory: vec![case.name.clone(), "unrelated".into()],
            })
            .collect::<Vec<_>>();
        // A missing object and a valid two-object plan are distinct
        // refusals. Neither may dispatch just the first executable.
        assert_eq!(
            selected
                .single_rust_dispatch(&identity, &objects[..1])
                .unwrap_err()
                .to_string(),
            "compiler feature object mismatch"
        );
        assert_eq!(
            selected
                .single_rust_dispatch(&identity, &objects)
                .unwrap_err()
                .to_string(),
            "expected one Rust target"
        );
        let plan = selected.rust_dispatch(&identity, &objects).unwrap();
        assert_eq!(
            plan.iter().map(RustInvocation::target).collect::<Vec<_>>(),
            vec!["measure", "watt"]
        );
        assert_eq!(plan[0].artifact_sha256(), &[7; 32]);
        assert_eq!(
            plan[0].cases(),
            ["benchmark_v2_roundtrips_typed_inputs_and_observations"]
        );
        assert_eq!(
            plan[0].arguments(),
            vec![
                "--show-output",
                "--format",
                "pretty",
                "--exact",
                "benchmark_v2_roundtrips_typed_inputs_and_observations",
                "--test-threads=1",
                "--color",
                "never"
            ]
        );
        assert_eq!(
            selected.rust_dispatch(&identity, &objects[..1]),
            Err(Error::MissingTarget)
        );
        let mut stale = identity.clone();
        stale.build = [8; 32];
        assert_eq!(
            selected.rust_dispatch(&stale, &objects),
            Err(Error::IdentityMismatch)
        );
        let mut bad = objects.clone();
        bad.push(bad[0].clone());
        assert_eq!(
            selected.rust_dispatch(&identity, &bad),
            Err(Error::DuplicateTarget)
        );
        let mut bad = objects.clone();
        bad[0].inventory = vec!["other_case".into()];
        assert_eq!(
            selected.rust_dispatch(&identity, &bad),
            Err(Error::MissingCase)
        );
        let mut bad = objects.clone();
        bad[0].inventory.push("--help".into());
        assert_eq!(
            selected.rust_dispatch(&identity, &bad),
            Err(Error::InvalidCase)
        );
        let mut bad = objects.clone();
        let duplicate = bad[0].inventory[0].clone();
        bad[0].inventory.push(duplicate);
        assert_eq!(
            selected.rust_dispatch(&identity, &bad),
            Err(Error::DuplicateCase)
        );
        let mut bad = objects.clone();
        bad.push(RustArtifact {
            target: "cli".into(),
            sha256: [8; 32],
            inventory: vec!["other".into()],
        });
        assert_eq!(
            selected.rust_dispatch(&identity, &bad),
            Err(Error::UnexpectedTarget)
        );
    }

    fn rust_leaf(cases: &[&str]) -> RustInvocation {
        RustInvocation {
            target: "cli".into(),
            artifact_sha256: [7; 32],
            cases: cases.iter().map(|name| (*name).into()).collect(),
        }
    }

    #[test]
    fn rust_pretty_inventory_matches_the_complete_registered_target() {
        let invocation = rust_leaf(&["zed"]);
        let full = ["zed".into(), "a::apple".into()];
        let listing = b"a::apple: test\nzed: test\n\n2 tests, 0 benchmarks\n";
        invocation.verify_inventory(listing, &full).unwrap();
        invocation
            .verify_inventory(b"zed: test\n\n1 test, 0 benchmarks\n", &full[..1])
            .unwrap();
        assert!(invocation.verify_inventory(listing, &full[..1]).is_err());
        assert!(invocation
            .verify_inventory(listing, &["zed".into(), "zed".into()])
            .is_err());
        assert!(rust_leaf(&["other"])
            .verify_inventory(listing, &full)
            .is_err());
        assert!(rust_leaf(&[]).verify_inventory(listing, &full).is_err());
        for bad in [
            "zed: test\nzed: test\n\n2 tests, 0 benchmarks\n",
            "a::apple: test\nother: test\n\n2 tests, 0 benchmarks\n",
            "a::apple: test\nzed: test\n\n1 test, 0 benchmarks\n",
            "a::apple: test\nzed: benchmark\n\n1 test, 1 benchmark\n",
            "a::apple: test\nzed: test\n",
        ] {
            assert!(invocation.verify_inventory(bad.as_bytes(), &full).is_err());
        }
    }

    #[test]
    fn rust_pretty_run_rejects_payloads_and_requires_both_exact_lists() {
        let invocation = rust_leaf(&["zed", "a::apple"]);
        let clean = concat!(
            "\nrunning 2 tests\ntest a::apple ... ok\ntest zed ... ok\n",
            "\nsuccesses:\n\nsuccesses:\n    a::apple\n    zed\n",
            "\ntest result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 4 filtered out; finished in 0.00s\n\n"
        );
        let results = invocation.verify_passed(clean.as_bytes(), 6).unwrap();
        assert_eq!(
            results,
            ["a::apple", "zed"].map(|name| CaseResult {
                case: case(Phase::Rust, "cli", name),
                status: CaseStatus::Passed,
            })
        );
        assert!(invocation.verify_passed(clean.as_bytes(), 1).is_err());
        assert!(invocation.verify_passed(clean.as_bytes(), 5).is_err());
        for invalid in [
            rust_leaf(&[]),
            rust_leaf(&["zed", "zed"]),
            rust_leaf(&["--help"]),
        ] {
            assert!(invalid.verify_passed(clean.as_bytes(), 6).is_err());
        }
        for (original, corrupt) in [
            ("running 2", "running 0"),
            ("test zed ... ok", "test zed ... ignored"),
            ("test zed ... ok", "test zed ... FAILED"),
            ("test zed ... ok\n", ""),
            ("test zed", "test a::apple"),
            ("    zed", "    unknown"),
            ("    zed", "    a::apple"),
            ("0 ignored", "1 ignored"),
            ("0.00s", "0..00s"),
            ("0.00s", "NaNs"),
            ("0.00s\n\n", "0.00s\n"),
            (
                "successes:\n",
                "successes:\n\n---- zed stdout ----\nsuccesses:\n    zed\n",
            ),
        ] {
            let bad = clean.replacen(original, corrupt, 1);
            assert!(
                invocation.verify_passed(bad.as_bytes(), 6).is_err(),
                "{bad:?}"
            );
        }
        assert!(invocation
            .verify_passed(clean.repeat(2).as_bytes(), 6)
            .is_err());
        let single = concat!(
            "\nrunning 1 test\ntest zed ... ok\n\nsuccesses:\n\nsuccesses:\n    zed\n",
            "\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 12.34s\n\n"
        );
        assert_eq!(
            rust_leaf(&["zed"])
                .verify_passed(single.as_bytes(), 1)
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn dispatch_fixture_original() {
        assert_eq!(2 + 2, 4);
    }

    #[test]
    fn fixed_dispatch_arguments_run_only_the_exact_real_libtest_case() {
        let (_, module) = module_path!().split_once("::").unwrap();
        let name = format!("{module}::dispatch_fixture_original");
        let invocation = RustInvocation {
            target: "watt".into(),
            artifact_sha256: [7; 32],
            cases: vec![name.clone()],
        };
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(invocation.arguments())
            .output()
            .unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(output.status.success(), "{stdout}");
        assert!(stdout.contains("running 1 test"), "{stdout}");
        assert!(stdout.contains(&format!("test {name} ... ok")), "{stdout}");
        assert!(
            stdout.contains("1 passed; 0 failed; 0 ignored; 0 measured"),
            "{stdout}"
        );
    }

    #[test]
    fn invalid_registry_and_unsafe_ids_rejected() {
        let p = fixture();
        let mut q = p.clone();
        q.cases.retain(|case| case.phase != Phase::Studio);
        assert_eq!(registry(vec![q]).unwrap_err(), Error::UnexpectedArtifact);
        let mut q = p.clone();
        q.cases.clear();
        assert_eq!(registry(vec![q]).unwrap_err(), Error::InvalidProfile);
        let mut q = p.clone();
        q.cases.push(q.cases[0].clone());
        assert_eq!(registry(vec![q]).unwrap_err(), Error::DuplicateCase);
        let mut q = p.clone();
        q.artifacts.push(q.artifacts[0].clone());
        assert_eq!(registry(vec![q]).unwrap_err(), Error::DuplicateArtifact);
        let mut q = p.clone();
        q.artifacts.pop();
        assert_eq!(registry(vec![q]).unwrap_err(), Error::MissingReport);
        let mut q = p.clone();
        q.cases[0].target = "../evil".into();
        assert_eq!(registry(vec![q]).unwrap_err(), Error::InvalidCase);
        let mut q = p.clone();
        q.cases[1].name = "--help".into();
        assert_eq!(registry(vec![q]).unwrap_err(), Error::InvalidCase);
        let mut q = p.clone();
        q.artifacts[0].name = "/tmp/output".into();
        assert_eq!(registry(vec![q]).unwrap_err(), Error::InvalidArtifact);
        assert_eq!(
            registry(vec![p.clone(), p]).unwrap_err(),
            Error::DuplicateProfile
        );
    }
    #[test]
    fn missing_unknown_duplicate_and_wrong_identity_rejected() {
        let p = fixture();
        let id = identity();
        let r = registry(vec![p.clone()]).unwrap();
        let mut invalid = p.cases.clone();
        invalid.push(case(Phase::Rust, "watt", "--list"));
        assert_eq!(
            r.select(&p.id, &id, &id, &invalid, JOB).unwrap_err(),
            Error::InvalidCase
        );
        let mut wrong = p.id.clone();
        wrong.version = 2;
        assert_eq!(
            r.select(&wrong, &id, &id, &p.cases, JOB).unwrap_err(),
            Error::UnknownProfile
        );
        assert_eq!(
            r.select(&p.id, &id, &id, &p.cases[..1], JOB).unwrap_err(),
            Error::MissingCase
        );
        let mut dup = p.cases.clone();
        dup.push(dup[0].clone());
        assert_eq!(
            r.select(&p.id, &id, &id, &dup, JOB).unwrap_err(),
            Error::DuplicateCase
        );
        let mut changed = id.clone();
        changed.build = [8; 32];
        assert_eq!(
            r.select(&p.id, &id, &changed, &p.cases, JOB).unwrap_err(),
            Error::IdentityMismatch
        );
        assert_eq!(
            r.select(&p.id, &changed, &changed, &p.cases, JOB)
                .unwrap_err(),
            Error::IdentityMismatch
        );
    }
    #[test]
    fn failed_missing_extra_duplicate_and_wrong_result_never_pass() {
        let p = fixture();
        let id = identity();
        let r = registry(vec![p.clone()]).unwrap();
        let s = r.select(&p.id, &id, &id, &p.cases, JOB).unwrap();
        let (cases, artifacts) = results(&p);
        assert_eq!(
            s.verify_result(
                "compiler-project",
                &p.id,
                &id,
                &JOB,
                &cases[..1],
                &artifacts
            ),
            Err(Error::MissingCase)
        );
        // A failure and a cancellation both block success, but remain
        // distinguishable in the native coverage handoff.
        let rust = cases.iter().find(|r| r.case.phase == Phase::Rust).unwrap();
        for (status, outcome) in [
            (CaseStatus::Passed, coverage::Outcome::Passed),
            (CaseStatus::Failed, coverage::Outcome::Failed),
            (CaseStatus::Cancelled, coverage::Outcome::Cancelled),
        ] {
            let result = coverage_result(&CaseResult {
                case: rust.case.clone(),
                status,
            });
            assert_eq!(result.outcome, outcome);
            assert_eq!(result.case.phase, coverage::Phase::Rust);
            assert_eq!(result.case.target, rust.case.target);
            assert_eq!(result.case.name, rust.case.name);
        }
        let mut c = cases.clone();
        c.push(c[0].clone());
        assert_eq!(
            s.verify_result("compiler-project", &p.id, &id, &JOB, &c, &artifacts),
            Err(Error::DuplicateCase)
        );
        let mut c = cases.clone();
        c[0].case.name = "unknown".into();
        assert_eq!(
            s.verify_result("compiler-project", &p.id, &id, &JOB, &c, &artifacts),
            Err(Error::UnexpectedCase)
        );
        let mut c = cases.clone();
        c[0].status = CaseStatus::Cancelled;
        assert_eq!(
            s.verify_result("compiler-project", &p.id, &id, &JOB, &c, &artifacts),
            Err(Error::FailedCase)
        );
        assert_eq!(
            s.verify_result(
                "compiler-project",
                &p.id,
                &id,
                &JOB,
                &cases,
                &artifacts[..1]
            ),
            Err(Error::MissingArtifact)
        );
        let mut a = artifacts.clone();
        a.push(a[0].clone());
        assert_eq!(
            s.verify_result("compiler-project", &p.id, &id, &JOB, &cases, &a),
            Err(Error::DuplicateArtifact)
        );
        let mut a = artifacts.clone();
        a[0].id.name = "wrong".into();
        assert_eq!(
            s.verify_result("compiler-project", &p.id, &id, &JOB, &cases, &a),
            Err(Error::UnexpectedArtifact)
        );
        let mut a = artifacts.clone();
        a[0].bytes = 0;
        assert_eq!(
            s.verify_result("compiler-project", &p.id, &id, &JOB, &cases, &a),
            Err(Error::InvalidArtifact)
        );
        let mut wrong = p.id.clone();
        wrong.version = 2;
        assert_eq!(
            s.verify_result("compiler-project", &wrong, &id, &JOB, &cases, &artifacts),
            Err(Error::IdentityMismatch)
        );
        assert_eq!(
            s.verify_result("compiler-project", &p.id, &id, &[0; 32], &cases, &artifacts),
            Err(Error::IdentityMismatch)
        );
    }

    fn saved_request(suite: &[u8], target: &[u8]) -> super::super::Identity {
        use crate::build_jobs::{HostLimits, Limits, Recipe};
        use std::time::Duration;
        super::super::Identity {
            version: 1,
            project: "demo".into(),
            job: "first".into(),
            generation: 1,
            recipe: Recipe::Test,
            entry: "suite.wasm".into(),
            snapshot: format!(
                "{:x}",
                sha2::digest::Output::<Sha256>::from(saved_digest(suite, target))
            ),
            compiler_sha256: "ab".repeat(32),
            os: std::env::consts::OS,
            arch: std::env::consts::ARCH,
            limits: Limits {
                files: 2,
                input_bytes: 4096,
                output_bytes: 1024,
                time: Duration::from_secs(2),
                jobs: 2,
            },
            host_limits: HostLimits::read().unwrap(),
        }
    }

    #[test]
    fn saved_suite_binds_the_actual_job_and_exact_export_order() {
        let suite = wat::parse_str(
            r#"(module
            (import "target" "probe" (func $probe (result i32)))
            (func (export "test_zλ") (result i32) call $probe)
            (export "test_a\0a" (func $probe)))"#,
        )
        .unwrap();
        let target =
            wat::parse_str(r#"(module (func (export "probe") (result i32) i32.const 1))"#).unwrap();
        let snapshot = saved_digest(&suite, &target);
        let discover = |suite: &[u8], target: &[u8], limit| {
            SavedFeature::discover("demo", [0xab; 32], snapshot, suite, target, limit)
        };
        assert!(discover(&suite, &target, 1).is_err());
        assert!(discover(&suite, &suite, 2).is_err());
        assert!(discover(&target, &target, 2).is_err());
        assert!(SavedFeature::discover("", [0xab; 32], snapshot, &suite, &target, 2).is_err());
        let feature = discover(&suite, &target, 2).unwrap();
        let request = saved_request(&suite, &target);
        let partial =
            wat::parse_str(r#"(module (func (export "test_zλ") (result i32) i32.const 1))"#)
                .unwrap();
        let inventory = saved_inventory(&partial, 2).unwrap();
        assert_eq!(
            feature
                .select_inventory(&request, &inventory)
                .unwrap_err()
                .to_string(),
            "saved suite selection mismatch"
        );
        let bound = feature.bind(&request).unwrap();
        let pass = "PASS test_zλ (1)\nPASS test_a\\n (1)\n".as_bytes();
        bound.verify(&request, pass).unwrap();
        let mut captured = super::super::snapshot::Snapshot {
            entry: request.entry.clone(),
            digest: request.snapshot.clone(),
            files: BTreeMap::from([
                ("suite.wasm".into(), suite.clone()),
                ("target.wasm".into(), target.clone()),
            ]),
        };
        SavedFeature::prepare(&request, &captured)
            .unwrap()
            .verify(&request, pass)
            .unwrap();
        let mut invalid = request.clone();
        invalid.compiler_sha256.pop();
        assert_eq!(
            SavedFeature::prepare(&invalid, &captured)
                .err()
                .unwrap()
                .to_string(),
            "invalid saved suite pin"
        );
        // A full-width pin still needs valid hex in the final byte.
        invalid.compiler_sha256.push('g');
        assert_eq!(invalid.compiler_sha256.len(), 64);
        assert_eq!(
            SavedFeature::prepare(&invalid, &captured)
                .err()
                .unwrap()
                .to_string(),
            "invalid saved suite pin"
        );
        captured.files.insert("extra.wasm".into(), target.clone());
        assert_eq!(
            SavedFeature::prepare(&request, &captured)
                .err()
                .unwrap()
                .to_string(),
            "expected only the registered suite and target"
        );
        captured.files.remove("extra.wasm");
        let original = captured.files.remove("target.wasm").unwrap();
        captured.files.insert("other.wasm".into(), original);
        assert!(SavedFeature::prepare(&request, &captured).is_err());
        let mut changed = captured.files.remove("other.wasm").unwrap();
        let i = changed.len() - 2;
        changed[i] ^= 1;
        captured.files.insert("target.wasm".into(), changed);
        assert!(SavedFeature::prepare(&request, &captured).is_err());
        for bad in [
            "",
            "PASS test_zλ (1)\n",
            "PASS test_zλ (1)\nPASS test_a\\n (1)\nPASS test_x (1)\n",
            "PASS test_zλ (1)\nPASS test_zλ (1)\n",
            "PASS test_a\\n (1)\nPASS test_zλ (1)\n",
            "PASS test_zλ (1)\nPASS test_b\\n (1)\n",
            "PASS test_zλ (1)\nFAIL test_a\\n (0)\n",
            "PASS test_zλ (1)\nPASS test_a\\n (1)",
        ] {
            assert!(bound.verify(&request, bad.as_bytes()).is_err(), "{bad:?}");
        }
        let mut next = request.clone();
        next.job = "second".into();
        assert!(bound.verify(&next, pass).is_err());
        feature.bind(&next).unwrap().verify(&next, pass).unwrap();
        next = request.clone();
        next.generation += 1;
        assert!(bound.verify(&next, pass).is_err());
        let mut tight = request.clone();
        tight.limits.output_bytes = pass.len() as u64 - 1;
        assert!(feature.bind(&tight).unwrap().verify(&tight, pass).is_err());
        next = request.clone();
        next.recipe = crate::build_jobs::Recipe::Build;
        assert!(feature.bind(&next).is_err());
        for field in ["project", "compiler", "snapshot", "entry"] {
            let mut changed = request.clone();
            match field {
                "project" => changed.project = "other".into(),
                "compiler" => changed.compiler_sha256 = "ef".repeat(32),
                "snapshot" => changed.snapshot = "ef".repeat(32),
                _ => changed.entry = "target.wasm".into(),
            }
            assert!(feature.bind(&changed).is_err(), "{field}");
            assert!(bound.verify(&changed, pass).is_err(), "{field}");
        }
    }

    #[test]
    fn saved_suite_discovery_requires_auditable_entry_points() {
        assert!(saved_inventory(b"bad wasm", 1).is_err());
        assert!(saved_inventory(b"", u64::MAX).is_err());
        for source in [
            "(module)",
            r#"(module (memory (export "test_data") 1))"#,
            r#"(module (func (export "x") (result i32) i32.const 1))"#,
            r#"(module (func (export "test_x") (result i64) i64.const 1))"#,
            r#"(module (func (export "test_x") (param i32) (result i32) local.get 0))"#,
            r#"(module (import "other" "f" (func (result i32))) (export "test_x" (func 0)))"#,
            r#"(module (func (export "test_x\0a") (export "test_x\\n") (result i32) i32.const 1))"#,
        ] {
            let bytes = wat::parse_str(source).unwrap();
            assert!(saved_inventory(&bytes, 10).is_err(), "{source}");
        }
    }
}
