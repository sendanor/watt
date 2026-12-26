use super::*;
use crate::{binary, compiler, host, read, source::spec, write};
use std::fs;
use std::path::{Path, PathBuf};

pub struct Options {
    pub emit: bool,
    pub coverage: bool,
    pub(crate) explicit_root: bool,
    pub target: Option<PathBuf>,
    pub output: Option<PathBuf>,
    pub external: Option<PathBuf>,
    pub report: Option<PathBuf>,
    pub compare: Option<PathBuf>,
    pub(crate) no_cache: bool,
    pub(crate) verify_cache: bool,
}

impl Options {
    pub fn run(self, path: &Path, workspace: compiler::Workspace<'_>) -> Result<u8> {
        let root = workspace.root;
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
        let inline_only = !binary(path)
            && !self.emit
            && !self.coverage
            && self.target.is_none()
            && self.external.is_none()
            && self.report.is_none()
            && self.compare.is_none();
        let source_cache = inline_only
            .then(|| {
                let verify = self.verify_cache
                    && std::env::var_os("WATT_BUILD_CACHE_DIR").is_some_and(|dir| !dir.is_empty());
                crate::build_cache::Options::from_host(self.no_cache, verify)
            })
            .transpose()?;
        let cache = crate::test_cache::Options::from_host(
            self.no_cache,
            self.verify_cache && !source_cache.as_ref().is_some_and(|cache| cache.enabled()),
        )?;
        let mut tests = vec![];
        let mut rules = Rules::new();
        let mut test_contracts = Rules::new();
        let mut production = vec![];
        let mut code = None;
        let mut source = None;
        let mut minimum = None;
        let mut external = self.external.as_deref();
        let mut replacement = self.target.as_deref();
        let mut standalone_source = None;
        let mut interface = BTreeMap::new();
        let read_source = |file: &Path| -> Result<String> {
            if self.explicit_root {
                let (entry, _) = compiler::scoped_entry(file, root)?;
                Ok(fs::read_to_string(entry)?)
            } else {
                Ok(fs::read_to_string(file)?)
            }
        };
        if binary(path) {
            ensure!(
                !self.emit && external.is_none(),
                "expected source for extraction"
            );
        } else {
            let text = read_source(path)?;
            minimum = spec::minimum(&text)?;
            if spec::is_suite(&text)? {
                ensure!(external.is_none(), "expected a single external suite");
                external = Some(path);
                standalone_source = Some(text);
            } else {
                if let Some(source_cache) = source_cache {
                    if !source_cache.enabled() {
                        source_cache.bypass("disabled");
                    } else if minimum.is_none() {
                        return compiler::source_test_artifacts(
                            path,
                            workspace,
                            &text,
                            source_cache,
                        )?
                        .run();
                    } else {
                        source_cache.bypass("required coverage");
                    }
                }
                // A source used in both roles must keep the same production
                // bytes as its inline cases, even across an atomic save.
                // Compare paths, not contents: two copies can link differently.
                if let Some(target) = replacement.filter(|p| !binary(p)) {
                    // Path equality would also accept "file/" and "file/."
                    // even though opening a regular file as a directory fails.
                    if path.as_os_str() == target.as_os_str()
                        || path
                            .canonicalize()
                            .ok()
                            .zip(target.canonicalize().ok())
                            .is_some_and(|(entry, other)| entry == other)
                    {
                        replacement = None;
                    }
                }
                let track_coverage = !self.emit
                    && replacement.is_none()
                    && (self.coverage || minimum.is_some() || external.is_some());
                let (build, revision) =
                    compiler::test_snapshot(path, workspace, &text, track_coverage)?;
                rules = build.rules;
                test_contracts = build.test_contracts;
                tests = build.tests;
                code = Some(build.code_sha256);
                production = build.wasm;
                source = Some((path, text, revision));
            }
        }
        if let Some(file) = external {
            // The coverage directive and cases in a standalone entry must
            // describe the same source, even if a save replaces the file.
            let text = if let Some(text) = standalone_source {
                text
            } else {
                let text = fs::read_to_string(file)?;
                minimum = minimum.max(spec::minimum(&text)?);
                text
            };
            let extra = spec::external(&text, &file.to_string_lossy())?;
            interface = extra.functions;
            if self.emit && !production.is_empty() {
                check_interface(&production, &interface)?;
            }
            // Keep implementation-only aliases out of a suite that never
            // imports them. An effect limit would otherwise require a binding.
            rules.extend(
                test_contracts
                    .into_iter()
                    .filter(|(name, _)| interface.contains_key(name)),
            );
            for (name, mut rule) in extra.rules {
                if let Some(before) = rules.get_mut(&name) {
                    ensure!(
                        before.contract == rule.contract,
                        "conflicting contracts at {}:{} and {}:{}",
                        before.origin.as_deref().unwrap_or(path).display(),
                        before.span,
                        file.display(),
                        rule.span
                    );
                    before.properties.extend(rule.properties);
                } else {
                    rule.origin = Some(file.to_owned());
                    rules.insert(name, rule);
                }
            }
            for mut c in extra.tests {
                if let Some(prior) = tests.iter().find(|t| t.target == c.target) {
                    ensure!(
                        prior.compatible(&c),
                        "external signature mismatch for {}",
                        crate::output::single_line(&c.target)
                    );
                }
                if let Some(prior) = tests.iter_mut().find(|t| t.id == c.id) {
                    ensure!(
                        prior.expect == c.expect
                            && prior.trap == c.trap
                            && prior.args == c.args
                            && prior.predicate == c.predicate,
                        "conflicting tests at {}:{} and {}:{}",
                        path.display(),
                        prior.span,
                        file.display(),
                        c.span
                    );
                    // One execution is enough for identical cases. Keep the
                    // generator's evidence in the report and saved suite.
                    if prior.generated.is_none() && c.generated.is_some() {
                        prior.generated = c.generated;
                        prior.file = c.file;
                        prior.span = c.span;
                    }
                } else {
                    if tests.iter().any(|t| t.export == c.export) {
                        c.export = format!("test_{}", c.id);
                    }
                    tests.push(c);
                }
            }
        }
        if let Some(target) = replacement {
            source = None;
            code = None;
            production = if binary(target) {
                let bytes = read(target)?;
                // A saved target can require coverage even when the suite
                // does not. Exclude such a pair from the outcome cache.
                minimum = minimum.max(host::metadata(&bytes)?.minimum);
                bytes
            } else {
                let text = read_source(target)?;
                minimum = minimum.max(spec::minimum(&text)?);
                // A saved suite can still require coverage when the
                // source target has no minimum of its own.
                let track_coverage =
                    !self.emit && (self.coverage || minimum.is_some() || binary(path));
                let (build, revision) =
                    compiler::test_snapshot(target, workspace, &text, track_coverage)?;
                let case_targets: std::collections::BTreeSet<_> =
                    tests.iter().map(|case| case.target.as_str()).collect();
                let additional = build.test_contracts.into_iter().filter(|(name, _)| {
                    interface.contains_key(name) || case_targets.contains(name.as_str())
                });
                for (name, rule) in build.rules.into_iter().chain(additional) {
                    if let Some(declared) = rules.get(&name) {
                        ensure!(
                            declared.contract == rule.contract,
                            "conflicting contracts at {}:{} and {}:{}",
                            declared.origin.as_deref().unwrap_or(path).display(),
                            declared.span,
                            rule.origin.as_deref().unwrap_or(target).display(),
                            rule.span
                        );
                    } else {
                        rules.insert(name, rule);
                    }
                }
                code = Some(build.code_sha256);
                source = Some((target, text, revision));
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
        if let Some(base) = cache.directory().filter(|_| compiled_pair) {
            return cache.run(base, root, &bytes, &production);
        }
        cache.bypass(if compiled_pair {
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
                let (file, text, revision) =
                    source.context("required coverage unavailable: provide source")?;
                let revision = revision.context("coverage source revision unavailable")?;
                Some(
                    compiler::instrument(file, workspace, &text, &production, revision)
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

fn check_interface(bytes: &[u8], interface: &BTreeMap<String, FuncType>) -> Result<()> {
    use wasmparser::{types::EntityType, Parser, Payload, Validator};

    // The target was validated by the compiler. Resolve its export types
    // without reading bodies, compiling machine code or instantiating it.
    let mut validator = Validator::new();
    for payload in Parser::new(0).parse_all(bytes) {
        let payload = payload?;
        if matches!(payload, Payload::CodeSectionStart { .. } | Payload::End(_)) {
            break;
        }
        validator.payload(&payload)?;
        if matches!(payload, Payload::ExportSection(_)) {
            break;
        }
    }
    let types = validator.types(0).context("missing target module")?;
    let exports: BTreeMap<_, _> = types
        .core_exports()
        .context("missing target exports")?
        .collect();
    for (name, expected) in interface {
        let actual = exports.get(name.as_str()).with_context(|| {
            format!(
                "missing binding target.{}",
                crate::output::single_line(name)
            )
        })?;
        match actual {
            EntityType::Func(id) if types[*id].unwrap_func() == expected => {}
            _ => bail!(
                "incompatible binding target.{}",
                crate::output::single_line(name)
            ),
        }
    }
    Ok(())
}
