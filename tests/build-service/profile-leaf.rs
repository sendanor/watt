//! Standalone Linux libtest fixture for the reserved instrumented worker.
//! rustc --edition 2021 --test -C instrument-coverage tests/build-service/profile-leaf.rs -o LEAF
//! Supply the absolute executable as WATT_TEST_RUST_LEAF and its reviewed
//! lowercase digest as WATT_TEST_RUST_LEAF_SHA256 to the broker test only.
//! The child receives neither setting. It must not create any subprocess.

#[test]
fn isolated_worker_directory() {
    let cwd = std::env::current_dir().unwrap();
    assert_eq!(
        std::path::PathBuf::from(std::env::var_os("TMPDIR").unwrap()),
        cwd
    );
    for key in [
        "WATT_TEST_RUST_LEAF",
        "WATT_TEST_RUST_LEAF_SHA256",
        "HOME",
        "PATH",
    ] {
        assert!(std::env::var_os(key).is_none());
    }
}

#[test]
fn private_llvm_output_slot() {
    let path = std::path::PathBuf::from(std::env::var_os("LLVM_PROFILE_FILE").unwrap());
    assert!(path.is_absolute());
    let id = path
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .strip_prefix("raw-")
        .unwrap()
        .strip_suffix(".profraw")
        .unwrap();
    assert_eq!(id.len(), 64);
    assert!(id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
    assert!(!path.starts_with(std::env::current_dir().unwrap()));
}

#[test]
fn unselected_control() {
    panic!("worker ran an unregistered case");
}
