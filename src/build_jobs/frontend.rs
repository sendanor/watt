//! Build clients share the operation types and the broker connection.
//! Never forward transport headers or tool-supplied authorization fields.
use super::{broker::Request, commands, rpc};
use anyhow::{ensure, Result};
use serde::de::{Error, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::{json, Value};
use std::fmt;
use std::io::{BufRead, Read, Write};

/// Keep ordinary source-file builds on the original CLI path.
pub fn command(args: &[String]) -> Result<Option<Request>> {
    commands::parse(args)
}

// Check keys while decoding, before conversion to a map can discard
// duplicates. In particular two "job" keys must never select a job.
struct Unique(Value);
impl<'de> Deserialize<'de> for Unique {
    fn deserialize<D: Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        struct Json;
        impl<'de> Visitor<'de> for Json {
            type Value = Unique;
            fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
                out.write_str("JSON without duplicate keys")
            }
            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Unique, M::Error> {
                let mut out = serde_json::Map::new();
                while let Some((key, Unique(value))) = map.next_entry::<String, Unique>()? {
                    if out.insert(key, value).is_some() {
                        return Err(M::Error::custom("duplicate key"));
                    }
                }
                Ok(Unique(Value::Object(out)))
            }
            fn visit_seq<S: SeqAccess<'de>>(self, mut items: S) -> Result<Unique, S::Error> {
                let mut out = Vec::new();
                while let Some(Unique(value)) = items.next_element::<Unique>()? {
                    out.push(value);
                }
                Ok(Unique(Value::Array(out)))
            }
            fn visit_str<E>(self, value: &str) -> Result<Unique, E> {
                Ok(Unique(value.into()))
            }
            fn visit_bool<E>(self, value: bool) -> Result<Unique, E> {
                Ok(Unique(value.into()))
            }
            fn visit_u64<E>(self, value: u64) -> Result<Unique, E> {
                Ok(Unique(value.into()))
            }
            fn visit_i64<E>(self, value: i64) -> Result<Unique, E> {
                Ok(Unique(value.into()))
            }
            fn visit_f64<E>(self, value: f64) -> Result<Unique, E> {
                Ok(Unique(value.into()))
            }
            fn visit_unit<E>(self) -> Result<Unique, E> {
                Ok(Unique(Value::Null))
            }
        }
        input.deserialize_any(Json)
    }
}

/// One session per stdio transport. A malformed complete message can
/// be answered, but a truncated or oversized frame ends the transport.
/// Never parse a suffix of an oversized request as another command.
pub fn stdio(
    mut input: impl BufRead,
    mut output: impl Write,
    message_bytes: usize,
    mut send: impl FnMut(Request) -> Result<Value>,
) -> Result<()> {
    let bound = u64::try_from(message_bytes)?
        .checked_add(1)
        .filter(|_| message_bytes > 0)
        .ok_or_else(|| anyhow::anyhow!("invalid MCP message limit"))?;
    let mut client = rpc::Client::default();
    let mut line = Vec::new();
    loop {
        line.clear();
        if input.by_ref().take(bound).read_until(b'\n', &mut line)? == 0 {
            return Ok(());
        }
        ensure!(
            line.pop() == Some(b'\n'),
            "oversized or truncated MCP message"
        );
        let reply = match serde_json::from_slice::<Unique>(&line) {
            Ok(Unique(value)) => client.handle(value, &mut send),
            Err(_) => Some(
                json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Invalid JSON"}}),
            ),
        };
        if let Some(reply) = reply {
            serde_json::to_writer(&mut output, &reply)?;
            output.write_all(b"\n")?;
            output.flush()?;
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/build_frontend.rs"]
mod tests;
