use super::*;

#[test]
fn compiler_target_metadata_only_carries_a_minimum() -> Result<()> {
    // At the compiler handoff, suite-only fields must not acquire target
    // authority even when the JSON object and the module are well formed.
    let target = |data: &serde_json::Value| {
        let mut module = wasm_encoder::Module::new();
        module.section(&wasm_encoder::CustomSection {
            name: crate::suite::META.into(),
            data: data.to_string().into_bytes().into(),
        });
        policy::compiled_minimum(&module.finish())
    };
    let base = serde_json::json!({"minimum": 100, "traps": {}, "effects": {}, "samples": {}});
    assert_eq!(target(&base)?, Some(100));
    for (field, value) in [
        ("minimum", serde_json::Value::Null),
        ("traps", serde_json::json!({"test_x": "unreachable"})),
        ("effects", serde_json::json!({"x": ["memory"]})),
        (
            "samples",
            serde_json::json!({"test_x": [
                {"seed": 1, "index": 0, "version": 1, "property": "x"}, [0]
            ]}),
        ),
    ] {
        let mut data = base.clone();
        data[field] = value;
        assert_eq!(
            target(&data).unwrap_err().to_string(),
            "ambiguous watt.tests.v1 in compiler target",
            "{field}"
        );
    }
    Ok(())
}

#[test]
fn failure_replay_reports_the_value_or_propagates_the_target_trap() -> Result<()> {
    let engine = cache::test_engine()?;
    let bytes = wat::parse_str(
        r#"(module (func (export "divide") (param i32) (result i32)
            i32.const 12 local.get 0 i32.div_s))"#,
    )?;
    let target = load(&engine, &bytes)?;
    let replay = |argument| {
        let suite = crate::source::spec::external(
            &format!(
                "(interface $I (func $divide (param i32) (result i32)))
                 (test-suite $S (target $I) (test $divide (args {argument}) (expect 7)))"
            ),
            "suite.watt",
        )?;
        replay_failure(&engine, &target, &suite.tests[0])
    };
    let failure = replay(2)?;
    assert_eq!(failure["expected"], 7);
    assert_eq!(failure["actual"], 6);
    let error = replay(0).unwrap_err();
    assert_eq!(
        error.downcast_ref::<wasmtime::Trap>(),
        Some(&wasmtime::Trap::IntegerDivisionByZero)
    );
    assert_eq!(replay(2)?, failure);
    Ok(())
}

#[test]
fn bundled_tools_match_the_seed_assembler() -> Result<()> {
    for (embedded, text) in [
        (
            bundled_compiler(),
            include_str!("../../bootstrap/compiler.watt"),
        ),
        (
            bundled_source(),
            include_str!("../../bootstrap/source.watt"),
        ),
    ] {
        assert_eq!(embedded, wat::parse_str(text)?);
    }
    Ok(())
}

#[test]
fn bundled_startup_requires_exact_named_or_bare_tool() -> Result<()> {
    for named in [bundled_compiler(), bundled_source()] {
        let mut bare = wasm_encoder::Module::new();
        for payload in wasmparser::Parser::new(0).parse_all(named) {
            if let Some((id, range)) = payload?.as_section() {
                if id != 0 {
                    bare.section(&wasm_encoder::RawSection {
                        id,
                        data: &named[range],
                    });
                }
            }
        }
        let bare = bare.finish();
        validate(&bare)?;
        assert!(bare.len() < named.len());
        assert!(bundled_tool(named, named));
        assert!(bundled_tool(&bare, named));

        // A replaced tool, partial prefix or added custom data is not an
        // exact bundled variant, even if it is valid WebAssembly.
        let mut changed = bare.clone();
        let last = changed.len() - 1;
        changed[last] ^= 1;
        assert!(!bundled_tool(&changed, named));
        assert!(!bundled_tool(&bare[..8], named));
        let mut extra = bare.clone();
        extra.extend_from_slice(&[0, 2, 1, b'x']);
        validate(&extra)?;
        assert!(!bundled_tool(&extra, named));

        let mut trailing = named.to_vec();
        trailing.extend_from_slice(&[0, 2, 1, b'x']);
        validate(&trailing)?;
        assert!(!bundled_tool(&bare, &trailing));
    }
    // Defensive handling if an embedded parser input should ever become
    // incomplete; the ordinary engine still performs normal validation.
    assert!(!bundled_tool(b"\0", b"\0bad"));
    Ok(())
}

#[test]
fn deadline_interrupts_a_running_guest() -> Result<()> {
    let engine = Engine::new(Config::new().epoch_interruption(true))?;
    let module = load(
        &engine,
        &wat::parse_str(r#"(module (func (export "spin") (loop br 0)))"#)?,
    )?;
    let mut store = timed_store(&engine);
    store.set_epoch_deadline(1);
    let spin =
        Instance::new(&mut store, &module, &[])?.get_typed_func::<(), ()>(&mut store, "spin")?;
    let _cancel = deadline(&mut store, std::time::Duration::ZERO)?;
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
                limits: limits().unwrap(),
                launches: None,
                mount: mounted
                    .then(|| Mount::new(Disk::new(std::path::Path::new("unused")).unwrap())),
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

fn timed_store(engine: &Engine) -> Store<Command> {
    Store::new(
        engine,
        Command {
            ai: None,
            wasi: wasmtime_wasi::WasiCtxBuilder::new().build_p1(),
            limits: limits().unwrap(),
            launches: None,
            mount: None,
        },
    )
}

#[test]
fn another_timer_does_not_interrupt_a_fresh_store() -> Result<()> {
    let engine = cache::engine(true)?;
    let module = load(
        &engine,
        &wat::parse_str(r#"(module (func (export "ok")))"#)?,
    )?;
    let mut store = timed_store(&engine);
    store.set_fuel(1000)?;
    let _timer = deadline(&mut store, std::time::Duration::from_secs(30))?;
    engine.increment_epoch();
    wasmtime::Instance::new(&mut store, &module, &[])?
        .get_typed_func::<(), ()>(&mut store, "ok")?
        .call(&mut store, ())?;
    Ok(())
}

// Only the child owns the sticky output error and the configured MCP port.
// Keep the parent's settings and the other tests independent of test order.
fn in_private_host(test: &str) -> Result<bool> {
    if std::env::var("WATT_UNIT_HOST").as_deref() == Ok(test) {
        return Ok(true);
    }
    let output = std::process::Command::new(std::env::current_exe()?)
        .arg("--exact")
        .arg(format!("host::tests::{test}"))
        .env("WATT_UNIT_HOST", test)
        .env("WATT_MCP_PORT", "1234")
        .env_remove("WATT_MCP_TOKEN")
        .env_remove("WATT_EXPLAIN_BYTES")
        .env_remove("WATT_EXPLAIN_REPLY_BYTES")
        .output()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    ensure!(
        output.status.success() && stdout.contains("1 passed"),
        "{test}: {stdout}{stderr}"
    );
    Ok(false)
}

#[test]
fn interrupted_output_can_be_retried_without_losing_the_command_status() -> Result<()> {
    use crate::output::{deliver, finish};
    use std::io::ErrorKind;

    if !in_private_host("interrupted_output_can_be_retried_without_losing_the_command_status")? {
        return Ok(());
    }
    let error = deliver(Err(ErrorKind::Interrupted.into()), 7usize).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Interrupted);
    assert_eq!(deliver(Ok(7usize), 7)?, 7);
    assert_eq!(finish(Ok(1))?, 1);

    let error = deliver(Err(ErrorKind::WriteZero.into()), 7usize).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::WriteZero);
    let failure = finish(Ok(0)).unwrap_err();
    assert_eq!(failure.to_string(), format!("write stdout: {error}"));
    Ok(())
}

#[test]
fn oversized_explanation_does_not_spend_the_request_grant() -> Result<()> {
    if !in_private_host("oversized_explanation_does_not_spend_the_request_grant")? {
        return Ok(());
    }
    let grant = ai::Grant::new(
        "echo".into(),
        &Workspace::Host(None),
        true,
        Some("explain".into()),
        1,
    )?;
    let limit = 8192;
    assert_eq!(explain_limit()? as usize, limit);
    let need = limit + 1;
    let prompt = "x".repeat(limit - 1) + "π";
    let selection = &serde_json::Value::Null;
    let error = grant.explain("", &prompt, selection).unwrap_err();
    assert_eq!(
        error.to_string(),
        format!("WATT_EXPLAIN_BYTES: need {need} bytes, allowed {limit} bytes")
    );
    assert_eq!(grant.explain("", "x", selection)?, "x");

    // An exhausted grant must still check the port before refusing transport.
    let mcp = ai::Grant::new(
        "mcp".into(),
        &Workspace::Host(None),
        true,
        Some("explain".into()),
        0,
    )?;
    let selection = serde_json::json!({"path": "main.watt", "lines": [1]});
    let wrong = mcp.explain("1235", "x", &selection).unwrap_err();
    assert_eq!(wrong.to_string(), "MCP port must match WATT_MCP_PORT");
    let empty = mcp.explain("1234", "x", &selection).unwrap_err();
    assert_eq!(empty.to_string(), "AI request budget exhausted");
    Ok(())
}
