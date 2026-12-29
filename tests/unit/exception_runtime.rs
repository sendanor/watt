//! Private Wasmtime 48 engine acceptance for standard exceptions only.
use super::*;
use wasmtime::{Tag, ThrownException, Trap, Val};

const HANDLERS: &str = include_str!("../exceptions.wat.txt");
const INDICES: &str = include_str!("../exceptions-indices.wat.txt");

fn exception_engine() -> Result<Engine> {
    let mut config = runtime_config();
    // gc-drc supplies the reference representation; do not enable GC,
    // typed calls, legacy EH, threads, memory64 or relaxed SIMD.
    config.wasm_features(wasmtime::WasmFeatures::EXCEPTIONS, true);
    Ok(Engine::new(&config)?)
}

fn validated_module(engine: &Engine, bytes: &[u8]) -> Result<Module> {
    crate::compiler::validate_for_build(bytes)?;
    Ok(Module::from_binary(engine, bytes)?)
}

fn invoke(
    instance: &Instance,
    store: &mut Store<StoreLimits>,
    name: &str,
) -> wasmtime::Result<i32> {
    instance
        .get_typed_func::<(), i32>(&mut *store, name)?
        .call(store, ())
}

fn handler_cases(engine: &Engine, bytes: &[u8]) -> Result<()> {
    // The test may exercise the capability, but neither a previous opt-in
    // nor a successful build authorizes any of the default runtime paths.
    assert!(crate::compiler::validate(bytes).is_err());
    assert!(Module::validate(&super::engine()?, bytes).is_err());
    let module = validated_module(engine, bytes)?;
    let mut store = store(engine)?;
    let instance = Instance::new(&mut store, &module, &[])?;
    assert_eq!(invoke(&instance, &mut store, "caught")?, 42);
    assert_eq!(invoke(&instance, &mut store, "forward")?, 44);
    assert!(store.take_pending_exception().is_none());

    let value = instance.get_tag(&mut store, "value").context("value tag")?;
    let other = instance.get_tag(&mut store, "other").context("other tag")?;
    assert!(!Tag::eq(&value, &other, &store));
    for (name, payload) in [("uncaught", 43), ("forward_all", 45)] {
        let error = invoke(&instance, &mut store, name).unwrap_err();
        assert!(
            error.downcast_ref::<ThrownException>().is_some(),
            "{error:#}"
        );
        assert!(error.downcast_ref::<Trap>().is_none(), "{error:#}");
        // Consume pending exception only in the trusted embedding. A
        // guest/caller cannot supply or observe this store-local root.
        let exception = store
            .take_pending_exception()
            .context("missing thrown exception")?;
        let tag = exception.tag(&mut store)?;
        assert!(Tag::eq(&value, &tag, &store));
        assert!(!Tag::eq(&other, &tag, &store));
        let fields = exception.fields(&mut store)?.collect::<Vec<_>>();
        assert!(matches!(fields.as_slice(), [Val::I32(n)] if *n == payload));
        assert!(store.take_pending_exception().is_none());
        // Recovery after an uncaught throw must not affect the next call.
        assert_eq!(invoke(&instance, &mut store, "caught")?, 42);
    }
    for (name, expected) in [
        ("trap", Trap::UnreachableCodeReached),
        ("null", Trap::NullReference),
    ] {
        let error = invoke(&instance, &mut store, name).unwrap_err();
        assert_eq!(error.downcast_ref::<Trap>(), Some(&expected), "{error:#}");
        assert!(error.downcast_ref::<ThrownException>().is_none());
        assert!(store.take_pending_exception().is_none());
        assert!(error.downcast_ref::<wasmtime::WasmBacktrace>().is_some());
    }
    assert!(Module::validate(&super::engine()?, bytes).is_err());
    Ok(())
}

#[test]
fn private_exception_runtime_catches_forwards_and_preserves_tag_identity() -> Result<()> {
    let engine = exception_engine()?;
    // Check both the independently encoded source and the actual C0 output.
    handler_cases(&engine, &wat::parse_str(HANDLERS)?)?;
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let built = crate::compiler::build(&root.join("tests/exceptions.wat.txt"), root)?;
    handler_cases(&engine, &built.wasm)?;
    Ok(())
}

#[test]
fn private_exception_runtime_checks_imported_tag_identity_payload_order_and_null() -> Result<()> {
    let engine = exception_engine()?;
    let mut store = store(&engine)?;
    let module = validated_module(&engine, &wat::parse_str(HANDLERS)?)?;
    let first = Instance::new(&mut store, &module, &[])?;
    let value = first.get_tag(&mut store, "value").context("source tag")?;
    let module = validated_module(&engine, &wat::parse_str(INDICES)?)?;
    let linked = Instance::new(&mut store, &module, &[value.into()])?;
    let exported = linked
        .get_tag(&mut store, "value")
        .context("imported tag")?;
    assert!(Tag::eq(&value, &exported, &store));
    for (name, expected) in [
        ("caught", 44),
        ("imported", 46),
        ("empty", 47),
        ("absent", 1),
    ] {
        assert_eq!(invoke(&linked, &mut store, name)?, expected);
    }
    assert!(store.take_pending_exception().is_none());
    // Wrong tag signature must be a linking failure, not a thrown exception.
    // Use a fresh store so the ordinary instance-budget gate cannot mask it.
    let mut wrong_store = super::store(&engine)?;
    let wrong = validated_module(
        &engine,
        &wat::parse_str("(module (tag (export \"value\") (param i64)))")?,
    )?;
    let wrong = Instance::new(&mut wrong_store, &wrong, &[])?;
    let wrong = wrong
        .get_tag(&mut wrong_store, "value")
        .context("wrong tag")?;
    let error = Instance::new(&mut wrong_store, &module, &[wrong.into()]).unwrap_err();
    assert!(format!("{error:#}").contains("type"), "{error:#}");
    assert!(error.downcast_ref::<ThrownException>().is_none());
    assert!(error.downcast_ref::<Trap>().is_none());
    assert!(wrong_store.take_pending_exception().is_none());
    Ok(())
}

#[test]
fn private_exception_runtime_invalid_binaries_and_unrelated_proposals_stay_denied() -> Result<()> {
    let engine = exception_engine()?;
    for body in [
        "(tag) (tag (result i32))",
        "(tag (param i32)) (func (throw 0 (i64.const 3)))",
        "(func (throw 0))",
        "(tag) (func (try_table (catch 0 2)))",
        "(tag (param i32)) (func (block (try_table (catch 0 0))))",
        "(func (throw_ref (i32.const 4)))",
        "(func (block (result i32) (try_table (catch_all_ref 0)) unreachable) drop)",
    ] {
        // Assembler success is required before testing invalid Wasm bytes.
        let bytes = wat::parse_str(format!("(module ;; λ🌊\r\n {body})"))?;
        assert!(
            crate::compiler::validate_for_build(&bytes).is_err(),
            "{body}"
        );
        assert!(Module::validate(&engine, &bytes).is_err(), "{body}");
    }
    for source in include_str!("../references/disabled.txt")
        .lines()
        .chain(["(module (memory i64 1))", "(module (memory 1 1 shared))"])
    {
        let bytes = wat::parse_str(source)?;
        assert!(Module::validate(&engine, &bytes).is_err(), "{source}");
    }
    // Existing legacy encoding control, independent of assembler syntax.
    let mut legacy = wat::parse_str("(module (func block nop end))")?;
    let at = legacy
        .windows(5)
        .position(|w| w == [2, 0x40, 1, 0x0b, 0x0b])
        .context("legacy control")?;
    legacy[at] = 6;
    legacy[at + 2] = 0x19;
    assert!(Module::validate(&engine, &legacy).is_err());
    // Stable scalar validation is still accepted, and regular host gates
    // remain untouched.
    let scalar = wat::parse_str("(module (func (export \"main\") (result i32) i32.const 42))")?;
    assert_eq!(run(&scalar, "main")?, 42);
    assert!(Module::validate(&engine, &scalar).is_ok());
    Ok(())
}

#[test]
fn private_exception_runtime_wasi_exit_and_resource_traps_are_not_exception_catches() -> Result<()>
{
    let engine = exception_engine()?;
    let source = r#"(module
      (import "wasi_snapshot_preview1" "proc_exit" (func $exit (param i32)))
      (tag $value (param i32))
      (memory (export "memory") 1)
      (func (export "_start")
        (block $caught (result i32)
          (try_table (catch $value $caught)
            (throw $value (i32.const 42)))
          unreachable)
        call $exit)
      (func (export "uncaught") (throw $value (i32.const 43)))
      (func (export "oob")
        (block $unexpected
          (try_table (catch_all $unexpected)
            i32.const 65536 i32.load drop)))
      (func (export "budget")
        (block $unexpected
          (try_table (catch_all $unexpected)
            (loop $forever br $forever)))))"#;
    let module = validated_module(&engine, &wat::parse_str(source)?)?;
    // Exactly the production state/limiter and Preview1 linker, but no
    // mount, shell, AI/Git, inherited stdio or other new host capabilities.
    let new_store = || -> Result<Store<Command>> {
        let state = Command {
            ai: None,
            wasi: wasmtime_wasi::WasiCtxBuilder::new().build_p1(),
            limits: limits()?,
            launches: None,
            mount: None,
        };
        let mut store = Store::new(&engine, state);
        store.limiter(|state| &mut state.limits);
        store.set_fuel(1_000_000)?;
        Ok(store)
    };
    let mut linker = wasmtime::Linker::new(&engine);
    p1::add_to_linker_sync(&mut linker, |state: &mut Command| &mut state.wasi)?;

    // The pinned wiggle-generated Preview1 hostcall checks the named
    // memory export before invoking even a syscall with no memory args.
    // Reproduce the original failing fixture in a separate store; missing
    // memory must not be mistaken for an uncaught exception or process exit.
    let unexported = source.replace("(memory (export \"memory\") 1)", "(memory 1)");
    let unexported = validated_module(&engine, &wat::parse_str(unexported)?)?;
    let mut wrong = new_store()?;
    let instance = linker.instantiate(&mut wrong, &unexported)?;
    let error = instance
        .get_typed_func::<(), ()>(&mut wrong, "_start")?
        .call(&mut wrong, ())
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("missing required memory export"),
        "{error:#}"
    );
    assert!(
        error.downcast_ref::<wasmtime_wasi::I32Exit>().is_none(),
        "{error:#}"
    );
    assert!(
        error.downcast_ref::<ThrownException>().is_none(),
        "{error:#}"
    );
    assert!(wrong.take_pending_exception().is_none());
    eprintln!("negative Preview1 control: missing required memory export");
    drop(wrong);

    let mut store = new_store()?;
    let instance = linker.instantiate(&mut store, &module)?;
    let invoke = |store: &mut Store<Command>, name: &str| {
        instance
            .get_typed_func::<(), ()>(&mut *store, name)?
            .call(store, ())
    };
    let error = invoke(&mut store, "_start").unwrap_err();
    assert_eq!(
        error.downcast_ref::<wasmtime_wasi::I32Exit>().map(|e| e.0),
        Some(42),
        "{error:#}"
    );
    assert!(error.downcast_ref::<ThrownException>().is_none());
    assert!(store.take_pending_exception().is_none());
    let error = invoke(&mut store, "uncaught").unwrap_err();
    assert!(
        error.downcast_ref::<ThrownException>().is_some(),
        "{error:#}"
    );
    assert!(error.downcast_ref::<Trap>().is_none(), "{error:#}");
    let exception = store
        .take_pending_exception()
        .context("missing uncaught WASI exception")?;
    assert!(matches!(exception.field(&mut store, 0)?, Val::I32(43)));
    let error = invoke(&mut store, "oob").unwrap_err();
    assert_eq!(
        error.downcast_ref::<Trap>(),
        Some(&Trap::MemoryOutOfBounds),
        "{error:#}"
    );
    assert!(store.take_pending_exception().is_none());
    store.set_fuel(100)?;
    let error = invoke(&mut store, "budget").unwrap_err();
    assert_eq!(
        error.downcast_ref::<Trap>(),
        Some(&Trap::OutOfFuel),
        "{error:#}"
    );
    assert!(error.downcast_ref::<ThrownException>().is_none());
    assert!(store.take_pending_exception().is_none());
    Ok(())
}
