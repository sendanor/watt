use super::*;
use std::io::Write;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Patch {
    pub revision: String,
    pub edits: Vec<Edit>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Edit {
    pub id: String,
    pub old: String,
    pub value: String,
}

// Selectors follow evaluation order. The field listing retains its original
// numbering so a revision-bound edit can still resolve the selected span.
fn instructions<'a>(f: &'a Form<'a>, out: &mut Vec<&'a Form<'a>>, evaluation_order: bool) {
    if matches!(
        f.head(),
        "param"
            | "result"
            | "test"
            | "local"
            | "type"
            | "export"
            | "import"
            | "requires"
            | "ensures"
            | "effects"
            | "property"
    ) {
        return;
    }
    let mut args = &f.children[1..];
    if f.head() == "func" && !f.identifier().is_empty() {
        args = &args[1..];
    }
    let region = evaluation_order && matches!(f.head(), "block" | "loop" | "then" | "else");
    if f.head() == "func" || region {
        if region {
            // The selector cannot track values across a control boundary.
            out.push(&f.children[0]);
        }
        for item in args {
            if item.children.is_empty() {
                out.push(item);
            } else {
                instructions(item, out, evaluation_order);
            }
        }
        if region {
            out.push(&f.children[0]);
        }
        return;
    }
    for item in args.iter().filter(|n| !n.children.is_empty()) {
        instructions(item, out, evaluation_order);
    }
    out.push(&f.children[0]);
    out.extend(args.iter().filter(|n| n.children.is_empty()));
}

pub(super) fn fields(tree: &Tree<'_>, func: &Form<'_>, sym: &mut Symbol) {
    for (i, test) in func
        .children
        .iter()
        .filter(|t| t.head() == "test")
        .enumerate()
    {
        for group in &test.children {
            if group.head() == "expect" {
                // A trap expectation is a form and can include policy
                // comments. Numeric edits apply only to individual tokens.
                if let Some(value) = group.children.get(1).filter(|n| !n.text.starts_with('(')) {
                    let ty = sym.results.join(" ");
                    sym.field(
                        "test",
                        &format!("{i}/expect"),
                        value.text,
                        tree.form_span(value),
                        &ty,
                    );
                }
            } else if group.head() == "args" {
                for (j, arg) in group.children[1..].iter().enumerate() {
                    if arg.text.starts_with('(') {
                        continue;
                    }
                    let ty = sym.params.get(j).map(|p| p.1.clone()).unwrap_or_default();
                    sym.field(
                        "test",
                        &format!("{i}/arg/{j}"),
                        arg.text,
                        tree.form_span(arg),
                        &ty,
                    );
                }
            }
        }
    }
    let mut ops = vec![];
    instructions(func, &mut ops, false);
    let mut number = 0;
    for pair in ops.windows(2) {
        if let Some(ty) = pair[0].text.strip_suffix(".const") {
            let item = pair[1];
            // An identifier can end in .const. Reserve its former number so
            // a saved patch for this revision still identifies the same literal.
            // An empty list in a draft has no children either, but its
            // span can still contain comments and coverage directives.
            if !pair[0].text.starts_with('$') && !item.text.starts_with('(') {
                sym.field(
                    "code",
                    &format!("const/{number}"),
                    item.text,
                    tree.form_span(item),
                    ty,
                );
            }
            number += 1;
        }
    }
}

fn one<'a>(node: &'a Form<'a>, head: &str) -> Result<&'a Form<'a>> {
    ensure!(
        node.head() == head && node.children.len() == 2,
        "expected {head}"
    );
    Ok(&node.children[1])
}

pub(super) fn select(tree: &Tree<'_>, view: &Snapshot, query: &str) -> Result<Value> {
    let field = operand(tree, view, query)?;
    Ok(json!({"revision":view.revision,"node":field,"diagnostics":view.diagnostics}))
}

pub(super) fn operand<'a>(tree: &Tree<'_>, view: &'a Snapshot, query: &str) -> Result<&'a Field> {
    let parsed = super::super::tree(query, &lex(query)?, "select")?;
    let [_, export, desc, operand, filter] = parsed.children.as_slice() else {
        bail!("invalid selector")
    };
    let name = one(export, "export")?.string()?;
    let op = one(one(desc, "descendant")?, "op")?.text;
    let index = one(operand, "operand")?.text.parse::<usize>()?;
    let [kind, where_op, value] = filter.children.as_slice() else {
        bail!("invalid selector filter")
    };
    let ty = one(where_op, "op")?
        .text
        .strip_suffix(".const")
        .context("expected constant")?;
    let expected = one(value, "value")?.text;
    ensure!(
        kind.text == "where"
            && index < 2
            && matches!(op.split_once('.'),Some((t,"add"|"sub"|"mul")) if t==ty),
        "unsupported selector"
    );
    let mut exported = view.symbols.iter().filter(|s| s.exports.contains(&name));
    let sym = exported.next().context("expected exported function")?;
    ensure!(exported.next().is_none(), "ambiguous exported function");
    let f = tree
        .root
        .children
        .iter()
        .find(|f| f.start == sym.span.start)
        .context("missing function")?;
    let mut ops = vec![];
    instructions(f, &mut ops, true);
    let mut stack: Vec<Option<&Form<'_>>> = vec![];
    let mut matches = vec![];
    let mut iter = ops.into_iter();
    while let Some(item) = iter.next() {
        if item.text.starts_with('$') {
            stack.clear();
            continue;
        }
        match item.text.split_once('.') {
            Some((t, "const")) => {
                let literal = iter.next().context("missing literal")?;
                stack.push((t == ty && literal.text == expected).then_some(literal));
            }
            Some((_, "get")) => {
                iter.next();
                stack.push(None);
            }
            Some((_, "add" | "sub" | "mul")) => {
                let rhs = stack.pop().flatten();
                let lhs = stack.pop().flatten();
                if item.text == op {
                    if let Some(token) = [lhs, rhs][index] {
                        matches.push(token.start);
                    }
                }
                stack.push(None);
            }
            _ => stack.clear(),
        }
    }
    ensure!(
        matches.len() == 1,
        "expected one operand match, found {}",
        matches.len()
    );
    sym.fields
        .iter()
        .find(|f| f.span.start == matches[0])
        .context("unresolved constant")
}

pub(super) fn apply(src: &str, view: &Snapshot, patch: Patch) -> Result<(String, Value)> {
    ensure!(patch.revision == view.revision, "STALE_REVISION");
    ensure!(
        !patch.edits.is_empty() && patch.edits.len() <= 256,
        "expected 1..256 edits"
    );
    let mut edits = vec![];
    let mut diff = json!({"revision":view.revision,"code":[],"doc":[],"test":[]});
    for edit in patch.edits {
        let mut found = view
            .symbols
            .iter()
            .flat_map(|s| &s.fields)
            .filter(|f| f.id == edit.id);
        let field = found.next().context("unknown field")?;
        ensure!(found.next().is_none(), "ambiguous field");
        ensure!(field.value == edit.old, "STALE_VALUE");
        ensure!(
            edit.value.len() <= 65536 && !edit.value.contains(['\n', '\r']),
            "invalid field value"
        );
        if field.kind == "doc" {
            ensure!(
                !edit.value.contains("(;") && !edit.value.contains(";)"),
                "comment boundary in edit"
            );
        } else {
            let tokens = lex(&edit.value)?;
            ensure!(
                tokens.len() == 1
                    && matches!(tokens[0].kind, TokenKind::Integer(_) | TokenKind::Float(_)),
                "expected a single numeric literal"
            );
        }
        diff[field.kind]
            .as_array_mut()
            .context("unknown field kind")?
            .push(json!({"id":field.id,"span":field.span,"old":field.value,"value":edit.value}));
        edits.push((field, edit.value));
    }
    edits.sort_by_key(|(f, _)| f.span.start);
    let mut next = String::new();
    let mut pos = 0;
    for (field, val) in &edits {
        ensure!(field.span.start >= pos, "overlapping edits");
        next.push_str(&src[pos..field.span.start]);
        if field.kind == "doc"
            && field.value.is_empty()
            && !val.is_empty()
            && !next.ends_with(char::is_whitespace)
        {
            next.push(' ');
        }
        next.push_str(val);
        pos = field.span.end;
    }
    next.push_str(&src[pos..]);
    let updated = Tree::parse(&next)?.analyze(&view.file)?;
    ensure!(
        updated.diagnostics.is_empty(),
        "invalid documentation after edit"
    );
    for (field, value) in edits {
        ensure!(
            updated
                .symbols
                .iter()
                .flat_map(|s| &s.fields)
                .any(|f| f.id == field.id && f.value == value && f.ty == field.ty),
            "field changed structure"
        );
    }
    diff["next"] = json!(updated.revision);
    Ok((next, diff))
}

pub(super) fn display(diff: &Value) -> String {
    let mut output = String::new();
    for kind in ["code", "doc", "test"] {
        for change in diff[kind].as_array().into_iter().flatten() {
            output.push_str(&format!(
                "{kind} {}\n- {}\n+ {}\n",
                change["id"], change["old"], change["value"]
            ));
        }
    }
    output
}

// Reserve one exclusive sibling, then recheck the original bytes under
// the writer lock. The old file survives parse, validation and I/O errors.
pub(super) fn save(path: &Path, old: &str, next: &str) -> Result<()> {
    let meta = path.symlink_metadata()?;
    ensure!(meta.is_file(), "expected regular source file");
    let mut name = path.as_os_str().to_owned();
    name.push(".writing");
    let temp = Path::new(&name);
    let mut file = fs::File::create_new(temp)?;
    let result = (|| -> Result<()> {
        file.set_permissions(meta.permissions())?;
        file.write_all(next.as_bytes())?;
        file.sync_all()?;
        ensure!(fs::read(path)? == old.as_bytes(), "STALE_REVISION");
        fs::rename(temp, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

#[cfg(test)]
#[path = "../../../tests/unit/edit.rs"]
mod tests;
