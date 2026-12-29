//! Native and on-disk runs supply the declared v2 tuple. A single packed
//! buffer holds one sample for text or all samples for reports and comparisons.
//! The runner owns the bytes and never shares the target's linear memory.
use super::*;
use abi::{NumericType, Signature, Value as Number};
use serde::ser::{Error as _, SerializeSeq};
use wasmtime::{Func, Store, Val};

pub(super) fn scalar(signature: &Signature) -> bool {
    signature.params() == [NumericType::I32] && signature.results() == [NumericType::I32]
}

pub(super) fn wasm_type(ty: &NumericType) -> wasm_encoder::ValType {
    use wasm_encoder::ValType;
    match ty {
        NumericType::I32 => ValType::I32,
        NumericType::I64 => ValType::I64,
        NumericType::F32 => ValType::F32,
        NumericType::F64 => ValType::F64,
        NumericType::V128 => ValType::V128,
    }
}

// Saved values are bit strings, including floats. Do not feed them back to
// the WAT literal parser, which would reinterpret the number as a magnitude.
fn unpack(types: &[NumericType], bits: &[String]) -> Result<Vec<Number>> {
    ensure!(types.len() == bits.len(), "wrong benchmark tuple length");
    let mut bytes = vec![];
    bytes.try_reserve_exact(abi::packed_size(types, 1, usize::MAX)?)?;
    for (ty, word) in types.iter().zip(bits) {
        let width = ty.width();
        ensure!(
            word.len() == 2 + width * 2
                && word.starts_with("0x")
                && word.as_bytes()[2..]
                    .iter()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
            "invalid benchmark bit string"
        );
        let value = u128::from_str_radix(&word[2..], 16)?;
        bytes.extend_from_slice(&value.to_le_bytes()[..width]);
    }
    let mut row = abi::zero_values(types)?;
    abi::decode_values(types, &bytes, &mut row)?;
    Ok(row)
}

// This is a per-workload budget for packed observations. The scalar v1
// generator keeps a checksum only, even when it shares a v2 harness.
pub(super) fn check_budget(cases: &[Case], calls: usize) -> Result<()> {
    let widths = cases
        .iter()
        .filter_map(|case| match case {
            Case::Fixed(c) => Some(c.signature.results()),
            Case::Scalar(_) => None,
        })
        .flatten()
        .map(|ty| ty.width() as u64);
    let bytes = result_bytes(widths, calls as u64)?;
    let limit = host::allowance("WATT_BENCH_RESULT_BYTES", u64::MAX)
        .map_err(|error| host::Rejection(error.to_string()))?;
    ensure!(
        bytes <= limit,
        host::Rejection(format!(
            "benchmark results need {bytes} bytes, exceeding WATT_BENCH_RESULT_BYTES={limit}"
        ))
    );
    Ok(())
}

pub(super) fn result_bytes(mut widths: impl Iterator<Item = u64>, calls: u64) -> Result<u64> {
    widths
        .try_fold(0_u64, u64::checked_add)
        .and_then(|width| width.checked_mul(calls))
        .ok_or_else(|| {
            host::Rejection("WATT_BENCH_RESULT_BYTES calculation overflow".into()).into()
        })
}

pub(super) fn sample_time(elapsed_ns: u128, iterations: u32) -> Result<f64> {
    ensure!(
        elapsed_ns > 0,
        host::Rejection("benchmark clock did not advance".into())
    );
    Ok(elapsed_ns as f64 / f64::from(iterations))
}

impl Fixed {
    pub(super) fn validate(&self) -> Result<()> {
        ensure!(
            !scalar(&self.signature),
            "scalar benchmark requires the v1 generator"
        );
        unpack(self.signature.params(), &self.args)?;
        if let Some(expected) = &self.expected {
            unpack(self.signature.results(), expected)?;
        }
        Ok(())
    }

    fn verify(&self, row: &[Number], expected: Option<&[Number]>) -> Result<()> {
        ensure!(
            expected.is_none_or(|values| values == row),
            "{}: expected {:?}, got {:?}",
            single_line(&self.name),
            self.expected,
            native::bits(row)
        );
        Ok(())
    }
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
pub(super) enum Rows {
    #[serde(skip_deserializing)]
    Measured(Series),
    Saved(Vec<Vec<String>>),
}

#[derive(PartialEq, Eq)]
pub(super) struct Series {
    types: Vec<NumericType>,
    count: usize,
    width: usize,
    bytes: Vec<u8>,
}

impl Series {
    fn new(types: &[NumericType], count: usize) -> Result<Self> {
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(abi::packed_size(types, count, usize::MAX)?)?;
        let width = abi::packed_size(types, 1, usize::MAX)?;
        Ok(Self {
            types: types.to_vec(),
            count,
            width,
            bytes,
        })
    }

    fn record(&mut self, values: &[Number]) -> Result<()> {
        let start = self.bytes.len();
        // The sample buffer was reserved before invoking the target.
        self.bytes.resize(start + self.width, 0);
        abi::encode_values(&self.types, values, &mut self.bytes[start..])
    }

    fn checksum(&self, seed: i64) -> i64 {
        self.bytes.iter().fold(seed, |sum, &byte| {
            sum.wrapping_mul(31).wrapping_add(i64::from(byte))
        })
    }
}

// Serialize just one row at a time. Even a zero-width tuple has one entry
// per call and counts against the iteration and sample limits.
impl Serialize for Series {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut rows = serializer.serialize_seq(Some(self.count))?;
        let mut values = abi::zero_values(&self.types).map_err(S::Error::custom)?;
        for i in 0..self.count {
            let bytes = &self.bytes[i * self.width..(i + 1) * self.width];
            abi::decode_values(&self.types, bytes, &mut values).map_err(S::Error::custom)?;
            rows.serialize_element(&native::bits(&values))?;
        }
        rows.end()
    }
}

impl Timing {
    pub(super) fn check_results(&mut self, case: &Case, calls: usize) -> Result<()> {
        match (case, &self.result, &self.results) {
            (Case::Scalar(c), Answer::Scalar(n), None) => {
                ensure!(
                    c.expected.is_none_or(|v| v == *n),
                    "invalid baseline samples"
                );
            }
            (Case::Fixed(c), Answer::Tuple(result), Some(Rows::Saved(rows))) => {
                ensure!(rows.len() == calls, "invalid benchmark result count");
                let types = c.signature.results();
                let mut series = Series::new(types, calls)?;
                let check = |row: &[String]| {
                    ensure!(
                        c.expected.as_deref().is_none_or(|v| v == row),
                        "invalid benchmark result"
                    );
                    unpack(types, row)
                };
                check(result)?;
                for row in rows {
                    series.record(&check(row)?)?;
                }
                ensure!(
                    series.checksum(0) == self.checksum,
                    "invalid benchmark checksum"
                );
                // Normalize saved rows for exact comparison, even if a
                // different observation sequence has the same checksum.
                self.results = Some(Rows::Measured(series));
            }
            _ => bail!("invalid benchmark result shape"),
        }
        Ok(())
    }
}

struct Call<'a> {
    case: &'a Fixed,
    func: Func,
    args: Vec<Val>,
    expected: Option<Vec<Number>>,
    slots: Vec<Val>,
    values: Vec<Number>,
}

impl<'a> Call<'a> {
    fn new(case: &'a Fixed, func: Func) -> Result<Self> {
        let types = case.signature.results();
        let args = unpack(case.signature.params(), &case.args)?
            .into_iter()
            .map(native::argument)
            .collect();
        let expected = case
            .expected
            .as_deref()
            .map(|bits| unpack(types, bits))
            .transpose()?;
        let values = abi::zero_values(types)?;
        let slots = values.iter().copied().map(native::argument).collect();
        Ok(Self {
            case,
            func,
            args,
            expected,
            slots,
            values,
        })
    }

    fn invoke(&mut self, store: &mut Store<host::StoreLimits>) -> Result<()> {
        self.func.call(store, &self.args, &mut self.slots)?;
        for (number, &slot) in self.values.iter_mut().zip(&self.slots) {
            *number = native::observation(slot)?;
        }
        self.case.verify(&self.values, self.expected.as_deref())
    }
}

pub(super) fn sample(
    store: &mut Store<host::StoreLimits>,
    func: Func,
    work: &Workload,
    case: &Fixed,
    driver: Option<Instance>,
    limit: Option<u64>,
    retain: bool,
) -> Result<(Timing, bool)> {
    let mut call = Call::new(case, func)?;
    let rows = if retain {
        work.calls()
    } else {
        work.iterations as usize
    };
    let mut series = Series::new(case.signature.results(), rows)?;
    let mut checksum = 0;
    call.invoke(store)?;
    let result = Answer::Tuple(native::bits(&call.values));
    for _ in 0..32 {
        call.invoke(store)?;
    }
    let mut times = Vec::with_capacity(work.samples as usize);
    for _ in 0..work.samples {
        let clock = Instant::now();
        for _ in 0..work.iterations {
            call.invoke(store)?;
            series.record(&call.values)?;
        }
        times.push(sample_time(clock.elapsed().as_nanos(), work.iterations)?);
        if !retain {
            // Keep the exact rolling checksum outside the timed interval.
            // Reuse this allocation for the next sample, including empty tuples.
            checksum = series.checksum(checksum);
            series.bytes.clear();
        }
    }
    if retain {
        checksum = series.checksum(0);
    }
    let mut timing = Timing::raw(case.name.clone(), result, checksum, times);
    timing.results = retain.then_some(Rows::Measured(series));
    if let Some(driver) = driver {
        guest::finish(store, driver, limit, timing)
    } else {
        timing.summarize();
        Ok((timing, true))
    }
}
