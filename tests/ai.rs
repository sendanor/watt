mod common;
use common::Project;
use std::io::Write;
use std::process::{Command, Stdio};

const ASK: &str = include_str!("../examples/ask.watt");

fn run(p: &Project, args: &[&str], input: &str, status: i32) -> String {
    // No test can reuse the developer's credentials or Codex home.
    let mut command = Command::new(env!("CARGO_BIN_EXE_watt"));
    command.env_clear();
    if let Some(output) = std::env::var_os("LLVM_PROFILE_FILE") {
        command.env("LLVM_PROFILE_FILE", output);
    }
    if input == "custom endpoint" {
        command.env("WATT_OPENAI_BASE_URL", "invalid");
    }
    let mut child = command
        .current_dir(&p.0)
        .env(
            "PATH",
            if args.contains(&"codex") {
                p.0.clone().into_os_string()
            } else {
                std::env::var_os("PATH").unwrap()
            },
        )
        .env("HOME", &p.0)
        .env("CODEX_HOME", &p.0)
        .env("OPENAI_API_KEY", "synthetic-only")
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
    let result = child.wait_with_output().unwrap();
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(!log.contains("synthetic-only"));
    assert_eq!(result.status.code(), Some(status), "{args:?}: {log}");
    log
}

fn build(p: &Project, name: &str, source: &str) {
    p.put("command.watt", source);
    p.cli(&["build", "command.watt", "-o", name], 0);
}

#[test]
fn explicit_text_capability() {
    let p = Project::new("ai-command");
    build(&p, "ask.wasm", ASK);
    for args in [
        &["run", "--wasi", "ask.wasm"][..],
        &["run", "--wasi", "ask.wasm", "--", "--allow-ai", "echo"],
        &["run", "--allow-ai", "echo", "ask.wasm"],
        &[
            "run",
            "--wasi",
            "--root",
            ".",
            "--allow-ai",
            "echo",
            "ask.wasm",
        ],
        &[
            "run",
            "--wasi",
            "--allow-ai",
            "echo",
            "--ai-command",
            "ask.wasm",
            "ask.wasm",
        ],
        &["run", "--wasi", "--allow-ai", "other", "ask.wasm"],
    ] {
        p.cli(args, 2);
    }
    let echo = ["run", "--wasi", "--allow-ai", "echo", "ask.wasm"];
    assert_eq!(run(&p, &echo, "λ 🤖\nignored", 0), "λ 🤖\n");
    assert_eq!(run(&p, &echo, "no newline", 0), "no newline\n");
    run(&p, &echo, "\n", 1);
    run(&p, &echo, &"a".repeat(8193), 1);
    // No WATT_MODEL. Fail before any network call, with no error body.
    assert_eq!(
        run(
            &p,
            &["run", "--wasi", "--allow-ai", "openai", "ask.wasm"],
            "prompt",
            4
        ),
        ""
    );
    run(
        &p,
        &["run", "--wasi", "--allow-ai", "openai", "ask.wasm"],
        "custom endpoint",
        4,
    );
    // The isolated PATH has no adapter. Never fall back to another provider.
    run(
        &p,
        &["run", "--wasi", "--allow-ai", "codex", "ask.wasm"],
        "prompt",
        4,
    );
    assert!(p
        .cli(&["explain", "file.watt", "--mcp-port", "0"], 2)
        .contains("WATT_MCP_PORT"));
}

#[test]
fn check_memory_before_spending_and_never_partially_write() {
    let p = Project::new("ai-memory");
    build(
        &p,
        "bounds.wasm",
        r#"(module
      (import "watt_ai_v1" "generate" (func $ask (param i32 i32 i32 i32) (result i32)))
      (memory (export "memory") 1)
      (data (i32.const 0) "abc\ff")
      (func (export "_start")
        (if (i32.ne (call $ask (i32.const -1) (i32.const 1) (i32.const 0) (i32.const 8)) (i32.const -1)) (then unreachable))
        (if (i32.ne (call $ask (i32.const 0) (i32.const 1) (i32.const 65535) (i32.const 2)) (i32.const -1)) (then unreachable))
        (if (i32.ne (call $ask (i32.const 0) (i32.const 1) (i32.const 0) (i32.const 32769)) (i32.const -1)) (then unreachable))
        (if (i32.ne (call $ask (i32.const 3) (i32.const 1) (i32.const 0) (i32.const 1)) (i32.const -1)) (then unreachable))
        (if (i32.ne (call $ask (i32.const 0) (i32.const 3) (i32.const 3) (i32.const 2)) (i32.const -2)) (then unreachable))
        (if (i32.ne (i32.load8_u (i32.const 3)) (i32.const 255)) (then unreachable))
        (if (i32.ne (call $ask (i32.const 0) (i32.const 1) (i32.const 3) (i32.const 1)) (i32.const -3)) (then unreachable))))"#,
    );
    p.cli(&["run", "--wasi", "--allow-ai", "echo", "bounds.wasm"], 0);
}

#[test]
fn shell_pins_bytes_and_shares_budget() {
    let p = Project::new("ai-shell");
    build(&p, "shell.wasm", include_str!("../bootstrap/shell.watt"));
    build(&p, "tools.wasm", include_str!("../bootstrap/tools.watt"));
    build(&p, "ask.wasm", ASK);
    build(&p, "replacement.wasm", &ASK.replace("32768", "32767"));
    std::fs::copy(p.0.join("ask.wasm"), p.0.join("copy.wasm")).unwrap();
    p.cli(
        &[
            "disk",
            "create",
            "dev",
            "ask.wasm",
            "shell.wasm",
            "tools.wasm",
            "replacement.wasm",
            "copy.wasm",
        ],
        0,
    );
    p.cli(
        &[
            "run",
            "--shell",
            "--disk",
            "dev",
            "--allow-ai",
            "echo",
            "shell.wasm",
        ],
        2,
    );
    let saved = p.read("dev");
    let args = [
        "run",
        "--shell",
        "--disk",
        "dev",
        "--allow-ai",
        "echo",
        "--ai-command",
        "ask.wasm",
        "shell.wasm",
    ];
    assert_eq!(run(&p, &args, "exec ask.wasm\nhello\nexit\n", 0), "hello\n");
    assert_eq!(
        run(
            &p,
            &args,
            "exec ask.wasm\nfirst\nexec ask.wasm\nsecond\n",
            3
        ),
        "first\n"
    );
    for script in [
        "exec copy.wasm\n",
        "cp replacement.wasm ask.wasm\nexec ask.wasm\n",
    ] {
        assert!(
            run(&p, &args, script, 2).contains("unsupported command import watt_ai_v1.generate")
        );
    }
    assert_eq!(p.read("dev"), saved);
    assert_eq!(run(&p, &args, "exec ask.wasm\nrestored\n", 0), "restored\n");
}
