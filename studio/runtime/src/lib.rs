//! Run untrusted WATT output on hosts that cannot instantiate dynamic Wasm.
//! The Worker creates a new interpreter instance per request. No host imports.
mod benchmark;
mod candidate;
use serde::de::{Error as _, IgnoredAny, MapAccess, Visitor};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use wasmi::core::TrapCode;
use wasmi::{Config, Engine, Linker, Module, Store, StoreLimitsBuilder, Val};

thread_local! {
    static INPUT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    static OUTPUT: RefCell<String> = const { RefCell::new(String::new()) };
}

// The host fills this allocation with production Wasm, optional test Wasm,
// then a UTF-8 call or a measured copy. No resizing between returning the pointer and execute.
#[no_mangle]
pub extern "C" fn prepare(size: usize) -> *mut u8 {
    assert!(size <= 1024 * 1024);
    INPUT.with_borrow_mut(|data| {
        data.resize(size, 0);
        data.as_mut_ptr()
    })
}

// A suite may request named Wasm traps. Resource limits, host errors and
// traps during instantiation must never count as a successful test.
#[derive(Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    effects: BTreeMap<String, IgnoredAny>,
    samples: BTreeMap<String, IgnoredAny>,
    #[serde(deserialize_with = "read_traps")]
    traps: BTreeMap<String, TrapCode>,
    minimum: Option<u8>,
}

// Reject duplicate keys before a JSON map can overwrite an expectation.
fn read_traps<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> Result<BTreeMap<String, TrapCode>, D::Error> {
    struct Traps;
    impl<'de> Visitor<'de> for Traps {
        type Value = BTreeMap<String, TrapCode>;

        fn expecting(&self, fmt: &mut std::fmt::Formatter) -> std::fmt::Result {
            fmt.write_str("a test export to trap name map")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut traps = BTreeMap::new();
            while let Some((name, value)) = map.next_entry::<String, String>()? {
                let trap = match value.as_str() {
                    "integer-divide-by-zero" => TrapCode::IntegerDivisionByZero,
                    "integer-overflow" => TrapCode::IntegerOverflow,
                    "invalid-conversion" => TrapCode::BadConversionToInteger,
                    "out-of-bounds" => TrapCode::MemoryOutOfBounds,
                    "unreachable" => TrapCode::UnreachableCodeReached,
                    _ => return Err(A::Error::custom("Unsupported expected trap")),
                };
                if name.len() > 512 || traps.len() >= 1024 || traps.insert(name, trap).is_some() {
                    return Err(A::Error::custom("Invalid trap map"));
                }
            }
            Ok(traps)
        }
    }
    input.deserialize_map(Traps)
}

// Only the suite sets expectations. An independent target can raise the
// coverage minimum, but cannot turn a failing call into a passing trap.
fn policy(module: &Module, suite: bool) -> Result<Policy, Box<dyn std::error::Error>> {
    let mut sections = module
        .custom_sections()
        .filter(|section| section.name() == "watt.tests.v1");
    let Some(section) = sections.next() else {
        return Ok(Policy::default());
    };
    if sections.next().is_some() {
        return Err("Duplicate suite metadata".into());
    }
    let policy: Policy = serde_json::from_slice(section.data())?;
    if !policy.effects.is_empty() || !policy.samples.is_empty() || policy.minimum > Some(100) {
        return Err("Unsupported suite metadata".into());
    }
    for name in policy.traps.keys() {
        if !suite || module.get_export(name).is_none() {
            return Err("Unknown trap test".into());
        }
    }
    Ok(policy)
}

// The -1 status asks the host for an instrumented build before any case runs.
// Only the interpreter can return this status. Guest output is never a request.
#[no_mangle]
pub extern "C" fn execute(module: usize, tests: usize, coverage: bool) -> usize {
    let result = INPUT.with_borrow(|bytes| -> Result<_, Box<dyn std::error::Error>> {
        let (source, rest) = bytes.split_at(module);
        let (suite, command) = rest.split_at(tests);
        let mut config = Config::default();
        config.consume_fuel(true);
        let engine = Engine::new(&config);
        let module = Module::new(&engine, source)?;
        let suite = if suite.is_empty() {
            None
        } else {
            Some(Module::new(&engine, suite)?)
        };
        let mut rules = Policy::default();
        if let Some(tests) = &suite {
            rules = policy(tests, true)?;
            rules.minimum = rules.minimum.max(policy(&module, false)?.minimum);
        }
        let required = rules.minimum;
        if !coverage && required.is_some() {
            return Ok(None);
        }
        let mut hits = BTreeMap::new();
        let actual = run(
            &engine,
            &module,
            suite.as_ref(),
            &rules,
            std::str::from_utf8(command).unwrap_or_default(),
            &mut hits,
        )?;
        if !coverage {
            return Ok(Some(actual));
        }
        let copy = Module::new(&engine, command)?;
        // Ignore lookalike exports already present in the production module.
        let used: BTreeSet<_> = module
            .exports()
            .filter_map(|e| {
                let (suffix, _) = e.name().strip_prefix("__watt")?.split_once('_')?;
                suffix.bytes().all(|c| c == b'x').then_some(suffix.len())
            })
            .collect();
        let mut suffix = 0;
        while used.contains(&suffix) {
            suffix += 1;
        }
        let prefix = format!("__watt{}_coverage_", "x".repeat(suffix));
        for export in copy.exports() {
            if let Some(line) = export.name().strip_prefix(&prefix) {
                let n = line.parse::<u32>()?;
                if n == 0 || n.to_string() != line || hits.len() >= 16384 {
                    return Err("Invalid coverage probe".into());
                }
                hits.insert(n, (export.name().to_owned(), false));
            }
        }
        if suite.is_none() || hits.is_empty() {
            return Err("Missing coverage probes or suite".into());
        }
        let measured = run(&engine, &copy, suite.as_ref(), &rules, "", &mut hits)?;
        if measured != actual {
            return Err("Instrumented results differ".into());
        }
        let total = hits.len();
        let missing: Vec<_> = hits
            .into_iter()
            .filter_map(|(line, (_, hit))| (!hit).then_some(line))
            .collect();
        let covered = total - missing.len();
        let verdict = if covered * 100 >= total * usize::from(required.unwrap_or(0)) {
            "PASS"
        } else {
            "FAIL"
        };
        Ok(Some(format!(
            "{verdict} coverage {covered}/{total} lines, missing {missing:?}\n{actual}"
        )))
    });
    OUTPUT.with_borrow_mut(|out| {
        *out = match result {
            Ok(Some(text)) => text,
            Ok(None) => return usize::MAX,
            Err(e) => format!("Error: {e}"),
        };
        out.len()
    })
}

#[no_mangle]
pub extern "C" fn output() -> *const u8 {
    OUTPUT.with_borrow(|out| out.as_ptr())
}

type Session = (
    Store<wasmi::StoreLimits>,
    wasmi::Instance,
    Linker<wasmi::StoreLimits>,
);

fn fresh(
    engine: &Engine,
    module: &Module,
    fuel: u64,
) -> Result<Session, Box<dyn std::error::Error>> {
    let limits = StoreLimitsBuilder::new()
        .memory_size(8 << 20)
        .table_elements(4096)
        .instances(2)
        .memories(2)
        .tables(2)
        .build();
    let mut store = Store::new(engine, limits);
    store.limiter(|limits| limits);
    store.set_fuel(fuel)?;
    let linker = Linker::new(engine);
    let instance = linker
        .instantiate(&mut store, module)?
        .ensure_no_start(&mut store)?;
    Ok((store, instance, linker))
}

// Keep preparation and counter extraction outside the timed interval.
// The private session is single-use, including on traps and invalid loads.
struct Profile {
    store: Store<wasmi::StoreLimits>,
    instance: wasmi::Instance,
    module: Module,
    call: wasmi::TypedFunc<(), i32>,
    prefix: usize,
    iterations: u32,
    results: Vec<i32>,
}

thread_local! {
    static PROFILE: RefCell<Option<Profile>> = const { RefCell::new(None) };
}

fn profile_error(error: impl std::fmt::Display) -> usize {
    OUTPUT.with_borrow_mut(|out| {
        *out = serde_json::json!({"error":error.to_string()}).to_string();
        out.len()
    })
}

// Input is a closed module followed by the UTF-8 export name. A zero
// prefix length runs the original without interpreting any user exports
// as counters. Each call creates a private instance with one shared budget.
#[no_mangle]
pub extern "C" fn profile(size: usize, iterations: u32, prefix: usize) -> usize {
    PROFILE.take();
    let result = INPUT.with_borrow(|bytes| -> Result<_, Box<dyn std::error::Error>> {
        if size > bytes.len()
            || !(1..=100).contains(&iterations)
            || !(prefix == 0 || (6..=16384).contains(&prefix))
        {
            return Err("Invalid profile request".into());
        }
        let (binary, name) = bytes.split_at(size);
        let mut config = Config::default();
        config.consume_fuel(true);
        let engine = Engine::new(&config);
        let module = Module::new(&engine, binary)?;
        let (store, instance, _) = fresh(&engine, &module, 2_000_000)?;
        let call = instance.get_typed_func::<(), i32>(&store, std::str::from_utf8(name)?)?;
        Ok(Profile {
            store,
            instance,
            module,
            call,
            prefix,
            iterations,
            results: Vec::with_capacity(iterations as usize),
        })
    });
    match result {
        Err(error) => profile_error(error),
        Ok(session) => {
            PROFILE.set(Some(session));
            0
        }
    }
}

#[no_mangle]
pub extern "C" fn profile_run() -> usize {
    let Some(mut session) = PROFILE.take() else {
        return profile_error("Missing profile");
    };
    if !session.results.is_empty() {
        return profile_error("Profile already executed");
    }
    for _ in 0..session.iterations {
        match session.call.call(&mut session.store, ()) {
            Ok(value) => session.results.push(value),
            Err(error) => return profile_error(error),
        }
    }
    PROFILE.set(Some(session));
    0
}

#[no_mangle]
pub extern "C" fn profile_finish() -> usize {
    use serde_json::json;
    let result = (|| -> Result<_, Box<dyn std::error::Error>> {
        let Profile {
            store,
            module,
            instance,
            results,
            prefix,
            ..
        } = PROFILE.take().ok_or("Missing profile")?;
        if results.is_empty() {
            return Err("Profile was not executed".into());
        }
        let mut counters = std::collections::BTreeMap::new();
        if prefix != 0 {
            let namespace = format!("__watt{}_", "x".repeat(prefix - 6));
            for export in module.exports() {
                if let Some(key) = export.name().strip_prefix(&namespace) {
                    let global = instance
                        .get_global(&store, export.name())
                        .ok_or("Expected profile global")?;
                    let count = global.get(&store).i64().ok_or("Expected i64 counter")?;
                    counters.insert(key, count);
                }
            }
        }
        Ok(json!({"results":results,"counters":counters}))
    })();
    OUTPUT.with_borrow_mut(|out| {
        *out = result
            .unwrap_or_else(|e| json!({"error":e.to_string()}))
            .to_string();
        out.len()
    })
}

#[test]
fn isolated_profiles() {
    let run_profile = |body: &str, n, prefix| {
        let binary = wat::parse_str(format!("(module {body})")).unwrap();
        INPUT.with_borrow_mut(|bytes| {
            bytes.clone_from(&binary);
            bytes.extend_from_slice(b"main");
        });
        if profile(binary.len(), n, prefix) == 0 && profile_run() == 0 {
            profile_finish();
        }
        OUTPUT.with_borrow(|out| serde_json::from_str::<serde_json::Value>(out).unwrap())
    };
    let body = r#"(global $g (export "__watt_hits_9") (mut i64) (i64.const 0))
        (func (export "main") (result i32)
          global.get $g i64.const 1 i64.add global.set $g global.get $g i32.wrap_i64)"#;
    assert_eq!(
        run_profile(body, 2, 6),
        serde_json::json!({"results":[1,2],"counters":{"hits_9":2}})
    );
    assert_eq!(
        run_profile(body, 1, 0),
        serde_json::json!({"results":[1],"counters":{}})
    );
    assert_ne!(profile_run(), 0);
    assert_ne!(profile_finish(), 0);
    let size = INPUT.with_borrow(|bytes| bytes.len() - 4);
    assert_eq!(profile(size, 1, 0), 0);
    assert_ne!(profile_finish(), 0);
    assert_eq!(profile(size, 1, 0), 0);
    assert_eq!(profile_run(), 0);
    assert_ne!(profile_run(), 0);
    assert_ne!(profile_finish(), 0);
    for (source, n, prefix) in [
        (body, 101, 0),
        (body, 1, 1),
        (
            "(func (export \"main\") (result i32) (loop br 0) unreachable)",
            1,
            0,
        ),
        ("(import \"env\" \"read\" (func))", 1, 0),
        ("(func $f) (start $f)", 1, 0),
    ] {
        assert!(run_profile(source, n, prefix)["error"].is_string());
    }
}

// The REPL receives a validated module, never a path or a disk handle.
// Keep numeric JSON in Rust to avoid rounding i64 values in JavaScript.
#[no_mangle]
pub extern "C" fn evaluate(check: bool) -> usize {
    use serde_json::json;
    let result = INPUT.with_borrow(|bytes| -> Result<_, Box<dyn std::error::Error>> {
        let mut config = Config::default();
        config.consume_fuel(true);
        let engine = Engine::new(&config);
        let module = Module::new(&engine, bytes.as_slice())?;
        let (mut store, instance, _) = fresh(&engine, &module, 1_000_000)?;
        let main = instance.get_func(&store, "main").ok_or("Missing main")?;
        let signature = main.ty(&store);
        use wasmi::core::ValType;
        let ty = match (signature.params(), signature.results()) {
            ([], [ValType::I32]) => "i32",
            ([], [ValType::I64]) => "i64",
            ([], [ValType::F32]) => "f32",
            ([], [ValType::F64]) => "f64",
            _ => return Err("Expected one numeric result".into()),
        };
        if check {
            return Ok(json!({"kind":"type","type":ty}));
        }
        let mut values = [Val::I32(0)];
        if let Err(e) = main.call(&mut store, &[], &mut values) {
            let kind = if e.as_trap_code() == Some(TrapCode::OutOfFuel) {
                "budget"
            } else {
                "trap"
            };
            return Ok(json!({"kind":kind,"message":e.to_string()}));
        }
        let float = |n: f64| {
            if n.is_nan() {
                json!("nan")
            } else if n.is_infinite() {
                json!(n.to_string())
            } else {
                json!(n)
            }
        };
        let value = match &values[0] {
            Val::I32(n) => json!(n),
            Val::I64(n) => json!(n),
            Val::F32(n) => float(f32::from(*n).into()),
            v => float(f64::from(v.f64().ok_or("Expected f64")?)),
        };
        Ok(json!({"kind":"value","type":ty,"value":value}))
    });
    OUTPUT.with_borrow_mut(|out| {
        *out = result
            .unwrap_or_else(|e| json!({"kind":"diagnostic","message":e.to_string()}))
            .to_string();
        out.len()
    })
}

fn run(
    engine: &Engine,
    module: &Module,
    suite: Option<&Module>,
    rules: &Policy,
    command: &str,
    hits: &mut BTreeMap<u32, (String, bool)>,
) -> Result<String, Box<dyn std::error::Error>> {
    // Reuse compiled code only. A case must never inherit globals, memory,
    // tables or suite state. Keep one fuel budget across all cases.
    let mut fuel = 2_000_000;
    if let Some(tests) = suite {
        let mut lines = vec![];
        for export in tests.exports() {
            let name = export.name();
            if lines.len() >= 1024 || name.len() > 512 || !name.starts_with("test_") {
                return Err("Invalid test suite export or limit exceeded".into());
            }
            let (mut store, instance, mut linker) = fresh(engine, module, fuel)?;
            linker.instance(&mut store, "target", instance)?;
            let linked = linker
                .instantiate(&mut store, tests)?
                .ensure_no_start(&mut store)?;
            let check = linked.get_typed_func::<(), i32>(&store, name)?;
            let result = check.call(&mut store, ());
            let verdict = match (rules.traps.get(name), result) {
                (Some(expected), Err(e)) if e.as_trap_code() == Some(*expected) => "PASS",
                (Some(_), Ok(_)) | (None, Ok(0)) => "FAIL",
                (None, Ok(1)) => "PASS",
                (None, Ok(_)) => return Err("Invalid test result".into()),
                (_, Err(e)) => return Err(format!("Unexpected trap in {name}: {e}").into()),
            };
            // Host-side global reads also consume the bounded case budget.
            fuel = store
                .get_fuel()?
                .checked_sub(hits.len() as u64)
                .ok_or("Coverage limit exceeded")?;
            for (name, hit) in hits.values_mut() {
                let flag = instance
                    .get_global(&store, name)
                    .ok_or("Missing line probe")?;
                match flag.get(&store) {
                    Val::I32(1) => *hit = true,
                    Val::I32(0) => (),
                    _ => return Err("Invalid line probe".into()),
                }
            }
            lines.push(format!("{verdict} {name}"));
        }
        if lines.is_empty() {
            return Err("No tests found".into());
        }
        return Ok(lines.join("\n"));
    }
    let (mut store, instance, _) = fresh(engine, module, fuel)?;
    let mut words = command.split_whitespace();
    let name = words.next().ok_or("Missing export")?;
    let function = instance
        .get_func(&store, name)
        .ok_or("Function not exported")?;
    let signature = function.ty(&store);
    let mut args = vec![];
    for ty in signature.params() {
        let word = words.next().ok_or("Missing argument")?;
        args.push(match Val::default(*ty) {
            Val::I32(_) => Val::I32(word.parse()?),
            Val::I64(_) => Val::I64(word.parse()?),
            Val::F32(_) => Val::F32(word.parse::<f32>()?.into()),
            Val::F64(_) => Val::F64(word.parse::<f64>()?.into()),
            _ => return Err("Expected scalar arguments".into()),
        });
    }
    if words.next().is_some() {
        return Err("Too many arguments".into());
    }
    let mut results: Vec<_> = signature
        .results()
        .iter()
        .copied()
        .map(Val::default)
        .collect();
    function.call(&mut store, &args, &mut results)?;
    let mut values = vec![];
    for value in results {
        values.push(match value {
            Val::I32(n) => n.to_string(),
            Val::I64(n) => n.to_string(),
            Val::F32(n) => f32::from(n).to_string(),
            Val::F64(n) => f64::from(n).to_string(),
            _ => return Err("Expected scalar results".into()),
        });
    }
    Ok(if values.is_empty() {
        "OK".into()
    } else {
        values.join(" ")
    })
}

#[cfg(test)]
mod tests;
