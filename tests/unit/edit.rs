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

#[test]
fn interleave_review_and_scheduler_respect_stack_and_window_boundaries() -> Result<()> {
    use crate::compiler::interleave::{apply_validated, Policy};
    use crate::source::tools::{hints, Tree};

    // Anonymous bindings keep offset-bearing custom sections out of the input.
    let module = |body: &str| {
        format!(
            "(module (func (result i32) i32.const 42)
            (func (local v128 v128 v128) {body}))"
        )
    };
    let encode = |text: &str| -> Result<Vec<u8>> {
        let bytes = wat::parse_str(text)?;
        compiler::validate_for_build(&bytes)?;
        Ok(bytes)
    };
    let first = "(local.set 0 (v128.not (i8x16.shuffle 0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 (local.get 0) (local.get 0))))";
    let x = "(local.set 0 (v128.not (local.get 0)))";
    let y = "(local.set 1 (v128.not (local.get 1)))";
    let z = "(local.set 2 (v128.not (local.get 2)))";
    let body = format!("{first}{}{}{}", x.repeat(5), y.repeat(6), z.repeat(6));
    let text = module(&body);
    let original = encode(&text)?;
    let ordered = module(&format!("{first}{y}{z}{}", format!("{x}{y}{z}").repeat(5)));
    let expected = encode(&ordered)?;
    assert_ne!(original, expected);
    assert_eq!(apply_validated(original.clone(), &Policy::Off)?, original);
    assert_eq!(apply_validated(original, &Policy::Auto)?, expected);
    let review = hints::review(&Tree::parse(&text)?, "chains.wat", false)?;
    assert_eq!(review.hints.len(), 1);
    let hint = &review.hints[0];
    assert_eq!(hint.code, "SIMD_INTERLEAVE");
    assert_eq!(&text[hint.span.start..hint.span.end], body);

    // Float slots exclude an otherwise eligible window in either the
    // signature or the locals. The vector slots stay numbered 0..2.
    for slots in ["(param v128 v128 v128 f32)", "(local v128 v128 v128 f32)"] {
        let mixed = text.replace("(local v128 v128 v128)", slots);
        let bytes = encode(&mixed)?;
        assert_eq!(apply_validated(bytes.clone(), &Policy::Auto)?, bytes);
        assert!(hints::review(&Tree::parse(&mixed)?, "mixed.wat", false)?
            .hints
            .is_empty());
    }

    // A name section emitted after code cancels even a tentative permutation.
    let named = text.replace("(func (local", "(func $chains (local");
    let bytes = encode(&named)?;
    assert_ne!(bytes, encode(&text)?);
    assert_eq!(apply_validated(bytes.clone(), &Policy::Auto)?, bytes);

    // The full stack is valid, but the first not borrows across a barrier.
    // The remaining 17 assignments cannot qualify on their own.
    let split = text.replacen(first, "local.get 0 nop v128.not local.set 0 ", 1);
    let original = encode(&split)?;
    assert_eq!(apply_validated(original.clone(), &Policy::Auto)?, original);
    assert!(hints::review(&Tree::parse(&split)?, "split.wat", false)?
        .hints
        .is_empty());

    // Assignment 257 cannot fill the third slot of the first wave.
    let full = module(&format!("{}{}{z}", x.repeat(128), y.repeat(128)));
    let bounded = module(&format!("{}{z}", format!("{x}{y}").repeat(128)));
    assert_eq!(
        apply_validated(encode(&full)?, &Policy::Width(3))?,
        encode(&bounded)?
    );
    Ok(())
}
