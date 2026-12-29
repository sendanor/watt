//! Clock and linkage capabilities for the WATT measurement driver.
//! The caller owns a single fresh store per workload. Only the canonical
//! harness can populate the driver's private dispatch slot.
use super::*;
use crate::host::StoreLimits;
use wasmtime::{Ref, Store, TypedFunc};
// Studio checks the same fixed result bits with its Wasmi driver.
pub(super) fn driver(store: &mut Store<StoreLimits>, work: &Workload) -> Result<Instance> {
    let driver = host::MeasurementDriver::new(store.engine())?.instantiate(store)?;
    let allowed = driver.get_typed_func::<(u32, u32, u32), u32>(&mut *store, "allowed")?;
    let dimensions = (work.cases.len() as u32, work.iterations, work.samples);
    ensure!(
        allowed.call(store, dimensions)? != 0,
        "invalid benchmark work budget"
    );
    Ok(driver)
}

pub(super) fn sample(
    store: &mut Store<StoreLimits>,
    driver: Instance,
    func: TypedFunc<i32, i32>,
    work: &Workload,
    case: &Scalar,
    result: i32,
    limit: Option<u64>,
) -> Result<(Timing, bool)> {
    let slot = driver
        .get_table(&mut *store, "workload")
        .context("missing driver table")?;
    slot.set(&mut *store, 0, Ref::Func(Some(*func.func())))?;
    let prepare = driver.get_typed_func::<(u32, u64, i32, i32), ()>(&mut *store, "prepare")?;
    let batch = driver.get_typed_func::<(), i64>(&mut *store, "sample")?;
    let observe = driver.get_typed_func::<u64, f64>(&mut *store, "observe")?;
    prepare.call(
        &mut *store,
        (work.iterations, work.seed, case.range[0], case.range[1]),
    )?;
    let mut checksum = 0;
    let mut times = Vec::new();
    for _ in 0..work.samples {
        let start = Instant::now();
        checksum = batch.call(&mut *store, ())?;
        let ns = start.elapsed().as_nanos() as u64;
        times.push(observe.call(&mut *store, ns)?);
    }
    let timing = Timing::raw(case.name.clone(), Answer::Scalar(result), checksum, times);
    finish(store, driver, limit, timing)
}

pub(super) fn finish(
    store: &mut Store<StoreLimits>,
    driver: Instance,
    limit: Option<u64>,
    mut timing: Timing,
) -> Result<(Timing, bool)> {
    // Scalar observe has already recorded its samples. Fixed calls bypass
    // the scalar dispatch slot, so use record directly, without prepare's
    // generated inputs or observe's count from a previous scalar case.
    // These calls spend the remainder of this case's original fuel grant.
    if matches!(timing.result, Answer::Tuple(_)) {
        driver
            .get_typed_func::<(), ()>(&mut *store, "reset")?
            .call(&mut *store, ())?;
        let record = driver.get_typed_func::<f64, ()>(&mut *store, "record")?;
        for &value in &timing.samples_ns_per_op {
            record.call(&mut *store, value)?;
        }
    }
    let passes = driver.get_typed_func::<(u64, u32), u32>(&mut *store, "passes")?;
    ensure!(
        passes.call(&mut *store, (0, 0))? != 0,
        "benchmark clock did not advance"
    );
    let policy = (limit.unwrap_or_default(), u32::from(limit.is_some()));
    let ok = passes.call(&mut *store, policy)? != 0;
    let mut stat = |name: &str| {
        driver
            .get_typed_func::<(), f64>(&mut *store, name)?
            .call(&mut *store, ())
    };
    timing.median_ns_per_op = stat("median")?;
    timing.mad_ns_per_op = stat("mad")?;
    timing.ops_per_second = stat("rate")?;
    Ok((timing, ok))
}

// A policy instance owns just the two bounded sample series. No target is
// instantiated when rechecking stored observations.
struct Policy {
    store: Store<StoreLimits>,
    meter: Instance,
    series_fuel: host::FuelBudget,
}

impl Policy {
    fn new(work: &Workload) -> Result<Self> {
        let mut store = host::store(&host::engine()?)?;
        let meter = driver(&mut store, work)?;
        Ok(Self {
            store,
            meter,
            series_fuel: host::FuelBudget::read("WATT_BENCH_RECHECK_FUEL", 250_000)?,
        })
    }

    fn series(&mut self, samples: &[f64]) -> Result<()> {
        // Sorting 31 descending samples for each statistic across 32 cases
        // can exhaust a single store allowance. Bound each series separately.
        // This store runs only the bundled driver and never contains a target.
        self.store.set_fuel(self.series_fuel.limit)?;
        let record = self
            .meter
            .get_typed_func::<f64, ()>(&mut self.store, "record")?;
        for &value in samples {
            record.call(&mut self.store, value)?;
        }
        Ok(())
    }

    fn invoke(&mut self, name: &str) -> Result<()> {
        self.meter
            .get_typed_func::<(), ()>(&mut self.store, name)?
            .call(&mut self.store, ())
            .map_err(anyhow::Error::from)
    }

    fn evaluate(&mut self, report: &mut Report) -> Result<()> {
        let passes = self
            .meter
            .get_typed_func::<(u64, u32), u32>(&mut self.store, "passes")?;
        let policy = (
            report.max_ns.unwrap_or_default(),
            u32::from(report.max_ns.is_some()),
        );
        report.passed = true;
        for t in &mut report.runtime {
            self.invoke("reset")?;
            self.series(&t.samples_ns_per_op)?;
            report.passed &= passes.call(&mut self.store, policy)? != 0;
            let mut stat = |name| {
                self.meter
                    .get_typed_func::<(), f64>(&mut self.store, name)?
                    .call(&mut self.store, ())
            };
            t.median_ns_per_op = stat("median")?;
            t.mad_ns_per_op = stat("mad")?;
            t.ops_per_second = stat("rate")?;
            t.check_statistics()?;
        }
        Ok(())
    }

    fn plan(&mut self, a: &Report, b: &Report, replay: bool) -> Result<u32> {
        let compatible = a.environment == b.environment
            && a.environment["cpu"]
                .as_str()
                .is_some_and(|id| !id.is_empty());
        let flags = (
            u32::from(a.workload != b.workload),
            u32::from(replay),
            u32::from(compatible),
        );
        self.meter
            .get_typed_func::<(u32, u32, u32), u32>(&mut self.store, "comparison")?
            .call(&mut self.store, flags)
            .map_err(anyhow::Error::from)
    }

    fn pair(&mut self, a: &Report, b: &Report) -> Result<Value> {
        match self.plan(a, b, false)? {
            0 => return Ok(json!({"status":"incomparable","reason":"WORKLOAD_CHANGED"})),
            1 => {
                return Ok(
                    json!({"status":"incomparable","reason":"ENVIRONMENT_CHANGED_OR_UNKNOWN"}),
                )
            }
            _ => {}
        }
        let verdict = self
            .meter
            .get_typed_func::<u32, u32>(&mut self.store, "verdict")?;
        let mut cases = vec![];
        for (old, new) in a.runtime.iter().zip(&b.runtime) {
            self.invoke("reset")?;
            self.series(&old.samples_ns_per_op)?;
            self.invoke("remember")?;
            self.series(&new.samples_ns_per_op)?;
            let different = old.result != new.result
                || old.checksum != new.checksum
                || old.results != new.results;
            let code = verdict.call(&mut self.store, u32::from(different))?;
            let status = ["inconclusive", "result_changed", "faster", "slower"][code as usize];
            cases.push(json!({"case":old.name,"status":status,"baseline_ns_per_op":old.samples_ns_per_op,"candidate_ns_per_op":new.samples_ns_per_op}));
        }
        Ok(json!({"workload_sha256":b.workload_sha256,"cases":cases}))
    }

    fn replay(
        &mut self,
        before: &[u8],
        inputs: &Report,
        candidate: Result<&Report, &anyhow::Error>,
    ) -> Result<Value> {
        // Keep the workload and the digest used for a failed row together.
        let base = inputs.workload.execute(before, None, None, true, true);
        match (base, candidate) {
            (Ok(a), Ok(b)) => self.pair(&a, b),
            (a, b) => Ok(
                json!({"workload_sha256":inputs.workload_sha256,"status":"incomparable","reason":"CROSS_RUN_FAILED",
                "baseline_error":a.err().map(|e|e.to_string()),"candidate_error":b.err().map(|e|e.to_string())}),
            ),
        }
    }

    fn compare(
        &mut self,
        old: &Report,
        current: &mut Report,
        previous: Option<&[u8]>,
        target: &[u8],
    ) -> Result<()> {
        current.note_changes(old);
        if let Some(before) = previous {
            ensure!(
                sha(before) == old.target_sha256,
                host::Rejection("baseline target digest mismatch".into())
            );
            if self.plan(old, current, true)? == 4 {
                let candidate = old.workload.execute(target, None, None, true, true);
                let row = self.replay(before, old, candidate.as_ref())?;
                current.comparisons.push(row);
            }
            let row = self.replay(before, current, Ok(current))?;
            current.comparisons.push(row);
        } else {
            current.comparisons.push(self.pair(old, current)?);
        }
        Ok(())
    }
}

fn saved(bytes: &[u8]) -> Result<(Report, Policy)> {
    // Only the saved observations are input. Keep any later driver trap
    // and its execution context distinct from a rejected report.
    let mut report =
        Report::validated(bytes).map_err(|error| host::Rejection(error.to_string()))?;
    let mut policy = Policy::new(&report.workload)?;
    policy
        .evaluate(&mut report)
        .map_err(policy.series_fuel.on_error())?;
    report.changes.clear();
    report.comparisons.clear();
    Ok((report, policy))
}

// Enforce the remaining disk quota while encoding a saved v2 report.
// Only a completely encoded buffer can move into the mount.
struct ReportBuffer {
    bytes: Vec<u8>,
    remaining: usize,
}

impl std::io::Write for ReportBuffer {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.remaining = self
            .remaining
            .checked_sub(bytes.len())
            .ok_or_else(|| std::io::Error::other("benchmark report exceeds disk quota"))?;
        self.bytes
            .try_reserve(bytes.len())
            .map_err(std::io::Error::other)?;
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Report {
    // A shell threshold failure displays the observations but keeps the
    // previous file. A rejected write must not show a successful verdict.
    pub(crate) fn publish_guest<F>(
        &self,
        json: bool,
        destination: Option<(usize, F)>,
    ) -> Result<u32>
    where
        F: FnOnce(Vec<u8>) -> Result<()>,
    {
        let destination = destination.filter(|_| self.passed);
        if self.format.is_some() {
            if let Some((remaining, save)) = destination {
                use std::io::Write;
                let mut out = ReportBuffer {
                    bytes: Vec::new(),
                    remaining,
                };
                // Preserve the host rejection for a full disk during encoding.
                serde_json::to_writer_pretty(&mut out, self)
                    .map_err(|error| host::Rejection(error.to_string()))?;
                out.flush()?;
                save(out.bytes)?;
            }
            if json {
                self.print_json()?;
            }
        } else {
            let text = serde_json::to_string_pretty(self)?;
            if let Some((_, save)) = destination {
                save(text.as_bytes().to_vec())?;
            }
            if json {
                println!("{text}");
            }
        }
        Ok(self.verdict(json).into())
    }
}

pub(crate) fn recheck_guest(bytes: &[u8], limit: &str) -> Result<Report> {
    let (mut report, mut policy) = saved(bytes)?;
    let (old, passed) = (report.max_ns, report.passed);
    report.max_ns = Some(limit.parse()?);
    policy
        .evaluate(&mut report)
        .map_err(policy.series_fuel.on_error())?;
    report.compare_policy(old, passed);
    Ok(report)
}

pub(crate) fn measure_guest(
    target: &[u8],
    suite: &[u8],
    build_ns: Option<u64>,
    options: [&str; 4],
    baseline: Option<&[u8]>,
    previous: Option<&[u8]>,
    (room, json): (Option<usize>, bool),
) -> Result<Report> {
    let [iterations, samples, seed, limit] = options;
    let workload = Workload {
        cases: decode(suite)?,
        iterations: iterations.parse()?,
        samples: samples.parse()?,
        seed: seed.parse()?,
    };
    let limit = if limit.is_empty() {
        None
    } else {
        Some(limit.parse()?)
    };
    let fixed = version(&workload.cases).is_some();
    if fixed {
        workload.check()?;
    }
    if let Some(room) = room.filter(|_| fixed) {
        // Even a zero-result case writes [] for each invocation. Reject
        // impossible saves before running the target. Brackets, quotes,
        // 0x and digits alone give a lower bound independent of formatting.
        let mut row = 0u128;
        for case in &workload.cases {
            if let Case::Fixed(case) = case {
                row += 2;
                for ty in case.signature.results() {
                    row += 4 + 2 * ty.width() as u128;
                }
            }
        }
        ensure!(
            row * workload.calls() as u128 <= room as u128,
            host::Rejection("benchmark report exceeds disk quota".into())
        );
    }
    let baseline = baseline.map(saved).transpose()?;
    let retain = json || room.is_some() || baseline.is_some();
    let mut report = workload.execute(target, build_ns, limit, true, retain)?;
    if let Some((old, mut policy)) = baseline {
        policy
            .compare(&old, &mut report, previous, target)
            .map_err(policy.series_fuel.on_error())?;
    }
    Ok(report)
}

#[cfg(test)]
#[path = "../../../tests/unit/benchmark_guest.rs"]
mod tests;
