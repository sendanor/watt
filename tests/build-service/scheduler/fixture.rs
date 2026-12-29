//! Source identity for the WATT-143 real-worker acceptance fixture.
//! Include this module from the standalone verifier after the pending and
//! containment APIs are integrated. It never writes an authorized project.
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::Path;

pub fn manifest() -> Value {
    serde_json::from_str(include_str!("manifest.json")).expect("fixed scheduler fixture manifest")
}

fn field(hash: &mut Sha256, name: &[u8]) {
    hash.update((name.len() as u64).to_le_bytes());
    hash.update(name);
}

// Check the exact source closure using the production snapshot encoding,
// independently of the worker or the prospective receipt. There is no
// generated/recorded test verdict in this manifest.
pub fn verify_source(project: &str, root: &Path) -> String {
    assert!(root.is_absolute());
    assert_eq!(root.canonicalize().unwrap(), root);
    let manifest = manifest();
    let expected = &manifest["projects"][project];
    let files: &[(&str, &[u8])] = match project {
        "long" => &[
            ("lib/work.watt", include_bytes!("long/lib/work.watt")),
            ("main.watt", include_bytes!("long/main.watt")),
        ],
        "short" => &[("main.watt", include_bytes!("short/main.watt"))],
        _ => panic!("unknown scheduler fixture"),
    };
    assert_eq!(expected["entry"], "main.watt");
    let entries = expected["files"].as_array().unwrap();
    assert_eq!(entries.len(), files.len());
    let mut sha = Sha256::new_with_prefix(b"watt-source-snapshot-v1\0");
    field(&mut sha, b"main.watt");
    sha.update((files.len() as u64).to_le_bytes());
    for (entry, &(name, bytes)) in entries.iter().zip(files) {
        let path = root.join(name);
        assert_eq!(path.canonicalize().unwrap(), path);
        assert!(path.symlink_metadata().unwrap().is_file());
        assert_eq!(fs::read(path).unwrap(), bytes);
        let digest = Sha256::digest(bytes);
        assert_eq!(entry["name"], name);
        assert_eq!(entry["bytes"], bytes.len());
        assert_eq!(entry["sha256"], format!("{digest:x}"));
        field(&mut sha, name.as_bytes());
        sha.update((bytes.len() as u64).to_le_bytes());
        sha.update(digest);
    }
    let snapshot = format!("{:x}", sha.finalize());
    assert_eq!(expected["snapshot"], snapshot);
    snapshot
}

#[test]
fn scheduler_fixture_has_exact_source_closures() {
    let root = Path::new(file!()).canonicalize().unwrap();
    let root = root.parent().unwrap();
    for name in ["long", "short"] {
        assert_eq!(verify_source(name, &root.join(name)).len(), 64);
    }
    let inventory = manifest();
    assert_eq!(inventory["projects"]["long"]["expected_result"], 4096);
    assert_eq!(
        inventory["projects"]["short"]["expected_cases"],
        serde_json::json!(["test_main", "test_add"])
    );
}
