//! Each Studio measurement creates its own interpreter. Only the typed
//! dispatch slot is exposed to the bundled WATT driver. A trap invalidates
//! the whole run, including subsequent calls in the same batch.
use super::*;

#[derive(serde::Deserialize)]
struct Case {
    name: String,
}

enum Call {
    Scalar(wasmi::TypedFunc<i32, i32>),
    Fixed(wasmi::Func),
}

struct Workload {
    store: Store<ProgramLimits>,
    calls: Vec<Call>,
    bound: Option<Bound>,
    selected: usize,
}

thread_local! {
    static RUN: RefCell<Option<Workload>> = const { RefCell::new(None) };
}

fn load(bytes: &[u8], size: usize) -> Result<(Workload, String), Box<dyn std::error::Error>> {
    let (binary, harness) = bytes.split_at(size);
    let engine = interpreter();
    let module = interpreted_module(&engine, binary)?;
    let suite = interpreted_module(&engine, harness)?;
    let metadata = suite
        .custom_sections()
        .find(|s| matches!(s.name(), "watt.bench.v1" | "watt.bench.v2"))
        .ok_or("Missing benchmark metadata")?;
    let v2 = metadata.name() == "watt.bench.v2";
    if v2 {
        // Check every binding before instantiation, even if a fixture
        // earlier in declaration order would trap on its first call.
        for binding in suite.imports() {
            let actual = module.get_export(binding.name());
            if binding.module() != "target"
                || !binding
                    .ty()
                    .func()
                    .is_some_and(|ty| actual.as_ref().and_then(|a| a.func()) == Some(ty))
            {
                return Err("Incompatible benchmark signature".into());
            }
        }
    }
    let text = std::str::from_utf8(metadata.data())?.to_owned();
    // Reject start functions and ambient imports. No guest code runs
    // before the Worker compares the entire harness with its declarations.
    let (mut store, target, mut linker) = fresh(&engine, &module, 2_000_000)?;
    linker.instance(&mut store, "target", target)?;
    let instance = linker
        .instantiate(&mut store, &suite)?
        .ensure_no_start(&mut store)?;
    let mut calls = Vec::new();
    // Wasmi may enumerate exports in a different order than the cases.
    for case in serde_json::from_str::<Vec<Case>>(&text)? {
        if calls.len() >= 32 {
            return Err("Too many benchmark exports".into());
        }
        let name = format!("bench_{}", case.name);
        if !v2 {
            calls.push(Call::Scalar(
                instance.get_typed_func::<i32, i32>(&store, &name)?,
            ));
            continue;
        }
        let func = instance
            .get_func(&store, &name)
            .ok_or("Missing benchmark export")?;
        calls.push(match func.typed::<i32, i32>(&store) {
            Ok(f) => Call::Scalar(f),
            Err(_) => Call::Fixed(func),
        });
    }
    Ok((
        Workload {
            store,
            calls,
            selected: usize::MAX,
            bound: None,
        },
        text,
    ))
}

#[no_mangle]
pub extern "C" fn bench_open(size: usize) -> usize {
    RUN.set(None);
    let loaded = INPUT.with_borrow(|bytes| load(bytes, size));
    OUTPUT.with_borrow_mut(|out| {
        *out = match loaded {
            Ok((run, metadata)) => {
                RUN.set(Some(run));
                metadata
            }
            Err(e) => format!("Error: {e}"),
        };
        out.len()
    })
}

#[no_mangle]
pub extern "C" fn bench_select(index: usize) -> bool {
    RUN.with_borrow_mut(|run| {
        let Some(work) = run else { return false };
        work.bound = None;
        work.selected = index;
        index < work.calls.len()
    })
}

#[no_mangle]
pub extern "C" fn bench_call(input: i32) -> i32 {
    RUN.with_borrow_mut(|run| {
        let Some(work) = run else { return 0 };
        let Some(Call::Scalar(call)) = work.calls.get(work.selected) else {
            return 0;
        };
        match call.call(&mut work.store, input) {
            Ok(v) => v,
            Err(error) => {
                OUTPUT.set(format!("Error: {error}"));
                *run = None;
                0
            }
        }
    })
}

// A zero return from a workload is valid. Report traps separately.
#[no_mangle]
pub extern "C" fn bench_error() -> usize {
    RUN.with_borrow(|run| {
        if run.is_none() {
            OUTPUT.with_borrow(String::len)
        } else {
            0
        }
    })
}

// The trusted Worker first compares the entire harness with the canonical
// forwarding wrappers. Wasmi resolves each import against the real target.
// Bind packed numeric bits only after selection and before the first timer.
struct Bound {
    func: wasmi::Func,
    args: Vec<Val>,
    results: Vec<Val>,
    expected: Option<Vec<u8>>,
    width: usize,
}

type Error = Box<dyn std::error::Error>;

fn width(value: &Val) -> Result<usize, Error> {
    Ok(match value {
        Val::I32(_) | Val::F32(_) => 4,
        Val::I64(_) | Val::F64(_) => 8,
        Val::V128(_) => 16,
        _ => return Err("Expected numeric benchmark values".into()),
    })
}

// Keep the output boundary numeric even if a future binding admits another
// Wasmi value kind. A failed conversion must never expose reference bits.
fn pack_result(value: &Val, output: &mut [u8]) -> Result<usize, Error> {
    let mut write = |bytes: &[u8]| -> Result<usize, Error> {
        output
            .get_mut(..bytes.len())
            .ok_or("Short benchmark result")?
            .copy_from_slice(bytes);
        Ok(bytes.len())
    };
    match value {
        Val::I32(n) => write(&n.to_le_bytes()),
        Val::I64(n) => write(&n.to_le_bytes()),
        Val::F32(n) => write(&n.to_bits().to_le_bytes()),
        Val::F64(n) => write(&n.to_bits().to_le_bytes()),
        Val::V128(n) => write(&n.as_u128().to_le_bytes()),
        _ => Err("Expected numeric benchmark values".into()),
    }
}

impl Bound {
    fn new(
        func: wasmi::Func,
        store: &Store<ProgramLimits>,
        mut bytes: &[u8],
        check: bool,
    ) -> Result<Self, Error> {
        let ty = func.ty(store);
        let mut args = Vec::with_capacity(ty.params().len());
        for &kind in ty.params() {
            let value = Val::default(kind);
            let (word, rest) = bytes
                .split_at_checked(width(&value)?)
                .ok_or("Short benchmark tuple")?;
            bytes = rest;
            args.push(match value {
                Val::I32(_) => Val::I32(i32::from_le_bytes(word.try_into()?)),
                Val::I64(_) => Val::I64(i64::from_le_bytes(word.try_into()?)),
                Val::F32(_) => Val::F32(wasmi::core::F32::from_bits(u32::from_le_bytes(
                    word.try_into()?,
                ))),
                Val::F64(_) => Val::F64(wasmi::core::F64::from_bits(u64::from_le_bytes(
                    word.try_into()?,
                ))),
                _ => Val::V128(u128::from_le_bytes(word.try_into()?).into()),
            });
        }
        let results: Vec<_> = ty.results().iter().copied().map(Val::default).collect();
        let width = results.iter().map(width).sum::<Result<usize, _>>()?;
        let expected_width = if check { width } else { 0 };
        if bytes.len() != expected_width {
            return Err("Invalid benchmark expectation width".into());
        }
        Ok(Self {
            func,
            args,
            results,
            expected: check.then(|| bytes.to_vec()),
            width,
        })
    }

    fn batch(
        &mut self,
        store: &mut Store<ProgramLimits>,
        count: usize,
        output: &mut [u8],
    ) -> Result<(), Error> {
        if !(1..=1_000_000).contains(&count) || self.width > output.len() / count {
            return Err("Invalid benchmark batch".into());
        }
        // Count calls explicitly even for zero-width results. The fixed slots
        // and the host's output span were both allocated before the clock.
        let mut cursor = 0;
        for _ in 0..count {
            let start = cursor;
            self.func.call(&mut *store, &self.args, &mut self.results)?;
            for result in &self.results {
                cursor += pack_result(result, &mut output[cursor..])?;
            }
            if self
                .expected
                .as_ref()
                .is_some_and(|bits| bits[..] != output[start..cursor])
            {
                return Err("Unexpected benchmark result bits".into());
            }
        }
        Ok(())
    }
}

fn update(f: impl FnOnce(&mut Workload) -> Result<(), Error>) {
    RUN.with_borrow_mut(|run| {
        if let Some(work) = run {
            if let Err(e) = f(work) {
                OUTPUT.set(format!("Error: {e}"));
                *run = None;
            }
        }
    })
}

// INPUT holds arguments followed by the expected row, in little endian.
// The caller can reuse INPUT for packed output as soon as binding returns.
#[no_mangle]
pub extern "C" fn bench_bind2(expect: bool) {
    update(|work| {
        let Some(Call::Fixed(func)) = work.calls.get(work.selected) else {
            return Err("Expected fixed benchmark".into());
        };
        work.bound =
            Some(INPUT.with_borrow(|bytes| Bound::new(*func, &work.store, bytes, expect))?);
        Ok(())
    });
}

#[no_mangle]
pub extern "C" fn bench_batch2(count: usize) {
    update(|work| {
        let call = work.bound.as_mut().ok_or("Missing benchmark binding")?;
        INPUT.with_borrow_mut(|bytes| call.batch(&mut work.store, count, bytes))
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    fn open(body: &str, count: usize) -> usize {
        let target = wat::parse_str(format!(
            "(module (func (export \"f\") (param i32) (result i32) {body}))"
        ))
        .unwrap();
        let exports = (0..count)
            .map(|i| format!(r#"(export "bench_{i}" (func 0))"#))
            .collect::<String>();
        let metadata = serde_json::to_string(
            &(0..count)
                .map(|i| serde_json::json!({"name":i.to_string()}))
                .collect::<Vec<_>>(),
        )
        .unwrap();
        let suite=wat::parse_str(format!(r#"(module (import "target" "f" (func (param i32)(result i32))) {exports} (@custom "watt.bench.v1" {metadata:?}))"#)).unwrap();
        INPUT.set([target.as_slice(), &suite].concat());
        usize::from(bench_open(target.len()) != metadata.len())
    }
    #[test]
    fn only_a_selected_call_can_run_and_traps_end_the_workload() {
        assert_eq!(open("local.get 0", 2), 0);
        assert_eq!(bench_call(42), 0);
        assert!(!bench_select(2));
        assert!(bench_select(1));
        assert_eq!(bench_call(42), 42);
        assert_eq!(bench_error(), 0);
        assert_eq!(open("unreachable", 1), 0);
        assert!(bench_select(0));
        assert_eq!(bench_call(42), 0);
        assert!(bench_error() > 0);
        assert_eq!(bench_call(42), 0);
        assert!(!bench_select(0));
        assert!(open("local.get 0", 33) > 0);
        assert!(!bench_select(0));
        assert_eq!(open("local.get 0", 1), 0);
        assert!(bench_select(0));
        assert_eq!(bench_call(-1), -1);
    }
    // Exercise the runtime ABI alone. The Worker test supplies the complete
    // canonical forwarding harness emitted by C0.
    fn binding(target: &str, declared: &str, body: &str) -> bool {
        let target =
            wat::parse_str(format!(r#"(module (func (export "f") {target} {body}))"#)).unwrap();
        let suite = wat::parse_str(format!(
            r#"(module
            (import "target" "f" (func {declared}))
            (export "bench_probe" (func 0))
            (@custom "watt.bench.v2" "[{{\"name\":\"probe\"}}]"))"#
        ))
        .unwrap();
        INPUT.set([target.as_slice(), &suite].concat());
        bench_open(target.len());
        bench_select(0)
    }

    #[test]
    fn result_packing_rejects_references_and_short_slots_without_writes() {
        use wasmi::core::ValType;
        let mut bytes = [0x55; 16];
        for ty in [ValType::FuncRef, ValType::ExternRef] {
            let err = pack_result(&Val::default(ty), &mut bytes).unwrap_err();
            assert_eq!(err.to_string(), "Expected numeric benchmark values");
        }
        let err = pack_result(&Val::I64(123), &mut bytes[..7]).unwrap_err();
        assert_eq!(err.to_string(), "Short benchmark result");
        assert_eq!(bytes, [0x55; 16]);
    }

    #[test]
    fn v2_scalar_cases_use_the_scalar_dispatch_slot() {
        let scalar = "(param i32) (result i32)";
        assert!(binding(scalar, scalar, "local.get 0"));
        assert_eq!(bench_call(-7), -7);
        assert_eq!(bench_error(), 0);
        bench_bind2(false);
        assert!(bench_error() > 0);
        assert!(!bench_select(0));
    }

    #[test]
    fn typed_batches_compare_every_bit_and_reuse_slots() {
        let ty = "(param i32 i64 f32 f64 v128) (result i32 i64 f32 f64 v128)";
        assert!(binding(
            ty,
            ty,
            "local.get 0 local.get 1 local.get 2 local.get 3 local.get 4"
        ));
        let mut row = vec![];
        row.extend((-1i32).to_le_bytes());
        row.extend(u64::MAX.to_le_bytes());
        row.extend((-0.0f32).to_le_bytes());
        row.extend(0xfff8000000000001u64.to_le_bytes());
        row.extend(0x03020100ffffffff0000000200000001u128.to_le_bytes());
        INPUT.set(row.repeat(2));
        bench_bind2(true);
        assert_eq!(bench_error(), 0);
        INPUT.set(vec![0; row.len() * 2]);
        bench_batch2(2);
        assert_eq!(bench_error(), 0);
        INPUT.with_borrow(|bytes| assert_eq!(*bytes, row.repeat(2)));
        let mut wrong = row.repeat(2);
        // Only the sign bit of the expected f32 differs.
        wrong[row.len() + 15] = 0;
        INPUT.set(wrong);
        bench_bind2(true);
        bench_batch2(1);
        assert!(bench_error() > 0);
        assert!(!bench_select(0));
        bench_batch2(1);
    }

    #[test]
    fn fixed_binding_and_batch_errors_end_the_run() {
        let ty = "(param i32)";
        assert!(!binding(ty, "(param f32)", ""));
        assert!(binding(ty, ty, ""));
        INPUT.set(vec![0; 4]);
        bench_bind2(true);
        INPUT.set(vec![]);
        bench_batch2(2);
        assert_eq!(bench_error(), 0);
        bench_batch2(0);
        assert!(bench_error() > 0);
        assert!(binding(ty, ty, "unreachable"));
        INPUT.set(vec![0; 4]);
        bench_bind2(false);
        bench_batch2(1);
        assert!(bench_error() > 0);
        assert!(binding(ty, ty, ""));
        bench_batch2(1);
        assert!(bench_error() > 0);
        for size in [3, 5] {
            assert!(binding(ty, ty, ""));
            INPUT.set(vec![0; size]);
            bench_bind2(false);
            assert!(bench_error() > 0);
        }
        let reference = "(param funcref)";
        assert!(binding(reference, reference, ""));
        bench_bind2(false);
        assert!(bench_error() > 0);
        assert_eq!(open("local.get 0", 1), 0);
        assert!(bench_select(0));
        bench_bind2(false);
        assert!(bench_error() > 0);
    }
}
