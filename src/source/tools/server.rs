use super::*;
use std::collections::BTreeMap;
use std::io::{BufRead, Write};

impl Snapshot {
    pub(super) fn compile_error(&mut self, src: &str, error: &anyhow::Error) {
        let message = format!("{error:#}");
        let mut start = expand::offset(error);
        let mut related = None;
        if let Ok(expansion) = expand::lower(src, true) {
            if let Some(origin) = expansion
                .origins
                .iter()
                .find(|o| o.generated.contains(&start))
            {
                related = Some((self.file.clone(), origin.definition.clone()));
            }
            start = expansion.original(start);
        }
        let start = src.floor_char_boundary(start.min(src.len()));
        let len = src[start..].chars().next().map_or(0, char::len_utf8);
        self.diagnostics.push(Diagnostic {
            code: "INVALID_SOURCE".into(),
            message,
            span: Span::at(src, start, len),
            file: self.file.clone(),
            related,
        });
    }
}

// Stdio sessions never follow arbitrary file URIs. An existing file under
// the workspace uses the regular linker. Untitled buffers stay isolated.
fn check(uri: &str, text: &str) -> Result<()> {
    if super::super::spec::is_suite(text)? {
        super::super::spec::check(text, uri)?;
        return Ok(());
    }
    if let Some(name) = uri.strip_prefix("file://") {
        let name = name
            .strip_prefix("localhost/")
            .map_or_else(|| name.to_owned(), |s| format!("/{s}"));
        ensure!(
            name.starts_with('/') && !name.starts_with("//"),
            "expected local file URI"
        );
        let mut bytes = Vec::new();
        let mut input = name.bytes();
        while let Some(byte) = input.next() {
            if byte == b'%' {
                let mut hex = || {
                    input
                        .next()
                        .and_then(|b| (b as char).to_digit(16))
                        .context("invalid URI escape")
                };
                bytes.push((hex()? * 16 + hex()?) as u8);
            } else {
                bytes.push(byte);
            }
        }
        let decoded = String::from_utf8(bytes)?;
        let path = Path::new(&decoded);
        if path.is_file() {
            compiler::snapshot(path, Path::new("."), Some(text))?;
            return Ok(());
        }
    }
    let expanded = expand::lower(text, true)?;
    compiler::isolated(&expanded.text)
}

fn inspect(uri: &str, text: &str) -> Result<Snapshot> {
    let tree = Tree::parse(text)?;
    let mut view = tree.analyze(uri)?;
    match check(uri, text) {
        Ok(()) => view.lint(&tree),
        Err(e) => view.compile_error(text, &e),
    }
    Ok(view)
}

fn coordinates(src: &str, at: usize) -> (u64, u64) {
    let before = &src[..at];
    let col = before
        .rsplit('\n')
        .next()
        .unwrap_or("")
        .encode_utf16()
        .count();
    (before.matches('\n').count() as u64, col as u64)
}

fn position(src: &str, at: usize) -> Value {
    let (line, character) = coordinates(src, at);
    json!({"line":line,"character":character})
}
fn range(src: &str, span: &Span) -> Value {
    json!({"start":position(src,span.start),"end":position(src,span.end)})
}
fn publish(uri: &str, text: &str) -> Value {
    let diagnostics = match inspect(uri, text) {
        Ok(view) => view
            .diagnostics
            .into_iter()
            .map(|d| {
                let mut value = json!({
                    "range":range(text,&d.span),"source":"watt","code":d.code,
                    "message":d.message,"severity":if d.code=="INVALID_SOURCE"{1}else{2}
                });
                if let Some((file,span))=d.related {
                    value["relatedInformation"]=json!([{"location":{"uri":file,"range":range(text,&span)},"message":"Defined here"}]);
                }
                value
            })
            .collect::<Vec<_>>(),
        Err(e) => vec![
            json!({"code":"INVALID_SOURCE","severity":1,"message":e.to_string(),"range":range(text,&Span::at(text,0,0))}),
        ],
    };
    json!({"jsonrpc":"2.0","method":"textDocument/publishDiagnostics","params":{"uri":uri,"diagnostics":diagnostics}})
}

#[derive(Default)]
struct Editor {
    shutdown: bool,
    documents: BTreeMap<String, (i64, String)>,
}

impl Editor {
    fn request(&mut self, req: &Value) -> Result<Option<Value>> {
        let id = &req["id"];
        if self.shutdown {
            return Ok((!id.is_null()).then(||json!({"jsonrpc":"2.0","id":id,"error":{"code":-32600,"message":"Server shut down"}})));
        }
        let method = req["method"].as_str().context("missing method")?;
        let params = &req["params"];
        let doc = &params["textDocument"];
        let uri = doc["uri"].as_str().unwrap_or_default();
        let result = match method {
            "initialize" => {
                json!({"capabilities":{"textDocumentSync":1,"documentSymbolProvider":true,"documentFormattingProvider":true,"hoverProvider":true}})
            }
            "shutdown" => {
                self.shutdown = true;
                Value::Null
            }
            "textDocument/didClose" => {
                self.documents.remove(uri);
                return Ok(Some(
                    json!({"jsonrpc":"2.0","method":"textDocument/publishDiagnostics","params":{"uri":uri,"diagnostics":[]}}),
                ));
            }
            "textDocument/didOpen" | "textDocument/didChange" => {
                let version = doc["version"].as_i64().context("missing version")?;
                let text = if method == "textDocument/didOpen" {
                    &doc["text"]
                } else {
                    ensure!(
                        self.documents.get(uri).is_some_and(|(v, _)| *v < version),
                        "stale document version"
                    );
                    // Each full replacement supersedes the previous one.
                    let changes = params["contentChanges"]
                        .as_array()
                        .context("missing changes")?;
                    ensure!(
                        changes
                            .iter()
                            .all(|change| change["range"].is_null() && change["text"].is_string()),
                        "expected a full document"
                    );
                    &changes.last().context("empty changes")?["text"]
                }
                .as_str()
                .context("missing text")?;
                self.documents.insert(uri.into(), (version, text.into()));
                return Ok(Some(publish(uri, text)));
            }
            _ if id.is_null() => return Ok(None),
            _ => {
                let (_, text) = self.documents.get(uri).context("document not open")?;
                let tree = Tree::parse(text)?;
                let view = tree.analyze(uri)?;
                match method {
                    "textDocument/documentSymbol" => {
                        let symbols = view.symbols.iter().map(|s| {
                            let range = range(text, &s.span);
                            json!({"name":s.name,"kind":12,"range":range,"selectionRange":range})
                        });
                        Value::Array(symbols.collect())
                    }
                    "textDocument/formatting" => {
                        let whole = range(text, &Span::at(text, 0, text.len()));
                        json!([{"range":whole,"newText":tree.formatted()}])
                    }
                    "textDocument/hover" => {
                        let cursor = &params["position"];
                        let line = cursor["line"].as_u64().context("missing line")?;
                        let col = cursor["character"].as_u64().context("missing character")?;
                        // Resolve call operands before falling back to the enclosing function.
                        let mut reference = None;
                        let mut previous = "";
                        for token in &tree.tokens {
                            if matches!(
                                token.kind,
                                TokenKind::LineComment
                                    | TokenKind::BlockComment
                                    | TokenKind::Whitespace
                            ) {
                                continue;
                            }
                            let word = token.src(text);
                            if matches!(previous, "call" | "return_call" | "ref.func")
                                && coordinates(text, token.offset) <= (line, col)
                                && (line, col) < coordinates(text, token.offset + word.len())
                            {
                                reference = Some(word);
                                break;
                            }
                            previous = word;
                        }
                        let symbol = if let Some(word) = reference {
                            if let Some(index) = super::super::index(word) {
                                view.symbols.iter().find(|s| s.index == Some(index))
                            } else {
                                view.symbols
                                    .iter()
                                    .find(|s| word.strip_prefix('$') == Some(s.name.as_str()))
                            }
                        } else {
                            view.symbols.iter().find(|s| {
                                coordinates(text, s.span.start) <= (line, col)
                                    && (line, col) < coordinates(text, s.span.end)
                            })
                        };
                        symbol.map_or(Value::Null, |s| {
                            let doc = s
                                .fields
                                .iter()
                                .filter(|f| f.kind == "doc")
                                .map(|f| f.value.as_str())
                                .collect::<Vec<_>>()
                                .join("\n");
                            let signature =
                                format!("{} {:?} -> {:?}\n{doc}", s.name, s.params, s.results);
                            json!({"contents":{"kind":"plaintext","value":signature}})
                        })
                    }
                    "watt/query" => {
                        let checked = inspect(uri, text)?;
                        if let Some(q) = params["select"].as_str() {
                            edit::select(&tree, &checked, q)?
                        } else {
                            serde_json::to_value(checked)?
                        }
                    }
                    "watt/patch" => {
                        let patch = serde_json::from_value(params["patch"].clone())?;
                        let (next, diff) = edit::apply(text, &view, patch)?;
                        check(uri, &next)?;
                        json!({"text":next,"diff":diff})
                    }
                    _ => bail!("unsupported method"),
                }
            }
        };
        Ok(Some(json!({"jsonrpc":"2.0","id":id,"result":result})))
    }
}

fn float(n: f64) -> Value {
    if n.is_nan() {
        json!("nan")
    } else if n == f64::INFINITY {
        json!("inf")
    } else if n == f64::NEG_INFINITY {
        json!("-inf")
    } else {
        json!(n)
    }
}

fn evaluate(line: &str) -> Result<Value> {
    if let Some(src) = line.strip_prefix(":doc ") {
        return Ok(serde_json::to_value(Tree::parse(src)?.analyze("repl")?)?);
    }
    let (check_only, expr) = line
        .strip_prefix(":check ")
        .map_or((false, line), |s| (true, s));
    let (ty, expr) = expr
        .split_once(' ')
        .filter(|(t, _)| matches!(*t, "i32" | "i64" | "f32" | "f64"))
        .unwrap_or(("i32", expr));
    let src = format!("(module (func (export \"main\") (result {ty}) {expr}))");
    let tree = Tree::parse(&src)?;
    ensure!(tree.root.children.len() == 2, "expected one expression");
    let wasm = super::super::parse(&src)?.wasm;
    compiler::validate(&wasm)?;
    if check_only {
        return Ok(json!({"kind":"type","type":ty}));
    }
    let engine = host::engine()?;
    let module = wasmtime::Module::from_binary(&engine, &wasm)?;
    let mut store = wasmtime::Store::new(&engine, ());
    store.set_fuel(1_000_000)?;
    let instance = wasmtime::Instance::new(&mut store, &module, &[])?;
    let f = instance
        .get_func(&mut store, "main")
        .context("missing main")?;
    let mut results = [wasmtime::Val::I32(0)];
    f.call(&mut store, &[], &mut results)?;
    let value = match results[0] {
        wasmtime::Val::I32(n) => json!(n),
        wasmtime::Val::I64(n) => json!(n),
        wasmtime::Val::F32(n) => float(f32::from_bits(n).into()),
        v => float(v.f64().context("expected a numeric result")?),
    };
    Ok(json!({"kind":"value","type":ty,"value":value}))
}

pub(super) fn session(command: &str) -> Result<u8> {
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let mut editor = Editor::default();
    let mut line = String::new();
    loop {
        line.clear();
        if input.read_line(&mut line)? == 0 {
            break;
        }
        if command == "repl" {
            if line.trim() == ":quit" {
                break;
            }
            let result = evaluate(line.trim()).unwrap_or_else(|e| {
                let kind = match e.downcast_ref::<wasmtime::Trap>() {
                    Some(wasmtime::Trap::OutOfFuel) => "budget",
                    Some(_) => "trap",
                    None => "diagnostic",
                };
                json!({"kind":kind,"message":format!("{e:#}")})
            });
            writeln!(output, "{result}")?;
        } else {
            let mut size = None;
            while !line.trim().is_empty() {
                if let Some((key, value)) = line.split_once(':') {
                    if key.eq_ignore_ascii_case("Content-Length") {
                        size = Some(value.trim().parse::<usize>()?);
                    }
                }
                line.clear();
                input.read_line(&mut line)?;
            }
            let size = size.context("missing Content-Length")?;
            ensure!(size <= 8 << 20, "message too large");
            let mut data = vec![0; size];
            io::Read::read_exact(&mut input, &mut data)?;
            let req: Value = serde_json::from_slice(&data)?;
            if req["method"] == "exit" {
                return Ok(u8::from(!editor.shutdown));
            }
            let response = editor.request(&req).unwrap_or_else(|e| {
                (!req["id"].is_null()).then(|| {
                    json!({"jsonrpc":"2.0","id":req["id"],"error":{"code":-32602,"message":e.to_string()}})
                })
            });
            if let Some(msg) = response {
                let body = msg.to_string();
                write!(output, "Content-Length: {}\r\n\r\n{}", body.len(), body)?;
            }
        }
        output.flush()?;
    }
    Ok(0)
}
