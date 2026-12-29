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
            if args.contains(&"codex") || args.contains(&"echo") {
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
        &[
            "run",
            "--wasi",
            "--allow-ai",
            "echo",
            "--ai-requests",
            "2",
            "ask.wasm",
        ],
        &["run", "--ai-requests", "0", "ask.wasm"],
        &["run", "--ai-requests", "33", "ask.wasm"],
        &["run", "--ai-requests", "x", "ask.wasm"],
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

#[test]
fn shell_explains_only_a_saved_excerpt_without_parsing_or_granting_a_child() {
    let p = Project::new("ai-excerpt");
    build(&p, "shell.wasm", include_str!("../bootstrap/shell.watt"));
    build(&p, "tools.wasm", include_str!("../bootstrap/tools.watt"));
    build(&p, "ask.wasm", ASK);
    // A replacement installed on the developer disk must not select the
    // material that an authorized built-in operation sends to a provider.
    build(
        &p,
        "source.wasm",
        r#"(module (memory (export "memory") 1) (func (export "_start") unreachable))"#,
    );
    p.cli(
        &[
            "disk",
            "create",
            "dev",
            "shell.wasm",
            "tools.wasm",
            "ask.wasm",
            "source.wasm",
        ],
        0,
    );
    p.put("draft", "private\n(func $missing\r  λ\r\nprivate");
    p.cli(&["disk", "put", "dev", "src/main.watt", "draft"], 0);
    let before = p.read("dev");
    let args = [
        "run",
        "--shell",
        "--disk",
        "dev",
        "--allow-ai",
        "echo",
        "--ai-command",
        "explain",
        "shell.wasm",
    ];
    let result = run(
        &p,
        &args,
        "cd src\nexplain --json --lines=2-3 --question 'What is λ?'\n",
        0,
    );
    let report: serde_json::Value = serde_json::from_str(&result).unwrap();
    assert_eq!(report["path"], "src/main.watt");
    assert_eq!(report["lines"], "2-3");
    let snapshot: serde_json::Value =
        serde_json::from_str(&p.cli(&["disk", "snapshot", "dev"], 0)).unwrap();
    assert_eq!(report["revision"], snapshot["revision"]);
    let prompt = report["explanation"].as_str().unwrap();
    assert!(!prompt.contains("private"));
    let data: serde_json::Value =
        serde_json::from_str(&prompt[prompt.find('{').unwrap()..]).unwrap();
    assert_eq!(
        data,
        serde_json::json!({"question":"What is λ?","first":2,"snippet":"(func $missing\r  λ\r"})
    );
    let out = run(&p, &args, "explain /home/src/main.watt --lines 2\npwd\n", 0);
    assert!(out.contains("(func $missing") && out.ends_with("/home\n") && !out.contains("private"));
    assert!(!out.contains("λ"));
    for (script, message) in [
        (
            "explain src/main.watt --lines 2-1\n",
            "Invalid source line range",
        ),
        (
            "explain src/main.watt --mcp-port 123\n",
            "requires --allow-ai mcp",
        ),
        (
            "explain src/main.watt\nexplain src/main.watt\n",
            "budget exhausted",
        ),
        ("explain ask.wasm\n", "expected WAT"),
        ("exec ask.wasm\n", "unsupported command import"),
    ] {
        let log = run(&p, &args, script, 2);
        assert!(log.contains(message), "{log}");
    }
    let mut child = args;
    child[7] = "ask.wasm";
    assert!(run(&p, &child, "explain src/main.watt\n", 2).contains("use --ai-command explain"));
    let mut unavailable = args;
    unavailable[5] = "openai";
    assert!(run(&p, &unavailable, "explain src/main.watt\n", 2).contains("AI request failed"));
    unavailable[5] = "mcp";
    assert!(run(&p, &unavailable, "explain src/main.watt\n", 2).contains("WATT_MCP_PORT"));
    child[5] = "mcp";
    run(&p, &child, "", 2);
    assert_eq!(before, p.read("dev"));
    let copied: serde_json::Value = serde_json::from_str(&run(
        &p,
        &args,
        "cp src/main.watt b.watt\nexplain b.watt --json\n",
        0,
    ))
    .unwrap();
    let after: serde_json::Value =
        serde_json::from_str(&p.cli(&["disk", "snapshot", "dev"], 0)).unwrap();
    assert_ne!(copied["revision"], snapshot["revision"]);
    assert_eq!(copied["revision"], after["revision"]);
    let broken = include_str!("../bootstrap/shell.watt").replace(
        "(call $invoke (i32.const 3) (i32.const 6) (i32.const 6000))",
        "(call $invoke (i32.const 3) (i32.const 1) (i32.const 6000))",
    );
    build(&p, "broken.wasm", &broken);
    p.cli(&["disk", "put", "dev", "shell.wasm", "broken.wasm"], 0);
    assert!(run(&p, &args, "explain src/main.watt\n", 2).contains("invalid explain request"));
}

#[test]
fn shell_mcp_explanation_is_bound_to_the_host_port_and_disk_revision() {
    use std::io::{BufRead, BufReader};
    struct Server(std::process::Child);
    impl Drop for Server {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let p = Project::new("ai-mcp");
    build(&p, "shell.wasm", include_str!("../bootstrap/shell.watt"));
    p.put("broken.watt", "private\n(func $broken\nprivate");
    p.cli(
        &[
            "disk",
            "create",
            "--dir",
            "dev",
            "shell.wasm",
            "broken.watt",
        ],
        0,
    );
    let token = "synthetic-local-explanation-test-only";
    let path = std::env::var_os("PATH").unwrap();
    let mut server = Server(
        Command::new("node")
            .args([
                "scripts/mcp/server.cjs",
                "--http",
                "0",
                "--allow-ai",
                "echo",
                "--disk",
            ])
            .arg(p.0.join("dev"))
            .env_clear()
            .env("PATH", &path)
            .env("WATT", env!("CARGO_BIN_EXE_watt"))
            .env("WATT_MCP_TOKEN", token)
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut banner = String::new();
    BufReader::new(server.0.stderr.take().unwrap())
        .read_line(&mut banner)
        .unwrap();
    let port = banner
        .trim()
        .strip_prefix("WATT MCP listening at http://127.0.0.1:")
        .unwrap()
        .strip_suffix("/mcp")
        .unwrap();
    let call = |requested: &str, credential: &str, code: i32| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_watt"));
        cmd.current_dir(&p.0)
            .env_clear()
            .env("PATH", &path)
            .env("WATT_MCP_TOKEN", credential)
            .env("WATT_MCP_PORT", port);
        if let Some(output) = std::env::var_os("LLVM_PROFILE_FILE") {
            cmd.env("LLVM_PROFILE_FILE", output);
        }
        let output = cmd
            .args([
                "run",
                "--shell",
                "--disk",
                "dev",
                "--allow-ai",
                "mcp",
                "--ai-command",
                "explain",
                "shell.wasm",
                "--",
                "explain",
                "broken.watt",
                "--lines",
                "2",
                "--mcp-port",
                requested,
                "--json",
            ])
            .output()
            .unwrap();
        let log = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!log.contains(token) && !log.contains("private"));
        assert_eq!(output.status.code(), Some(code), "{log}");
        log
    };
    assert!(call("0", token, 2).contains("port must match"));
    assert!(call(port, "not-authorized", 2).contains("AI request failed"));
    let result: serde_json::Value = serde_json::from_str(&call(port, token, 0)).unwrap();
    assert_eq!(result["path"], "broken.watt");
    assert_eq!(result["lines"], "2-2");
    assert!(result["explanation"]
        .as_str()
        .unwrap()
        .contains("(func $broken"));
}

const AUTHOR_SQUARE: &str = include_str!("../examples/square/square.watt");
const AUTHOR_SHELL: &str = include_str!("../bootstrap/shell.watt");

fn author_shell() -> &'static [u8] {
    // One cold build of the exact embedded source and CLI per test process;
    // every standalone named test also performs this cold build. The result
    // is immutable, never persisted across processes or loaded from the cache.
    static SHELL: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    SHELL.get_or_init(|| {
        let p = Project::new("shell-author-immutable");
        p.put("command.watt", AUTHOR_SHELL);
        p.cli(
            &["build", "command.watt", "-o", "shell.wasm", "--no-cache"],
            0,
        );
        p.read("shell.wasm")
    })
}

fn author_project(name: &str) -> (Project, String) {
    let p = Project::new(name);
    let square = AUTHOR_SQUARE;
    let checked = format!(";; @coverage lines >= 100%\n{square}");
    // Copy bytes, never share mutable project files or disk state.
    p.put("command.watt", AUTHOR_SHELL);
    std::fs::write(p.0.join("shell.wasm"), author_shell()).unwrap();
    p.put("main.watt", &checked);
    p.put("checks.watt", include_str!("../examples/agent/checks.watt"));
    p.put("math.watt", include_str!("../examples/agent/math.watt"));
    p.put("secret.watt", "private content");
    p.cli(
        &[
            "disk",
            "create",
            "dev",
            "shell.wasm",
            "main.watt",
            "math.watt",
            "checks.watt",
            "secret.watt",
        ],
        0,
    );
    (p, checked)
}

const AUTHOR_ARGS: [&str; 9] = [
    "run",
    "--shell",
    "--disk",
    "dev",
    "--allow-ai",
    "echo",
    "--ai-command",
    "generate",
    "shell.wasm",
];

struct AuthorChild(std::process::Child);
impl Drop for AuthorChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

// The real adapter talks only to this per-case loopback fixture. Reading the
// answer from a file lets consecutive requests exercise different drafts.
struct AuthorProvider<'a> {
    project: &'a Project,
    _child: AuthorChild,
    path: std::ffi::OsString,
    port: String,
}

impl<'a> AuthorProvider<'a> {
    fn new(p: &'a Project) -> Self {
        use std::io::{BufRead, BufReader};
        let path = std::env::var_os("PATH").unwrap();
        let mut provider = AuthorChild(
            Command::new("node")
                .env_clear()
                .env("PATH", &path)
                .current_dir(&p.0)
                .args([
                    "-e",
                    r#"
const server = require("node:http").createServer(async(req,res)=>{
  let body="";
  for await (const chunk of req) body+=chunk;
  if (req.headers.authorization || body.includes("private content")) return res.destroy();
  const fs=require("node:fs");
  let content=fs.readFileSync("answer","utf8");
  if (content==="interrupt") return res.destroy();
  if (content==="retry") {
    const source=fs.readFileSync("main.watt","utf8");
    content=body.includes("Previous candidate") && body.includes("i32.add") ?
      source : source.replace("i32.mul","i32.add");
  }
  res.end(JSON.stringify({choices:[{finish_reason:"stop", message:{role:"assistant",content}}]}));
});
server.listen(0,"127.0.0.1",()=>console.log(server.address().port));
"#,
                ])
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let mut port = String::new();
        BufReader::new(provider.0.stdout.take().unwrap())
            .read_line(&mut port)
            .unwrap();
        Self {
            project: p,
            _child: provider,
            path,
            port,
        }
    }
    fn invoke(
        &self,
        disk: &str,
        requests: &str,
        command: &[&str],
        reply: &str,
        status: i32,
    ) -> String {
        self.project.put("answer", reply);
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_watt"));
        cmd.current_dir(&self.project.0)
            .env_clear()
            .env("PATH", &self.path)
            .env(
                "WATT_OPENAI_BASE_URL",
                format!("http://127.0.0.1:{}/v1", self.port.trim()),
            )
            .env("WATT_OPENAI_API", "chat")
            .env("WATT_MODEL", "fixture")
            .env("OPENAI_API_KEY", "synthetic-only");
        if let Some(output) = std::env::var_os("LLVM_PROFILE_FILE") {
            cmd.env("LLVM_PROFILE_FILE", output);
        }
        let result = cmd
            .args([
                "run",
                "--shell",
                "--disk",
                disk,
                "--allow-ai",
                "openai",
                "--ai-command",
                command[0],
            ])
            .args(["--ai-requests", requests, "shell.wasm", "--"])
            .args(command)
            .output()
            .unwrap();
        let log = format!(
            "{}{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(result.status.code(), Some(status), "{command:?}: {log}");
        log
    }

    fn request(&self, command: &[&str], reply: &str, status: i32) -> String {
        self.invoke("dev", "1", command, reply, status)
    }
}

fn author_mutant() -> String {
    AUTHOR_SQUARE
        .replace("i32.mul", "i32.add")
        .replace("expect 25", "expect 10")
}

#[test]
fn shell_authoring_prompt_pin_and_grant_denials() {
    let (p, _) = author_project("shell-author-pins");
    let unchanged = p.read("dev");
    let prompt = run(
        &p,
        &AUTHOR_ARGS,
        "generate Add two --use math.watt --output=x.watt --suite checks.watt\n",
        0,
    );
    let input: serde_json::Value =
        serde_json::from_str(&prompt[prompt.find('{').unwrap()..]).unwrap();
    assert_eq!(input["task"], "Add two");
    assert_eq!(input["entries"][0]["file"], "math.watt");
    assert_eq!(input["entries"][1]["file"], "checks.watt");
    assert!(!prompt.contains("private") && !prompt.contains("square"));
    let pin = input["entries"][0]["sha256"].as_str().unwrap();
    run(
        &p,
        &AUTHOR_ARGS,
        &format!("generate task --output x.watt --use math.watt@{pin}\n"),
        0,
    );
    for (line, message) in [
        (
            "generate task --output a.watt --use math.watt@abc",
            "PIN_MISMATCH",
        ),
        (
            "generate task --output a.watt --use math.watt --use math.watt",
            "repeated source",
        ),
        ("generate '   ' --output x.watt", "nonempty task"),
        ("generate task --output main.watt", "new output"),
        ("generate task --output other.wasm", "expected WAT"),
        ("optimize main.watt", "--ai-command optimize"),
        (
            "generate task --output x.watt\ngenerate task --output y.watt",
            "budget exhausted",
        ),
    ] {
        let log = run(&p, &AUTHOR_ARGS, &format!("{line}\n"), 2);
        assert!(log.contains(message), "{log}");
    }
    assert!(run(
        &p,
        &["run", "--shell", "--disk", "dev", "shell.wasm"],
        "optimize\n",
        2
    )
    .contains("--allow-ai"));
    assert_eq!(unchanged, p.read("dev"));
}

#[test]
fn shell_authoring_keeps_immutable_checks_and_limits_the_compiler_snapshot() {
    let (p, checked) = author_project("shell-author-candidates");
    let square = AUTHOR_SQUARE;
    let unchanged = p.read("dev");
    let provider = AuthorProvider::new(&p);
    let create = ["generate", "Square", "--output", "new.watt"];
    assert!(provider
        .request(&create, &format!("```watt\n{square}```"), 0)
        .contains("PASS test_square"));
    let optimize = ["optimize", "main.watt"];
    let preview = provider.request(&optimize, &checked, 0);
    assert!(preview.contains("→") && preview.contains("Preview only"));
    let mutant = author_mutant();
    assert!(provider
        .request(&optimize, &mutant, 2)
        .contains("draft rejected"));
    let linked = r#"(module (import-source "math.watt" "add" (func $a (param i32 i32) (result i32))) (func (export "add") (param i32 i32) (result i32) local.get 0 local.get 1 call $a))"#;
    let add = [
        "generate",
        "Add",
        "--output",
        "new.watt",
        "--suite",
        "checks.watt",
    ];
    assert!(provider
        .request(&add, linked, 2)
        .contains("candidate failed"));
    assert!(provider
        .request(&[&add[..], &["--use", "math.watt"]].concat(), linked, 0)
        .contains("PASS test_add"));
    assert_eq!(unchanged, p.read("dev"));
}

#[test]
fn shell_authoring_enforces_call_budget_and_retries_in_order() {
    let (p, _) = author_project("shell-author-retry");
    let unchanged = p.read("dev");
    let mutant = author_mutant();
    let provider = AuthorProvider::new(&p);
    // Never let an untrusted shell raise the host's default one-call grant.
    let repeat = ["optimize", "--iterations", "2"];
    assert!(provider
        .request(&repeat, &mutant, 2)
        .contains("budget exhausted"));
    let repaired = provider.invoke("dev", "2", &repeat, "retry", 0);
    assert!(repaired.contains("FAIL test_square") && repaired.contains("PASS test_square"));
    assert_eq!(unchanged, p.read("dev"));
}

// Preserve the original ordering precondition for tests that followed the
// completed file-disk checkpoint. Recreate it through the real provider,
// compiler and test path, not a fabricated JSON record or a shared disk.
fn complete_file_checkpoint(p: &Project, provider: &AuthorProvider<'_>, checked: &str) -> String {
    let rejected = provider.invoke(
        "dev",
        "1",
        &["optimize", "--session", "progress.json"],
        &author_mutant(),
        2,
    );
    assert!(rejected.contains("draft rejected"), "{rejected}");
    let read = || p.cli(&["disk", "cat", "dev", "progress.json"], 0);
    let first: serde_json::Value = serde_json::from_str(&read()).unwrap();
    assert_eq!(first["attempts"], 1);
    let accepted = provider.invoke(
        "dev",
        "1",
        &[
            "optimize",
            "--session=progress.json",
            "--iterations=2",
            "--resume",
        ],
        AUTHOR_SQUARE,
        0,
    );
    assert!(accepted.contains("PASS test_square"), "{accepted}");
    let completed = read();
    let done: serde_json::Value = serde_json::from_str(&completed).unwrap();
    assert_eq!(done["attempts"], 2);
    assert_eq!(done["passed"], true);
    assert_eq!(p.cli(&["disk", "cat", "dev", "main.watt"], 0), checked);
    completed
}

fn checkpoint_case(disk: &str) {
    let (p, checked) = author_project(&format!("shell-author-checkpoint-{disk}"));
    let square = AUTHOR_SQUARE;
    let mutant = author_mutant();
    let provider = AuthorProvider::new(&p);
    p.cli(
        &["disk", "create", "--dir", "tree", "shell.wasm", "main.watt"],
        0,
    );
    // The original loop completed dev/progress.json before the tree ran the
    // same name. Restore that exact completed state with real invocations.
    if disk == "tree" {
        complete_file_checkpoint(&p, &provider, &checked);
    }
    // Each case creates both independent disk formats; the opposite disk is
    // a sentinel and must remain byte-identical across every transition.
    fn tree_snapshot(root: &std::path::Path) -> Vec<(std::path::PathBuf, Option<Vec<u8>>)> {
        fn visit(path: &std::path::Path, files: &mut Vec<(std::path::PathBuf, Option<Vec<u8>>)>) {
            for entry in std::fs::read_dir(path).unwrap() {
                let entry = entry.unwrap();
                let kind = entry.file_type().unwrap();
                let path = entry.path();
                if kind.is_dir() {
                    files.push((path.clone(), None));
                    visit(&path, files);
                } else {
                    assert!(kind.is_file());
                    files.push((path.clone(), Some(std::fs::read(path).unwrap())));
                }
            }
        }
        let mut files = Vec::new();
        visit(root, &mut files);
        files.sort_by(|a, b| a.0.cmp(&b.0));
        files
    }
    let tree = || tree_snapshot(&p.0.join("tree"));
    let other_dev = p.read("dev");
    let other_tree = tree();
    let check_other = || {
        if disk == "dev" {
            assert_eq!(tree(), other_tree);
        } else {
            assert_eq!(p.read("dev"), other_dev);
        }
    };
    let start = ["optimize", "--session", "progress.json"];
    let resume = [
        "optimize",
        "--session=progress.json",
        "--iterations=2",
        "--resume",
    ];
    let read = || -> serde_json::Value {
        serde_json::from_str(&p.cli(&["disk", "cat", disk, "progress.json"], 0)).unwrap()
    };
    let rejected = provider.invoke(disk, "1", &start, &mutant, 2);
    assert!(rejected.contains("draft rejected"), "{rejected}");
    assert_eq!(read()["attempts"], 1);
    check_other();
    assert!(provider
        .invoke(disk, "1", &start, square, 2)
        .contains("new session"));
    check_other();
    assert!(provider
        .invoke(
            disk,
            "1",
            &["optimize", "--session=progress.json", "--resume"],
            square,
            2
        )
        .contains("BUDGET_EXHAUSTED"));
    check_other();
    let wrong = [
        "generate",
        "Sum",
        "--output=new.watt",
        "--session=progress.json",
        "--iterations=2",
        "--resume",
    ];
    assert!(provider
        .invoke(disk, "1", &wrong, square, 2)
        .contains("STALE_SESSION"));
    assert_eq!(read()["attempts"], 1);
    check_other();
    assert!(provider
        .invoke(disk, "1", &resume, square, 0)
        .contains("PASS test_square"));
    check_other();
    let done = read();
    assert_eq!(done["attempts"], 2);
    assert_eq!(done["passed"], true);
    assert!(provider
        .invoke(disk, "1", &resume, square, 2)
        .contains("STALE_SESSION"));
    check_other();
    assert_eq!(p.cli(&["disk", "cat", disk, "main.watt"], 0), checked);
    check_other();
}

#[test]
fn shell_authoring_checkpoints_file_disk_independently() {
    checkpoint_case("dev");
}

#[test]
fn shell_authoring_checkpoints_directory_disk_independently() {
    checkpoint_case("tree");
}

#[test]
fn shell_authoring_reserves_interrupted_attempt_and_rejects_pending_edits() {
    let (p, checked) = author_project("shell-author-interrupted");
    let square = AUTHOR_SQUARE;
    let provider = AuthorProvider::new(&p);
    let completed = complete_file_checkpoint(&p, &provider, &checked);
    let check_completed = || {
        assert_eq!(
            p.cli(&["disk", "cat", "dev", "progress.json"], 0),
            completed
        )
    };
    assert!(provider
        .request(&["optimize", "--session=main.watt"], square, 2)
        .contains(".json"));
    check_completed();
    let stopped = ["optimize", "--iterations=3", "--session=interrupted.json"];
    assert!(provider
        .invoke("dev", "3", &stopped, "interrupt", 2)
        .contains("AI request failed"));
    let reservation: serde_json::Value =
        serde_json::from_str(&p.cli(&["disk", "cat", "dev", "interrupted.json"], 0)).unwrap();
    assert_eq!(reservation["attempts"], 1);
    check_completed();
    // A checkpoint never commits edits made earlier in a command stream.
    let mut granted = AUTHOR_ARGS;
    granted[5] = "openai";
    granted[7] = "optimize";
    let before = p.read("dev");
    let log = run(
        &p,
        &granted,
        "mkdir pending\noptimize --session dirty.json\n",
        2,
    );
    assert!(log.contains("pending disk edits"), "{log}");
    assert_eq!(before, p.read("dev"));
    check_completed();
    let broken = include_str!("../bootstrap/shell.watt").replace(
        "(i32.shr_u (i32.sub (local.get $next) (i32.const 19000)) (i32.const 2))",
        "(i32.const 1)",
    );
    assert!(broken.contains("(call $invoke (i32.const 3) (i32.const 1) (i32.const 19000))"));
    build(&p, "broken.wasm", &broken);
    p.cli(&["disk", "put", "dev", "shell.wasm", "broken.wasm"], 0);
    assert!(run(&p, &AUTHOR_ARGS, "generate task --output x.watt\n", 2)
        .contains("invalid authoring request"));
    check_completed();
}

#[test]
fn shell_explain_reports_reply_bytes_without_trapping_or_printing_source() {
    let p = Project::new("ai-explain-reply");
    build(&p, "shell.wasm", include_str!("../bootstrap/shell.watt"));
    p.cli(&["disk", "create", "dev", "shell.wasm"], 0);
    // Echo returns the encoded prompt verbatim. Keep the input allowance
    // above both replies so only the independent reply check can reject one.
    let echo = |source: &str, limit: Option<&str>| {
        p.put("sample.watt", source);
        p.cli(&["disk", "put", "dev", "sample.watt", "sample.watt"], 0);
        let before = p.read("dev");
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_watt"));
        cmd.current_dir(&p.0)
            .env_clear()
            .env("WATT_EXPLAIN_BYTES", "65536");
        if let Some(n) = limit {
            cmd.env("WATT_EXPLAIN_REPLY_BYTES", n);
        }
        if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
            cmd.env("LLVM_PROFILE_FILE", profile);
        }
        let output = cmd
            .args([
                "run",
                "--shell",
                "--disk",
                "dev",
                "--allow-ai",
                "echo",
                "--ai-command",
                "explain",
                "shell.wasm",
                "--",
                "explain",
                "sample.watt",
            ])
            .output()
            .unwrap();
        assert_eq!(p.read("dev"), before);
        output
    };
    // Measure the instruction overhead instead of pinning the prompt text.
    let marker = "excerpt-λ";
    let small = echo(marker, None);
    assert!(small.status.success() && small.stderr.is_empty());
    let size = small.stdout.strip_suffix(b"\n").unwrap().len();
    let exact = format!("{marker}{}", "x".repeat(32768 - size));
    let larger = format!("{exact}x");
    let accepted = echo(&exact, None);
    assert!(accepted.status.success() && accepted.stderr.is_empty());
    assert_eq!(accepted.stdout.strip_suffix(b"\n").unwrap().len(), 32768);
    let rejected = echo(&larger, None);
    let error = String::from_utf8(rejected.stderr).unwrap();
    assert_eq!(rejected.status.code(), Some(2), "{error}");
    assert!(rejected.stdout.is_empty() && !error.contains(marker));
    assert!(
        !error.contains("command trapped") && !error.contains("backtrace"),
        "{error}"
    );
    assert!(
        error.contains("WATT_EXPLAIN_REPLY_BYTES: received 32769 bytes, allowed 32768 bytes"),
        "{error}"
    );
    let raised = echo(&larger, Some("32769"));
    assert!(raised.status.success() && raised.stderr.is_empty());
    assert_eq!(raised.stdout.strip_suffix(b"\n").unwrap().len(), 32769);
    for invalid in ["0", "+32769", "32769 "] {
        let out = echo(marker, Some(invalid));
        let error = String::from_utf8(out.stderr).unwrap();
        assert_eq!(out.status.code(), Some(2), "{error}");
        assert!(out.stdout.is_empty() && error.contains("WATT_EXPLAIN_REPLY_BYTES"));
        assert!(!error.contains("backtrace") && !error.contains(marker));
    }
}

// Exercise the selector directly. No shell argument, disk quota or provider
// reply buffer should impose a separate limit on these two input streams.
fn explain_raw(input: &str, question: &str, budget: &str) -> serde_json::Value {
    let p = Project::new(&format!("explain-raw-{budget}"));
    build(&p, "source.wasm", include_str!("../bootstrap/source.watt"));
    p.put("input", input);
    p.put("question", question);
    let output = Command::new(env!("CARGO_BIN_EXE_watt"))
        .current_dir(&p.0)
        .env("WATT_EXPLAIN_BYTES", budget)
        .env("WATT_MEMORY_BYTES", "33554432")
        .env("WATT_COMMAND_FUEL", "6000000000")
        .env("WATT_COMMAND_TIMEOUT_MS", "90000")
        .args([
            "run",
            "--wasi",
            "--root",
            ".",
            "source.wasm",
            "--",
            "explain",
            "input",
            "1",
            "question",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let frame = String::from_utf8(output.stdout).unwrap();
    let prompt = frame.strip_prefix("1-1\n").unwrap();
    serde_json::from_str(&prompt[prompt.find('{').unwrap()..]).unwrap()
}

#[test]
fn explain_raw_ignores_a_large_unselected_tail() {
    let input = format!("x\n{}", "z".repeat((4 << 20) - 1));
    let data = explain_raw(&input, "Why?", "512");
    assert_eq!(
        data,
        serde_json::json!({"question":"Why?", "first":1, "snippet":"x"})
    );
}

#[test]
fn explain_raw_keeps_large_question_and_snippet_separate() {
    // Split different UTF-8 scalars across the old limit in both streams.
    // The encoded record and retained input together require memory growth.
    let boundary = (4 << 20) - 1;
    let question = format!("{}λ?", "q".repeat(boundary));
    let snippet = format!("{}🛰", "s".repeat(boundary));
    let data = explain_raw(&format!("{snippet}\nexcluded"), &question, "9000000");
    assert_eq!(data["first"], 1);
    assert!(data["question"] == question);
    assert!(data["snippet"] == snippet);
}
