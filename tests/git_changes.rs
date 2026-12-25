mod common;
use common::Project;
use std::process::{Command, Output};

fn git(project: &Project, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(project.0.join("tree"))
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "{args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap()
}

fn fixture(name: &str) -> Project {
    let project = Project::new(name);
    project.put("shell.watt", include_str!("../bootstrap/shell.watt"));
    project.put("old.watt", "(module)\n");
    project.cli(&["build", "shell.watt", "-o", "watt.wasm"], 0);
    project.cli(
        &["disk", "create", "--dir", "tree", "watt.wasm", "old.watt"],
        0,
    );
    git(&project, &["init", "-q"]);
    git(&project, &["config", "user.name", "WATTLE fixture"]);
    git(
        &project,
        &["config", "user.email", "fixture@example.invalid"],
    );
    git(&project, &["add", "."]);
    git(&project, &["commit", "-qm", "Initial"]);
    project
}

fn shell(project: &Project, args: &[&str], limit: Option<usize>, code: i32) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_watt"));
    command.env_remove("WATT_GIT_OUTPUT_BYTES");
    if let Some(bytes) = limit {
        command.env("WATT_GIT_OUTPUT_BYTES", bytes.to_string());
    }
    let output = command
        .current_dir(&project.0)
        .args([
            "run",
            "--shell",
            "--disk",
            "tree",
            "--allow-git",
            "watt.wasm",
            "--",
            "git",
        ])
        .args(args)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(code), "{args:?}: {output:?}");
    output
}

#[test]
fn shell_git_diff_limit_counts_bytes_and_never_prints_a_partial_patch() {
    let project = fixture("git-diff-bytes");
    project.put(
        "tree/files/old.watt",
        &format!(";; {}\n(module)\n", "ä".repeat(300)),
    );
    let head = git(&project, &["rev-parse", "HEAD"]);
    let expected = shell(&project, &["diff"], None, 0).stdout;
    assert!(String::from_utf8_lossy(&expected).contains("äää"));
    let size = expected.len();
    let rejected = shell(&project, &["diff"], Some(size - 1), 2);
    assert!(rejected.stdout.is_empty());
    let error = String::from_utf8_lossy(&rejected.stderr);
    assert!(
        error.contains("WATT_GIT_OUTPUT_BYTES") && error.contains(&(size - 1).to_string()),
        "{error}"
    );
    for limit in [size, size + 1] {
        assert_eq!(shell(&project, &["diff"], Some(limit), 0).stdout, expected);
    }
    assert_eq!(git(&project, &["rev-parse", "HEAD"]), head);
    assert!(git(&project, &["diff", "--cached"]).is_empty());
}

#[test]
fn shell_git_add_stages_both_sides_of_a_saved_rename() {
    let project = fixture("git-rename");
    let original = project.read("tree/files/old.watt");
    std::fs::rename(
        project.0.join("tree/files/old.watt"),
        project.0.join("tree/files/new.watt"),
    )
    .unwrap();
    project.put("tree/files/unrelated.watt", "(module)\n");
    shell(&project, &["add", "new.watt", "missing.watt"], None, 2);
    assert!(git(&project, &["diff", "--cached"]).is_empty());
    shell(&project, &["add", "old.watt", "new.watt"], None, 0);
    shell(&project, &["commit", "-m", "Rename module"], None, 0);
    assert_eq!(
        git(&project, &["show", "HEAD:files/new.watt"]).as_bytes(),
        original
    );
    let paths = git(
        &project,
        &["ls-tree", "-r", "--name-only", "HEAD", "--", "files/"],
    );
    assert!(!paths.contains("files/old.watt") && !paths.contains("files/unrelated.watt"));
}
