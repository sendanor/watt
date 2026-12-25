mod common;
use common::Project;
use std::process::Command;

fn git(p: &Project, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(p.0.join("tree"))
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn shell_git_stages_and_commits_only_the_granted_worktree() {
    let p = Project::new("git-worktree");
    p.put("shell.watt", include_str!("../bootstrap/shell.watt"));
    p.put("main.watt", "(module)\n");
    p.cli(&["build", "shell.watt", "-o", "watt.wasm"], 0);
    p.cli(
        &["disk", "create", "--dir", "tree", "watt.wasm", "main.watt"],
        0,
    );
    git(&p, &["init", "-q"]);
    git(&p, &["config", "user.name", "WATTLE fixture"]);
    git(&p, &["config", "user.email", "fixture@example.invalid"]);
    p.put("tree/host.txt", "host only");
    p.put("tree/files/removed.watt", "(module)");
    git(&p, &["add", "."]);
    git(&p, &["commit", "-qm", "Initial"]);
    let head = git(&p, &["rev-parse", "HEAD"]);
    p.put("tree/files/main.watt", "(module ;; updated\n)\n");
    p.put("tree/files/-draft.watt", "(module)\n");
    p.put("tree/host.txt", "host edit");
    std::fs::remove_file(p.0.join("tree/files/removed.watt")).unwrap();
    let shell = |args: &[&str], code| {
        let mut command = vec![
            "run",
            "--shell",
            "--disk",
            "tree",
            "--allow-git",
            "watt.wasm",
            "--",
            "git",
        ];
        command.extend_from_slice(args);
        p.cli(&command, code)
    };
    assert!(p
        .cli(
            &[
                "run",
                "--shell",
                "--disk",
                "tree",
                "watt.wasm",
                "--",
                "git",
                "status"
            ],
            2
        )
        .contains("--allow-git"));
    assert!(shell(&["--help"], 0).contains("--allow-git"));
    let status = shell(&["status"], 0);
    assert!(status.contains("files/main.watt") && status.contains("files/-draft.watt"));
    assert!(!status.contains("host.txt"));
    assert!(shell(&["diff"], 0).contains("updated"));
    for denied in [
        &["add", "../host.txt"][..],
        &["add", "/etc/shadow"],
        &["push"],
        &["diff", "--no-index"],
    ] {
        shell(denied, 2);
    }
    shell(&["add", "main.watt", "-draft.watt", "removed.watt"], 0);
    let staged = shell(&["diff", "--cached"], 0);
    assert!(staged.contains("updated") && staged.contains("-draft.watt"));
    git(&p, &["add", "host.txt"]);
    let denied = shell(&["commit", "-m", "Publish workspace changes"], 2);
    assert!(denied.contains("outside /home"), "{denied}");
    assert_eq!(git(&p, &["rev-parse", "HEAD"]), head);
    git(&p, &["reset", "-q", "HEAD", "--", "host.txt"]);
    let commit = shell(&["commit", "-m", "Publish workspace changes"], 0);
    assert_eq!(commit, git(&p, &["rev-parse", "HEAD"]));
    assert_ne!(commit, head);
    git(&p, &["worktree", "add", "-qb", "qa-fixture", "../linked"]);
    p.put("linked/files/main.watt", "(module ;; linked only\n)\n");
    let linked = |args: &[&str]| {
        let mut command = vec![
            "run",
            "--shell",
            "--disk",
            "linked",
            "--allow-git",
            "watt.wasm",
            "--",
            "git",
        ];
        command.extend_from_slice(args);
        p.cli(&command, 0)
    };
    assert!(linked(&["diff"]).contains("linked only"));
    linked(&["add", "main.watt"]);
    let second = linked(&["commit", "-m", "Record linked worktree change"]);
    assert_ne!(commit, second);
    assert_eq!(commit, git(&p, &["rev-parse", "HEAD"]));
    assert_eq!(second, git(&p, &["rev-parse", "qa-fixture"]));
    assert!(!git(&p, &["show", "HEAD:files/main.watt"]).contains("linked only"));
    let files = git(
        &p,
        &["diff-tree", "--no-commit-id", "--name-only", "-r", "HEAD"],
    );
    assert_eq!(
        files,
        "files/-draft.watt\nfiles/main.watt\nfiles/removed.watt\n"
    );
    assert!(shell(&["status"], 0).is_empty());
    assert_eq!(p.read("tree/host.txt"), b"host edit");
    assert!(shell(&["commit", "-m", "Empty"], 2).contains("No staged changes"));
    git(&p, &["config", "filter.fixture.clean", "false"]);
    assert!(shell(&["status"], 2).contains("without Git filters"));
}
