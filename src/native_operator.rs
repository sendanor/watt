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
    // A pure byte grant never authorizes source compilation or WASI.
    Gc,
}

pub(crate) enum OperatorOperation<'a> {
    Pure {
        name: &'a str,
        profile: OperatorProfile,
    },
    // Only the explicit exception profile has a direct WASI operation.
    ExceptionWasi {
        name: &'a Path,
        args: &'a [String],
    },
    // Only the explicit memory64 profile has a measurement operation.
    Memory64Profile {
        name: &'a str,
        args: Vec<String>,
        iterations: u32,
        sample: bool,
    },
}
pub(crate) enum OperatorResult {
    Scalar(i32),
    Command(u8),
    Profile(crate::measure::GuestProfile),
}

// No constructor outside this module, serialization, clone or ambient
// global. Consume exactly these validated operation inputs once.
pub(crate) struct OperatorRun<'a> {
    bytes: &'a [u8],
    operation: OperatorOperation<'a>,
}

impl<'a> OperatorRun<'a> {
    pub(crate) fn into_parts(self) -> (&'a [u8], OperatorOperation<'a>) {
        (self.bytes, self.operation)
    }
}

const HELP: &str = "watt-native-profile · Local operator-only WebAssembly execution\n\nUsage: watt-native-profile run FILE.wasm --wasm-profile relaxed-simd [--invoke NAME]\n       watt-native-profile run SOURCE|FILE.wasm --wasm-profile gc [--invoke NAME]\n       watt-native-profile run FILE.wasm --wasm-profile memory64 [--invoke NAME]\n       watt-native-profile profile FILE.wasm --wasm-profile memory64 [--invoke NAME] [--arg VALUE] [--iterations N] [--no-sampling]\n       watt-native-profile run SOURCE|FILE.wasm --wasm-profile exceptions [--invoke NAME]\n       watt-native-profile run FILE.wasm --wasm-profile exceptions --wasi [-- ARGS...]\n\nGC source runs compile local .wat or .watt files in memory on Linux.\nFresh native engine and store, existing fuel and memory grants. No host root, disk, Git, AI or shell capabilities. WASI is supported only for explicit exceptions with no filesystem preopens. Relaxed results are not reusable deterministic evidence. Only the memory64 profile admits raw measured execution with a JSON report on stdout. No build, test, proof, benchmark or output file transport.";

// This is a separate operation grant, not permission to measure arbitrary
// selected profiles. Reject every option outside the raw profile grammar
// before any file read or engine construction.
fn profile_operation(rest: &[String]) -> Result<OperatorOperation<'_>> {
    let mut name = None;
    let mut iterations = None;
    let mut arguments = Vec::new();
    let mut sample = true;
    let mut rest = rest.iter();
    while let Some(flag) = rest.next() {
        match flag.as_str() {
            "--invoke" => {
                ensure!(name.is_none(), "duplicate argument --invoke");
                name = Some(rest.next().context("missing value for --invoke")?.as_str());
            }
            "--arg" => {
                let value = rest
                    .next()
                    .filter(|value| !value.is_empty() && !value.starts_with("--") && *value != "-o")
                    .context("missing value for --arg")?;
                arguments.push(value.to_owned());
            }
            "--iterations" => {
                ensure!(iterations.is_none(), "duplicate argument --iterations");
                let n = rest
                    .next()
                    .context("missing value for --iterations")?
                    .parse::<u32>()?;
                ensure!((1..=100).contains(&n), "expected 1..100 profile iterations");
                iterations = Some(n);
            }
            "--no-sampling" => {
                ensure!(sample, "duplicate argument --no-sampling");
                sample = false;
            }
            "--wasm-profile" => bail!("duplicate argument --wasm-profile"),
            _ => bail!("unsupported memory64 operator profile argument"),
        }
    }
    Ok(OperatorOperation::Memory64Profile {
        name: name.unwrap_or("main"),
        args: arguments,
        iterations: iterations.unwrap_or(1),
        sample,
    })
}

// The operator passes one exact immutable bounded raw input to the
// profiler. Do not read an unbounded file or follow a second pathname.
// Linux O_PATH pins the selected inode without opening a device or waiting
// for a FIFO writer. A descriptor-backed regular-file open cannot race a
// replacement at the original name into a different file.
#[cfg(target_os = "linux")]
fn pin_profile_input(path: &Path) -> Result<std::fs::File> {
    use rustix::fs::{open, Mode, OFlags};
    let descriptor = open(path, OFlags::PATH | OFlags::CLOEXEC, Mode::empty())
        .with_context(|| format!("read {}", path.display()))?;
    Ok(descriptor.into())
}

#[cfg(target_os = "linux")]
fn read_profile_bytes_from_pin(path: &Path, pin: std::fs::File) -> Result<Vec<u8>> {
    use std::os::fd::AsRawFd;
    // Keep the pin alive until both the descriptor and the pathname have
    // been rechecked after the bounded read.
    read_profile_snapshot(path, pin.metadata(), &|| {
        std::fs::File::open(format!("/proc/self/fd/{}", pin.as_raw_fd()))
    })
}

#[cfg(target_os = "linux")]
fn read_profile_snapshot(
    path: &Path,
    metadata: std::io::Result<std::fs::Metadata>,
    reopen: &dyn Fn() -> std::io::Result<std::fs::File>,
) -> Result<Vec<u8>> {
    let expected = metadata?;
    ensure!(expected.is_file(), "expected a regular profile input");
    ensure!(
        expected.len() > 0 && expected.len() <= crate::measure::RAW_PROFILE_MAX_BYTES as u64,
        "invalid profile size or iterations"
    );
    check_profile_name(path, &expected)?;
    let file = reopen().context("open pinned profile input")?;
    read_profile_content(path, &expected, &mut &file, &|| file.metadata())
}

#[cfg(target_os = "linux")]
fn same_profile_file(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    a.is_file()
        && b.is_file()
        && a.dev() == b.dev()
        && a.ino() == b.ino()
        && a.len() == b.len()
        && a.mtime() == b.mtime()
        && a.mtime_nsec() == b.mtime_nsec()
        && a.ctime() == b.ctime()
        && a.ctime_nsec() == b.ctime_nsec()
}

#[cfg(target_os = "linux")]
fn check_profile_name(path: &Path, expected: &std::fs::Metadata) -> Result<()> {
    let named = std::fs::metadata(path).context("profile input changed")?;
    ensure!(same_profile_file(expected, &named), "profile input changed");
    Ok(())
}

#[cfg(target_os = "linux")]
fn read_profile_content(
    path: &Path,
    expected: &std::fs::Metadata,
    file: &mut dyn std::io::Read,
    metadata: &dyn Fn() -> std::io::Result<std::fs::Metadata>,
) -> Result<Vec<u8>> {
    use std::io::Read;
    let verify = || -> Result<()> {
        ensure!(
            same_profile_file(expected, &metadata()?),
            "profile input changed"
        );
        check_profile_name(path, expected)
    };
    verify()?;
    let mut bytes = Vec::new();
    file.take(crate::measure::RAW_PROFILE_MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 == expected.len()
            && bytes.len() <= crate::measure::RAW_PROFILE_MAX_BYTES,
        "invalid profile size or iterations"
    );
    verify()?;
    Ok(bytes)
}

fn read_profile_bytes(path: &Path) -> Result<Vec<u8>> {
    #[cfg(target_os = "linux")]
    {
        read_profile_bytes_from_pin(path, pin_profile_input(path)?)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = path;
        bail!("native operator memory64 measurement requires a supported nonblocking regular-file input platform (currently Linux with procfs)")
    }
}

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
        matches!(command.as_str(), "run" | "profile")
            && !file.starts_with('-')
            && option == "--wasm-profile",
        "expected a native run or profile with an explicit operator profile"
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
        RequestedWasmProfile::Gc => {
            ensure!(
                crate::binary(path)
                    || matches!(
                        path.extension().and_then(|v| v.to_str()),
                        Some("wat" | "watt")
                    ),
                "gc requires a pure native .wasm, .wat or .watt run"
            );
            OperatorProfile::Gc
        }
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
    let operation = if command == "profile" {
        ensure!(
            matches!(profile, OperatorProfile::Memory64),
            "only memory64 authorizes the selected native profile operation"
        );
        profile_operation(rest)?
    } else {
        match rest {
        [] => OperatorOperation::Pure { name: "main", profile },
        [flag, name] if flag == "--invoke" => OperatorOperation::Pure { name, profile },
        [flag] if flag == "--wasi" && matches!(profile, OperatorProfile::Exceptions) && crate::binary(path) => {
            OperatorOperation::ExceptionWasi { name: path, args: &[] }
        }
        [flag, delimiter, guest @ ..] if flag == "--wasi" && delimiter == "--"
            && matches!(profile, OperatorProfile::Exceptions) && crate::binary(path) => {
            OperatorOperation::ExceptionWasi { name: path, args: guest }
        }
        _ => bail!("operator profile requires a pure native run or approved direct WASI command without host or disk grants"),
    }
    };
    // Parse the entire closed operation before reading bytes, creating an
    // engine, loading a workspace or entering any ordinary cache. The
    // existing source compiler stays deterministic and receives no operator
    // execution capability; only its exact result is authorized for this run.
    let bytes = if command == "profile" {
        read_profile_bytes(path)?
    } else if crate::binary(path) {
        crate::read(path)?
    } else if matches!(profile, OperatorProfile::Gc) {
        // A selected source operation produces bytes for this invocation
        // only. Never hand GC input to the ordinary workspace or cache.
        crate::compiler::build_gc_source(path)?
    } else {
        crate::load(path, Path::new("."))?
    };
    let grant = OperatorRun {
        bytes: &bytes,
        operation,
    };
    match crate::host::run_operator(grant)? {
        OperatorResult::Scalar(value) => {
            println!("{value}");
            Ok(0)
        }
        OperatorResult::Command(status) => Ok(status),
        OperatorResult::Profile(report) => {
            report.print();
            Ok(0)
        }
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

#[cfg(test)]
mod tests {
    fn gc(bytes: &[u8], name: &str) -> anyhow::Result<i32> {
        let grant = super::OperatorRun {
            bytes,
            operation: super::OperatorOperation::Pure {
                name,
                profile: super::OperatorProfile::Gc,
            },
        };
        scalar(crate::host::run_operator(grant)?)
    }

    fn scalar(result: super::OperatorResult) -> anyhow::Result<i32> {
        let super::OperatorResult::Scalar(value) = result else {
            anyhow::bail!("unexpected non-scalar GC result");
        };
        Ok(value)
    }

    #[test]
    fn gc_grant_runs_only_checked_local_source_graphs() {
        use crate::compiler::selected_gc_source;
        use std::{collections::BTreeMap, path::PathBuf};

        let library = r#"(module
            (rec (type $A (struct)) (type $F (func (result i32))))
            (func (export "value") (type $F) i32.const 42))"#;
        let entry = r#"(module
            (rec (type $A (struct)) (type $F (func (result i32))))
            (import-source "../lib/value.watt" "value" (func $v (type $F)))
            (global $g (ref $F) (ref.func $v))
            (func (export "main") (result i32) global.get $g call_ref $F))"#;
        let compile = |name: &str, source: &str| {
            let files = BTreeMap::from([
                (PathBuf::from("src/main.watt"), source),
                (PathBuf::from("lib/value.watt"), library),
            ]);
            selected_gc_source(name, &files)
        };
        let file = "src/main.watt";
        let bytes = compile(file, entry).unwrap();
        crate::compiler::validate_for_build(&bytes).unwrap();
        let denied = crate::compiler::validate(&bytes).unwrap_err();
        assert_eq!(
            denied.downcast_ref::<crate::host::Rejection>().unwrap().0,
            "WebAssembly GC is not supported by the Wasmtime runtime"
        );
        assert_eq!(gc(&bytes, "main").unwrap(), 42);

        // A failed source check cannot mint a raw operator request. Even
        // a real file outside the selected buffers may not be opened.
        for (path, text, reason) in [
            (
                "../src/main.watt",
                entry.to_owned(),
                "invalid GC source entry",
            ),
            ("other.watt", entry.to_owned(), "outside selection"),
            (
                file,
                entry.replace("../lib/value.watt", "../../value.watt"),
                "invalid workspace import path",
            ),
            (
                file,
                entry.replace("../lib/value.watt", "../Cargo.toml"),
                "source unavailable: Cargo.toml",
            ),
            (
                file,
                entry.replace("(struct)", "(struct (field i32))"),
                "different recursive type identity",
            ),
            (
                file,
                entry.replace(
                    "global.get $g",
                    "(effects) i32.const 1 ref.i31 drop global.get $g",
                ),
                "GC_EFFECTS_UNSUPPORTED:",
            ),
        ] {
            let error = compile(path, &text).unwrap_err();
            assert!(format!("{error:#}").contains(reason), "{error:#}");
        }

        // Ordinary imports stay in the linked bytes. The pure operator
        // must independently reject them instead of resolving a capability.
        let imported = entry.replace("(global $g", r#"(import "env" "f" (func)) (global $g"#);
        let denied = gc(&compile(file, &imported).unwrap(), "main").unwrap_err();
        assert!(denied.to_string().contains("import-free"), "{denied:#}");
        assert_eq!(compile(file, entry).unwrap(), bytes);
    }

    #[test]
    fn gc_grant_uses_fresh_raw_instances_and_preserves_cast_traps() {
        let bytes = wat::parse_str(include_str!("../tests/gc/tree.wat.txt")).unwrap();
        assert_eq!(gc(&bytes, "nullable").unwrap(), 1);
        assert_eq!(
            gc(&bytes, "wrong_type")
                .unwrap_err()
                .downcast_ref::<wasmtime::Trap>(),
            Some(&wasmtime::Trap::CastFailure)
        );
        let mutable = wat::parse_str(
            r#"(module
            (global $n (mut i32) (i32.const 41))
            (func (export "next") (result i32)
              global.get $n i32.const 1 i32.add global.set $n
              global.get $n ref.i31 i31.get_s))"#,
        )
        .expect("assemble the GC fixture");
        assert_eq!(gc(&mutable, "next").unwrap(), 42);
        assert_eq!(gc(&mutable, "next").unwrap(), 42);
    }

    #[test]
    fn gc_grant_checks_the_scalar_boundary_before_start() {
        // A command exit status must never count as a scalar export.
        assert_eq!(
            scalar(super::OperatorResult::Command(42))
                .unwrap_err()
                .to_string(),
            "unexpected non-scalar GC result"
        );
        let bytes = wat::parse_str(
            r#"(module
            (func $stop unreachable) (start $stop)
            (func (export "ref") (result (ref i31)) i32.const 1 ref.i31)
            (func (export "ok") (result i32) i32.const 42))"#,
        )
        .expect("assemble the GC fixture");
        for name in ["missing", "ref"] {
            let error = gc(&bytes, name).unwrap_err();
            assert!(error.is::<crate::host::Rejection>(), "{error:#}");
            assert!(error.to_string().contains("() -> i32"));
        }
        assert_eq!(
            gc(&bytes, "ok")
                .unwrap_err()
                .downcast_ref::<wasmtime::Trap>(),
            Some(&wasmtime::Trap::UnreachableCodeReached)
        );
        let imported = wat::parse_str(
            r#"(module (import "host" "f" (func))
            (func (export "main") (result i32) i32.const 42))"#,
        )
        .expect("assemble the GC fixture");
        assert!(gc(&imported, "main")
            .unwrap_err()
            .to_string()
            .contains("import-free"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn profile_input_rejects_fifo_and_replaced_path_without_reading_replacement() {
        use rustix::fs::{mkfifoat, Mode, CWD};
        use std::{
            fs,
            os::unix::fs::{symlink, DirBuilderExt},
            sync::mpsc,
            time::Duration,
        };

        let root = std::env::temp_dir().join(format!(
            "watt-profile-pin-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
        struct Scratch(std::path::PathBuf);
        impl Drop for Scratch {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let scratch = Scratch(root);
        let path = scratch.0.join("regular.wasm");
        fs::write(&path, b"captured").unwrap();
        assert_eq!(super::read_profile_bytes(&path).unwrap(), b"captured");
        for size in [0, crate::measure::RAW_PROFILE_MAX_BYTES as u64 + 1] {
            let input = scratch.0.join(format!("size-{size}.wasm"));
            fs::File::create(&input).unwrap().set_len(size).unwrap();
            assert_eq!(
                super::read_profile_bytes(&input).unwrap_err().to_string(),
                "invalid profile size or iterations"
            );
        }
        let alias = scratch.0.join("alias.wasm");
        symlink(&path, &alias).unwrap();
        assert_eq!(super::read_profile_bytes(&alias).unwrap(), b"captured");
        let fifo = scratch.0.join("fifo.wasm");
        mkfifoat(CWD, &fifo, Mode::RUSR | Mode::WUSR).unwrap();
        let fifo_alias = scratch.0.join("fifo-link.wasm");
        symlink(&fifo, &fifo_alias).unwrap();
        // A regression must fail quickly instead of hanging the suite on
        // a FIFO with no writer. No external process or writer is needed.
        for input in [fifo, fifo_alias] {
            let (send, receive) = mpsc::channel();
            let worker = std::thread::spawn(move || {
                let _ = send.send(super::read_profile_bytes(&input));
            });
            let result = receive
                .recv_timeout(Duration::from_secs(2))
                .expect("profile input blocked on a FIFO");
            worker.join().expect("profile input worker panicked");
            assert_eq!(
                result.unwrap_err().to_string(),
                "expected a regular profile input"
            );
        }
        // The metadata lookup and the descriptor reopen can fail separately.
        // Never substitute another pathname or release partial bytes.
        let missing = scratch.0.join("missing");
        let open_missing = || fs::File::open(&missing);
        let error =
            super::read_profile_snapshot(&path, fs::metadata(&missing), &open_missing).unwrap_err();
        assert_eq!(
            error.downcast_ref::<std::io::Error>().unwrap().kind(),
            std::io::ErrorKind::NotFound
        );
        let error =
            super::read_profile_snapshot(&path, fs::metadata(&path), &open_missing).unwrap_err();
        assert_eq!(error.to_string(), "open pinned profile input");
        let error = super::read_profile_snapshot(&path, fs::metadata(&path), &|| {
            fs::OpenOptions::new().write(true).open(&path)
        })
        .unwrap_err();
        assert_eq!(
            error
                .downcast_ref::<std::io::Error>()
                .unwrap()
                .raw_os_error(),
            Some(rustix::io::Errno::BADF.raw_os_error())
        );

        let expected = fs::metadata(&path).unwrap();
        let mut file = fs::File::open(&path).unwrap();
        let error =
            super::read_profile_content(&path, &expected, &mut file, &|| fs::metadata(&missing))
                .unwrap_err();
        assert_eq!(
            error.downcast_ref::<std::io::Error>().unwrap().kind(),
            std::io::ErrorKind::NotFound
        );
        // The alias is valid on entry and disappears only after the
        // complete payload was read, just before the second identity check.
        let checks = std::cell::Cell::new(0);
        let error = super::read_profile_content(&alias, &expected, &mut file, &|| {
            let count = checks.get() + 1;
            checks.set(count);
            if count == 2 {
                fs::remove_file(&alias).unwrap();
            }
            fs::metadata(&path)
        })
        .unwrap_err();
        assert_eq!(checks.get(), 2);
        assert_eq!(error.to_string(), "profile input changed");
        assert_eq!(
            std::io::Seek::stream_position(&mut file).unwrap(),
            expected.len()
        );

        let pinned = super::pin_profile_input(&path).unwrap();
        let old = scratch.0.join("old.wasm");
        fs::rename(&path, &old).unwrap();
        fs::write(&path, b"replacement").unwrap();
        let error = super::read_profile_bytes_from_pin(&path, pinned).unwrap_err();
        assert_eq!(error.to_string(), "profile input changed");
        assert_eq!(fs::read(&old).unwrap(), b"captured");
        assert_eq!(fs::read(&path).unwrap(), b"replacement");
    }
    #[test]
    fn feature_on_ordinary_identity_cannot_construct_operator_authority() {
        // Cargo's unit target is the ordinary watt binary even with the
        // companion feature enabled. Call the exact production parser.
        let error = super::execute(&["--help".into()]).unwrap_err();
        assert_eq!(
            error.to_string(),
            "operator profile authority requires the dedicated local executable"
        );
    }

    #[test]
    fn gc_grant_checks_typed_alias_writes_and_store_bounds() {
        use wasmtime::Trap;

        // Only the write index varies. Reading slot zero distinguishes a
        // failed array store from a successful store leaving that slot null.
        let source = r#"(module
          (type $Cell (struct (field $value (mut i32))))
          (type $Slots (array (mut (ref null $Cell))))
          (type $Write (func (param (ref $Cell))))
          (func $write (type $Write) (param $item (ref $Cell))
            local.get $item i32.const 42 struct.set $Cell $value)
          (elem declare func $write)
          (func $through_alias (param $index i32) (result i32)
            (local $cell (ref $Cell)) (local $slots (ref $Slots))
            i32.const 7 struct.new $Cell local.set $cell
            i32.const 2 array.new_default $Slots local.set $slots
            local.get $slots local.get $index local.get $cell array.set $Slots
            local.get $cell ref.func $write call_ref $Write
            local.get $slots i32.const 0 array.get $Slots struct.get $Cell $value)
          (func (export "alias") (result i32) i32.const 0 call $through_alias)
          (func (export "null") (result i32) i32.const 1 call $through_alias)
          (func (export "end") (result i32) i32.const 2 call $through_alias)
          (func (export "negative") (result i32) i32.const -1 call $through_alias))"#;
        let bytes = wat::parse_str(source).unwrap();
        assert_eq!(gc(&bytes, "alias").unwrap(), 42);
        for (entry, trap) in [
            ("null", Trap::NullReference),
            ("end", Trap::ArrayOutOfBounds),
            ("negative", Trap::ArrayOutOfBounds),
        ] {
            let error = gc(&bytes, entry).unwrap_err();
            assert_eq!(
                error.downcast_ref::<Trap>(),
                Some(&trap),
                "{entry}: {error:#}"
            );
        }
        let denied = crate::host::run(&bytes, "alias").unwrap_err();
        assert!(
            format!("{denied:#}").contains("GC is not supported"),
            "{denied:#}"
        );

        // Assemble each variant first. Neither a parser failure nor an
        // execution trap can stand in for rejection by the grant validator.
        for (from, to, reason) in [
            (
                "struct.set $Cell $value",
                "struct.set $Cell 1",
                "field index out of bounds",
            ),
            ("i32.const 42", "i64.const 42", "type mismatch"),
            ("(mut i32)", "i32", "struct field is immutable"),
            (
                "(mut (ref null $Cell))",
                "(ref null $Cell)",
                "array is immutable",
            ),
        ] {
            let invalid = wat::parse_str(source.replace(from, to)).unwrap();
            let error = gc(&invalid, "alias").unwrap_err();
            let message = error.to_string();
            assert!(
                message.starts_with("invalid WebAssembly or unsupported GC feature:")
                    && message.contains(reason),
                "{from}: {error:#}"
            );
        }
    }

    #[test]
    fn gc_grant_and_memory64_cannot_be_combined() {
        use wasmparser::{Validator, WasmFeatures as F};

        // Use a real wide memory and only scalar signatures so each grant
        // reaches the check for the other proposal on exactly the same bytes.
        let bytes = wat::parse_str(
            r#"(module (memory i64 1)
          (func (export "main") (result i32) i32.const 42 ref.i31 i31.get_s))"#,
        )
        .expect("assemble the GC fixture");
        Validator::new_with_features(F::WASM2 | F::FUNCTION_REFERENCES | F::GC | F::MEMORY64)
            .validate_all(&bytes)
            .unwrap();
        let error = gc(&bytes, "main").unwrap_err();
        assert!(
            error
                .to_string()
                .contains("memory64 must be enabled for 64-bit memories"),
            "{error:#}"
        );
        let wide = super::OperatorRun {
            bytes: &bytes,
            operation: super::OperatorOperation::Pure {
                name: "main",
                profile: super::OperatorProfile::Memory64,
            },
        };
        let error = crate::host::run_operator(wide)
            .err()
            .expect("Memory64 accepted a GC instruction");
        assert!(
            format!("{error:#}").contains("gc support is not enabled"),
            "{error:#}"
        );
    }
}
