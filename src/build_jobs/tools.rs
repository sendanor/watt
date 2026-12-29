//! Native build MCP arguments. The transport supplies the authenticated
//! broker session separately. No tool can select a project or a grant.
use super::broker::{Request, CHUNK_BYTES};
use super::Recipe;
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Map, Value};

const SAVED_SUITE: &str = "suite.wasm";

fn tool(name: &str, description: &str, properties: &Value, required: &[&str]) -> Value {
    json!({
        "name": name, "description": description,
        "inputSchema": {
            "type": "object", "additionalProperties": false,
            "properties": properties, "required": required
        }
    })
}

pub(super) fn tools() -> Value {
    let id = json!({"type": "string", "minLength": 1, "pattern": r"^[^\x00-\x1f\x7f-\x9f]+$"});
    // Match the broker's visible file names. Only the source can have directories.
    let component = r"[^./:\\\x00-\x1f\x7f-\x9f][^/:\\\x00-\x1f\x7f-\x9f]*";
    let job = json!({"job": id});
    let submit = json!({
        "source": {
            "type": "string", "description": "Project-relative .wat or .watt entry, or suite.wasm for test only"
        },
        "recipe": {"type": "string", "enum": ["build", "test"]}
    });
    let mut submit = tool(
        "build_submit",
        "Submit a saved project entry for build or test.",
        &submit,
        &["source", "recipe"],
    );
    // The operator owns the target. A saved suite is one exact entry,
    // never a caller-selected pair of Wasm paths.
    submit["inputSchema"]["oneOf"] = json!([
        {"properties":{"source":{"pattern":format!(r"^({component}/)*{component}\.watt?$")}}},
        {"properties":{"source":{"const":SAVED_SUITE},"recipe":{"const":"test"}}}
    ]);
    let get = json!({
        "job": id, "artifact": id,
        "offset": {"type": "integer", "minimum": 0, "maximum": u64::MAX, "default": 0},
        "length": {"type": "integer", "minimum": 1, "maximum": CHUNK_BYTES, "default": CHUNK_BYTES}
    });
    let pull = json!({
        "job": id, "artifact": id,
        "destination": {
            "type": "string", "description": "One new file name in the authorized output directory",
            "pattern": format!("^{component}$")
        }
    });
    json!({"tools": [
        submit,
        tool("build_status", "Read the current job status.", &job, &["job"]),
        tool("build_cancel", "Request cancellation of the job.", &job, &["job"]),
        tool("build_result", "Read the completed job receipt.", &job, &["job"]),
        tool("build_artifact_list", "List published artifacts of a completed job.", &job, &["job"]),
        tool("build_artifact_get", "Read one bounded chunk of a published artifact.", &get, &["job", "artifact"]),
        tool("build_artifact_pull", "Install an artifact without overwriting a file.", &pull, &["job", "artifact", "destination"])
    ]})
}

fn text(args: &mut Map<String, Value>, key: &str) -> Result<String> {
    let Some(Value::String(value)) = args.remove(key) else {
        bail!("expected a string for {key}");
    };
    ensure!(
        !value.is_empty() && !value.contains(char::is_control),
        "invalid {key}"
    );
    Ok(value)
}

pub(super) fn request(name: &str, arguments: Value) -> Result<Request> {
    let Value::Object(mut args) = arguments else {
        bail!("expected a build tool arguments object");
    };
    let request = match name {
        "build_submit" => {
            let entry = text(&mut args, "source")?;
            if entry != SAVED_SUITE {
                ensure!(
                    (entry.ends_with(".watt") || entry.ends_with(".wat"))
                        && !entry.contains([':', '\\'])
                        && entry
                            .split('/')
                            .all(|part| !part.is_empty() && !part.starts_with('.')),
                    "expected a relative .watt or .wat source"
                );
            }
            let recipe = match text(&mut args, "recipe")?.as_str() {
                "build" => Recipe::Build,
                "test" => Recipe::Test,
                _ => bail!("expected build or test recipe"),
            };
            ensure!(
                entry != SAVED_SUITE || recipe == Recipe::Test,
                "suite.wasm requires the test recipe"
            );
            Request::Submit { recipe, entry }
        }
        "build_status" => Request::Status {
            job: text(&mut args, "job")?,
        },
        "build_cancel" => Request::Cancel {
            job: text(&mut args, "job")?,
        },
        "build_result" => Request::Result {
            job: text(&mut args, "job")?,
        },
        "build_artifact_list" => Request::List {
            job: text(&mut args, "job")?,
        },
        "build_artifact_get" => {
            let offset = args
                .remove("offset")
                .map(serde_json::from_value)
                .transpose()
                .context("expected an unsigned artifact offset")?
                .unwrap_or(0);
            let length = args
                .remove("length")
                .map(serde_json::from_value)
                .transpose()
                .context("expected an unsigned artifact length")?
                .unwrap_or(CHUNK_BYTES);
            ensure!(
                (1..=CHUNK_BYTES).contains(&length),
                "invalid artifact chunk size"
            );
            Request::Get {
                job: text(&mut args, "job")?,
                artifact: text(&mut args, "artifact")?,
                offset,
                length,
            }
        }
        "build_artifact_pull" => {
            let destination = text(&mut args, "destination")?;
            ensure!(
                !destination.starts_with('.') && !destination.contains(['/', '\\', ':']),
                "expected a single destination file name"
            );
            Request::Pull {
                job: text(&mut args, "job")?,
                artifact: text(&mut args, "artifact")?,
                destination,
            }
        }
        _ => bail!("unknown build tool"),
    };
    ensure!(args.is_empty(), "unexpected build tool argument");
    Ok(request)
}

#[cfg(test)]
#[path = "../../tests/unit/build_tools.rs"]
mod tests;
