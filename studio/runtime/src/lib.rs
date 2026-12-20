//! Run untrusted WATT output on hosts that cannot instantiate dynamic Wasm.
//! The Worker creates a new interpreter instance per request. No host imports.
mod candidate;
use std::cell::RefCell;
use wasmi::{Config, Engine, Linker, Module, Store, StoreLimitsBuilder, Val};

thread_local! {
    static INPUT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    static OUTPUT: RefCell<String> = const { RefCell::new(String::new()) };
}

// The host fills this allocation with production Wasm, optional test Wasm,
// then a UTF-8 call. No resizing between returning the pointer and execute.
#[no_mangle]
pub extern "C" fn prepare(size: usize) -> *mut u8 {
    assert!(size <= 1024 * 1024);
    INPUT.with_borrow_mut(|data| {
        data.resize(size, 0);
        data.as_mut_ptr()
    })
}

#[no_mangle]
pub extern "C" fn execute(module: usize, tests: usize) -> usize {
    let result = INPUT.with_borrow(|bytes| {
        let (source, rest) = bytes.split_at(module);
        let (suite, command) = rest.split_at(tests);
        run(
            source,
            suite,
            std::str::from_utf8(command).unwrap_or_default(),
        )
    });
    OUTPUT.with_borrow_mut(|out| {
        *out = result.unwrap_or_else(|e| format!("Error: {e}"));
        out.len()
    })
}

#[no_mangle]
pub extern "C" fn output() -> *const u8 {
    OUTPUT.with_borrow(|out| out.as_ptr())
}

fn run(source: &[u8], suite: &[u8], command: &str) -> Result<String, Box<dyn std::error::Error>> {
    let mut config = Config::default();
    config.consume_fuel(true);
    let engine = Engine::new(&config);
    let module = Module::new(&engine, source)?;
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
        let mut store = Store::new(&engine, limits);
        store.limiter(|limits| limits);
        store.set_fuel(fuel)?;
        let linker = Linker::new(&engine);
        let instance = linker
            .instantiate(&mut store, &module)?
            .ensure_no_start(&mut store)?;
        Ok((store, instance, linker))
    };
    let mut fuel = 2_000_000;
    if !suite.is_empty() {
        let tests = Module::new(&engine, suite)?;
        let mut lines = vec![];
        for export in tests.exports() {
            let name = export.name();
            if lines.len() >= 1024 || name.len() > 512 || !name.starts_with("test_") {
                return Err("Invalid test suite export or limit exceeded".into());
            }
            let (mut store, instance, mut linker) = fresh(fuel)?;
            linker.instance(&mut store, "target", instance)?;
            let linked = linker
                .instantiate(&mut store, &tests)?
                .ensure_no_start(&mut store)?;
            let check = linked.get_typed_func::<(), i32>(&store, name)?;
            let verdict = if check.call(&mut store, ())? == 1 {
                "PASS"
            } else {
                "FAIL"
            };
            fuel = store.get_fuel()?;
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
