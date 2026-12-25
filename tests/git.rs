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

fn shell_command(project: &Project, disk: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_watt"));
    command.current_dir(&project.0).args([
        "run",
        "--shell",
        "--disk",
        disk,
        "--allow-git",
        "watt.wasm",
        "--",
    ]);
    command
}

#[test]
fn shell_git_stages_and_commits_only_the_granted_worktree() {
    let p = Project::new("git-worktree");
    p.put("shell.watt", include_str!("../bootstrap/shell.watt"));
    p.put("main.watt", "(module)\n");
    p.cli(&["build", "shell.watt", "-o", "watt.wasm"], 0);
    p.put("tools.watt", include_str!("../bootstrap/tools.watt"));
    p.cli(&["build", "tools.watt", "-o", "tools.wasm"], 0);
    p.cli(
        &[
            "disk",
            "create",
            "--dir",
            "tree",
            "watt.wasm",
            "tools.wasm",
            "main.watt",
        ],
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
    #[cfg(unix)]
    {
        use std::{os::fd::OwnedFd, os::unix::net::UnixStream, process::Stdio};
        let (reader, writer) = UnixStream::pair().unwrap();
        drop(reader);
        let output = shell_command(&p, "tree")
            .args(["git", "diff"])
            .stdout(Stdio::from(OwnedFd::from(writer)))
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        assert!(output.stderr.is_empty());
    }
    let mut session = shell_command(&p, "tree")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    session
        .stdin
        .take()
        .unwrap()
        .write_all(b"cp main.watt pending.watt\ngit add pending.watt\n")
        .unwrap();
    let output = session.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("Save pending shell edits"));
    assert!(!p.0.join("tree/files/pending.watt").exists());
    // An ordinary nested disk cannot use Git discovery to reach the parent.
    p.cli(&["disk", "create", "--dir", "tree/nested", "watt.wasm"], 0);
    assert!(p
        .cli(
            &[
                "run",
                "--shell",
                "--disk",
                "tree/nested",
                "--allow-git",
                "watt.wasm",
                "--",
                "git",
                "status"
            ],
            2
        )
        .contains("root of its own worktree"));
    assert!(p
        .cli(&["run", "--disk", "tree", "--allow-git", "watt.wasm"], 2)
        .contains("requires --shell"));
    git(&p, &["init", "--bare", "-q", "../remote.git"]);
    git(&p, &["remote", "add", "origin", "../remote.git"]);
    for denied in [
        &["add", "../host.txt"][..],
        &["add", "/etc/shadow"],
        &["push", "origin", "HEAD"],
        &["fetch", "origin"],
        &["diff", "--no-index"],
    ] {
        shell(denied, 2);
    }
    assert!(git(&p, &["--git-dir=../remote.git", "for-each-ref"]).is_empty());
    assert!(git(&p, &["for-each-ref", "refs/remotes"]).is_empty());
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
