//! Offline measurements are host operations. Never link a timer or profiler
//! into the module being shipped.
mod bench;
pub(crate) use bench::guest::{measure_guest, recheck_guest};
mod pprof;
mod probes;
mod profile;
pub use probes::Locations;
pub(crate) use profile::{profile_guest, ProfileSources};

use crate::{binary, compiler, destination, host, read, source::spec, write};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Case {
    pub target: String,
    pub name: String,
    pub input: i32,
    pub expected: Option<i32>,
    pub range: [i32; 2],
}

impl Case {
    // TODO WATT-033 Check argument and result types across benchmark targets and saved harnesses.
    pub fn bind(&mut self, name: &str, ty: &wasmparser::FuncType) -> Result<()> {
        use wasmparser::ValType::I32;
        ensure!(
            ty.params() == [I32] && ty.results() == [I32],
            "benchmark requires (i32) -> i32"
        );
        self.target = name.to_owned();
        Ok(())
    }
}

pub fn validate(cases: &[Case]) -> Result<()> {
    validate_cases(cases.iter(), |_, message| anyhow::Error::msg(message))
}

pub(crate) fn validate_cases<'a>(
    cases: impl ExactSizeIterator<Item = &'a Case>,
    located: impl Fn(usize, &'static str) -> anyhow::Error,
) -> Result<()> {
    const LIMIT: usize = 32;
    ensure!(cases.len() <= LIMIT, located(LIMIT, "too many benchmarks"));
    let mut names = BTreeSet::new();
    for (index, case) in cases.enumerate() {
        ensure!(
            !case.name.is_empty()
                && case.name.len() <= 128
                && !case.name.chars().any(char::is_control),
            located(index, "invalid benchmark name")
        );
        ensure!(
            names.insert(&case.name),
            located(index, "duplicate benchmark name")
        );
        ensure!(
            case.range[0] <= case.range[1],
            located(index, "reversed benchmark range")
        );
    }
    Ok(())
}

fn sha(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

#[derive(Default)]
struct Options {
    emit: bool,
    json: bool,
    no_sampling: bool,
    root: PathBuf,
    output: Option<PathBuf>,
    report: Option<PathBuf>,
    pprof: Option<PathBuf>,
    suite: Option<PathBuf>,
    target: Option<PathBuf>,
    baseline: Option<PathBuf>,
    previous: Option<PathBuf>,
    recheck: Option<PathBuf>,
    iterations: Option<u32>,
    samples: Option<u32>,
    seed: Option<u64>,
    limit: Option<u64>,
    invoke: Option<String>,
    arguments: Vec<String>,
}

impl Options {
    fn print(&self, value: &impl Serialize) -> Result<()> {
        let text = serde_json::to_string_pretty(value)?;
        if let Some(file) = &self.report {
            write(file, text.as_bytes())?;
        }
        if self.json {
            println!("{text}");
        }
        Ok(())
    }
}

fn options(profile: bool, args: Vec<String>) -> Result<(Options, Option<PathBuf>)> {
    let mut o = Options {
        root: ".".into(),
        ..Default::default()
    };
    let mut input = None;
    let mut args = args.into_iter();
    let mut flags = BTreeSet::new();
    while let Some(arg) = args.next() {
        // A profile argument owns exactly one argv entry. Keep signs, spaces
        // inside vector constants and repeated values until the export is known.
        if profile && arg == "--arg" {
            let value = args
                .next()
                .filter(|s| !s.is_empty() && !s.starts_with("--") && s != "-o")
                .context("missing value for --arg")?;
            o.arguments.push(value);
            continue;
        }
        ensure!(flags.insert(arg.clone()), "duplicate argument {arg}");
        let mut next = || {
            args.next()
                .with_context(|| format!("missing value for {arg}"))
        };
        match arg.as_str() {
            "--root" => o.root = next()?.into(),
            "--report" => o.report = Some(crate::output_path(&arg, next()?)?),
            "--json" => o.json = true,
            "--iterations" => o.iterations = Some(next()?.parse()?),
            "--invoke" if profile => o.invoke = Some(next()?),
            "--pprof" if profile => o.pprof = Some(crate::output_path(&arg, next()?)?),
            "--no-sampling" if profile => o.no_sampling = true,
            "--emit-wasm" if !profile => o.emit = true,
            "-o" if !profile => o.output = Some(crate::output_path(&arg, next()?)?),
            "--target" | "--impl" if !profile && o.target.is_none() => {
                o.target = Some(next()?.into())
            }
            "--suite" if !profile => o.suite = Some(next()?.into()),
            "--baseline" if !profile => o.baseline = Some(next()?.into()),
            "--baseline-target" if !profile => o.previous = Some(next()?.into()),
            "--recheck" if !profile => o.recheck = Some(next()?.into()),
            "--max-ns" if !profile => o.limit = Some(next()?.parse()?),
            "--samples" if !profile => o.samples = Some(next()?.parse()?),
            "--seed" if !profile => o.seed = Some(next()?.parse()?),
            _ if !arg.starts_with('-') && input.is_none() => input = Some(PathBuf::from(arg)),
            _ => bail!("unexpected argument {arg}"),
        }
    }
    Ok((o, input))
}

#[test]
fn profile_operands_keep_order_spelling_and_multiplicity() -> Result<()> {
    let args = [
        "--arg",
        "42",
        "call.wasm",
        "--arg",
        "-1",
        "--invoke",
        "sample",
        "--arg",
        "i32x4 0 1 -2 3",
        "--arg",
        "-1",
    ];
    let (o, input) = options(true, args.map(String::from).into())?;
    assert_eq!(input.as_deref(), Some(Path::new("call.wasm")));
    assert_eq!(o.invoke.as_deref(), Some("sample"));
    assert_eq!(o.arguments, ["42", "-1", "i32x4 0 1 -2 3", "-1"]);
    Ok(())
}

pub fn cli(command: &str, args: Vec<String>) -> Result<u8> {
    let profile = command == "profile";
    let (o, input) = options(profile, args)?;
    // The existing report can only describe () -> i32. Never run a
    // different workload while its arguments would be absent from the report.
    ensure!(
        o.arguments.is_empty(),
        "profile --arg requires typed reports"
    );
    let mut outputs = Vec::new();
    for file in [&o.output, &o.pprof, &o.report].into_iter().flatten() {
        let dest = destination(file)?;
        crate::protect_output(file, &dest)?;
        ensure!(!outputs.contains(&dest), "use distinct measurement outputs");
        for src in [
            &input,
            &o.suite,
            &o.target,
            &o.previous,
            &o.recheck,
            &o.baseline,
        ]
        .into_iter()
        .flatten()
        {
            ensure!(dest != destination(src)?, "refusing to overwrite input");
        }
        outputs.push(dest);
    }
    let workspace = compiler::Workspace {
        root: &o.root,
        outputs: &outputs,
    };
    if profile {
        return profile::run(
            input.as_deref().context("missing profile input")?,
            &o,
            workspace,
        );
    }
    bench::run(input.as_deref(), &o, workspace)
}
