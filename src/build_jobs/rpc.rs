//! One synchronous MCP session. The transport owns framing and authority.
use super::{broker::Request, tools};
use anyhow::Result;
use serde_json::{json, Map, Value};

const VERSIONS: [&str; 3] = ["2025-11-25", "2025-06-18", "2025-03-26"];

#[derive(Default)]
pub(super) struct Client {
    initialized: bool,
    ready: bool,
}

fn error(id: &Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0", "id":id, "error":{"code":code,"message":message}})
}

fn failed(text: &str) -> Value {
    json!({"content":[{"type":"text","text":text}], "isError":true})
}

fn call(mut fields: Map<String, Value>, send: impl FnOnce(Request) -> Result<Value>) -> Value {
    let invalid = || failed("Invalid build tool or arguments.");
    // MCP metadata belongs to the caller. Never merge it into tool arguments.
    fields.remove("_meta");
    let Some(Value::String(name)) = fields.remove("name") else {
        return invalid();
    };
    let args = fields.remove("arguments").unwrap_or_else(|| json!({}));
    if !fields.is_empty() {
        return invalid();
    }
    let Ok(request) = tools::request(&name, args) else {
        return invalid();
    };
    // Only a broker response is public. Native errors may include host paths.
    match send(request) {
        Ok(result) if result.is_object() => json!({
            "content":[{"type":"text","text":result.to_string()}],
            "structuredContent":result, "isError":false
        }),
        Err(error) if error.is::<super::Unconfirmed>() => {
            failed(&super::Unconfirmed::Cancel.to_string())
        }
        _ => failed("Build operation failed."),
    }
}

impl Client {
    pub(super) fn handle(
        &mut self,
        mut message: Value,
        send: impl FnOnce(Request) -> Result<Value>,
    ) -> Option<Value> {
        let invalid = || Some(error(&Value::Null, -32600, "Invalid request"));
        let params = message
            .get_mut("params")
            .map(Value::take)
            .unwrap_or_else(|| json!({}));
        let Some(Value::String(method)) = message.get("method") else {
            return invalid();
        };
        if message["jsonrpc"] != "2.0" {
            return invalid();
        }
        let params = match params {
            Value::Object(fields) if fields.get("_meta").is_none_or(Value::is_object) => {
                Some(fields)
            }
            _ => None,
        };
        let Some(id) = message.get("id") else {
            // A notification never dispatches a job. In particular, cancelling
            // an RPC is not authorization to cancel a submitted build.
            if method == "notifications/initialized" && self.initialized && params.is_some() {
                self.ready = true;
            }
            return None;
        };
        // Same string and JavaScript-safe numeric IDs as scripts/mcp/protocol.cjs.
        if !id.is_string()
            && !id
                .as_f64()
                .is_some_and(|n| n.fract() == 0.0 && n.abs() <= 9_007_199_254_740_991.0)
        {
            return invalid();
        }
        let Some(params) = params else {
            return Some(error(id, -32602, "Invalid parameters"));
        };
        let result = match method.as_str() {
            "ping" => json!({}),
            "initialize" if !self.initialized => {
                let version = params
                    .get("protocolVersion")
                    .and_then(Value::as_str)
                    .filter(|v| VERSIONS.contains(v))
                    .unwrap_or(VERSIONS[0]);
                self.initialized = true;
                json!({
                    "protocolVersion":version, "capabilities":{"tools":{}},
                    "serverInfo":{"name":"watt-build","version":env!("CARGO_PKG_VERSION")}
                })
            }
            _ if !self.ready => return Some(error(id, -32002, "Initialize the session first")),
            "tools/list" => tools::tools(),
            "tools/call" => call(params, send),
            _ => return Some(error(id, -32601, "Unknown method")),
        };
        Some(json!({"jsonrpc":"2.0","id":id,"result":result}))
    }
}

#[cfg(test)]
#[path = "../../tests/unit/build_rpc.rs"]
mod tests;
