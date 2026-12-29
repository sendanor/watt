//! Run untrusted WATT output on hosts that cannot instantiate dynamic Wasm.
//! The Worker creates a new interpreter instance per request. No host imports.
mod benchmark;
mod candidate;
mod editor;
use serde::de::{Error as _, IgnoredAny, MapAccess, Visitor};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use wasmi::core::TrapCode;
use wasmi::{Config, Engine, Linker, Module, Store, StoreLimitsBuilder, Val};

// The wasmi simd feature enables both instruction sets by default.
// Keep module validation identical for execution, tools and measurements.
fn interpreter() -> Engine {
    let mut config = Config::default();
    config
        .consume_fuel(true)
        .wasm_simd(true)
        .wasm_relaxed_simd(false)
        // Keep the documented raw interpreter capability explicit. Source
        // compilation and native operator profile selection are separate.
        .wasm_memory64(true);
    Engine::new(&config)
}

#[no_mangle]
pub extern "C" fn set_test_cases(limit: usize) {
    assert!((1..=u32::MAX as usize).contains(&limit));
    TEST_CASES.set(limit);
}

// Only the trusted host initializes this export on a fresh outer runtime.
// An interpreted program has no access to the outer runtime's exports.
// A live program store owns its own copy and cannot increase its grant.
#[no_mangle]
pub extern "C" fn set_program_memory_bytes(limit: u32) {
    assert!(limit > 0);
    PROGRAM_MEMORY_BYTES.set(limit as usize);
}

#[no_mangle]
pub extern "C" fn set_lint_limit(limit: u32) {
    assert!(limit > 0);
    LINT_LIMIT.set(limit);
}

thread_local! {
    static LINT_LIMIT: std::cell::Cell<u32> = const { std::cell::Cell::new(100) };
    static TEST_CASES: std::cell::Cell<usize> = const { std::cell::Cell::new(1024) };
    static PROGRAM_MEMORY_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(8 << 20) };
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

#[derive(Clone, Copy, PartialEq)]
enum PolicyRole {
    Suite,
    CompilerTarget,
    SavedTarget,
}

// Only an explicit test suite can set expectations. Check its ABI before
// interpreting any data in a user-supplied custom section.
fn suite_interface(module: &Module) -> bool {
    use wasmi::core::ValType;
    module
        .imports()
        .all(|import| import.module() == "target" && import.ty().func().is_some())
        && module.exports().next().is_some()
        && module.exports().all(|export| {
            export.name().starts_with("test_")
                && export.name().len() <= 512
                && export
                    .ty()
                    .func()
                    .is_some_and(|ty| ty.params().is_empty() && ty.results() == [ValType::I32])
        })
}

fn policy(module: &Module, role: PolicyRole) -> Result<Policy, Box<dyn std::error::Error>> {
    let mut sections = module
        .custom_sections()
        .filter(|section| section.name() == "watt.tests.v1");
    let Some(section) = sections.next() else {
        return Ok(Policy::default());
    };
    if role == PolicyRole::SavedTarget {
        return Err(
            "Ambiguous watt.tests.v1 in target, required coverage unavailable: provide source"
                .into(),
        );
    }
    if sections.next().is_some() {
        return Err("Duplicate suite metadata (watt.tests.v1)".into());
    }
    if role == PolicyRole::Suite && !suite_interface(module) {
        return Err("Ambiguous watt.tests.v1: expected a test suite interface".into());
    }
    if section.data().iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
        return Err("Invalid watt.tests.v1 policy object".into());
    }
    let policy: Policy = serde_json::from_slice(section.data())?;
    if !policy.effects.is_empty() || !policy.samples.is_empty() || policy.minimum > Some(100) {
        return Err("Unsupported suite metadata".into());
    }
    if role == PolicyRole::CompilerTarget && (policy.minimum.is_none() || !policy.traps.is_empty())
    {
        return Err("Ambiguous watt.tests.v1: expected only a target coverage minimum".into());
    }
    for name in policy.traps.keys() {
        if module.get_export(name).is_none() {
            return Err("Unknown trap test".into());
        }
    }
    Ok(policy)
}

// The final i32 of execute selects the input after the module and suite:
// 0 for a text call or ordinary suite, 1 for a coverage module, 2 for
// the shell's NUL-separated scalar arguments (including the export).
const COVERAGE: u32 = 1;
const SHELL_ARGS: u32 = 2;
// Only the Worker can identify the object returned by a temporary target
// build. The bit is independent of whether probes have been requested.
const COMPILER_TARGET: u32 = 4;
// In a trusted paired extraction the suite carries the whole minimum.
// The implementation is production Wasm and all its sections are user data.
const SOURCE_PAIR: u32 = 8;

// The -1 status asks the host for an instrumented build before any case runs.
// Only the interpreter can return this status. Guest output is never a request.
#[no_mangle]
pub extern "C" fn execute(module: usize, tests: usize, mode: u32) -> usize {
    let target_role = if mode == COMPILER_TARGET || mode == (COMPILER_TARGET | COVERAGE) {
        PolicyRole::CompilerTarget
    } else {
        PolicyRole::SavedTarget
    };
    let paired = mode == SOURCE_PAIR || mode == (SOURCE_PAIR | COVERAGE);
    let mode = mode & !(COMPILER_TARGET | SOURCE_PAIR);
    let coverage = mode == COVERAGE;
    let result = INPUT.with_borrow(|bytes| -> Result<_, Box<dyn std::error::Error>> {
        let (source, rest) = bytes.split_at(module);
        let (suite_bytes, command) = rest.split_at(tests);
        let engine = interpreter();
        let module = interpreted_module(&engine, source)?;
        let suite = if suite_bytes.is_empty() {
            None
        } else {
            Some(interpreted_module(&engine, suite_bytes)?)
        };
        let mut rules = Policy::default();
        if let Some(tests) = &suite {
            rules = policy(tests, PolicyRole::Suite)?;
            if !paired {
                rules.minimum = rules.minimum.max(policy(&module, target_role)?.minimum);
            }
        }
        let required = rules.minimum;
        if !coverage && required.is_some() {
            return Ok(None);
        }
        let suite = suite
            .as_ref()
            .map(|module| TestSuite::new(module, suite_bytes))
            .transpose()?;
        let mut hits = BTreeMap::new();
        let words: Vec<_> = if suite.is_some() {
            Vec::new()
        } else {
            let text = std::str::from_utf8(command)?;
            if mode == SHELL_ARGS {
                text.split('\0').collect()
            } else {
                text.split_whitespace().collect()
            }
        };
        let actual = run(&engine, &module, suite.as_ref(), &rules, &words, &mut hits)?;
        if !coverage {
            return Ok(Some(actual));
        }
        let copy = interpreted_module(&engine, command)?;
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
        let measured = run(&engine, &copy, suite.as_ref(), &rules, &[], &mut hits)?;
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

mod program;
use program::ProgramLimits;

type Session = (Store<ProgramLimits>, wasmi::Instance, Linker<ProgramLimits>);

fn fresh(
    engine: &Engine,
    module: &Module,
    fuel: u64,
) -> Result<Session, Box<dyn std::error::Error>> {
    instantiate(engine, module, fuel, false)
}

// A resumable host error transfers a full batch back to the Worker.
fn record_event(event: i32) -> Result<(), wasmi::Error> {
    EVENTS.with_borrow_mut(|events| {
        events.push(event);
        if events.len() == 64 {
            return Err(wasmi::Error::new("Trace batch"));
        }
        Ok(())
    })
}

// Only the private trace copy gets a write-only event sink. The production
// instance must have already passed the closed-module check.
fn instantiate(
    engine: &Engine,
    module: &Module,
    fuel: u64,
    trace: bool,
) -> Result<Session, Box<dyn std::error::Error>> {
    // TODO WATT-070 Complete the independent staged-host and resource cost audit.
    // All fresh program, suite and measurement stores take the same host
    // grant. Private tools and editor stores retain their independent limits.
    let limits = ProgramLimits::new(PROGRAM_MEMORY_BYTES.get());
    let mut store = Store::new(engine, limits);
    store.limiter(|limits| limits);
    store.set_fuel(fuel)?;
    let mut linker = Linker::new(engine);
    if trace {
        linker.func_wrap("watt", "tick", record_event)?;
    }
    let instance = linker
        .instantiate(&mut store, module)
        .map_err(link_diagnostic)?
        .ensure_no_start(&mut store)?;
    Ok((store, instance, linker))
}

// Keep preparation and counter extraction outside the timed interval.
// The private session is single-use, including on traps and invalid loads.
mod profile_values;

enum ProfileCalls {
    Scalar {
        call: wasmi::TypedFunc<(), i32>,
        paused: Option<wasmi::TypedResumableCallHostTrap<i32>>,
        results: Vec<i32>,
    },
    Numeric(profile_values::Series),
}

struct Profile {
    store: Store<ProgramLimits>,
    instance: wasmi::Instance,
    module: Module,
    calls: ProfileCalls,
    prefix: usize,
    iterations: usize,
}

impl Profile {
    fn finished(&self) -> usize {
        match &self.calls {
            ProfileCalls::Scalar { results, .. } => results.len(),
            ProfileCalls::Numeric(series) => series.finished(),
        }
    }

    // Only the private tick import can yield a resumable host error. Never
    // refill fuel across iterations or a pause, or resume a guest trap.
    fn run(&mut self) -> Result<bool, Box<dyn std::error::Error>> {
        use wasmi::TypedResumableCall;
        let trace = self.prefix == 2;
        if trace {
            EVENTS.with_borrow_mut(Vec::clear);
        }
        let (call, paused, results) = match &mut self.calls {
            ProfileCalls::Scalar {
                call,
                paused,
                results,
            } => (call, paused, results),
            ProfileCalls::Numeric(series) => return series.run(&mut self.store, trace),
        };
        // Preserve the typed invocation and integer report for () -> i32.
        if !trace {
            for _ in 0..self.iterations {
                results.push(call.call(&mut self.store, ())?);
            }
            return Ok(true);
        }
        while results.len() < self.iterations {
            let step = match paused.take() {
                Some(pause) => pause.resume(&mut self.store, &[]),
                None => call.call_resumable(&mut self.store, ()),
            }?;
            match step {
                TypedResumableCall::Finished(value) => results.push(value),
                TypedResumableCall::HostTrap(pause) => {
                    *paused = Some(pause);
                    return Ok(false);
                }
                TypedResumableCall::OutOfFuel(_) => return Err("Trace fuel exhausted".into()),
            }
        }
        Ok(true)
    }
}

thread_local! {
    static EVENTS: RefCell<Vec<i32>> = const { RefCell::new(Vec::new()) };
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
    prepare_profile(size, iterations, prefix, None)
}

// The Worker appends a nonempty JSON array of strings after the export name.
// All three fields share the input grant. Name lengths are UTF-8 bytes.
#[no_mangle]
pub extern "C" fn profile2(size: usize, iterations: u32, prefix: usize, name_size: usize) -> usize {
    prepare_profile(size, iterations, prefix, Some(name_size))
}

fn prepare_profile(size: usize, iterations: u32, prefix: usize, name_size: Option<usize>) -> usize {
    PROFILE.take();
    EVENTS.with_borrow_mut(Vec::clear);
    let result = INPUT.with_borrow(|bytes| -> Result<_, Box<dyn std::error::Error>> {
        if size > bytes.len()
            || !(1..=100).contains(&iterations)
            || !(prefix == 0 || prefix == 2 || (6..=16384).contains(&prefix))
        {
            return Err("Invalid profile request".into());
        }
        let (binary, request) = bytes.split_at(size);
        let (name, words) = if let Some(len) = name_size {
            let (name, json) = request
                .split_at_checked(len)
                .ok_or("Invalid profile name length")?;
            let words: Vec<String> = serde_json::from_slice(json)?;
            if words.is_empty() {
                return Err("Missing profile arguments".into());
            }
            (name, words)
        } else {
            (request, Vec::new())
        };
        let name = std::str::from_utf8(name)?;
        let engine = interpreter();
        let module = interpreted_module(&engine, binary)?;
        let Some(wasmi::ExternType::Func(ty)) = module.get_export(name) else {
            return Err("Missing profile export".into());
        };
        let args = profile_values::arguments(&ty, &words)?;
        let (store, instance, _) = instantiate(&engine, &module, 2_000_000, prefix == 2)?;
        let function = instance
            .get_func(&store, name)
            .ok_or("Missing profile export")?;
        let iterations = iterations as usize;
        let calls = if ty.params().is_empty() && ty.results() == [wasmi::core::ValType::I32] {
            ProfileCalls::Scalar {
                call: function.typed(&store)?,
                paused: None,
                results: Vec::with_capacity(iterations),
            }
        } else {
            ProfileCalls::Numeric(profile_values::Series::new(
                function,
                args,
                ty.results(),
                iterations,
            ))
        };
        Ok(Profile {
            store,
            instance,
            module,
            calls,
            prefix,
            iterations,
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

// The host copies this batch before resuming. No allocation or guest
// execution occurs between reading its length and accessing the pointer.
#[no_mangle]
pub extern "C" fn trace_length() -> usize {
    EVENTS.with_borrow(Vec::len)
}

#[no_mangle]
pub extern "C" fn trace_events() -> *const i32 {
    EVENTS.with_borrow(|events| events.as_ptr())
}

#[no_mangle]
pub extern "C" fn profile_run() -> usize {
    let Some(mut session) = PROFILE.take() else {
        return profile_error("Missing profile");
    };
    if session.finished() == session.iterations {
        return profile_error("Profile already executed");
    }
    match session.run() {
        Ok(done) => {
            PROFILE.set(Some(session));
            if done {
                0
            } else {
                usize::MAX
            }
        }
        Err(error) => profile_error(error),
    }
}

#[no_mangle]
pub extern "C" fn profile_finish() -> usize {
    use serde_json::json;
    let result = (|| -> Result<_, Box<dyn std::error::Error>> {
        let session = PROFILE.take().ok_or("Missing profile")?;
        if session.finished() != session.iterations {
            return Err("Profile was not executed".into());
        }
        let Profile {
            store,
            module,
            instance,
            calls,
            prefix,
            ..
        } = session;
        let mut counters = std::collections::BTreeMap::new();
        if prefix >= 6 {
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
        let mut report = match calls {
            ProfileCalls::Scalar { results, .. } => json!({"results":results}),
            ProfileCalls::Numeric(series) => series.report()?,
        };
        report["counters"] = json!(counters);
        Ok(report)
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
    let traced = r#"(import "watt" "tick" (func $t (param i32)))
        (func (export "main") (result i32) i32.const 5 call $t i32.const 42)"#;
    assert!(run_profile(traced, 1, 0)["error"].is_string());
    run_profile(traced, 100, 2);
    assert_eq!(trace_length(), 64);
    assert!(!trace_events().is_null());
    assert_eq!(profile_run(), 0);
    assert_eq!(trace_length(), 36);
    assert_ne!(profile_finish(), 0);
    assert!(OUTPUT.with_borrow(|s| s.contains("[42,42")));
    run_profile(traced, 100, 2);
    assert_ne!(profile_finish(), 0);
    assert_ne!(profile_run(), 0);
    for body in ["unreachable", "(loop br 0) unreachable"] {
        let source = format!("(func (export \"main\") (result i32) {body})");
        assert!(run_profile(&source, 1, 2)["error"].is_string());
    }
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
        let engine = interpreter();
        let module = interpreted_module(&engine, bytes)?;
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

struct TestSuite<'a> {
    module: &'a Module,
    exports: Vec<&'a str>,
}

impl<'a> TestSuite<'a> {
    fn new(module: &'a Module, bytes: &'a [u8]) -> Result<Self, Box<dyn std::error::Error>> {
        let count = module.exports().count();
        let limit = TEST_CASES.get();
        if count > limit {
            return Err(
                format!("Suite has {count} test cases, limit {limit} (WATT_TEST_CASES)").into(),
            );
        }
        // Wasmi's instance linker exposes every target export. The suite
        // ABI permits only functions, even when both modules agree on a
        // memory, table or global. Check once before running any case.
        for binding in module.imports() {
            if binding.module() == "target" && binding.ty().func().is_none() {
                let mut message = String::from("incompatible binding target.");
                append_single_line(&mut message, binding.name());
                return Err(message.into());
            }
        }
        let mut exports = Vec::with_capacity(count);
        // Wasmi validates the binary and indexes exports for name lookup.
        // Read their recorded order once for all test executions.
        for section in wasmparser::Parser::new(0).parse_all(bytes) {
            if let wasmparser::Payload::ExportSection(section) = section? {
                for export in section {
                    exports.push(export?.name);
                }
                break;
            }
        }
        Ok(Self { module, exports })
    }
}

fn append_single_line(line: &mut String, text: &str) {
    // The Worker reads verdicts at line starts. Render controls in
    // diagnostics and labels without changing the names used for lookup.
    for ch in text.chars() {
        if ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}') {
            line.extend(ch.escape_debug());
        } else {
            line.push(ch);
        }
    }
}

fn link_diagnostic(error: wasmi::Error) -> String {
    let mut line = String::new();
    append_single_line(&mut line, &error.to_string());
    line
}

fn run(
    engine: &Engine,
    module: &Module,
    suite: Option<&TestSuite<'_>>,
    rules: &Policy,
    command: &[&str],
    hits: &mut BTreeMap<u32, (String, bool)>,
) -> Result<String, Box<dyn std::error::Error>> {
    // Reuse compiled code only. A case must never inherit globals, memory,
    // tables or suite state. Keep one fuel budget across all cases.
    let mut fuel = 2_000_000;
    if let Some(tests) = suite {
        let mut lines = Vec::with_capacity(tests.exports.len());
        for &name in &tests.exports {
            if name.len() > 512 || !name.starts_with("test_") {
                return Err("Invalid test suite export or limit exceeded".into());
            }
            let (mut store, instance, mut linker) = fresh(engine, module, fuel)?;
            linker.instance(&mut store, "target", instance)?;
            let linked = linker
                .instantiate(&mut store, tests.module)
                .map_err(link_diagnostic)?
                .ensure_no_start(&mut store)?;
            let check = linked.get_typed_func::<(), i32>(&store, name)?;
            let result = check.call(&mut store, ());
            let verdict = match (rules.traps.get(name), result) {
                (Some(expected), Err(e)) if e.as_trap_code() == Some(*expected) => "PASS",
                (Some(_), Ok(_)) | (None, Ok(0)) => "FAIL",
                (None, Ok(1)) => "PASS",
                (None, Ok(_)) => return Err("Invalid test result".into()),
                (_, Err(e)) => {
                    let mut line = "Unexpected trap in ".to_owned();
                    append_single_line(&mut line, name);
                    return Err(format!("{line}: {e}").into());
                }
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
            let mut line = format!("{verdict} ");
            append_single_line(&mut line, name);
            lines.push(line);
        }
        if lines.is_empty() {
            return Err("No tests found".into());
        }
        return Ok(lines.join("\n"));
    }
    let (mut store, instance, _) = fresh(engine, module, fuel)?;
    let mut words = command.iter().copied();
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

// Wasmi 0.46.0 cannot execute typed function references. Distinguish a
// valid typed module from malformed input only on rejection. No fallback
// engine runs user code, and ordinary calls still validate just once.
fn interpreted_module(engine: &Engine, bytes: &[u8]) -> Result<Module, wasmi::Error> {
    use wasmparser::{Validator, WasmFeatures};

    Module::new(engine, bytes).map_err(|error| {
        let base = WasmFeatures::WASM2
            | WasmFeatures::MEMORY64
            | WasmFeatures::MULTI_MEMORY
            | WasmFeatures::EXTENDED_CONST
            | WasmFeatures::TAIL_CALL;
        if Validator::new_with_features(base | WasmFeatures::FUNCTION_REFERENCES)
            .validate_all(bytes)
            .is_ok()
            && Validator::new_with_features(base)
                .validate_all(bytes)
                .is_err()
        {
            return wasmi::Error::new(
                "WATT Studio's Wasmi 0.46.0 interpreter does not support typed function references",
            );
        }
        error
    })
}

#[cfg(test)]
mod tests;
