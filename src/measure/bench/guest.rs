//! Clock and linkage capabilities for the WATT measurement driver.
//! The caller owns a single fresh store per workload. Only the canonical
//! harness can populate the driver's private dispatch slot.
use super::*;
use wasmtime::{Ref, Store, StoreLimits, TypedFunc};

pub(super) fn driver(store: &mut Store<StoreLimits>, work: &Workload) -> Result<Instance> {
    let code = wat::parse_str(include_str!("../../../bootstrap/measure.watt"))?;
    let module = Module::from_binary(store.engine(), &code)?;
    let driver = Instance::new(&mut *store, &module, &[])?;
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
    case: &Case,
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
    let passes = driver.get_typed_func::<(u64, u32), u32>(&mut *store, "passes")?;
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
    let timing = Timing {
        name: case.name.clone(),
        result,
        checksum,
        samples_ns_per_op: times,
        median_ns_per_op: stat("median")?,
        mad_ns_per_op: stat("mad")?,
        ops_per_second: stat("rate")?,
    };
    Ok((timing, ok))
}

pub(crate) fn measure_guest(
    target: &[u8],
    suite: &[u8],
    build_ns: Option<u64>,
    options: [&str; 5],
) -> Result<(u32, Vec<u8>)> {
    let [iterations, samples, seed, limit, format] = options;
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
    let report = workload.execute(target, build_ns, limit, true)?;
    let status = report.finish(&Options {
        json: format == "json",
        ..Default::default()
    })?;
    Ok((status.into(), serde_json::to_vec_pretty(&report)?))
}
