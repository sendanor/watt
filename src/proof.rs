//! Offline proof checking for the bounded, stateless i32 profile.
mod kernel;
mod model;
mod replay;
mod report;
mod search;
#[cfg(test)]
mod tests;

use crate::source::{
    self,
    contract::{Expression, Rule, Rules},
};
use crate::{binary, compiler, write};
use anyhow::{ensure, Context, Result};
use kernel::{Claim, Step};
use model::Program;
use replay::Replay;
use report::{Finding, Report};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    Ir,
    Wasm,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
enum Evidence {
    Proof { steps: Vec<Step> },
    Counterexample { inputs: Vec<i32> },
}

impl Evidence {
    fn proof_steps(&self) -> Result<&[Step]> {
        match self {
            Self::Proof { steps } => Ok(steps),
            Self::Counterexample { .. } => {
                anyhow::bail!("verified builds reject counterexample evidence")
            }
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    id: String,
    digest: String,
    evidence: Evidence,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Bundle {
    scope: Scope,
    entries: Vec<Entry>,
}

impl Bundle {
    fn read(path: &Path, build: bool) -> Result<Self> {
        let bundle: Self = limited(path)
            .and_then(|bytes| Ok(serde_json::from_slice(&bytes)?))
            .map_err(|_| anyhow::anyhow!("invalid certificate"))?;
        if build {
            // Both scopes are reported. Reject the entire bundle before either
            // scope, even when a witness comes after a valid proof.
            for entry in &bundle.entries {
                entry.evidence.proof_steps()?;
            }
        }
        Ok(bundle)
    }
}

#[derive(Default)]
pub struct Options {
    pub require: bool,
    pub json: bool,
    pub scope: Option<Scope>,
    pub claims: Option<PathBuf>,
    pub certificate: Option<PathBuf>,
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn limited(path: &Path) -> Result<Vec<u8>> {
    let mut bytes = vec![];
    std::fs::File::open(path)?
        .take(1024 * 1024 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= 1024 * 1024,
        "verification input exceeds 1 MiB"
    );
    Ok(bytes)
}

struct Artifact {
    bytes: Vec<u8>,
    ir: Option<Vec<u8>>,
    code: String,
    rules: Rules,
    minimum: Option<u8>,
}

impl Artifact {
    fn load(
        path: &Path,
        workspace: compiler::Workspace<'_>,
        claims: Option<&Path>,
    ) -> Result<Self> {
        let mut artifact = if binary(path) {
            let input = limited(path)?;
            Self {
                code: digest(&input),
                bytes: input,
                ir: None,
                rules: Rules::new(),
                minimum: None,
            }
        } else {
            let (entry, _) = compiler::scoped_entry(path, workspace.root)?;
            let input = limited(&entry)?;
            let text = std::str::from_utf8(&input)?;
            let build = workspace.snapshot(&entry, Some(text))?;
            // This representation precedes linking and guard insertion. It is
            // deliberately unavailable for guest-only language extensions.
            let expanded = source::expand::lower(text, true)?;
            let ir = source::parse(&expanded.text).ok().map(|s| s.wasm);
            Self {
                code: build.code_sha256,
                bytes: build.wasm,
                ir,
                rules: build.rules,
                minimum: source::spec::minimum(text)?,
            }
        };
        artifact
            .rules
            .retain(|_, r| r.guarded() || r.contract.effects.is_some());
        if let Some(file) = claims {
            let data = limited(file)?;
            let text = std::str::from_utf8(&data)?;
            source::spec::minimum(text)?;
            let spec = source::spec::external(text, &file.to_string_lossy())?;
            ensure!(!spec.functions.is_empty(), "empty verification interface");
            for (name, ty) in spec.functions {
                let rule = spec
                    .rules
                    .get(&name)
                    .context("each interface member needs a contract")?;
                ensure!(
                    rule.guarded() || rule.contract.effects.is_some(),
                    "missing contract"
                );
                ensure!(
                    ty.params().iter().all(|v| *v == wasmparser::ValType::I32)
                        && ty.results() == [wasmparser::ValType::I32],
                    "expected i32 contract"
                );
                if let Some(inline) = artifact.rules.get(&name) {
                    ensure!(
                        inline.contract == rule.contract && inline.arity == rule.arity,
                        "conflicting contracts for {name}"
                    );
                }
                artifact.rules.insert(name, rule.clone());
            }
        }
        ensure!(artifact.rules.len() <= 32, "too many verification claims");
        Ok(artifact)
    }
}

fn reconstruct<'a>(program: &'a Program, name: &str, rule: &Rule) -> Result<Claim<'a>> {
    let index = program.export(name)?;
    ensure!(
        program.functions[index as usize].arity == rule.arity,
        "contract arity mismatch"
    );
    let decode = |expr: &Expression| Program::decode(&expr.wasm()?);
    Ok(Claim {
        program,
        index,
        pre: rule.contract.requires.as_ref().map(decode).transpose()?,
        post: rule.contract.ensures.as_ref().map(decode).transpose()?,
    })
}

fn check_proof(claim: &Claim<'_>, evidence: &Evidence) -> Result<(&'static str, Value)> {
    let steps = evidence.proof_steps()?;
    #[cfg(test)]
    tests::event("proof");
    claim.check(steps)?;
    Ok(("proved", json!({"steps":steps.len()})))
}

fn check_with_replay(
    claim: &Claim<'_>,
    replay: &Replay<'_>,
    evidence: &Evidence,
) -> Result<(&'static str, Value)> {
    match evidence {
        Evidence::Proof { .. } => check_proof(claim, evidence),
        Evidence::Counterexample { inputs } => {
            let witness = replay
                .check(inputs)?
                .context("witness does not refute the claim")?;
            Ok(("disproved", witness))
        }
    }
}

impl Options {
    // Proof execution still uses the native kernel. See BACKLOG.md WATT-032.
    pub fn run(
        self,
        command: &str,
        path: &Path,
        workspace: compiler::Workspace<'_>,
        output: Option<&Path>,
        report: Option<&Path>,
        compare: Option<&Path>,
    ) -> Result<u8> {
        let build = command == "build";
        let prove = command == "prove";
        ensure!(
            !build || self.require && !binary(path),
            "verified builds require --require-verified and source"
        );

        ensure!(
            !prove || self.certificate.is_none(),
            "prove generates its own evidence"
        );
        let requested = self.scope.unwrap_or(Scope::Wasm);
        ensure!(
            !build || requested == Scope::Wasm,
            "verified builds require final Wasm evidence"
        );
        let output = (build || prove)
            .then(|| output.with_context(|| format!("{command} requires -o")))
            .transpose()?;
        let artifact = Artifact::load(path, workspace, self.claims.as_deref())?;
        let mut results = Report::new(&artifact, requested);
        let mut bundle = Bundle {
            scope: requested,
            entries: vec![],
        };
        let supplied = self
            .certificate
            .as_deref()
            .map(|p| Bundle::read(p, build))
            .transpose();
        let mut accepted = !artifact.rules.is_empty();
        ensure!(
            requested != Scope::Ir || artifact.ir.is_some(),
            "IR verification needs a C0 source artifact"
        );
        for (scope, bytes) in [
            (Scope::Ir, artifact.ir.as_ref()),
            (Scope::Wasm, Some(&artifact.bytes)),
        ] {
            let Some(bytes) = bytes else { continue };
            let module = digest(bytes);
            let decoded = Program::decode(bytes);
            for (name, rule) in &artifact.rules {
                let deps = decoded
                    .as_ref()
                    .map(|p| p.dependencies(name))
                    .unwrap_or_default();
                let mut finding = Finding::new(scope, &module, name, rule, deps)?;
                let mut evaluate = || -> Result<(&'static str, Value)> {
                    let program = decoded.as_ref().map_err(|e| anyhow::anyhow!("{e}"))?;
                    let claim = reconstruct(program, name, rule)?;
                    if prove && scope == requested {
                        let replay = Replay { rule, name, bytes };
                        let evidence = search::propose(&claim, &replay)?;
                        let result = check_with_replay(&claim, &replay, &evidence)?;
                        bundle.entries.push(Entry {
                            id: finding.id.clone(),
                            digest: finding.digest.clone(),
                            evidence,
                        });
                        return Ok(result);
                    }
                    let data = supplied
                        .as_ref()
                        .map_err(|e| anyhow::anyhow!("{e}"))?
                        .as_ref()
                        .context("missing evidence")?;
                    ensure!(data.scope == scope, "missing evidence for this scope");
                    ensure!(
                        data.entries.windows(2).all(|pair| pair[0].id < pair[1].id)
                            && data
                                .entries
                                .iter()
                                .all(|e| artifact.rules.contains_key(&e.id)),
                        "duplicate, unordered or unexpected obligation"
                    );
                    let entry = data
                        .entries
                        .iter()
                        .find(|e| e.id == finding.id)
                        .context("missing claim")?;
                    ensure!(entry.digest == finding.digest, "stale certificate");
                    if build {
                        check_proof(&claim, &entry.evidence)
                    } else {
                        check_with_replay(&claim, &Replay { rule, name, bytes }, &entry.evidence)
                    }
                };
                finding.record(evaluate());
                if scope == requested {
                    accepted &= finding.status == "proved";
                }
                results.claims.push(finding);
            }
        }

        if let Some(old) = compare {
            results.compare(&limited(old)?)?;
        }
        results.accepted = accepted;
        results.emit(report, self.json)?;
        if let Some(output) = output {
            if prove {
                let data = serde_json::to_vec_pretty(&bundle)?;
                ensure!(data.len() <= 1024 * 1024, "certificate exceeds 1 MiB");
                write(output, &data)?;
            } else if accepted {
                write(output, &artifact.bytes)?;
            }
        }
        Ok(u8::from(!accepted))
    }
}
