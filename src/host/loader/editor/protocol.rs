//! Bounded JSON-RPC transport for the WATT editor. Both runtimes marshal
//! the same wire format. Only canonical file:///home/ paths can supply imports.
use super::{fault, instantiate_driver, new_store, Engine, Linker, Result, Scope};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{BufRead, Read, Write};

const LIMIT: usize = 8 << 20;
const WINDOW: usize = 65536;

// The host bounds reads and allocations. The WATT session owns framing,
// including header syntax, duplicate detection and the pending body size.
fn read_frame(
    input: &mut impl BufRead,
    (header_limit, body_limit): (usize, usize),
    mut header: impl FnMut(&[u8]) -> Result<i32>,
) -> Result<Option<usize>> {
    let mut remaining = header_limit;
    let mut line = Vec::new();
    loop {
        line.clear();
        let n = input
            .by_ref()
            .take(remaining as u64)
            .read_until(b'\n', &mut line)
            .ok()
            .ok_or(fault("invalid LSP header"))?;
        if n == 0 && remaining == header_limit {
            return Ok(None);
        }
        (n > 0)
            .then_some(())
            .ok_or(fault("truncated or oversized LSP header"))?;
        remaining -= n;
        match header(&line)? {
            0 => continue,
            size if size > 0 => {
                if size as usize > body_limit {
                    return Err(fault("LSP body exceeds WATT_LSP_BODY_BYTES"));
                }
                return Ok(Some(size as usize));
            }
            _ => return Err(fault("invalid LSP header")),
        }
    }
}

// Text views borrow the decoder until the next frame. The ID and
// patch are arbitrary JSON, so only those slots still carry wire syntax.
struct Projection<'a> {
    text: [Option<&'a str>; 10],
    flags: u32,
    version: i64,
    line: u64,
    column: u64,
}

fn projected(memory: &[u8], size: usize) -> Result<Projection<'_>> {
    let mut text = [None; 10];
    let word = |at: usize| u32::from_le_bytes(memory[at..at + 4].try_into().unwrap());
    let wide = |at: usize| u64::from_le_bytes(memory[at..at + 8].try_into().unwrap());
    for index in [0, 1, 2, 4, 5, 8, 9] {
        let record = 12000 + index * 8;
        let start = word(record) as usize;
        let len = word(record + 4) as usize;
        if start == 0 && len == 0 {
            continue;
        }
        let bytes = start
            .checked_sub(3 * WINDOW)
            .and_then(|offset| memory[3 * WINDOW..3 * WINDOW + size].get(offset..))
            .and_then(|tail| tail.get(..len))
            .ok_or(fault("invalid editor field range"))?;
        text[index] = Some(
            std::str::from_utf8(bytes)
                .ok()
                .ok_or(fault("invalid editor string"))?,
        );
    }
    Ok(Projection {
        text,
        flags: word(12100),
        version: wide(12024) as i64,
        line: wide(12048),
        column: wide(12056),
    })
}

#[test]
fn editor_projection_cannot_read_stale_bytes() {
    let mut memory = vec![0; 3 * WINDOW + 2];
    memory[3 * WINDOW..].copy_from_slice(b"42");
    memory[12000..12004].copy_from_slice(&(3u32 * WINDOW as u32).to_le_bytes());
    memory[12004..12008].copy_from_slice(&2u32.to_le_bytes());
    assert!(projected(&memory, 1).is_err());
    assert_eq!(projected(&memory, 2).unwrap().text[0], Some("42"));
    memory[12000..12004].fill(0);
    assert!(projected(&memory, 2).is_err());
}

// A private source tool can return arbitrary bytes. Only recognized
// records may proceed to the compiler or the diagnostic renderer.
fn prepared_body(record: &[u8]) -> Result<&[u8]> {
    match record {
        [] | [b'E' | b'T', ..] => Ok(record),
        _ => Err(fault("invalid isolated source preparation")),
    }
}

fn message(detail: &str) -> &str {
    let detail = detail.trim();
    if detail.len() > 1024 || detail.contains('\0') {
        "Compiler rejected source"
    } else {
        detail
    }
}

#[test]
fn reject_invalid_preparation_and_bound_diagnostic_arguments() {
    assert!(prepared_body(b"D[]").is_err());
    assert!(record(b"D[]").is_err());
    assert!(record(b"D[42]\n").is_err());
    assert_eq!(
        relative("lib/a.watt", "./b.watt").as_deref(),
        Some("lib/b.watt")
    );
    for path in [
        "/root.watt",
        "../../x.watt",
        "%2e%2e/x.watt",
        "a//b.watt",
        "secret.json",
    ] {
        assert!(relative("lib/a.watt", path).is_none());
    }
    assert_eq!(message("bad\0diagnostic"), "Compiler rejected source");
    assert_eq!(message(&"x".repeat(1025)), "Compiler rejected source");
    assert_eq!(message(" ok\n"), "ok");
}

// The editor resolves open dependencies by exact URI. Copy only a reached
// body before making a nested source call. No borrowed address survives a
// guest mutation and a lookup failure cannot fall back to saved bytes.
type Documents<'a> = &'a mut dyn FnMut(&str) -> Result<Option<Vec<u8>>>;

fn reserved(handle: i32) -> Result<u32> {
    match handle {
        -1 => Err(fault("too many open documents")),
        -2 => Err(fault("LSP document limit")),
        handle => Ok(handle as u32),
    }
}

#[test]
fn document_records_bound_text_to_the_editor_arena() {
    assert!(reserved(-1).is_err());
    assert!(reserved(-2).is_err());
    let slot = reserved(16384).unwrap();
    assert!(document(&[0; 8], slot).is_err());
    assert!(document(&[], u32::MAX).is_err());
    let mut bytes = vec![0; 196609];
    assert!(document(&bytes, slot).is_err());
    bytes[16384..16388].copy_from_slice(&196608_u32.to_le_bytes());
    bytes[16388..16392].copy_from_slice(&2_u32.to_le_bytes());
    assert!(document(&bytes, slot).is_err());
    bytes[16388] = 1;
    bytes[196608] = 255;
    assert!(document(&bytes, slot).is_err());
    bytes[196608] = b'x';
    assert_eq!(document(&bytes, slot).unwrap(), "x");
}

fn body_range(bytes: &[u8], slot: u32) -> Result<std::ops::Range<usize>> {
    let record = bytes
        .get(slot as usize..)
        .and_then(|b| b.get(..8))
        .ok_or(fault("missing document record"))?;
    let start = u32::from_le_bytes(record[..4].try_into().unwrap()) as usize;
    let size = u32::from_le_bytes(record[4..].try_into().unwrap()) as usize;
    (start >= 196608 && start <= bytes.len() && size <= bytes.len() - start)
        .then_some(())
        .ok_or(fault("invalid document range"))?;
    Ok(start..start + size)
}

fn document(bytes: &[u8], slot: u32) -> Result<&str> {
    std::str::from_utf8(&bytes[body_range(bytes, slot)?])
        .ok()
        .ok_or(fault("invalid document text"))
}

const HOME: &str = "file:///home/";

// Use one spelling per open source. Never decode a URI into a host path.
fn source_path(uri: &str) -> Option<&str> {
    let path = uri.strip_prefix(HOME)?;
    (path.len() <= 512
        && (path.ends_with(".watt") || path.ends_with(".wat"))
        && path.split('/').all(|part| {
            !matches!(part, "" | "." | "..")
                && part
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
        }))
    .then_some(path)
}

fn relative(file: &str, name: &str) -> Option<String> {
    let mut parts: Vec<_> = file.split('/').collect();
    parts.pop();
    for part in name.split('/') {
        match part {
            "" => return None,
            "." => continue,
            ".." => {
                parts.pop()?;
            }
            _ => parts.push(part),
        }
    }
    let uri = format!("{HOME}{}", parts.join("/"));
    source_path(&uri).map(str::to_owned)
}

fn record(bytes: &[u8]) -> Result<(Vec<String>, &[u8])> {
    let Some(header) = bytes.strip_prefix(b"D") else {
        return Ok((vec![], prepared_body(bytes)?));
    };
    let end = header
        .iter()
        .position(|&b| b == b'\n')
        .ok_or(fault("missing import list terminator"))?;
    (end <= 65536)
        .then_some(())
        .ok_or(fault("oversized import list"))?;
    let edges = serde_json::from_slice(&header[..end])
        .ok()
        .ok_or(fault("invalid imports"))?;
    Ok((edges, prepared_body(&header[end + 1..])?))
}

impl Scope {
    pub(super) fn source(&mut self, verb: &str, option: Option<(&str, &str)>) -> Result<Vec<u8>> {
        match option {
            Some((name, value)) => self.invoke(verb, &[name, value], None),
            None => self.invoke(verb, &[], None),
        }
    }

    // Only the compiler sees expanded bytes. Ask WATT to map any error
    // back to the original document before producing the query snapshot.
    fn validate(
        &mut self,
        command: &str,
        mut docs: Option<Documents<'_>>,
    ) -> Result<(&'static str, String)> {
        let verb = if docs.is_some() {
            "query-input"
        } else {
            "isolated-input"
        };
        let prepared = self.invoke(verb, &[], None)?;
        let (edges, body) = record(&prepared)?;
        if let [b'E', error @ ..] = body {
            return Ok((
                "rejected-query",
                message(&String::from_utf8_lossy(error)).to_owned(),
            ));
        }
        // An unsaved entry may link open buffers, but cannot acquire a disk
        // grant by choosing a URI. Resolve all edges against the same snapshot.
        let backed = docs.is_some() && self.saved.contains_key(self.path.as_bytes());
        let mut files = BTreeMap::new();
        let mut budget = LIMIT;
        let mut queue = std::collections::VecDeque::from([(self.path.clone(), edges, None)]);
        while let Some((parent, names, origin)) = queue.pop_front() {
            for (i, name) in names.iter().enumerate() {
                let via = origin.unwrap_or(i + 1);
                let reject = |reason: &str| {
                    (
                        "rejected-query",
                        format!("{reason}\nvia import-source #{via}"),
                    )
                };
                let Some(path) = relative(&parent, name) else {
                    return Ok(reject("invalid workspace import path"));
                };
                if path == self.path || path == parent {
                    return Ok(reject(&format!("import cycle: {path}")));
                }
                if files.contains_key(&path) {
                    continue;
                }
                // Isolated input has no resolver and must never request dependencies.
                let read = docs.as_mut().ok_or(fault("isolated import denied"))?;
                let open = read(&format!("{HOME}{path}"))?;
                let Some(text) =
                    open.or_else(|| self.saved.get(path.as_bytes()).filter(|_| backed).cloned())
                else {
                    return Ok(reject(&format!("source unavailable: {path}")));
                };
                (files.len() < 63)
                    .then_some(())
                    .ok_or(fault("query source limit exceeded"))?;
                // Only expose this dependency to its preparation pass.
                let entry = std::mem::replace(&mut self.path, path.clone());
                let original = std::mem::replace(&mut self.text, text);
                let result = self.invoke("dependency-input", &[], None);
                self.path = entry;
                let text = std::mem::replace(&mut self.text, original);
                let data = result?;
                let (children, body) = record(&data)?;
                if let [b'E', error @ ..] = body {
                    let detail = format!(
                        "{path}: {}\nvia import-source #{via}",
                        String::from_utf8_lossy(error)
                    );
                    return Ok(("rejected-query", message(&detail).to_owned()));
                }
                let code = body.strip_prefix(b"T").unwrap_or(&text);
                budget = budget
                    .checked_sub(code.len())
                    .ok_or(fault("expanded import limit"))?;
                files.insert(path.clone(), code.to_vec());
                queue.push_back((path, children, Some(via)));
            }
        }
        let code = body.strip_prefix(b"T").unwrap_or(&self.text).to_vec();
        let detail = self.compile(command, &code, files)?;
        let verb = if !body.is_empty() && !detail.is_empty() {
            "mapped-query"
        } else if docs.is_some() {
            "checked-query"
        } else {
            "isolated-query"
        };
        Ok((verb, message(&detail).to_owned()))
    }

    // The dependency pass reports syntax errors without requiring a valid
    // tree. Only relay recognized diagnostics from a private source tool.
    fn source_error(&mut self, text: &str, fallback: &'static str) -> &'static str {
        self.text = text.as_bytes().to_vec();
        match self.source("dependency-input", None).as_deref() {
            Ok(b"Eunclosed parenthesis near byte 0") => "unclosed parenthesis",
            _ => fallback,
        }
    }

    // Both hosts discard the private planner's stderr. Confirm a stale
    // revision with the WATT source tool before asking the client to refresh.
    fn stale_patch(&mut self, text: &str, patch: &Value) -> bool {
        self.text = text.as_bytes().to_vec();
        let current = self
            .query(None)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
        matches!(
            (patch["revision"].as_str(), current.as_ref().and_then(|v| v["revision"].as_str())),
            (Some(old), Some(now)) if old != now
        )
    }

    fn preview(
        &mut self,
        text: &str,
        patch: &Value,
        docs: Option<Documents<'_>>,
    ) -> Result<(Value, bool)> {
        self.text = text.as_bytes().to_vec();
        let bytes = patch.to_string();
        let plan = self.invoke(
            "patch-plan",
            &["change.patch.json", "--json"],
            Some(bytes.as_bytes()),
        )?;
        let split = plan
            .iter()
            .position(|&b| b == b'\n')
            .ok_or(fault("missing patch proposal"))?;
        let (line, report) = plan.split_at(split);
        let next: String = serde_json::from_slice(line)
            .ok()
            .ok_or(fault("invalid proposal"))?;
        let diff: Value = serde_json::from_slice(report)
            .ok()
            .ok_or(fault("invalid patch report"))?;
        self.text = next.as_bytes().to_vec();
        let (verb, message) = self.validate("build", docs)?;
        let compiled = verb != "rejected-query" && message.is_empty();
        Ok((json!({"text":next,"diff":diff}), compiled))
    }
}

enum SnapshotError {
    Source,
    Record(String),
}

fn snapshot(
    scope: &mut Scope,
    text: &str,
    selector: Option<&str>,
    docs: Option<Documents<'_>>,
) -> std::result::Result<Value, SnapshotError> {
    let record = selector
        .map(super::type_query::selector)
        .transpose()
        .map_err(|e| SnapshotError::Record(e.to_string()))?
        .flatten();
    let selector = selector.filter(|_| record.is_none());
    scope.text = text.as_bytes().to_vec();
    // Check accepts standalone test suites. Patch previews still require
    // a production build of the proposed source.
    let (verb, detail) = scope
        .validate("check", docs)
        .map_err(|_| SnapshotError::Source)?;
    let mut args = vec![detail.as_str()];
    if let Some(key) = selector {
        args.extend(["--select", key]);
    }
    // Match the native editor. Only lint compilable documents. A field
    // selector still needs the query tool's narrower response shape.
    let bytes = if selector.is_none() && detail.is_empty() && verb != "rejected-query" {
        scope.invoke("lint", &["--json"], None)
    } else {
        scope.invoke(verb, &args, None)
    }
    .map_err(|_| SnapshotError::Source)?;
    let view: Value = serde_json::from_slice(&bytes).map_err(|_| SnapshotError::Source)?;
    if !view["diagnostics"].is_array() || (selector.is_none() && !view["symbols"].is_array()) {
        return Err(SnapshotError::Source);
    }
    let Some(name) = record else {
        return Ok(view);
    };
    let layout = if super::type_query::invalid(&view) {
        Value::Null
    } else {
        scope
            .record_layout(&name)
            .map_err(|_| SnapshotError::Record("record layout failed".into()))?
    };
    super::type_query::report(view, layout, &name).map_err(|e| SnapshotError::Record(e.to_string()))
}

// The editor emits literal UTF-8 fragments separated by byte 1. Values
// from tools and clients are always serialized separately. Check the
// aggregate size as a long URI can recur in many related locations.
fn append_item(out: &mut String, record: &[u8], values: &[&Value]) -> Result<()> {
    let mut parts = record.split(|&byte| byte == 1);
    let mut literal = || {
        parts
            .next()
            .and_then(|part| std::str::from_utf8(part).ok())
            .ok_or(fault("invalid editor item"))
    };
    if out.len() > 1 {
        out.push(',');
    }
    out.push_str(literal()?);
    for value in values {
        out.push_str(&value.to_string());
        out.push_str(literal()?);
    }
    (parts.next().is_none() && out.len() < LIMIT)
        .then_some(())
        .ok_or(fault("invalid or oversized editor item"))
}

#[test]
fn editor_item_slots_are_isolated_from_values() {
    let value = json!("λ\u{1}\"\n");
    let mut out = String::from("[");
    append_item(&mut out, b"{\"name\":\x01}", &[&value]).unwrap();
    append_item(&mut out, b"\x01", &[&value]).unwrap();
    out.push(']');
    assert_eq!(out, json!([{"name":value},value]).to_string());
    for record in [b"".as_slice(), b"\x01\x01", b"\xff\x01"] {
        assert!(append_item(&mut String::from("["), record, &[&value]).is_err());
    }
    assert!(append_item(&mut " ".repeat(LIMIT - 1), b"{}", &[]).is_err());
}

pub(super) fn serve(
    engine: &Engine,
    driver: &[u8],
    mut scope: Scope,
    limits: (usize, usize),
    mut input: impl BufRead,
    mut output: impl Write,
) -> Result<u32> {
    let mut store = new_store(engine)?;
    // Bind one immutable driver to this session. Each role still gets a
    // fresh linker, store, memory and fuel budget and its own start check.
    let mut compiled = None;
    let mut instantiate = |store: &mut super::Store<super::StoreLimits>| {
        instantiate_driver(&Linker::new(engine), store, driver, &mut compiled)
    };
    let instance = instantiate(&mut store)?;
    let memory = instance
        .get_memory(&mut store, "memory")
        .ok_or(fault("missing LSP memory"))?;
    let header = instance.get_typed_func::<u32, i32>(&mut store, "header")?;
    let envelope = instance.get_typed_func::<(i32, i32), u32>(&mut store, "envelope")?;
    let reply = instance.get_typed_func::<u32, u32>(&mut store, "reply")?;
    let reserve = instance.get_typed_func::<(u32, u32, u32, i64), i32>(&mut store, "reserve")?;
    let close = instance.get_typed_func::<u32, ()>(&mut store, "close")?;
    let request =
        instance.get_typed_func::<(u32, u32, u32, i64, i32), i32>(&mut store, "request")?;
    // A separate import-free instance keeps even a full 8 MiB frame
    // disjoint from the document arena. Its scan budget is per session.
    let mut parser = new_store(engine)?;
    parser.set_fuel(1_000_000_000)?;
    let decoder = instantiate(&mut parser)?;
    let input_memory = decoder
        .get_memory(&mut parser, "memory")
        .ok_or(fault("missing decoder memory"))?;
    let decode = decoder.get_typed_func::<u32, i32>(&mut parser, "decode")?;
    let hover = decoder.get_typed_func::<u32, i32>(&mut parser, "hover")?;
    let preview = instance.get_typed_func::<(u32, u32, u32), i32>(&mut store, "preview")?;
    let cursor = instance.get_typed_func::<(u32, u32, u32), u32>(&mut store, "cursor")?;
    let item =
        instance.get_typed_func::<(i32, u32, u32, u32, u32, u32, u32), u32>(&mut store, "item")?;
    let render = |store: &mut super::Store<super::StoreLimits>,
                  handle: u32,
                  action: i32,
                  rows: &[Value],
                  uri: &str|
     -> Result<String> {
        let mut out = String::from("[");
        let location = json!(uri);
        for row in rows {
            let at = |span: &Value, key: &str| {
                span[key].as_u64().unwrap_or_default().min(LIMIT as u64) as u32
            };
            let span = &row["span"];
            let related = row["related"].get(1);
            let code = row["code"].as_str().unwrap_or_default().as_bytes();
            memory.write(&mut *store, WINDOW, &code[..code.len().min(WINDOW)])?;
            let args = (
                action,
                handle,
                at(span, "start"),
                at(span, "end"),
                related.map_or(u32::MAX, |r| at(r, "start")),
                related.map_or(0, |r| at(r, "end")),
                code.len() as u32,
            );
            let n = item.call(&mut *store, args)? as usize;
            let record = memory.data(&*store)[WINDOW..WINDOW + 512]
                .get(..n)
                .ok_or(fault("invalid editor item size"))?;
            let values: &[&Value] = match action {
                7 => &[&row["name"]],
                4 if related.is_some() => &[&row["code"], &row["message"], &location],
                4 => &[&row["code"], &row["message"]],
                _ => &[row],
            };
            append_item(&mut out, record, values)?;
        }
        out.push(']');
        Ok(out)
    };
    let lookup = instance.get_typed_func::<(u32, u32), u32>(&mut store, "lookup")?;
    // The header, URI and method each borrow the same transfer page in turn.
    // Even the empty URI needs one lookup, and chunks may split a scalar.
    let find = |store: &mut super::Store<super::StoreLimits>, key: &str| -> Result<u32> {
        let mut offset = 0;
        loop {
            let end = (offset + WINDOW).min(key.len());
            memory.write(&mut *store, WINDOW, &key.as_bytes()[offset..end])?;
            let slot = lookup.call(&mut *store, (key.len() as u32, offset as u32))?;
            if end == key.len() {
                return Ok(slot);
            }
            offset = end;
        }
    };
    let load =
        |store: &mut super::Store<super::StoreLimits>, key: &str| -> Result<Option<Vec<u8>>> {
            let slot = find(store, key)?;
            if slot == 0 {
                return Ok(None);
            }
            let bytes = memory.data(&*store);
            Ok(Some(bytes[body_range(bytes, slot)?].to_vec()))
        };
    while let Some(size) = read_frame(&mut input, limits, |line| {
        memory.write(&mut store, WINDOW, line)?;
        header
            .call(&mut store, line.len() as u32)
            .map_err(anyhow::Error::from)
    })? {
        let bytes = input_memory
            .data_mut(&mut parser)
            .get_mut(3 * WINDOW..3 * WINDOW + size)
            .ok_or(fault("missing editor input arena"))?;
        input
            .read_exact(bytes)
            .ok()
            .ok_or(fault("incomplete LSP message"))?;
        std::str::from_utf8(bytes)
            .ok()
            .ok_or(fault("invalid JSON-RPC encoding"))?;
        let selected = decode.call(&mut parser, size as u32)?;
        let frame = projected(input_memory.data(&parser), size)?;
        let id: Value = serde_json::from_str(frame.text[0].unwrap_or("null"))
            .ok()
            .ok_or(fault("invalid request ID"))?;
        let method = frame.text[1].unwrap_or_default();
        let uri = frame.text[2].unwrap_or_default();
        let slot = find(&mut store, uri)?;
        let flags = frame.flags
            | u32::from(!id.is_null())
            | (u32::from(frame.text[4].is_some()) << 2)
            | (u32::from(selected != -2) << 3)
            | (u32::from(frame.text[1].is_none()) << 6);
        (method.len() <= 65536)
            .then_some(())
            .ok_or(fault("oversized method"))?;
        memory.write(&mut store, 65536, method.as_bytes())?;
        let fields = (method.len() as u32, flags, slot, frame.version, selected);
        let path = source_path(uri);
        scope.path = path.unwrap_or("buffer.watt").to_owned();
        let mut op = request.call(&mut store, fields)?;
        let result = |value: Value| (false, id.to_string(), value.to_string());
        let error = |message: &str| (true, id.to_string(), json!(message).to_string());
        let (failed, key, payload) = match op {
            0 => continue,
            -1 | 3 => return Ok(u32::from(op < 0)),
            1 => (false, id.to_string(), String::new()),
            2 => result(Value::Null),
            4..=6 => {
                let items = if op == 6 {
                    if slot != 0 {
                        close.call(&mut store, slot)?;
                    }
                    "[]".to_owned()
                } else {
                    let text = frame.text[op as usize].ok_or(fault("missing text"))?;
                    let update = (slot, uri.len() as u32, text.len() as u32, frame.version);
                    let handle = reserved(reserve.call(&mut store, update)?)?;
                    let body = body_range(memory.data(&store), handle)?;
                    (body.len() == text.len())
                        .then_some(())
                        .ok_or(fault("invalid document size"))?;
                    memory.write(&mut store, body.start, text.as_bytes())?;
                    memory.write(&mut store, body.end, uri.as_bytes())?;
                    let mut read = |key: &str| load(&mut store, key);
                    let view =
                        snapshot(&mut scope, text, None, path.map(|_| &mut read as Documents));
                    match view {
                        Ok(view) => render(
                            &mut store,
                            handle,
                            4,
                            view["diagnostics"].as_array().unwrap(),
                            uri,
                        )?,
                        Err(_) => render(
                            &mut store,
                            handle,
                            -4,
                            &[json!(scope.source_error(text, "Invalid source"))],
                            uri,
                        )?,
                    }
                };
                (false, json!(uri).to_string(), items)
            }
            11 => {
                let text = document(memory.data(&store), slot)?.to_owned();
                let text = text.as_str();
                let mut read = |key: &str| load(&mut store, key);
                let patch: &Value = &serde_json::from_str(frame.text[8].unwrap_or("null"))
                    .ok()
                    .ok_or(fault("invalid patch JSON"))?;
                let proposal = scope.preview(text, patch, path.map(|_| &mut read as Documents));
                let stale = proposal.is_err() && scope.stale_patch(text, patch);
                let compiled = proposal.as_ref().is_ok_and(|(_, valid)| *valid);
                let flags = (
                    u32::from(proposal.is_ok()),
                    u32::from(stale),
                    u32::from(compiled),
                );
                match preview.call(&mut store, flags)? {
                    1 if compiled => result(proposal?.0),
                    -1 => error("STALE_REVISION"),
                    -2 => error("invalid or unsupported WAT"),
                    _ => error("patch rejected"),
                }
            }
            10 => {
                let coords = (
                    slot,
                    frame.line.min(u32::MAX as u64) as u32,
                    frame.column.min(u32::MAX as u64) as u32,
                );
                let offset = cursor.call(&mut store, coords)?;
                let text = document(memory.data(&store), slot)?;
                // The request is consumed. Reuse its isolated decoder arena,
                // never the document store, for untrusted source tool output.
                scope.text = text.as_bytes().to_vec();
                let checked = scope
                    .source("query", Some(("--hover-text", &offset.to_string())))
                    .and_then(|bytes| {
                        let invalid = || fault("invalid hover result");
                        (bytes.len() <= LIMIT && std::str::from_utf8(&bytes).is_ok())
                            .then_some(())
                            .ok_or_else(invalid)?;
                        input_memory.write(&mut parser, 3 * WINDOW, &bytes)?;
                        let n = hover.call(&mut parser, bytes.len() as u32)?;
                        if n == -1 {
                            op = 0;
                            return Ok(Value::Null);
                        }
                        let data = &input_memory.data(&parser)[3 * WINDOW..];
                        let value = data
                            .get(..n as usize)
                            .and_then(|v| std::str::from_utf8(v).ok())
                            .ok_or_else(invalid)?;
                        Ok(json!(value))
                    });
                match checked {
                    Ok(value) => result(value),
                    Err(_) => error(scope.source_error(text, "invalid source")),
                }
            }
            7..=9 => {
                let text = document(memory.data(&store), slot)?;
                if op == 9 {
                    scope.text = text.as_bytes().to_vec();
                    match scope.source("fmt", None) {
                        Ok(bytes) => (
                            false,
                            id.to_string(),
                            render(
                                &mut store,
                                slot,
                                9,
                                &[json!(String::from_utf8_lossy(&bytes))],
                                uri,
                            )?,
                        ),
                        Err(_) => error(scope.source_error(text, "invalid source")),
                    }
                } else {
                    let selector = if op == 8 { frame.text[9] } else { None };
                    let text = text.to_owned();
                    let text = text.as_str();
                    let mut read = |key: &str| load(&mut store, key);
                    match snapshot(
                        &mut scope,
                        text,
                        selector,
                        path.map(|_| &mut read as Documents),
                    ) {
                        Err(SnapshotError::Source) => {
                            error(scope.source_error(text, "invalid selector"))
                        }
                        Err(SnapshotError::Record(message)) => error(&message),
                        Ok(mut view) if op == 8 => {
                            if selector.is_none() || view.get("type").is_some() {
                                view["file"] = json!(uri);
                            }
                            // The disk path is an internal lookup key. The editor
                            // identifies the entry by its original URI.
                            let items = view["diagnostics"]
                                .as_array_mut()
                                .ok_or(fault("missing diagnostics"))?;
                            for item in items {
                                if item["file"] == scope.path {
                                    item["file"] = json!(uri);
                                }
                            }
                            result(view)
                        }
                        Ok(view) => (
                            false,
                            id.to_string(),
                            render(
                                &mut store,
                                slot,
                                7,
                                view["symbols"].as_array().unwrap(),
                                uri,
                            )?,
                        ),
                    }
                }
            }
            _ => {
                (-13..=-2)
                    .contains(&op)
                    .then_some(())
                    .ok_or(fault("invalid editor operation"))?;
                let offset = 11520 + 32 * (-op - 2) as usize;
                let bytes = &memory.data(&store)[offset..offset + 32];
                let message = std::ffi::CStr::from_bytes_until_nul(bytes)
                    .ok()
                    .and_then(|s| s.to_str().ok())
                    .ok_or(fault("invalid editor error"))?;
                error(message)
            }
        };
        // Stream the guest's literals and the two encoded values separately.
        // A single value can be much larger than the transfer page.
        let base = envelope.call(&mut store, (op, i32::from(failed)))? as usize;
        let mut template = [0; 256];
        memory.read(&store, base, &mut template)?;
        let (first, second) = if template[0] == 1 {
            (payload, key)
        } else {
            (key, payload)
        };
        let mut parts = template[1..].split_inclusive(|&byte| byte == 0);
        let mut literal = || {
            parts
                .next()
                .and_then(|part| part.strip_suffix(&[0]))
                .ok_or(fault("invalid LSP envelope"))
        };
        let body = [
            literal()?,
            first.as_bytes(),
            literal()?,
            second.as_bytes(),
            literal()?,
        ];
        let size = body
            .iter()
            .try_fold(0u32, |size, part| {
                size.checked_add(u32::try_from(part.len()).ok()?)
            })
            .ok_or(fault("oversized LSP response"))?;
        let start = reply.call(&mut store, size)? as usize;
        let prefix = memory
            .data(&store)
            .get(start..WINDOW + 32)
            .filter(|_| start >= WINDOW)
            .ok_or(fault("invalid LSP response header"))?;
        output
            .write_all(prefix)
            .and_then(|()| body.iter().try_for_each(|part| output.write_all(part)))
            .and_then(|()| output.flush())
            .ok()
            .ok_or(fault("LSP output failed"))?;
    }
    Ok(0)
}
