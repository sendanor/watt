use super::*;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::PathBuf;

struct Project(PathBuf);

impl Project {
    fn new() -> Result<Self> {
        let root = std::env::var_os("WATT_TEST_SCRATCH")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let id = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos();
        let dir = root
            .canonicalize()?
            .join(format!("watt-snapshot-{}-{id}", std::process::id()));
        fs::create_dir(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn captures_the_saved_source_closure_once_including_type_imports_and_inline_tests() -> Result<()> {
    let store = Project::new()?;
    let root = &store.0;
    for dir in ["app", "left", "right"] {
        fs::create_dir(root.join(dir))?;
    }
    let entry = Path::new("app/main.watt");
    let main = r#"(module
        (import "absent.watt" "noop" (func $noop))
        (import-source "../left/lib.watt" "answer" (func $answer (result i32)))
        (import-source "../right/lib.watt" "one" (func $one (result i32)))
        (func (export "main") (result i32) (test (args) (expect 42)) call $answer))"#;
    let left = r#"(module
        (import-source "./api.wat" "read" (type $Read (func (result i32))))
        (import-source "../right/lib.watt" "one" (func $one (result i32)))
        (func (export "answer") (type $Read) call $one i32.const 41 i32.add))"#;
    let right = r#"(module (func (export "one") (result i32) i32.const 1))"#;
    let api = r#"(module (func (export "read") (result i32) i32.const 0))"#;
    let mut expected = BTreeMap::new();
    for (name, text) in [
        ("app/main.watt", main),
        ("left/lib.watt", left),
        ("right/lib.watt", right),
        ("left/api.wat", api),
    ] {
        fs::write(root.join(name), text)?;
        expected.insert(name.to_owned(), text.as_bytes().to_vec());
    }
    let bytes = (main.len() + left.len() + right.len() + api.len()) as u64;
    let saved = capture(root, entry, 4, bytes)?;
    assert_eq!(saved.entry, "app/main.watt");
    assert_eq!(saved.files, expected);
    assert_eq!(saved.digest.len(), 64);
    fs::write(root.join("absent.watt"), [0xff])?;
    assert_eq!(saved, capture(root, entry, 5, bytes + 1)?);
    // The other edge to right/lib.watt already uses its canonical name.
    // Charge the library once, but seal the original spelling of each edge.
    let dotted = main.replace("../right/lib.watt", "../right/./lib.watt");
    fs::write(root.join(entry), &dotted)?;
    let alternate = capture(root, entry, 4, bytes + 2)?;
    let mut files = expected.clone();
    files.insert("app/main.watt".to_owned(), dotted.into_bytes());
    assert_eq!(alternate.files, files);
    assert_ne!(alternate.digest, saved.digest);
    fs::write(root.join(entry), main)?;
    for (count, budget, reason) in [
        (0, bytes, "file limit"),
        (3, bytes, "file limit"),
        (4, bytes - 1, "byte limit"),
    ] {
        let error = capture(root, entry, count, budget).unwrap_err();
        assert!(format!("{error:#}").contains(reason), "{error:#}");
    }
    fs::write(root.join(entry), main.replace("expect 42", "expect 43"))?;
    assert_ne!(saved.digest, capture(root, entry, 4, bytes)?.digest);
    fs::write(root.join(entry), main)?;
    fs::write(root.join("left/api.wat"), api.replace("const 0", "const 1"))?;
    assert_ne!(saved.digest, capture(root, entry, 4, bytes)?.digest);
    assert_eq!(saved.files, expected);
    fs::remove_file(root.join("left/api.wat"))?;
    let error = capture(root, entry, 4, bytes).unwrap_err();
    assert!(error.to_string().contains("left/api.wat"));
    Ok(())
}

#[test]
fn refuses_non_sources_traversal_and_links_at_every_boundary() -> Result<()> {
    let store = Project::new()?;
    let root = store.0.join("root");
    let entry = Path::new("main.watt");
    fs::create_dir_all(root.join(".git"))?;
    fs::create_dir(root.join("a"))?;
    for name in [
        "main.watt",
        "a\nb.wat",
        "a/b.wat",
        "a:b.wat",
        "a\\b.wat",
        ".git/config.watt",
        "secret.txt",
    ] {
        fs::write(root.join(name), "(module)")?;
    }
    fs::write(store.0.join("outside.watt"), "(module)")?;
    symlink(&root, store.0.join("alias"))?;
    symlink(&store.0, root.join("redirect"))?;
    symlink("../outside.watt", root.join("link.watt"))?;
    fs::write(store.0.join("hard.watt"), "(module)")?;
    fs::hard_link(store.0.join("hard.watt"), root.join("copy.watt"))?;
    assert!(capture(Path::new("relative"), entry, 1, 200).is_err());
    assert!(capture(&store.0.join("alias"), entry, 1, 200).is_err());
    assert!(capture(&root.join("../root"), entry, 1, 200).is_err());
    assert!(capture(&root, &root.join(entry), 1, 200).is_err());
    for name in [
        "",
        "./main.watt",
        "main.watt/",
        "a\nb.wat",
        "a//b.wat",
        "a/./b.wat",
        "a:b.wat",
        "a\\b.wat",
        ".git/config.watt",
        "secret.txt",
        "../outside.watt",
        "link.watt",
        "copy.watt",
        "redirect/outside.watt",
    ] {
        assert!(capture(&root, Path::new(name), 2, 200).is_err(), "{name:?}");
    }
    for path in [
        "../outside.watt",
        "./../outside.watt",
        "a/./../main.watt",
        "a/.//b.wat",
        "a/b.wat/.",
        ".git/./config.watt",
        "redirect/./outside.watt",
        "redirect/./../main.watt",
        "redirect/../main.watt",
        "link.watt",
        "redirect/outside.watt",
        ".git/config.watt",
        "secret.txt",
    ] {
        fs::write(
            root.join(entry),
            format!(r#"(module (import-source "{path}" "f" (func $f)))"#),
        )?;
        assert!(capture(&root, entry, 2, 200).is_err(), "{path}");
    }
    for invalid in [b"(".as_slice(), &[0xff]] {
        fs::write(root.join(entry), invalid)?;
        assert!(capture(&root, entry, 1, 200).is_err());
    }
    assert_eq!(fs::read(store.0.join("outside.watt"))?, b"(module)");
    assert_eq!(fs::read(store.0.join("hard.watt"))?, b"(module)");
    Ok(())
}

#[test]
fn sealing_rechecks_same_size_edits_replacements_and_disappearances() -> Result<()> {
    let store = Project::new()?;
    let dir = local::project(&store.0)?;
    let name = "main.watt";
    let file = store.0.join(name);
    let original = b"(module $a)";
    fs::write(&file, original)?;
    let seal = |stamp| {
        let inputs = BTreeMap::from([(name.to_owned(), (stamp, original.to_vec()))]);
        local::seal(&dir, name.to_owned(), inputs)
    };
    let before = fs::metadata(&file)?;
    fs::write(&file, b"(module $b)")?;
    let error = seal(before).unwrap_err();
    assert!(error.to_string().contains("source changed"));
    fs::write(&file, original)?;
    let old = fs::metadata(&file)?;
    fs::rename(&file, store.0.join("old.watt"))?;
    fs::write(&file, original)?;
    assert!(seal(old)
        .unwrap_err()
        .to_string()
        .contains("source changed"));
    let old = fs::metadata(&file)?;
    fs::remove_file(&file)?;
    assert!(seal(old)
        .unwrap_err()
        .to_string()
        .contains("recheck source"));
    Ok(())
}
