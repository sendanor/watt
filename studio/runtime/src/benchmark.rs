//! Each Studio measurement creates its own interpreter. Only the typed
//! dispatch slot is exposed to the bundled WATT driver. A trap invalidates
//! the whole run, including subsequent calls in the same batch.
use super::*;

#[derive(serde::Deserialize)]
struct Case {
    name: String,
}

struct Workload {
    store: Store<wasmi::StoreLimits>,
    calls: Vec<wasmi::TypedFunc<i32, i32>>,
    selected: usize,
}

thread_local! {
    static RUN: RefCell<Option<Workload>> = const { RefCell::new(None) };
}

fn load(bytes: &[u8], size: usize) -> Result<(Workload, String), Box<dyn std::error::Error>> {
    let (binary, harness) = bytes.split_at(size);
    let mut config = Config::default();
    config.consume_fuel(true);
    let engine = Engine::new(&config);
    let module = Module::new(&engine, binary)?;
    let suite = Module::new(&engine, harness)?;
    let metadata = suite
        .custom_sections()
        .find(|s| s.name() == "watt.bench.v1")
        .ok_or("Missing benchmark metadata")?;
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
        calls.push(instance.get_typed_func::<i32, i32>(&store, &format!("bench_{}", case.name))?);
    }
    Ok((
        Workload {
            store,
            calls,
            selected: usize::MAX,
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
        work.selected = index;
        index < work.calls.len()
    })
}

#[no_mangle]
pub extern "C" fn bench_call(input: i32) -> i32 {
    RUN.with_borrow_mut(|run| {
        let Some(work) = run else { return 0 };
        let Some(call) = work.calls.get(work.selected) else {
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
}
