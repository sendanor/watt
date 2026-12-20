mod common;
use common::Project;
use std::process::Command;

fn streams(p: &Project, args: &[&str], code: i32) -> (String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_watt"))
        .current_dir(&p.0)
        .env("NO_COLOR", "1")
        .args(args)
        .output()
        .unwrap();
    let out = String::from_utf8(output.stdout).unwrap();
    let err = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(code), "{args:?}: {out} {err}");
    assert!(!out.contains('\x1b') && !err.contains('\x1b'));
    (out, err)
}

#[test]
fn discovery_and_recovery_without_a_workspace() {
    let p = Project::new("ux-help");
    let (overview, err) = streams(&p, &[], 0);
    assert!(err.is_empty() && overview.contains("watt run examples/hello.wat"));
    assert_eq!(overview, p.cli(&["help"], 0));
    assert!(p.cli(&["--version"], 0).contains(env!("CARGO_PKG_VERSION")));
    for cmd in [
        "check", "build", "run", "test", "doc", "fmt", "query", "lint", "patch", "tool", "expand",
        "review", "bench", "profile", "prove", "verify", "repl", "lsp", "index", "generate",
        "optimize", "explain", "disk",
    ] {
        let help = p.cli(&[cmd, "--help"], 0);
        assert!(help.contains("Usage") && help.contains("Example"), "{cmd}");
        assert_eq!(help, p.cli(&["help", cmd], 0));
    }
    assert_eq!(
        p.cli(&["disk", "put", "-h"], 0),
        p.cli(&["help", "disk", "put"], 0)
    );
    for (typo, correct) in [
        ("buidl", "build"),
        ("tst", "test"),
        ("checkk", "check"),
        ("checx", "check"),
    ] {
        let (out, err) = streams(&p, &[typo], 2);
        assert!(out.is_empty() && err.contains(&format!("Did you mean 'watt {correct}'")));
    }
    assert!(p
        .cli(&["disk", "craete", "unused"], 2)
        .contains("watt disk create"));
    assert!(!p.0.join("unused").exists());
    let (out, err) = streams(&p, &["build"], 2);
    assert!(out.is_empty() && err.contains("watt build --help"));
    let (out, err) = streams(&p, &["disk", "put"], 2);
    assert!(out.is_empty() && err.contains("watt disk --help"));
    let (out, err) = streams(&p, &["fmt", "missing.watt"], 2);
    assert!(out.is_empty() && err.contains("read missing.watt"));
    p.put("a.watt", "(module   (func))");
    let (out, err) = streams(&p, &["fmt", "a.watt", "--check"], 1);
    assert!(out.is_empty() && err.contains("--write"));
    assert_eq!(p.read("a.watt"), b"(module   (func))");
    p.cli(&["fmt", "a.watt", "--write"], 0);
    assert_eq!(
        streams(&p, &["fmt", "a.watt", "--check"], 0),
        (String::new(), String::new())
    );
}

#[test]
fn disk_preview_revision_and_machine_output() {
    let p = Project::new("ux-disk");
    p.cli(&["disk", "create", "image"], 0);
    let list = || {
        let (out, err) = streams(&p, &["disk", "list", "image", "--json"], 0);
        assert!(err.is_empty());
        serde_json::from_str::<Vec<String>>(&out).unwrap()
    };
    assert!(list().is_empty());
    let initial = p.read("image");
    let name = format!("é-{}.watt", "a".repeat(150));
    p.put("source", "(module)");
    let preview = p.cli(&["disk", "put", "image", &name, "source", "--dry-run"], 0);
    assert!(preview.contains("Create") && preview.contains("No changes saved"));
    assert_eq!(p.read("image"), initial);
    let rev = preview.split_whitespace().last().unwrap();
    p.cli(
        &["disk", "put", "image", &name, "source", "--revision", rev],
        0,
    );
    assert!(p
        .cli(&["disk", "put", "image", &name, "source", "--dry-run"], 0)
        .contains("Unchanged"));
    p.put("source", "new");
    let changed = p.read("image");
    assert!(p
        .cli(&["disk", "put", "image", &name, "source", "--dry-run"], 0)
        .contains("Replace"));
    for flags in [
        &["--dry-run", "--revision", rev][..],
        &["--revision", rev],
        &["--dry-run", "--dry-run"],
    ] {
        let mut args = vec!["disk", "put", "image", &name, "source"];
        args.extend_from_slice(flags);
        assert!(streams(&p, &args, 2).0.is_empty());
    }
    assert_eq!(p.read("image"), changed);
    p.cli(&["disk", "put", "image", "abc.watt", "source"], 0);
    assert_eq!(
        list(),
        ["/home/abc.watt".to_string(), format!("/home/{name}")]
    );
    assert_eq!(p.cli(&["disk", "cat", "image", &list()[1]], 0), "(module)");
    assert!(streams(&p, &["disk", "list", "missing", "--json"], 2)
        .0
        .is_empty());
}
