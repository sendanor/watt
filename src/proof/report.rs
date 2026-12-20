use super::{digest, Artifact, Scope};
use crate::source::{
    contract::{Contract, Rule},
    Span,
};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::Path;

#[derive(Serialize, Deserialize)]
pub struct Finding {
    pub id: String,
    pub digest: String,
    scope: Scope,
    span: Span,
    artifact_sha256: String,
    arity: usize,
    guarantee: Contract,
    assumptions: Vec<String>,
    dependencies: Vec<u32>,
    semantics: String,
    profile: String,
    checker: String,
    pub status: String,
    reason: String,
    evidence: Value,
}

impl Finding {
    pub fn new(
        scope: Scope,
        module: &str,
        name: &str,
        rule: &Rule,
        dependencies: Vec<u32>,
    ) -> Result<Self> {
        let mut assumptions =
            vec!["valid Wasm 2.0 integer semantics, abstract resources".to_owned()];
        if scope == Scope::Ir {
            assumptions.push("trusted WATT front end before linking and guards".into());
        }
        // No unresolved imports or external axioms are admitted. Direct callees
        // are part of the artifact digest. Spans are locations, not identities.
        let mut finding = Self {
            id: name.to_owned(),
            digest: String::new(),
            scope,
            span: rule.span.clone(),
            artifact_sha256: module.to_owned(),
            arity: rule.arity,
            guarantee: rule.contract.clone(),
            assumptions,
            dependencies,
            semantics: "wasm2-i32/v1".into(),
            profile: "stateless-i32-total/v1".into(),
            checker: "watt-kernel/1".into(),
            status: "unknown".into(),
            reason: String::new(),
            evidence: Value::Null,
        };
        finding.digest = digest(&serde_json::to_vec(&(
            &finding.id,
            scope,
            module,
            finding.arity,
            &finding.guarantee,
            &finding.assumptions,
            &finding.dependencies,
            &finding.semantics,
            &finding.profile,
            &finding.checker,
        ))?);
        Ok(finding)
    }
    pub fn record(&mut self, checked: Result<(&str, Value)>) {
        match checked {
            Ok((status, data)) => {
                self.status = status.into();
                self.reason = if status == "proved" {
                    "checked total return, no trap and contract"
                } else {
                    "replayed counterexample"
                }
                .into();
                self.evidence = data;
            }
            Err(error) => self.reason = error.to_string(),
        }
    }
}

#[derive(Serialize, Deserialize)]
pub struct Report {
    requested_scope: Scope,
    pub accepted: bool,
    implementation_sha256: String,
    coverage_minimum: Option<u8>,
    pub claims: Vec<Finding>,
    changes: Vec<Value>,
}

fn relation(old: &Finding, new: &Finding) -> &'static str {
    let (a, b) = (&old.guarantee, &new.guarantee);
    if old.arity != new.arity
        || old.semantics != new.semantics
        || old.profile != new.profile
        || old.assumptions != new.assumptions
        || a.requires != b.requires
        || a.ensures != b.ensures
    {
        return "unknown";
    }
    match (&a.effects, &b.effects) {
        (x, y) if x == y => "equivalent",
        (None, _) => "stronger",
        (_, None) => "weaker",
        (Some(x), Some(y)) if x.is_superset(y) => "stronger",
        (Some(x), Some(y)) if x.is_subset(y) => "weaker",
        _ => "incomparable",
    }
}

impl Report {
    pub fn new(artifact: &Artifact, requested_scope: Scope) -> Self {
        Self {
            requested_scope,
            accepted: false,
            implementation_sha256: artifact.code.clone(),
            coverage_minimum: artifact.minimum,
            claims: vec![],
            changes: vec![],
        }
    }

    pub fn compare(&mut self, bytes: &[u8]) -> Result<()> {
        // A previous report is review input only. Never reuse its verdict.
        let old: Self = serde_json::from_slice(bytes)?;
        if self.implementation_sha256 != old.implementation_sha256 {
            self.changes.push(json!({"implementation":"changed"}));
        }
        if self.coverage_minimum != old.coverage_minimum {
            self.changes
                .push(json!({"coverage":{"old":old.coverage_minimum,"new":self.coverage_minimum}}));
        }
        let same = |a: &Finding, b: &Finding| a.id == b.id && a.scope == b.scope;
        for previous in &old.claims {
            if let Some(current) = self.claims.iter().find(|c| same(c, previous)) {
                let classification = relation(previous, current);
                if classification != "equivalent" || previous.digest != current.digest {
                    self.changes.push(
                        json!({"id":current.id,"scope":current.scope,"relation":classification,
                        "old":previous.guarantee,"new":current.guarantee}),
                    );
                }
            } else {
                self.changes.push(
                    json!({"id":previous.id,"scope":previous.scope,"removed":previous.guarantee}),
                );
            }
        }
        for current in &self.claims {
            if !old.claims.iter().any(|c| same(c, current)) {
                self.changes
                    .push(json!({"id":current.id,"scope":current.scope,"added":current.guarantee}));
            }
        }
        Ok(())
    }

    pub fn emit(&self, path: Option<&Path>, json: bool) -> Result<()> {
        let bytes = serde_json::to_vec_pretty(self)?;
        if let Some(path) = path {
            crate::write(path, &bytes)?;
        }
        if json {
            println!("{}", std::str::from_utf8(&bytes)?);
        } else {
            if self.claims.is_empty() {
                println!("unknown: no contract claims");
            }
            for c in &self.claims {
                let scope = if c.scope == Scope::Ir { "ir" } else { "wasm" };
                println!(
                    "{scope} {} {}: {}\n  assumptions: {}\n  evidence: {}",
                    c.id,
                    c.status,
                    c.reason,
                    c.assumptions.join(", "),
                    c.evidence
                );
            }
            for change in &self.changes {
                println!("change {change}");
            }
        }
        Ok(())
    }
}
