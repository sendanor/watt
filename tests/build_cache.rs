mod common;
use common::Project;
use sha2::{Digest, Sha256};
use std::fs::{self, File, FileTimes};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const ENTRY: &str = r#"(module
  (distinct $Count i32)
  (import-source "lib/step.watt" "step" (func $step (result i32)))
  (func (export "probe") (result i32)
    (test $stable (args) (expect 1))
    (call $step)))"#;
const LIBRARY: &str = r#"(module
  (import-source "base.watt" "base" (func $base (result i32)))
  (func (export "step") (result i32) (call $base)))"#;
const LEAF: &str = r#"(module (func (export "base") (result i32) (i32.const 1)))"#;

fn fixture(project: &Project) {
    project.put("main.watt", ENTRY);
    project.put("lib/step.watt", LIBRARY);
    project.put("lib/base.watt", LEAF);
}

fn command(project: &Project, cache: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_watt"));
    cmd.current_dir(&project.0)
        .env("WATT_BUILD_CACHE_DIR", cache)
        .env_remove("WATT_BUILD_CACHE_BYTES")
        .env_remove("WATT_TEST_CACHE_DIR")
        .env_remove("WATT_TEST_CACHE_BYTES")
        .stderr(Stdio::piped())
        .stdout(Stdio::piped());
    cmd
}

fn build(project: &Project, cache: &Path, output: &str) -> Command {
    let mut cmd = command(project, cache);
    cmd.args(["build", "main.watt", "-o", output]);
    cmd
}

fn expect(output: Output, status: i32, stderr: &str) -> String {
    let err = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(status), "{err}");
    assert!(err.contains(stderr), "expected {stderr:?}, got {err:?}");
    assert!(output.stdout.is_empty(), "{:?}", output.stdout);
    err.into_owned()
}

fn entries(cache: &Path) -> Vec<PathBuf> {
    cache
        .join("watt-build-v1")
        .read_dir()
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|p| p.extension().is_some_and(|ext| ext == "entry"))
        .collect()
}

#[test]
fn stripped_typed_output_never_becomes_a_cached_build() {
    let p = Project::new("strip-cache");
    let store = Project::new("strip-cache-store");
    let source = include_str!("strip-custom.wat.txt").replacen(
        "(module",
        "(module (distinct $Count i32)",
        1,
    );
    p.put("main.watt", &source);
    let compile = |options: &[&str], status| {
        expect(
            build(&p, &store.0, "out.wasm")
                .args(options)
                .output()
                .unwrap(),
            0,
            status,
        );
        p.read("out.wasm")
    };
    let stripped = compile(&["--strip-custom"], "build cache: miss");
    let full = compile(&[], "build cache: hit");
    assert!(full.len() > stripped.len());
    assert_eq!(
        stripped,
        compile(
            &["--strip-custom", "--verify-cache"],
            "build cache: verified"
        )
    );
    assert_eq!(full, compile(&[], "build cache: hit"));
    assert_eq!(entries(&store.0).len(), 1);
}

#[test]
fn build_cache_uses_the_confined_content_snapshot() {
    let first = Project::new("build-cache-first");
    let other = Project::new("build-cache-other");
    let store = Project::new("build-cache-shared");
    fixture(&first);
    fixture(&other);
    let at = &store.0;
    let cli = |project| build(project, at, "out.wasm");
    expect(cli(&first).output().unwrap(), 0, "build cache: miss");
    let original = first.read("out.wasm");
    expect(cli(&first).output().unwrap(), 0, "build cache: hit");
    expect(cli(&other).output().unwrap(), 0, "build cache: hit");
    assert_eq!(other.read("out.wasm"), original);
    // A cached artifact still depends on the files used to form its key.
    for mode in [None, Some("--verify-cache"), Some("--no-cache")] {
        let mut cmd = build(&first, at, "lib/base.watt");
        cmd.args(mode);
        expect(cmd.output().unwrap(), 2, "refusing to overwrite input");
        assert_eq!(first.read("lib/base.watt"), LEAF.as_bytes());
    }
    assert_eq!(entries(at).len(), 1);
    expect(
        cli(&first).arg("--verify-cache").output().unwrap(),
        0,
        "build cache: verified",
    );
    expect(
        cli(&first).arg("--no-cache").output().unwrap(),
        0,
        "build cache: bypass",
    );
    let leaf = first.0.join("lib/base.watt");
    let before = leaf.metadata().unwrap();
    first.put("lib/base.watt", &LEAF.replace("const 1", "const 2"));
    File::options()
        .write(true)
        .open(&leaf)
        .unwrap()
        .set_times(FileTimes::new().set_modified(before.modified().unwrap()))
        .unwrap();
    let after = leaf.metadata().unwrap();
    assert_eq!(
        (after.len(), after.modified().unwrap()),
        (before.len(), before.modified().unwrap())
    );
    expect(cli(&first).output().unwrap(), 0, "build cache: miss");
    let changed = first.read("out.wasm");
    assert_ne!(changed, original);
    assert!(first
        .cli(&["run", "out.wasm", "--invoke", "probe"], 0)
        .contains('2'));
    expect(cli(&other).output().unwrap(), 0, "build cache: hit");
    assert_eq!(other.read("out.wasm"), original);

    fs::remove_file(&leaf).unwrap();
    let err = expect(cli(&first).output().unwrap(), 2, "lib/base.watt");
    assert!(!err.contains("build cache: hit"));
    assert_eq!(first.read("out.wasm"), changed);
    first.put("lib/base.watt", LEAF);

    // Semantic settings and test inputs can affect acceptance even when
    // the successful production artifact is the same.
    let err = expect(
        cli(&first).env("WATT_COMPILER_FUEL", "1").output().unwrap(),
        2,
        "WATT_COMPILER_FUEL",
    );
    assert!(!err.contains("build cache: hit"));
    first.put("main.watt", &ENTRY.replace("expect 1", "expect 2"));
    expect(cli(&first).output().unwrap(), 0, "build cache: miss");
    assert_eq!(first.read("out.wasm"), original);
    assert!(first.cli(&["test", "main.watt"], 1).contains("FAIL"));
    first.put("main.watt", &ENTRY.replace("expect 1", "expect broken"));
    let err = expect(cli(&first).output().unwrap(), 2, "byte");
    assert!(!err.contains("build cache: hit"));
    assert_eq!(first.read("out.wasm"), original);

    first.put(
        "main.watt",
        &ENTRY.replacen("(module", "(module (runtime-assertions off)", 1),
    );
    expect(cli(&first).output().unwrap(), 0, "build cache: miss");
    expect(cli(&first).output().unwrap(), 0, "build cache: hit");
    assert_eq!(first.read("out.wasm"), original);
}

#[test]
fn build_cache_distinguishes_unset_and_explicit_memory_grants() {
    let p = Project::new("build-cache-memory-grant");
    let store = Project::new("build-cache-memory-grant-storage");
    fixture(&p);
    let cli = || {
        let mut cmd = build(&p, &store.0, "out.wasm");
        cmd.env_remove("WATT_MEMORY_BYTES")
            .env_remove("WATT_TABLE_ELEMENTS");
        cmd
    };
    expect(cli().output().unwrap(), 0, "build cache: miss");
    let original = p.read("out.wasm");
    let denied = expect(
        cli().env("WATT_MEMORY_BYTES", "1").output().unwrap(),
        2,
        "memory",
    );
    assert!(!denied.contains("build cache: hit"));
    assert_eq!(p.read("out.wasm"), original);
    expect(cli().output().unwrap(), 0, "build cache: hit");
    assert_eq!(p.read("out.wasm"), original);
}

#[test]
fn typed_leaf_keeps_the_entry_bindings_and_tests_on_cache_hits() {
    let p = Project::new("typed-leaf");
    let store = Project::new("typed-leaf-cache");
    fixture(&p);
    // The dependency at the end of the chain selects the typed compiler.
    // The entry's decoded import path and test case must survive that switch.
    let entry = ENTRY
        .replace("(distinct $Count i32)", "")
        .replace("lib/", r"l\69b/");
    let leaf = LEAF.replace("(module", "(module (distinct $Count i32)");
    p.put("main.watt", &entry);
    p.put("lib/base.watt", &leaf);
    let cli = || build(&p, &store.0, "out.wasm");
    expect(cli().output().unwrap(), 0, "build cache: miss");
    let original = p.read("out.wasm");
    expect(cli().output().unwrap(), 0, "build cache: hit");
    assert_eq!(p.read("out.wasm"), original);
    assert!(p
        .cli(&["test", "main.watt", "--no-cache"], 0)
        .contains("PASS test_probe@stable"));

    p.put("lib/base.watt", &leaf.replace("const 1", "const 2"));
    expect(cli().output().unwrap(), 0, "build cache: miss");
    let changed = p.read("out.wasm");
    assert_ne!(original, changed);
    assert!(p
        .cli(&["test", "main.watt", "--no-cache"], 1)
        .contains("FAIL test_probe@stable"));
    p.put("main.watt", &entry.replace("expect 1", "expect invalid"));
    let error = expect(cli().output().unwrap(), 2, "byte");
    assert!(!error.contains("build cache: hit"));
    assert_eq!(p.read("out.wasm"), changed);
    p.put("main.watt", &entry);
    p.put("lib/base.watt", &leaf);
    expect(cli().output().unwrap(), 0, "build cache: hit");
    assert_eq!(p.read("out.wasm"), original);
}

#[test]
fn build_cache_repairs_corruption_and_bounds_concurrent_writes() {
    let project = Project::new("build-cache-concurrent");
    let store = Project::new("build-cache-bounded");
    fixture(&project);
    let at = &store.0;
    let bounded = |output| {
        let mut cmd = build(&project, at, output);
        cmd.env("WATT_BUILD_CACHE_BYTES", "4096");
        cmd
    };

    let first = bounded("one.wasm").spawn().unwrap();
    let second = bounded("two.wasm").spawn().unwrap();
    let statuses =
        [first, second].map(|child| expect(child.wait_with_output().unwrap(), 0, "build cache: "));
    assert!(statuses
        .iter()
        .any(|message| message.contains("build cache: miss")));
    let original = project.read("one.wasm");
    assert_eq!(project.read("two.wasm"), original);
    let paths = entries(at);
    assert_eq!(paths.len(), 1);
    let path = &paths[0];
    let blob = fs::read(path).unwrap();

    let mut broken = blob.clone();
    *broken.last_mut().unwrap() ^= 1;
    fs::write(path, broken).unwrap();
    store.put("watt-build-v1/pending", "interrupted write");
    expect(
        bounded("one.wasm").output().unwrap(),
        0,
        "build cache: miss",
    );
    assert!(!at.join("watt-build-v1/pending").exists());
    assert_eq!(project.read("one.wasm"), original);
    assert_eq!(fs::read(path).unwrap(), blob);

    let wrong =
        wat::parse_str("(module (func (export \"probe\") (result i32) i32.const 99))").unwrap();
    let mut valid_but_wrong = blob[..32].to_vec();
    valid_but_wrong.extend(Sha256::digest(&wrong));
    valid_but_wrong.extend(wrong);
    fs::write(path, valid_but_wrong).unwrap();
    expect(
        bounded("one.wasm").arg("--verify-cache").output().unwrap(),
        2,
        "verification mismatch",
    );
    assert_eq!(project.read("one.wasm"), original);
    expect(bounded("one.wasm").output().unwrap(), 0, "build cache: hit");
    assert_eq!(project.read("one.wasm"), original);

    project.put("lib/base.watt", &LEAF.replace("const 1", "const 3"));
    expect(
        bounded("two.wasm").output().unwrap(),
        0,
        "build cache: miss",
    );
    assert_eq!(entries(at).len(), 1);
    assert!(!path.exists());
    assert_ne!(project.read("two.wasm"), original);
}

#[test]
fn cache_controls_keep_other_native_paths_fresh() {
    let project = Project::new("build-cache-arguments");
    let store = Project::new("build-cache-unused");
    fixture(&project);
    let at = &store.0;
    expect(
        build(&project, at, "out.wasm")
            .args(["--no-cache", "--verify-cache"])
            .output()
            .unwrap(),
        2,
        "cannot combine",
    );
    expect(
        build(&project, at, "out.wasm")
            .arg("--verify-cache")
            .env_remove("WATT_BUILD_CACHE_DIR")
            .output()
            .unwrap(),
        2,
        "requires WATT_BUILD_CACHE_DIR",
    );
    expect(
        build(&project, at, "out.wasm")
            .arg("--verify-cache")
            .arg("--require-verified")
            .output()
            .unwrap(),
        2,
        "for ordinary builds",
    );
    expect(
        build(&project, at, "out.wasm")
            .env("WATT_BUILD_CACHE_DIR", "relative")
            .output()
            .unwrap(),
        2,
        "must be absolute",
    );
    expect(
        build(&project, at, "out.wasm")
            .env("WATT_BUILD_CACHE_BYTES", "bad")
            .output()
            .unwrap(),
        2,
        "WATT_BUILD_CACHE_BYTES",
    );
    expect(
        build(&project, &project.0, "out.wasm").output().unwrap(),
        0,
        "directories overlap",
    );
    assert!(!project.0.join("watt-build-v1").exists());

    project.put("plain.wat", "(module)");
    expect(
        command(&project, at)
            .args(["build", "plain.wat", "-o", "plain.wasm"])
            .output()
            .unwrap(),
        0,
        "build cache: bypass (seed compiler)",
    );
    let test = command(&project, at)
        .args(["test", "main.watt", "--coverage"])
        .output()
        .unwrap();
    assert_eq!(
        test.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&test.stderr)
    );
    let stdout = String::from_utf8_lossy(&test.stdout);
    assert!(stdout.contains("PASS test_probe@stable"), "{stdout}");
    assert!(stdout.contains("PASS coverage 1/1"), "{stdout}");
    assert!(test.stderr.is_empty());
    assert!(!at.join("watt-build-v1").exists());
}

#[test]
fn build_cache_storage_failures_leave_fresh_builds_available() {
    let project = Project::new("build-cache-storage-errors");
    let store = Project::new("build-cache-storage-errors-local");
    fixture(&project);
    let at = &store.0;
    let compile = || build(&project, at, "out.wasm");
    let fresh = compile()
        .env_remove("WATT_BUILD_CACHE_DIR")
        .output()
        .unwrap();
    assert!(fresh.status.success() && fresh.stderr.is_empty());
    let original = project.read("out.wasm");
    expect(compile().output().unwrap(), 0, "build cache: miss");
    let record = entries(at).remove(0);
    let bytes = fs::read(&record).unwrap();
    let namespace = record.parent().unwrap();
    let lock = namespace.join("lock");
    fs::remove_file(&lock).unwrap();
    fs::create_dir(&lock).unwrap();
    expect(compile().output().unwrap(), 0, "invalid cache lock");
    assert_eq!(project.read("out.wasm"), original);
    fs::remove_dir(&lock).unwrap();

    let pending = namespace.join("pending");
    fs::create_dir(&pending).unwrap();
    fs::write(&record, b"truncated").unwrap();
    let err = expect(compile().output().unwrap(), 0, "build cache: miss");
    assert!(err.contains("build cache: bypass"));
    assert_eq!(project.read("out.wasm"), original);
    assert_eq!(fs::read(&record).unwrap(), b"truncated");

    let wrong = wat::parse_str("(module)").unwrap();
    let mut forged = bytes[..32].to_vec();
    forged.extend(Sha256::digest(&wrong));
    forged.extend(wrong);
    fs::write(&record, &forged).unwrap();
    // A readable record with a valid checksum still must not serve a hit
    // while the cache cannot reliably invalidate it.
    let writable = fs::metadata(&record).unwrap().permissions();
    let mut readonly = writable.clone();
    readonly.set_readonly(true);
    fs::set_permissions(&record, readonly).unwrap();
    let output = build(&project, at, "read-only.wasm").output();
    fs::set_permissions(&record, writable).unwrap();
    expect(
        output.unwrap(),
        0,
        "build cache: bypass (cache record is read-only)",
    );
    assert_eq!(project.read("read-only.wasm"), original);
    assert_eq!(fs::read(&record).unwrap(), forged);

    let err = expect(
        compile().arg("--verify-cache").output().unwrap(),
        2,
        "verification mismatch",
    );
    assert!(err.contains("build cache: bypass"));
    assert_eq!(project.read("out.wasm"), original);
    assert!(!record.exists());
    fs::remove_dir(&pending).unwrap();

    fs::create_dir(&record).unwrap();
    let err = expect(compile().output().unwrap(), 0, "build cache: miss");
    assert!(err.contains("build cache: bypass"));
    assert!(record.is_dir());
    assert!(!pending.exists());
    assert_eq!(project.read("out.wasm"), original);
}

#[test]
fn seed_inline_tests_check_type_only_dependencies_even_with_a_build_cache() {
    let p = Project::new("cached-signature");
    let store = Project::new("cached-signature-store");
    fixture(&p);
    p.put(
        "lib/step.watt",
        &LIBRARY.replace("(call $base)", "(effects) (call $base)"),
    );
    // Only the signature is shared. The library returns 1, our implementation 42.
    p.put(
        "main.watt",
        r#"(module
          (import-source "lib/step.watt" "step" (type $T (func (result i32))))
          (func (export "probe") (type $T)
            (test $local (args) (expect 42))
            i32.const 42))"#,
    );
    let run = || {
        command(&p, &store.0)
            .args(["test", "main.watt"])
            .output()
            .unwrap()
    };
    let out = run();
    assert!(out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("build cache: bypass (seed compiler)"));
    assert_eq!(out.stdout, b"PASS test_probe@local (1)\n");

    // Changing only the transitive dependency must invalidate the signature check.
    p.put("lib/base.watt", &LEAF.replace("i32", "i64"));
    expect(run(), 2, "incompatible signature");
    assert!(!store.0.join("watt-build-v1").exists());
}

#[test]
fn interleave_applies_after_every_cache_path_without_replacing_the_entry() {
    let p = Project::new("interleave-cache");
    let store = Project::new("interleave-store");
    p.put(
        "main.watt",
        r#"(module (distinct $Count i32)
        (func (export "main") (result i32) (local $x i32) (local $y i32)
          (local.set $x (i32.const 20))
          (local.set $x (i32.add (local.get $x) (i32.const 1)))
          (local.set $y (i32.const 21))
          (i32.add (local.get $x) (local.get $y))))"#,
    );
    let compile = |options: &[&str], status| {
        expect(
            build(&p, &store.0, "out.wasm")
                .args(options)
                .output()
                .unwrap(),
            0,
            status,
        );
        p.read("out.wasm")
    };
    let scheduled = compile(&["--interleave=3"], "build cache: miss");
    let plain = compile(&[], "build cache: hit");
    assert_ne!(scheduled, plain);
    assert_eq!(compile(&["--interleave=3"], "build cache: hit"), scheduled);
    assert_eq!(
        compile(
            &["--interleave=3", "--verify-cache"],
            "build cache: verified"
        ),
        scheduled
    );
    assert_eq!(
        compile(&["--interleave=3", "--no-cache"], "build cache: bypass"),
        scheduled
    );
    assert_eq!(compile(&["--interleave=off"], "build cache: hit"), plain);
    assert_eq!(entries(&store.0).len(), 1);
}

#[test]
fn interleave_auto_and_off_share_the_unscheduled_simd_cache_entry() {
    let p = Project::new("interleave-simd");
    let automatic = Project::new("interleave-simd-auto");
    let disabled = Project::new("interleave-simd-off");
    // The distinct declaration selects the cacheable typed frontend.
    // Three independent SIMD chains of depth six qualify for auto.
    let mut body = String::new();
    for (local, step) in [("$x", 1), ("$y", 2), ("$z", 4)] {
        let update = format!(
            "(local.set {local} (i32x4.add (local.get {local}) (v128.const i32x4 {step} 0 0 0)))\n"
        );
        body.push_str(&update.repeat(6));
    }
    p.put(
        "main.watt",
        &format!(
            r#"(module (distinct $Count i32)
              (func (export "main") (result i32) (local $x v128) (local $y v128) (local $z v128)
                {body}
                (i32x4.extract_lane 0
                  (i32x4.add (local.get $x) (i32x4.add (local.get $y) (local.get $z))))))"#
        ),
    );
    let compile = |store: &Project, options: &[&str], status: &str| {
        p.put("out.wasm", "unpublished");
        let output = build(&p, &store.0, "out.wasm")
            .args(options)
            .output()
            .unwrap();
        assert_eq!(expect(output, 0, status).trim_end(), status, "{options:?}");
        p.read("out.wasm")
    };
    let scheduled = compile(&automatic, &["--interleave=auto"], "build cache: miss");
    assert_eq!(p.cli(&["run", "out.wasm"], 0), "42\n");
    let plain = compile(&disabled, &["--interleave=off"], "build cache: miss");
    assert_eq!(p.cli(&["run", "out.wasm"], 0), "42\n");
    assert_ne!(scheduled, plain);

    // Even the cold automatic build must publish the unscheduled module
    // under the same key as the cold serial build.
    let record = |store: &Project| {
        let files = entries(&store.0);
        assert_eq!(files.len(), 1);
        fs::read(&files[0]).unwrap()
    };
    let canonical = record(&automatic);
    assert_eq!(canonical, record(&disabled));
    assert_eq!(&canonical[32..64], &Sha256::digest(&plain)[..]);
    assert_eq!(&canonical[64..], plain.as_slice());

    let hit = "build cache: hit";
    assert_eq!(compile(&automatic, &["--interleave=off"], hit), plain);
    assert_eq!(compile(&automatic, &["--interleave=1"], hit), plain);
    assert_eq!(compile(&disabled, &[], hit), plain);
    assert_eq!(compile(&disabled, &["--interleave=auto"], hit), scheduled);
    assert_eq!(compile(&disabled, &["--interleave=3"], hit), scheduled);
    assert_eq!(
        compile(&disabled, &["--verify-cache"], "build cache: verified"),
        plain
    );
    assert_eq!(
        compile(
            &disabled,
            &["--interleave=auto", "--verify-cache"],
            "build cache: verified"
        ),
        scheduled
    );
    assert_eq!(
        compile(
            &automatic,
            &["--interleave=auto", "--no-cache"],
            "build cache: bypass (disabled)"
        ),
        scheduled
    );
    assert_eq!(record(&automatic), canonical);
    assert_eq!(record(&disabled), canonical);
}

fn typed_target_cache(field: &str, malformed: &str, denied: &str) {
    let p = Project::new("typed-target-cache");
    let store = Project::new("typed-target-store");
    fixture(&p);
    // Keep an inline case to exercise production output from test extraction.
    let entry = |field: &str| ENTRY.replace("(func (export", &format!("{field} (func (export"));
    p.put("main.watt", &entry(field));
    let compile = |options: &[&str], status| {
        expect(
            build(&p, &store.0, "out.wasm")
                .args(options)
                .output()
                .unwrap(),
            0,
            status,
        );
        p.read("out.wasm")
    };
    let bytes = compile(&[], "build cache: miss");
    assert_eq!(compile(&[], "build cache: hit"), bytes);
    assert_eq!(compile(&["--verify-cache"], "build cache: verified"), bytes);
    assert_eq!(compile(&["--no-cache"], "build cache: bypass"), bytes);
    assert_eq!(compile(&["--interleave=3"], "build cache: hit"), bytes);
    p.cli(&["check", "main.watt"], 0);
    p.cli(&["check", "out.wasm"], 0);
    for file in ["main.watt", "out.wasm"] {
        let error = p.cli(&["run", file, "--invoke", "probe"], 2);
        assert!(error.contains(denied), "{error}");
    }
    let test = command(&p, &store.0)
        .args(["test", "main.watt"])
        .output()
        .unwrap();
    expect(test, 2, denied);
    p.put("main.watt", &entry(malformed));
    let failure = build(&p, &store.0, "out.wasm").output().unwrap();
    let error = expect(failure, 2, "main.watt");
    assert!(!error.contains("build cache: hit"));
    assert_eq!(p.read("out.wasm"), bytes);
    assert_eq!(entries(&store.0).len(), 1);
}

#[test]
fn typed_cache_keeps_wide_and_exception_targets_out_of_execution() {
    typed_target_cache(
        "(memory i64 1 2)",
        "(memory i64 2 1)",
        "memory64 is not supported",
    );
    typed_target_cache(
        "(tag $failure (param i32))",
        "(tag $failure (result i32))",
        "exception handling is not supported",
    );
}

#[test]
fn typed_cache_keeps_relaxed_vectors_out_of_execution() {
    typed_target_cache(
        "(func (param v128 v128) (result v128) local.get 0 local.get 1 i8x16.relaxed_swizzle)",
        "(func (param v128 i32) (result v128) local.get 0 local.get 1 i8x16.relaxed_swizzle)",
        "relaxed SIMD",
    );
}

#[test]
fn typed_cache_keeps_shared_memory_targets_out_of_execution() {
    typed_target_cache(
        "(memory 1 1 shared)",
        "(memory 1 shared)",
        "threads must be enabled",
    );
}

#[test]
fn typed_cache_keeps_gc_relaxed_and_table64_targets_out_of_execution() {
    typed_target_cache(
        "(type $S (struct (field i32))) (func i32.const 1 struct.new $S drop)",
        "(type $S (struct (field i32))) (func i64.const 1 struct.new $S drop)",
        "GC is not supported",
    );
    typed_target_cache(
        "(func (param v128 v128) local.get 0 local.get 1 i8x16.relaxed_swizzle drop)",
        "(func (param v128 i32) local.get 0 local.get 1 i8x16.relaxed_swizzle drop)",
        "relaxed SIMD is not supported",
    );
    typed_target_cache(
        "(table i64 1 2 funcref)",
        "(table i64 2 1 funcref)",
        "table64 is not supported",
    );
}
