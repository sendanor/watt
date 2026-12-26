mod common;
use common::Project;
use std::fs::{self, File, FileTimes};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const ENTRY: &str = r#"(module
  (distinct $Count i32)
  (import-source "lib/number.watt" "number" (func $number (result i32)))
  (func (export "probe") (result i32)
    (test $known (args) (expect 7))
    (call $number)))"#;
const LEAF: &str = r#"(module (func (export "number") (result i32) (i32.const 7)))"#;

fn command(project: &Project, store: &Project) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_watt"));
    command
        .current_dir(&project.0)
        .env("WATT_BUILD_CACHE_DIR", &store.0)
        .env_remove("WATT_BUILD_CACHE_BYTES")
        .env_remove("WATT_TEST_CACHE_DIR")
        .env_remove("WATT_TEST_FUEL");
    command
}

fn result(output: Output, status: i32) -> (String, String) {
    let err = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(status), "{err}");
    (String::from_utf8(output.stdout).unwrap(), err.into_owned())
}

fn test(project: &Project, store: &Project, extra: &[&str], status: i32) -> (String, String) {
    result(
        command(project, store)
            .args(["test", "main.watt"])
            .args(extra)
            .output()
            .unwrap(),
        status,
    )
}

fn count(store: &Path) -> usize {
    fs::read_dir(store.join("watt-build-v1"))
        .unwrap()
        .filter(|entry| {
            entry
                .as_ref()
                .unwrap()
                .path()
                .extension()
                .is_some_and(|ext| ext == "entry")
        })
        .count()
}

fn artifact_record(store: &Project) -> PathBuf {
    let namespace = store.0.join("watt-build-v1");
    fs::read_dir(namespace)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|ext| ext == "entry"))
        .unwrap()
}

#[test]
fn native_source_tests_reuse_artifacts_and_run_fresh_on_every_hit() {
    let project = Project::new("source-test-artifacts");
    let store = Project::new("source-test-artifact-store");
    project.put("main.watt", ENTRY);
    project.put("lib/number.watt", LEAF);
    let no_cache = test(&project, &store, &["--no-cache"], 0);
    assert!(no_cache.1.contains("build cache: bypass"));
    assert!(!store.0.join("watt-build-v1").exists());

    for (flags, reason) in [
        (&[][..], "miss"),
        (&[][..], "hit"),
        (&["--verify-cache"][..], "verified"),
    ] {
        let (out, err) = test(&project, &store, flags, 0);
        assert!(err.contains(&format!("build cache: {reason}")), "{err}");
        assert_eq!(out, no_cache.0);
    }
    assert_eq!(count(&store.0), 1);

    // Keep both size and mtime identical. The linked implementation changes,
    // so the test fails even on the next compilation-artifact hit.
    let path = project.0.join("lib/number.watt");
    let before = path.metadata().unwrap();
    project.put("lib/number.watt", &LEAF.replace("const 7", "const 8"));
    File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_times(FileTimes::new().set_modified(before.modified().unwrap()))
        .unwrap();
    let after = path.metadata().unwrap();
    assert_eq!(
        (after.len(), after.modified().unwrap()),
        (before.len(), before.modified().unwrap())
    );
    for reason in ["miss", "hit"] {
        let (out, err) = test(&project, &store, &[], 1);
        assert!(err.contains(&format!("build cache: {reason}")), "{err}");
        assert!(out.contains("FAIL"));
    }

    // Only the expectation changes. The implementation is unchanged and
    // the new suite still needs its own entry.
    project.put("main.watt", &ENTRY.replace("expect 7", "expect 8"));
    let (out, err) = test(&project, &store, &[], 0);
    assert!(err.contains("build cache: miss"), "{err}");
    assert_eq!(out, no_cache.0);
    let (_, err) = result(
        command(&project, &store)
            .env("WATT_TEST_FUEL", "1")
            .args(["test", "main.watt"])
            .output()
            .unwrap(),
        2,
    );
    assert!(
        err.contains("build cache: hit") && err.contains("all fuel consumed"),
        "{err}"
    );
    assert_eq!(count(&store.0), 3);

    fs::remove_file(path).unwrap();
    let (_, err) = test(&project, &store, &[], 2);
    assert!(
        err.contains("lib/number.watt") && !err.contains("build cache: hit"),
        "{err}"
    );
}

#[test]
fn measured_and_open_source_tests_stay_out_of_the_artifact_cache() {
    let project = Project::new("source-test-fresh");
    let store = Project::new("source-test-fresh-store");
    project.put("main.watt", ENTRY);
    project.put("lib/number.watt", LEAF);
    test(&project, &store, &["--coverage"], 0);
    test(&project, &store, &["--report", "tests.json"], 0);
    assert!(project.read("tests.json").starts_with(b"{"));
    test(&project, &store, &["--emit-wasm", "-o", "suite.wasm"], 0);
    assert!(!store.0.join("watt-build-v1").exists());

    project.put("main.watt", &format!(";; @coverage lines >= 100%\n{ENTRY}"));
    let (_, err) = test(&project, &store, &[], 0);
    assert!(
        err.contains("build cache: bypass (required coverage)"),
        "{err}"
    );
    assert!(!store.0.join("watt-build-v1").exists());

    project.put(
        "main.watt",
        &ENTRY.replace("import-source \"lib/number.watt\"", "import \"host\""),
    );
    let (_, err) = test(&project, &store, &[], 2);
    assert!(
        err.contains("outside the cache profile") && err.contains("target instantiation failed"),
        "{err}"
    );
    assert_eq!(count(&store.0), 0);
}

#[test]
fn a_malformed_bundle_is_rebuilt_and_cannot_replace_the_production_module() {
    use sha2::{Digest, Sha256};

    let project = Project::new("source-test-record-integrity");
    let store = Project::new("source-test-record-integrity-store");
    project.put("main.watt", ENTRY);
    project.put("lib/number.watt", LEAF);
    let pass = test(&project, &store, &[], 0).0;
    let record = artifact_record(&store);
    let correct = fs::read(&record).unwrap();
    let malformed = u64::MAX.to_le_bytes();
    let mut blob = correct[..32].to_vec();
    blob.extend(Sha256::digest(malformed));
    blob.extend(malformed);
    fs::write(&record, blob).unwrap();
    let (out, err) = test(&project, &store, &[], 0);
    assert!(err.contains("build cache: miss"), "{err}");
    assert_eq!(out, pass);
    assert_eq!(fs::read(record).unwrap(), correct);

    let (_, err) = result(
        command(&project, &store)
            .args(["build", "main.watt", "-o", "target.wasm"])
            .output()
            .unwrap(),
        0,
    );
    assert!(err.contains("build cache: miss"), "{err}");
    let (suite, rest) = artifact_bytes(&correct[64..]);
    let (target, _) = artifact_bytes(rest);
    test(
        &project,
        &store,
        &["--emit-wasm", "-o", "fresh-tests.wasm"],
        0,
    );
    assert_eq!(project.read("fresh-tests.wasm"), suite);
    assert_eq!(project.read("target.wasm"), target);
    assert_eq!(count(&store.0), 2);
    assert_eq!(
        project.cli(&["run", "target.wasm", "--invoke", "probe"], 0),
        "7\n"
    );
    assert_eq!(test(&project, &store, &[], 0).0, pass);
}

#[cfg(unix)]
#[test]
fn a_read_only_test_bundle_cannot_hide_a_failing_case_after_verification() {
    use std::{io::ErrorKind, os::unix::fs::PermissionsExt};

    let project = Project::new("source-test-read-only");
    let passing_store = Project::new("source-test-read-only-pass");
    let store = Project::new("source-test-read-only-fail");
    project.put("main.watt", ENTRY);
    project.put("lib/number.watt", LEAF);
    test(&project, &passing_store, &[], 0);
    let stale = fs::read(artifact_record(&passing_store)).unwrap();

    project.put("main.watt", &ENTRY.replace("expect 7", "expect 8"));
    let (fresh, _) = test(&project, &store, &[], 1);
    let record = artifact_record(&store);
    let correct = fs::read(&record).unwrap();
    let mut wrong_bundle = correct[..32].to_vec();
    // Keep the correct key and the other bundle's valid payload checksum.
    wrong_bundle.extend_from_slice(&stale[32..]);
    fs::write(&record, &wrong_bundle).unwrap();

    let namespace = record.parent().unwrap();
    let access_probe = namespace.join("probe");
    let original_mode = fs::metadata(namespace).unwrap().permissions();
    fs::set_permissions(&record, fs::Permissions::from_mode(0o400)).unwrap();
    fs::set_permissions(namespace, fs::Permissions::from_mode(0o500)).unwrap();
    let access = fs::write(&access_probe, []).and_then(|_| fs::remove_file(&access_probe));
    let verification = command(&project, &store)
        .args(["test", "main.watt", "--verify-cache"])
        .output();
    fs::set_permissions(namespace, original_mode).unwrap();

    let (output, error) = result(verification.unwrap(), 2);
    assert!(output.is_empty(), "{output}");
    assert!(error.contains("verification mismatch"), "{error}");
    if let Err(access) = access {
        assert_eq!(access.kind(), ErrorKind::PermissionDenied);
        assert!(error.contains("could not discard"), "{error}");
        assert!(
            error.contains("use --no-cache and clear the cache"),
            "{error}"
        );
        assert_eq!(fs::read(&record).unwrap(), wrong_bundle);
        let (output, error) = test(&project, &store, &[], 1);
        assert_eq!(output, fresh);
        assert!(error.contains("cache record is read-only"), "{error}");
        assert_eq!(fs::read(&record).unwrap(), wrong_bundle);
    } else {
        // Privileged runs can replace the record even in a 0500 directory.
        assert_eq!(fs::read(&record).unwrap(), correct);
        assert_eq!(test(&project, &store, &[], 1).0, fresh);
    }
}

fn artifact_bytes(record: &[u8]) -> (&[u8], &[u8]) {
    let (length, rest) = record.split_first_chunk().unwrap();
    let size = usize::try_from(u64::from_le_bytes(*length)).unwrap();
    rest.split_at(size)
}

#[cfg(unix)]
#[test]
fn development_launcher_keeps_cache_settings_private_and_can_run_fresh() {
    let project = Project::new("source-cache-launcher");
    let cache_home = Project::new("source-cache-launcher-home");
    project.put(
        "fake-watt.sh",
        "#!/bin/sh\nprintf '%s\\n' \"$WATT_BUILD_CACHE_DIR\" \"$WATT_TEST_CACHE_DIR\" \"$1\" \"$2\"\n",
    );
    use std::os::unix::fs::PermissionsExt;
    let fake = project.0.join("fake-watt.sh");
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o700)).unwrap();
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/dev-watt.sh");
    let invoke = || {
        let mut cmd = Command::new("sh");
        cmd.current_dir(&project.0)
            .arg(&script)
            .env("WATT", &fake)
            .env("XDG_CACHE_HOME", &cache_home.0)
            .env_remove("WATT_BUILD_CACHE_DIR")
            .env_remove("WATT_TEST_CACHE_DIR");
        cmd
    };
    let default = cache_home.0.join("watt");
    let (fresh, err) = result(
        invoke()
            .args(["--fresh", "test", "my source.watt"])
            .env("WATT_BUILD_CACHE_DIR", "disabled for QA")
            .env("WATT_TEST_CACHE_DIR", "disabled for QA")
            .output()
            .unwrap(),
        0,
    );
    assert!(err.is_empty());
    assert_eq!(fresh, "\n\ntest\nmy source.watt\n");
    assert!(!default.exists());

    for flag in ["--no-cache", "--coverage", "--report"] {
        let (bypass, err) = result(
            invoke()
                .args(["test", "my source.watt", flag])
                .output()
                .unwrap(),
            0,
        );
        assert!(err.is_empty());
        assert_eq!(bypass, "\n\ntest\nmy source.watt\n");
        assert!(!default.exists());
    }

    let (regular, err) = result(
        invoke().args(["build", "my source.watt"]).output().unwrap(),
        0,
    );
    assert!(err.is_empty());
    assert_eq!(
        regular,
        format!("{0}\n{0}\nbuild\nmy source.watt\n", default.display())
    );
    assert_eq!(default.metadata().unwrap().permissions().mode() & 0o077, 0);

    let (override_value, err) = result(
        invoke()
            .args(["test", "my source.watt"])
            .env("WATT_BUILD_CACHE_DIR", &project.0)
            .env("WATT_TEST_CACHE_DIR", "")
            .output()
            .unwrap(),
        0,
    );
    assert!(err.is_empty());
    assert_eq!(
        override_value,
        format!("{}\n\ntest\nmy source.watt\n", project.0.display())
    );
    fs::set_permissions(&cache_home.0, fs::Permissions::from_mode(0o777)).unwrap();
    let (unsafe_parent, err) = result(
        invoke().args(["test", "my source.watt"]).output().unwrap(),
        0,
    );
    assert_eq!(unsafe_parent, "\n\ntest\nmy source.watt\n");
    assert!(err.contains("not private"));
    fs::set_permissions(&cache_home.0, fs::Permissions::from_mode(0o700)).unwrap();

    fs::set_permissions(&default, fs::Permissions::from_mode(0o755)).unwrap();
    let (unsafe_directory, err) = result(
        invoke()
            .args(["test", "my source.watt"])
            .env("WATT_BUILD_CACHE_DIR", &project.0)
            .output()
            .unwrap(),
        0,
    );
    assert_eq!(
        unsafe_directory,
        format!("{}\n\ntest\nmy source.watt\n", project.0.display())
    );
    assert!(err.contains("not private"));
    assert_eq!(
        default.metadata().unwrap().permissions().mode() & 0o777,
        0o755
    );
    let linked = cache_home.0.join("private-target");
    fs::rename(&default, &linked).unwrap();
    fs::set_permissions(&linked, fs::Permissions::from_mode(0o700)).unwrap();
    std::os::unix::fs::symlink(&linked, &default).unwrap();
    let (unsafe_link, err) = result(
        invoke().args(["build", "my source.watt"]).output().unwrap(),
        0,
    );
    assert_eq!(unsafe_link, "\n\nbuild\nmy source.watt\n");
    assert!(err.contains("not private"));
}
