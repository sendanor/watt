use super::*;
use wasmtime::{ThrownException, Trap};
const PROFILE: NativeExecutionProfile = NativeExecutionProfile::Exceptions;
const DISABLED: &str = "WebAssembly exception handling is not supported by the Wasmtime runtime";

fn disabled(error: &anyhow::Error) {
    // A generic error or trap is not proof that the ordinary profile gate
    // remained unchanged.
    assert!(error.is::<Rejection>(), "{error:#}");
    assert_eq!(error.to_string(), DISABLED);
    assert!(error.downcast_ref::<Trap>().is_none());
    assert!(error.downcast_ref::<UncaughtException>().is_none());
}

#[test]
fn native_exception_host_pure_route_preserves_default_and_distinguishes_errors() -> Result<()> {
    // A lost store object must remain distinguishable in diagnostics.
    assert_eq!(
        UncaughtException { pending: false }.to_string(),
        "uncaught WebAssembly exception (missing pending object)"
    );
    // Exercise actual C0 output, not merely an independently encoded module.
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let built = crate::compiler::build(&root.join("tests/exceptions.wat.txt"), root)?;
    let bytes = &built.wasm;
    disabled(&run(bytes, "caught").unwrap_err());
    assert_eq!(run_with_profile(bytes, "caught", PROFILE)?, 42);
    assert_eq!(run_with_profile(bytes, "forward", PROFILE)?, 44);
    for name in ["uncaught", "forward_all"] {
        let error = run_with_profile(bytes, name, PROFILE).unwrap_err();
        let marker = error
            .downcast_ref::<UncaughtException>()
            .context("missing exception classification")?;
        assert!(marker.pending, "{error:#}");
        assert!(
            error.downcast_ref::<ThrownException>().is_some(),
            "{error:#}"
        );
        assert!(error.downcast_ref::<Trap>().is_none(), "{error:#}");
        assert!(format!("{error:#}").contains("uncaught WebAssembly exception"));
    }
    for (name, trap) in [
        ("trap", Trap::UnreachableCodeReached),
        ("null", Trap::NullReference),
    ] {
        let error = run_with_profile(bytes, name, PROFILE).unwrap_err();
        assert_eq!(error.downcast_ref::<Trap>(), Some(&trap), "{error:#}");
        assert!(error.downcast_ref::<UncaughtException>().is_none());
        assert!(error.downcast_ref::<wasmtime::WasmBacktrace>().is_some());
    }
    // A module start exception crosses the same owning store boundary.
    let start = wat::parse_str("(module (tag $e) (func $init (throw $e)) (start $init) (func (export \"main\") (result i32) i32.const 1))")?;
    let error = run_with_profile(&start, "main", PROFILE).unwrap_err();
    assert!(
        error
            .downcast_ref::<UncaughtException>()
            .is_some_and(|e| e.pending),
        "{error:#}"
    );
    assert!(error.downcast_ref::<Trap>().is_none());
    // A catch-all cannot convert the normal fuel budget into a result.
    let budget = wat::parse_str("(module (tag) (func (export \"main\") (result i32) (block $out (try_table (catch_all $out) (loop $forever br $forever))) i32.const 0))")?;
    let error = run_with_profile(&budget, "main", PROFILE).unwrap_err();
    assert!(error.downcast_ref::<FuelExhausted>().is_some(), "{error:#}");
    assert!(error.downcast_ref::<UncaughtException>().is_none());
    assert!(format!("{error:#}").contains("WATT_RUN_FUEL"));
    disabled(&run(bytes, "caught").unwrap_err());
    Ok(())
}

#[test]
fn native_exception_host_direct_wasi_route_preserves_exit_trap_and_owning_store() -> Result<()> {
    let root = std::env::temp_dir().join(format!(
        "watt-native-exceptions-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    ));
    let mut directory = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        directory.mode(0o700);
    }
    directory.create(&root)?;
    struct Scratch(std::path::PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let cleanup = Scratch(root);
    let path = cleanup.0.join("command.wasm");
    // The closed guest sees a preopen only when this one private directory
    // is explicitly granted. Query its WASI metadata without opening a file.
    let probe_dir = cleanup.0.join("preopen");
    std::fs::create_dir(&probe_dir)?;
    let probe = wat::parse_str(
        r#"(module
        (import "wasi_snapshot_preview1" "fd_prestat_get" (func $prestat (param i32 i32) (result i32)))
        (memory (export "memory") 1)
        (func (export "_start")
          i32.const 3 i32.const 0 call $prestat if unreachable end
          i32.const 4 i32.load i32.const 5 i32.ne if unreachable end))"#,
    )?;
    std::fs::write(&path, probe)?;
    let (status, mount) = execute_command(
        &path,
        &[],
        Workspace::Host(Some(&probe_dir)),
        Role::Plain,
        None,
        false,
    )?;
    assert_eq!(status, 0);
    assert!(mount.is_none());
    let refused = execute_command(&path, &[], Workspace::Host(None), Role::Plain, None, false)
        .err()
        .context("unexpected preopen without a directory grant")?;
    assert_eq!(
        refused.downcast_ref::<Trap>(),
        Some(&Trap::UnreachableCodeReached)
    );
    assert_eq!(std::fs::read_dir(&probe_dir)?.count(), 0);

    let run_command = |body: &str| -> Result<u8> {
        let source = format!(
            r#"(module
          (import "wasi_snapshot_preview1" "proc_exit" (func $exit (param i32)))
          (memory (export "memory") 1)
          (tag $value (param i32))
          (func (export "_start") {body}))"#
        );
        std::fs::write(&path, wat::parse_str(source)?)?;
        let bytes = crate::read(&path)?;
        let (status, mount) = execute_command_with_profile(
            &path,
            &[],
            Workspace::Isolated(&bytes),
            Role::Plain,
            None,
            false,
            PROFILE,
        )?;
        assert!(mount.is_none());
        Ok(status)
    };
    assert_eq!(run_command("(block $caught (result i32) (try_table (catch $value $caught) (throw $value (i32.const 42))) unreachable) call $exit")?, 42);
    let error = run_command("(throw $value (i32.const 43))").unwrap_err();
    assert!(
        error
            .downcast_ref::<UncaughtException>()
            .is_some_and(|e| e.pending),
        "{error:#}"
    );
    assert!(error.downcast_ref::<ThrownException>().is_some());
    assert!(error.downcast_ref::<Trap>().is_none());
    assert!(!format!("{error:#}").contains("command trapped"));
    let error =
        run_command("(block $out (try_table (catch_all $out) i32.const 65536 i32.load drop))")
            .unwrap_err();
    assert_eq!(
        error.downcast_ref::<Trap>(),
        Some(&Trap::MemoryOutOfBounds),
        "{error:#}"
    );
    assert!(error.downcast_ref::<UncaughtException>().is_none());
    assert!(format!("{error:#}").contains("command trapped"));
    // The existing command gate rejects the exception module by default.
    let Err(error) = execute_command(&path, &[], Workspace::Host(None), Role::Plain, None, false)
    else {
        panic!("ordinary command admitted exceptions");
    };
    disabled(&error);

    // A status raised at instantiation must not call the trapping _start.
    // The WASIp1 boundary accepts 125 but rejects the next value.
    for status in [42, 125, 126] {
        let bytes = wat::parse_str(format!(
            r#"(module
                (import "wasi_snapshot_preview1" "proc_exit" (func $exit (param i32)))
                (memory (export "memory") 1) (tag $value)
                (func $init i32.const {status} call $exit) (start $init)
                (func (export "_start") unreachable))"#
        ))?;
        let result = execute_command_with_profile(
            &path,
            &[],
            Workspace::Isolated(&bytes),
            Role::Plain,
            None,
            false,
            PROFILE,
        );
        if status == 126 {
            let error = result
                .err()
                .context("accepted an invalid WASI start status")?;
            assert!(
                format!("{error:#}").contains("exit with invalid exit status outside of [0..126)"),
                "{error:#}"
            );
            assert!(error.downcast_ref::<UncaughtException>().is_none());
        } else {
            let (actual, mount) = result?;
            assert_eq!(actual, status);
            assert!(mount.is_none());
        }
    }

    // On the ordinary route an instantiation trap is still a trap.
    let trap = wat::parse_str(
        r#"(module (memory (export "memory") 1)
        (func $init unreachable) (start $init) (func (export "_start")))"#,
    )?;
    let error = execute_command_with_profile(
        &path,
        &[],
        Workspace::Isolated(&trap),
        Role::Plain,
        None,
        false,
        NativeExecutionProfile::Deterministic,
    )
    .err()
    .context("accepted a trapping start section")?;
    assert_eq!(
        error.downcast_ref::<Trap>(),
        Some(&Trap::UnreachableCodeReached)
    );
    assert!(error.downcast_ref::<UncaughtException>().is_none());

    // A start function raises before the explicit WASI entry. The owning
    // store must still classify the exception, not publish a command status.
    let start = r#"(module (memory (export "memory") 1) (tag $value)
        (func $init (throw $value)) (start $init) (func (export "_start")))"#;
    std::fs::write(&path, wat::parse_str(start)?)?;
    let bytes = crate::read(&path)?;
    let Err(error) = execute_command_with_profile(
        &path,
        &[],
        Workspace::Isolated(&bytes),
        Role::Plain,
        None,
        false,
        PROFILE,
    ) else {
        panic!("uncaught start exception published a status")
    };
    assert!(
        error
            .downcast_ref::<UncaughtException>()
            .is_some_and(|e| e.pending),
        "{error:#}"
    );
    assert!(error.downcast_ref::<Trap>().is_none(), "{error:#}");

    // The explicit execution profile is not authority for another import.
    // The forbidden import is rejected before the deliberate start trap.
    let forbidden = r#"(module (import "watt" "launch" (func))
        (memory (export "memory") 1) (tag) (func $init unreachable)
        (start $init) (func (export "_start")))"#;
    std::fs::write(&path, wat::parse_str(forbidden)?)?;
    let bytes = crate::read(&path)?;
    let Err(error) = execute_command_with_profile(
        &path,
        &[],
        Workspace::Isolated(&bytes),
        Role::Plain,
        None,
        false,
        PROFILE,
    ) else {
        panic!("native exception profile granted an unknown host import")
    };
    assert!(
        error
            .to_string()
            .contains("unsupported command import watt.launch"),
        "{error:#}"
    );
    assert!(error.downcast_ref::<Trap>().is_none());

    // An incompatible grant must fail before reading an absent module.
    let absent = cleanup.0.join("missing");
    let Err(error) = execute_command_with_profile(
        &absent,
        &[],
        Workspace::Host(Some(&cleanup.0)),
        Role::Plain,
        None,
        false,
        PROFILE,
    ) else {
        panic!("granted native exception command")
    };
    assert!(error.to_string().contains("without host or disk grants"));
    let Err(error) = execute_command_with_profile(
        &absent,
        &[],
        Workspace::Isolated(&[]),
        Role::Shell,
        None,
        false,
        PROFILE,
    ) else {
        panic!("native exception shell")
    };
    assert!(error.to_string().contains("without host or disk grants"));
    // The ordinary Host(None) route, even without preopens, cannot execute
    // selected exception bytes. Git and every non-exception native
    // profile also reject before parsing a deliberately empty module.
    for (workspace, git, profile) in [
        (Workspace::Host(None), false, PROFILE),
        (Workspace::Isolated(&[]), true, PROFILE),
        (
            Workspace::Isolated(&[]),
            false,
            NativeExecutionProfile::RelaxedSimd,
        ),
        (
            Workspace::Isolated(&[]),
            false,
            NativeExecutionProfile::Memory64,
        ),
    ] {
        let Err(error) =
            execute_command_with_profile(&absent, &[], workspace, Role::Plain, None, git, profile)
        else {
            panic!("native profile command widened authority");
        };
        assert_eq!(
            error.to_string(),
            "native exception execution requires a direct WASI command without host or disk grants"
        );
    }
    // The internal grant guard is a real production condition too. A
    // valid local echo capability may be constructed, but an exception
    // command must reject it without invoking its provider.
    let workspace = Workspace::Isolated(&[]);
    let grant = ai::Grant::new("echo".into(), &workspace, false, None, 1)?;
    let Err(error) = execute_command_with_profile(
        &absent,
        &[],
        workspace,
        Role::Plain,
        Some(grant),
        false,
        PROFILE,
    ) else {
        panic!("native exception command granted AI");
    };
    assert_eq!(
        error.to_string(),
        "native exception execution requires a direct WASI command without host or disk grants"
    );
    let bytes = wat::parse_str("(module (func (export \"_start\")))")?;
    let Err(error) = execute_command_with_profile(
        &absent,
        &[],
        Workspace::Isolated(&bytes),
        Role::Plain,
        None,
        false,
        PROFILE,
    ) else {
        panic!("direct WASI command accepted a missing memory export");
    };
    assert_eq!(error.to_string(), "command must export memory");

    // The path is argv[0], not an executable lookup. Valid captured bytes
    // still execute if this named path has never existed.
    let bytes =
        wat::parse_str(r#"(module (memory (export "memory") 1) (func (export "_start")))"#)?;
    let (status, mount) = execute_command_with_profile(
        &absent,
        &[],
        Workspace::Isolated(&bytes),
        Role::Plain,
        None,
        false,
        PROFILE,
    )?;
    assert_eq!(status, 0);
    assert!(mount.is_none());
    assert!(!absent.exists());
    Ok(())
}

#[cfg(feature = "native-operator-profiles")]
#[test]
fn native_exception_host_operator_status_rejects_mount() -> Result<()> {
    assert_eq!(operator_command_status(42, None)?, 42);
    let mount = Mount::new(Disk::new(Path::new("unused"))?);
    let error = operator_command_status(42, Some(mount)).unwrap_err();
    assert_eq!(
        error.to_string(),
        "operator exception command must not mount a disk"
    );
    Ok(())
}
