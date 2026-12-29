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
    Exceptions,
    Memory64,
}

pub(crate) enum OperatorOperation<'a> {
    Pure { name: &'a str },
    Wasi { name: &'a Path, args: &'a [String] },
}
pub(crate) enum OperatorResult {
    Scalar(i32),
    Command(u8),
}

// No constructor outside this module, serialization, clone or ambient
// global. Consume exactly these validated operation inputs once.
pub(crate) struct OperatorRun<'a> {
    bytes: &'a [u8],
    operation: OperatorOperation<'a>,
    profile: OperatorProfile,
}

impl<'a> OperatorRun<'a> {
    pub(crate) fn into_parts(self) -> (&'a [u8], OperatorOperation<'a>, OperatorProfile) {
        (self.bytes, self.operation, self.profile)
    }
}

const HELP: &str = "watt-native-profile · Local operator-only WebAssembly execution\n\nUsage: watt-native-profile run FILE.wasm --wasm-profile relaxed-simd [--invoke NAME]\n       watt-native-profile run FILE.wasm --wasm-profile memory64 [--invoke NAME]\n       watt-native-profile run SOURCE|FILE.wasm --wasm-profile exceptions [--invoke NAME]\n       watt-native-profile run FILE.wasm --wasm-profile exceptions --wasi [-- ARGS...]\n\nFresh native engine and store, existing fuel and memory grants. No host root, disk, Git, AI or shell capabilities. WASI is supported only for explicit exceptions with no filesystem preopens. Relaxed results are not reusable deterministic evidence. No build, test, proof, benchmark or profiling transport.";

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
        bail!("expected a native run with an explicit operator profile");
    };
    ensure!(
        command == "run" && !file.starts_with('-') && option == "--wasm-profile",
        "expected a native run with an explicit operator profile"
    );
    let path = Path::new(file);
    // Duplicate request selection is always a conflict, not a fallback.
    // The --invoke operand and arguments after WASI's -- remain data.
    ensure!(
        !rest.first().is_some_and(|flag| flag == "--wasm-profile")
            && !matches!(rest, [flag, _, next, ..] if flag == "--invoke" && next == "--wasm-profile")
            && !matches!(rest, [flag, next, ..] if flag == "--wasi" && next == "--wasm-profile"),
        "duplicate argument --wasm-profile"
    );
    let profile = match RequestedWasmProfile::parse(requested)? {
        RequestedWasmProfile::RelaxedSimd => {
            ensure!(
                crate::binary(path),
                "expected a pure native .wasm run with an explicit operator profile"
            );
            OperatorProfile::RelaxedSimd
        }
        RequestedWasmProfile::Exceptions => OperatorProfile::Exceptions,
        RequestedWasmProfile::Memory64 => {
            ensure!(
                crate::binary(path),
                "memory64 requires a pure native .wasm run"
            );
            OperatorProfile::Memory64
        }
        RequestedWasmProfile::Deterministic => {
            bail!("use ordinary watt for the deterministic profile")
        }
    };
    let operation = match rest {
        [] => OperatorOperation::Pure { name: "main" },
        [flag, name] if flag == "--invoke" => OperatorOperation::Pure { name },
        [flag] if flag == "--wasi" && matches!(profile, OperatorProfile::Exceptions) && crate::binary(path) => {
            OperatorOperation::Wasi { name: path, args: &[] }
        }
        [flag, delimiter, guest @ ..] if flag == "--wasi" && delimiter == "--"
            && matches!(profile, OperatorProfile::Exceptions) && crate::binary(path) => {
            OperatorOperation::Wasi { name: path, args: guest }
        }
        _ => bail!("operator profile requires a pure native run or approved direct WASI command without host or disk grants"),
    };
    // Parse the entire closed operation before reading bytes, creating an
    // engine, loading a workspace or entering any ordinary cache. The
    // existing source compiler stays deterministic and receives no operator
    // execution capability; only its exact result is authorized for this run.
    let bytes = if crate::binary(path) {
        crate::read(path)?
    } else {
        crate::load(path, Path::new("."))?
    };
    let grant = OperatorRun {
        bytes: &bytes,
        operation,
        profile,
    };
    match crate::host::run_operator(grant)? {
        OperatorResult::Scalar(value) => {
            println!("{value}");
            Ok(0)
        }
        OperatorResult::Command(status) => Ok(status),
    }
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
