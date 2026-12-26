use super::*;
use crate::{binary, compiler, host, read, source::spec, write};
use std::fs;
use std::path::{Path, PathBuf};

pub struct Options {
    pub emit: bool,
    pub coverage: bool,
    pub target: Option<PathBuf>,
    pub output: Option<PathBuf>,
    pub external: Option<PathBuf>,
    pub report: Option<PathBuf>,
    pub compare: Option<PathBuf>,
    pub(crate) cache: crate::test_cache::Options,
}

impl Options {
    pub fn run(self, path: &Path, root: &Path) -> Result<u8> {
        ensure!(
            !self.emit || self.target.is_none() && !self.coverage,
            "cannot combine --emit-wasm with --target or --coverage"
        );
        ensure!(
            self.emit || self.output.is_none(),
            "use --emit-wasm for suite output"
        );
        ensure!(
            !self.emit || self.output.is_some(),
            "--emit-wasm requires -o"
        );
        let mut tests = vec![];
        let mut rules = Rules::new();
        let mut production = vec![];
        let mut code = None;
        let mut source = None;
        let mut minimum = None;
        let mut external = self.external.as_deref();
        let mut interface = BTreeMap::new();
        if binary(path) {
            ensure!(
                !self.emit && external.is_none(),
                "expected source for extraction"
            );
        } else {
            let text = fs::read_to_string(path)?;
            minimum = spec::minimum(&text)?;
            if spec::is_suite(&text)? {
                ensure!(external.is_none(), "expected a single external suite");
                external = Some(path);
            } else {
                let build = compiler::snapshot(path, root, Some(&text))?;
                tests = build.tests;
                rules = build.rules;
                code = Some(build.code_sha256);
                production = build.wasm;
                source = Some((path, text));
            }
        }
        if let Some(file) = external {
            let text = fs::read_to_string(file)?;
            minimum = minimum.max(spec::minimum(&text)?);
            let extra = spec::external(&text, &file.to_string_lossy())?;
            interface = extra.functions;
            for (name, rule) in extra.rules {
                if let Some(before) = rules.get_mut(&name) {
                    ensure!(
                        before.contract == rule.contract,
                        "conflicting contracts at {}:{} and {}:{}",
                        path.display(),
                        before.span,
                        file.display(),
                        rule.span
                    );
                    before.properties.extend(rule.properties);
                } else {
                    rules.insert(name, rule);
                }
            }
            for mut c in extra.tests {
                if let Some(prior) = tests.iter().find(|t| t.target == c.target) {
                    ensure!(
                        prior.compatible(&c),
                        "external signature mismatch for {}",
                        c.target
                    );
                }
                if let Some(prior) = tests.iter().find(|t| t.id == c.id) {
                    ensure!(
                        prior.expect == c.expect && prior.trap == c.trap && prior.args == c.args,
                        "conflicting tests at {}:{} and {}:{}",
                        path.display(),
                        prior.span,
                        file.display(),
                        c.span
                    );
                } else {
                    if tests.iter().any(|t| t.export == c.export) {
                        c.export = format!("test_{}", c.id);
                    }
                    tests.push(c);
                }
            }
        }
        if let Some(target) = self.target.as_deref() {
            source = None;
            code = None;
            production = if binary(target) {
                read(target)?
            } else {
                let text = fs::read_to_string(target)?;
                minimum = minimum.max(spec::minimum(&text)?);
                let build = compiler::snapshot(target, root, Some(&text))?;
                for (name, rule) in &build.rules {
                    if let Some(declared) = rules.get(name) {
                        ensure!(
                            declared.contract == rule.contract,
                            "conflicting contracts at {}:{} and {}:{}",
                            external.unwrap_or(path).display(),
                            declared.span,
                            target.display(),
                            rule.span
                        );
                    } else {
                        rules.insert(name.clone(), rule.clone());
                    }
                }
                code = Some(build.code_sha256);
                source = Some((target, text));
                build.wasm
            };
        }
        ensure!(
            self.emit || !production.is_empty(),
            "a compiled suite requires --target"
        );
        let bytes = if binary(path) {
            let data = read(path)?;
            minimum = minimum.max(host::metadata(&data)?.minimum);
            data
        } else {
            Case::normalize(&mut tests)?;
            if external.is_some() || self.target.is_some() {
                for (name, rule) in &rules {
                    generate::validate(name, rule, &tests)?;
                }
            }
            emit(&tests, minimum, &interface, &rules)?
        };
        let compiled_pair = binary(path)
            && self.target.as_deref().is_some_and(binary)
            && !self.coverage
            && minimum.is_none()
            && self.report.is_none()
            && self.compare.is_none();
        if let Some(base) = self.cache.directory().filter(|_| compiled_pair) {
            return self.cache.run(base, root, &bytes, &production);
        }
        self.cache.bypass(if compiled_pair {
            "disabled"
        } else {
            "requires an ordinary compiled suite and target"
        });
        let mut current = Report::new(tests, &bytes, &production, minimum, rules, code);
        if let Some(old) = self.compare {
            current.compare(serde_json::from_slice(&read(&old)?)?)?;
        }
        let mut status = 0;
        if let Some(output) = self.output {
            write(&output, &bytes)?;
        } else {
            let copy = if self.coverage || minimum.is_some() {
                let (file, text) =
                    source.context("required coverage unavailable: provide source")?;
                Some(
                    compiler::instrument(file, root, &text, &production)
                        .context("coverage unavailable")?,
                )
            } else {
                None
            };
            let run = host::measure(&bytes, &production, copy.as_ref(), minimum, &current.tests)?;
            status = u8::from(!run.passed);
            current.run = Some(serde_json::to_value(run)?);
        }
        if let Some(path) = self.report {
            write(&path, &serde_json::to_vec_pretty(&current)?)?;
        }
        Ok(status)
    }
}
