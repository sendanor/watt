use super::*;
use crate::output::{json_line, single_line};
mod fixed;
pub(super) mod guest;
use wasmtime::{Instance, Module};

const SECTION: &str = "watt.bench.v1";
const FIXED: &str = "watt.bench.v2";

fn version(cases: &[Case]) -> Option<&'static str> {
    cases
        .iter()
        .any(|c| matches!(c, Case::Fixed(_)))
        .then_some(FIXED)
}

// Each entry forwards a runtime parameter. No literal fixture, clock, seed,
// or timing policy participates in the measured instructions.
fn harness(cases: &[Case]) -> Result<Vec<u8>> {
    use wasm_encoder::*;
    validate(cases)?;
    ensure!(!cases.is_empty(), "no benchmark cases");
    let mut types = TypeSection::new();
    let version = version(cases);
    if version.is_none() {
        types.function([ValType::I32], [ValType::I32]);
    }
    let mut imports = ImportSection::new();
    let mut funcs = FunctionSection::new();
    let mut exports = ExportSection::new();
    let mut code = CodeSection::new();
    for (i, c) in cases.iter().enumerate() {
        // V1 shares one scalar type. V2 stores a type per case, in order.
        let (index, arity) = match c {
            Case::Scalar(_) if version.is_none() => (0, 1),
            Case::Scalar(_) => {
                types.function([ValType::I32], [ValType::I32]);
                (i as u32, 1)
            }
            Case::Fixed(case) => {
                case.validate()?;
                let sig = &case.signature;
                types.function(
                    sig.params().iter().map(fixed::wasm_type),
                    sig.results().iter().map(fixed::wasm_type),
                );
                (i as u32, u32::try_from(sig.params().len())?)
            }
        };
        imports.import("target", c.target(), EntityType::Function(index));
        funcs.function(index);
        exports.export(
            &format!("bench_{}", c.name()),
            ExportKind::Func,
            (cases.len() + i) as u32,
        );
        let mut func = Function::new([]);
        for param in 0..arity {
            func.instruction(&Instruction::LocalGet(param));
        }
        func.instruction(&Instruction::Call(i as u32))
            .instruction(&Instruction::End);
        code.function(&func);
    }
    let mut module = wasm_encoder::Module::new();
    module
        .section(&types)
        .section(&imports)
        .section(&funcs)
        .section(&exports)
        .section(&code)
        .section(&CustomSection {
            name: version.unwrap_or(SECTION).into(),
            data: serde_json::to_vec(cases)?.into(),
        });
    Ok(module.finish())
}

fn extract(path: &Path) -> Result<Vec<Case>> {
    decode(&read(path)?)
}

fn decode(bytes: &[u8]) -> Result<Vec<Case>> {
    for item in wasmparser::Parser::new(0).parse_all(bytes) {
        if let wasmparser::Payload::CustomSection(section) = item? {
            if matches!(section.name(), SECTION | FIXED) {
                let cases: Vec<Case> = serde_json::from_slice(section.data())?;
                ensure!(
                    harness(&cases)? == bytes,
                    "benchmark harness does not match declarations"
                );
                return Ok(cases);
            }
        }
    }
    bail!("missing benchmark metadata")
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Workload {
    cases: Vec<Case>,
    iterations: u32,
    samples: u32,
    seed: u64,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
enum Answer {
    Scalar(i32),
    Tuple(Vec<String>),
}

impl std::fmt::Display for Answer {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Scalar(n) => write!(out, "{n}"),
            Self::Tuple(bits) => write!(out, "[{}]", bits.join(", ")),
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Timing {
    name: String,
    result: Answer,
    #[serde(skip_serializing_if = "Option::is_none")]
    results: Option<fixed::Rows>,
    checksum: i64,
    samples_ns_per_op: Vec<f64>,
    median_ns_per_op: f64,
    mad_ns_per_op: f64,
    ops_per_second: f64,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Report {
    #[serde(skip_serializing_if = "Option::is_none")]
    format: Option<String>,
    target_sha256: String,
    harness_sha256: String,
    workload_sha256: String,
    environment: Value,
    workload: Workload,
    max_ns: Option<u64>,
    build: Value,
    runtime: Vec<Timing>,
    unavailable: Vec<String>,
    passed: bool,
    changes: Vec<Value>,
    comparisons: Vec<Value>,
}

fn inputs(case: &Scalar, work: &Workload) -> Vec<i32> {
    let [lo, hi] = case.range.map(i64::from);
    let mut state = work.seed;
    (0..work.iterations)
        .map(|_| {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (lo + ((state >> 32) % (hi - lo + 1) as u64) as i64) as i32
        })
        .collect()
}

fn median(mut values: Vec<f64>) -> f64 {
    values.sort_by(f64::total_cmp);
    let n = values.len();
    (values[(n - 1) / 2] + values[n / 2]) / 2.0
}

impl Timing {
    // Finite samples can still overflow when adding the middle pair or
    // converting a tiny median to throughput. JSON would encode that as
    // null, making an accepted report impossible to replay.
    fn check_statistics(&self) -> Result<()> {
        ensure!(
            self.median_ns_per_op.is_finite()
                && self.mad_ns_per_op.is_finite()
                && self.ops_per_second.is_finite(),
            "invalid baseline statistics"
        );
        Ok(())
    }

    fn summarize(&mut self) {
        let center = median(self.samples_ns_per_op.clone());
        self.median_ns_per_op = center;
        self.mad_ns_per_op = median(
            self.samples_ns_per_op
                .iter()
                .map(|t| (t - center).abs())
                .collect(),
        );
        self.ops_per_second = 1e9 / center;
    }

    fn raw(name: String, result: Answer, checksum: i64, times: Vec<f64>) -> Self {
        Self {
            name,
            result,
            results: None,
            checksum,
            samples_ns_per_op: times,
            median_ns_per_op: 0.0,
            mad_ns_per_op: 0.0,
            ops_per_second: 0.0,
        }
    }

    fn new(name: String, result: Answer, checksum: i64, times: Vec<f64>) -> Self {
        let mut timing = Self::raw(name, result, checksum, times);
        timing.summarize();
        timing
    }
}

fn environment(setup_fuel: u64, fuel_per_case: u64) -> Value {
    let cpu = std::fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
    let field = |key: &str| {
        cpu.lines()
            .filter_map(|line| line.split_once(':'))
            .find(|(k, _)| k.trim() == key)
            .map(|(_, v)| v.trim())
    };
    json!({"runtime":"wasmtime-48.0.12","engine":"cranelift","fuel":true,"setup_fuel":setup_fuel,"fuel_per_case":fuel_per_case,
        "arch":std::env::consts::ARCH,"os":std::env::consts::OS,"cpu":field("model name"),
        "features":field("flags"),"generator":"lcg64-v1","warmup_calls":32})
}

impl Workload {
    // All callers have already checked the overall ten-million-call budget.
    fn calls(&self) -> usize {
        self.iterations as usize * self.samples as usize
    }

    fn check(&self) -> Result<()> {
        validate(&self.cases)?;
        ensure!(
            !self.cases.is_empty()
                && (1..=1_000_000).contains(&self.iterations)
                && (1..=31).contains(&self.samples)
                && u64::from(self.iterations) * u64::from(self.samples) * self.cases.len() as u64
                    <= 10_000_000,
            "invalid benchmark work budget"
        );
        if version(&self.cases).is_some() {
            fixed::check_budget(&self.cases, self.calls())?;
        }
        Ok(())
    }

    fn measure(&self, bytes: &[u8], build_ns: Option<u64>, limit: Option<u64>) -> Result<Report> {
        self.check()?;
        self.execute(bytes, build_ns, limit, false, true)
    }

    fn execute(
        &self,
        bytes: &[u8],
        build_ns: Option<u64>,
        limit: Option<u64>,
        guest: bool,
        retain: bool,
    ) -> Result<Report> {
        let version = version(&self.cases);
        compiler::validate(bytes)?;
        let bench = harness(&self.cases)?;
        let engine = host::engine()?;
        let start = Instant::now();
        let target = Module::from_binary(&engine, bytes)?;
        let compile = start.elapsed().as_nanos() as u64;
        let wrapper = Module::from_binary(&engine, &bench)?;
        if version.is_some() {
            // Validate every real binding before an initializer or earlier
            // case can run. Comparing byte widths alone would accept f32
            // in place of i32 or a result tuple in the wrong order.
            for c in &self.cases {
                let signature = native::signature(&target, c.target())
                    .map_err(|error| host::Rejection(error.to_string()))?;
                let matches = match c {
                    Case::Scalar(_) => fixed::scalar(&signature),
                    Case::Fixed(case) => case.signature == signature,
                };
                ensure!(
                    matches,
                    host::Rejection(format!(
                        "incompatible benchmark signature for {}",
                        single_line(c.target())
                    ))
                );
            }
        }
        let mut store =
            wasmtime::Store::new(&engine, host::execution_limits(if guest { 3 } else { 2 })?);
        store.limiter(|limits| limits);
        // Both drivers use the same grants. Capture them once so the
        // comparison metadata always describes the actual run.
        let setup = host::FuelBudget::read("WATT_BENCH_SETUP_FUEL", 1_000_000)?;
        let per_case = host::FuelBudget::read("WATT_BENCH_FUEL", 500_000_000)?;
        store.set_fuel(setup.limit)?;
        let driver = if guest {
            Some(guest::driver(&mut store, self).map_err(setup.on_error())?)
        } else {
            None
        };
        let mut passed = true;
        let start = Instant::now();
        let instance = Instance::new(&mut store, &target, &[]);
        let instantiate = start.elapsed().as_nanos() as u64;
        let instance = instance.map_err(setup.on_error())?;
        let mut bindings = vec![];
        for c in &self.cases {
            bindings.push(
                instance
                    .get_export(&mut store, c.target())
                    .context("missing benchmark export")?,
            );
        }
        let runner = Instance::new(&mut store, &wrapper, &bindings).map_err(setup.on_error())?;
        let mut runtime = vec![];
        for case in &self.cases {
            store.set_fuel(per_case.limit)?;
            let name = format!("bench_{}", case.name());
            let case = match case {
                Case::Fixed(case) => {
                    let func = runner
                        .get_func(&mut store, &name)
                        .context("missing checked benchmark entry")?;
                    let (timing, ok) =
                        fixed::sample(&mut store, func, self, case, driver, limit, retain)
                            .map_err(per_case.on_error())?;
                    runtime.push(timing);
                    passed &= ok;
                    continue;
                }
                Case::Scalar(case) => case,
            };
            let func = runner.get_typed_func::<i32, i32>(&mut store, &name)?;
            let result = func
                .call(&mut store, case.input)
                .map_err(per_case.on_error())?;
            ensure!(
                case.expected.is_none_or(|v| v == result),
                "{}: expected {:?}, got {result}",
                single_line(&case.name),
                case.expected
            );
            // Translate errors once per series, outside the timed loop.
            let (timing, ok) = if let Some(driver) = driver {
                guest::sample(&mut store, driver, func, self, case, result, limit)
            } else {
                self.native_sample(&mut store, func, case, result)
                    .map(|timing| (timing, true))
            }
            .map_err(per_case.on_error())?;
            runtime.push(timing);
            passed &= ok;
        }
        let mut report = Report {
            format: version.map(str::to_owned),
            target_sha256: sha(bytes),
            harness_sha256: sha(&bench),
            workload_sha256: sha(&serde_json::to_vec(self)?),
            workload: self.clone(),
            max_ns: limit,
            environment: environment(setup.limit, per_case.limit),
            build: json!({"source_build_ns":build_ns,"cold_compile_ns":compile,"instantiate_ns":instantiate,"wasm_bytes":bytes.len()}),
            runtime,
            unavailable: vec!["allocations_per_op".into(), "allocated_bytes_per_op".into()],
            passed: false,
            changes: vec![],
            comparisons: vec![],
        };
        if version.is_some() {
            report.environment["generator"] =
                if self.cases.iter().any(|c| matches!(c, Case::Scalar(_))) {
                    json!("lcg64-v1+fixed-v2")
                } else {
                    json!("fixed-v2")
                };
        }
        if guest {
            report.environment["driver"] = json!("watt.measure.v1");
            report.passed = passed;
        } else {
            report.evaluate();
        }
        Ok(report)
    }

    fn native_sample(
        &self,
        store: &mut wasmtime::Store<host::StoreLimits>,
        func: wasmtime::TypedFunc<i32, i32>,
        case: &Scalar,
        result: i32,
    ) -> Result<Timing> {
        let arguments = inputs(case, self);
        for i in 0..32 {
            func.call(&mut *store, arguments[i % arguments.len()])?;
        }
        let mut checksum = 0i64;
        let mut times = vec![];
        for _ in 0..self.samples {
            let clock = Instant::now();
            for &arg in &arguments {
                let value = func.call(&mut *store, std::hint::black_box(arg))?;
                checksum = checksum
                    .wrapping_mul(31)
                    .wrapping_add(i64::from(std::hint::black_box(value)));
            }
            times.push(clock.elapsed().as_nanos().max(1) as f64 / f64::from(self.iterations));
        }
        Ok(Timing::new(
            case.name.clone(),
            Answer::Scalar(result),
            checksum,
            times,
        ))
    }
}

fn target(path: &Path, workspace: compiler::Workspace<'_>) -> Result<(Vec<u8>, Option<u64>)> {
    if binary(path) {
        return Ok((read(path)?, None));
    }
    let start = Instant::now();
    let bytes = workspace.snapshot(path, None)?.wasm;
    Ok((bytes, Some(start.elapsed().as_nanos() as u64)))
}

impl Report {
    fn load(path: &Path) -> Result<Self> {
        let mut r = Self::validated(&read(path)?)?;
        for t in &mut r.runtime {
            t.summarize();
            t.check_statistics()?;
        }
        r.evaluate();
        Ok(r)
    }

    // Decode raw observations before choosing the native or WATT statistics
    // implementation. Derived fields are never evidence of a passing run.
    fn validated(bytes: &[u8]) -> Result<Self> {
        let mut r: Self = serde_json::from_slice(bytes)?;
        r.workload.check()?;
        ensure!(
            r.format.as_deref() == version(&r.workload.cases)
                && r.target_sha256.len() == 64
                && r.target_sha256.bytes().all(|b| b.is_ascii_hexdigit())
                && sha(&serde_json::to_vec(&r.workload)?) == r.workload_sha256
                && sha(&harness(&r.workload.cases)?) == r.harness_sha256
                && r.runtime.len() == r.workload.cases.len(),
            "invalid baseline workload"
        );
        for (t, c) in r.runtime.iter_mut().zip(&r.workload.cases) {
            t.check_results(c, r.workload.calls())?;
            ensure!(
                t.name == c.name()
                    && t.samples_ns_per_op.len() == r.workload.samples as usize
                    && t.samples_ns_per_op
                        .iter()
                        .all(|n| *n > 0.0 && n.is_finite()),
                "invalid baseline samples"
            );
        }
        Ok(r)
    }

    fn evaluate(&mut self) {
        // For positive samples and an integer limit, floor(n) < limit iff n < limit.
        // Casting the limit to f64 instead can lose a nanosecond above 2^53.
        // Saturation at u64::MAX still fails every possible strict upper bound.
        self.passed = self.max_ns.is_none_or(|limit| {
            self.runtime
                .iter()
                .all(|t| t.samples_ns_per_op.iter().all(|&n| (n as u64) < limit))
        });
    }

    fn compare_policy(&mut self, old: Option<u64>, old_passed: bool) {
        if old != self.max_ns {
            self.changes.push(
                json!({"kind":"THRESHOLD_CHANGED","old_max_ns":old,"new_max_ns":self.max_ns,"old_passed":old_passed,"new_passed":self.passed}),
            );
        }
    }

    fn note_changes(&mut self, old: &Self) -> bool {
        self.compare_policy(old.max_ns, old.passed);
        if self.target_sha256 != old.target_sha256 {
            self.changes.push(json!({"kind":"IMPLEMENTATION_CHANGED","old":old.target_sha256,"new":self.target_sha256}));
        }
        let changed = self.workload != old.workload;
        if changed {
            self.changes.push(
                json!({"kind":"WORKLOAD_CHANGED","old":old.workload,"new":self.workload,
                "old_sha256":old.workload_sha256,"new_sha256":self.workload_sha256}),
            );
        }
        changed
    }

    fn compare(
        &mut self,
        old: &Self,
        old_target: Option<&Path>,
        bytes: &[u8],
        workspace: compiler::Workspace<'_>,
    ) -> Result<()> {
        let changed = self.note_changes(old);
        if let Some(path) = old_target {
            let (before, _) = target(path, workspace)?;
            ensure!(
                sha(&before) == old.target_sha256,
                "baseline target digest mismatch"
            );
            if changed {
                let base = old.workload.measure(&before, None, None);
                let candidate = old.workload.measure(bytes, None, None);
                self.comparisons
                    .push(matched(base, candidate.as_ref(), &old.workload_sha256));
            }
            self.comparisons.push(matched(
                self.workload.measure(&before, None, None),
                Ok(self),
                &self.workload_sha256,
            ));
        } else if changed {
            self.comparisons
                .push(json!({"status":"incomparable","reason":"WORKLOAD_CHANGED"}));
        } else {
            self.comparisons.push(pair(old, self));
        }
        Ok(())
    }

    fn finish(&self, o: &Options, outputs: &[PathBuf]) -> Result<u8> {
        if self.format.is_none() {
            o.print(self)?;
        } else {
            // A v2 report can contain millions of rows. Do not construct
            // an extra in-memory JSON copy, especially in text-only mode.
            // As in WATTLE, show failed v2 observations without publishing them.
            if let Some(path) = o.report.as_ref().filter(|_| self.passed) {
                // A timing run or a recheck reserves only the report.
                // Use the resolved target so an output symlink survives.
                let dest = outputs.first().context("missing reserved report path")?;
                profile::reports::stream(dest, |out| {
                    serde_json::to_writer_pretty(out, self)?;
                    Ok(())
                })
                .with_context(|| format!("write {}", path.display()))?;
            }
            if o.json {
                self.print_json()?;
            }
        }
        Ok(self.verdict(o.json))
    }

    fn print_json(&self) -> Result<()> {
        use std::io::{BufWriter, Write};
        let mut out = BufWriter::new(std::io::stdout().lock());
        serde_json::to_writer_pretty(&mut out, self)?;
        writeln!(out)?;
        out.flush()?;
        Ok(())
    }

    fn verdict(&self, json: bool) -> u8 {
        if !json {
            println!(
                "workload={} seed={} runtime={} cpu={}",
                self.workload_sha256,
                self.workload.seed,
                json_line(&self.environment["runtime"]),
                json_line(&self.environment["cpu"])
            );
            println!("build {}", json_line(&self.build));
            for t in &self.runtime {
                println!("{} result={} iterations={} samples={} median={:.2} ns/op MAD={:.2} throughput={:.0} ops/s",
                    single_line(&t.name),t.result,self.workload.iterations,self.workload.samples,t.median_ns_per_op,t.mad_ns_per_op,t.ops_per_second);
            }
            println!("unavailable: {}", single_line(&self.unavailable.join(", ")));
            for change in self.changes.iter().chain(&self.comparisons) {
                println!("{}", json_line(change));
            }
            println!(
                "{} max_ns={:?}",
                if self.passed { "PASS" } else { "FAIL" },
                self.max_ns
            );
        }
        u8::from(!self.passed)
    }
}

// A changed suite can require an export missing from the older target.
// Preserve both rows even when one cross-run is impossible.
fn matched(base: Result<Report>, new: Result<&Report, &anyhow::Error>, hash: &str) -> Value {
    match (base, new) {
        (Ok(a), Ok(b)) => pair(&a, b),
        (a, b) => {
            json!({"workload_sha256":hash,"status":"incomparable","reason":"CROSS_RUN_FAILED",
            "baseline_error":a.err().map(|e|e.to_string()),"candidate_error":b.err().map(|e|e.to_string())})
        }
    }
}

fn pair(base: &Report, new: &Report) -> Value {
    if base.environment != new.environment || base.environment["cpu"].is_null() {
        return json!({"status":"incomparable","reason":"ENVIRONMENT_CHANGED_OR_UNKNOWN"});
    }
    let mut cases = vec![];
    for (a, b) in base.runtime.iter().zip(&new.runtime) {
        let range = |t: &Timing| {
            t.samples_ns_per_op
                .iter()
                .fold((f64::INFINITY, 0f64), |(lo, hi), &n| (lo.min(n), hi.max(n)))
        };
        let (amin, amax) = range(a);
        let (bmin, bmax) = range(b);
        let status = if a.result != b.result || a.checksum != b.checksum || a.results != b.results {
            "result_changed"
        } else if b.samples_ns_per_op.len() < 3 || a.samples_ns_per_op == b.samples_ns_per_op {
            "inconclusive"
        } else if bmax < amin {
            "faster"
        } else if bmin > amax {
            "slower"
        } else {
            "inconclusive"
        };
        cases.push(json!({"case":a.name,"status":status,"baseline_ns_per_op":a.samples_ns_per_op,"candidate_ns_per_op":b.samples_ns_per_op}));
    }
    json!({"workload_sha256":new.workload_sha256,"cases":cases})
}

// The benchmark root grants access to source, including standalone suites.
// Check the resolved path before reading so an alias cannot widen the grant.
fn read_source(path: &Path, root: &Path) -> Result<String> {
    let root = root
        .canonicalize()
        .with_context(|| format!("benchmark root {}", root.display()))?;
    ensure!(
        root.is_dir(),
        "benchmark root {} is not a directory",
        root.display()
    );
    let resolved = path
        .canonicalize()
        .with_context(|| format!("benchmark source {}", path.display()))?;
    ensure!(
        resolved.starts_with(root),
        "source outside benchmark root: {}",
        path.display()
    );
    std::fs::read_to_string(resolved)
        .with_context(|| format!("benchmark source {}", path.display()))
}

pub(super) fn run(
    input: Option<&Path>,
    o: &Options,
    workspace: compiler::Workspace<'_>,
) -> Result<u8> {
    ensure!(o.emit == o.output.is_some(), "use --emit-wasm with -o");
    ensure!(
        o.previous.is_none() || o.baseline.is_some(),
        "--baseline-target requires --baseline"
    );
    if let Some(path) = &o.recheck {
        ensure!(
            input.is_none()
                && o.limit.is_some()
                && o.baseline.is_none()
                && !o.emit
                && o.target.is_none()
                && o.suite.is_none()
                && o.iterations.is_none()
                && o.samples.is_none()
                && o.seed.is_none(),
            "recheck only accepts a new --max-ns policy"
        );
        let mut r = Report::load(path)?;
        r.changes.clear();
        r.comparisons.clear();
        let old = r.max_ns;
        r.max_ns = o.limit;
        let old_passed = r.passed;
        r.evaluate();
        r.compare_policy(old, old_passed);
        return r.finish(o, workspace.outputs);
    }
    let path = input.context("missing benchmark input")?;
    let mut built = None;
    let mut replacement = o.target.as_deref();
    let cases = if let Some(suite) = &o.suite {
        ensure!(o.target.is_none(), "cannot combine --suite and --target");
        spec::benchmarks(&read_source(suite, &o.root)?)?
    } else if binary(path) {
        extract(path)?
    } else {
        let inline_target = crate::inline_target(path, replacement);
        let text = read_source(path, &o.root)?;
        if spec::is_suite(&text)? {
            spec::benchmarks(&text)?
        } else {
            replacement = inline_target;
            let clock = Instant::now();
            let build = workspace.snapshot(path, Some(&text))?;
            built = Some((build.wasm, Some(clock.elapsed().as_nanos() as u64)));
            build.benchmarks
        }
    };
    if let Some(out) = &o.output {
        ensure!(
            o.target.is_none()
                && o.baseline.is_none()
                && o.limit.is_none()
                && o.report.is_none()
                && !o.json
                && o.iterations.is_none()
                && o.seed.is_none()
                && o.samples.is_none(),
            "cannot time while extracting"
        );
        if o.suite.is_some() && !binary(path) {
            workspace.protect_unbuilt(path)?;
        }
        write(out, &harness(&cases)?)?;
        return Ok(0);
    }
    let (bytes, build) = if let Some(implementation) = replacement {
        target(implementation, workspace)?
    } else if o.suite.is_some() {
        target(path, workspace)?
    } else {
        built.context("provide --target for a standalone benchmark")?
    };
    let workload = Workload {
        cases,
        iterations: o.iterations.unwrap_or(1000),
        samples: o.samples.unwrap_or(7),
        seed: o.seed.unwrap_or(42),
    };
    workload.check()?;
    // Preflight both observation budgets before any target initializer.
    let baseline = o.baseline.as_deref().map(Report::load).transpose()?;
    let retain = o.json || o.report.is_some() || baseline.is_some();
    let mut report = workload.execute(&bytes, build, o.limit, false, retain)?;
    if let Some(baseline) = baseline {
        report.compare(&baseline, o.previous.as_deref(), &bytes, workspace)?;
    }
    report.finish(o, workspace.outputs)
}
