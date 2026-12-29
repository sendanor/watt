use super::*;

fn lint_policy_line(line: &str) -> bool {
    line.trim_start_matches([' ', '\t'])
        .starts_with("@lint-ignore")
}

fn lines<'a>(tree: &Tree<'a>, t: &Token) -> impl Iterator<Item = (usize, &'a str)> {
    let raw = t.src(tree.text);
    let block = t.kind == TokenKind::BlockComment;
    let end = raw.len() - if block { 2 } else { 0 };
    let mut offset = t.offset + 2;
    let mut nested = 0usize;
    raw[2..end]
        .split_inclusive(['\r', '\n'])
        .filter_map(move |line| {
            let text = line.trim_start().trim_start_matches('*').trim_start();
            let start = offset + line.len() - text.len();
            offset += line.len();
            // A nested example may contain tags belonging to another declaration.
            if block {
                let outer = nested == 0;
                let mut next = 0;
                for (i, _) in line.match_indices(['(', ';']) {
                    // The semicolon in an opening delimiter is already consumed.
                    if i < next {
                        continue;
                    }
                    let tail = &line[i..];
                    if tail.starts_with("(;") {
                        nested += 1;
                    } else if tail.starts_with(";)") {
                        nested = nested.saturating_sub(1);
                    } else {
                        continue;
                    }
                    next = i + 2;
                }
                if !outer || nested != 0 || line.contains("(;") {
                    return None;
                }
            }
            // Policy comments are never editable prose or documentation.
            if !block && lint_policy_line(line) {
                return None;
            }
            let text = text.trim_end();
            (!text.is_empty()).then_some((start, text))
        })
}

pub(super) fn tasks(tree: &Tree<'_>, view: &mut Snapshot) {
    for token in &tree.tokens {
        if matches!(token.kind, TokenKind::BlockComment | TokenKind::LineComment) {
            for (start, line) in lines(tree, token) {
                let key = line.split([' ', ':', '\t']).next().unwrap_or("");
                if matches!(key, "TODO" | "FIXME" | "@todo" | "@fixme") {
                    view.tasks.push((
                        key.trim_start_matches('@').to_uppercase(),
                        line[key.len()..].trim_start_matches(':').trim().into(),
                        tree.span(start, key.len()),
                        view.file.clone(),
                    ));
                }
            }
        }
    }
}

// A quoted type name can contain spaces and braces, including the closing
// brace of a Unicode escape. Keep the original text for fields and spans.
fn type_boundary(text: &str, delimiter: char) -> usize {
    let mut at = 0;
    while let Some(c) = text[at..].find([delimiter, '$']) {
        at += c;
        if text[at..].starts_with(delimiter) {
            return at;
        }
        at += 1;
        if text[at..].starts_with('"') {
            let Some(end) = quote_end(&text[at..]) else {
                return text[at..].find(delimiter).map_or(text.len(), |i| at + i);
            };
            at += end;
        }
    }
    text.len()
}

fn typed(text: &str, signature: bool) -> (&str, &str) {
    if let Some(body) = text.strip_prefix('{') {
        let close = if signature {
            type_boundary(body, '}')
        } else {
            body.find('}').unwrap_or(body.len())
        };
        if close < body.len() {
            return (&body[..close], body[close + 1..].trim_start());
        }
    }
    ("", text)
}

// Keep result order and separators significant. Only identifier spellings
// can differ, so a named $i32 never matches the primitive i32.
fn same_types(mut a: &str, mut b: &str) -> bool {
    if a == b {
        return true;
    }
    loop {
        let (left, rest_a) = a.split_at(type_boundary(a, ' '));
        let (right, rest_b) = b.split_at(type_boundary(b, ' '));
        if !same_identifier(left, right) {
            return false;
        }
        if rest_a.is_empty() || rest_b.is_empty() {
            return rest_a == rest_b;
        }
        a = &rest_a[1..];
        b = &rest_b[1..];
    }
}

// Callers already removed the syntactic dollar. Any further dollar is data.
fn binding_key(name: &str) -> Option<std::borrow::Cow<'_, str>> {
    if name.starts_with('"') {
        identifier_key(&format!("${name}")).map(|key| key.into_owned().into())
    } else {
        Some(std::borrow::Cow::Borrowed(name)).filter(|name| !name.is_empty())
    }
}

fn quote_end(text: &str) -> Option<usize> {
    let mut end = 0;
    let token = wast::lexer::Lexer::new(text).parse(&mut end).ok()??;
    (token.kind == TokenKind::String).then_some(end)
}

fn parameter_name(value: &str) -> &str {
    let quoted = value.strip_prefix('$').unwrap_or(value);
    if quoted.starts_with('"') {
        if let Some(end) = quote_end(quoted)
            .filter(|&end| quoted[end..].chars().next().is_none_or(char::is_whitespace))
        {
            return &value[..value.len() - quoted.len() + end];
        }
    }
    value.split_whitespace().next().unwrap_or("")
}

fn adjacent<'a>(tree: &'a Tree<'_>, f: &Form<'_>) -> &'a [Token] {
    let end = tree.tokens.partition_point(|t| t.offset < f.start);
    let mut start = end;
    while start > 0 {
        let t = &tree.tokens[start - 1];
        match t.kind {
            TokenKind::Whitespace
                if t.src(tree.text)
                    .match_indices(['\r', '\n'])
                    .filter(|&(i, _)| crate::source::newline_at(tree.text.as_bytes(), t.offset + i))
                    .take(2)
                    .count()
                    <= 1 => {}
            TokenKind::LineComment | TokenKind::BlockComment => {}
            _ => break,
        }
        start -= 1;
    }
    &tree.tokens[start..end]
}

pub(super) fn bind(
    tree: &Tree<'_>,
    top: &Form<'_>,
    func: &Form<'_>,
    sym: &mut Symbol,
    view: &mut Snapshot,
) {
    let inner = if top.head() == "generic" {
        adjacent(tree, func)
    } else {
        &[]
    };
    let mut description = 0;
    for t in adjacent(tree, top).iter().chain(inner) {
        if t.kind == TokenKind::Whitespace {
            continue;
        }
        // A directive used to occupy a description ID. Reserve that ID
        // across the wrapper and its function so saved edits stay aligned.
        if t.kind == TokenKind::LineComment
            && (t.src(tree.text)[2..].split_whitespace().next() == Some("@coverage")
                || lint_policy_line(&t.src(tree.text)[2..]))
        {
            description += 1;
            continue;
        }
        for (pos, line) in lines(tree, t) {
            let tag = line.split_whitespace().next().unwrap_or("");
            let body = line[tag.len()..].trim_start();
            let (mut ty, mut value) = typed(body, matches!(tag, "@param" | "@returns" | "@return"));
            let mut field = tag.trim_start_matches('@').to_string();
            let mut parameter = None;
            match tag {
                "@param" => {
                    let name = parameter_name(value);
                    let span = tree.span(pos + line.len() - value.len(), name.len());
                    let id = if sym.params.iter().any(|(param, _)| param == name) {
                        name
                    } else {
                        name.strip_prefix('$').unwrap_or(name)
                    };
                    parameter = sym
                        .params
                        .iter()
                        .position(|p| !id.is_empty() && p.0 == id)
                        .or_else(|| {
                            let key = binding_key(id)?;
                            sym.params.iter().position(|(param, _)| {
                                binding_key(param).is_some_and(|param| param == key)
                            })
                        });
                    if parameter.is_none() {
                        view.warn(
                            "UNKNOWN_DOC_PARAM",
                            format!("{} has no parameter named {name}", sym.name),
                            span,
                        );
                    } else if !ty.is_empty()
                        && parameter.is_some_and(|i| !same_identifier(&sym.params[i].1, ty))
                    {
                        view.warn("DOC_PARAM_TYPE", format!("Incorrect type for {name}"), span);
                    }
                    field = format!("param/{id}");
                    value = value[name.len()..].trim_start();
                }
                "@returns" | "@return" => {
                    field = "returns".into();
                    let actual = sym.results.join(" ");
                    if actual.is_empty() || (!ty.is_empty() && !same_types(ty, &actual)) {
                        view.warn(
                            "DOC_RETURN_TYPE",
                            format!("{} returns ({actual})", sym.name),
                            tree.span(pos, tag.len()),
                        );
                    }
                }
                "@example" | "@since" | "@deprecated" | "@internal" | "@see" | "@todo"
                | "@fixme" => {}
                _ => {
                    field = format!("description/{description}");
                    description += 1;
                    value = line;
                    ty = "";
                }
            }
            if matches!(field.as_str(), "example" | "todo" | "fixme" | "see") {
                let prefix = format!("{}/doc/{field}/", sym.name);
                let n = sym
                    .fields
                    .iter()
                    .filter(|f| f.id.starts_with(&prefix))
                    .count();
                field = format!("{field}/{n}");
            }
            let at = pos + line.len() - value.len();
            sym.field("doc", &field, value, tree.span(at, value.len()), ty)
                .parameter = parameter;
        }
    }
}

// Display names can include synthetic ordinals. Only a declared identifier
// or the first decoded export of an anonymous stub can select its owner.
fn declaration_name(symbol: &Symbol) -> Result<Cow<'_, str>> {
    if symbol.named {
        binding_key(&symbol.name).context("invalid declaration name")
    } else {
        Ok(Cow::Borrowed(
            symbol.exports.first().context("unknown symbol")?,
        ))
    }
}

// Decode each implementation name once per file. A declaration and an
// export may name the same function. Only distinct owners are ambiguous.
fn declaration_owners(symbols: &[Symbol]) -> BTreeMap<String, Option<usize>> {
    let mut owners = BTreeMap::new();
    for (index, symbol) in symbols.iter().enumerate() {
        let declared = if symbol.named {
            binding_key(&symbol.name).map(Cow::into_owned)
        } else {
            None
        };
        for name in declared.into_iter().chain(symbol.exports.iter().cloned()) {
            owners
                .entry(name)
                .and_modify(|owner| {
                    if *owner != Some(index) {
                        *owner = None;
                    }
                })
                .or_insert(Some(index));
        }
    }
    owners
}

pub(super) fn merge(view: &mut Snapshot, path: &str) -> Result<()> {
    let read = || format!("read external documentation {path}");
    let file = fs::File::open(path).with_context(read)?;
    let text = read_source(file, read)?;
    let external = Tree::parse(&text)?.analyze(path)?;
    ensure!(
        !view.module.is_empty() && same_identifier(&external.module, &view.module),
        "external docs require the same named module"
    );
    let owners = declaration_owners(&view.symbols);
    for sym in external.symbols {
        let key = declaration_name(&sym)?;
        let index = owners
            .get(key.as_ref())
            .context("unknown symbol")?
            .context("ambiguous symbol")?;
        let target = &mut view.symbols[index];
        let name = &target.name;
        ensure!(
            sym.params.len() == target.params.len()
                && sym
                    .params
                    .iter()
                    .zip(&target.params)
                    .all(|((a, ty), (b, actual))| {
                        same_identifier(ty, actual)
                            && (a == b
                                || ((a.starts_with('"') || b.starts_with('"'))
                                    && same_identifier(&format!("${a}"), &format!("${b}"))))
                    })
                && sym.results.len() == target.results.len()
                && sym
                    .results
                    .iter()
                    .zip(&target.results)
                    .all(|(ty, actual)| same_identifier(ty, actual)),
            "external signature mismatch for {}",
            crate::output::single_line(name)
        );
        for mut field in sym.fields.into_iter().filter(|f| f.kind == "doc") {
            field.id = format!("{}{}", name, &field.id[sym.name.len()..]);
            if let Some(old) = target.fields.iter().find(|old| {
                if old.parameter.is_some() || field.parameter.is_some() {
                    old.parameter == field.parameter
                } else {
                    old.id == field.id
                }
            }) {
                let key = &field.id[name.len()..];
                let same_type = if key == "/doc/returns" || key.starts_with("/doc/param/") {
                    same_types(&old.ty, &field.ty)
                } else {
                    old.ty == field.ty
                };
                if old.value != field.value || !same_type {
                    view.diagnostics.push(Diagnostic {
                        code: "DOC_CONFLICT".into(),
                        message: format!("Conflicting {}", field.id),
                        file: path.into(),
                        span: field.span,
                        // An earlier declaration may already have supplied
                        // this field through a different export of the same symbol.
                        related: Some((
                            old.file.as_ref().unwrap_or(&view.file).clone(),
                            old.span.clone(),
                        )),
                    });
                }
            } else {
                field.file = Some(path.to_owned());
                target.fields.push(field);
            }
        }
    }
    view.diagnostics.extend(external.diagnostics);
    view.tasks.extend(external.tasks);
    Ok(())
}

pub(super) fn render(
    view: &Snapshot,
    format: &str,
    lint: bool,
    review: Option<&SimdReview>,
) -> Result<()> {
    // Bound warning display only. Always keep a compiler error visible
    // and compute strict status from the complete analysis in the caller.
    let limit = if lint {
        host::lint_limit()? as usize
    } else {
        usize::MAX
    };
    let mut shown = 0;
    let visible: Vec<_> = view
        .diagnostics
        .iter()
        .filter(|d| {
            if d.code == "INVALID_SOURCE" {
                return true;
            }
            shown += 1;
            shown <= limit
        })
        .collect();
    let omitted = view.diagnostics.len() - visible.len();
    if format == "json" {
        if omitted != 0 || review.is_some() {
            let mut report = serde_json::to_value(view)?;
            if omitted != 0 {
                report["diagnostics"] = serde_json::to_value(visible)?;
                report["omitted"] = omitted.into();
            }
            if let Some(review) = review {
                report["hints"] = serde_json::to_value(&review.hints)?;
                if !review.lint_ignores.is_empty() {
                    report["lint_ignores"] = serde_json::to_value(&review.lint_ignores)?;
                }
            }
            println!("{report}");
        } else {
            println!("{}", serde_json::to_string(view)?);
        }
        return Ok(());
    }
    ensure!(
        matches!(format, "markdown" | "tasks"),
        "unknown documentation format"
    );
    if format == "tasks" {
        for (tag, task, span, file) in &view.tasks {
            println!("{file}:{span} {tag} {task}");
        }
    } else if !lint {
        for sym in &view.symbols {
            println!("## `{}`\n", sym.name);
            for f in sym.fields.iter().filter(|f| f.kind == "doc") {
                let key = &f.id[sym.name.len() + 5..];
                // Only repeatable tags get an ordinal. Everything after
                // "param/" belongs to the name, including slashes and digits.
                if let Some(name) = key.strip_prefix("param/") {
                    print!("**param {name}** ");
                } else {
                    let label = key.split_once('/').map_or(key, |(tag, _)| tag);
                    if label != "description" {
                        print!("**{label}** ");
                    }
                }
                if !f.ty.is_empty() {
                    print!("`{}` ", f.ty);
                }
                println!("{}\n", f.value.replace('&', "&amp;").replace('<', "&lt;"));
            }
        }
    }
    for d in visible {
        eprintln!("{}:{} {} {}", d.file, d.span, d.code, d.message);
        if let Some((file, span)) = &d.related {
            eprintln!("  also at {file}:{span}");
        }
    }
    if omitted != 0 {
        eprintln!("Omitted {omitted} of {shown} diagnostics (WATT_LINT_DIAGNOSTICS={limit})");
    }
    if let Some(review) = review {
        for hint in &review.hints {
            println!(
                "{}:{} {} {} [{},{})",
                hint.file, hint.span, hint.code, hint.message, hint.span.start, hint.span.end
            );
        }
        for ignored in &review.lint_ignores {
            print!(
                "{}:{} lint-ignore {} {} {}",
                ignored.file, ignored.span, ignored.code, ignored.status, ignored.reason
            );
            if let Some(target) = &ignored.target {
                print!(" target {}:{}", ignored.file, target);
            }
            print!("\n");
        }
    }
    Ok(())
}
