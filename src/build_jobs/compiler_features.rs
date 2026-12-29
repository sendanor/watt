//! Operator-registered compiler feature selection. No command execution.
//!
//! The trusted operator registers these typed profiles; a client selects only
//! the name/version. Runtime inventories and result receipts must come from
//! independently authenticated, sealed adapter objects, not from the client.
use std::collections::{BTreeMap, BTreeSet};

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
        let plan = selected.rust_dispatch(&identity, &objects).unwrap();
        assert_eq!(
            plan.iter().map(RustInvocation::target).collect::<Vec<_>>(),
            vec!["measure", "watt"]
        );
        assert_eq!(plan[0].artifact_sha256(), &[7; 32]);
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
}
