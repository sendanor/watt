//! Run untrusted WATT output on hosts that cannot instantiate dynamic Wasm.
//! The Worker creates a new interpreter instance per request. No host imports.
mod candidate;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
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

// Accept the canonical integer-suite metadata written by both compilers.
// Never silently drop requirements that this interpreter cannot enforce.
fn minimum(module: &Module) -> Result<Option<u8>, &'static str> {
    let mut sections = module
        .custom_sections()
        .filter(|section| section.name() == "watt.tests.v1");
    let Some(section) = sections.next() else {
        return Ok(None);
    };
    if sections.next().is_some() {
        return Err("Duplicate suite metadata");
    }
    let raw = std::str::from_utf8(section.data()).map_err(|_| "Invalid suite metadata")?;
    let value = raw
        .strip_prefix(r#"{"effects":{},"traps":{},"samples":{},"minimum":"#)
        .and_then(|v| v.strip_suffix('}'))
        .ok_or("Unsupported suite metadata")?;
    if value == "null" {
        return Ok(None);
    }
    let n = value
        .parse::<u8>()
        .map_err(|_| "Invalid coverage minimum")?;
    if n > 100 || value != n.to_string() {
        return Err("Invalid coverage minimum");
    }
    Ok(Some(n))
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
        let required = if let Some(tests) = &suite {
            minimum(tests)?.max(minimum(&module)?)
        } else {
            None
        };
        if !coverage && required.is_some() {
            return Ok(None);
        }
        let mut hits = BTreeMap::new();
        let actual = run(
            &engine,
            &module,
            suite.as_ref(),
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
        let measured = run(&engine, &copy, suite.as_ref(), "", &mut hits)?;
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

fn run(
    engine: &Engine,
    module: &Module,
    suite: Option<&Module>,
    command: &str,
    hits: &mut BTreeMap<u32, (String, bool)>,
) -> Result<String, Box<dyn std::error::Error>> {
    // Reuse compiled code only. A case must never inherit globals, memory,
    // tables or suite state. Keep one fuel budget across all cases.
    let fresh = |fuel| -> Result<_, Box<dyn std::error::Error>> {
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
    };
    let mut fuel = 2_000_000;
    if let Some(tests) = suite {
        let mut lines = vec![];
        for export in tests.exports() {
            let name = export.name();
            if lines.len() >= 1024 || name.len() > 512 || !name.starts_with("test_") {
                return Err("Invalid test suite export or limit exceeded".into());
            }
            let (mut store, instance, mut linker) = fresh(fuel)?;
            linker.instance(&mut store, "target", instance)?;
            let linked = linker
                .instantiate(&mut store, tests)?
                .ensure_no_start(&mut store)?;
            let check = linked.get_typed_func::<(), i32>(&store, name)?;
            let verdict = match check.call(&mut store, ())? {
                1 => "PASS",
                0 => "FAIL",
                _ => return Err("Invalid test result".into()),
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
    let (mut store, instance, _) = fresh(fuel)?;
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
