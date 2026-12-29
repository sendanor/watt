//! Linux host acceptance, separate from ordinary Cargo tests. Compile with
//! rustc --edition 2021 --test tests/build-service/verify.rs -L dependency=DEPS
//! --extern serde_json=JSON_RLIB --extern sha2=SHA2_RLIB -o VERIFY
//! using the matching locked build. Supply WATT_SERVICE_TEST_CLI (the sealed
//! current watt) and WATT_SERVICE_TEST_CONFIG (the approved private policy).
//!
//! Copy project/ verbatim into a fresh non-Git source root. The operator
//! excludes all writers, approves build, test, read and pull only, and
//! reserves the actual host resources including an exclusive test window
//! on an idle, preprovisioned ledger. Use empty scratch and output, a new
//! socket and at least two retained jobs. Keep the output and profiles as
//! evidence. This check never provisions, edits or resets host state itself.
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const ENTRY: &str = "main.watt";
const DEST: &str = "panels.wasm";

fn input(name: &str) -> PathBuf {
    let path = PathBuf::from(std::env::var_os(name).unwrap_or_else(|| panic!("missing {name}")));
    assert!(path.is_absolute());
    assert_eq!(path.canonicalize().unwrap(), path);
    path
}

fn snapshot(root: &Path) -> String {
    let mut sha = Sha256::new_with_prefix(b"watt-source-snapshot-v1\0");
    sha.update((ENTRY.len() as u64).to_le_bytes());
    sha.update(ENTRY);
    sha.update(2u64.to_le_bytes());
    for (name, bytes) in [
        (
            "lib/size.watt",
            include_bytes!("project/lib/size.watt").as_slice(),
        ),
        (ENTRY, include_bytes!("project/main.watt").as_slice()),
    ] {
        let path = root.join(name);
        assert!(path.symlink_metadata().unwrap().is_file());
        assert_eq!(fs::read(path).unwrap(), bytes);
        sha.update((name.len() as u64).to_le_bytes());
        sha.update(name);
        sha.update((bytes.len() as u64).to_le_bytes());
        sha.update(Sha256::digest(bytes));
    }
    format!("{:x}", sha.finalize())
}

fn empty(path: &Path) -> bool {
    fs::read_dir(path).unwrap().next().is_none()
}

// Inspect one atomically published file. All header fields except the
// monotonic ticket counter and the complete lack of claims must agree.
fn ledger(path: &Path, epoch: &str) -> (String, u64) {
    let data = fs::read_to_string(path).unwrap();
    let line = data.strip_suffix('\n').unwrap();
    assert!(!line.contains('\n'), "unsettled build reservation");
    let (header, next) = line.rsplit_once('\t').unwrap();
    assert!(header.starts_with("watt-admission-v3\t"));
    assert_eq!(header.split('\t').nth(3), Some(epoch));
    (header.to_owned(), next.parse().unwrap())
}

fn wait(timeout: Duration, mut ready: impl FnMut() -> bool) {
    let start = Instant::now();
    while !ready() {
        assert!(start.elapsed() < timeout, "build service deadline exceeded");
        std::thread::sleep(Duration::from_millis(80));
    }
}

struct Service(Child);

impl Drop for Service {
    fn drop(&mut self) {
        // On assertion failure also relinquish only this supervisor pipe.
        drop(self.0.stdin.take());
        let _ = self.0.wait();
    }
}

struct Client<'a> {
    cli: &'a Path,
    socket: &'a Path,
    release: &'a str,
    timeout: Duration,
}

impl Client<'_> {
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(self.cli);
        command
            .env("WATT_BUILD_SOCKET", self.socket)
            .arg("build")
            .args(args);
        command
    }

    fn cli(&self, args: &[&str]) -> Value {
        let output = self.command(args).arg("--json").output().unwrap();
        assert!(
            output.status.success() && output.stderr.is_empty(),
            "{output:?}"
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }

    fn complete(&self, submitted: &Value) -> Value {
        let job = submitted["identity"]["job"].as_str().unwrap();
        wait(self.timeout, || {
            let status = self.cli(&["status", "--job", job]);
            assert_eq!(status["project"], submitted["identity"]["project"]);
            assert_eq!(status["worker"], "local");
            assert_eq!(status["job"], job);
            assert!(
                matches!(
                    status["status"].as_str(),
                    Some("Queued" | "Running" | "Succeeded")
                ),
                "{status}"
            );
            status["status"] == "Succeeded"
        });
        let result = self.cli(&["result", "--job", job]);
        let receipt = &result["receipt"];
        let queue: Duration = serde_json::from_value(receipt["queued_for"].clone()).unwrap();
        let text = self.command(&["status", "--job", job]).output().unwrap();
        assert!(text.status.success() && text.stderr.is_empty(), "{text:?}");
        let project = submitted["identity"]["project"].as_str().unwrap();
        assert_eq!(
            text.stdout,
            format!(
                "{job}  succeeded\nProject  {project}\nWorker   local\nQueue    {:.3} s\n",
                queue.as_secs_f64()
            )
            .as_bytes()
        );
        assert_eq!(receipt["identity"], submitted["identity"]);
        assert_eq!(receipt["status"], "Succeeded");
        assert_eq!(receipt["exit_code"], 0);
        assert_eq!(receipt.get("error"), Some(&Value::Null));
        result
    }

    fn mcp(&self, version: &str, calls: &[(&str, Value)]) -> Vec<Value> {
        let mut frames = vec![
            json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{
                "protocolVersion":version,"capabilities":{},"clientInfo":{"name":"watt-acceptance","version":"1"}}}),
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}),
        ];
        for (i, (tool, args)) in calls.iter().enumerate() {
            frames.push(json!({"jsonrpc":"2.0","id":i+2,"method":"tools/call",
                "params":{"name":tool,"arguments":args}}));
        }
        let mut child = Command::new(self.cli)
            .env_remove("WATT_BUILD_SOCKET")
            .args(["build", "mcp", "--socket"])
            .arg(self.socket)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let sent: io::Result<()> = frames
            .iter()
            .try_for_each(|frame| writeln!(stdin, "{frame}"));
        drop(stdin);
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success() && output.stderr.is_empty(),
            "{output:?}"
        );
        sent.unwrap();
        let replies: Vec<Value> = std::str::from_utf8(&output.stdout)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(replies.len(), calls.len() + 2);
        for (i, row) in replies.iter().enumerate() {
            assert_eq!(row["jsonrpc"], "2.0");
            assert_eq!(row["id"], i);
            assert!(row.get("error").is_none(), "{row}");
        }
        assert_eq!(
            replies[0]["result"],
            json!({
                "protocolVersion":version, "capabilities":{"tools":{}},
                "serverInfo":{"name":"watt-build","version":self.release}
            })
        );
        schema(&replies[1]["result"]["tools"]);
        replies
            .into_iter()
            .skip(2)
            .map(|row| {
                let result = &row["result"];
                assert_eq!(result["content"][0]["type"], "text");
                if result["isError"] == true {
                    assert!(result.get("structuredContent").is_none());
                    return result["content"][0]["text"].clone();
                }
                assert_eq!(result["isError"], false);
                let text: Value =
                    serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
                if version != "2025-03-26" || result.get("structuredContent").is_some() {
                    assert_eq!(result["structuredContent"], text);
                }
                text
            })
            .collect()
    }
}

fn schema(list: &Value) {
    let tools = list.as_array().unwrap();
    let expected = [
        ("build_submit", json!(["source", "recipe"])),
        ("build_status", json!(["job"])),
        ("build_cancel", json!(["job"])),
        ("build_result", json!(["job"])),
        ("build_artifact_list", json!(["job"])),
        ("build_artifact_get", json!(["job", "artifact"])),
        (
            "build_artifact_pull",
            json!(["job", "artifact", "destination"]),
        ),
    ];
    assert_eq!(tools.len(), expected.len());
    for (name, required) in expected {
        let tool = tools.iter().find(|t| t["name"] == name).unwrap();
        let schema = &tool["inputSchema"];
        assert_eq!(schema["type"], "object");
        assert_eq!(schema["additionalProperties"], false);
        assert_eq!(schema["required"], required);
        let props = &schema["properties"];
        let keys = required.as_array().unwrap();
        let mut fields = keys.len();
        for key in keys {
            assert_eq!(props[key.as_str().unwrap()]["type"], "string");
        }
        if name == "build_submit" {
            assert_eq!(props["recipe"]["enum"], json!(["build", "test"]));
        }
        if name == "build_artifact_get" {
            assert_eq!(
                props["offset"],
                json!({"type":"integer","minimum":0,"maximum":u64::MAX,"default":0})
            );
            assert_eq!(
                props["length"],
                json!({"type":"integer","minimum":1,"maximum":65536,"default":65536})
            );
            fields += 2;
        }
        assert_eq!(props.as_object().unwrap().len(), fields);
    }
}

fn artifact(get: &Value, job: &str, name: &str, media: &str) -> Vec<u8> {
    let bytes: Vec<u8> = serde_json::from_value(get["bytes"].clone()).unwrap();
    let expected = json!({"name":name, "media_type":media, "length":bytes.len(),
        "sha256":format!("{:x}", Sha256::digest(&bytes))});
    assert_eq!(get["op"], "get");
    assert_eq!(get["offset"], 0);
    assert_eq!(get["job"], job);
    assert_eq!(get["artifact"], expected);
    bytes
}

#[test]
fn operator_project_build_and_test_share_a_sealed_cli_and_release_both_jobs() {
    let cli = input("WATT_SERVICE_TEST_CLI");
    let config = input("WATT_SERVICE_TEST_CONFIG");
    let owner = fs::metadata("/proc/self").unwrap().uid();
    let control = config.symlink_metadata().unwrap();
    assert!(control.is_file() && control.nlink() == 1 && control.uid() == owner);
    assert_eq!(control.mode() & 0o7777, 0o600);
    let sealed = cli.symlink_metadata().unwrap();
    assert!(sealed.is_file() && (sealed.uid() == owner || sealed.uid() == 0));
    assert!(sealed.mode() & 0o222 == 0 && sealed.mode() & 0o111 != 0);
    let mut magic = [0; 4];
    fs::File::open(&cli)
        .unwrap()
        .read_exact(&mut magic)
        .unwrap();
    assert_eq!(&magic, b"\x7fELF", "expected the sealed native executable");
    let policy: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
    let dir = |name: &str| PathBuf::from(policy[name].as_str().unwrap());
    let source = dir("source");
    let socket = dir("socket");
    let scratch = dir("scratch");
    let output = dir("output");
    let profiles = dir("profiles");
    let destination = output.join(DEST);
    let ledger_path = Path::new(policy["admission"]["ledger"].as_str().unwrap()).join("ledger");
    let epoch = policy["admission"]["epoch"].as_str().unwrap();
    let (header, next) = ledger(&ledger_path, epoch);
    let mut sha = Sha256::new();
    io::copy(&mut fs::File::open(&cli).unwrap(), &mut sha).unwrap();
    let pin = format!("{:x}", sha.finalize());
    assert_eq!(policy["compiler_sha256"], pin);
    assert_eq!(policy["immutable_source"], true);
    assert_eq!(
        policy["grants"],
        json!({"build":true,"test":true,"read":true,"pull":true,"cancel":false})
    );
    assert!(source
        .ancestors()
        .all(|p| !p.join(".git").try_exists().unwrap()));
    assert_eq!(fs::read_dir(&source).unwrap().count(), 2);
    assert_eq!(fs::read_dir(source.join("lib")).unwrap().count(), 1);
    let expected = snapshot(&source);
    assert!(empty(&scratch) && empty(&output));
    assert!(!socket.try_exists().unwrap());
    let version = Command::new(&cli).arg("--version").output().unwrap();
    assert!(
        version.status.success() && version.stderr.is_empty(),
        "{version:?}"
    );
    let release = std::str::from_utf8(&version.stdout)
        .unwrap()
        .strip_prefix("watt ")
        .unwrap()
        .strip_suffix('\n')
        .unwrap();
    assert!(!release.is_empty());
    let client = Client {
        cli: &cli,
        release,
        socket: &socket,
        timeout: Duration::from_millis(policy["limits"]["time_ms"].as_u64().unwrap()),
    };
    let mut service = Service(
        Command::new(&cli)
            .args(["build", "serve", "--config"])
            .arg(&config)
            .env_remove("WATT_BUILD_SOCKET")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    wait(client.timeout, || {
        assert!(
            service.0.try_wait().unwrap().is_none(),
            "service exited during startup"
        );
        socket
            .symlink_metadata()
            .is_ok_and(|m| m.file_type().is_socket() && m.mode() & 0o777 == 0o600)
    });

    let identity = |response: &Value, recipe: &str| {
        assert_eq!(response["op"], "submit");
        let id = &response["identity"];
        assert_eq!(id["project"], policy["project"]);
        assert_eq!(id["entry"], ENTRY);
        assert_eq!(id["version"], 1);
        assert_eq!(id["compiler_sha256"], pin);
        assert_eq!(id["snapshot"], expected);
        assert_eq!(id["recipe"], recipe);
        let job = id["job"].as_str().unwrap();
        assert!(!job.is_empty() && job.bytes().all(|b| b.is_ascii_digit() || b == b'-'));
        job.to_owned()
    };
    let settled = |job: &str, count: u64| {
        wait(client.timeout, || empty(&scratch));
        assert!(profiles.join(job).is_dir());
        assert_eq!(ledger(&ledger_path, epoch), (header.clone(), next + count));
    };
    let build = client.cli(&["submit", "--source", ENTRY, "--recipe", "build"]);
    let first = identity(&build, "Build");
    let result = client.complete(&build);
    settled(&first, 1);
    let list = client.cli(&["artifact", "list", "--job", &first]);
    let get = client.cli(&[
        "artifact",
        "get",
        "--job",
        &first,
        "--artifact",
        "module.wasm",
    ]);
    let diagnostics = client.cli(&["artifact", "get", "--job", &first, "--artifact", "stderr"]);
    assert_eq!(list, json!([diagnostics["artifact"], get["artifact"]]));
    assert_eq!(
        artifact(&diagnostics, &first, "stderr", "application/octet-stream"),
        b"build cache: bypass (disabled)\n"
    );
    let wasm = artifact(&get, &first, "module.wasm", "application/wasm");
    assert!(wasm.starts_with(b"\0asm\x01\0\0\0"));
    assert!(empty(&output), "unexpected automatic installation");
    let pull = client.cli(&[
        "artifact",
        "pull",
        "--job",
        &first,
        "--artifact",
        "module.wasm",
        "--destination",
        DEST,
    ]);
    assert_eq!(pull["artifact"], get["artifact"]);
    assert_eq!(pull["destination"], DEST);
    assert_eq!(fs::read(&destination).unwrap(), wasm);
    let installed = fs::File::open(&destination).unwrap();
    let before = installed.metadata().unwrap();
    let run = Command::new(&cli)
        .env_remove("WATT_BUILD_SOCKET")
        .arg("run")
        .arg(&destination)
        .output()
        .unwrap();
    assert!(run.status.success() && run.stderr.is_empty(), "{run:?}");
    assert_eq!(run.stdout, b"42\n");

    // Independent stdio process, same service and grant. Read a CLI job,
    // reject a second install and an undeclared argument, then submit Test.
    let old = client.mcp(
        "2025-03-26",
        &[
            ("build_result", json!({"job":first})),
            ("build_artifact_list", json!({"job":first})),
            (
                "build_artifact_get",
                json!({"job":first,"artifact":"module.wasm"}),
            ),
            (
                "build_artifact_pull",
                json!({"job":first,"artifact":"module.wasm","destination":DEST}),
            ),
            (
                "build_submit",
                json!({"recipe":"test","source":ENTRY,"project":"another"}),
            ),
            ("build_submit", json!({"recipe":"test","source":ENTRY})),
        ],
    );
    assert_eq!(old[0], result);
    assert_eq!(old[1]["job"], first);
    assert_eq!(old[1]["artifacts"], list);
    assert_eq!(old[2], get);
    assert_eq!(old[3], "Build operation failed.");
    assert_eq!(old[4], "Invalid build tool or arguments.");
    let test = &old[5];
    let second = identity(test, "Test");
    assert_ne!(first, second);
    assert_eq!(
        test["identity"]["generation"],
        build["identity"]["generation"]
    );
    let receipt = client.complete(test);
    settled(&second, 2);
    let new = client.mcp(
        "2025-11-25",
        &[
            ("build_status", json!({"job":second})),
            ("build_result", json!({"job":second})),
            ("build_artifact_list", json!({"job":second})),
            (
                "build_artifact_get",
                json!({"job":second,"artifact":"stdout"}),
            ),
            (
                "build_artifact_get",
                json!({"job":second,"artifact":"stderr"}),
            ),
            ("build_cancel", json!({"job":second})),
        ],
    );
    assert_eq!(new[0]["job"], second);
    assert_eq!(new[0]["status"], "Succeeded");
    assert_eq!(new[1], receipt);
    assert_eq!(new[2]["job"], second);
    assert_eq!(
        new[2]["artifacts"],
        json!([new[3]["artifact"], new[4]["artifact"]])
    );
    let log = artifact(&new[3], &second, "stdout", "application/octet-stream");
    assert_eq!(log, b"PASS test_main (1)\n");
    assert_eq!(artifact(&new[4], &second, "stderr", "application/octet-stream"),
        b"build cache: bypass (disabled)\ntest cache: bypass (requires an ordinary compiled suite and target)\n");
    assert_eq!(new[5], "Build operation failed.");
    drop(service.0.stdin.take());
    wait(Duration::from_secs(8), || {
        service.0.try_wait().unwrap().is_some()
    });
    assert!(service.0.wait().unwrap().success());
    assert_eq!(
        io::copy(&mut service.0.stdout.take().unwrap(), &mut io::sink()).unwrap(),
        0
    );
    assert!(!socket.try_exists().unwrap());
    assert!(empty(&scratch));
    assert_eq!(ledger(&ledger_path, epoch), (header, next + 2));
    assert_eq!(snapshot(&source), expected);
    assert_eq!(fs::read_dir(&output).unwrap().count(), 1);
    let after = destination.symlink_metadata().unwrap();
    assert_eq!((after.dev(), after.ino()), (before.dev(), before.ino()));
    assert_eq!(after.modified().unwrap(), before.modified().unwrap());
    assert_eq!(fs::read(destination).unwrap(), wasm);
    println!(
        "compiler {pin}\nsnapshot {expected}\nbuild {first}\ntest {second}\nmodule {}",
        get["artifact"]["sha256"]
    );
}
