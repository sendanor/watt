//! Bridge the WATTLE Git command to fixed local Git operations.
use super::{resolve, Mount};
use anyhow::{bail, ensure, Context, Result};
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};

type Args<'a> = &'a [String];

pub(super) fn run(mount: &Mount, args: Args<'_>) -> Result<u32> {
    ensure!(mount.git, "Git requires the host grant --allow-git");
    mount.disk.with_current_directory(|root| {
        let git = Git(root);
        git.check_worktree()?;
        match args {
            [op] if op == "status" => git.show(&[
                "status", "--porcelain=v1", "--untracked-files=all", "--ignore-submodules=all",
                "--", "files/",
            ]),
            [op, rest @ ..] if op == "diff" && (rest.is_empty() || rest == ["--cached"]) => {
                let mut command = vec!["diff", "--no-ext-diff", "--no-textconv", "--no-renames",
                    "--ignore-submodules=all"];
                if !rest.is_empty() {
                    command.push("--cached");
                }
                command.extend(["--", "files/"]);
                git.show(&command)
            }
            [op, paths @ ..] if op == "add" && !paths.is_empty() => {
                let mut command = vec!["add".into(), "--".into()];
                for path in paths {
                    let path = resolve(&mount.disk, &mount.cwd, path)?;
                    ensure!(!path.is_empty() && !mount.disk.is_dir(&path), "git add requires a file path");
                    let name = format!("files/{path}");
                    if !mount.disk.exists(&path) {
                        let tracked = git.checked(&["ls-files", "-z", "--", &name])?;
                        ensure!(tracked.strip_suffix(&[0]) == Some(name.as_bytes()),
                            "git add requires a saved or tracked file");
                    }
                    command.push(name);
                }
                git.show(&command.iter().map(String::as_str).collect::<Vec<_>>())
            }
            [op, flag, message] if op == "commit" && flag == "-m" && !message.trim().is_empty() => {
                git.commit(message)
            }
            _ => bail!("expected git status, git diff [--cached], git add FILE... or git commit -m MESSAGE"),
        }?;
        Ok(0)
    })
}

struct Git<'a>(&'a Path);

impl Git<'_> {
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new("git");
        command.env_clear();
        for name in ["PATH", "SystemRoot"] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        command
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env("GIT_ALLOW_PROTOCOL", "")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .args([
                "--no-pager",
                "--no-optional-locks",
                "--literal-pathspecs",
                "-C",
            ])
            .arg(self.0)
            .args([
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "core.attributesFile=/dev/null",
                "-c",
                "color.ui=false",
                "-c",
                "gc.auto=0",
                "-c",
                "maintenance.auto=false",
                "-c",
                "commit.gpgSign=false",
            ])
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            // Git diagnostics can contain native paths or configuration values.
            .stderr(Stdio::null());
        command
    }

    fn output(&self, args: &[&str]) -> Result<(Option<i32>, Vec<u8>)> {
        let limit = crate::host::allowance("WATT_GIT_OUTPUT_BYTES", 8 << 20)?;
        ensure!(
            limit < isize::MAX as u64,
            "WATT_GIT_OUTPUT_BYTES exceeds address space"
        );
        let mut child = self.command(args).spawn().context("start host Git")?;
        let mut bytes = Vec::new();
        let read = child
            .stdout
            .take()
            .unwrap()
            .take(limit + 1)
            .read_to_end(&mut bytes);
        if read.is_err() || bytes.len() as u64 > limit {
            let _ = child.kill();
        }
        let status = child.wait()?;
        read?;
        ensure!(
            bytes.len() as u64 <= limit,
            "Git output exceeds {limit} bytes (WATT_GIT_OUTPUT_BYTES)"
        );
        Ok((status.code(), bytes))
    }

    fn checked(&self, args: &[&str]) -> Result<Vec<u8>> {
        let (status, bytes) = self.output(args)?;
        ensure!(status == Some(0), "Git {} failed", args[0]);
        Ok(bytes)
    }

    fn show(&self, args: &[&str]) -> Result<()> {
        let bytes = self.checked(args)?;
        crate::output::deliver(std::io::stdout().write_all(&bytes), ())?;
        Ok(())
    }

    fn line(&self, args: &[&str]) -> Result<String> {
        let line = String::from_utf8(self.checked(args)?)?;
        Ok(line.trim_end_matches(['\r', '\n']).to_owned())
    }

    fn check_worktree(&self) -> Result<()> {
        let top = self.line(&["rev-parse", "--show-toplevel"])?;
        ensure!(
            Path::new(&top).canonicalize()? == self.0.canonicalize()?,
            "Git requires a directory disk at the root of its own worktree"
        );
        // Repository configuration is managed by the host. A clean filter
        // could still run for an ordinary status, diff or add operation.
        let (status, _) = self.output(&["config", "--name-only", "--get-regexp", "^filter\\."])?;
        ensure!(
            status == Some(1),
            "WATTLE Git requires a worktree without Git filters"
        );
        Ok(())
    }

    fn commit(&self, message: &str) -> Result<()> {
        let branch = self.line(&["symbolic-ref", "HEAD"])?;
        ensure!(
            branch.starts_with("refs/heads/"),
            "Git requires a checked-out branch"
        );
        let gitdir = self.line(&["rev-parse", "--absolute-git-dir"])?;
        for operation in [
            "MERGE_HEAD",
            "CHERRY_PICK_HEAD",
            "REVERT_HEAD",
            "sequencer",
            "rebase-merge",
            "rebase-apply",
        ] {
            ensure!(
                !Path::new(&gitdir).join(operation).exists(),
                "Git operation already in progress"
            );
        }
        // Validate the immutable staged tree, then compare and swap the
        // checked-out branch. A later index update cannot enter this commit.
        let base = self.line(&["rev-parse", "--verify", "HEAD"])?;
        let tree = self.line(&["write-tree"])?;
        let raw = self.checked(&[
            "diff-tree",
            "--no-commit-id",
            "--raw",
            "--no-renames",
            "-r",
            "-z",
            &base,
            &tree,
        ])?;
        ensure!(!raw.is_empty(), "No staged changes");
        let mut entries = raw
            .strip_suffix(&[0])
            .context("invalid staged Git tree")?
            .split(|&byte| byte == 0);
        while let Some(header) = entries.next() {
            let name = std::str::from_utf8(entries.next().context("missing staged Git path")?)?;
            let path = name
                .strip_prefix("files/")
                .context("Staged changes outside /home")?;
            ensure!(
                crate::disk::valid(path) && crate::disk::directory_file_name(path),
                "Invalid staged Git path"
            );
            let mode = header
                .split(|&byte| byte == b' ')
                .nth(1)
                .context("missing staged file mode")?;
            ensure!(
                matches!(mode, b"000000" | b"100644" | b"100755"),
                "Git can commit only regular workspace files"
            );
        }
        let commit = self.line(&[
            "commit-tree",
            &tree,
            "-p",
            &base,
            "--no-gpg-sign",
            "-m",
            message,
        ])?;
        self.checked(&["update-ref", "--no-deref", &branch, &commit, &base])?;
        println!("{commit}");
        Ok(())
    }
}
