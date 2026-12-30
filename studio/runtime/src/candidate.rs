//! Narrow WASI adapter for an untrusted, user-built tool. No imports
//! from the Worker. Only the trusted Worker frames the input and outputs.
use super::{interpreted_module, interpreter, Linker, Store, StoreLimitsBuilder, INPUT, OUTPUT};
use wasmi::{Caller, Error, StoreLimits};
use wasmparser::{Parser, Payload, TypeRef, Validator, WasmFeatures};

#[path = "../../../src/compiler/hints/section.rs"]
pub(super) mod section;

const WASI: &str = "wasi_snapshot_preview1";
const LIMIT: usize = 1 << 20;
type Result<T> = std::result::Result<T, Error>;

// Only the trusted Worker fills this allocation, once per fresh interpreter.
// The guest can only read it as stdin through the library role.
thread_local! {
    pub(super) static CATALOG: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
}

#[no_mangle]
pub extern "C" fn prepare_catalog(size: usize) -> *mut u8 {
    assert!(size <= 4 * LIMIT);
    CATALOG.with_borrow_mut(|data| {
        data.resize(size, 0);
        data.as_mut_ptr()
    })
}

struct Descriptor {
    index: usize,
    offset: usize,
    rights: u64,
}

struct Workspace {
    isolated: bool,
    // Only role 6 receives a private copy of a virtual disk.
    mounted: bool,
    descriptors: Vec<Option<Descriptor>>,
    changed: std::collections::BTreeSet<usize>,
    limits: StoreLimits,
    args: Vec<Vec<u8>>,
    files: Vec<(Vec<u8>, Vec<u8>)>,
    outputs: Vec<(Vec<u8>, Vec<u8>)>,
    opened: Vec<bool>,
    exclusive: bool,
    log: Vec<u8>,
    // Structured WASI results keep stderr separate from stdout.
    stderr: Option<Vec<u8>>,
    names: Vec<Vec<u8>>,
    stdin: Vec<u8>,
    cursor: usize,
    // Compare a large export in place instead of buffering a second catalog.
    export_offset: Option<usize>,
    launches: Vec<u8>,
    // File tools may keep one reader and one writer open simultaneously.
    input: Option<(usize, usize)>,
    output: Option<usize>,
    budget: usize,
}

fn require(condition: bool) -> Result<()> {
    condition
        .then_some(())
        .ok_or_else(|| Error::new("Tool I/O limit or invalid request"))
}

fn slice(bytes: &mut [u8], start: u32, length: usize) -> Result<&mut [u8]> {
    bytes
        .get_mut(start as usize..)
        .and_then(|tail| tail.get_mut(..length))
        .ok_or_else(|| Error::new("Invalid guest pointer"))
}

fn put(bytes: &mut [u8], start: u32, value: usize) -> Result<()> {
    slice(bytes, start, 4)?.copy_from_slice(&(value as u32).to_le_bytes());
    Ok(())
}

type Guest<'a> = Caller<'a, Workspace>;
fn access<'a>(caller: &'a mut Guest<'_>) -> Result<(&'a mut [u8], &'a mut Workspace)> {
    let memory = caller
        .get_export("memory")
        .and_then(|e| e.into_memory())
        .ok_or_else(|| Error::new("Missing tool memory"))?;
    let (bytes, state) = memory.data_and_store_mut(caller);
    // Fuel bounds Wasm instructions. Charge host calls and copied bytes
    // separately so short loops cannot request unbounded host work.
    state.charge(1024)?;
    Ok((bytes, state))
}

impl Workspace {
    fn charge(&mut self, n: usize) -> Result<()> {
        self.budget = self
            .budget
            .checked_sub(n)
            .ok_or_else(|| Error::new("Tool I/O budget exhausted"))?;
        Ok(())
    }
}

fn transfer(
    mut caller: Guest<'_>,
    fd: u32,
    vec: u32,
    count: u32,
    done: u32,
    write: bool,
) -> Result<i32> {
    let (mem, state) = access(&mut caller)?;
    require(count == 1)?;
    let v = slice(mem, vec, 8)?;
    let start = u32::from_le_bytes(v[..4].try_into().unwrap());
    let length = u32::from_le_bytes(v[4..].try_into().unwrap()) as usize;
    let buf = slice(mem, start, length)?;
    if state.mounted && fd >= 4 {
        state.charge(length)?;
        let Some(Some(handle)) = state.descriptors.get_mut((fd - 4) as usize) else {
            return Ok(8);
        };
        let rights = if write { 64 } else { 2 };
        if handle.rights & rights == 0 {
            return Ok(76);
        }
        let bytes = &mut state.files[handle.index].1;
        let pos = handle.offset;
        let n = if write {
            require(pos + length <= LIMIT)?;
            bytes.resize(bytes.len().max(pos + length), 0);
            bytes[pos..pos + length].copy_from_slice(buf);
            state.changed.insert(handle.index);
            length
        } else {
            let start = pos.min(bytes.len());
            let n = length.min(bytes.len() - start);
            buf[..n].copy_from_slice(&bytes[start..start + n]);
            n
        };
        handle.offset += n;
        put(mem, done, n)?;
        return Ok(0);
    }
    let n = if let (true, 1, Some(offset)) = (write, fd, state.export_offset) {
        // Only compare bytes already charged to stdin. A successful write advances
        // a single cursor, so even a private reader can compare each byte at most
        // once. The host call and the one additional LF remain chargeable.
        require(length <= state.stdin.len() + 1 - offset)?;
        let end = offset + length;
        let remaining = state.stdin.get(offset..).unwrap_or_default();
        let n = remaining.len().min(length);
        require(end.min(state.stdin.len()) <= state.cursor)?;
        require(buf[..n] == remaining[..n] && (n == length || &buf[n..] == b"\n"))?;
        state.charge(length - n)?;
        state.export_offset = Some(end);
        length
    } else if write {
        state.charge(length)?;
        let dest = match (fd, state.output) {
            (1, _) => &mut state.log,
            (2, _) => state.stderr.as_mut().unwrap_or(&mut state.log),
            (5, Some(index)) => &mut state.outputs[index].1,
            _ => return Ok(8),
        };
        require(dest.len() + length <= LIMIT)?;
        dest.extend_from_slice(buf);
        length
    } else if fd == 0 {
        let n = length.min(state.stdin.len() - state.cursor);
        state.charge(n)?;
        buf[..n].copy_from_slice(&state.stdin[state.cursor..state.cursor + n]);
        state.cursor += n;
        n
    } else {
        let (4, Some((index, pos))) = (fd, state.input) else {
            return Ok(8);
        };
        let n = length.min(state.files[index].1.len() - pos);
        state.charge(n)?;
        buf[..n].copy_from_slice(&state.files[index].1[pos..pos + n]);
        state.input = Some((index, pos + n));
        n
    };
    put(mem, done, n)?;
    Ok(0)
}

fn entry_name(mut c: Guest, i: u32, p: u32) -> Result<i32> {
    let (mem, s) = access(&mut c)?;
    let Some(name) = s.names.get(i as usize) else {
        return Ok(0);
    };
    slice(mem, p, name.len())?.copy_from_slice(name);
    Ok(name.len() as i32)
}

fn launch(mut c: Guest, mode: u32, count: u32, p: u32) -> Result<i32> {
    let (mem, s) = access(&mut c)?;
    require(
        matches!(mode, 0..=6 | 8..=12 | 20 | 28)
            && (1..=64).contains(&count)
            && s.launches.len() < 16384,
    )?;
    s.launches.extend([mode as u8, count as u8]);
    let mut left = 3584;
    for i in 0..count {
        let ptr = u32::from_le_bytes(slice(mem, p.saturating_add(i * 4), 4)?.try_into().unwrap());
        let arg = mem.get(ptr as usize..).unwrap_or_default();
        let n = arg
            .iter()
            .take(left)
            .position(|v| *v == 0)
            .ok_or_else(|| Error::new("Invalid launch"))?
            + 1;
        left -= n;
        s.launches.extend_from_slice(&arg[..n]);
    }
    Ok(0)
}

fn args_sizes_get(mut c: Guest, n: u32, size: u32) -> Result<i32> {
    let (mem, s) = access(&mut c)?;
    put(mem, n, s.args.len())?;
    put(mem, size, s.args.iter().map(Vec::len).sum())?;
    Ok(0)
}

fn args_get(mut c: Guest, table: u32, mut dest: u32) -> Result<i32> {
    let (mem, s) = access(&mut c)?;
    s.charge(s.args.iter().map(Vec::len).sum())?;
    for (i, arg) in s.args.iter().enumerate() {
        put(mem, table.saturating_add(i as u32 * 4), dest as usize)?;
        slice(mem, dest, arg.len())?.copy_from_slice(arg);
        dest += arg.len() as u32;
    }
    Ok(0)
}

fn fd_prestat_get(mut c: Guest, fd: u32, p: u32) -> Result<i32> {
    if c.data().isolated {
        return Ok(8);
    }
    require(fd == 3)?;
    let (mem, _) = access(&mut c)?;
    put(mem, p, 0)?;
    put(mem, p.saturating_add(4), 5)?;
    Ok(0)
}

fn fd_prestat_dir_name(mut c: Guest, fd: u32, p: u32, n: u32) -> Result<i32> {
    if c.data().isolated {
        return Ok(8);
    }
    require(fd == 3 && n == 5)?;
    slice(access(&mut c)?.0, p, 5)?.copy_from_slice(b"/home");
    Ok(0)
}

#[allow(clippy::too_many_arguments)]
fn path_open(
    mut c: Guest,
    fd: u32,
    lookup: u32,
    p: u32,
    n: u32,
    flags: u32,
    rights: u64,
    inherit: u64,
    options: u32,
    out: u32,
) -> Result<i32> {
    let (mem, s) = access(&mut c)?;
    require(fd == 3)?;
    let path = slice(mem, p, n as usize)?;
    if s.mounted {
        // No path reaches a host filesystem. Charge even failing scans.
        require(lookup == 0 && inherit == 0 && options == 0 && n <= 512)?;
        s.charge(32 * (s.files.len() + s.names.len()))?;
        let name = std::str::from_utf8(path).map_err(|_| Error::new("Invalid disk path"))?;
        if name.contains(['\\', ':'])
            || name.chars().any(char::is_control)
            || name.split('/').any(|p| matches!(p, "" | "." | ".."))
        {
            return Ok(76);
        }
        let create = flags & 1 != 0;
        let exclusive = flags & 4 != 0;
        let truncate = flags & 8 != 0;
        if flags & !13 != 0
            || rights & !66 != 0
            || (exclusive && !create)
            || ((create || truncate) && rights & 64 == 0)
        {
            return Ok(76);
        }
        let Some(slot) = s.descriptors.iter().position(Option::is_none) else {
            return Ok(33);
        };
        let mut existing = None;
        for (i, (other, _)) in s.files.iter().enumerate() {
            if other == path {
                existing = Some(i);
            } else if other
                .strip_prefix(&*path)
                .is_some_and(|p| p.starts_with(b"/"))
                || path
                    .strip_prefix(other.as_slice())
                    .is_some_and(|p| p.starts_with(b"/"))
            {
                return Ok(54);
            }
        }
        if s.names.iter().any(|dir| dir == path) {
            return Ok(54);
        }
        let index = match existing {
            Some(_) if exclusive => return Ok(20),
            Some(i) => i,
            None if !create => return Ok(44),
            None => {
                require(s.files.len() < 1024)?;
                s.files.push((path.to_vec(), Vec::new()));
                s.files.len() - 1
            }
        };
        if existing.is_none() || truncate {
            s.files[index].1.clear();
            s.changed.insert(index);
        }
        s.descriptors[slot] = Some(Descriptor {
            index,
            offset: 0,
            rights,
        });
        put(mem, out, 4 + slot)?;
        return Ok(0);
    }
    match (flags, rights) {
        (0, 2) if s.input.is_none() => {
            let Some(i) = s.files.iter().position(|(name, _)| name == path) else {
                return Ok(44);
            };
            s.input = Some((i, 0));
        }
        (5 | 9, 64) if s.output.is_none() && (flags == 5) == s.exclusive => {
            let Some(i) = s.outputs.iter().position(|(name, _)| name == path) else {
                return Ok(76);
            };
            if s.exclusive && s.opened[i] {
                return Ok(20);
            }
            s.opened[i] = true;
            s.outputs[i].1.clear();
            s.output = Some(i);
        }
        _ => return Ok(76),
    }
    put(mem, out, if flags == 0 { 4 } else { 5 })?;
    Ok(0)
}

fn fd_close(mut c: Guest, fd: u32) -> Result<i32> {
    let (_, s) = access(&mut c)?;
    if s.mounted {
        let handle = s
            .descriptors
            .get_mut(fd.wrapping_sub(4) as usize)
            .and_then(Option::take);
        return Ok(if handle.is_some() { 0 } else { 8 });
    }
    require(fd == 4 || fd == 5)?;
    if fd == 4 {
        s.input = None;
    } else {
        s.output = None;
    }
    Ok(0)
}
fn fd_read(c: Guest, a: u32, b: u32, d: u32, e: u32) -> Result<i32> {
    transfer(c, a, b, d, e, false)
}

fn fd_write(c: Guest, a: u32, b: u32, d: u32, e: u32) -> Result<i32> {
    transfer(c, a, b, d, e, true)
}

fn exit(code: i32) -> Result<()> {
    Err(Error::i32_exit(code))
}

fn install(linker: &mut Linker<Workspace>, role: u32) -> Result<()> {
    if role == 1 {
        linker.func_wrap("watt_host_v1", "name", entry_name)?;
    }
    if role == 3 {
        // Record requests, never execute them here. The trusted shell must
        // independently authorize the entire sequence before any effect.
        linker.func_wrap("watt_host_v1", "launch", launch)?;
    }
    linker.func_wrap(WASI, "args_sizes_get", args_sizes_get)?;
    linker.func_wrap(WASI, "args_get", args_get)?;
    linker.func_wrap(WASI, "fd_prestat_get", fd_prestat_get)?;
    linker.func_wrap(WASI, "fd_prestat_dir_name", fd_prestat_dir_name)?;
    linker.func_wrap(WASI, "path_open", path_open)?;
    linker.func_wrap(WASI, "fd_close", fd_close)?;
    linker.func_wrap(WASI, "fd_read", fd_read)?;
    linker.func_wrap(WASI, "fd_write", fd_write)?;
    linker.func_wrap(WASI, "proc_exit", exit)?;
    Ok(())
}

// MEMORY64 switches offset decoding to u64 for the whole module. Keep u32
// decoding for narrow-only products, including noncanonical LEB encodings.
fn has_wide_indices(bytes: &[u8]) -> Result<bool> {
    for section in Parser::new(0).parse_all(bytes) {
        match section? {
            Payload::ImportSection(imports) => {
                for import in imports {
                    match import?.ty {
                        TypeRef::Memory(memory) if memory.memory64 => return Ok(true),
                        TypeRef::Table(table) if table.table64 => return Ok(true),
                        _ => {}
                    }
                }
            }
            Payload::MemorySection(memories) => {
                for memory in memories {
                    if memory?.memory64 {
                        return Ok(true);
                    }
                }
            }
            Payload::TableSection(tables) => {
                for table in tables {
                    if table?.ty.table64 {
                        return Ok(true);
                    }
                }
            }
            Payload::CodeSectionStart { .. } => break,
            _ => {}
        }
    }
    Ok(false)
}

// The pinned Threads group consists of fence and 66 memarg operations.
// Match the proposal itself so narrow loads and RMWs get the same check.
fn atomic_memarg(op: wasmparser::Operator<'_>) -> Option<wasmparser::MemArg> {
    macro_rules! operand {
        (threads $arg:ident) => { Some($arg) };
        ($other:ident $($arg:ident)*) => {{
            $(let _ = $arg;)*
            None
        }};
    }
    macro_rules! match_proposal {
        ($( @$proposal:ident $variant:ident $({ $($arg:ident: $ty:ty),* })? => $visit:ident ($($ann:tt)*))*) => {
            match op {
                $(wasmparser::Operator::$variant $({ $($arg),* })? => operand!($proposal $($($arg)*)?),)*
                _ => None,
            }
        };
    }
    wasmparser::for_each_operator!(match_proposal)
}

// Check the compiler's product as data. The compiler itself, executable
// suites and every subsequent run still pass through interpreted_module.
fn validate_product(bytes: &[u8]) -> Result<()> {
    if !Parser::is_core_wasm(bytes) {
        return Err(Error::new("Expected a core WebAssembly module"));
    }
    let wide = has_wide_indices(bytes)?;
    let mut features = WasmFeatures::WASM2
        | WasmFeatures::TAIL_CALL
        | WasmFeatures::EXTENDED_CONST
        | WasmFeatures::MULTI_MEMORY
        | WasmFeatures::FUNCTION_REFERENCES
        | WasmFeatures::EXCEPTIONS
        | WasmFeatures::THREADS
        | WasmFeatures::GC
        | WasmFeatures::RELAXED_SIMD;
    features.set(WasmFeatures::MEMORY64, wide);
    let types = Validator::new_with_features(features).validate_all(bytes)?;
    if !wide {
        return Ok(());
    }
    let types = types.as_ref();
    // wasmparser 0.228.0 checks atomic alignment and index but omits the
    // selected memory's offset bound. Only index validated bodies here.
    let mut parser = Parser::new(0);
    parser.set_features(features);
    for section in parser.parse_all(bytes) {
        if let Payload::CodeSectionEntry(body) = section? {
            for item in body.get_operators_reader()?.into_iter_with_offsets() {
                let (op, at) = item?;
                if let Some(arg) = atomic_memarg(op) {
                    if arg.offset > u64::from(u32::MAX) && !types.memory_at(arg.memory).memory64 {
                        return Err(Error::new(format!(
                            "atomic offset out of range for memory32 at byte {at}"
                        )));
                    }
                }
            }
        }
    }
    Ok(())
}

// Only the trusted Worker fills this buffer for indexing or custom section removal.
// The compiler's 4 MiB output arena is independent of the smaller candidate
// frame. Neither guest code nor the execution adapter can read this buffer.
thread_local! {
    static COMPILER_PRODUCT: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
}

#[no_mangle]
pub extern "C" fn prepare_product(size: usize) -> *mut u8 {
    assert!(size <= 4 * LIMIT);
    COMPILER_PRODUCT.with_borrow_mut(|bytes| {
        bytes.resize(size, 0);
        bytes.as_mut_ptr()
    })
}

// Consume one complete module even on rejection. No compilation or linking.
#[no_mangle]
pub extern "C" fn valid_product() -> i32 {
    i32::from(validate_product(&COMPILER_PRODUCT.take()).is_ok())
}

// The trusted adapter sends length-prefixed byte strings. Only the first
// string is executable. Remaining strings are stdin, argv, outputs, names and file pairs.
pub(super) fn execute(
    mut frame: &[u8],
    argc: usize,
    count: usize,
    names: usize,
    role: u32,
    remaining: &mut u64,
) -> Result<Vec<u8>> {
    let take = |data: &mut &[u8]| -> Result<Vec<u8>> {
        let n = u32::from_le_bytes(
            data.split_off(..4)
                .ok_or_else(|| Error::new("Missing size"))?
                .try_into()
                .unwrap(),
        ) as usize;
        Ok(data
            .split_off(..n)
            .ok_or_else(|| Error::new("Missing bytes"))?
            .to_vec())
    };
    let engine = interpreter();
    let code = take(&mut frame)?;
    if role == 8 {
        require(argc == 2 && count == 0 && names == 0 && code.len() <= 128 * 1024)?;
        let program = take(&mut frame)?;
        let compiler = take(&mut frame)?;
        let input = take(&mut frame)?;
        let mut saved = std::collections::BTreeMap::new();
        while !frame.is_empty() {
            let path = take(&mut frame)?;
            require(saved.len() < 128 && saved.insert(path, take(&mut frame)?).is_none())?;
        }
        let response = super::editor::lsp(&engine, &code, program, compiler, &input, saved)?;
        let mut result = (response.len() as u32).to_le_bytes().to_vec();
        result.extend(response);
        result.extend(0u32.to_le_bytes());
        return Ok(result);
    }
    if role == 7 {
        require(code.len() <= 128 * 1024 && argc == 3 && count == 0 && names == 0)?;
        let driver = take(&mut frame)?;
        let program = take(&mut frame)?;
        let path = String::from_utf8(take(&mut frame)?)
            .ok()
            .ok_or(Error::new("Invalid source path"))?;
        let text = take(&mut frame)?;
        require(frame.is_empty())?;
        let proposal = super::editor::run(&engine, &driver, &code, program, path, text)?;
        require(proposal.len() + 8 <= LIMIT)?;
        let mut result = (proposal.len() as u32).to_le_bytes().to_vec();
        result.extend(proposal);
        result.extend(0u32.to_le_bytes());
        return Ok(result);
    }
    // A compiler may produce two Wasm modules and a JSON report. A
    // library install may create one file per virtual disk slot.
    // Role 10 narrows the ordinary compiler grant to a single build.
    // It adds metadata validation without changing the compiler's argv.
    let inspect = role == 10;
    let role = if inspect { 0 } else { role };
    let isolated = role == 5;
    let mounted = role == 6;
    let report = role == 9;
    let source_tool = role == 2 || report;
    let exclusive = role == 4;
    let max_outputs = match role {
        4 => 128,
        // A directory disk grants a marker plus one output per source.
        // The frame and aggregate byte limits still apply.
        1 => 64,
        0 => 3,
        _ => 2,
    };
    require(
        code.len() <= 128 * 1024 && argc <= 64 && count <= max_outputs && (role <= 6 || report),
    )?;
    let module = interpreted_module(&engine, &code)?;
    let mut state = Workspace {
        limits: StoreLimitsBuilder::new()
            .memory_size(16 << 20)
            .table_elements(4096)
            .memories(1)
            .tables(1)
            .instances(1)
            .build(),
        args: vec![],
        stdin: take(&mut frame)?,
        cursor: 0,
        export_offset: None,
        names: vec![],
        launches: vec![],
        files: vec![],
        outputs: vec![],
        opened: vec![false; count],
        exclusive,
        log: vec![],
        stderr: (isolated || mounted || report).then(Vec::new),
        isolated,
        mounted,
        descriptors: (0..64).map(|_| None).collect(),
        changed: Default::default(),
        input: None,
        output: None,
        budget: 8 << 20,
    };
    for _ in 0..argc {
        let mut arg = take(&mut frame)?;
        arg.push(0);
        state.args.push(arg);
    }
    for _ in 0..count {
        state.outputs.push((take(&mut frame)?, vec![]));
    }
    if inspect {
        require(
            argc == 5
                && count == 1
                && names == 0
                && state.stdin.is_empty()
                && state.args[1] == b"build\0"
                && state.args[3] == b"-o\0"
                && state.args[4].strip_suffix(&[0]) == Some(state.outputs[0].0.as_slice()),
        )?;
    }
    for _ in 0..names {
        state.names.push(take(&mut frame)?);
    }
    while !frame.is_empty() {
        state.files.push((take(&mut frame)?, take(&mut frame)?));
    }
    require(!mounted || (count == 0 && names <= 1024 && state.files.len() <= 1024))?;
    require(!isolated || (count == 0 && names == 0 && state.files.is_empty()))?;
    if exclusive {
        require(names == 0 && state.files.is_empty() && state.stdin.is_empty())?;
        state.stdin = CATALOG.take();
        // A regular result includes two length prefixes and the final LF.
        if state.stdin.len() + 9 > LIMIT
            && count == 0
            && argc == 2
            && state.args[0] == b"library.wasm\0"
            && state.args[1] == b"export\0"
        {
            state.export_offset = Some(0);
        }
    }
    // A structured report gets the source tool's read-only input view.
    // It may report a failed check, but has no output files or stdin.
    require(
        !report || (count == 0 && names == 0 && state.files.len() <= 2 && state.stdin.is_empty()),
    )?;
    let mut store = Store::new(&engine, state);
    store.limiter(|s| &mut s.limits);
    let fuel = if role == 0 || source_tool || exclusive {
        200_000_000
    } else {
        10_000_000
    };
    // All selector queries within one editor share this allowance.
    store.set_fuel(fuel.min(*remaining))?;
    let mut linker = Linker::new(&engine);
    install(&mut linker, role)?;
    let instance = linker
        .instantiate(&mut store, &module)?
        .ensure_no_start(&mut store)?;
    if role == 0 {
        if let Some(setting) = instance.get_global(&store, "watt_test_cases") {
            require(
                setting
                    .set(&mut store, wasmi::Val::I32(super::TEST_CASES.get() as i32))
                    .is_ok(),
            )?;
        }
    }
    if source_tool {
        if let Some(setting) = instance.get_global(&store, "watt_lint_diagnostics") {
            require(
                setting
                    .set(&mut store, wasmi::Val::I32(super::LINT_LIMIT.get() as i32))
                    .is_ok(),
            )?;
        }
    }
    let start = instance.get_typed_func::<(), ()>(&store, "_start")?;
    let mut status = 0;
    // A failed nested compiler still consumes the session allowance.
    let outcome = start.call(&mut store, ());
    *remaining = store.get_fuel()?;
    if let Err(error) = outcome {
        if isolated || mounted || report {
            let code = error.i32_exit_status().ok_or(error)?;
            status = u8::try_from(code).map_err(|_| Error::new("Invalid WASI exit status"))?;
        } else if error.i32_exit_status() != Some(0) {
            let text = String::from_utf8_lossy(&store.data().log);
            // The compiler's exit status signals failure. Keep the diagnostic
            // intact for source mapping, but never disguise traps as exits.
            if role == 0 && error.i32_exit_status().is_some() && !text.trim().is_empty() {
                return Err(Error::new(text.trim().to_owned()));
            }
            return Err(Error::new(format!("{error} {text}")));
        }
    }
    let mut result = Vec::new();
    let state = store.into_data();
    if let Some(len) = state.export_offset {
        require(
            state.cursor == state.stdin.len()
                && len == state.stdin.len() + 1
                && state.log.is_empty(),
        )?;
        // Only this successful interpreter path can return a four-byte count.
        // Ordinary guest output always has at least two length prefixes.
        return Ok((len as u32).to_le_bytes().to_vec());
    }
    if let Some(stderr) = state.stderr {
        // Structured results carry two length-prefixed streams and one exit
        // status byte. Read-only roles never append output files.
        require(state.log.len() + stderr.len() + 9 <= LIMIT)?;
        for stream in [state.log, stderr] {
            result.extend_from_slice(&(stream.len() as u32).to_le_bytes());
            result.extend(stream);
        }
        result.push(status);
        // Role 6 appends length-prefixed path/data pairs only on success.
        if mounted && status == 0 {
            for i in state.changed {
                let (name, data) = &state.files[i];
                require(result.len() + name.len() + data.len() + 8 <= LIMIT)?;
                for field in [name, data] {
                    result.extend_from_slice(&(field.len() as u32).to_le_bytes());
                    result.extend(field);
                }
            }
        }
        return Ok(result);
    }
    require(state.opened[..count].iter().all(|opened| *opened))?;
    if role == 0 {
        // The private bound command appends import bindings for duplicate
        // analysis. Its output, like a checked module, is never executed here.
        let product = argc == 5
            && count == 1
            && (state.args[1] == b"build\0"
                || state.args[1] == b"check\0"
                || state.args[1] == b"bound\0")
            && state.args[3] == b"-o\0"
            && state.args[4].strip_suffix(&[0]) == Some(state.outputs[0].0.as_slice());
        for (index, (name, data)) in state.outputs.iter().enumerate() {
            if index == 0 || !name.ends_with(b".json") {
                if product {
                    if state.args[1] == b"bound\0" {
                        // Distinguish invalid compiler output from an unlinked
                        // draft, for which duplicate analysis can still proceed.
                        validate_product(data)
                            .map_err(|e| Error::new(format!("Invalid binding module. {e}")))?;
                    } else {
                        validate_product(data)?;
                    }
                } else {
                    interpreted_module(&engine, data)?;
                }
                if inspect {
                    section::inspect(data, |_| Ok(())).map_err(|e| Error::new(e.to_string()))?;
                }
            }
        }
    }
    let parts = state
        .outputs
        .into_iter()
        .map(|(_, data)| data)
        .chain([state.log, state.launches]);
    for bytes in parts {
        require(result.len() + 4 + bytes.len() <= LIMIT)?;
        result.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        result.extend(bytes);
    }
    Ok(result)
}

#[no_mangle]
pub extern "C" fn candidate(argc: usize, outputs: usize, names: usize, role: u32) -> i32 {
    INPUT.with_borrow_mut(|frame| {
        match execute(frame, argc, outputs, names, role, &mut 200_000_000) {
            Ok(result) => {
                *frame = result;
                frame.len() as i32
            }
            Err(e) => OUTPUT.with_borrow_mut(|out| {
                *out = e.to_string();
                -(out.len() as i32)
            }),
        }
    })
}

#[no_mangle]
pub extern "C" fn artifact() -> *const u8 {
    INPUT.with_borrow(|bytes| bytes.as_ptr())
}

#[test]
fn product_validation_consumes_each_independent_transfer() {
    // Exercise the trusted writer without dereferencing a raw FFI pointer.
    let transfer = |input: &[u8]| {
        let ptr = prepare_product(input.len());
        COMPILER_PRODUCT.with_borrow_mut(|bytes| {
            assert_eq!(ptr, bytes.as_mut_ptr());
            bytes.copy_from_slice(input);
        });
    };
    for bytes in [
        &b""[..],
        b"bad",
        b"\0asm",
        b"\0asm\x01\0\0\0\x02\x01\x01",
        b"\0asm\x01\0\0\0\x04\x01\x01",
        b"\0asm\x01\0\0\0\x05\x01\x01",
        b"\0asm\x01\0\0\0\x02",
    ] {
        transfer(bytes);
        assert_eq!(valid_product(), 0);
        COMPILER_PRODUCT.with_borrow(|bytes| assert!(bytes.is_empty()));
    }
    let module = wat::parse_str(
        r#"(module (import "env" "f" (func)) (import "env" "n" (memory 1 1 shared))
            (func $fail unreachable) (start $fail))"#,
    )
    .unwrap();
    transfer(&module);
    assert_eq!(valid_product(), 1);
    assert_eq!(valid_product(), 0);
    transfer(&module);
    assert_eq!(valid_product(), 1);
}
