use super::*;

#[test]
fn competing_save_preserves_the_new_revision_and_releases_the_lock() -> Result<()> {
    let path = std::env::temp_dir().join(format!("watt-revision-{}.wat", std::process::id()));
    fs::File::create_new(&path)?.write_all(b"new")?;
    let result = save(&path, "old", "stale");
    assert!(result.unwrap_err().to_string().contains("STALE_REVISION"));
    assert_eq!(fs::read(&path)?, b"new");
    save(&path, "new", "updated")?;
    assert_eq!(fs::read(&path)?, b"updated");
    fs::remove_file(path)?;
    Ok(())
}

#[test]
fn text_branch_hints_cannot_follow_an_edit_to_binary_notation() -> Result<()> {
    use crate::source::{encode, hints::Annotations, module, parse};

    let text = r#"(module (memory 1)
        (func i32.const 1 (@metadata.code.branch_hint "\01") if end))"#;
    let original = parse(text)?;
    let mut hints = None;
    for payload in wasmparser::Parser::new(0).parse_all(&original.wasm) {
        if let wasmparser::Payload::CustomSection(section) = payload? {
            if section.name() == "metadata.code.branch_hint" {
                assert!(hints.replace(section.data()).is_none());
            }
        }
    }
    // Function zero, offset three after the empty locals vector and const.
    assert_eq!(hints.unwrap(), &[1, 0, 1, 3, 1, 1]);
    let binary = r#"(module binary "\00asm\01\00\00\00")"#;
    assert_eq!(parse(binary)?.wasm, b"\0asm\x01\0\0\0");

    // Both revisions are valid alone. Stale source offsets must never be
    // silently dropped or transferred to the replacement module.
    let stale = Annotations::collect(&module(text)?, &mut text.as_bytes().to_vec(), None)?;
    let error = encode(binary, stale).unwrap_err();
    assert_eq!(error.message(), "branch hint outside a function body");
    assert_eq!(error.span().offset(), text.find("(@metadata").unwrap());
    Ok(())
}
