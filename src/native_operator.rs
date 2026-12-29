//! Explicit local operator profile transport. This is not a request path for
//! the normal CLI, a source compiler, an agent, Studio, MCP or a guest child.
use crate::RequestedWasmProfile;
use anyhow::{bail, ensure, Context, Result};
use std::path::Path;
use std::process::ExitCode;

// Closed list of independently reviewed operator profiles. Future proposals
// need their own variant and engine gate, not a broader generic grant.
#[derive(Clone, Copy)]
pub(crate) enum OperatorProfile {
    RelaxedSimd,
}

// No constructor outside this module, serialization, clone or ambient
// global. Consume exactly these validated operation inputs once.
pub(crate) struct OperatorRun<'a> {
    bytes: &'a [u8],
    name: &'a str,
    profile: OperatorProfile,
}

impl<'a> OperatorRun<'a> {
    pub(crate) fn into_parts(self) -> (&'a [u8], &'a str, OperatorProfile) {
        (self.bytes, self.name, self.profile)
    }
}

const HELP: &str = "watt-native-profile · Local operator-only WebAssembly execution\n\nUsage: watt-native-profile run FILE.wasm --wasm-profile relaxed-simd [--invoke NAME]\n\nUses a fresh native engine and store, existing fuel and memory grants, and no host, disk, WASI, Git or AI capabilities. Relaxed results are not reusable deterministic evidence. No build, test, proof, benchmark or profiling transport.";

fn execute(args: &[String]) -> Result<u8> {
    // This identity is fixed by Cargo at compilation, never by argv[0], a
    // filename, environment variable, guest data or a request-supplied flag.
    ensure!(
        env!("CARGO_BIN_NAME") == "watt-native-profile",
        "operator profile authority requires the dedicated local executable"
    );
    if args == ["--help"] || args == ["help"] {
        println!("{HELP}");
        return Ok(0);
    }
    let [command, file, option, requested, rest @ ..] = args else {
        bail!("expected a pure native .wasm run with an explicit operator profile");
    };
    ensure!(
        command == "run"
            && !file.starts_with('-')
            && option == "--wasm-profile"
            && crate::binary(Path::new(file)),
        "expected a pure native .wasm run with an explicit operator profile"
    );
    // A second profile is a conflict, not a fallback. An export name that
    // itself starts with a dash is still the separate --invoke operand.
    ensure!(
        !rest.first().is_some_and(|flag| flag == "--wasm-profile")
            && !matches!(rest, [flag, _, next, ..] if flag == "--invoke" && next == "--wasm-profile"),
        "duplicate argument --wasm-profile"
    );
    let profile = match RequestedWasmProfile::parse(requested)? {
        RequestedWasmProfile::RelaxedSimd => OperatorProfile::RelaxedSimd,
        RequestedWasmProfile::Deterministic => {
            bail!("use ordinary watt for the deterministic profile")
        }
    };
    let name = match rest {
        [] => "main",
        [flag, name] if flag == "--invoke" => name,
        _ => bail!("operator profile requires a pure native .wasm run without host or disk grants"),
    };
    // Parse the entire closed operation before reading bytes, creating an
    // engine, loading a workspace or entering any ordinary cache.
    let bytes = crate::read(Path::new(file))?;
    let grant = OperatorRun {
        bytes: &bytes,
        name,
        profile,
    };
    println!("{}", crate::host::run_operator(grant)?);
    Ok(0)
}

pub(crate) fn main() -> ExitCode {
    let args = std::env::args_os()
        .skip(1)
        .map(|arg| {
            arg.into_string()
                .ok()
                .context("expected UTF-8 command arguments")
        })
        .collect::<Result<Vec<_>>>();
    match crate::output::finish(args.and_then(|args| execute(&args))) {
        Ok(status) => ExitCode::from(status),
        Err(error) => ExitCode::from(crate::output::command_error(&error, None)),
    }
}
