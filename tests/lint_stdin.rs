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
    let mut child = Command::new(env!("CARGO_BIN_EXE_watt"))
        .current_dir(&p.0)
        .args(["run", "--shell", "--disk", "dev", "watt.wasm", "--"])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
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
