use super::*;
use serde_json::json;

fn action(words: &str) -> Result<Option<Action>> {
    parse(
        &words
            .split_whitespace()
            .map(str::to_owned)
            .collect::<Vec<_>>(),
    )
}

#[test]
fn build_cli_preserves_ordinary_file_builds_and_explains_each_job_verb() -> Result<()> {
    for name in [
        "serve", "mcp", "submit", "status", "cancel", "result", "artifact", "subimt",
    ] {
        for options in [
            "-o result",
            "--root --job -o out",
            "--json -o out",
            "--claims --source -o out",
        ] {
            assert!(action(&format!("{name} {options}"))?.is_none());
        }
    }
    for input in ["serve", "mcp", "artifact unknown", "artifact list"] {
        assert!(action(input)?.is_none(), "{input}");
    }
    assert!(parse(&[])?.is_none());
    assert!(action("submit")?.is_none());
    assert!(action("status --json")?.is_none());
    assert!(action("serve --root --config -o out")?.is_none());
    assert!(action("mcp --compare --socket -o out")?.is_none());

    let Some(Action::Help(overview)) = action("--help")? else {
        panic!("expected build help")
    };
    for topic in [
        "SOURCE -o MODULE.wasm",
        "--root DIR",
        "--json",
        "examples/hello.wat",
        "Build jobs",
    ] {
        assert!(overview.contains(topic), "{topic}");
    }
    for topic in [
        "serve",
        "mcp",
        "submit",
        "status",
        "cancel",
        "result",
        "artifact",
        "artifact list",
        "artifact get",
        "artifact pull",
    ] {
        let Some(Action::Help(help)) = action(&format!("{topic} --help"))? else {
            panic!("{topic}")
        };
        assert!(help.contains(&format!("watt build {topic} ")));
        assert!(help.contains("Example"));
        assert!(matches!(
            action(&format!("{topic} --version"))?,
            Some(Action::Version)
        ));
    }
    for input in ["serve --config missing --help", "mcp --socket missing -h"] {
        assert!(matches!(action(input)?, Some(Action::Help(_))));
    }
    assert!(action("serve --config missing -- --help").is_err());
    assert!(matches!(
        action("mcp --socket missing --version")?,
        Some(Action::Version)
    ));
    assert!(matches!(action("--version")?, Some(Action::Version)));
    Ok(())
}

#[test]
fn build_cli_selects_explicit_transports_and_typed_requests() -> Result<()> {
    assert!(matches!(action("serve --config /a/service.json")?,
        Some(Action::Serve(path)) if path == std::path::Path::new("/a/service.json")));
    assert!(matches!(action("mcp --socket=/a/build.sock")?,
        Some(Action::Mcp(path)) if path == std::path::Path::new("/a/build.sock")));
    assert!(
        matches!(action("submit --format json --source -x.watt --recipe test")?,
        Some(Action::Request(Request::Submit { recipe: super::super::Recipe::Test, entry }, Format::Json))
            if entry == "-x.watt")
    );
    assert!(matches!(action("status --job id --json")?,
        Some(Action::Request(Request::Status { job }, Format::Json)) if job == "id"));
    assert!(matches!(action("cancel --job id")?,
        Some(Action::Request(Request::Cancel { job }, Format::Text)) if job == "id"));
    assert!(matches!(action("result --job id --format text")?,
        Some(Action::Request(Request::Result { job }, Format::Text)) if job == "id"));
    assert!(matches!(action("artifact list --job id --json")?,
        Some(Action::Request(Request::List { job }, Format::Json)) if job == "id"));
    assert!(
        matches!(action("artifact get --artifact stdout --format json --job id --offset 9 --length 11")?,
        Some(Action::Request(Request::Get { job, artifact, offset: 9, length: 11 }, Format::Json))
            if job == "id" && artifact == "stdout")
    );
    assert!(
        matches!(action("artifact pull --destination=--help --job id --artifact stdout")?,
        Some(Action::Request(Request::Pull { destination, .. }, Format::Text)) if destination == "--help")
    );
    Ok(())
}

#[test]
fn build_cli_rejects_malformed_selected_commands_with_local_help() {
    for (input, topic) in [
        ("artifact get --artifact stdout", "artifact get"),
        ("artifact pull --destination file", "artifact pull"),
        ("serve --config", "serve"),
        ("mcp --socket /a/socket --config /a/path", "mcp"),
        ("submit --source main.watt --recipe test -o out", "submit"),
        ("submit --source main.watt", "submit"),
        ("submit --format text", "submit"),
        ("submit --source ../escape.watt --recipe build", "submit"),
        ("status --format --job id", "status"),
        ("status --job id --format xml", "status"),
        ("status --job id --json --format json", "status"),
        ("cancel --job id --job another", "cancel"),
        (
            "artifact pull --job id --artifact stdout --destination ../output",
            "artifact pull",
        ),
        (
            "artifact get --job id --artifact stdout --length 65537",
            "artifact get",
        ),
        ("artifact typo --job id", "artifact"),
    ] {
        let Err(error) = action(input) else {
            panic!("{input}")
        };
        assert!(
            error
                .to_string()
                .contains(&format!("watt build {topic} --help")),
            "{error}"
        );
    }
}

// Fill an actual byte slice to one byte short of the final newline.
fn check_short_text(request: &Request, response: &Value) -> Result<()> {
    struct Bounded<'a>(&'a mut [u8]);
    impl std::fmt::Write for Bounded<'_> {
        fn write_str(&mut self, text: &str) -> std::fmt::Result {
            use std::io::Write;
            self.0
                .write_all(text.as_bytes())
                .map_err(|_| std::fmt::Error)
        }
    }
    let complete = render(request, response, Format::Text)?.0;
    let prefix = complete.strip_suffix('\n').unwrap().as_bytes();
    let mut buf = vec![0; prefix.len()];
    let err = render_into(&mut Bounded(&mut buf), request, response).unwrap_err();
    assert!(err.is::<std::fmt::Error>());
    assert_eq!(buf, prefix);
    Ok(())
}

#[test]
fn build_cli_renders_known_statuses_and_terminal_outcomes_without_guessing() -> Result<()> {
    let identity = json!({
        "job": "one", "project": "demo", "entry": "app/main.watt",
        "recipe": "Test", "os": "linux", "arch": "x86_64",
    });
    let accepted = json!({"op":"submit","identity":identity});
    let submit = Request::Submit {
        recipe: super::super::Recipe::Test,
        entry: "app/main.watt".into(),
    };
    assert_eq!(
        render(&submit, &accepted, Format::Text)?,
        (
            "one  submitted\nProject  demo\nWorker platform  linux/x86_64\n".into(),
            true
        )
    );

    check_short_text(&submit, &accepted)?;
    let build = Request::Submit {
        recipe: super::super::Recipe::Build,
        entry: "app/main.watt".into(),
    };
    assert!(render(&build, &accepted, Format::Text).is_err());
    let mut submitted = accepted.clone();
    submitted["identity"]["recipe"] = json!("Build");
    assert_eq!(
        render(&build, &submitted, Format::Text)?,
        render(&submit, &accepted, Format::Text)?
    );
    let request = Request::Status { job: "one".into() };
    let queued = json!({"op":"status","job":"one","project":"demo","worker":"local-linux",
        "status":"Queued","queued_for":{"secs":3,"nanos":25_000_000}});
    assert_eq!(
        render(&request, &queued, Format::Text)?.0,
        "one  queued\nProject  demo\nWorker   local-linux\nQueue    3.025 s\n"
    );
    for (state, word) in [
        ("Running", "running"),
        ("Cancelled", "cancelled"),
        ("Failed", "failed"),
        ("Succeeded", "succeeded"),
    ] {
        let value = json!({"op":"status","job":"one","status":state,"project":"demo","worker":"local-linux"});
        assert_eq!(
            render(&request, &value, Format::Text)?.0,
            format!("one  {word}\nProject  demo\nWorker   local-linux\n")
        );
        let (json, passed) = render(&request, &value, Format::Json)?;
        assert!(passed && json.ends_with('\n'));
        assert_eq!(serde_json::from_str::<Value>(&json)?, value);
    }
    let cancel = Request::Cancel { job: "one".into() };
    for (state, passed) in [
        ("Succeeded", false),
        ("Running", false),
        ("Cancelled", true),
    ] {
        assert_eq!(
            render(
                &cancel,
                &json!({"op":"cancel","job":"one","status":state}),
                Format::Text
            )?
            .1,
            passed
        );
    }
    let result = Request::Result { job: "one".into() };
    let failed = json!({"op":"result","receipt":{"identity":identity,"status":"Failed","exit_code":2,"error":null}});
    let (text, passed) = render(&result, &failed, Format::Text)?;
    assert!(!passed);
    assert!(text.contains("Exit     2\n"));
    let mut malformed = failed.clone();
    malformed["receipt"]["exit_code"] = json!("2");
    for format in [Format::Json, Format::Text] {
        assert!(render(&result, &malformed, format)
            .unwrap_err()
            .to_string()
            .contains("invalid build response exit code"));
    }
    let host = json!({"op":"result","receipt":{"identity":identity,"status":"Failed","exit_code":null,"error":"bad\nline"}});
    let (text, passed) = render(&result, &host, Format::Text)?;
    assert!(!passed && text.contains("Error    bad\\nline\n"));
    let cancelled = json!({"op":"result","receipt":{"identity":identity,"status":"Cancelled","exit_code":null,"error":null}});
    assert!(!render(&result, &cancelled, Format::Json)?.1);
    for (state, code, error) in [
        ("Succeeded", Some(2), Some("failed")),
        ("Succeeded", Some(0), Some("failed")),
        ("Cancelled", Some(0), None),
        ("Failed", Some(0), None),
        ("Failed", None, None),
        ("Failed", None, Some("")),
    ] {
        let reply = json!({"op":"result","receipt":{"identity":identity,"status":state,"exit_code":code,"error":error}});
        for format in [Format::Text, Format::Json] {
            assert!(render(&result, &reply, format).is_err());
        }
    }
    let succeeded = json!({"op":"result","receipt":{"identity":identity,"status":"Succeeded","exit_code":0,"error":null}});
    assert!(render(&result, &succeeded, Format::Json)?.1);
    Ok(())
}

#[test]
fn build_cli_lists_empty_and_nonempty_artifacts_and_preserves_chunk_bytes() -> Result<()> {
    let list = Request::List { job: "one".into() };
    let empty = json!({"op":"list","job":"one","artifacts":[]});
    assert_eq!(render(&list, &empty, Format::Json)?, ("[]\n".into(), true));
    assert_eq!(
        render(&list, &empty, Format::Text)?,
        ("No artifacts for one.\n".into(), true)
    );
    let sha256 = "0123456789abcdef".repeat(4);
    let row =
        json!({"name":"stdout","media_type":"application/octet-stream","length":3,"sha256":sha256});
    let value = json!({"op":"list","job":"one","artifacts":[row]});
    assert_eq!(
        render(&list, &value, Format::Text)?.0,
        format!("Artifacts for one\nstdout  3 bytes  {sha256}\n")
    );
    assert_eq!(
        serde_json::from_str::<Value>(&render(&list, &value, Format::Json)?.0)?,
        value["artifacts"]
    );
    let get = Request::Get {
        job: "one".into(),
        artifact: "stdout".into(),
        offset: 1,
        length: 10,
    };
    let chunk = json!({"op":"get","job":"one","artifact":row,"offset":1,"bytes":[0,255]});
    assert_eq!(
        render(&get, &chunk, Format::Text)?.0,
        "stdout  2 bytes at offset 1 of 3  Job one\n"
    );
    assert_eq!(
        serde_json::from_str::<Value>(&render(&get, &chunk, Format::Json)?.0)?,
        chunk
    );
    check_short_text(&get, &chunk)?;
    let pull = Request::Pull {
        job: "one".into(),
        artifact: "stdout".into(),
        destination: "output.txt".into(),
    };
    let installed = json!({"op":"pull","job":"one","artifact":row,"destination":"output.txt"});
    check_short_text(&pull, &installed)?;
    assert_eq!(
        render(&pull, &installed, Format::Text)?.0,
        "Installed output.txt  3 bytes  Job one\n"
    );
    Ok(())
}

#[test]
fn build_cli_does_not_render_malformed_or_misdirected_responses() {
    let request = Request::Status { job: "one".into() };
    for wrong in [
        Value::Null,
        json!({"op":"cancel","job":"one","project":"p","worker":"w","status":"Running"}),
        json!({"op":"status","job":"another","project":"p","worker":"w","status":"Running"}),
        json!({"op":"status","job":"one","project":"p","worker":"w","status":"Unknown"}),
        json!({"op":"status","job":"one","project":"p","status":"Running"}),
    ] {
        for format in [Format::Json, Format::Text] {
            assert!(render(&request, &wrong, format).is_err());
        }
    }
    let list = Request::List { job: "one".into() };
    assert!(render(&list, &json!({"op":"list","job":"one"}), Format::Json).is_err());
    let get = Request::Get {
        job: "one".into(),
        artifact: "stdout".into(),
        offset: 0,
        length: 1,
    };
    let row = json!({"name":"stdout","media_type":"application/octet-stream","length":1,"sha256":"0".repeat(64)});
    for bad_length in [Value::Null, json!(-1), json!("1")] {
        let mut malformed = row.clone();
        malformed["length"] = bad_length;
        let reply = json!({"op":"list","job":"one","artifacts":[malformed]});
        for format in [Format::Json, Format::Text] {
            assert_eq!(
                render(&list, &reply, format).unwrap_err().to_string(),
                "invalid build response field length"
            );
        }
    }
    let wrong = json!({"op":"get","job":"one","artifact":row,"offset":0,"bytes":[256]});
    assert!(render(&get, &wrong, Format::Json).is_err());
}

#[test]
fn build_cli_mcp_rejects_bad_deadline_and_truncated_input_before_dispatch() -> Result<()> {
    use crate::build_jobs::{local::Endpoint, Scratch};
    use std::fs;
    use std::os::unix::fs::DirBuilderExt;
    use std::process::Command;
    use std::time::{SystemTime, UNIX_EPOCH};

    let home = fs::canonicalize(std::env::var_os("HOME").context("test home")?)?;
    let root = home.join(format!(
        "watt-mcp-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    fs::DirBuilder::new().mode(0o700).create(&root)?;
    let _scratch = Scratch(root.clone());
    let socket = root.join("private");
    let _endpoint = Endpoint::bind(&socket, client_settings()?)?;
    let cli = std::env::current_exe()?
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("watt");
    // A valid request missing its final newline must never be dispatched.
    let truncated = root.join("truncated");
    fs::write(&truncated, br#"{"jsonrpc":"2.0","id":0,"method":"ping"}"#)?;
    for (timeout, expected) in [
        (
            "0",
            "WATT_MCP_MAX_TIMEOUT_MS must be a positive decimal integer",
        ),
        ("2000", "oversized or truncated MCP message"),
    ] {
        let output = Command::new(&cli)
            .current_dir(&root)
            .args(["build", "mcp", "--socket"])
            .arg(&socket)
            .env("WATT_MCP_MAX_TIMEOUT_MS", timeout)
            .env("WATT_MCP_MESSAGE_BYTES", "4096")
            .stdin(fs::File::open(&truncated)?)
            .output()?;
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(output.stdout.is_empty());
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(expected),
            "{output:?}"
        );
    }
    Ok(())
}
