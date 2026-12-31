use super::*;
use crate::{compiler::ExecutionProfile, output::single_line};
use native::{Bound, Invocation, Results};
use probes::Site;
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;
use wasmtime::{Engine, Instance, Module, UpdateDeadline, WasmBacktrace};

pub(super) type Stack = Vec<Option<usize>>;
const SAMPLE_STACK_FRAMES: usize = 64;

fn profile_engine(sample: bool) -> Result<Engine> {
    profile_engine_for(sample, ExecutionProfile::Deterministic)
}

fn profile_engine_for(sample: bool, profile: ExecutionProfile) -> Result<Engine> {
    let mut config = host::runtime_config_for(profile);
    // Precompiled inputs run once before the counter pass.
    config.epoch_interruption(sample).generate_address_map(true);
    if sample {
        // Wasmtime 48 caps force_capture at its configured backtrace depth.
        // Preserve the existing profiler-specific limit, not the engine default.
        config.wasm_backtrace_max_frames(std::num::NonZeroUsize::new(SAMPLE_STACK_FRAMES));
    }
    Engine::new(&config)
        .map_err(anyhow::Error::from)
        .context("create profiling engine")
}

// Take one snapshot for all passes so the reported settings describe
// both the production execution and its instrumented comparison.
struct Policy {
    fuel: host::FuelBudget,
    period_us: u64,
    ticks: u64,
    profile: ExecutionProfile,
}

impl Policy {
    fn read() -> Result<Self> {
        Self::read_for(ExecutionProfile::Deterministic)
    }

    fn read_for(profile: ExecutionProfile) -> Result<Self> {
        Ok(Self {
            profile,
            fuel: host::FuelBudget::read("WATT_PROFILE_FUEL", 500_000_000)?,
            period_us: host::allowance("WATT_PROFILE_PERIOD_US", 200)?,
            ticks: host::allowance("WATT_PROFILE_TICKS", 4096)?,
        })
    }

    fn execute(
        &self,
        bytes: &[u8],
        invocation: &mut Invocation,
        sites: &mut [Site],
        sample: bool,
        prefix: &str,
    ) -> Result<(Results, u64, Vec<Stack>)> {
        // The original, counted copy and sampled original must each pass
        // the selected profile gate before creating any wider guest engine.
        // A rewriter cannot authorize a different proposal or table64.
        let engine = if self.profile == ExecutionProfile::Deterministic {
            profile_engine(sample)?
        } else {
            compiler::validate_with_profile(bytes, self.profile)?;
            profile_engine_for(sample, self.profile)?
        };
        let module = Module::from_binary(&engine, bytes)?;
        let buffers = invocation.prepare(&module)?;
        let mut store = host::store_for_profile(&engine, self.profile)?;
        store.set_fuel(self.fuel.limit)?;
        store.set_epoch_deadline(1);
        // Check portable profile transitions before publishing either report.
        let instance = Instance::new(&mut store, &module, &[]).map_err(self.fuel.on_error())?;
        let mut calls = Bound::bind(invocation, buffers, &instance, &mut store)?;
        let stacks = Arc::new(Mutex::new(Vec::new()));
        if sample {
            let stacks = stacks.clone();
            let offsets: BTreeMap<_, _> = sites
                .iter()
                .enumerate()
                .map(|(i, s)| ((s.function, s.offset), i))
                .collect();
            store.epoch_deadline_callback(move |ctx| {
                let mut out = stacks.lock().unwrap();

                let trace = WasmBacktrace::force_capture(&ctx);
                let stack = trace
                    .frames()
                    .iter()
                    .take(SAMPLE_STACK_FRAMES)
                    .map(|f| {
                        let index = f.func_index();
                        offsets
                            .range((index, 0)..=(index, f.module_offset()?))
                            .next_back()
                            .map(|(_, i)| *i)
                    })
                    .collect();
                out.push(stack);
                Ok(UpdateDeadline::Continue(1))
            });
        }
        let elapsed = std::thread::scope(|scope| -> Result<u64> {
            let (stop, rx) = mpsc::channel::<()>();
            if sample {
                let engine = &engine;
                scope.spawn(move || {
                    // Each tick can cross at most one guest deadline.
                    for _ in 0..self.ticks {
                        if rx.recv_timeout(Duration::from_micros(self.period_us))
                            != Err(mpsc::RecvTimeoutError::Timeout)
                        {
                            break;
                        }

                        engine.increment_epoch();
                    }
                });
            }
            let start = Instant::now();
            calls.run(&mut store, invocation.iterations)?;
            let elapsed = start.elapsed().as_nanos().max(1) as u64;
            drop(stop);
            Ok(elapsed)
        })
        .map_err(self.fuel.on_error())?;
        if !sample {
            for site in sites {
                let mut count = |kind: &str| -> Result<u64> {
                    let g = instance
                        .get_global(&mut store, &format!("{prefix}{kind}_{}", site.offset))
                        .context("missing profile probe")?;
                    Ok(g.get(&mut store).i64().context("invalid profile probe")? as u64)
                };
                site.hits = count("hits")?;
                if site.growth_pages.is_some() {
                    site.growth_pages = Some(count("pages")?);
                }
            }
        }
        let data = std::mem::take(&mut *stacks.lock().unwrap());
        Ok((calls.finish()?, elapsed, data))
    }
}

// Both frontends measure only calls on prepared instances.
fn durations(plain: u64, counted: u64, sampling: Option<u64>) -> Value {
    json!({"plain_ns":plain,"instrumented_ns":counted,"instrumented_ratio":counted as f64/plain as f64,
        "sampled_ns":sampling,"sampled_ratio":sampling.map(|s|s as f64/plain as f64)})
}

// Compiler maps are relative to the import root. Reports are read from
// the invocation directory. Use the root the compiler resolved, since a
// symlink can change while it reads the entry or its dependencies.
fn source_root(root: &Path) -> Result<PathBuf> {
    let cwd = std::env::current_dir()?.canonicalize()?;
    let Some(shared) = cwd.ancestors().find(|ancestor| root.starts_with(ancestor)) else {
        // Different volumes have no relative path between them.
        return Ok(PathBuf::new());
    };
    let mut relative = PathBuf::new();
    for _ in cwd.strip_prefix(shared)?.components() {
        relative.push("..");
    }
    relative.push(root.strip_prefix(shared)?);
    Ok(relative)
}

fn source_label(root: &Path, file: &str) -> String {
    if file.is_empty() || root.as_os_str().is_empty() {
        file.to_owned()
    } else {
        root.join(file).display().to_string()
    }
}

// C3 sees the expanded files on its private disk. Keep just their origin
// tables and line starts from that same read, keyed by the guest path.
#[derive(Default)]
pub(crate) struct ProfileSources {
    root: PathBuf,
    files: BTreeMap<String, ExpandedFile>,
}

struct ExpandedFile {
    raw: Vec<usize>,
    expanded: Vec<usize>,
    expansion: crate::source::expand::Expansion,
}

impl ProfileSources {
    pub(crate) fn set_root(&mut self, root: &Path) -> Result<()> {
        self.root = source_root(root)?;
        Ok(())
    }

    pub(crate) fn record(
        &mut self,
        name: &str,
        raw: &str,
        mut expansion: crate::source::expand::Expansion,
    ) -> Vec<u8> {
        let text = std::mem::take(&mut expansion.text);
        if !expansion.origins.is_empty() {
            self.files.insert(
                name.into(),
                ExpandedFile {
                    raw: crate::source::line_starts(raw),
                    expanded: crate::source::line_starts(&text),
                    expansion,
                },
            );
        }
        text.into_bytes()
    }

    fn location(&self, file: &str, line: usize, column: usize) -> Result<(String, usize, usize)> {
        let label = source_label(&self.root, file);
        let Some(map) = self.files.get(file) else {
            return Ok((label, line, column));
        };
        // Guest lines and byte columns are one-based. Convert to bytes
        // before accounting for calls whose replacement changed length.
        ensure!(
            line > 0 && line <= map.expanded.len() && column > 0,
            "invalid mapped source position"
        );
        let pos = map.expanded[line - 1] + (column - 1);
        let original = map.expansion.original(pos);
        let line = map.raw.partition_point(|&start| start <= original);
        Ok((label, line, original - map.raw[line - 1] + 1))
    }
}

pub(super) mod reports;

pub(super) fn run(path: &Path, o: &Options, workspace: compiler::Workspace<'_>) -> Result<u8> {
    let name = o.invoke.as_deref().unwrap_or("main");
    let n = o.iterations.unwrap_or(1);
    ensure!((1..=100).contains(&n), "expected 1..100 profile iterations");
    let mut invocation = Invocation::new(name, n, Some(&o.arguments));
    let mut sources = ProfileSources::default();
    let prebuilt = binary(path);
    let (bytes, map) = if prebuilt {
        (read(path)?, None)
    } else {
        compiler::mapped(path, workspace, &mut sources)?
    };
    // Only C0 has a native location table. Typed sources carry the WATT
    // map, while standalone binaries use instruction offsets.
    let Some(map) = map else {
        let report = profile_wasm(
            &bytes,
            &mut invocation,
            if o.json { "json" } else { "text" },
            o.pprof.is_some(),
            (!prebuilt).then_some(&sources),
            !o.no_sampling,
            ExecutionProfile::Deterministic,
        )?;
        reports::save(o, workspace.outputs, &report.pprof, &report.json)?;
        report.print();
        return Ok(0);
    };
    let prefix = crate::source::coverage::probe_prefix(&bytes)?;
    let (copy, mut sites) = map.instrument(&bytes, &prefix)?;
    for site in &mut sites {
        site.file = source_label(&sources.root, &site.file);
    }
    let policy = Policy::read()?;
    let (results, plain, _) = policy.execute(&bytes, &mut invocation, &mut [], false, &prefix)?;
    let (observed, counted, _) =
        policy.execute(&copy, &mut invocation, &mut sites, false, &prefix)?;
    ensure!(results == observed, "instrumentation changed results");
    let (sampling, stacks) = if o.no_sampling {
        (None, vec![])
    } else {
        let (observed, time, stacks) =
            policy.execute(&bytes, &mut invocation, &mut sites, true, &prefix)?;
        ensure!(results == observed, "sampling changed results");
        (Some(time), stacks)
    };
    let mut unattributed = stacks.len();
    for stack in &stacks {
        if let Some(Some(id)) = stack.first() {
            sites[*id].exclusive += 1;
            unattributed -= 1;
        }
        for id in stack.iter().flatten().collect::<BTreeSet<_>>() {
            sites[*id].inclusive += 1;
        }
    }
    let mut unavailable = vec![
        "allocations",
        "allocated_bytes",
        "live_bytes",
        "peak_live_bytes",
        "host_memory",
    ];
    if stacks.is_empty() {
        unavailable.push("cpu_samples");
    }
    let wasm_sha256 = sha(&bytes);
    let cpu = json!({"enabled":!o.no_sampling,"samples":stacks.len(),"unattributed":unattributed,"period_us":policy.period_us,"tick_limit":policy.ticks,"fuel_per_pass":policy.fuel.limit,
        "sample_limit_reached":stacks.len() as u64 == policy.ticks,"stacks":stacks});
    let timing = durations(plain, counted, sampling);
    let instructions: u64 = sites.iter().map(|s| s.hits).sum();
    let pages: u64 = sites.iter().filter_map(|s| s.growth_pages).sum();
    let report = results.report(&invocation, json!({"wasm_sha256":wasm_sha256,"instrumented_sha256":sha(&copy),"export":name,
        "timing":timing,"cpu":cpu,"instructions":instructions,"growth_bytes":pages*65536,"sites":sites,"unavailable":unavailable}))?;
    let text = serde_json::to_string_pretty(&report)?;
    let pb = o
        .pprof
        .as_ref()
        .map(|_| pprof::encode(&sites, &stacks, &wasm_sha256, &unavailable));
    reports::save(
        o,
        workspace.outputs,
        pb.as_deref().unwrap_or_default(),
        &text,
    )?;
    if o.json {
        println!("{text}");
    } else {
        println!(
            "{} {} instructions={instructions} growth_bytes={} timing={timing}",
            single_line(name),
            results.summary(&report),
            pages * 65536
        );
        if stacks.is_empty() {
            println!("CPU samples unavailable");
        } else {
            println!("CPU samples={} unattributed={unattributed}", stacks.len());
        }
        for s in &sites {
            println!(
                "{}:{}:{} {} @{} hits={} exclusive={} inclusive={} growth_pages={:?}",
                single_line(&s.file),
                s.line,
                s.column,
                single_line(&s.name),
                s.offset,
                s.hits,
                s.exclusive,
                s.inclusive,
                s.growth_pages
            );
        }
        println!("unavailable: {}", unavailable.join(", "));
    }
    Ok(0)
}

pub(crate) struct GuestProfile {
    pub(crate) json: String,
    pub(crate) pprof: Vec<u8>,
    text: Option<String>,
}

impl GuestProfile {
    pub(crate) fn print(&self) {
        if let Some(text) = &self.text {
            print!("{text}");
        } else {
            println!("{}", self.json);
        }
    }
}

// Rewriting, attribution and counter serialization use the driver grant.
// Each fresh instance has its own scratch space and full allowance.
fn driver_store(engine: &Engine) -> Result<(wasmtime::Store<host::StoreLimits>, host::FuelBudget)> {
    host::store_with_fuel(engine, "WATT_PROFILE_DRIVER_FUEL", 100_000_000)
}

// Both disk and native profiles run the original binary before asking the
// guest for counters. Reject malformed hints here to retain the offending
// byte and to prevent a target trap from hiding the input error.
fn preflight(bytes: &[u8]) -> Result<()> {
    crate::compiler::hints::section::inspect(bytes, |payload| {
        if matches!(payload, wasmparser::Payload::StartSection { .. }) {
            return Err("profile disallows start functions".into());
        }
        Ok(())
    })
    .map_err(anyhow::Error::from_boxed)
}

// Run the trusted rewriter in its own store. Only original offsets are
// available for a binary, so never synthesize source positions.
pub(crate) fn profile_guest(
    bytes: &[u8],
    (name, literals): (&str, Option<&[String]>),
    n: u32,
    format: &str,
    pprof: bool,
    sources: Option<&ProfileSources>,
    sample: bool,
) -> Result<GuestProfile> {
    profile_wasm(
        bytes,
        &mut Invocation::new(name, n, literals),
        format,
        pprof,
        sources,
        sample,
        ExecutionProfile::Deterministic,
    )
}

// The caller consumes the explicit operator capability. Raw binaries do not
// carry trusted source locations; report original offsets and mark source
// locations unavailable. JSON on stdout is the only output transport here.
#[cfg(feature = "native-operator-profiles")]
pub(crate) fn profile_operator_memory64(
    bytes: &[u8],
    name: &str,
    arguments: &[String],
    iterations: u32,
    sample: bool,
) -> Result<GuestProfile> {
    ensure!(
        (1..=100).contains(&iterations),
        "expected 1..100 profile iterations"
    );
    ensure!(
        bytes.len() <= RAW_PROFILE_MAX_BYTES,
        "invalid profile size or iterations"
    );
    compiler::validate_with_profile(bytes, ExecutionProfile::Memory64)?;
    profile_wasm(
        bytes,
        &mut Invocation::new(name, iterations, Some(arguments)),
        "json",
        false,
        None,
        sample,
        ExecutionProfile::Memory64,
    )
}

// The guest reads a little-endian frame count for each stack, followed by
// its site indices. An unmapped frame occupies one slot with the sentinel.
fn encode_frames(stacks: &[Stack]) -> Vec<u8> {
    let mut frames = Vec::new();
    for stack in stacks {
        frames.extend((stack.len() as u32).to_le_bytes());
        for frame in stack {
            frames.extend(frame.map_or(u32::MAX, |id| id as u32).to_le_bytes());
        }
    }
    frames
}

fn profile_wasm(
    bytes: &[u8],
    invocation: &mut Invocation,
    format: &str,
    pprof: bool,
    sources: Option<&ProfileSources>,
    sample: bool,
    profile: ExecutionProfile,
) -> Result<GuestProfile> {
    #[cfg(any(test, feature = "native-operator-profiles"))]
    ensure!(
        profile == ExecutionProfile::Deterministic || profile == ExecutionProfile::Memory64,
        "only memory64 authorizes the selected native profile operation"
    );
    let name = invocation.name;
    let n = invocation.iterations;
    let policy = Policy::read_for(profile)?;
    // The WATT attribute and pprof ABIs accept at most 4096 stacks.
    ensure!(
        !sample || policy.ticks <= 4096,
        "WATT_PROFILE_TICKS exceeds the WATT stack ABI maximum of 4096"
    );
    let engine = host::engine()?;
    let module = host::MeasurementDriver::new(&engine)?;
    let mut locations = BTreeMap::new();
    let mut bytes = bytes;
    if let Some(sources) = sources {
        ensure!(bytes.len() <= 2097152, "mapped module too large");
        let (mut store, fuel) = driver_store(&engine)?;
        let decoder = module.instantiate(&mut store)?;
        let memory = decoder
            .get_memory(&mut store, "memory")
            .context("missing map memory")?;
        memory.write(&mut store, 0, bytes)?;
        let decode = decoder.get_typed_func::<u32, u32>(&mut store, "locations")?;
        let size = decode
            .call(&mut store, bytes.len() as u32)
            .map_err(anyhow::Error::from)
            .context("decode WATT source map")
            .map_err(fuel.on_error())?;
        bytes = &bytes[..size as usize];
        let data = memory.data(&store);
        let word = |at: usize| u32::from_le_bytes(data[at..at + 4].try_into().unwrap()) as usize;
        for i in 0..word(4001200) {
            let at = 2097152 + i * 16;
            let file = word(at + 4);
            let label = std::str::from_utf8(&data[file + 4..file + 4 + word(file)])?;
            locations.insert(
                word(at),
                sources.location(label, word(at + 8), word(at + 12))?,
            );
        }
    }
    ensure!(
        bytes.len() <= RAW_PROFILE_MAX_BYTES && (1..=100).contains(&n),
        "invalid profile size or iterations"
    );
    // Prebuilt profiles bypass the normal module cache. Apply the same
    // execution gate before instantiation.
    compiler::validate_with_profile(bytes, profile)?;
    preflight(bytes)
        .map_err(|error| host::Rejection(single_line(&error.to_string()).into_owned()))?;
    // The WATT driver owns the sequence. Only the local epoch sampler is
    // available here. Never infer permission to run it from a result count.
    const EPOCH_CAPABILITY: u32 = 1;
    const PLAIN: u32 = 1;
    const COUNTED: u32 = 2;
    const EPOCH: u32 = 3;
    const READY: u32 = 5;
    let (mut store, fuel) = if profile == ExecutionProfile::Deterministic {
        driver_store(&engine)?
    } else {
        let mut store = host::store_for_profile(&engine, profile)?;
        let fuel = host::FuelBudget::read("WATT_PROFILE_DRIVER_FUEL", 100_000_000)?;
        store.set_fuel(fuel.limit)?;
        (store, fuel)
    };
    let meter = module.instantiate(&mut store)?;
    let begin = meter.get_typed_func::<(u32, u32, u32, u32), u32>(&mut store, "profile_begin")?;
    let step =
        meter.get_typed_func::<(u32, u32, u32, u32, u32), u32>(&mut store, "profile_step")?;
    let ticks = if sample { policy.ticks as u32 } else { 0 };
    let action = begin
        .call(&mut store, (u32::from(sample), EPOCH_CAPABILITY, n, ticks))
        .map_err(fuel.on_error())?;
    ensure!(action == PLAIN, "invalid profile request");
    let rows = |values: &Results| match values {
        Results::Legacy(values) => values.len() as u32,
        Results::Numeric(tuples) => tuples.len() as u32,
    };
    let (results, plain, _) = policy.execute(bytes, invocation, &mut [], false, "")?;
    let action = step
        .call(&mut store, (PLAIN, rows(&results), 1, 0, 0))
        .map_err(fuel.on_error())?;
    ensure!(action == COUNTED, "invalid plain profile result count");
    let memory = meter
        .get_memory(&mut store, "memory")
        .context("missing driver memory")?;
    memory.write(&mut store, 0, bytes)?;
    let size = meter
        .get_typed_func::<u32, u32>(&mut store, "instrument")?
        .call(&mut store, bytes.len() as u32)
        .map_err(fuel.on_error())? as usize;
    let data = memory.data(&store);
    let word = |at: usize| u32::from_le_bytes(data[at..at + 4].try_into().unwrap());
    let prefix = format!("__watt{}_", "x".repeat(word(4001204) as usize - 6));
    let mut sites = Vec::new();
    for i in 0..word(4001200) as usize {
        let at = 1048576 + i * 16;
        let offset = word(at + 4) as usize;
        let (file, line, column) = locations.remove(&offset).unwrap_or_default();
        sites.push(Site {
            file,
            name: format!("wasm-function[{}]", word(at)),
            function: word(at),
            offset,
            growth_pages: (word(at + 12) != 0).then_some(0),
            hits: 0,
            line,
            column,
            exclusive: 0,
            inclusive: 0,
        });
    }
    let copy = &data[2097152..2097152 + size];
    let (observed, counted, _) = policy.execute(copy, invocation, &mut sites, false, &prefix)?;
    let instructions: u64 = sites.iter().map(|s| s.hits).sum();
    let growth_bytes = sites
        .iter()
        .filter_map(|s| s.growth_pages)
        .try_fold(0u64, |sum, pages| sum.checked_add(pages))
        .and_then(|pages| pages.checked_mul(65536))
        .context("profile growth byte count exceeds u64")?;
    let digest = sha(bytes);
    let instrumented_sha256 = sha(copy);
    let sites_len = sites.len() as u32;
    let completed = (
        COUNTED,
        rows(&observed),
        u32::from(results == observed),
        sites_len,
        0,
    );
    let action = step.call(&mut store, completed).map_err(fuel.on_error())?;
    ensure!(
        (sample && action == EPOCH) || (!sample && action == READY),
        "instrumentation changed results"
    );
    // Only the original module is sampled. Never sample the inserted probes.
    let (sampling, stacks) = if action == EPOCH {
        let (actual, time, frames) =
            policy.execute(bytes, invocation, &mut sites, true, &prefix)?;
        let completed = (
            EPOCH,
            rows(&actual),
            u32::from(actual == results),
            sites_len,
            frames.len() as u32,
        );
        let action = step.call(&mut store, completed).map_err(fuel.on_error())?;
        ensure!(action == READY, "sampling changed results");
        (Some(time), frames)
    } else {
        (None, Vec::new())
    };
    let timing = durations(plain, counted, sampling);
    let frames = encode_frames(&stacks);
    let attribute = meter.get_typed_func::<(u32, u32, u32), u32>(&mut store, "attribute")?;
    memory.write(&mut store, 0, &frames)?;
    let dimensions = (frames.len() as u32, sites.len() as u32, stacks.len() as u32);
    let missing = attribute
        .call(&mut store, dimensions)
        .map_err(fuel.on_error())?;
    let data = memory.data(&store);
    for (i, site) in sites.iter_mut().enumerate() {
        let at = 2097152 + i * 12;
        site.exclusive = u32::from_le_bytes(data[at..at + 4].try_into().unwrap()).into();
        site.inclusive = u32::from_le_bytes(data[at + 4..at + 8].try_into().unwrap()).into();
    }
    let cpu = json!({"driver_fuel":fuel.limit,"requested":sample,"enabled":sample,"samples":stacks.len(),"unattributed":missing,
        "period_us":policy.period_us,"tick_limit":policy.ticks,"fuel_per_pass":policy.fuel.limit,"sample_limit_reached":stacks.len() as u64 == policy.ticks,"stacks":stacks});
    // The WATT writer reuses the attribution arena after the last read.
    let limitations = meter.get_typed_func::<(u32, u32, u32), u32>(&mut store, "limitations")?;
    let mapped = sites.iter().all(|site| site.line != 0);
    // An empty raw selected module has no trusted source map either; do not
    // mistake the vacuously true `all` above for mapped source evidence.
    #[cfg(any(test, feature = "native-operator-profiles"))]
    let mapped = mapped && (profile != ExecutionProfile::Memory64 || sources.is_some());
    let len = limitations
        .call(&mut store, (stacks.len() as u32, u32::from(mapped), 1))
        .map_err(fuel.on_error())? as usize;
    let labels = std::str::from_utf8(&memory.data(&store)[2097152..2097152 + len])?.to_owned();
    let unavailable: Vec<_> = labels.split(", ").collect();
    let pprof = if pprof {
        encode_counters(
            &module,
            &sites,
            &digest,
            &unavailable,
            &frames,
            stacks.len(),
        )
        .context("serialize sampled WATT profile")?
    } else {
        Vec::new()
    };
    let report = results.report(invocation,
        json!({"wasm_sha256":digest,"instrumented_sha256":instrumented_sha256,"export":name,"instructions":instructions,
        "growth_bytes":growth_bytes,"sites":sites,"cpu":cpu,"timing":timing,
        "unavailable":unavailable}))?;
    // Label the selected execution profile on the report object before
    // serialization. Ordinary reports retain their original field set.
    #[cfg(any(test, feature = "native-operator-profiles"))]
    let report = if profile == ExecutionProfile::Memory64 {
        let mut report = report;
        report["wasm_profile"] = json!("memory64");
        report
    } else {
        report
    };
    let json = report.to_string();
    let text = if format == "json" {
        None
    } else {
        let mut text = format!(
            "{} {} instructions={instructions} growth_bytes={growth_bytes} timing={timing}\n\
             CPU samples={} unattributed={missing}\n",
            single_line(name),
            results.summary(&report),
            stacks.len()
        );
        let row = site_writer(&meter, &mut store)?;
        for site in &sites {
            memory.write(&mut store, 0, site.file.as_bytes())?;
            let fields = (
                site.file.len() as u32,
                site.line as u32,
                site.column as u32,
                site.function,
                site.offset as u32,
                site.hits,
                site.exclusive as u32,
                site.inclusive as u32,
                site.growth_pages.unwrap_or(u64::MAX),
            );
            let len = row.call(&mut store, fields).map_err(fuel.on_error())? as usize;
            let bytes = &memory.data(&store)[2097152..2097152 + len];
            text.push_str(&single_line(std::str::from_utf8(bytes)?));
            text.push('\n');
        }
        text.push_str("unavailable: ");
        text.push_str(&labels);
        text.push('\n');
        Some(text)
    };
    Ok(GuestProfile { json, pprof, text })
}

// Keep the two 64-bit counters intact across the WATT site ABI.
type SiteFields = (u32, u32, u32, u32, u32, u64, u32, u32, u64);

fn site_writer<T: 'static>(
    meter: &Instance,
    store: &mut wasmtime::Store<T>,
) -> Result<wasmtime::TypedFunc<SiteFields, u32>> {
    meter
        .get_typed_func(store, "site")
        .map_err(anyhow::Error::from)
        .context("incompatible WATT profile site writer")
}

#[test]
fn reject_truncated_site_counter_abi() -> Result<()> {
    let engine = host::engine()?;
    let mut store = host::store(&engine)?;
    let invalid = r#"(module (func (export "site")
        (param i32 i32 i32 i32 i32 i32 i32 i32 i32) (result i32) i32.const 0))"#;
    let bytes = wat::parse_str(invalid)?;
    let meter = Instance::new(&mut store, &Module::from_binary(&engine, &bytes)?, &[])?;
    let error = site_writer(&meter, &mut store)
        .err()
        .expect("accepted truncated site counters");
    assert_eq!(error.to_string(), "incompatible WATT profile site writer");
    Ok(())
}

// Marshal original byte offsets into the WATT encoder's little-endian ABI.
// Reuse the compiled driver. The encoder needs its own store and instance
// because it has a separate fuel grant and reuses the rewriter's scratch offsets.
fn encode_counters(
    module: &host::MeasurementDriver,
    sites: &[Site],
    digest: &str,
    unavailable: &[&str],
    frames: &[u8],
    samples: usize,
) -> Result<Vec<u8>> {
    let mut input = Vec::new();
    let mut functions = BTreeMap::new();
    for site in sites {
        let file = functions.entry(site.function).or_insert("module.wasm");
        if !site.file.is_empty() {
            *file = site.file.as_str();
        }
        for word in [
            site.function,
            site.offset as u32,
            site.line as u32,
            site.column as u32,
        ] {
            input.extend(word.to_le_bytes());
        }
        input.extend(site.hits.to_le_bytes());
        input.extend(site.growth_pages.unwrap_or_default().to_le_bytes());
    }
    for id in functions.keys() {
        input.extend(id.to_le_bytes());
    }
    input.extend_from_slice(frames);
    let mut label = |text: &str| {
        input.extend((text.len() as u32).to_le_bytes());
        input.extend(text.as_bytes());
    };
    label(&format!("Wasm SHA-256 {digest}"));
    label(&format!(
        "Unavailable measurements: {}",
        unavailable.join(", ")
    ));
    for (id, file) in &functions {
        label(&format!("wasm-function[{id}]"));
        label(file);
    }
    let (mut store, fuel) = driver_store(module.engine())?;
    let meter = module.instantiate(&mut store)?;
    let memory = meter
        .get_memory(&mut store, "memory")
        .context("missing encoder memory")?;
    memory.write(&mut store, 0, &input)?;
    let encode = meter.get_typed_func::<(u32, u32, u32, u32), u32>(&mut store, "pprof")?;
    let dimensions = (
        input.len() as u32,
        sites.len() as u32,
        functions.len() as u32,
        samples as u32,
    );
    let size = encode
        .call(&mut store, dimensions)
        .map_err(anyhow::Error::from)
        .context("encode WATT counter profile")
        .map_err(fuel.on_error())?;
    Ok(memory.data(&store)[2097152..2097152 + size as usize].to_vec())
}

#[test]
fn profile_checks_affected_bodies_and_section_boundaries() -> Result<()> {
    // Both the original and the counted module need the same memory width.
    // Verify that selecting it here leaves the ordinary validator unchanged.
    let wide = wat::parse_str(include_str!("../../tests/memory64/access.wat.txt"))
        .expect("parse the fixed memory64 profiling fixture");
    let report = profile_wasm(
        &wide,
        &mut Invocation::new("main", 2, Some(&[])),
        "json",
        false,
        None,
        false,
        ExecutionProfile::Memory64,
    )
    .expect("profile the wide module under its selected profile");
    let report: Value = serde_json::from_str(&report.json)?;
    assert_eq!(report["wasm_profile"], "memory64");
    assert_eq!(report["results"], json!([42, 42]));
    assert_eq!(report["wasm_sha256"], sha(&wide));
    let counted = report["instrumented_sha256"]
        .as_str()
        .expect("counted digest");
    assert_eq!(counted.len(), 64);
    assert_ne!(counted, sha(&wide));
    let error = compiler::validate(&wide).unwrap_err();
    assert!(error.is::<host::Rejection>());
    assert!(error.to_string().contains("memory64 is not supported"));

    let target = r#"(module
        (import "source" "f" (func))
        (@custom "metadata.code.branch_hint" (before code) "HINTS")
        (func i32.const 1 if end))"#;
    // The host rejects unresolved imports later. Metadata uses the index
    // space of the original binary, including imports and empty rows.
    let check = |data: &str| preflight(&wat::parse_str(target.replace("HINTS", data))?);
    check(r"\01\01\01\03\01\00")?;
    check(r"\01\01\00")?;
    for (data, reason) in [
        (r"\01\00\00", "missing or imported function 0"),
        (r"\01\02\00", "missing or imported function 2"),
        (r"\01\01\01\01\01\01", "requires if or br_if"),
        (r"\01\01\01\ff\ff\ff\ff\0f\01\00", "outside body"),
        (r"\01\01\01\03\01", "invalid branch hint at byte"),
        (
            r"\01\01\01\03\80\80\80\80\10\00",
            "invalid branch hint at byte",
        ),
        (r"\00\00", "trailing branch hint bytes"),
    ] {
        let error = check(data).unwrap_err().to_string();
        assert!(error.contains(reason) && error.contains("byte "), "{error}");
    }
    let late = target
        .replace("HINTS", r"\00")
        .replace("before code", "after code");
    let error = preflight(&wat::parse_str(late)?).unwrap_err().to_string();
    assert!(
        error.contains("expected one branch hint section before code"),
        "{error}"
    );
    Ok(())
}

#[test]
fn oversized_profile_metadata_propagates_the_encoder_trap() {
    let engine = host::engine().unwrap();
    let module = host::MeasurementDriver::new(&engine).unwrap();
    let oversized = "x".repeat(2 << 20);
    let error = encode_counters(&module, &[], "test", &[&oversized], &[], 0).unwrap_err();
    assert_eq!(
        error.downcast_ref::<wasmtime::Trap>(),
        Some(&wasmtime::Trap::UnreachableCodeReached)
    );
}

#[test]
fn profile_keeps_guest_labels_without_a_shared_root() -> Result<()> {
    let mut sources = ProfileSources::default();
    let cwd = std::env::current_dir()?.canonicalize()?;
    let file = "lib/math.watt";
    sources.set_root(cwd.parent().unwrap())?;
    assert_eq!(
        sources.location(file, 3, 5)?.0,
        Path::new("..").join(file).display().to_string()
    );

    // An unanchored guest path must clear the previously resolved prefix.
    sources.set_root(Path::new(""))?;
    assert_eq!(sources.location(file, 3, 5)?, (file.to_owned(), 3, 5));
    Ok(())
}

// Capture at a deterministic host call instead of racing a wall-clock tick.
// This uses the same sampling engine and stack-capture API as Policy::execute.
#[test]
fn profile_sampling_preserves_deep_wasm_stack_frames() -> Result<()> {
    let engine = profile_engine(true)?;
    let module = Module::from_binary(
        &engine,
        &wat::parse_str(
            r#"(module
            (import "test" "capture" (func $capture))
            (func $deep (export "deep") (param i32)
                local.get 0
                if
                    local.get 0 i32.const 1 i32.sub call $deep
                else
                    call $capture
                end))"#,
        )
        .expect("parse the fixed recursive profiling fixture"),
    )
    .expect("compile the fixed recursive profiling fixture");
    let mut store = wasmtime::Store::new(&engine, (0usize, false));
    store.set_fuel(100_000)?;
    store.set_epoch_deadline(1);
    let capture =
        wasmtime::Func::wrap(&mut store, |mut cx: wasmtime::Caller<'_, (usize, bool)>| {
            let trace = WasmBacktrace::force_capture(&cx);
            let frames = trace.frames();
            *cx.data_mut() = (
                frames.len(),
                frames.iter().all(|f| f.module_offset().is_some()),
            );
        });
    let instance = Instance::new(&mut store, &module, &[capture.into()])?;
    instance
        .get_typed_func::<i32, ()>(&mut store, "deep")?
        .call(&mut store, 80)?;
    assert_eq!(*store.data(), (64, true));
    Ok(())
}

#[test]
fn frame_encoding_preserves_empty_stacks_and_unmapped_sites() {
    assert!(encode_frames(&[]).is_empty());
    let stacks = [vec![], vec![Some(0), None, Some(0x10203)]];
    assert_eq!(
        encode_frames(&stacks),
        [
            0, 0, 0, 0, // empty stack
            3, 0, 0, 0, // three frames
            0, 0, 0, 0, // site zero
            255, 255, 255, 255, // unmapped
            3, 2, 1, 0, // site 0x10203
        ]
    );

    // A real sampling run can finish before the first epoch. Exercise the
    // native pprof writer with both outcomes independently of the clock.
    let sites = [Site {
        file: "sample.wat".into(),
        name: "main".into(),
        function: 0,
        line: 1,
        column: 1,
        offset: 32,
        hits: 1,
        growth_pages: None,
        exclusive: 1,
        inclusive: 1,
    }];
    let digest = "0".repeat(64);
    let counters = pprof::encode(&sites, &[], &digest, &[]);
    let stacks = [vec![], vec![Some(0), None]];
    let sampled = pprof::encode(&sites, &stacks, &digest, &[]);
    // Profile.default_sample_type (field 14) indexes the string table.
    assert!(counters.starts_with(&[0x70, 1]));
    assert!(sampled.starts_with(&[0x70, 5]));
    let label = b"\x32\x07samples";
    assert!(!counters.windows(label.len()).any(|s| s == label));
    assert!(sampled.windows(label.len()).any(|s| s == label));
    // Two Sample messages with location IDs [1] and [2, 1]. Each records
    // zero instructions, zero growth bytes and exactly one CPU sample.
    let records = [
        0x12, 8, 8, 1, 16, 0, 16, 0, 16, 1, // empty stack
        0x12, 10, 8, 2, 8, 1, 16, 0, 16, 0, 16, 1, // site zero and an unmapped frame
    ];
    assert!(sampled.windows(records.len()).any(|s| s == records));
}

#[test]
fn mapped_guest_profile_preserves_source_sites_and_sample_accounting() -> Result<()> {
    // Use the compiler's own mapping section and a bounded loop long enough
    // for the epoch sampler. No source map can be inferred from raw Wasm.
    let mut disk = crate::disk::Disk::new(Path::new(""))?;
    let input = include_str!("../../examples/measure/profile.watt");
    disk.insert("loop.watt", input.as_bytes().to_vec())?;
    let built = host::typed(disk, "loop.watt", host::TypedCommand::Mapped)?;
    let sources = ProfileSources::default();
    let report = profile_wasm(
        &built.wasm,
        &mut Invocation::new("main", 4, Some(&[])),
        "text",
        true,
        Some(&sources),
        true,
        ExecutionProfile::Deterministic,
    )
    .expect("profile the mapped loop with text, counters and CPU sampling");
    let json: Value = serde_json::from_str(&report.json)?;
    assert_eq!(json["results"], json!(vec![1_784_293_664; 4]));
    assert_eq!(json["growth_bytes"], 4 * 65536);
    let sites = json["sites"].as_array().expect("mapped sites");
    let hot = sites
        .iter()
        .find(|site| site["line"] == 10 && site["hits"] == 4_000_000)
        .expect("mapped accumulator on line ten");
    assert_eq!(hot["file"], "loop.watt");
    assert!(hot["column"].as_u64().unwrap() > 0);
    assert!(report.text.as_deref().unwrap().contains("loop.watt:10:"));
    assert!(report
        .pprof
        .windows(b"loop.watt".len())
        .any(|name| name == b"loop.watt"));

    // Scheduling determines the exact number of samples. Each recorded stack
    // must be accounted for once, including unattributed frames.
    let cpu = &json["cpu"];
    assert_eq!(cpu["enabled"], true);
    let stacks = cpu["stacks"].as_array().unwrap();
    assert_eq!(cpu["samples"], stacks.len());
    let attributed: u64 = sites
        .iter()
        .map(|site| site["exclusive"].as_u64().unwrap())
        .sum();
    assert_eq!(
        attributed + cpu["unattributed"].as_u64().unwrap(),
        stacks.len() as u64
    );
    Ok(())
}
