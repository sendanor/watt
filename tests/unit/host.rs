use super::*;

#[test]
fn deadline_interrupts_a_running_guest() -> Result<()> {
    let engine = Engine::new(Config::new().epoch_interruption(true))?;
    let module = load(
        &engine,
        &wat::parse_str(r#"(module (func (export "spin") (loop br 0)))"#)?,
    )?;
    let mut store = Store::new(&engine, ());
    store.set_epoch_deadline(1);
    let spin =
        Instance::new(&mut store, &module, &[])?.get_typed_func::<(), ()>(&mut store, "spin")?;
    let _cancel = start_timer(&engine, std::time::Duration::ZERO)?;
    let err = spin.call(&mut store, ()).unwrap_err();
    assert_eq!(
        err.downcast_ref::<wasmtime::Trap>(),
        Some(&wasmtime::Trap::Interrupt)
    );
    Ok(())
}

#[test]
fn file_adapter_fails_closed_without_memory_or_mount() -> Result<()> {
    let engine = engine()?;
    let mut linker = wasmtime::Linker::new(&engine);
    crate::disk_wasi::install(&mut linker)?;
    let exported = r#"(memory (export "memory") 1)"#;
    for (memory, mounted, errno) in [("", false, 21), (exported, false, 8), (exported, true, 0)] {
        let bytes = wat::parse_str(format!(
            r#"(module
          (import "wasi_snapshot_preview1" "fd_close" (func $close (param i32) (result i32)))
          {memory}
          (func (export "probe") (result i32) i32.const 3 call $close))"#
        ))?;
        let mut store = Store::new(
            &engine,
            Command {
                ai: None,
                wasi: wasmtime_wasi::WasiCtxBuilder::new().build_p1(),
                limits: limits(),
                mount: mounted.then(|| Mount::new(Disk::new(std::path::Path::new("unused")))),
            },
        );
        store.set_fuel(1000)?;
        let module = load(&engine, &bytes)?;
        let instance = linker.instantiate(&mut store, &module)?;
        let probe = instance.get_typed_func::<(), i32>(&mut store, "probe")?;
        assert_eq!(probe.call(&mut store, ())?, errno);
    }
    Ok(())
}
