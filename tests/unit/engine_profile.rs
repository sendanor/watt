// Check raw bytes on the actual engines before a C0 rejection can mask
// an accidentally enabled proposal. Both callers own private engine factories.
fn check_engine_profile(engines: &[(&str, &wasmtime::Engine)]) -> anyhow::Result<()> {
    use anyhow::{ensure, Context};
    use wasmparser::{Validator, WasmFeatures};
    use wasmtime::Module;

    // A core module header is valid. The same bytes followed by a truncated
    // type section must fail independently of any proposal setting.
    for &(lane, engine) in engines {
        Module::validate(engine, b"\0asm\x01\0\0\0")?;
        ensure!(
            Module::validate(engine, b"\0asm\x01\0\0\0\x01\x01\x01").is_err(),
            "{lane} accepted a truncated function type"
        );
    }

    for (name, source) in [
        ("scalar", "(module (func (result i32) i32.const 42))"),
        ("externref", include_str!("../references/extern.wat")),
        (
            "fixed SIMD and multi-memory",
            include_str!("../multi-memory/vectors.wat.txt"),
        ),
        (
            "extended constants",
            include_str!("../extended-const-closed.wat.txt"),
        ),
        ("tail call", "(module (func $f) (func return_call $f))"),
        (
            "typed calls",
            include_str!("../typed-references/calls.wat.txt"),
        ),
    ] {
        let bytes = wat::parse_str(source)?;
        crate::compiler::validate(&bytes)?;
        for &(lane, engine) in engines {
            Module::validate(engine, &bytes)
                .map_err(anyhow::Error::from)
                .with_context(|| format!("{lane} rejected {name}"))?;
        }
    }

    for source in include_str!("../typed-references/ordinary.txt").lines() {
        let bytes = wat::parse_str(source)?;
        crate::compiler::validate(&bytes)?;
        for &(lane, engine) in engines {
            Module::validate(engine, &bytes)
                .map_err(anyhow::Error::from)
                .with_context(|| format!("{lane} rejected typed reference {source}"))?;
        }
    }

    // Existing controls hold GC, relaxed SIMD, memory64 and shared memory
    // outside the runtime. Neither a parse error nor a malformed
    // binary counts as a rejection. All of these are valid build targets.
    let denied = include_str!("../references/disabled.txt").lines();
    let threads = [
        "(module (memory 1 1 shared))",
        "(module (func atomic.fence))",
        "(module (memory 1) (func i32.const 0 i32.atomic.load drop))",
    ];
    let exceptions = [
        include_str!("../exceptions.wat.txt"),
        "(module (type (func (param exnref))))",
        "(module (func try_table nop end))",
    ];
    for (source, build_only) in denied
        .map(|s| {
            (
                s,
                if s.contains("relaxed") {
                    "WebAssembly relaxed SIMD is not supported by the Wasmtime runtime"
                } else {
                    "WebAssembly GC is not supported by the Wasmtime runtime"
                },
            )
        })
        .chain(threads.map(|s| {
            (
                s,
                "WebAssembly threads must be enabled by a separate runtime profile",
            )
        }))
        .chain(exceptions.map(|s| {
            (
                s,
                "WebAssembly exception handling is not supported by the Wasmtime runtime",
            )
        }))
        .chain([(
            "(module (memory i64 1))",
            "WebAssembly memory64 is not supported by the Wasmtime runtime",
        )])
    {
        let bytes = wat::parse_str(source)?;
        Validator::new_with_features(WasmFeatures::WASM3 | WasmFeatures::MEMORY64)
            .validate_all(&bytes)?;
        for &(lane, engine) in engines {
            ensure!(
                Module::validate(engine, &bytes).is_err(),
                "{lane} accepted {source}"
            );
        }
        let error = crate::compiler::validate(&bytes).unwrap_err();
        crate::compiler::validate_for_build(&bytes)?;
        assert!(error.is::<crate::host::Rejection>(), "{error:#}");
        assert_eq!(error.to_string(), build_only);
    }
    Ok(())
}
