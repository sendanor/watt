use super::*;
use crate::source::positions::EditorPositions;
use std::collections::BTreeMap;
use std::io::{BufRead, Write};
use std::path::{Component, PathBuf};

fn source_character(src: &str, at: usize) -> Span {
    let start = src.floor_char_boundary(at.min(src.len()));
    let len = src[start..].chars().next().map_or(0, char::len_utf8);
    Span::at(src, start, len)
}

impl Snapshot {
    pub(super) fn compile_error(&mut self, input: Input<'_>, error: &anyhow::Error) {
        let src = input.text();
        let message = format!("{error:#}");
        let mut start = expand::offset(error);
        let mut related = None;
        // A linked policy error carries an outer entry import location.
        let policy = error
            .downcast_ref::<crate::source::spec::CoverageError>()
            .filter(|_| !error.is::<expand::Located>());
        if let Some(policy) = policy {
            start = policy.0.start;
        } else if let Ok(expansion) = expand::lower_input(input, true) {
            let (original, origin) = expansion.lookup(start);
            if let Some(origin) = origin {
                related = Some((self.file.clone(), origin.definition.clone()));
            }
            start = original;
        }
        self.diagnostics.push(Diagnostic {
            code: "INVALID_SOURCE".into(),
            message,
            span: source_character(src, start),
            file: self.file.clone(),
            related,
        });
    }
}

type Documents = BTreeMap<String, (i64, String)>;

fn local_path(name: &str) -> Result<PathBuf> {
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
    // Escapes must not introduce a second authority or a device/UNC path.
    ensure!(
        !decoded.starts_with("//") && !decoded.contains(['\\', '\0']),
        "expected local file URI"
    );
    #[cfg(windows)]
    let decoded = drive_path(&decoded).context("expected local drive file URI")?;
    Ok(decoded.into())
}

// file:///C:/project/file maps to C:/project/file. Never accept drive-relative
// names, additional drive prefixes or alternate data streams.
#[cfg(any(windows, test))]
fn drive_path(decoded: &str) -> Option<&str> {
    let path = decoded.strip_prefix('/')?;
    let [drive, b':', b'/', ..] = path.as_bytes() else {
        return None;
    };
    (drive.is_ascii_alphabetic() && !path[2..].contains(':')).then_some(path)
}

fn stays_inside(relative: &Path) -> bool {
    let mut depth = 0usize;
    for component in relative.components() {
        match component {
            Component::Normal(_) => depth += 1,
            Component::ParentDir if depth > 0 => depth -= 1,
            Component::CurDir => {}
            _ => return false,
        }
    }
    true
}

#[test]
fn workspace_depth_counts_directories_only() {
    assert!(stays_inside(Path::new("./src/../main.watt")));
    assert!(!stays_inside(Path::new("./../main.watt")));
    assert!(!stays_inside(Path::new("src/../../src/main.watt")));
    assert!(!stays_inside(Path::new("/main.watt")));
    assert_eq!(drive_path("/C:/a b/main.watt"), Some("C:/a b/main.watt"));
    for path in ["C:/a", "/C:a", "//server/a", "/1:/a", "/C:/a:b", "/C:/D:/a"] {
        assert_eq!(drive_path(path), None, "{path}");
    }
    for name in [
        "peer/share",
        "//peer/share",
        "/%2fpeer/share",
        "/%5C%5Cpeer/share",
        "/%00",
    ] {
        assert!(local_path(name).is_err(), "{name}");
    }
}

// Windows canonicalization adds a verbatim prefix. Strip it only from the
// trusted root for lexical comparison with a drive URI, never from user input.
fn workspace_relative<'a>(path: &'a Path, root: &Path) -> Option<&'a Path> {
    #[cfg(windows)]
    let root = {
        let host = root.to_str()?;
        Path::new(host.strip_prefix(r"\\?\").unwrap_or(host))
    };
    let relative = path.strip_prefix(root).ok()?;
    stays_inside(relative).then_some(relative)
}

// Check containment before probing for a saved file and after resolving links.
fn workspace_file(path: &Path, root: &Path) -> Option<PathBuf> {
    workspace_relative(path, root)?;
    path.canonicalize()
        .ok()
        .filter(|resolved| resolved.starts_with(root) && resolved.is_file())
}

fn dependency_buffers<'a>(documents: &'a Documents, root: &Path) -> BTreeMap<PathBuf, &'a str> {
    let mut buffers = BTreeMap::new();
    let mut aliases = BTreeMap::new();
    for (uri, (_, text)) in documents {
        let Some(path) = uri
            .strip_prefix("file://")
            .and_then(|name| local_path(name).ok())
        else {
            continue;
        };
        if path.components().any(|part| part == Component::ParentDir) {
            if let Some(resolved) = workspace_file(&path, root) {
                aliases
                    .entry(resolved)
                    .and_modify(|text| *text = None)
                    .or_insert(Some(text.as_str()));
            }
        } else if let Some(relative) = workspace_relative(&path, root) {
            // Use the canonical root spelling of the linker's lookup key
            // without opening unrelated documents or following their links.
            buffers.insert(root.join(relative), text.as_str());
        }
    }

    // Keep an exact binding when one exists. If several otherwise unused
    // aliases name the same file, leave its saved contents authoritative.
    for (path, text) in aliases {
        if let Some(text) = text {
            buffers.entry(path).or_insert(text);
        }
    }
    buffers
}

// Stdio sessions never follow arbitrary file URIs. An existing file under
// the workspace uses the regular linker. Untitled buffers stay isolated.
fn check(uri: &str, input: Input<'_>, documents: &Documents) -> Result<()> {
    if super::super::spec::check_if_suite(input, uri)? {
        return Ok(());
    }
    if let Some(name) = uri.strip_prefix("file://") {
        let path = local_path(name)?;
        let root = std::env::current_dir()?.canonicalize()?;
        if let Some(path) = workspace_file(&path, &root) {
            let buffers = dependency_buffers(documents, &root);
            compiler::editor_snapshot(&path, Path::new("."), Some(input), Some(&buffers)).map_err(
                |error| {
                    if let Some(detail) = error.downcast_ref::<compiler::EditorImport>() {
                        return anyhow::Error::new(expand::Located(
                            expand::offset(&error),
                            detail.to_string(),
                        ));
                    }
                    error
                },
            )?;
            return Ok(());
        }
    }
    compiler::isolated(input)
}

fn check_snapshot(
    uri: &str,
    tree: &Tree<'_>,
    mut view: Snapshot,
    documents: &Documents,
) -> Snapshot {
    match check(uri, tree.input(), documents) {
        Ok(()) => view.lint(tree),
        Err(e) => {
            view.compile_error(tree.input(), &e);
            // The parser's snippet may show a generated helper. Report the
            // original byte position and retain the related definition.
            if let Some(parser) = e.downcast_ref::<wast::Error>() {
                let reason = parser.message();
                if reason == "unknown operator or unexpected token" {
                    let diagnostic = view.diagnostics.last_mut().unwrap();
                    diagnostic.message = format!("{reason} near byte {}", diagnostic.span.start);
                }
            }
        }
    }
    view
}

fn advance_position(src: &str, at: usize, ch: char, position: &mut (u64, u64)) {
    if crate::source::newline_at(src.as_bytes(), at) {
        *position = (position.0 + 1, 0);
    } else {
        position.1 += ch.len_utf16() as u64;
    }
}

// Convert once before searching tokens. Recomputing positions from the
// beginning of the file for every preceding call makes hover quadratic.
fn source_byte(src: &str, cursor: (u64, u64)) -> usize {
    let mut position = (0, 0);
    for (at, ch) in src.char_indices() {
        advance_position(src, at, ch, &mut position);
        if cursor < position {
            return at;
        }
    }
    src.len()
}

fn position(index: &EditorPositions<'_>, at: usize) -> Value {
    let (line, character) = index.coordinates(at);
    json!({"line":line,"character":character})
}
fn range(index: &EditorPositions<'_>, span: &Span) -> Value {
    json!({"start":position(index,span.start),"end":position(index,span.end)})
}

fn document_symbols(src: &str, symbols: &[Symbol]) -> Value {
    // The source view preserves the order of its non-overlapping declarations.
    // Advance through the source once for the whole editor response.
    let mut previous = 0;
    let mut position = (0, 0);
    let mut next = |at| {
        for (index, ch) in src[previous..at].char_indices() {
            advance_position(src, previous + index, ch, &mut position);
        }
        previous = at;
        json!({"line":position.0,"character":position.1})
    };
    Value::Array(
        symbols
            .iter()
            .map(|symbol| {
                let start = next(symbol.span.start);
                let end = next(symbol.span.end);
                let range = json!({"start":start,"end":end});
                json!({"name":symbol.name,"kind":12,"range":range,"selectionRange":range})
            })
            .collect(),
    )
}

fn document_tree(text: &str) -> Result<Tree<'_>> {
    Tree::parse(text).map_err(|error| {
        let Some(open) = error.downcast_ref::<crate::source::Unclosed>() else {
            return error;
        };
        // WATTLE reports an unfinished document at the initial cursor with
        // a short message. A later opener needs its own range, even if the
        // tree was incomplete and could not produce a snapshot.
        if open.0.start == 0 {
            error.context("unclosed parenthesis")
        } else {
            anyhow::Error::new(expand::Located(open.0.start, open.to_string()))
        }
    })
}

fn publish(uri: &str, text: &str, documents: &Documents) -> Value {
    let checked = document_tree(text).and_then(|tree| {
        tree.analyze(uri)
            .map(|view| check_snapshot(uri, &tree, view, documents))
    });
    // Lint passes can report ranges out of order. Share one lazy UTF-16
    // index across the response instead of rescanning every line prefix.
    let index = EditorPositions::new(text);
    let diagnostics = match checked {
        Ok(view) => view
            .diagnostics
            .into_iter()
            .map(|d| {
                let mut value = json!({
                    "range":range(&index,&d.span),"source":"watt","code":d.code,
                    "message":d.message,"severity":if d.code=="INVALID_SOURCE"{1}else{2}
                });
                if let Some((file,span))=d.related {
                    value["relatedInformation"]=json!([{"location":{"uri":file,"range":range(&index,&span)},"message":"Defined here"}]);
                }
                value
            })
            .collect::<Vec<_>>(),
        Err(e) => {
            // A standalone declaration can fail before a snapshot exists.
            // These offsets refer directly to the open document.
            let span = e.downcast_ref::<expand::Located>().map_or_else(
                || Span::at(text, 0, 0),
                |at| source_character(text, at.0),
            );
            vec![json!({"code":"INVALID_SOURCE","severity":1,"message":e.to_string(),"range":range(&index,&span)})]
        }
    };
    json!({"jsonrpc":"2.0","method":"textDocument/publishDiagnostics","params":{"uri":uri,"diagnostics":diagnostics}})
}

#[derive(Default)]
struct Editor {
    shutdown: bool,
    documents: Documents,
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
                let mut capabilities = json!({
                    "textDocumentSync":1,"documentSymbolProvider":true,
                    "documentFormattingProvider":true,"hoverProvider":true
                });
                if params["capabilities"]["textDocument"]["inlayHint"].is_object() {
                    capabilities["inlayHintProvider"] = json!({});
                }
                json!({"capabilities":capabilities})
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
                return Ok(Some(publish(uri, text, &self.documents)));
            }
            _ if id.is_null() => return Ok(None),
            "textDocument/inlayHint" => {
                let (_, text) = self.documents.get(uri).context("document not open")?;
                let mut result = Vec::new();
                if let Ok(tree) = Tree::parse(text) {
                    if let Ok(view) = tree.analyze(uri) {
                        result =
                            hints::lsp_hints(text, &tree.parameter_hints(&view), &params["range"])?;
                        if !result.is_empty() && check(uri, tree.input(), &self.documents).is_err()
                        {
                            result.clear();
                        }
                    }
                }
                Value::Array(result)
            }
            _ => {
                let (_, text) = self.documents.get(uri).context("document not open")?;
                let tree = document_tree(text)?;
                let view = tree.analyze(uri)?;
                match method {
                    "textDocument/documentSymbol" => document_symbols(text, &view.symbols),
                    "textDocument/formatting" => {
                        let whole =
                            range(&EditorPositions::new(text), &Span::at(text, 0, text.len()));
                        json!([{"range":whole,"newText":tree.formatted()}])
                    }
                    "textDocument/hover" => {
                        let cursor = source_byte(text, hints::lsp_position(&params["position"])?);
                        // Resolve call operands before falling back to the enclosing function.
                        let mut reference = None;
                        let mut previous = "";
                        for token in &tree.tokens {
                            if token.offset > cursor {
                                break;
                            }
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
                                && cursor < token.offset + word.len()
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
                                tree.function_declarations().zip(&view.symbols).find_map(
                                    |((_, function), symbol)| {
                                        same_identifier(word, function.identifier())
                                            .then_some(symbol)
                                    },
                                )
                            }
                        } else {
                            view.symbols
                                .iter()
                                .find(|s| (s.span.start..s.span.end).contains(&cursor))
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
                        // Validate afresh, using the same snapshot that selectors read.
                        let checked = check_snapshot(uri, &tree, view, &self.documents);
                        if let Some(q) = params["select"].as_str() {
                            if let Some(name) = crate::host::type_query::selector(q)? {
                                let view = serde_json::to_value(checked)?;
                                let layout = if crate::host::type_query::invalid(&view) {
                                    Value::Null
                                } else {
                                    crate::host::record_layout(None, text.as_bytes(), &name)?
                                };
                                crate::host::type_query::report(view, layout, &name)?
                            } else {
                                edit::select(&tree, &checked, q)?
                            }
                        } else {
                            serde_json::to_value(checked)?
                        }
                    }
                    "watt/patch" => {
                        let patch = serde_json::from_value(params["patch"].clone())?;
                        let (next, diff) = edit::apply(text, &view, patch)?;
                        check(uri, next.as_str().into(), &self.documents)?;
                        json!({"text":next,"diff":diff})
                    }
                    _ => bail!("unsupported method"),
                }
            }
        };
        Ok(Some(json!({"jsonrpc":"2.0","id":id,"result":result})))
    }
}

fn evaluate(line: &str) -> Result<Value> {
    if let Some(src) = line.strip_prefix(":doc ") {
        return Ok(serde_json::to_value(Tree::parse(src)?.analyze("repl")?)?);
    }
    let (check_only, expr) = line
        .strip_prefix(":check")
        .and_then(|s| s.strip_prefix([' ', '\t']))
        .map_or((false, line), |s| (true, s.trim_start()));
    let (ty, expr) = expr
        .split_once([' ', '\t'])
        .filter(|(t, _)| matches!(*t, "i32" | "i64" | "f32" | "f64"))
        .unwrap_or(("i32", expr));
    // A trailing line comment must never consume the wrapper's delimiters.
    let src = format!("(module (func (export \"main\") (result {ty}) {expr}\n))");
    let tree = Tree::parse(&src)?;
    ensure!(tree.root.children.len() == 2, "expected one expression");
    let wasm = super::super::parse(&src)?.wasm;
    host::expression::run(&wasm, check_only)
}

// Bound the entire header before allocating a body, including extension
// lines. A duplicate length makes the boundary between messages ambiguous.
fn frame_size(
    input: &mut impl BufRead,
    (header_limit, body_limit): (usize, usize),
) -> Result<Option<usize>> {
    let mut remaining = header_limit as u64;
    let mut size = None;
    let mut line = String::new();
    loop {
        line.clear();
        let n = io::Read::take(&mut *input, remaining).read_line(&mut line)?;
        if n == 0 && remaining == header_limit as u64 {
            return Ok(None);
        }
        ensure!(line.ends_with('\n'), "truncated or oversized LSP header");
        remaining -= n as u64;
        let line = line.strip_suffix("\r\n").unwrap_or(&line[..line.len() - 1]);
        if line.is_empty() {
            return Ok(Some(size.context("missing Content-Length")?));
        }
        let (key, value) = line.split_once(':').context("invalid LSP header")?;
        ensure!(
            !key.is_empty() && key.bytes().all(|c| c.is_ascii_graphic()),
            "invalid header name"
        );
        if key.eq_ignore_ascii_case("Content-Length") {
            ensure!(size.is_none(), "duplicate Content-Length");
            let digits = value.trim_matches([' ', '\t']);
            ensure!(
                digits.bytes().all(|c| c.is_ascii_digit()),
                "invalid Content-Length"
            );
            let n = digits.parse::<usize>()?;
            ensure!(n > 0, "invalid message size");
            ensure!(n <= body_limit, "LSP body exceeds WATT_LSP_BODY_BYTES");
            size = Some(n);
        }
    }
}

pub(super) fn session(command: &str) -> Result<u8> {
    let mut input = io::stdin().lock();
    let mut output = crate::output::Stdout;
    let mut editor = Editor::default();
    let mut line = String::new();
    loop {
        if command == "repl" {
            line.clear();
            if input.read_line(&mut line)? == 0 || line.trim() == ":quit" {
                break;
            }
            let result = evaluate(line.trim()).unwrap_or_else(host::expression::failure);
            writeln!(output, "{result}")?;
        } else {
            let Some(size) = frame_size(&mut input, crate::host::lsp_limits()?)? else {
                break;
            };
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
