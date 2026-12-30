//! CLI presentation for the typed job protocol. Parsing and rendering do
//! not open a connection, inspect the workspace, or choose host grants.
use super::{broker::Request, frontend};
use crate::output::{json_line, single_line};
use anyhow::{anyhow, bail, ensure, Context, Result};
use serde_json::Value;
use std::fmt::Write;
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Format {
    Text,
    Json,
}

pub enum Action {
    Help(String),
    Version,
    Serve(PathBuf),
    Mcp(PathBuf),
    Request(Request, Format),
}

const JOBS_HELP: &str = "\nBuild jobs
  serve      Start a build service from an operator configuration.
  mcp        Connect a stdio MCP session to an authorized socket.
  submit     Submit a saved project source for build or test.
  status     Read a job's current status.
  cancel     Request cancellation.
  result     Read a completed job's receipt.
  artifact   List, read or install published artifacts.

  watt build submit --help
";

fn help(topic: &str) -> String {
    let (purpose, args, example, request) = match topic {
        "serve" => (
            "Start a private build service. The supervisor must hold the write end of a dedicated pipe to stdin. Close it to stop.",
            "--config FILE",
            "--config /path/to/build-service.json",
            false,
        ),
        "mcp" => (
            "Connect a stdio MCP session to an authorized local build socket.",
            "--socket PATH",
            "--socket /path/to/build.sock",
            false,
        ),
        "submit" => (
            "Submit a project source for build or test. Copy the job identifier to check its status.\nFor an operator-approved saved pair, use --source suite.wasm --recipe test.",
            "--source FILE --recipe build|test",
            "--source app/main.watt --recipe test",
            true,
        ),
        "status" => ("Read the current job status.", "--job ID", "--job JOB_ID", true),
        "cancel" => (
            "Request cancellation and report the resulting status.",
            "--job ID",
            "--job JOB_ID",
            true,
        ),
        "result" => (
            "Read the completed receipt. Failed or cancelled jobs exit with status 1.",
            "--job ID",
            "--job JOB_ID",
            true,
        ),
        "artifact" => (
            "List, read or install published artifacts.",
            "list|get|pull [OPTIONS]",
            "list --help",
            false,
        ),
        "artifact list" => (
            "List a completed job's published artifacts. An empty JSON list is [].",
            "--job ID",
            "--job JOB_ID",
            true,
        ),
        "artifact get" => (
            "Read a bounded artifact chunk. Offset defaults to 0 and length to 65,536 bytes. JSON includes the exact bytes.",
            "--job ID --artifact NAME [--offset N] [--length N]",
            "--job JOB_ID --artifact stdout --length 256 --json",
            true,
        ),
        "artifact pull" => (
            "Install the complete artifact as a new file in the authorized output directory.\nPull never overwrites a file. To keep both copies, repeat with a new destination name.",
            "--job ID --artifact NAME --destination NAME",
            "--job JOB_ID --artifact module.wasm --destination app.wasm",
            true,
        ),
        _ => return crate::help::build_usage() + JOBS_HELP,
    };
    let format = if request { " [--format text|json]" } else { "" };
    let note = if request {
        "\n\nOutput defaults to text. --json is an alias for --format json."
    } else {
        ""
    };
    format!("{purpose}\n\nUsage\n  watt build {topic} {args}{format}{note}\n\nExample\n  watt build {topic} {example}\n")
}

fn help_flag(word: &str) -> bool {
    matches!(word, "--help" | "-h")
}

fn version_flag(word: &str) -> bool {
    matches!(word, "--version" | "-V")
}

fn shortcut(topic: &str, rest: &[String]) -> Option<Action> {
    let [flag] = rest else { return None };
    if help_flag(flag) {
        Some(Action::Help(help(topic)))
    } else if version_flag(flag) {
        Some(Action::Version)
    } else {
        None
    }
}

fn usage_error(topic: &str, message: impl std::fmt::Display) -> anyhow::Error {
    anyhow!("{message}. Run 'watt build {topic} --help' for usage.")
}

fn start_path(topic: &str, rest: &[String], flag: &str) -> Result<Option<Action>> {
    let Some((first, tail)) = rest.split_first() else {
        return Ok(None);
    };
    let attached = first
        .strip_prefix(flag)
        .and_then(|value| value.strip_prefix('='));
    if first != flag && attached.is_none() {
        return Ok(None);
    }
    if let Some(flag) = tail
        .iter()
        .take_while(|word| word.as_str() != "--")
        .find(|word| help_flag(word) || version_flag(word))
    {
        return Ok(shortcut(topic, std::slice::from_ref(flag)));
    }
    let path = match (attached, tail) {
        (Some(path), []) => path,
        (None, [path]) if !path.starts_with('-') => path,
        _ => return Err(usage_error(topic, format_args!("expected {flag} PATH"))),
    };
    ensure!(
        !path.is_empty() && !path.contains(char::is_control),
        "invalid path for {flag}. Run 'watt build {topic} --help' for usage."
    );
    let path = PathBuf::from(path);
    Ok(Some(if topic == "serve" {
        Action::Serve(path)
    } else {
        Action::Mcp(path)
    }))
}

// A legacy file called "submit" can take --root --job or --json -o FILE.
// Only an explicit job option on the job side of the grammar selects it.
fn job_selector(rest: &[String], artifact: bool) -> bool {
    for word in rest {
        match word.as_str() {
            "--source" | "--recipe" | "--job" | "--format" => return true,
            "--json" | "--help" | "-h" | "--version" | "-V" => {}
            "--artifact" | "--offset" | "--length" | "--destination" if artifact => return true,
            word if artifact && word.starts_with("--destination=") => return true,
            _ => break,
        }
    }
    false
}

fn request_options(topic: &str, prefix: &[String], rest: &[String]) -> Result<Option<Action>> {
    let mut forwarded = prefix.to_vec();
    let mut format = None;
    let mut args = rest.iter();
    while let Some(word) = args.next() {
        let next = match word.as_str() {
            "--json" => Format::Json,
            "--format" => match args.next().map(String::as_str) {
                Some("text") => Format::Text,
                Some("json") => Format::Json,
                _ => return Err(usage_error(topic, "expected --format text or json")),
            },
            _ if help_flag(word) => return Ok(Some(Action::Help(help(topic)))),
            _ if version_flag(word) => return Ok(Some(Action::Version)),
            _ => {
                forwarded.push(word.clone());
                // Let the original parser reject missing or malformed operands.
                if matches!(
                    word.as_str(),
                    "--source"
                        | "--recipe"
                        | "--job"
                        | "--artifact"
                        | "--offset"
                        | "--length"
                        | "--destination"
                ) {
                    if let Some(value) = args.next() {
                        forwarded.push(value.clone());
                    }
                }
                continue;
            }
        };
        if format.replace(next).is_some() {
            return Err(usage_error(
                topic,
                "output format was specified more than once",
            ));
        }
    }
    let request = frontend::command(&forwarded)
        .map_err(|error| usage_error(topic, error))?
        .ok_or_else(|| {
            usage_error(
                topic,
                if topic == "submit" {
                    "expected --source FILE and --recipe build or test"
                } else {
                    "expected --job ID"
                },
            )
        })?;
    Ok(Some(Action::Request(
        request,
        format.unwrap_or(Format::Text),
    )))
}

/// Args follow "watt build". None leaves the original source-file path intact.
pub fn parse(args: &[String]) -> Result<Option<Action>> {
    if let Some(action) = shortcut("build", args) {
        return Ok(Some(action));
    }
    let Some((verb, rest)) = args.split_first() else {
        return Ok(None);
    };
    let verb = verb.as_str();
    if !matches!(
        verb,
        "serve" | "mcp" | "submit" | "status" | "cancel" | "result" | "artifact"
    ) {
        return Ok(None);
    }
    if let Some(action) = shortcut(verb, rest) {
        return Ok(Some(action));
    }
    if matches!(verb, "serve" | "mcp") {
        return start_path(
            verb,
            rest,
            if verb == "serve" {
                "--config"
            } else {
                "--socket"
            },
        );
    }
    if verb == "artifact" {
        let Some((action, options)) = rest
            .split_first()
            .filter(|(word, _)| !word.starts_with('-'))
        else {
            return Ok(None);
        };
        let topic = format!("artifact {action}");
        if !matches!(action.as_str(), "list" | "get" | "pull") {
            if job_selector(options, true) || shortcut(&topic, options).is_some() {
                bail!("expected artifact list, get or pull. Run 'watt build artifact --help' for usage.");
            }
            return Ok(None);
        }
        if let Some(action) = shortcut(&topic, options) {
            return Ok(Some(action));
        }
        return if job_selector(options, true) {
            request_options(&topic, &args[..2], options)
        } else {
            Ok(None)
        };
    }
    if job_selector(rest, false) {
        request_options(verb, &args[..1], rest)
    } else {
        Ok(None)
    }
}

fn field<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .with_context(|| format!("invalid build response field {key}"))
}

fn number(value: &Value, key: &str) -> Result<u64> {
    value[key]
        .as_u64()
        .with_context(|| format!("invalid build response field {key}"))
}

fn same(value: &Value, key: &str, expected: &str) -> Result<()> {
    ensure!(
        field(value, key)? == expected,
        "mismatched build response field {key}"
    );
    Ok(())
}

fn status(value: &Value) -> Result<&'static str> {
    match field(value, "status")? {
        "Queued" => Ok("queued"),
        "Running" => Ok("running"),
        "Cancelled" => Ok("cancelled"),
        "Failed" => Ok("failed"),
        "Succeeded" => Ok("succeeded"),
        _ => bail!("invalid build response status"),
    }
}

fn identity(out: &mut dyn Write, value: &Value, required: bool) -> Result<()> {
    if required || value.get("project").is_some() {
        writeln!(out, "Project  {}", single_line(field(value, "project")?))?;
    }
    if value.get("worker").is_some() {
        writeln!(out, "Worker   {}", single_line(field(value, "worker")?))?;
    } else if required {
        writeln!(
            out,
            "Worker platform  {}/{}",
            single_line(field(value, "os")?),
            single_line(field(value, "arch")?)
        )?;
    }
    Ok(())
}

fn artifact(value: &Value) -> Result<super::Artifact> {
    super::Artifact::checked(
        field(value, "name")?,
        field(value, "media_type")?,
        number(value, "length")?,
        field(value, "sha256")?.to_owned(),
    )
}

fn queue_time(out: &mut dyn Write, value: &Value) -> Result<()> {
    if let Some(raw) = value.get("queued_for") {
        let elapsed: std::time::Duration = serde_json::from_value(raw.clone())?;
        writeln!(out, "Queue    {:.3} s", elapsed.as_secs_f64())?;
    }
    Ok(())
}

fn result_text(out: &mut dyn Write, receipt: &Value, job: &str) -> Result<bool> {
    let identity_value = &receipt["identity"];
    same(identity_value, "job", job)?;
    let observed = status(receipt)?;
    ensure!(
        !matches!(observed, "running" | "queued"),
        "expected a terminal build receipt"
    );
    writeln!(out, "{}  {observed}", single_line(job))?;
    identity(out, identity_value, true)?;
    queue_time(out, receipt)?;
    let code = match receipt.get("exit_code") {
        Some(Value::Null) => None,
        Some(Value::Number(n)) => Some(
            n.as_i64()
                .and_then(|i| i32::try_from(i).ok())
                .context("invalid build response exit code")?,
        ),
        _ => bail!("invalid build response exit code"),
    };
    let error = match receipt.get("error") {
        Some(Value::Null) => None,
        Some(Value::String(text)) if !text.is_empty() => Some(text),
        _ => bail!("invalid build response error"),
    };
    // These are the terminal outcomes of Job::finish. A contradictory
    // receipt must never become a machine-readable successful result.
    match (observed, code, error) {
        ("succeeded", Some(0), None) => writeln!(out, "Exit     0")?,
        ("failed", Some(n), None) if n != 0 => writeln!(out, "Exit     {n}")?,
        ("failed", None, Some(reason)) => writeln!(out, "Error    {}", single_line(reason))?,
        ("cancelled", None, None) => {}
        _ => bail!("inconsistent build result"),
    }
    Ok(observed == "succeeded")
}

/// Return the verified presentation and whether the operation succeeded.
/// Transport and malformed responses remain errors for the caller's stderr.
pub fn render(request: &Request, response: &Value, format: Format) -> Result<(String, bool)> {
    let mut out = String::new();
    let (json, success) = render_into(&mut out, request, response)?;
    if format == Format::Json {
        out = json_line(json);
        out.push('\n');
    }
    Ok((out, success))
}

// Keep the public response buffered until validation and formatting both finish.
fn render_into<'a>(
    out: &mut dyn Write,
    request: &Request,
    response: &'a Value,
) -> Result<(&'a Value, bool)> {
    let mut json = response;
    let mut success = true;
    match request {
        Request::Submit { recipe, entry } => {
            same(response, "op", "submit")?;
            let value = &response["identity"];
            same(value, "entry", entry)?;
            same(
                value,
                "recipe",
                match recipe {
                    super::Recipe::Build => "Build",
                    super::Recipe::Test => "Test",
                },
            )?;
            writeln!(out, "{}  submitted", single_line(field(value, "job")?))?;
            identity(out, value, true)?;
        }
        Request::Status { job } | Request::Cancel { job } => {
            let cancel = matches!(request, Request::Cancel { .. });
            same(response, "op", if cancel { "cancel" } else { "status" })?;
            same(response, "job", job)?;
            let observed = status(response)?;
            writeln!(out, "{}  {observed}", single_line(job))?;
            if !cancel {
                field(response, "project")?;
                field(response, "worker")?;
            }
            identity(out, response, false)?;
            queue_time(out, response)?;
            success = !cancel || observed == "cancelled";
        }
        Request::Result { job } => {
            same(response, "op", "result")?;
            success = result_text(out, &response["receipt"], job)?;
        }
        Request::List { job } => {
            same(response, "op", "list")?;
            same(response, "job", job)?;
            json = &response["artifacts"];
            let entries = json.as_array().context("invalid build artifact list")?;
            if entries.is_empty() {
                writeln!(out, "No artifacts for {}.", single_line(job))?;
            } else {
                writeln!(out, "Artifacts for {}", single_line(job))?;
                for value in entries {
                    let info = artifact(value)?;
                    writeln!(out, "{}  {} bytes  {}", info.name, info.length, info.sha256)?;
                }
            }
        }
        Request::Get {
            job,
            artifact: name,
            offset,
            length,
        } => {
            same(response, "op", "get")?;
            same(response, "job", job)?;
            let info = artifact(&response["artifact"])?;
            ensure!(
                info.name == name && number(response, "offset")? == *offset,
                "mismatched build artifact chunk"
            );
            let bytes = response["bytes"]
                .as_array()
                .context("invalid build artifact chunk")?;
            let count = info
                .length
                .checked_sub(*offset)
                .context("invalid build artifact offset")?
                .min(u64::from(*length));
            ensure!(
                count > 0
                    && bytes.len() as u64 == count
                    && bytes
                        .iter()
                        .all(|byte| byte.as_u64().is_some_and(|n| n <= 255)),
                "invalid build artifact bytes"
            );
            writeln!(
                out,
                "{}  {count} bytes at offset {offset} of {}  Job {}",
                info.name,
                info.length,
                single_line(job)
            )?;
        }
        Request::Pull {
            job,
            artifact: name,
            destination,
        } => {
            same(response, "op", "pull")?;
            same(response, "job", job)?;
            same(response, "destination", destination)?;
            let info = artifact(&response["artifact"])?;
            ensure!(info.name == name, "mismatched build artifact name");
            writeln!(
                out,
                "Installed {}  {} bytes  Job {}",
                single_line(destination),
                info.length,
                single_line(job)
            )?;
        }
    }
    Ok((json, success))
}

/// Route only an explicit service form. A file named after a verb still
/// belongs to the normal compiler, including its legacy option operands.
pub(crate) fn select(words: &[String]) -> Result<Option<Action>> {
    match words {
        [cmd, rest @ ..] if cmd == "build" => parse(rest),
        [flag, cmd, rest @ ..] if cmd == "build" && (flag == "help" || help_flag(flag)) => {
            let topic = rest.join(" ");
            Ok(Some(Action::Help(help(&topic))))
        }
        _ => Ok(None),
    }
}

fn client_settings() -> Result<super::local::Settings> {
    // Match the existing stdio transport. A service can impose a smaller
    // envelope or deadline. Neither value grants a worker more resources.
    Ok(super::local::Settings {
        message_bytes: usize::try_from(crate::host::allowance("WATT_MCP_MESSAGE_BYTES", 5 << 20)?)?,
        timeout: std::time::Duration::from_millis(crate::host::allowance(
            "WATT_MCP_MAX_TIMEOUT_MS",
            60_000,
        )?),
        clients: 1,
    })
}

pub(crate) fn execute(action: Action) -> Result<u8> {
    use super::local::Connection;
    match action {
        Action::Help(text) => print!("{text}"),
        Action::Version => println!("watt {}", env!("CARGO_PKG_VERSION")),
        Action::Serve(path) => super::server::serve(&path)?,
        Action::Mcp(path) => {
            let settings = client_settings()?;
            let connection = Connection::open(&path, settings)?;
            frontend::stdio(
                std::io::stdin().lock(),
                crate::output::Stdout,
                settings.message_bytes,
                |request| connection.send(request),
            )?;
        }
        Action::Request(request, format) => {
            let socket = std::env::var_os("WATT_BUILD_SOCKET")
                .filter(|s| !s.is_empty())
                .context("set WATT_BUILD_SOCKET to the authorized build socket")?;
            let settings = client_settings()?;
            let connection = match Connection::open(std::path::Path::new(&socket), settings) {
                Ok(connection) => connection,
                Err(error) => {
                    eprintln!(
                        "error: {}. No request sent. Check WATT_BUILD_SOCKET and the service.",
                        single_line(&error.to_string())
                    );
                    return Ok(1);
                }
            };
            let result = connection
                .send(request.clone())
                .and_then(|value| render(&request, &value, format));
            match result {
                Ok((text, success)) => {
                    print!("{text}");
                    return Ok(u8::from(!success));
                }
                Err(error) => {
                    eprintln!("error: {}", single_line(&error.to_string()));
                    // Delivery can fail after dispatch. Never repeat a mutation.
                    match request {
                        Request::Pull { .. } => eprintln!("Check the pull grant, source revision and destination. Pull never overwrites a file. Choose a new name to keep both copies. Use artifact get with read access to retrieve the original."),
                        Request::Cancel { .. } => eprintln!("Cancellation unconfirmed. Check the job with 'watt build status --job ID'."),
                        Request::Submit { .. } => eprintln!("Check with the service operator before submitting again. A new submission creates a separate job."),
                        _ => eprintln!("Check WATT_BUILD_SOCKET, your grant and the job identifier."),
                    }
                    return Ok(1);
                }
            }
        }
    }
    Ok(0)
}
#[cfg(test)]
#[path = "../../tests/unit/build_cli.rs"]
mod tests;
