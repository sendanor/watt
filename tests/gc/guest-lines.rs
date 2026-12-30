// The emitted module is validated as data. The ordinary execution host
// has no GC runtime permission, even for an export with a scalar ABI.
fn compiler_gc_lines(
    dir: &Scratch,
    run: &mut impl FnMut(&str, &[&str], i32, Host) -> Result<()>,
) -> Result<()> {
    let build = ["build", "input.watt", "-o", "output.wasm"];
    for source in [
        include_str!("tree.wat.txt"),
        include_str!("operators.wat.txt"),
        include_str!("identity.wat.txt"),
        include_str!("shared/cells.wat.txt"),
        include_str!("shared/i31-cast.wat.txt"),
        include_str!("shared/mutable.wat.txt"),
        include_str!("shared/null-trap.wat.txt"),
        include_str!("shared/packed.wat.txt"),
    ]
    .into_iter()
    .chain(include_str!("valid.txt").lines())
    {
        run(source, &build, 0, Host::Normal).unwrap_or_else(|e| panic!("{source}: {e:#}"));
    }
    for source in [
        include_str!("shared/immutable.wat.txt"),
        include_str!("shared/nullable.wat.txt"),
    ]
    .into_iter()
    .chain(include_str!("invalid.txt").lines())
    {
        run(source, &build, 2, Host::Normal).unwrap_or_else(|e| panic!("{source}: {e:#}"));
    }

    fs::write(
        dir.0.join("gc-library.watt"),
        include_str!("linked-library.watt.txt"),
    )?;
    let entry = include_str!("linked-entry.watt.txt");
    run(entry, &build, 0, Host::Normal)?;
    let type_only = entry
        .replace(
            "(func $box (result (ref $X)))",
            "(type $box (func (result (ref $X))))",
        )
        .replace("call $box call $read", "struct.new_default $X call $read");
    run(&type_only, &build, 0, Host::Normal)?;
    run(
        &entry.replace("(mut $Num)", "$Num"),
        &build,
        2,
        Host::Normal,
    )?;

    // Equal parameter and result vectors do not identify a recursive
    // function type. Both its siblings and its position must agree.
    fs::write(
        dir.0.join("gc-library.watt"),
        r#"(module
      (rec (type $A (struct)) (type $F (func (result i32))))
      (func (export "value") (type $F) i32.const 42))"#,
    )?;
    let caller = r#"(module
      (rec (type $A (struct)) (type $F (func (result i32))))
      (import-source "gc-library.watt" "value" (func $v (type $F)))
      (global $g (ref $F) (ref.func $v))
      (func (export "main") (result i32) global.get $g call_ref $F))"#;
    run(caller, &build, 0, Host::Normal)?;
    run(
        r#"(module (rec (type $A (struct (field i32))) (type $F (func (result i32))))
        (import-source "gc-library.watt" "value" (func $v (type $F))))"#,
        &build,
        2,
        Host::Normal,
    )?;
    run(
        r#"(module (import-source "gc-library.watt" "value" (type $F (func (result i32)))))"#,
        &build,
        2,
        Host::Normal,
    )?;

    // Validate the link contract as well as each binary. A freestanding
    // unary i32 signature at index zero cannot import this target.
    let suite = r#"(module
      (rec (type $A (struct)) (type $F (func (param i32) (result i32))))
      (func (export "id") (type $F) (test (args 1) (expect 1))
        (benchmark "id" (args 1) (expect 1)) local.get 0))"#;
    fs::write(
        dir.0.join("gc-checks.watt"),
        r#"(interface $I (func $id (param i32) (result i32)))
        (test-suite $T (target $I) (test $id (args 2) (expect 2)))"#,
    )?;
    run(suite, &build, 0, Host::Normal)?;
    let target = gc_first_group(&fs::read(dir.0.join("output.wasm"))?)?;
    assert_eq!(target.types().len(), 2);
    // When the scalar export is outside the group, the suite must
    // restart its flattened indices with an empty type section.
    let scalar = suite
        .replace(
            "(type $F (func (param i32) (result i32)))",
            "(type $F (array i32))",
        )
        .replace("(type $F)", "(param i32) (result i32)");
    for command in ["test", "bench", "merged"] {
        let merged = command == "merged";
        let mode = if merged { "test" } else { command };
        let mut args = vec![mode, "--emit-wasm", "input.watt", "-o", "output.wasm"];
        if merged {
            args.extend(["--suite", "gc-checks.watt"]);
        }
        run(&scalar, &args, 0, Host::Normal)?;
        let plain = gc_first_group(&fs::read(dir.0.join("output.wasm"))?)?;
        assert_eq!(plain.types().len(), 1);
        run(suite, &args, 0, Host::Normal)?;
        let bytes = fs::read(dir.0.join("output.wasm"))?;
        assert_eq!(gc_first_group(&bytes)?, target);
        let mut imports = 0;
        for payload in wasmparser::Parser::new(0).parse_all(&bytes) {
            if let wasmparser::Payload::ImportSection(reader) = payload? {
                for import in reader {
                    let import = import?;
                    assert_eq!((import.module, import.name), ("target", "id"));
                    assert!(matches!(import.ty, wasmparser::TypeRef::Func(1)));
                    imports += 1;
                }
            }
        }
        assert_eq!(imports, 1);
    }
    Ok(())
}

fn gc_first_group(bytes: &[u8]) -> Result<wasmparser::RecGroup> {
    for payload in wasmparser::Parser::new(0).parse_all(bytes) {
        if let wasmparser::Payload::TypeSection(types) = payload? {
            return Ok(types.into_iter().next().expect("target type")?);
        }
    }
    anyhow::bail!("missing type section")
}
