//! WATT-067 external reference. No WATT compiler or runtime flags are changed.
use std::process::Command;
use wasmparser::{Validator, WasmFeatures};

#[test]
fn gc_tree_and_rejections_match_v8() -> anyhow::Result<()> {
    // Change only GC between validators. Neither profile belongs to a WATT host.
    let base = WasmFeatures::WASM2 | WasmFeatures::FUNCTION_REFERENCES;
    let gc = base | WasmFeatures::GC;
    let scalar = wat::parse_str(r#"(module (func (export "main") (result i32) i32.const 42))"#)?;
    Validator::new_with_features(WasmFeatures::WASM1).validate_all(&scalar)?;
    let tree = wat::parse_str(include_str!("gc/tree.wat.txt"))?;
    let Err(error) = Validator::new_with_features(base).validate_all(&tree) else {
        panic!("accepted a recursive group without GC");
    };
    assert!(error.message().contains("rec group"), "{error}");
    Validator::new_with_features(gc).validate_all(&tree)?;

    // These must assemble. A syntax error is never a successful rejection.
    let mut invalid = Vec::new();
    for (source, reason) in [
        ("(module (type $S (struct (field i32))) (func i64.const 42 struct.new $S drop))",
         "type mismatch"),
        ("(module (type $S (struct (field i32))) (func (param (ref $S)) local.get 0 i32.const 1 struct.set $S 0))",
         "struct field is immutable"),
        ("(module (type $A (array i32)) (func (param (ref $A)) local.get 0 i32.const 0 i32.const 1 array.set $A))",
         "array is immutable"),
        ("(module (type $A (array (ref i31))) (func ref.null i31 array.new_fixed $A 1 drop))",
         "type mismatch"),
    ] {
        let bytes = wat::parse_str(source)?;
        let Err(error) = Validator::new_with_features(gc).validate_all(&bytes) else {
            panic!("accepted {source}");
        };
        assert!(error.message().contains(reason), "{source}: {error}");
        invalid.push(bytes);
    }

    // Give V8 the exact byte arrays already checked by wasmparser.
    let output = Command::new("node")
        .arg("tests/gc/reference.mjs")
        .arg(serde_json::to_string(&(scalar, tree, invalid))?)
        .env_remove("NODE_OPTIONS")
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, b"PASS GC reference\n");
    Ok(())
}
