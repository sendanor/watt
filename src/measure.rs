//! Keep timing and profiling outside the production module.
mod abi;
mod bench;
mod declaration;
mod native;
mod pprof;
mod probes;
mod profile;
use crate::{binary, compiler, destination, host, read, source::spec, write};
use anyhow::{bail, ensure, Context, Result};
pub(crate) use bench::guest::{measure_guest, recheck_guest};
pub use probes::Locations;
pub(crate) use profile::{profile_guest, ProfileSources};
#[cfg(feature = "native-operator-profiles")]
pub(crate) use profile::{profile_operator_memory64, GuestProfile};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

// The existing portable profile rewriter reserves its first 1 MiB for
// raw module input (bootstrap/measure.watt). This is an implementation
// bound of profiling only, not a WATT language or execution memory limit.
pub(crate) const RAW_PROFILE_MAX_BYTES: usize = 1048576;

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Scalar {
    pub target: String,
    pub name: String,
    pub input: i32,
    pub expected: Option<i32>,
    pub range: [i32; 2],
}

// WATT-139 The guest compiler and C0 share declaration checks and the v2 harness format.
pub(crate) use declaration::Declaration;

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Fixed {
    target: String,
    name: String,
    signature: abi::Signature,
    args: Vec<String>,
    expected: Option<Vec<String>>,
}

// Keep the original scalar object and its field order, even in a mixed
// harness. Only other signatures have fixed inputs and exact bit strings.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum Case {
    Scalar(Scalar),
    Fixed(Fixed),
}

impl Case {
    fn name(&self) -> &str {
        match self {
            Self::Scalar(case) => &case.name,
            Self::Fixed(case) => &case.name,
        }
    }

    fn target(&self) -> &str {
        match self {
            Self::Scalar(case) => &case.target,
            Self::Fixed(case) => &case.target,
        }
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
        let name = case.name();
        ensure!(
            !name.is_empty() && name.len() <= 128 && !name.chars().any(char::is_control),
            located(index, "invalid benchmark name")
        );
        ensure!(
            names.insert(name),
            located(index, "duplicate benchmark name")
        );
        if let Case::Scalar(case) = case {
            ensure!(
                case.range[0] <= case.range[1],
                located(index, "reversed benchmark range")
            );
        }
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
        "(v128.const i32x4 0 1 -2 3)",
        "--arg",
        "-1",
    ];
    let (o, input) = options(true, args.map(String::from).into())?;
    assert_eq!(input.as_deref(), Some(Path::new("call.wasm")));
    assert_eq!(o.invoke.as_deref(), Some("sample"));
    assert_eq!(
        o.arguments,
        ["42", "-1", "(v128.const i32x4 0 1 -2 3)", "-1"]
    );
    Ok(())
}

pub fn cli(command: &str, args: Vec<String>) -> Result<u8> {
    let profile = command == "profile";
    let (o, input) = options(profile, args)?;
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
