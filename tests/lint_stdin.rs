mod common;
use common::Project;
use std::io::Write;
use std::process::{Command, Output, Stdio};

fn workspace(layout: &str) -> Project {
    let p = Project::new(&format!("lint-stdin-{layout}"));
    for (name, source) in [
        ("watt", include_str!("../bootstrap/shell.watt")),
        ("source", include_str!("../bootstrap/source.watt")),
        ("compiler", include_str!("../bootstrap/compiler.watt")),
    ] {
        let input = format!("{name}.watt");
        let output = format!("{name}.wasm");
        p.put(&input, source);
        p.cli(&["build", &input, "-o", &output], 0);
    }
    p.put("first.watt", "(module (func $first))");
    p.put("clean.watt", "(module)");
    p.put("unfinished.watt", "(module (func");
    p.put("wrong.watt", "(module (func (result i32) (f64.const 1)))");
    p.put("with space.watt", "(module (func $last))");
    p.cli(
        &[
            "disk",
            "create",
            layout,
            "dev",
            "watt.wasm",
            "source.wasm",
            "compiler.wasm",
            "first.watt",
            "clean.watt",
            "unfinished.watt",
            "wrong.watt",
            "with space.watt",
        ],
        0,
    );
    p
}

fn shell(p: &Project, args: &[&str], input: &str, expected: i32) -> Output {
    shell_with_budget(p, args, input, None, expected)
}

fn shell_with_budget(
    p: &Project,
    args: &[&str],
    input: &str,
    budget: Option<&str>,
    expected: i32,
) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_watt"));
    if let Some(budget) = budget {
        command.env("WATT_SHELL_LAUNCHES", budget);
    } else {
        command.env_remove("WATT_SHELL_LAUNCHES");
    }
    let mut child = command
        .current_dir(&p.0)
        .args(["run", "--shell", "--disk", "dev", "watt.wasm", "--"])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let output = std::thread::scope(|scope| {
        let writer = scope.spawn(move || {
            if let Err(error) = stdin.write_all(input.as_bytes()) {
                assert_eq!(error.kind(), std::io::ErrorKind::BrokenPipe);
            }
        });
        let output = child.wait_with_output().unwrap();
        writer.join().unwrap();
        output
    });
    assert_eq!(
        output.status.code(),
        Some(expected),
        "{args:?}: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

#[test]
fn lint_stdin_bounds_child_launches_and_can_check_155_files() {
    let p = workspace("--dir");
    let paths = (1..=155)
        .map(|i| format!("case-{i:03}.watt"))
        .collect::<Vec<_>>();
    for (index, path) in paths.iter().enumerate() {
        let source = if index == 32 {
            "(module (func $warning))"
        } else {
            "(module)"
        };
        p.put(&format!("dev/files/{path}"), source);
    }
    let before = p.cli(&["disk", "snapshot", "dev", "--paths"], 0);
    let lines = paths
        .iter()
        .map(|path| format!("lint {path} --style --source-only --strict --json\n"))
        .collect::<Vec<_>>();
    let batch = ["--lint-batch"];
    let first = shell(&p, &batch, &lines[..32].concat(), 0);
    assert_eq!(String::from_utf8_lossy(&first.stdout).lines().count(), 32);
    for args in [&batch[..], &[]] {
        let exhausted = shell(&p, args, &lines[..33].concat(), 2);
        assert_eq!(exhausted.stdout, first.stdout);
        let error = String::from_utf8(exhausted.stderr).unwrap();
        assert!(
            error.contains("shell launch 33 exceeds limit 32"),
            "{error}"
        );
        assert!(error.contains("WATT_SHELL_LAUNCHES"), "{error}");
        assert!(!error.contains("backtrace"), "{error}");
    }
    let raised = shell_with_budget(&p, &batch, &lines[..33].concat(), Some("33"), 1);
    assert_eq!(String::from_utf8_lossy(&raised.stdout).lines().count(), 33);
    assert!(raised.stderr.is_empty());
    let complete = shell_with_budget(&p, &batch, &lines.concat(), Some("155"), 1);
    assert_eq!(
        String::from_utf8_lossy(&complete.stdout).lines().count(),
        155
    );
    let native = Command::new(env!("CARGO_BIN_EXE_watt"))
        .current_dir(p.0.join("dev/files"))
        .args([
            "lint",
            "--batch",
            "--style",
            "--source-only",
            "--strict",
            "--json",
            "--",
        ])
        .args(&paths)
        .output()
        .unwrap();
    assert_eq!(native.status.code(), complete.status.code());
    assert_eq!(native.stdout, complete.stdout);
    assert_eq!(native.stderr, complete.stderr);

    // Both shell modes receive a fresh grant. Over-budget mutating sessions
    // discard even successful earlier writes.
    let write = "build clean.watt leaked.wasm\nbuild clean.watt skipped.wasm\n";
    let rollback = shell_with_budget(&p, &[], write, Some("1"), 2);
    assert!(String::from_utf8_lossy(&rollback.stderr).contains("shell launch 2 exceeds limit 1"));
    assert!(!p.0.join("dev/files/leaked.wasm").exists());
    assert!(!p.0.join("dev/files/skipped.wasm").exists());
    let retry = shell_with_budget(&p, &batch, &lines[154], Some("1"), 0);
    assert!(retry.stderr.is_empty());
    assert_eq!(String::from_utf8_lossy(&retry.stdout).lines().count(), 1);
    assert_eq!(p.cli(&["disk", "snapshot", "dev", "--paths"], 0), before);

    for budget in ["0", "+1", "1 ", "4294967296"] {
        let rejected = shell_with_budget(&p, &batch, &lines[0], Some(budget), 2);
        let error = String::from_utf8(rejected.stderr).unwrap();
        assert!(rejected.stdout.is_empty());
        assert!(error.contains("WATT_SHELL_LAUNCHES"), "{error}");
        assert!(!error.contains("backtrace"), "{error}");
    }
}

#[test]
fn lint_stdin_preserves_report_order_and_aggregates_exit_statuses() {
    for layout in ["--dir", "--indexed"] {
        let p = workspace(layout);
        let before = p.cli(&["disk", "snapshot", "dev", "--paths"], 0);
        let image = (layout == "--indexed").then(|| p.read("dev"));
        let cases = [
            (
                "first.watt",
                &["--style", "--source-only", "--strict"][..],
                1,
            ),
            ("clean.watt", &["--json", "--strict"], 0),
            (
                "unfinished.watt",
                &["--style", "--source-only", "--strict", "--json"],
                2,
            ),
            ("missing.watt", &["--json"], 2),
            ("wrong.watt", &["--style", "--strict"], 2),
            (
                "with space.watt",
                &["--style", "--source-only", "--strict", "--json"],
                1,
            ),
            ("first.watt", &["--style", "--source-only", "--strict"], 1),
        ];
        let mut lines = Vec::new();
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let mut first = Vec::new();
        for (index, (file, flags, code)) in cases.into_iter().enumerate() {
            let args = ["lint", file]
                .into_iter()
                .chain(flags.iter().copied())
                .collect::<Vec<_>>();
            let output = shell(&p, &args, "", code);
            if index == 0 {
                first.clone_from(&output.stdout);
            }
            stdout.extend(output.stdout);
            stderr.extend(output.stderr);
            lines.push(format!("watt lint \"{file}\" {}", flags.join(" ")));
        }
        let input = lines.join("\r\n");
        assert_eq!(shell(&p, &[], &input, 1).stdout, first);
        for commands in [
            input.clone(),
            format!("{input}\nexit\ncp first.watt escaped.watt\n"),
        ] {
            let output = shell(&p, &["--lint-batch"], &commands, 2);
            assert_eq!(output.stdout, stdout);
            assert_eq!(output.stderr, stderr);
        }
        shell(&p, &["--lint-batch"], "lint clean.watt --json\n", 0);
        shell(
            &p,
            &["--lint-batch"],
            "lint first.watt --style --source-only --strict\nexit\n",
            1,
        );
        shell(&p, &["--lint-batch"], "cp first.watt leaked.watt\n", 2);
        assert_eq!(p.cli(&["disk", "snapshot", "dev", "--paths"], 0), before);
        if let Some(image) = image {
            assert_eq!(p.read("dev"), image);
        }
    }
}

#[test]
fn lint_stdin_discards_successful_renderer_writes() {
    let p = workspace("--indexed");
    p.put("writer.wat", include_str!("wasi-disk.wat"));
    p.put("input.watt", "(module)");
    p.cli(&["build", "writer.wat", "-o", "writer.wasm"], 0);
    p.cli(&["disk", "put", "dev", "source.wasm", "writer.wasm"], 0);
    p.cli(&["disk", "put", "dev", "input.watt", "input.watt"], 0);
    let before = p.read("dev");
    let output = shell(
        &p,
        &["--lint-batch"],
        "lint input.watt --style --source-only\n",
        0,
    );
    assert_eq!(output.stdout, b"(module)");
    assert_eq!(p.read("dev"), before);
    let control = shell(
        &p,
        &["lint", "input.watt", "--style", "--source-only"],
        "",
        0,
    );
    assert_eq!(control.stdout, output.stdout);
    assert_eq!(p.cli(&["disk", "cat", "dev", "result.watt"], 0), "(module)");
}
