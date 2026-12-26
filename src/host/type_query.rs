use serde_json::{json, Value};

#[derive(Debug)]
pub(crate) struct Error(String);

impl std::fmt::Display for Error {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

pub(crate) fn validate_name(name: &str) -> Result<(), Error> {
    if name.is_empty() || name == "$" || name.starts_with('-') || name.contains('\0') {
        return Err(Error("expected a record name".into()));
    }
    Ok(())
}

// The existing editor selector slot carries an opt-in record query
// without changing the JSON-RPC envelope or ordinary field selectors.
pub(crate) fn selector(text: &str) -> Result<Option<String>, Error> {
    let Some(rest) = text.trim().strip_prefix("(type") else {
        return Ok(None);
    };
    if !rest.starts_with(char::is_whitespace) {
        return Ok(None);
    }
    let raw = rest
        .strip_suffix(')')
        .ok_or_else(|| Error("expected a record selector".into()))?;
    let name: String = serde_json::from_str(raw.trim())
        .map_err(|_| Error("expected a quoted record name".into()))?;
    validate_name(&name)?;
    Ok(Some(name))
}

pub(crate) fn invalid(view: &Value) -> bool {
    view["diagnostics"]
        .as_array()
        .is_some_and(|items| items.iter().any(|item| item["code"] == "INVALID_SOURCE"))
}

pub(crate) fn report(view: Value, layout: Value, name: &str) -> Result<Value, Error> {
    if !invalid(&view) && !layout.is_object() {
        return Err(Error(format!("unknown record {name}")));
    }
    Ok(json!({
        "revision": view["revision"],
        "file": view["file"],
        "diagnostics": view["diagnostics"],
        "type": layout,
    }))
}
