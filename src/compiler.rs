//! Static linking for C0. Libraries may define functions and use other source
//! libraries. The entry module owns the state and the native import namespace.
use crate::source::{self, display_span, Input, Span};
use crate::suite::Case;
use anyhow::{bail, ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::convert::Infallible;
use std::fs;
use std::path::{Path, PathBuf};
use wasm_encoder::{self as enc, reencode::Reencode};
use wasmparser::{ExternalKind, FuncType, Parser, Payload, TypeRef, Validator, WasmFeatures};

pub(crate) mod hints;
pub(crate) mod interleave;

pub struct Build {
    pub benchmarks: Vec<crate::measure::Case>,
    pub code_sha256: String,
    pub rules: source::contract::Rules,
    pub(crate) test_contracts: source::contract::Rules,
    pub wasm: Vec<u8>,
    pub tests: Vec<Case>,
}

// The validator includes decoded export names verbatim. Keep its binary
// offset for source mapping, but never let a name add a line to the log.
#[derive(Debug)]
struct ValidationError {
    message: String,
    offset: usize,
}

impl From<wasmparser::BinaryReaderError> for ValidationError {
    fn from(error: wasmparser::BinaryReaderError) -> Self {
        Self {
            message: error.message().to_owned(),
            offset: error.offset(),
        }
    }
}

impl std::fmt::Display for ValidationError {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Preserve the wasmparser display format while keeping the message
        // and original binary offset independently available for diagnostics.
        write!(
            out,
            "{} (at offset 0x{:x})",
            crate::output::single_line(&self.message),
            self.offset
        )
    }
}

impl std::error::Error for ValidationError {}

// The runtime profile is deliberately narrower than the C0 build profile.
// The opt-in is private to the dedicated native operator path. Ordinary
// CLI, WATTLE and Studio do not carry that authority. No global setting.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExecutionProfile {
    Deterministic,
    #[cfg(any(test, feature = "native-operator-profiles"))]
    RelaxedSimd,
    #[cfg(any(test, feature = "native-operator-profiles"))]
    Exceptions,
    #[cfg(any(test, feature = "native-operator-profiles"))]
    Memory64,
}

fn runtime_profile(profile: ExecutionProfile) -> WasmFeatures {
    // WASM2 includes fixed-width SIMD and nullable function and external
    // references. Extended constants add integer add/sub/mul. Reading a
    // defined global would require GC, which remains outside this profile.
    let base = WasmFeatures::WASM2
        | WasmFeatures::TAIL_CALL
        | WasmFeatures::EXTENDED_CONST
        | WasmFeatures::MULTI_MEMORY;
    match profile {
        ExecutionProfile::Deterministic => {
            (base - WasmFeatures::RELAXED_SIMD - WasmFeatures::EXCEPTIONS)
                | WasmFeatures::FUNCTION_REFERENCES
        }
        #[cfg(any(test, feature = "native-operator-profiles"))]
        // Relaxed SIMD emission does not authorize execution.
        ExecutionProfile::RelaxedSimd => {
            (base - WasmFeatures::EXCEPTIONS) | WasmFeatures::RELAXED_SIMD
        }
        #[cfg(any(test, feature = "native-operator-profiles"))]
        ExecutionProfile::Exceptions => {
            (base - WasmFeatures::RELAXED_SIMD) | WasmFeatures::EXCEPTIONS
        }
        #[cfg(any(test, feature = "native-operator-profiles"))]
        ExecutionProfile::Memory64 => {
            (base - WasmFeatures::RELAXED_SIMD - WasmFeatures::EXCEPTIONS) | WasmFeatures::MEMORY64
        }
    }
}

pub fn validate(bytes: &[u8]) -> Result<()> {
    validate_with_profile(bytes, ExecutionProfile::Deterministic)
}

pub(crate) fn validate_with_profile(bytes: &[u8], profile: ExecutionProfile) -> Result<()> {
    #[cfg(any(test, feature = "native-operator-profiles"))]
    if profile == ExecutionProfile::Memory64 {
        // Wasmtime's MEMORY64 switch also enables table64. Prove the exact
        // immutable bytes have no table64 before creating that engine.
        let (wide, table64) = memory_widths(bytes)?;
        if let Some(offset) = table64 {
            return Err(ValidationError {
                message: "WebAssembly table64 remains unsupported by the memory64 operator".into(),
                offset,
            }
            .into());
        }
        ensure!(
            wide,
            "memory64 operator profile requires a 64-bit memory declaration"
        );
        Validator::new_with_features(runtime_profile(profile))
            .validate_all(bytes)
            .map_err(ValidationError::from)
            .context("invalid WebAssembly or unsupported memory64 operator feature")?;
        // The selected operation is pure and can introduce no new grants.
        for payload in Parser::new(0).parse_all(bytes) {
            if let Payload::ImportSection(imports) = payload? {
                ensure!(
                    imports.count() == 0,
                    "memory64 operator profile requires a closed module without imports"
                );
            }
        }
        return Ok(());
    }
    if Validator::new_with_features(runtime_profile(profile))
        .validate_all(bytes)
        .is_err()
    {
        // Classify only well-formed targets. Private operators must not
        // inherit any further proposals from ordinary artifact validation.
        if profile == ExecutionProfile::Deterministic {
            validate_for_build(bytes)?;
            let (wide, table64) = memory_widths(bytes)?;
            if table64.is_some() {
                bail!(crate::host::Rejection(
                    "WebAssembly table64 is not supported by the Wasmtime runtime".into()
                ));
            }
            if wide {
                bail!(crate::host::Rejection(
                    "WebAssembly memory64 is not supported by the Wasmtime runtime".into()
                ));
            }
            // Only diagnose a proposal that the validated artifact actually
            // requires. For mixed modules report the first missing capability.
            let narrow = build_features() - WasmFeatures::MEMORY64;
            for (proposal, message) in [
                (
                    WasmFeatures::THREADS,
                    "WebAssembly threads must be enabled by a separate runtime profile",
                ),
                (
                    WasmFeatures::RELAXED_SIMD,
                    "WebAssembly relaxed SIMD is not supported by the Wasmtime runtime",
                ),
                (
                    WasmFeatures::GC,
                    "WebAssembly GC is not supported by the Wasmtime runtime",
                ),
            ] {
                if Validator::new_with_features(narrow - proposal)
                    .validate_all(bytes)
                    .is_err()
                {
                    bail!(crate::host::Rejection(message.into()));
                }
            }
        } else {
            Validator::new_with_features(runtime_profile(profile) | WasmFeatures::EXCEPTIONS)
                .validate_all(bytes)
                .map_err(ValidationError::from)
                .context("invalid WebAssembly or unsupported C0 feature")?;
        }
        bail!(crate::host::Rejection(
            "WebAssembly exception handling is not supported by the Wasmtime runtime".into()
        ));
    }
    Ok(())
}

// A wide table is a build target with a separate execution policy.
// The pinned decoder uses one feature bit for both address spaces.
// Keep the two declarations distinct for runtime and operator diagnostics.
fn memory_widths(bytes: &[u8]) -> Result<(bool, Option<usize>)> {
    let mut wide = false;
    let mut table64 = None;
    for payload in Parser::new(0).parse_all(bytes) {
        match payload? {
            Payload::ImportSection(imports) => {
                for item in imports.into_iter_with_offsets() {
                    let (at, import) = item?;
                    match import.ty {
                        TypeRef::Memory(memory) => wide |= memory.memory64,
                        TypeRef::Table(table) if table.table64 => {
                            table64.get_or_insert(at);
                        }
                        _ => {}
                    }
                }
            }
            Payload::MemorySection(memories) => {
                for memory in memories {
                    wide |= memory?.memory64;
                }
            }
            Payload::TableSection(tables) => {
                for item in tables.into_iter_with_offsets() {
                    let (at, table) = item?;
                    if table.ty.table64 {
                        table64.get_or_insert(at);
                    }
                }
            }
            _ => {}
        }
    }
    Ok((wide, table64))
}

// Build targets may include Threads even when the host cannot run them.
// This mask describes artifacts, never a grant to instantiate them. The
// cache also binds these bits. MEMORY64 is conditional on a wide declaration
// because it changes how the pinned decoder reads every memory offset.
pub(crate) fn build_features() -> WasmFeatures {
    WasmFeatures::WASM2
        | WasmFeatures::TAIL_CALL
        | WasmFeatures::EXTENDED_CONST
        | WasmFeatures::MULTI_MEMORY
        | WasmFeatures::FUNCTION_REFERENCES
        | WasmFeatures::EXCEPTIONS
        | WasmFeatures::MEMORY64
        | WasmFeatures::THREADS
        | WasmFeatures::GC
        | WasmFeatures::RELAXED_SIMD
}

pub(crate) fn validate_for_build(bytes: &[u8]) -> Result<()> {
    validate_source(&mut build_validator(), bytes).map(drop)
}

fn build_validator() -> Validator {
    Validator::new_with_features(build_features() - WasmFeatures::MEMORY64)
}

// Derive every atomic memory operand from the pinned proposal list. Fence
// has no operand. Other proposals already use wasmparser's check_memarg.
fn atomic_memarg(op: wasmparser::Operator<'_>) -> Option<wasmparser::MemArg> {
    macro_rules! operand {
        (threads $arg:ident) => { Some($arg) };
        ($other:ident $($arg:ident)*) => {{
            $(let _ = $arg;)*
            None
        }};
    }
    macro_rules! match_proposal {
        ($( @$proposal:ident $variant:ident $({ $($arg:ident: $argty:ty),* })? => $visit:ident)*) => {
            match op {
                $(wasmparser::Operator::$variant $({ $($arg),* })? => operand!($proposal $($($arg)*)?),)*
            }
        };
    }
    wasmparser::for_each_operator!(match_proposal)
}

// wasmparser 0.217.1's check_shared_memarg checks alignment and index but
// omits the offset bound for memory32 when MEMORY64 enables u64 decoding.
// Only inspect validated bodies so memory_at includes imports and is in bounds.
fn check_atomic_offsets(bytes: &[u8], types: &wasmparser::types::Types) -> Result<()> {
    for payload in Parser::new(0).parse_all(bytes) {
        if let Payload::CodeSectionEntry(body) = payload? {
            for item in body.get_operators_reader()?.into_iter_with_offsets() {
                let (op, offset) = item?;
                if let Some(arg) = atomic_memarg(op) {
                    if arg.offset > u64::from(u32::MAX) && !types.memory_at(arg.memory).memory64 {
                        return Err(ValidationError {
                            message: "atomic offset out of range for memory32".into(),
                            offset,
                        }
                        .into());
                    }
                }
            }
        }
    }
    Ok(())
}

fn validate_source(validator: &mut Validator, bytes: &[u8]) -> Result<wasmparser::types::Types> {
    let original = match validator.validate_all(bytes) {
        Ok(checked) => return Ok(checked),
        Err(error) => error,
    };
    // Only the ordinary build validator can opt into wider encodings.
    // In particular, a private GC operator must retain its original mask.
    let error = if *validator.features() == build_features() - WasmFeatures::MEMORY64
        && matches!(memory_widths(bytes), Ok((true, _) | (_, Some(_))))
    {
        // This is the entry. No canonical signature has been published yet.
        *validator = Validator::new_with_features(build_features());
        match validator.validate_all(bytes) {
            Ok(checked) => {
                check_atomic_offsets(bytes, &checked)
                    .context("invalid WebAssembly or unsupported C0 feature")?;
                return Ok(checked);
            }
            Err(error) => error.into(),
        }
    } else {
        ValidationError::from(original)
    };
    Err(error).context("invalid WebAssembly or unsupported C0 feature")
}

// A library cannot own or import state. Check its own operand widths
// before validating against a wide entry's canonical type context.
// Never replace a validator after publishing its canonical IDs.
fn validate_library(validator: &mut Validator, bytes: &[u8]) -> Result<wasmparser::types::Types> {
    if validator.features().contains(WasmFeatures::MEMORY64) {
        validate_for_build(bytes)?;
    }
    validator
        .validate_all(bytes)
        .map_err(ValidationError::from)
        .context("invalid WebAssembly or unsupported C0 feature")
}

// A function's parameters and results do not identify its enclosing
// recursion group. Keep the validator identity beside the ABI for the
// duration of this link. It must never become an emitted type index.
#[derive(Debug)]
struct CanonicalSignature<'a> {
    id: wasmparser::types::CoreTypeId,
    abi: &'a FuncType,
}

// Source type-only imports identify a raw module-local index. Bounds and
// canonical kind must both be checked before accessing the function signature;
// a recursive struct/array member is not a function even at a valid index.
fn canonical_function_type(
    checked: &wasmparser::types::Types,
    index: u32,
) -> Result<CanonicalSignature<'_>> {
    ensure!(
        (index as usize) < checked.type_count(),
        "missing function type"
    );
    let wasmparser::types::ComponentCoreTypeId::Sub(id) = checked.core_type_at(index) else {
        bail!("missing function type");
    };
    let wasmparser::CompositeInnerType::Func(signature) = &checked[id].composite_type.inner else {
        bail!("missing function type");
    };
    Ok(CanonicalSignature { id, abi: signature })
}

#[derive(Clone)]
struct Function {
    type_id: wasmparser::types::CoreTypeId,
    signature: FuncType,
    index: u32,
}
type Exports = BTreeMap<String, Function>;

/// Paths reserved by one CLI request. Check the actual linker reads to
/// avoid opening sources twice. A stream may have no second read and
/// an atomic save can change the imports between reads of a regular file.
#[derive(Clone, Copy)]
pub(crate) struct Workspace<'a> {
    pub root: &'a Path,
    pub outputs: &'a [PathBuf],
}

impl Workspace<'_> {
    pub fn snapshot(self, entry: &Path, buffer: Option<&str>) -> Result<Build> {
        Ok(compile_snapshot(entry, self, buffer.map(Input::from), None, false)?.0)
    }

    // Benchmark extraction with a separate suite never compiles the target.
    // Preserve its existing source files without requiring it to type-check.
    pub fn protect_unbuilt(self, entry: &Path) -> Result<()> {
        if !entry.is_file() || !self.outputs.iter().any(|path| path.is_file()) {
            return Ok(());
        }
        let (entry, root) = scoped_entry(entry, self.root)?;
        let mut pending = vec![entry];
        let mut visited = std::collections::BTreeSet::new();
        while let Some(file) = pending.pop() {
            if !visited.insert(file.clone()) {
                continue;
            }
            let text = read_input(&file, None, self.outputs)?;
            if source::spec::is_suite(&text)? {
                continue;
            }
            let parent = file.parent().context("missing parent")?;
            for module in source::dependencies(&text)?.0 {
                pending.push(library_path(&root, parent, &module)?);
            }
        }
        Ok(())
    }
}

fn local_import(module: &str) -> Result<()> {
    // On Windows a rooted path without a drive can still be "relative".
    ensure!(
        Path::new(module).is_relative()
            && !module.starts_with('/')
            && !module.contains([':', '\\']),
        "expected a relative local source path"
    );
    Ok(())
}

fn library_path(root: &Path, parent: &Path, module: &str) -> Result<PathBuf> {
    local_import(module)?;
    let file = parent.join(module).canonicalize()?;
    ensure!(file.starts_with(root), "source escapes workspace");
    ensure!(file.is_file(), "source is not a regular file");
    Ok(file)
}

pub(crate) struct Indices {
    type_base: u32,
    functions: Vec<u32>,
}

impl Reencode for Indices {
    type Error = Infallible;
    fn type_index(&mut self, ty: u32) -> u32 {
        self.type_base + ty
    }
    fn function_index(&mut self, func: u32) -> u32 {
        self.functions[func as usize]
    }
}

// Compare the source inputs actually consumed by the two compilers.
// Reopening a dependency to check timestamps could miss an atomic save.
pub(crate) type CoverageRevision = [u8; 32];

fn revision_field(hash: &mut Sha256, bytes: &[u8]) {
    hash.update((bytes.len() as u64).to_le_bytes());
    hash.update(bytes);
}

#[derive(Default)]
struct Linker<'a> {
    selected_only: bool,
    outputs: &'a [PathBuf],
    buffers: Option<&'a BTreeMap<PathBuf, &'a str>>,
    entry_expansion: Option<(&'a str, &'a source::expand::Expansion)>,
    root: PathBuf,
    stack: Vec<PathBuf>,
    libraries: BTreeMap<PathBuf, Exports>,
    validator: Option<Box<Validator>>,
    checking_types: bool,
    probes: Option<&'a mut source::coverage::Probes>,
    coverage_revision: Option<Sha256>,
    code_hash: Sha256,
    benchmarks: Vec<crate::measure::Case>,
    locations: Option<crate::measure::Locations>,
    wrappers: Vec<(u32, enc::Function)>,
    rules: source::contract::Rules,
    test_contracts: source::contract::Rules,
    linked_contracts: BTreeMap<u32, source::contract::Rule>,
    linked_effects: source::effects::LinkedLimits,
    library_references: BTreeSet<u32>,
    types: enc::TypeSection,
    // Encoder length counts groups. Binary indices count their members.
    type_members: u32,
    imports: enc::ImportSection,
    functions: enc::FunctionSection,
    code: enc::CodeSection,
    hints: hints::Section,
    customs: Vec<source::custom::Declaration>,
    native_count: u32,
    tests: Vec<Case>,
}

pub(crate) fn instrument(
    entry: &Path,
    workspace: Workspace<'_>,
    raw: &str,
    target: &[u8],
    revision: CoverageRevision,
) -> Result<source::coverage::Instrumented> {
    let (entry, root) = scoped_entry(entry, workspace.root)?;
    let workspace = Workspace {
        root: &root,
        ..workspace
    };
    let expansion = source::expand::lower(raw, true)?;
    match instrument_native(&entry, workspace, raw, &expansion, revision) {
        Err(err) if err.is::<source::Typed>() => {
            // Use the same typed frontend for both builds, including when
            // only a dependency uses typed syntax. Never report expanded
            // positions as source lines without an origin map.
            ensure!(
                expansion.origins.is_empty(),
                "typed coverage requires unexpanded source"
            );
            let sources = typed_disk(
                &entry,
                workspace,
                (raw, Cow::Borrowed(&expansion), None),
                None,
                None,
            )?;
            let (copy, actual) = typed(&entry, sources, true, true)?;
            check_coverage_revision(actual, revision)?;
            source::coverage::Instrumented::guest(target, &copy.wasm)
        }
        result => result,
    }
}

fn check_coverage_revision(
    actual: Option<CoverageRevision>,
    expected: CoverageRevision,
) -> Result<()> {
    ensure!(
        actual == Some(expected),
        "sources changed between the production and coverage builds"
    );
    Ok(())
}

fn instrument_native(
    entry: &Path,
    workspace: Workspace<'_>,
    raw: &str,
    expansion: &source::expand::Expansion,
    revision: CoverageRevision,
) -> Result<source::coverage::Instrumented> {
    let source = source::parse(&expansion.text)?;
    let mut probes = source::coverage::Probes::plan(&source, raw, expansion)?;
    let mut linker = Linker {
        root: workspace.root.to_owned(),
        outputs: workspace.outputs,
        stack: vec![entry.to_owned()],
        probes: Some(&mut probes),
        coverage_revision: Some(Sha256::new_with_prefix(b"seed")),
        entry_expansion: Some((raw, expansion)),
        ..Linker::default()
    };
    // Instrument the very module used to plan the probes. Reassembling the
    // same input here would also repeat constant checks and WAT encoding.
    let (_, wasm) = linker.link(entry, Some((raw, source)))?;
    check_coverage_revision(
        linker.coverage_revision.map(|hash| hash.finalize().into()),
        revision,
    )?;
    validate(&wasm)?;
    Ok(source::coverage::Instrumented {
        wasm,
        lines: probes.lines,
        prefix: probes.prefix,
    })
}

// Retain origins only when profiling. Keep the ordinary linker and the
// uninstrumented bytes as the reference used to check the measured run.
pub fn mapped(
    entry: &Path,
    workspace: Workspace<'_>,
    files: &mut crate::measure::ProfileSources,
) -> Result<(Vec<u8>, Option<crate::measure::Locations>)> {
    let (entry, root) = scoped_entry(entry, workspace.root)?;
    files.set_root(&root)?;
    // Both frontends must see the revision we opened, including when a
    // library first reveals that the typed compiler is needed.
    let raw = read_input(&entry, None, workspace.outputs)?;
    let expansion = checked_expansion(raw.as_ref().into())?;
    let mut linker = Linker {
        entry_expansion: Some((&raw, &expansion)),
        outputs: workspace.outputs,
        root,
        stack: vec![entry.clone()],
        locations: Some(Default::default()),
        ..Linker::default()
    };
    let (_, bytes) = match linker.compile_entry(&entry, expansion.text.as_str().into()) {
        Err(err) if err.is::<source::Typed>() => {
            // The guest emits its own map in a private custom section.
            let resolved = Workspace {
                root: &linker.root,
                ..workspace
            };
            let sources = typed_disk(
                &entry,
                resolved,
                (raw.as_ref(), Cow::Owned(expansion), None),
                None,
                Some(files),
            )?;
            let build = crate::host::typed(
                sources.disk,
                &sources.name,
                crate::host::TypedCommand::Mapped,
            )?;
            return Ok((build.wasm, None));
        }
        result => result?,
    };
    Case::normalize(&mut linker.tests)?;
    validate(&bytes)?;
    Ok((bytes, linker.locations))
}

pub fn build(entry: &Path, root: &Path) -> Result<Build> {
    snapshot(entry, root, None)
}

// Compile an immutable editor buffer with the same import root and
// dependency checks as a regular build. Never write a speculative source.
pub fn snapshot(entry: &Path, root: &Path, buffer: Option<&str>) -> Result<Build> {
    editor_snapshot(entry, root, buffer.map(Input::from), None)
}

// Consult editor text only after resolving an existing dependency under
// the workspace root. The buffer map never grants a filesystem capability.
pub(crate) fn editor_snapshot(
    entry: &Path,
    root: &Path,
    buffer: Option<Input<'_>>,
    buffers: Option<&BTreeMap<PathBuf, &str>>,
) -> Result<Build> {
    let workspace = Workspace { root, outputs: &[] };
    Ok(compile_snapshot(entry, workspace, buffer, buffers, false)?.0)
}

pub(crate) fn test_snapshot(
    entry: &Path,
    workspace: Workspace<'_>,
    text: &str,
    track_coverage: bool,
) -> Result<(Build, Option<CoverageRevision>)> {
    compile_snapshot(entry, workspace, Some(text.into()), None, track_coverage)
}

fn compile_snapshot(
    entry: &Path,
    workspace: Workspace<'_>,
    buffer: Option<Input<'_>>,
    buffers: Option<&BTreeMap<PathBuf, &str>>,
    track_coverage: bool,
) -> Result<(Build, Option<CoverageRevision>)> {
    let (source, prepared) = prepare_snapshot(entry, workspace, buffer, buffers, track_coverage)?;
    let (build, revision) = match prepared {
        Prepared::Native(build, revision) => (build, revision),
        Prepared::Typed(sources) => typed(&source.entry, sources, false, track_coverage)
            .map_err(|error| source.typed_error(error))?,
    };
    Ok((source.finish(build)?, revision))
}

// A typed build and its cache key consume the same confined disk. Keep
// the syntax tree only until the entry's source edges have been read.
struct TypedSources {
    disk: crate::disk::Disk,
    name: String,
    tests: bool,
}

enum Prepared {
    Native(Build, Option<CoverageRevision>),
    Typed(TypedSources),
}

struct SourceSnapshot {
    entry: PathBuf,
    root: PathBuf,
    raw: String,
    expansion: source::expand::Expansion,
}

impl SourceSnapshot {
    fn typed_error(&self, error: anyhow::Error) -> anyhow::Error {
        self.expansion.annotate(error).context(source::Typed)
    }

    fn finish(&self, mut build: Build) -> Result<Build> {
        // Keep the expanded byte in diagnostic context for the editor map.
        // Render the corresponding line and column from the original source.
        Case::normalize_with_location(&mut build.tests, |span| {
            Span::at(&self.raw, self.expansion.original(span.start), 1)
        })
        .map_err(|error| self.expansion.annotate(error))?;
        if !self.expansion.origins.is_empty() {
            // Expanded offsets belong to a different buffer. Keep the
            // original source index local to this report.
            let positions = source::Positions::new(&self.raw);
            for case in &mut build.tests {
                let start = self.expansion.original(case.span.start);
                case.span = positions.span(start, case.span.end - case.span.start);
            }
        }
        Ok(build)
    }
    // Reuse only results for the same source bytes handed to the guest.
    // The operation distinguishes a production module from a native test bundle.
    fn cached(
        &self,
        cache: crate::build_cache::Options,
        sources: TypedSources,
        action: &[u8],
        eligible: impl Fn(&[u8]) -> bool,
        encode: impl FnOnce(Build) -> Result<Vec<u8>>,
    ) -> Result<Vec<u8>> {
        let TypedSources { disk, name, tests } = sources;
        let compiler = crate::host::bundled_compiler();
        let key = crate::build_cache::key(action, &self.raw, &disk, &name, tests, compiler)?;
        cache.record(&self.root, key, eligible, || {
            let build = crate::host::typed_with_compiler(
                disk,
                &name,
                crate::host::TypedCommand::Build { tests },
                compiler.to_vec(),
            )
            .with_context(|| self.entry.display().to_string())
            .map_err(|error| self.typed_error(error))?;
            encode(self.finish(build)?)
        })
    }
}

pub(crate) fn build_artifact(
    entry: &Path,
    workspace: Workspace<'_>,
    cache: crate::build_cache::Options,
) -> Result<Vec<u8>> {
    if !cache.enabled() {
        cache.bypass("disabled");
        return Ok(workspace.snapshot(entry, None)?.wasm);
    }
    let (source, prepared) = prepare_snapshot(entry, workspace, None, None, false)?;
    match prepared {
        Prepared::Native(build, _) => {
            cache.bypass("seed compiler");
            Ok(source.finish(build)?.wasm)
        }
        Prepared::Typed(sources) => source.cached(
            cache,
            sources,
            b"production",
            |bytes| validate_for_build(bytes).is_ok(),
            |build| Ok(build.wasm),
        ),
    }
}

pub(crate) fn source_test_artifacts(
    entry: &Path,
    workspace: Workspace<'_>,
    text: &str,
    cache: crate::build_cache::Options,
) -> Result<crate::suite::artifact::CompiledTests> {
    use crate::suite::artifact::CompiledTests;

    let (source, prepared) = prepare_snapshot(entry, workspace, Some(text.into()), None, false)?;
    match prepared {
        Prepared::Native(build, _) => {
            cache.bypass("seed compiler");
            CompiledTests::from_build(source.finish(build)?)
        }
        Prepared::Typed(sources) => {
            let record = source.cached(
                cache,
                sources,
                b"inline-test-artifacts-v1",
                CompiledTests::eligible,
                |build| CompiledTests::from_build(build)?.encode(),
            )?;
            CompiledTests::decode(&record)
        }
    }
}

pub(crate) fn scoped_entry(entry: &Path, root: &Path) -> Result<(PathBuf, PathBuf)> {
    let root = root
        .canonicalize()
        .with_context(|| format!("workspace {}", root.display()))?;
    ensure!(
        root.is_dir(),
        "workspace {} is not a directory",
        root.display()
    );
    let entry = entry
        .canonicalize()
        .with_context(|| format!("source {}", entry.display()))?;
    ensure!(
        entry.starts_with(&root),
        "entry outside workspace, specify --root"
    );
    Ok((entry, root))
}

// Every module validates its directives before expansion. Only the entry
// or standalone suite contributes a coverage minimum to the run.
fn checked_expansion(input: Input<'_>) -> Result<source::expand::Expansion> {
    source::spec::minimum_input(input)?;
    source::expand::lower_input(input, true)
}

fn prepare_snapshot(
    entry: &Path,
    workspace: Workspace<'_>,
    buffer: Option<Input<'_>>,
    buffers: Option<&BTreeMap<PathBuf, &str>>,
    track_coverage: bool,
) -> Result<(SourceSnapshot, Prepared)> {
    let (entry, root) = scoped_entry(entry, workspace.root)?;
    let raw = match buffer {
        Some(input) => input.text().to_owned(),
        None => fs::read_to_string(&entry)?,
    };
    let expansion = checked_expansion(buffer.unwrap_or_else(|| raw.as_str().into()))?;
    let snapshot = SourceSnapshot {
        entry,
        root,
        raw,
        expansion,
    };
    let mut linker = Linker {
        root: snapshot.root.clone(),
        outputs: workspace.outputs,
        buffers,
        coverage_revision: track_coverage.then(|| Sha256::new_with_prefix(b"seed")),
        entry_expansion: Some((&snapshot.raw, &snapshot.expansion)),
        ..Default::default()
    };
    linker.stack.push(snapshot.entry.clone());
    let input = buffer
        .unwrap_or_else(|| snapshot.raw.as_str().into())
        .expanded(&snapshot.expansion.text);
    let prepared = input.with_tree(|input| {
        let (_, wasm) = match linker.compile_entry(&snapshot.entry, input) {
            Err(error) if error.is::<source::Typed>() => {
                // Only the entry tree is reusable. Dependencies still need
                // confinement checks, overlay selection and fresh reads.
                let sources = typed_disk(
                    &snapshot.entry,
                    Workspace {
                        root: &snapshot.root,
                        ..workspace
                    },
                    (
                        &snapshot.raw,
                        Cow::Borrowed(&snapshot.expansion),
                        Some(input),
                    ),
                    buffers,
                    None,
                )
                .map_err(|error| snapshot.typed_error(error))?;
                return Ok(Prepared::Typed(sources));
            }
            result => result?,
        };
        let revision = linker.coverage_revision.map(|hash| hash.finalize().into());
        Ok(Prepared::Native(
            Build {
                code_sha256: format!("{:x}", linker.code_hash.finalize()),
                rules: linker.rules,
                test_contracts: linker.test_contracts,
                benchmarks: linker.benchmarks,
                wasm,
                tests: linker.tests,
            },
            revision,
        ))
    });
    let prepared = match prepared {
        // Guest graph errors already include the relevant source edge.
        Err(error) if error.is::<source::Typed>() => return Err(error),
        result => {
            let result = result.map_err(|e| snapshot.expansion.annotate(e));
            // LSP responses already identify the document by URI.
            if buffers.is_some() {
                result?
            } else {
                result.with_context(|| snapshot.entry.display().to_string())?
            }
        }
    };
    if let Prepared::Native(build, _) = &prepared {
        validate_for_build(&build.wasm)?;
    }
    Ok((snapshot, prepared))
}

// Unsaved buffers have no directory and cannot grant filesystem access.
pub fn isolated(input: Input<'_>) -> Result<()> {
    let raw = input.text();
    let expansion = checked_expansion(input)?;
    let text = &expansion.text;
    let input = input.expanded(text);
    let file = "buffer.watt";
    let mut linker = Linker {
        entry_expansion: Some((raw, &expansion)),
        ..Default::default()
    };
    // Macro expansion can invalidate the editor tree. Parse the rewritten
    // buffer once for both the import check and C0, then release that tree
    // before running the typed compiler.
    let (cases, compiled) = input.with_tree(|input| {
        let (paths, cases) = source::dependency_sites(input, raw, &expansion)?;
        if let Some((_, start)) = paths.first() {
            // The editor maps expanded positions back to the original draft.
            bail!(source::expand::Located(
                *start,
                "source imports require a workspace".into()
            ));
        }
        Ok((cases, linker.compile_entry(Path::new(file), input)))
    })?;
    match compiled {
        Err(err) if err.is::<source::Typed>() => {
            let mut disk = crate::disk::Disk::new(Path::new(""))?;
            disk.insert(file, text.as_bytes().to_owned())?;
            let build = crate::host::typed(
                disk,
                file,
                crate::host::TypedCommand::Build { tests: cases },
            )?;
            linker.tests = build.tests;
        }
        result => validate_for_build(&result?.1)?,
    }
    Case::normalize_with_location(&mut linker.tests, |span| {
        Span::at(raw, expansion.original(span.start), 1)
    })
}

// Share one WATT checker between the CLI and the self-hosted compiler.
// Only copy reachable regular files into a private, unpublished RAM disk.
// Preserve paths across the handoff so the guest resolves each edge exactly
// as it would on disk. Reject symlink aliases that would change that graph.
fn typed(
    entry: &Path,
    sources: TypedSources,
    coverage: bool,
    track_coverage: bool,
) -> Result<(Build, Option<CoverageRevision>)> {
    let TypedSources { disk, name, tests } = sources;
    let revision = if track_coverage {
        let mut hash = Sha256::new_with_prefix(b"guest");
        for path in disk.file_names() {
            revision_field(&mut hash, path.as_bytes());
            revision_field(&mut hash, disk.get(&path)?);
        }
        Some(hash.finalize().into())
    } else {
        None
    };
    let command = if coverage {
        crate::host::TypedCommand::Cover
    } else {
        crate::host::TypedCommand::Build { tests }
    };
    let build =
        crate::host::typed(disk, &name, command).with_context(|| entry.display().to_string())?;
    Ok((build, revision))
}

struct ImportSite {
    importer: String,
    span: Span,
    entry_start: usize,
}

impl ImportSite {
    fn locate(&self, error: anyhow::Error) -> anyhow::Error {
        error.context(source::expand::Located(
            self.entry_start,
            format!(
                "{}:{}: import-source (byte {})",
                self.importer, self.span, self.span.start
            ),
        ))
    }
}

// Only translate separators in a host path that has already been made
// relative to the workspace. An import string must never get this treatment.
fn source_name(relative: &Path) -> Result<String> {
    let mut name = String::new();
    for part in relative {
        if !name.is_empty() {
            name.push('/');
        }
        name.push_str(part.to_str().context("non-UTF-8 path")?);
    }
    Ok(name)
}

// Collect exactly the same confined source graph for builds and profiling.
// A build retains the entry map for diagnostics. A profile can transfer
// the text to the disk and the map to the profiler without another copy.
fn typed_disk(
    entry: &Path,
    workspace: Workspace<'_>,
    prepared: (&str, Cow<'_, source::expand::Expansion>, Option<Input<'_>>),
    buffers: Option<&BTreeMap<PathBuf, &str>>,
    mut profile: Option<&mut crate::measure::ProfileSources>,
) -> Result<TypedSources> {
    let root = workspace.root;
    let mut disk = crate::disk::Disk::new(Path::new(""))?;
    let mut prepared = Some(prepared);
    let mut pending: Vec<(PathBuf, Option<ImportSite>)> = vec![(entry.to_path_buf(), None)];
    let mut tests = false;
    while let Some((file, site)) = pending.pop() {
        let name = source_name(file.strip_prefix(root)?)?;
        if disk.exists(&name) {
            continue;
        }
        let locate = |error| match &site {
            Some(site) => site.locate(error),
            None => error,
        };
        let (raw, expanded, entry_input) = (|| {
            ensure!(
                file.is_file() && file.canonicalize()? == file,
                "expected a regular source inside the workspace: {name}"
            );
            if let Some((raw, expanded, input)) = prepared.take() {
                debug_assert_eq!(file, entry);
                return Ok((Cow::Borrowed(raw), expanded, input));
            }
            let raw =
                read_input(&file, buffers, workspace.outputs).with_context(|| name.to_owned())?;
            let expanded = source::expand::lower(&raw, true).with_context(|| name.to_owned())?;
            Ok((raw, Cow::Owned(expanded), None))
        })()
        .map_err(locate)?;
        let input = entry_input.unwrap_or_else(|| expanded.text.as_str().into());
        let (paths, cases) = source::dependency_sites(input, &raw, &expanded)
            .with_context(|| name.to_owned())
            .map_err(locate)?;
        tests |= file == entry && cases;
        let positions = source::Positions::new(&raw);
        for (path, start) in paths {
            let edge = ImportSite {
                importer: name.clone(),
                span: positions.span(expanded.original(start), 1),
                // Nested errors appear at the first import in the entry
                // document. The message identifies the actual failing edge.
                entry_start: site.as_ref().map_or(start, |parent| parent.entry_start),
            };
            let dep = typed_import_path(&file, root, &path).map_err(|error| edge.locate(error))?;
            pending.push((dep, Some(edge)));
        }
        let bytes = match expanded {
            Cow::Owned(expanded) => match profile.as_deref_mut() {
                Some(files) => files.record(&name, &raw, expanded),
                None => expanded.text.into_bytes(),
            },
            Cow::Borrowed(expanded) => expanded.text.as_bytes().to_vec(),
        };
        disk.insert(&name, bytes)?;
    }
    Ok(TypedSources {
        disk,
        name: source_name(entry.strip_prefix(root)?)?,
        tests,
    })
}

fn typed_import_path(file: &Path, root: &Path, path: &str) -> Result<PathBuf> {
    local_import(path)?;
    let path = Path::new(path);
    let mut dep = file.parent().context("missing parent")?.to_owned();
    for component in path.components() {
        if component == std::path::Component::ParentDir {
            ensure!(dep != root, "source escapes workspace");
            dep.pop();
        } else {
            dep.push(component);
        }
    }
    Ok(dep)
}

fn read_input<'a>(
    path: &Path,
    buffers: Option<&BTreeMap<PathBuf, &'a str>>,
    outputs: &[PathBuf],
) -> Result<Cow<'a, str>> {
    ensure!(
        !outputs.iter().any(|dest| dest == path),
        "refusing to overwrite input {}",
        path.display()
    );
    match buffers.and_then(|open| open.get(path)) {
        Some(text) => Ok(Cow::Borrowed(text)),
        None => Ok(Cow::Owned(fs::read_to_string(path)?)),
    }
}

// Keep editor diagnostics independent of absolute paths and OS messages.
// The normal linker still carries its detailed chain for command-line builds.
#[derive(Debug)]
pub(crate) struct EditorImport(String);

impl std::fmt::Display for EditorImport {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(&self.0)
    }
}

// Resolve a source edge lexically. A relative parent confines traversal
// to the snapshot root. An absolute parent still cannot cross its volume.
pub(crate) fn snapshot_import(parent: &Path, module: &str) -> Option<PathBuf> {
    let mut relative = parent.to_owned();
    for part in module.split('/') {
        match part {
            "." => continue,
            ".." if relative.pop() => continue,
            "" | ".." => return None,
            name if name.contains([':', '\\']) => return None,
            name => relative.push(name),
        }
    }
    Some(relative)
}

// Use the production library linker for purity, transitive signatures,
// exports and cycle checks. The index is meaningful only within this link.
pub(crate) fn selected_library(
    file: &Path,
    files: &BTreeMap<PathBuf, &str>,
) -> Result<BTreeMap<String, (FuncType, u32)>> {
    ensure!(files.contains_key(file), "library outside selection");
    let mut linker = Linker {
        buffers: Some(files),
        selected_only: true,
        root: file
            .ancestors()
            .last()
            .context("missing filesystem root")?
            .to_owned(),
        stack: vec![file.to_owned()],
        ..Default::default()
    };
    let (exports, _) = linker.link(file, None)?;
    linker.check_library_effects()?;
    Ok(exports
        .into_iter()
        .map(|(name, f)| (name, (f.signature, f.index)))
        .collect())
}

impl Linker<'_> {
    // Resolve only within the configured workspace. Check traversal before
    // probing the filesystem, then verify the canonical path for symlinks.
    fn editor_path(&self, parent: &Path, module: &str) -> Result<PathBuf> {
        let invalid = || anyhow::Error::msg(EditorImport("invalid workspace import path".into()));
        let relative =
            snapshot_import(parent.strip_prefix(&self.root)?, module).ok_or_else(invalid)?;
        let name = source_name(&relative)?;
        let missing = || anyhow::Error::msg(EditorImport(format!("source unavailable: {name}")));
        // Offline comparisons grant only a set of in-memory files. Do not
        // even probe a path from an import in that mode.
        if self.selected_only {
            let file = self.root.join(&relative);
            ensure!(
                self.buffers.is_some_and(|files| files.contains_key(&file)),
                missing()
            );
            return Ok(file);
        }
        let file = parent.join(module).canonicalize().map_err(|_| missing())?;
        if !file.starts_with(&self.root) {
            return Err(invalid());
        }
        if !file.is_file() {
            return Err(missing());
        }
        Ok(file)
    }

    fn resolve(
        &mut self,
        path: &Path,
        module: &str,
        name: &str,
        expected: CanonicalSignature<'_>,
    ) -> Result<u32> {
        let parent = path.parent().context("missing parent")?;
        let file = if self.buffers.is_some() {
            self.editor_path(parent, module)?
        } else {
            library_path(&self.root, parent, module)?
        };
        if self.stack.contains(&file) {
            if self.buffers.is_some() {
                let name = source_name(file.strip_prefix(&self.root)?)?;
                return Err(anyhow::Error::msg(EditorImport(format!(
                    "import cycle: {name}"
                ))));
            }
            let chain = self
                .stack
                .iter()
                .chain([&file])
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>();
            bail!("import cycle: {}", chain.join(" -> "));
        }
        if !self.libraries.contains_key(&file) {
            ensure!(self.stack.len() < 64, "source import depth exceeds 64");
            self.stack.push(file.clone());
            let result = self.link(&file, None);
            let (exports, _) = if self.buffers.is_some() {
                let name = source_name(file.strip_prefix(&self.root)?)?;
                result.map_err(|error| {
                    if error.is::<EditorImport>() {
                        return error;
                    }
                    let message = format!("{name}: {}", error.root_cause());
                    error.context(EditorImport(message))
                })?
            } else {
                result?
            };
            self.stack.pop();
            self.libraries.insert(file.clone(), exports);
        }
        let target = self.libraries[&file]
            .get(name)
            .with_context(|| format!("missing function export {name:?}"))?;
        let ty = expected.abi;
        ensure!(
            &target.signature == ty,
            "incompatible signature for {name:?}: expected {ty:?}, found {:?}",
            target.signature
        );
        ensure!(
            target.type_id == expected.id,
            "incompatible signature for {name:?}: different recursive type identity"
        );
        Ok(target.index)
    }

    fn compile_entry(&mut self, path: &Path, input: Input<'_>) -> Result<(Exports, Vec<u8>)> {
        let source = source::parse_with_location(input, self.entry_expansion)?;
        let raw = self.entry_expansion.map_or(input.text(), |(raw, _)| raw);
        self.link(path, Some((raw, source)))
    }

    // The entry pairs its original text (for revision checks) with the
    // assembled module. Dependencies still resolve and read their own inputs.
    fn link(
        &mut self,
        path: &Path,
        prepared: Option<(&str, source::Source)>,
    ) -> Result<(Exports, Vec<u8>)> {
        let entry = prepared.is_some();
        if let Some(hash) = &mut self.coverage_revision {
            revision_field(hash, path.as_os_str().as_encoded_bytes());
        }
        let (source, original, expansion) = if let Some((raw, source)) = prepared {
            if let Some(hash) = &mut self.coverage_revision {
                revision_field(hash, raw.as_bytes());
            }
            (source, None, None)
        } else {
            (|| -> Result<_> {
                let raw = read_input(path, self.buffers, self.outputs)?;
                if let Some(hash) = &mut self.coverage_revision {
                    revision_field(hash, raw.as_bytes());
                }
                let expansion = checked_expansion(raw.as_ref().into())?;
                let parsed = source::parse_with_location(
                    expansion.text.as_str().into(),
                    Some((&raw, &expansion)),
                )?;
                // Keep the original only if a source map can change positions
                // or profiling needs to record this module.
                if self.locations.is_some() || !expansion.origins.is_empty() {
                    Ok((parsed, Some(raw), Some(expansion)))
                } else {
                    Ok((parsed, None, None))
                }
            })()
            .with_context(|| {
                path.strip_prefix(&self.root)
                    .unwrap_or(path)
                    .display()
                    .to_string()
            })?
        };
        let local_expansion = original.as_deref().zip(expansion.as_ref());
        let location = if entry {
            self.entry_expansion.or(local_expansion)
        } else {
            local_expansion
        };
        // Reuse the canonical type context for the entire graph, including
        // signature-only edges. Never compare two modules' local indices.
        let validator = self
            .validator
            .get_or_insert_with(|| Box::new(build_validator()));
        let checked = if entry {
            validate_source(validator, &source.wasm)
        } else {
            validate_library(validator, &source.wasm)
        }
        .map_err(|e| {
            let at = e
                .downcast_ref::<ValidationError>()
                .and_then(|error| source::binary_location(&source.wat, &source.wasm, error.offset))
                .unwrap_or_default();
            // Editor diagnostics map the expanded offset back to the original
            // buffer themselves. Render the original byte in the CLI message.
            let byte = location.map_or(at, |(_, expansion)| expansion.original(at));
            e.context(source::expand::Located(at, format!("near byte {byte}")))
        })?;
        validator.reset();
        let signature = |index| {
            let id = checked.core_function_at(index);
            CanonicalSignature {
                id,
                abi: checked[id].unwrap_func(),
            }
        };
        // Check type-only dependencies in a separate linker. Nothing emitted
        // during these checks may reserve a runtime function or import.
        if !source.type_imports.is_empty() {
            let isolated_root = !self.checking_types;
            // Reuse the isolated cache through nested checks. Creating another
            // linker per edge can revisit a diamond exponentially many times.
            let mut isolated;
            let checker = if self.checking_types {
                &mut *self
            } else {
                isolated = Linker {
                    // Share canonical type identities, never code, indices
                    // or runtime bindings, with this signature-only graph.
                    validator: self.validator.take(),
                    root: self.root.clone(),
                    outputs: self.outputs,
                    stack: self.stack.clone(),
                    checking_types: true,
                    selected_only: self.selected_only,
                    buffers: self.buffers,
                    ..Default::default()
                };
                &mut isolated
            };
            for edge in source.type_imports {
                canonical_function_type(&checked, edge.type_index)
                    .and_then(|signature| {
                        checker.resolve(path, &edge.module, &edge.name, signature)
                    })
                    .with_context(|| {
                        source::expand::Located(
                            edge.span.start,
                            format!(
                                "{}: import-source type {:?} {:?}",
                                edge.span, edge.module, edge.name
                            ),
                        )
                    })?;
            }
            if isolated_root {
                checker.check_library_effects()?;
                self.validator = checker.validator.take();
            }
        }
        let mut types = RawTypeLayout::default();
        let mut signatures = Vec::new();
        let mut exports = BTreeMap::new();
        let mut native = 0;
        let mut edges = Vec::new();
        // Inspect validated ABI indices before linking. Reserve all host
        // functions first, including imports that follow a source declaration.
        for item in Parser::new(0).parse_all(&source.wasm) {
            match item? {
                Payload::TypeSection(reader) => {
                    // WATT-067 Count every group member before resolving function imports.
                    types = RawTypeLayout::decode(reader)?;
                }
                Payload::ImportSection(reader) => {
                    for import in reader {
                        let import = import?;
                        if let TypeRef::Func(ty) = import.ty {
                            let index = signatures.len() as u32;
                            signatures.push(ty);
                            if let Some(span) = source.imports.get(&index) {
                                edges.push((span, index, import.module, import.name));
                                continue;
                            }
                            native += 1;
                        }
                        ensure!(entry, "native imports in source libraries are unsupported");
                    }
                }
                Payload::FunctionSection(reader) => {
                    for ty in reader {
                        signatures.push(ty?);
                    }
                }
                Payload::ExportSection(reader) => {
                    for export in reader {
                        let export = export?;
                        if export.kind == ExternalKind::Func {
                            exports.insert(export.name, export.index);
                        }
                    }
                }
                Payload::Version { .. }
                | Payload::End(_)
                | Payload::CodeSectionStart { .. }
                | Payload::CodeSectionEntry(_)
                | Payload::CustomSection(_) => {}
                _ => ensure!(
                    entry,
                    "source libraries support functions only, no state or start section"
                ),
            }
        }
        ensure!(
            edges.len() == source.imports.len(),
            "unresolved import-source declaration"
        );
        if entry {
            self.native_count = native;
        }
        let import_count = native + edges.len() as u32;
        let mut functions = vec![0; import_count as usize];
        for (span, index, module, name) in edges {
            functions[index as usize] = self
                .resolve(path, module, name, signature(index))
                .with_context(|| {
                    source::expand::Located(
                        span.start,
                        format!("{span}: import-source {module:?} {name:?}"),
                    )
                })?;
        }
        let mut host = 0;
        for i in 0..import_count {
            if !source.imports.contains_key(&i) {
                functions[i as usize] = host;
                host += 1;
            }
        }
        let start = self.native_count + self.functions.len();
        functions
            .extend((import_count..signatures.len() as u32).map(|i| start + (i - import_count)));
        // All dependencies have been emitted. Prove the full destination
        // range before the infallible Reencode::type_index translation.
        let type_end = self
            .type_members
            .checked_add(types.members()?)
            .context("linked type member count overflow")?;
        let mut map = Indices {
            type_base: self.type_members,
            functions,
        };

        let display = |span: &Span| display_span(span, location);
        if let (Some(map), Some((raw, expanded))) = (&mut self.locations, location) {
            let file = path.strip_prefix(&self.root)?;
            map.record(start, file, &source.wat, raw, expanded)?;
        }
        let mut benchmarks = vec![];
        for (index, span, case) in source.benchmarks {
            let located = |message| {
                source::expand::Located(span.start, format!("{}: {message}", display(&span)))
            };
            ensure!(index >= import_count, located("cannot benchmark an import"));
            let name = exports
                .iter()
                .find(|(_, i)| **i == index)
                .with_context(|| located("benchmark requires an exported function"))?
                .0;
            let bound = case.bind(name, types.function(signatures[index as usize])?);
            let case = bound.with_context(|| located("invalid inline benchmark"))?;
            benchmarks.push((span, case));
        }
        crate::measure::validate_cases(
            benchmarks.iter().map(|(_, case)| case),
            |index, message| {
                let span = &benchmarks[index].0;
                source::expand::Located(span.start, format!("{}: {message}", display(span))).into()
            },
        )?;
        if entry {
            self.benchmarks = benchmarks.into_iter().map(|(_, case)| case).collect();
        }
        let mut cases = Vec::new();
        let mut counts = BTreeMap::new();
        for test in source.tests {
            ensure!(
                test.function >= import_count,
                source::expand::Located(
                    test.span.start,
                    format!("{}: cannot test an imported function", display(&test.span))
                )
            );
            let name = exports
                .iter()
                .find(|(_, i)| **i == test.function)
                .map(|(name, _)| *name)
                .with_context(|| {
                    source::expand::Located(
                        test.span.start,
                        format!(
                            "{}: test requires an exported function",
                            display(&test.span)
                        ),
                    )
                })?;
            let ordinal = counts.entry(name).or_insert(0);
            let ty = types.function(signatures[test.function as usize])?;
            let start = test.span.start;
            let case =
                Case::new_with_location(name, *ordinal, ty, test, display).with_context(|| {
                    source::expand::Located(start, format!("invalid inline test for {name:?}"))
                })?;
            cases.push(case);
            *ordinal += 1;
        }
        // Hash normalized bodies before contracts add wrappers. Include all
        // linked modules and length-prefix each to keep boundaries explicit.
        self.code_hash
            .update((source.wasm.len() as u64).to_le_bytes());
        self.code_hash.update(&source.wasm);
        let mut preconditions = BTreeMap::new();
        // Source imports use the library's existing wrapper. The validator
        // sees their local indices, while metadata follows the linked index.
        for &index in source.imports.keys() {
            if let Some(rule) = self.linked_contracts.get(&map.function_index(index)) {
                if let Some(pre) = &rule.contract.requires {
                    preconditions.insert(index, (rule.arity, pre.evaluator()?));
                }
            }
        }
        let mut rules = BTreeMap::new();
        for (index, mut rule) in source.rules {
            let at_contract = |message| {
                source::expand::Located(
                    rule.span.start,
                    format!("{}: {message}", display(&rule.span)),
                )
            };
            ensure!(
                index >= import_count,
                at_contract("cannot attach a contract to an imported function")
            );
            let mut aliases = exports
                .iter()
                .filter_map(|(name, i)| (*i == index).then_some(*name));
            let name = aliases
                .next()
                .with_context(|| at_contract("contract requires an exported function"))?;
            let ty = signatures[index as usize];
            crate::suite::generate::apply(name, types.function(ty)?, &rule, &mut cases, display)?;
            if let Some(pre) = &rule.contract.requires {
                preconditions.insert(index, (rule.arity, pre.evaluator()?));
            }
            if rule.guarded() {
                let original = map.function_index(index);
                // Old indices stay valid inside the code section. Redirect
                // calls, table entries and exports to appended wrappers.
                map.functions[index as usize] = self.native_count
                    + self.functions.len()
                    + (signatures.len() as u32 - import_count)
                    + self.wrappers.len() as u32;
                self.wrappers
                    .push((map.type_index(ty), rule.wrapper(original)?));
            }
            // Cases above still use expanded positions for diagnostics.
            // Report rules in their declaring module, even when re-exported.
            if let Some((raw, expansion)) = location.filter(|(_, e)| !e.origins.is_empty()) {
                for span in std::iter::once(&mut rule.span).chain(
                    rule.properties
                        .iter_mut()
                        .map(|property| &mut property.span),
                ) {
                    let start = expansion.original(span.start);
                    // Map the closing parenthesis, not the next token.
                    let end = expansion.original(span.end - 1) + 1;
                    *span = Span::at(raw, start, end - start);
                }
            }
            let test_rule = source::contract::Rule {
                span: rule.span.clone(),
                origin: if entry {
                    None
                } else {
                    Some(path.strip_prefix(&self.root)?.to_owned())
                },
                arity: rule.arity,
                contract: rule.contract.clone(),
                properties: Vec::new(),
            };
            if entry {
                for alias in aliases {
                    self.test_contracts
                        .insert(alias.to_owned(), test_rule.clone());
                }
            } else {
                let linked_index = map.function_index(index);
                if let Some(allowed) = &rule.contract.effects {
                    self.linked_effects
                        .insert(linked_index, (name.to_owned(), allowed.clone()));
                }
                self.linked_contracts.insert(linked_index, test_rule);
            }
            rules.insert(name.to_owned(), rule);
        }
        source::effects::check_literal_calls(&source.wasm, &mut preconditions, |offset| {
            if let Some(at) = source::binary_location(&source.wat, &source.wasm, offset) {
                let span = display(&Span::at(&source.wat, at, 1));
                // Keep the expanded byte for the existing query and editor map.
                source::expand::Located(at, span.to_string())
            } else {
                source::expand::Located(0, format!("call offset {offset}"))
            }
        })?;
        if entry {
            self.tests = cases;
            for (&name, &index) in &exports {
                if index < import_count {
                    if let Some(rule) = self.linked_contracts.get(&map.function_index(index)) {
                        self.test_contracts.insert(name.to_owned(), rule.clone());
                    }
                }
            }
        } else {
            // Validate each library in isolation. Its cases are never
            // emitted and do not consume the entry's test grant.
            Case::normalize_identities(&mut cases, display)?;
        }
        let exports = exports
            .into_iter()
            .map(|(name, i)| {
                let signature = signature(i);
                (
                    name.to_owned(),
                    Function {
                        type_id: signature.id,
                        signature: signature.abi.clone(),
                        index: map.function_index(i),
                    },
                )
            })
            .collect();
        self.customs.extend(source.customs);
        let encoded = self.encode(&source.wasm, &source.imports, &mut map, entry);
        let bytes = if let Some(at) = source.hint_site {
            encoded.with_context(|| {
                let byte = location.map_or(at, |(_, expansion)| expansion.original(at));
                source::expand::Located(at, format!("branch hint at byte {byte}"))
            })?
        } else {
            encoded?
        };
        self.type_members = type_end;
        if entry {
            if self.probes.is_none() {
                source::effects::check_linked(
                    &bytes,
                    &source::effects::limits(&rules),
                    &self.linked_effects,
                )?;
            }
            self.rules = rules;
        }
        Ok((exports, bytes))
    }

    fn check_library_effects(&self) -> Result<()> {
        if self.linked_effects.is_empty() {
            return Ok(());
        }
        // Signature-only requests have no entry module. Analyze their
        // assembled code with the same function indices as an ordinary link.
        let mut module = enc::Module::new();
        module.section(&self.types);
        module.section(&self.imports);
        module.section(&self.functions);
        module.section(&self.code);
        source::effects::check_linked(
            &module.finish(),
            &source::effects::Limits::new(),
            &self.linked_effects,
        )
    }

    fn encode(
        &mut self,
        bytes: &[u8],
        sources: &BTreeMap<u32, Span>,
        map: &mut Indices,
        entry: bool,
    ) -> Result<Vec<u8>> {
        let mut module = enc::Module::new();
        let mut exports = enc::ExportSection::new();
        let mut elements = enc::ElementSection::new();
        let mut tables = enc::TableSection::new();
        let mut memories = enc::MemorySection::new();
        let mut tags = enc::TagSection::new();
        let mut globals = enc::GlobalSection::new();
        let mut start = None;
        let mut count = None;
        let mut data = enc::DataSection::new();
        let mut imported = 0;
        let first = self.code.len();
        let mut input_hints = hints::Section::default();
        let mut code_started = false;
        for item in Parser::new(0).parse_all(bytes) {
            match item? {
                Payload::TypeSection(r) => map.parse_type_section(&mut self.types, r)?,
                Payload::ImportSection(r) => {
                    for import in r {
                        let import = import?;
                        if matches!(import.ty, TypeRef::Func(_)) {
                            imported += 1;
                            if sources.contains_key(&(imported - 1)) {
                                continue;
                            }
                        }
                        map.parse_import(&mut self.imports, import)?;
                    }
                }
                Payload::FunctionSection(r) => {
                    map.parse_function_section(&mut self.functions, r)?
                }
                Payload::CodeSectionStart { .. } => code_started = true,
                // WATT-059 Check the same remapping in guest compilation and measurement.
                Payload::CustomSection(section) if section.name() == hints::NAME => {
                    input_hints.read(section.data(), code_started, &mut self.hints)?;
                }
                Payload::CodeSectionEntry(body) => {
                    // A contract wrapper redirects calls and exports. The
                    // hints still belong to the original, emitted body.
                    let mut sites = input_hints.body(
                        imported + (self.code.len() - first),
                        self.native_count + self.code.len(),
                        body.range().start,
                        &mut self.hints,
                    );
                    match &mut self.probes {
                        Some(probes) if entry => {
                            probes.body(map, &mut self.code, body, &mut sites)?
                        }
                        _ if !entry || !sites.is_empty() => {
                            let mut function = map.new_function_with_parsed_locals(&body)?;
                            let mut reader = body.get_operators_reader()?;
                            while !reader.eof() {
                                let position = reader.original_position();
                                let instruction = map.parse_instruction(&mut reader)?;
                                // A library export can be the sole declaration authorizing
                                // ref.func. Record the emitted post-contract reference
                                // before dropping the export at the entry boundary.
                                if !entry {
                                    if let enc::Instruction::RefFunc(index) = instruction {
                                        self.library_references.insert(index);
                                    }
                                }
                                sites.record(position, &instruction, &function)?;
                                function.instruction(&instruction);
                            }
                            self.code.function(&function);
                        }
                        _ => map.parse_function_body(&mut self.code, body)?,
                    }
                    sites.finish()?;
                }
                Payload::ExportSection(r) if entry => map.parse_export_section(&mut exports, r)?,
                Payload::StartSection { func, .. } => {
                    start = Some(enc::StartSection {
                        function_index: map.function_index(func),
                    })
                }
                Payload::ElementSection(r) => map.parse_element_section(&mut elements, r)?,
                // WATT-060 Preserve table indices and reference element types through linking and validation.
                Payload::TableSection(r) => map.parse_table_section(&mut tables, r)?,
                // WATT-063 Retain memory indices for operations, segments, ownership and limits.
                Payload::MemorySection(r) => map.parse_memory_section(&mut memories, r)?,
                // Only the entry owns tags. Their indices keep imported tags
                // first, but signatures move after the linked library types.
                Payload::TagSection(r) => map.parse_tag_section(&mut tags, r)?,
                // WATT-062 Validate extended initializer operands and remap imported globals.
                Payload::GlobalSection(r) => map.parse_global_section(&mut globals, r)?,
                Payload::DataCountSection { count: n, .. } => {
                    count = Some(enc::DataCountSection { count: n })
                }
                Payload::DataSection(r) => map.parse_data_section(&mut data, r)?,
                Payload::Version { .. }
                | Payload::End(_)
                | Payload::CustomSection(_)
                | Payload::ExportSection(_) => {}
                _ => bail!("unsupported module section"),
            }
        }
        input_hints.finish(code_started)?;
        for (ty, body) in self.wrappers.drain(..) {
            self.functions.function(ty);
            self.code.function(&body);
        }
        if !entry {
            return Ok(Vec::new());
        }
        if let Some(probes) = &self.probes {
            probes.declare(&mut globals, &mut exports);
        }
        if !self.types.is_empty() {
            module.section(&self.types);
        }
        if !self.imports.is_empty() {
            module.section(&self.imports);
        }
        if !self.functions.is_empty() {
            module.section(&self.functions);
        }
        if !tables.is_empty() {
            module.section(&tables);
        }
        if !memories.is_empty() {
            module.section(&memories);
        }
        if !tags.is_empty() {
            module.section(&tags);
        }
        if !globals.is_empty() {
            module.section(&globals);
        }
        if !exports.is_empty() {
            module.section(&exports);
        }
        if let Some(start) = start {
            module.section(&start);
        }
        // Append a declarative segment after all entry segments so that
        // table.init and elem.drop retain their original operand indices.
        if !self.library_references.is_empty() {
            let functions: Vec<_> = self.library_references.iter().copied().collect();
            elements.declared(enc::Elements::Functions(&functions));
        }
        if !elements.is_empty() {
            module.section(&elements);
        }
        if let Some(count) = count {
            module.section(&count);
        }
        if !source::custom::declares_hints(&self.customs) {
            self.hints.emit(&mut module);
        }
        if !self.code.is_empty() {
            module.section(&self.code);
        }
        if !data.is_empty() {
            module.section(&data);
        }
        source::custom::insert(module.finish(), &mut self.customs, Some(&self.hints))
    }
}

// The validator has already enforced the source profile. Keep the original
// module-local signatures for inline metadata and diagnostics. Canonical
// signatures from the shared validator are only for comparing imports.
#[derive(Default)]
struct RawTypeLayout {
    signatures: Vec<Option<FuncType>>,
}

impl RawTypeLayout {
    fn decode(reader: wasmparser::TypeSectionReader<'_>) -> Result<Self> {
        let mut signatures = Vec::new();
        for group in reader {
            for ty in group?.into_types() {
                signatures.push(match ty.composite_type.inner {
                    wasmparser::CompositeInnerType::Func(func) => Some(func),
                    _ => None,
                });
            }
        }
        Ok(Self { signatures })
    }

    fn members(&self) -> Result<u32> {
        u32::try_from(self.signatures.len()).context("linked type member count overflow")
    }

    fn function(&self, index: u32) -> Result<&FuncType> {
        self.signatures
            .get(index as usize)
            .and_then(Option::as_ref)
            .with_context(|| format!("missing function type at raw index {index}"))
    }
}

#[cfg(any(test, feature = "native-operator-profiles"))]
// This private grant is separate from ordinary GC artifact validation.
pub(crate) fn gc_operator_features() -> WasmFeatures {
    runtime_profile(ExecutionProfile::Deterministic) | WasmFeatures::GC
}

// The operator grants this path before the first read. Keep source input
// separate from raw Wasm and never fall back to another compiler or profile.
#[cfg(any(test, feature = "native-operator-profiles"))]
pub(crate) fn build_gc_source(path: &Path) -> Result<Vec<u8>> {
    #[cfg(target_os = "linux")]
    {
        build_gc_source_in(&std::env::current_dir()?, path)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = path;
        bail!("local GC source snapshots require Linux with procfs")
    }
}

#[cfg(all(target_os = "linux", any(test, feature = "native-operator-profiles")))]
fn build_gc_source_in(root: &Path, path: &Path) -> Result<Vec<u8>> {
    let relative = if path.is_absolute() {
        path.strip_prefix(root)
            .context("GC source entry outside workspace")?
    } else {
        path.strip_prefix(".").unwrap_or(path)
    };
    let entry = relative.to_str().context("invalid UTF-8 source entry")?;
    let snapshot = crate::build_jobs::operator_source_files(root, relative)?;
    let mut files = BTreeMap::new();
    for (name, bytes) in &snapshot {
        let text = std::str::from_utf8(bytes)?;
        source::check_gc_operator_source(text).with_context(|| name.clone())?;
        files.insert(PathBuf::from(name), text);
    }
    let bytes = link_gc_sources(entry, &files).with_context(|| entry.to_owned())?;
    for payload in Parser::new(0).parse_all(&bytes) {
        if let Payload::ImportSection(imports) = payload? {
            ensure!(
                imports.count() == 0,
                "GC operator requires an import-free raw module"
            );
        }
    }
    Ok(bytes)
}

#[cfg(test)]
pub(crate) fn selected_gc_source(entry: &str, files: &BTreeMap<PathBuf, &str>) -> Result<Vec<u8>> {
    link_gc_sources(entry, files)
}

// The linker accepts immutable, preselected source buffers only. No path
// is opened and only the complete revalidated module may cross the boundary.
#[cfg(any(test, all(target_os = "linux", feature = "native-operator-profiles")))]
fn link_gc_sources(entry: &str, files: &BTreeMap<PathBuf, &str>) -> Result<Vec<u8>> {
    let path = snapshot_import(Path::new(""), entry)
        .filter(|path| !path.as_os_str().is_empty())
        .context("invalid GC source entry")?;
    let raw = *files
        .get(&path)
        .context("GC source entry outside selection")?;
    let expansion = checked_expansion(raw.into())?;
    let features = gc_operator_features();
    let mut linker = Linker {
        stack: vec![path.clone()],
        buffers: Some(files),
        selected_only: true,
        entry_expansion: Some((raw, &expansion)),
        validator: Some(Box::new(Validator::new_with_features(features))),
        ..Default::default()
    };
    let (_, bytes) = linker.compile_entry(&path, expansion.text.as_str().into())?;
    Validator::new_with_features(features).validate_all(&bytes)?;
    Ok(bytes)
}

#[cfg(test)]
#[path = "../tests/unit/compiler.rs"]
mod tests;

#[cfg(test)]
mod gc_canonical_import_tests {
    use super::*;

    #[test]
    fn component_module_types_are_not_import_signatures() -> Result<()> {
        // Only a component can produce the non-subtype core ID. Exercise
        // that boundary without allowing components in the source profile.
        let bytes = wat::parse_str("(component (core type (module)))")?;
        assert!(validate_for_build(&bytes).is_err());
        let features = WasmFeatures::WASM2 | WasmFeatures::COMPONENT_MODEL;
        let checked = Validator::new_with_features(features).validate_all(&bytes)?;
        assert_eq!(checked.type_count(), 1);
        let error = canonical_function_type(&checked, 0).unwrap_err();
        assert_eq!(error.to_string(), "missing function type");
        Ok(())
    }

    #[test]
    fn type_only_imports_follow_recursive_members_and_check_canonical_kind() -> Result<()> {
        let raw = r#"(module
            (type $before (func))
            (rec (type $node (struct (field (ref null $items))))
                 (type $items (array (ref null $node))))
            (import-source "lib.watt" "node" (type $F (func (param (ref null $node)))))
            (type $after (func (result i32)))
            (import-source "lib.watt" "items" (type $G (func (param (ref null $items))))))"#;
        let source = source::parse(raw)?;
        assert_eq!(
            source
                .type_imports
                .iter()
                .map(|edge| edge.type_index)
                .collect::<Vec<_>>(),
            [3, 5]
        );
        validate_for_build(&source.wasm)?;
        assert!(validate(&source.wasm).is_err());
        let checked = Validator::new_with_features(
            runtime_profile(ExecutionProfile::Deterministic) | WasmFeatures::GC,
        )
        .validate_all(&source.wasm)?;
        assert_eq!(checked.type_count(), 6);
        assert!(canonical_function_type(&checked, 0)?
            .abi
            .params()
            .is_empty());
        assert!(canonical_function_type(&checked, 1).is_err());
        assert!(canonical_function_type(&checked, 2).is_err());
        assert!(canonical_function_type(&checked, 6).is_err());
        assert!(canonical_function_type(&checked, u32::MAX).is_err());
        let first = canonical_function_type(&checked, source.type_imports[0].type_index)?;
        let second = canonical_function_type(&checked, source.type_imports[1].type_index)?;
        assert_eq!(first.abi.params().len(), 1);
        assert_eq!(second.abi.params().len(), 1);
        // Canonical references to the different recursive members cannot be
        // mistaken for one another just because the signatures are scalar-sized.
        assert_ne!(first.abi, second.abi);
        assert_ne!(first.id, second.id);
        Ok(())
    }
}
