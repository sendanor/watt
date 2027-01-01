mod common;
use common::Project;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{Read, Write};
use std::process::{Command, Stdio};

#[cfg(unix)]
#[test]
fn disk_put_rejects_an_unreadable_socket_without_replacing_the_file() {
    let p = Project::new("disk-socket");
    p.put("input", "keep");
    p.cli(&["disk", "create", "work.disk", "input"], 0);
    let original = p.read("work.disk");
    // A socket has a size, but opening it as an ordinary file fails.
    let cwd = std::env::current_dir().unwrap();
    let dir = p.0.strip_prefix(cwd).unwrap_or(&p.0);
    let _socket = std::os::unix::net::UnixListener::bind(dir.join("s")).unwrap();
    let error = p.cli(&["disk", "put", "work.disk", "input", "s"], 2);
    assert!(error.contains("open s"), "{error}");
    assert_eq!(p.read("work.disk"), original);
    assert_eq!(p.cli(&["disk", "cat", "work.disk", "input"], 0), "keep");
}

#[test]
fn canonical_images_and_workspace_paths() {
    let p = Project::new("paths");
    p.put("a", "hello");
    p.put("b", "world");
    p.cli(&["disk", "create", "one.wdisk", "b", "a"], 0);
    p.cli(&["disk", "create", "two.wdisk", "a", "b"], 0);
    let initial = p.read("one.wdisk");
    assert_eq!(initial, p.read("two.wdisk"));
    p.cli(&["disk", "create", "one.wdisk"], 2);
    for name in [
        "/tmp/a",
        "/home/../a",
        "a/b",
        "a/",
        "./b",
        "a//c",
        "a\\b",
        "",
        "dir/../b",
    ] {
        p.cli(&["disk", "put", "one.wdisk", name, "a"], 2);
    }
    assert_eq!(p.read("one.wdisk"), initial);
    p.cli(&["disk", "put", "one.wdisk", "/home/lib/ä ö", "b"], 0);
    p.cli(&["disk", "put", "one.wdisk", "lib", "a"], 2);
    assert_eq!(p.cli(&["disk", "cat", "one.wdisk", "lib/ä ö"], 0), "world");
    assert_eq!(
        p.cli(&["disk", "list", "one.wdisk"], 0),
        "/home/a\n/home/b\n/home/lib/ä ö\n"
    );
    fs::write(p.0.join("large"), vec![0; 4 * 1024 * 1024 + 1]).unwrap();
    p.cli(&["disk", "put", "two.wdisk", "big", "large"], 2);
    assert_eq!(p.read("two.wdisk"), initial);
}

#[test]
fn malformed_images_are_rejected_before_exposing_any_entry() {
    let p = Project::new("invalid-disk");
    p.put("a", "hello");
    p.put("b", "world");
    p.cli(&["disk", "create", "ok", "a", "b"], 0);
    p.put("bad", "short");
    assert!(p.cli(&["disk", "list", "bad"], 2).contains("truncated"));
    for (body, reason) in [
        (b"WATTDISK\x02".as_slice(), "format"),
        (b"WATTDISK\x01\0", "truncated"),
        (b"WATTDISK\x01\x01\x04\0\0", "too many"),
        (b"WATTDISK\x01\0\0\0\0x", "trailing"),
        (b"WATTDISK\x01\x01\0\0\0\x01\0\0\0\0\0\xff", "utf-8"),
    ] {
        let mut bytes = body.to_vec();
        bytes.extend(Sha256::digest(body));
        fs::write(p.0.join("bad"), bytes).unwrap();
        let log = p.cli(&["disk", "list", "bad"], 2);
        assert!(log.contains(reason), "{log}");
    }
    let mut broken = p.read("ok");
    broken[20] ^= 1;
    fs::write(p.0.join("bad"), &broken).unwrap();
    assert!(p.cli(&["disk", "list", "bad"], 2).contains("checksum"));
    // Recompute the digest so each malformed table reaches structural validation.
    for names in [["a", "a"], ["b", "a"], ["a", "a/b"], ["a", "../b"]] {
        let mut bytes = b"WATTDISK\x01\x02\0\0\0".to_vec();
        for name in names {
            bytes.extend((name.len() as u16).to_le_bytes());
            bytes.extend(0u32.to_le_bytes());
            bytes.extend(name.as_bytes());
        }
        bytes.extend(Sha256::digest(&bytes));
        fs::write(p.0.join("bad"), &bytes).unwrap();
        let log = p.cli(&["disk", "list", "bad"], 2);
        assert!(
            log.starts_with("error:") && !log.contains("checksum"),
            "{log}"
        );
    }
}

#[test]
fn guest_build_and_test_reopen_the_image_without_host_files() {
    let p = Project::new("reopen");
    p.put("compiler.watt", include_str!("../bootstrap/compiler.watt"));
    p.put(
        "square.watt",
        include_str!("../examples/square/square.watt"),
    );
    p.cli(&["build", "compiler.watt", "-o", "seed.wasm"], 0);
    p.cli(&["disk", "create", "dev", "seed.wasm", "square.watt"], 0);
    p.put("square.watt", "invalid host source");
    p.cli(
        &[
            "test",
            "--disk",
            "dev",
            "seed.wasm",
            "--target",
            "seed.wasm",
        ],
        2,
    );
    p.cli(
        &[
            "run",
            "--wasi",
            "--disk",
            "dev",
            "seed.wasm",
            "--",
            "build",
            "square.watt",
            "-o",
            "bin/square.wasm",
        ],
        0,
    );
    p.cli(
        &[
            "run",
            "--wasi",
            "--disk",
            "dev",
            "seed.wasm",
            "--",
            "test",
            "--emit-wasm",
            "square.watt",
            "-o",
            "suite.wasm",
        ],
        0,
    );
    p.cli(
        &[
            "test",
            "--disk",
            "dev",
            "suite.wasm",
            "--target",
            "/home/bin/square.wasm",
        ],
        0,
    );
    p.cli(
        &["run", "--wasi", "--disk", "dev", "--root", ".", "seed.wasm"],
        2,
    );
    p.cli(&["build", "compiler.watt", "-o", "host.wasm"], 0);
    assert!(p
        .cli(&["run", "--wasi", "--disk", "dev", "host.wasm"], 2)
        .contains("missing disk file"));
    p.cli(
        &[
            "run",
            "--wasi",
            "--disk",
            "dev",
            "seed.wasm",
            "--",
            "build",
            "compiler.watt",
            "-o",
            "forbidden.wasm",
        ],
        2,
    );
    assert!(!p.0.join("forbidden.wasm").exists());
    assert!(!p.0.join("bin").exists());
}

// Write "new" to a preexisting file, then execute the supplied termination path.
fn writer(p: &Project, finish: &str) {
    p.put("writer.wat",&format!(r#"(module
      (import "wasi_snapshot_preview1" "path_open" (func $open (param i32 i32 i32 i32 i32 i64 i64 i32 i32) (result i32)))
      (import "wasi_snapshot_preview1" "fd_write" (func $write (param i32 i32 i32 i32) (result i32)))
      (import "wasi_snapshot_preview1" "fd_read" (func $read (param i32 i32 i32 i32) (result i32)))
      (import "wasi_snapshot_preview1" "proc_exit" (func $exit (param i32)))
      (memory (export "memory") 1)
      (data (i32.const 64) "file")
      (data (i32.const 80) "new\0a")
      (func (export "_start")
        (if (call $open (i32.const 3) (i32.const 0) (i32.const 64) (i32.const 4) (i32.const 8)
          (i64.const 64) (i64.const 0) (i32.const 0) (i32.const 0)) (then unreachable))
        (i32.store (i32.const 4) (i32.const 80))
        (i32.store (i32.const 8) (i32.const 3))
        (if (call $write (i32.load (i32.const 0)) (i32.const 4) (i32.const 1) (i32.const 12)) (then unreachable))
        {finish}))"#));
    p.cli(&["build", "writer.wat", "-o", "writer.wasm"], 0);
    p.cli(&["disk", "put", "dev", "writer.wasm", "writer.wasm"], 0);
}

#[test]
fn only_successful_commands_publish_writes() {
    let p = Project::new("commit");
    p.put("file", "original");
    p.cli(&["disk", "create", "dev", "file"], 0);
    for (finish, status) in [
        ("i32.const 12 call $exit", 12),
        ("unreachable", 2),
        ("i32.const 0 call $exit", 0),
    ] {
        writer(&p, finish);
        let before = p.read("dev");
        p.cli(&["run", "--wasi", "--disk", "dev", "writer.wasm"], status);
        if status != 0 {
            assert_eq!(p.read("dev"), before);
        }
    }
    assert_eq!(p.cli(&["disk", "cat", "dev", "file"], 0), "new");
    assert_eq!(p.read("file"), b"original");
}

#[test]
fn delayed_command_cannot_replace_a_newer_image() {
    let p = Project::new("conflict");
    p.put("file", "original");
    p.cli(&["disk", "create", "dev", "file"], 0);
    delayed_writer(&p, || {
        p.put("file", "second writer");
        p.cli(&["disk", "put", "dev", "file", "file"], 0);
    });
}

fn delayed_writer(p: &Project, edit: impl FnOnce()) {
    writer(
        p,
        r#"
        (i32.store (i32.const 8) (i32.const 4))
        (drop (call $write (i32.const 1) (i32.const 4) (i32.const 1) (i32.const 12)))
        (drop (call $read (i32.const 0) (i32.const 4) (i32.const 1) (i32.const 12)))"#,
    );
    let mut slow = Command::new(env!("CARGO_BIN_EXE_watt"))
        .current_dir(&p.0)
        .args(["run", "--wasi", "--disk", "dev", "writer.wasm"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut signal = [0; 4];
    slow.stdout
        .as_mut()
        .unwrap()
        .read_exact(&mut signal)
        .unwrap();
    assert_eq!(&signal, b"new\n");
    edit();
    slow.stdin.take().unwrap().write_all(b"ok\n").unwrap();
    let output = slow.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("disk changed"));
    assert_eq!(p.cli(&["disk", "cat", "dev", "file"], 0), "second writer");
    assert!(!p.0.join("dev.writing").exists());
}

#[test]
fn pure_modules_idempotent_updates_and_busy_images() {
    let p = Project::new("idempotent");
    p.put("hello.wat", include_str!("../examples/hello.wat"));
    p.put("command.wat", include_str!("../examples/hello-wasi.wat"));
    for name in ["hello", "command"] {
        p.cli(
            &[
                "build",
                &format!("{name}.wat"),
                "-o",
                &format!("{name}.wasm"),
            ],
            0,
        );
    }
    p.cli(&["disk", "create", "dev", "hello.wasm", "command.wasm"], 0);
    let before = p.read("dev");
    assert_eq!(p.cli(&["run", "--disk", "dev", "hello.wasm"], 0), "42\n");
    assert_eq!(
        p.cli(&["run", "--wasi", "--disk", "dev", "command.wasm"], 0),
        "Hello world!\n"
    );
    p.cli(&["disk", "put", "dev", "hello.wasm", "hello.wasm"], 0);
    assert!(!p.0.join("dev.writing").exists());
    p.put("dev.writing", "pending");
    assert!(p
        .cli(&["disk", "put", "dev", "hello.wasm", "command.wasm"], 2)
        .contains("cannot reserve"));
    assert_eq!(p.read("dev"), before);
    assert_eq!(p.read("dev.writing"), b"pending");
}

#[test]
fn disk_wasi_checks_rights_descriptors_flags_and_guest_memory() {
    let p = Project::new("wasi-contract");
    // Run each check in the guest so errors can be checked before the next
    // operation and invalid calls cannot silently mutate a file or descriptor.
    let mut body = String::new();
    let mut check = |expression: &str, errno: u32| {
        body.push_str(&format!(
            "(if (i32.ne {expression} (i32.const {errno})) (then unreachable))\n"
        ));
    };
    check("(call $prestat (i32.const 7) (i32.const 0))", 8);
    check("(call $dir (i32.const 3) (i32.const 0) (i32.const 4))", 28);
    check(
        "(call $dir (i32.const 3) (i32.const 65532) (i32.const 5))",
        21,
    );
    for (lookup, ptr, len, flags, rights, errno) in [
        (1, 64, 4, 0, 2, 58),
        (0, 64, 513, 0, 2, 28),
        (0, 64, 6, 0, 2, 54),
        (0, 80, 4, 0, 2, 76),
        (0, 64, 4, 2, 2, 58),
        (0, 64, 4, 8, 2, 76),
        (0, 64, 4, 4, 64, 28),
        (0, 64, 4, 5, 64, 20),
        (0, 64, 4, 0, 64, 0),
    ] {
        check(&format!("(call $open (i32.const 3) (i32.const {lookup}) (i32.const {ptr}) (i32.const {len}) (i32.const {flags}) (i64.const {rights}) (i64.const 0) (i32.const 0) (i32.const 0))"),errno);
    }
    for (op, fd, count, errno) in [
        ("write", 4, 1, 0),
        ("read", 4, 1, 76),
        ("write", 0, 1, 8),
        ("write", 4, 1025, 28),
        ("write", 2, 1, 0),
    ] {
        check(
            &format!(
                "(call ${op} (i32.const {fd}) (i32.const 16) (i32.const {count}) (i32.const 24))"
            ),
            errno,
        );
    }
    check("(call $close (i32.const 4))", 0);
    check("(call $close (i32.const 4))", 8);
    let open = "(call $open (i32.const 3) (i32.const 0) (i32.const 64) (i32.const 4) (i32.const 0) (i64.const 2) (i64.const 0) (i32.const 0) (i32.const 0))";
    for _ in 0..64 {
        check(open, 0);
    }
    check(open, 33);
    check("(call $close (i32.const 67))", 0);
    check(open, 0);
    check("(call $close (i32.const 0))", 0);
    check("(call $close (i32.const 0))", 8);
    check(
        "(call $read (i32.const 0) (i32.const 16) (i32.const 1) (i32.const 24))",
        8,
    );
    p.put("probe.wat",&format!(r#"(module
        (import "wasi_snapshot_preview1" "path_open" (func $open (param i32 i32 i32 i32 i32 i64 i64 i32 i32) (result i32)))
        (import "wasi_snapshot_preview1" "fd_write" (func $write (param i32 i32 i32 i32) (result i32)))
        (import "wasi_snapshot_preview1" "fd_read" (func $read (param i32 i32 i32 i32) (result i32)))
        (import "wasi_snapshot_preview1" "fd_close" (func $close (param i32) (result i32)))
        (import "wasi_snapshot_preview1" "fd_prestat_get" (func $prestat (param i32 i32) (result i32)))
        (import "wasi_snapshot_preview1" "fd_prestat_dir_name" (func $dir (param i32 i32 i32) (result i32)))
        (memory (export "memory") 1) (data (i32.const 64) "file/x") (data (i32.const 80) "../x")
        (func (export "_start") {body}))"#));
    p.put("file", "original");
    p.cli(&["build", "probe.wat", "-o", "probe.wasm"], 0);
    p.cli(&["disk", "create", "dev", "probe.wasm", "file"], 0);
    p.cli(&["run", "--wasi", "--disk", "dev", "probe.wasm"], 0);
    assert_eq!(p.cli(&["disk", "cat", "dev", "file"], 0), "original");
}

#[test]
fn checkout_is_authoritative_and_private_state_stays_outside_files() {
    let p = Project::new("checkout");
    p.put("a", "initial");
    p.cli(&["disk", "create", "--dir", "tree", "a"], 0);
    assert_eq!(p.read("tree/files/a"), b"initial");
    p.cli(&["disk", "create", "--dir", "tree"], 2);
    p.cli(&["disk", "create", "--dir"], 2);
    p.cli(&["disk", "create", "--unknown"], 2);
    p.put("tree/files/a", "checked out");
    p.put("tree/files/path/b", "b");
    p.put("tree/.git/config", "private");
    assert_eq!(
        p.cli(&["disk", "list", "tree"], 0),
        "/home/a\n/home/path/b\n"
    );
    assert_eq!(p.cli(&["disk", "cat", "tree", "a"], 0), "checked out");
    let mut previous = fs::File::open(p.0.join("tree/files/a")).unwrap();
    p.cli(&["disk", "put", "tree", "a", "a"], 0);
    let mut old = String::new();
    previous.read_to_string(&mut old).unwrap();
    assert_eq!(old, "checked out");
    assert_eq!(p.read("tree/files/a"), b"initial");
    p.cli(&["disk", "put", "tree", "a", "a"], 0);
    assert!(!p.0.join("tree/.watt-stage").exists());
    for name in [
        ".git/config",
        "d/.Git/hooks/x",
        ".gitattributes",
        "../.watt-disk",
        "path",
    ] {
        p.cli(&["disk", "put", "tree", name, "a"], 2);
    }
    assert_eq!(p.read("tree/.git/config"), b"private");
    let marker = fs::File::open(p.0.join("tree/.watt-disk")).unwrap();
    marker.try_lock().unwrap();
    assert!(p.cli(&["disk", "list", "tree"], 2).contains("busy"));
    let busy = p.cli(&["disk", "put", "tree", "blocked", "a"], 2);
    assert!(busy.contains("directory disk busy"), "{busy}");
    assert!(!p.0.join("tree/files/blocked").exists());
    assert!(!p.0.join("tree/.watt-stage").exists());
    drop(marker);
    assert_eq!(p.cli(&["disk", "cat", "tree", "a"], 0), "initial");
    p.put("tree/.watt-disk", "WATT files 2\n");
    let wrong = p.cli(&["disk", "list", "tree"], 2);
    assert!(wrong.contains("unknown directory disk format"), "{wrong}");
    p.put("tree/.watt-disk", "WATT files 1\n!");
    let long = p.cli(&["disk", "list", "tree"], 2);
    assert!(long.contains("file exceeds 13 bytes"), "{long}");
    p.put("tree/.watt-disk", "WATT files 1\n");
    assert_eq!(p.cli(&["disk", "cat", "tree", "a"], 0), "initial");
    p.put("copy/.watt-disk", "WATT files 1\n");
    p.cli(&["disk", "list", "copy"], 0);
    p.put("copy/.watt-disk", "wrong");
    p.cli(&["disk", "list", "copy"], 2);
}

#[cfg(unix)]
#[test]
fn directory_rejects_links_and_special_paths() {
    use std::os::unix::fs::symlink;
    let p = Project::new("links");
    p.cli(&["disk", "create", "--dir", "tree"], 0);
    p.put("outside/private", "secret");
    let link = p.0.join("tree/files/x");
    symlink(p.0.join("outside"), &link).unwrap();
    p.cli(&["disk", "put", "tree", "x/private", "outside/private"], 2);
    p.cli(&["disk", "cat", "tree", "x/private"], 2);
    fs::remove_file(&link).unwrap();
    fs::hard_link(p.0.join("outside/private"), &link).unwrap();
    p.cli(&["disk", "list", "tree"], 2);
    fs::remove_file(&link).unwrap();
    symlink(p.0.join("outside"), p.0.join("tree/.watt-stage")).unwrap();
    p.cli(&["disk", "list", "tree"], 2);
    assert_eq!(p.read("outside/private"), b"secret");
}

#[test]
fn directory_recovers_only_committed_verified_changes() {
    let p = Project::new("recovery");
    p.cli(&["disk", "create", "--dir", "dev"], 0);
    p.put("dev/.watt-stage/0", "discard");
    p.put("dev/.watt-stage/plan", "incomplete");
    p.cli(&["disk", "list", "dev"], 0);
    assert!(!p.0.join("dev/.watt-stage").exists());
    let hash = |s: &str| Sha256::digest(s).to_vec();
    let plan = serde_json::json!([
        {"name":"a","before":null,"after":hash("a")},
        {"name":"dir/b","before":hash("old"),"after":hash("b")}
    ]);
    p.put("dev/files/a", "a");
    p.put("dev/files/dir/b", "old");
    p.put("dev/.watt-stage/1", "corrupt");
    p.put("dev/.watt-stage/pending", &plan.to_string());
    p.cli(&["disk", "list", "dev"], 2);
    assert_eq!(p.read("dev/files/dir/b"), b"old");
    p.put("dev/.watt-stage/1", "b");
    p.put("dev/files/dir/b", "external edit");
    p.cli(&["disk", "list", "dev"], 2);
    assert_eq!(p.read("dev/files/dir/b"), b"external edit");
    p.put("dev/files/dir/b", "old");
    for _ in 0..2 {
        assert_eq!(p.cli(&["disk", "cat", "dev", "dir/b"], 0), "b");
    }
    assert_eq!(p.read("dev/files/dir/b"), b"b");
    assert!(!p.0.join("dev/.watt-stage").exists());
    // A restart after the directory operations but before removal of
    // the journal must not create or remove the same directory twice.
    let replay = serde_json::json!([
        {"name":"dir","before":null,"after":hash(""),"directory":true},
        {"name":"empty","before":null,"after":hash(""),"directory":false}
    ]);
    p.put("dev/.watt-stage/pending", &replay.to_string());
    p.cli(&["disk", "list", "dev"], 0);
    assert!(!p.0.join("dev/.watt-stage").exists());
    let mut forged = plan;
    forged[0]["name"] = "../outside".into();
    p.put("dev/.watt-stage/pending", &forged.to_string());
    p.cli(&["disk", "list", "dev"], 2);
    assert!(!p.0.join("outside").exists());
}

#[test]
fn directory_guest_rollback_and_conflict_with_host_editor() {
    let p = Project::new("dir-command");
    p.put("file", "original");
    p.cli(&["disk", "create", "--dir", "dev", "file"], 0);
    writer(&p, "unreachable");
    p.cli(&["run", "--wasi", "--disk", "dev", "writer.wasm"], 2);
    assert_eq!(p.read("dev/files/file"), b"original");
    writer(&p, "");
    p.cli(&["run", "--wasi", "--disk", "dev", "writer.wasm"], 0);
    assert_eq!(p.read("dev/files/file"), b"new");
    delayed_writer(&p, || p.put("dev/files/file", "second writer"));
}

// Freeze the wire format independently of the shell and both host encoders.
// Each source is relative to the workspace, but only its basename is stored.
#[test]
fn disk_create_portability_vectors() {
    #[derive(serde::Deserialize)]
    struct Image {
        sources: Vec<String>,
        hex: String,
    }
    #[derive(serde::Deserialize)]
    struct Vectors {
        files: std::collections::BTreeMap<String, Vec<u8>>,
        images: Vec<Image>,
        rejected: Vec<Vec<String>>,
    }
    let cases: Vectors = serde_json::from_str(include_str!("disk-create.json")).unwrap();
    let p = Project::new("disk-create-vectors");
    for (name, data) in &cases.files {
        let path = p.0.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, data).unwrap();
    }
    for (i, image) in cases.images.iter().enumerate() {
        let file = format!("image-{i}");
        let folder = format!("tree-{i}");
        let mut create = vec!["disk", "create", &file];
        create.extend(image.sources.iter().map(String::as_str));
        p.cli(&create, 0);
        let bytes = p.read(&file);
        let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, image.hex);
        create.splice(2..3, ["--dir", &folder]);
        p.cli(&create, 0);
        assert_eq!(p.read(&format!("{folder}/.watt-disk")), b"WATT files 1\n");
        assert_eq!(
            p.cli(&["disk", "list", &folder], 0),
            p.cli(&["disk", "list", &file], 0)
        );
        for source in &image.sources {
            let name = source.rsplit('/').next().unwrap();
            assert_eq!(
                p.read(&format!("{folder}/files/{name}")),
                cases.files[source]
            );
        }
        p.cli(&["disk", "create", &file], 2);
        p.cli(&["disk", "create", "--dir", &folder], 2);
        assert_eq!(p.read(&file), bytes);
        assert_eq!(
            p.cli(&["disk", "list", &folder], 0),
            p.cli(&["disk", "list", &file], 0)
        );
    }
    for sources in &cases.rejected {
        for mut args in [
            vec!["disk", "create", "failed"],
            vec!["disk", "create", "--dir", "failed"],
        ] {
            args.extend(sources.iter().map(String::as_str));
            p.cli(&args, 2);
            assert!(!p.0.join("failed").try_exists().unwrap());
        }
    }
}

#[test]
fn disk_host_quotas_bound_reopen_preview_and_publication() {
    let p = Project::new("disk-grants");
    p.put("three", "abc");
    p.put("four", "abcd");
    p.put("one", "z");
    let run = |args: &[&str], overrides: &[(&str, &str)], code| {
        let out = Command::new(env!("CARGO_BIN_EXE_watt"))
            .current_dir(&p.0)
            .arg("disk")
            .args(args)
            .env("WATT_DISK_FILES", "2")
            .env("WATT_DISK_DIRECTORIES", "1")
            .env("WATT_DISK_FILE_BYTES", "3")
            .env("WATT_DISK_BYTES", "4")
            .envs(overrides.iter().copied())
            .output()
            .unwrap();
        let log = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(code), "{args:?}: {log}");
        if code == 0 {
            out.stdout
        } else {
            out.stderr
        }
    };
    for disk in ["image", "tree"] {
        let create = if disk == "tree" {
            vec!["create", "--dir", disk]
        } else {
            vec!["create", disk]
        };
        run(&create, &[], 0);
        run(&["put", disk, "a/b", "three"], &[], 0);
        let before = run(&["snapshot", disk], &[], 0);
        for (path, file, setting) in [
            ("a/b", "four", "WATT_DISK_FILE_BYTES"),
            ("c", "three", "WATT_DISK_BYTES"),
            ("a/new/file", "one", "WATT_DISK_DIRECTORIES"),
        ] {
            for preview in [true, false] {
                let mut args = vec!["put", disk, path, file];
                if preview {
                    args.push("--dry-run");
                }
                let log = run(&args, &[], 2);
                assert!(String::from_utf8_lossy(&log).contains(setting), "{log:?}");
                assert_eq!(run(&["snapshot", disk], &[], 0), before);
            }
        }
        run(&["put", disk, "c", "one"], &[], 0);
        let full = run(&["snapshot", disk], &[], 0);
        run(&["put", disk, "d", "one"], &[], 2);
        for (key, value) in [
            ("WATT_DISK_FILES", "1"),
            ("WATT_DISK_BYTES", "3"),
            ("WATT_DISK_FILE_BYTES", "2"),
        ] {
            let log = run(&["list", disk], &[(key, value)], 2);
            assert!(String::from_utf8_lossy(&log).contains(key));
            assert_eq!(run(&["snapshot", disk], &[], 0), full);
        }
        run(&["put", disk, "a/b", "one"], &[], 0);
        run(&["put", disk, "c", "three"], &[], 0);
        assert_eq!(run(&["cat", disk, "c"], &[], 0), b"abc");
        let extra = [
            ("WATT_DISK_DIRECTORIES", "2"),
            ("WATT_DISK_FILES", "3"),
            ("WATT_DISK_BYTES", "5"),
        ];
        run(&["put", disk, "a/new/file", "one"], &extra, 0);
        run(&["list", disk], &extra[1..], 2);
        assert_eq!(run(&["cat", disk, "a/new/file"], &extra, 0), b"z");
    }
    for (key, value) in [
        ("WATT_DISK_BYTES", "0"),
        ("WATT_DISK_BYTES", "18446744073709551615"),
        ("WATT_DISK_FILES", "4294967296"),
        ("WATT_DISK_DIRECTORIES", "-1"),
        ("WATT_DISK_FILE_BYTES", "1.5"),
    ] {
        assert!(
            String::from_utf8_lossy(&run(&["create", "invalid"], &[(key, value)], 2)).contains(key)
        );
        assert!(!p.0.join("invalid").exists());
    }
}

#[test]
fn larger_disk_grants_round_trip_on_both_backends() {
    let p = Project::new("disk-expanded");
    let size = (4 << 20) + 1;
    fs::write(p.0.join("large"), vec![42; size]).unwrap();
    for disk in ["image", "tree"] {
        let run = |args: &[&str]| {
            let out = Command::new(env!("CARGO_BIN_EXE_watt"))
                .current_dir(&p.0)
                .arg("disk")
                .args(args)
                .env("WATT_DISK_FILE_BYTES", size.to_string())
                .env("WATT_DISK_BYTES", (size * 4).to_string())
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            out.stdout
        };
        if disk == "image" {
            run(&["create", disk, "large"]);
        } else {
            run(&["create", "--dir", disk, "large"]);
        }
        for name in ["a", "b", "c"] {
            run(&["put", disk, name, "large"]);
        }
        assert_eq!(run(&["cat", disk, "c"]), p.read("large"));
        p.cli(&["disk", "list", disk], 2);
        assert_eq!(run(&["cat", disk, "large"]), p.read("large"));
    }
}

#[test]
fn disk_wasi_total_grant_checks_growth_after_truncation() {
    for directory in [false, true] {
        let p = Project::new(if directory {
            "directory-growth"
        } else {
            "image-growth"
        });
        p.put("file", "x");
        if directory {
            p.cli(&["disk", "create", "--dir", "dev", "file"], 0);
        } else {
            p.cli(&["disk", "create", "dev", "file"], 0);
        }
        writer(&p, "");
        for (limit, status, expected) in [(2, 2, "x"), (3, 0, "new")] {
            let out = Command::new(env!("CARGO_BIN_EXE_watt"))
                .current_dir(&p.0)
                .env(
                    "WATT_DISK_BYTES",
                    (p.read("writer.wasm").len() + limit).to_string(),
                )
                .args(["run", "--wasi", "--disk", "dev", "writer.wasm"])
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(status), "{out:?}");
            assert_eq!(p.cli(&["disk", "cat", "dev", "file"], 0), expected);
        }
    }
}

#[test]
fn indexed_migration_keeps_the_original_and_reads_only_verified_blocks() {
    let p = Project::new("indexed-migration");
    p.put("main.watt", "(module)\n");
    p.put("cold.watt", &format!("(module){}", " ".repeat(1 << 20)));
    p.cli(&["disk", "create", "legacy", "cold.watt", "main.watt"], 0);
    let original = p.read("legacy");
    p.cli(&["disk", "migrate", "legacy", "active"], 0);
    p.cli(&["disk", "migrate", "legacy", "active"], 2);
    assert_eq!(p.read("legacy"), original);
    let mut image = p.read("active");
    let cold = image
        .windows(20)
        .position(|w| w == b"(module)            ")
        .unwrap();
    image[cold] ^= 1;
    fs::write(p.0.join("active"), image).unwrap();
    p.cli(&["disk", "snapshot", "active", "--paths"], 0);
    let selected = p.cli(&["disk", "snapshot", "active", "--select", "main.watt"], 0);
    assert!(!selected.contains("cold.watt"));
    assert_eq!(
        p.cli(&["disk", "cat", "active", "main.watt"], 0),
        "(module)\n"
    );
    assert!(p
        .cli(&["disk", "cat", "active", "cold.watt"], 2)
        .contains("checksum"));
    p.cli(&["disk", "snapshot", "active"], 2);
    p.cli(
        &["disk", "snapshot", "active", "--select", "../secret.watt"],
        2,
    );
    p.cli(&["disk", "snapshot", "active", "--project"], 2);
    p.cli(&["disk", "create", "--indexed", "other", "main.watt"], 0);
    p.cli(&["disk", "put", "other", "next.watt", "main.watt"], 0);
    let mut other = p.read("other");
    // Simulate a torn second head page. Only the first commit is visible.
    other[8192] ^= 1;
    fs::write(p.0.join("other"), other).unwrap();
    assert_eq!(p.cli(&["disk", "list", "other"], 0), "/home/main.watt\n");
}

#[test]
fn shell_links_and_tests_on_independent_versioned_mounts() {
    let p = Project::new("shell-ranges");
    for (name, code) in [
        ("shell", include_str!("../bootstrap/shell.watt")),
        ("compiler", include_str!("../bootstrap/compiler.watt")),
        ("tools", include_str!("../bootstrap/tools.watt")),
    ] {
        let path = format!("{name}.watt");
        p.put(&path, code);
        p.cli(&["build", &path, "-o", &format!("{name}.wasm")], 0);
    }
    p.put("main.watt", include_str!("../examples/link/src/main.watt"));
    p.put("math.watt", include_str!("../examples/link/lib/math.watt"));
    p.put("cold.watt", &format!("(module){}", " ".repeat(1 << 20)));
    for (mode, name) in [("--dir", "folder"), ("--indexed", "image")] {
        p.cli(
            &[
                "disk",
                "create",
                mode,
                name,
                "shell.wasm",
                "compiler.wasm",
                "tools.wasm",
                "cold.watt",
            ],
            0,
        );
        p.cli(&["disk", "put", name, "src/main.watt", "main.watt"], 0);
        p.cli(&["disk", "put", name, "lib/math.watt", "math.watt"], 0);
        // Force an observable failure if the guest touches an unrelated
        // image block. For folders use a known read as an atime control.
        let files = p.0.join(name).join("files");
        let accessed = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1);
        if mode == "--indexed" {
            let mut image = p.read(name);
            let at = image
                .windows(20)
                .position(|w| w == b"(module)            ")
                .unwrap();
            image[at] ^= 1;
            fs::write(p.0.join(name), image).unwrap();
        } else if cfg!(unix) {
            for path in ["cold.watt", "src/main.watt"] {
                fs::File::open(files.join(path))
                    .unwrap()
                    .set_times(fs::FileTimes::new().set_accessed(accessed))
                    .unwrap();
            }
        }
        let mut shell = vec![
            "run",
            "--shell",
            "--disk",
            name,
            "shell.wasm",
            "--",
            "build",
            "src/main.watt",
            "app.wasm",
        ];
        p.cli(&shell, 0);
        if mode == "--indexed" {
            let before = p.read(name);
            p.cli(&shell, 0);
            assert_eq!(p.read(name).len(), before.len());
            assert!(p.read(name) == before);
        }
        shell.pop();
        shell[6] = "test";
        assert!(p.cli(&shell, 0).contains("PASS test_main"));
        assert_eq!(p.cli(&["run", "--disk", name, "app.wasm"], 0), "8\n");
        if mode == "--dir" && cfg!(unix) {
            let atime = |path| fs::metadata(files.join(path)).unwrap().accessed().unwrap();
            if atime("src/main.watt") > accessed {
                assert_eq!(atime("cold.watt"), accessed);
            }
        }
    }
    p.put("bad", "(module)");
    p.cli(&["disk", "put", "folder", "lib/math.watt", "bad"], 0);
    p.cli(
        &[
            "run",
            "--shell",
            "--disk",
            "folder",
            "shell.wasm",
            "--",
            "build",
            "src/main.watt",
            "app.wasm",
        ],
        2,
    );
    assert_eq!(p.cli(&["run", "--disk", "folder", "app.wasm"], 0), "8\n");
    assert_eq!(
        p.cli(&["disk", "cat", "image", "lib/math.watt"], 0),
        include_str!("../examples/link/lib/math.watt")
    );
}

#[test]
fn unchanged_indexed_put_preserves_generation_and_checks_revision() {
    let p = Project::new("indexed-noop");
    p.put(
        "value.watt",
        &format!("(module){}", " ".repeat((1 << 20) - 8)),
    );
    p.cli(&["disk", "create", "--indexed", "img", "value.watt"], 0);
    let initial = p.read("img");
    let snapshot: serde_json::Value =
        serde_json::from_str(&p.cli(&["disk", "snapshot", "img", "--paths"], 0)).unwrap();
    let revision = snapshot["revision"].as_str().unwrap();
    let put = [
        "disk",
        "put",
        "img",
        "value.watt",
        "value.watt",
        "--revision",
        revision,
    ];
    for _ in 0..3 {
        p.cli(&put, 0);
        assert_eq!(p.read("img").len(), initial.len());
        assert!(p.read("img") == initial);
    }
    p.put("other", "x");
    p.cli(&["disk", "put", "img", "other", "other"], 0);
    let changed = p.read("img");
    p.cli(&put, 2);
    assert!(p.read("img") == changed);
    assert!(p
        .cli(&["disk", "cat", "img", "value.watt"], 0)
        .starts_with("(module)"));
}

#[test]
fn disk_preview_keeps_the_saved_entry_but_follows_the_drafts_imports() {
    let p = Project::new("disk-preview-imports");
    let old = r#"(module (func (export "value") (result i32) i32.const 5))"#;
    let leaf = r#"(module (func (export "value") (result i32) i32.const 7))"#;
    let wrapper = |path: &str| {
        format!(
            r#"(module (import-source "{path}" "value" (func $read (result i32)))
  (func (export "value") (result i32) (call $read)))"#
        )
    };
    let entry = wrapper("../old.watt");
    let middle = wrapper("./leaf.wat");
    p.put("old.watt", old);
    p.put("leaf.wat", leaf);
    p.put("middle.watt", &middle);
    p.put("entry", &entry);
    p.put("draft", &wrapper("../middle.watt"));
    p.put("asset.bin", "unrelated");
    p.cli(
        &[
            "disk",
            "create",
            "--indexed",
            "dev",
            "old.watt",
            "leaf.wat",
            "middle.watt",
            "asset.bin",
        ],
        0,
    );
    p.cli(&["disk", "put", "dev", "src/main.watt", "entry"], 0);
    let before = p.read("dev");
    let snapshot = |selection: &[&str]| -> Value {
        let args = [&["disk", "snapshot", "dev"][..], selection].concat();
        serde_json::from_str(&p.cli(&args, 0)).unwrap()
    };
    let listing = snapshot(&["--paths"]);
    let project = snapshot(&["--project", "src/main.watt", "missing.wat", "old.watt"]);
    assert_eq!(project["revision"], listing["revision"]);
    assert_eq!(
        project["files"],
        json!([["old.watt", old], ["src/main.watt", entry]])
    );
    let preview = ["--preview", "src/main.watt", "draft"];
    let draft = snapshot(&preview);
    assert_eq!(draft["revision"], listing["revision"]);
    assert_eq!(
        draft["files"],
        json!([
            ["leaf.wat", leaf],
            ["middle.watt", middle],
            ["src/main.watt", entry]
        ])
    );

    // Only relative source imports within the mount belong to the preview.
    for path in ["../../old.watt", "/old.watt", "../asset.bin"] {
        p.put("draft", &wrapper(path));
        assert_eq!(
            snapshot(&preview)["files"],
            json!([["src/main.watt", entry]])
        );
    }
    // A partial edit must not follow imports from either an incomplete
    // syntax tree or the saved version of that document.
    let incomplete = "(module (import-source \"old.watt\" \"value\" (func))";
    p.put("draft", incomplete);
    assert_eq!(
        snapshot(&preview)["files"],
        json!([["src/main.watt", entry]])
    );
    p.cli(
        &[
            "disk",
            "snapshot",
            "dev",
            "--preview",
            "../main.watt",
            "draft",
        ],
        2,
    );
    assert_eq!(p.read("dev"), before);

    p.cli(&["disk", "put", "dev", "partial.watt", "draft"], 0);
    let before = p.read("dev");
    let project = snapshot(&["--project", "partial.watt"]);
    assert_eq!(project["files"], json!([["partial.watt", incomplete]]));
    assert_eq!(p.read("dev"), before);
}

#[test]
fn migrated_empty_directories_affect_the_revision_and_block_file_replacement() {
    let p = Project::new("disk-migrate-empty");
    p.put("item", "abc");
    p.cli(&["disk", "create", "--dir", "tree", "item"], 0);
    p.cli(&["disk", "migrate", "tree", "plain"], 0);
    fs::create_dir(p.0.join("tree/files/empty")).unwrap();
    p.cli(&["disk", "migrate", "tree", "image"], 0);
    let snapshot = |name: &str| -> Value {
        serde_json::from_str(&p.cli(&["disk", "snapshot", name], 0)).unwrap()
    };
    let plain = snapshot("plain");
    let image = snapshot("image");
    assert_ne!(plain["revision"], image["revision"]);
    let before = p.read("image");
    p.cli(&["disk", "put", "image", "empty", "item"], 2);
    let limited = Command::new(env!("CARGO_BIN_EXE_watt"))
        .current_dir(&p.0)
        .env("WATT_DISK_FILE_BYTES", "2")
        .args(["disk", "list", "image"])
        .output()
        .unwrap();
    assert_eq!(limited.status.code(), Some(2));
    assert!(limited.stdout.is_empty());
    assert!(String::from_utf8_lossy(&limited.stderr).contains("WATT_DISK_FILE_BYTES"));
    assert_eq!(p.read("image"), before);
    p.cli(&["disk", "put", "image", "empty/child", "item"], 0);
    assert_eq!(p.cli(&["disk", "cat", "image", "empty/child"], 0), "abc");
}

#[test]
fn a_truncated_commit_journal_preserves_both_versions_for_recovery() {
    let p = Project::new("disk-truncated-commit");
    p.put("entry", "old");
    p.cli(&["disk", "create", "--dir", "tree", "entry"], 0);
    p.put("tree/.watt-stage/0", "new");
    let pending = r#"[{"name":"entry","before":"#;
    p.put("tree/.watt-stage/pending", pending);
    let message = p.cli(&["disk", "list", "tree"], 2);
    assert!(message.contains("cannot finish directory disk publication"));
    assert_eq!(p.read("tree/files/entry"), b"old");
    assert_eq!(p.read("tree/.watt-stage/0"), b"new");
    assert_eq!(p.read("tree/.watt-stage/pending"), pending.as_bytes());
}

#[cfg(target_os = "linux")]
#[test]
fn a_failed_directory_setup_leaves_no_mountable_disk() {
    let p = Project::new("disk-incomplete-setup");
    // The root fits in Linux's 4096-byte pathname buffer. Its first
    // metadata file does not. Keep the actual directory tree shallow.
    let path = format!("{}tree", "./".repeat(2043));
    p.cli(&["disk", "create", "--dir", &path], 2);
    assert!(p.0.join("tree").is_dir());
    assert!(!p.0.join("tree/.watt-disk").exists());
    p.cli(&["disk", "list", "tree"], 2);
}
