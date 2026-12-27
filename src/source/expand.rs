//! Deterministic source transformations. A macro is lowered to a private
//! function, giving it a fresh local namespace and Wasm's argument order.
use super::{identifier_key, lex, newline_at, same_identifier, tree, Form, Span, TokenKind};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Serialize)]
pub struct Expansion {
    pub text: String,
    pub origins: Vec<Origin>,
    // The diagnostic map gives each helper one representative caller.
    // Coverage needs the individual call instructions inside helpers.
    #[serde(skip)]
    nested_calls: BTreeMap<usize, usize>,
}

#[derive(Clone, Serialize)]
pub struct Origin {
    pub generated: std::ops::Range<usize>,
    pub site: Span,
    pub definition: Span,
    pub replaced: std::ops::Range<usize>,
}

struct Change {
    site: Span,
    definition: Span,
    replacement: String,
}

// Attach the location when creating the error. A rendered chain may contain
// arbitrary source lines, comments and paths that look like diagnostics.
#[derive(Debug)]
pub struct Located(pub usize, pub String);

impl std::error::Error for Located {}

impl std::fmt::Display for Located {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(&self.1)
    }
}

pub fn offset(error: &anyhow::Error) -> usize {
    // An outer import site belongs to the entry. A nested parser error
    // may carry a byte offset into an entirely different file.
    error
        .downcast_ref::<Located>()
        .map(|e| e.0)
        .or_else(|| {
            error
                .downcast_ref::<wast::Error>()
                .map(|e| e.span().offset())
        })
        .unwrap_or_default()
}

impl Expansion {
    // Lowering emits disjoint replacements in source order. The gap after
    // each one is copied verbatim, so its two end offsets already account
    // for every earlier length change. Probes query this for each instruction.
    pub(super) fn lookup(&self, pos: usize) -> (usize, Option<&Origin>) {
        let next = self.origins.partition_point(|o| o.generated.start <= pos);
        let Some(origin) = self.origins[..next].last() else {
            return (pos, None);
        };
        if pos < origin.generated.end {
            return (origin.site.start, Some(origin));
        }
        let unchanged = pos - origin.generated.end;
        (origin.replaced.end.saturating_add(unchanged), None)
    }

    pub fn annotate(&self, error: anyhow::Error) -> anyhow::Error {
        if let (_, Some(origin)) = self.lookup(offset(&error)) {
            return error.context(format!(
                "{} (defined at {})",
                origin.site, origin.definition
            ));
        }
        error
    }

    pub fn original(&self, pos: usize) -> usize {
        self.lookup(pos).0
    }

    pub(super) fn coverage_site(&self, pos: usize) -> Option<usize> {
        let (original, origin) = self.lookup(pos);
        if let Some(origin) = origin {
            // Appended helpers occupy no range in the input. Executing a
            // shared body says nothing about which caller reached it.
            if origin.replaced.is_empty() {
                if let Some(&call) = self.nested_calls.get(&pos) {
                    return Some(call);
                }
                // Retain the definition fallback for an unused macro and
                // the single site for a pipeline's private implementation.
                return (origin.site.start == origin.definition.start).then_some(origin.site.start);
            }
        }
        Some(original)
    }
}

fn fresh(src: &str, quoted: &BTreeSet<Cow<'_, str>>, index: usize) -> String {
    let mut name = format!("$__watt_{index}");
    // Keep the historical raw reservation and also reserve decoded names.
    // This includes references so an unresolved name cannot capture a helper.
    while src.contains(&name) || quoted.contains(&name[1..]) {
        name.push('_');
    }
    name
}

// Most instruction heads are opcodes. Only decode potential macro calls.
fn macro_identifier(raw: &str) -> Option<Cow<'_, str>> {
    raw.strip_prefix('$')?;
    identifier_key(raw)
}

fn check_helper_index(src: &str, id: &Form<'_>, helpers: &std::ops::Range<usize>) -> Result<()> {
    ensure!(
        super::index(id.text).is_none_or(|index| !helpers.contains(&index)),
        Located(
            id.start,
            format!(
                "{}: function index cannot select a generated helper near byte {}",
                id.span(src),
                id.start
            )
        )
    );
    Ok(())
}

// Inspect the original operands before appending functions. An otherwise
// unresolved numeric reference must still fail after source expansion.
fn check_helper_references(
    src: &str,
    form: &Form<'_>,
    helpers: &std::ops::Range<usize>,
) -> Result<()> {
    match form.head() {
        "start" => {
            if let Some(id) = form.children.get(1) {
                check_helper_index(src, id, helpers)?;
            }
        }
        "elem" => {
            // Selectors, offsets and expression items are nested forms.
            for id in form.children[1..]
                .iter()
                .filter(|id| id.children.is_empty())
            {
                check_helper_index(src, id, helpers)?;
            }
        }
        _ => {}
    }
    for pair in form.children.windows(2) {
        if matches!(pair[0].text, "call" | "return_call" | "ref.func") {
            check_helper_index(src, &pair[1], helpers)?;
        }
    }
    for child in form
        .children
        .iter()
        .filter(|child| !child.children.is_empty())
    {
        check_helper_references(src, child, helpers)?;
    }
    Ok(())
}

fn pure(f: &Form<'_>) -> bool {
    // Whitelist total operations. A call, memory read or possibly trapping
    // division could make stage reordering observable.
    f.children.iter().skip(1).all(|n| {
        if n.children.is_empty() {
            n.text.starts_with('$') || n.text.parse::<i32>().is_ok() || total(n.text)
        } else {
            total(n.head()) && pure(n)
        }
    })
}

fn total(op: &str) -> bool {
    matches!(
        op,
        "param"
            | "result"
            | "local"
            | "i32"
            | "local.get"
            | "i32.const"
            | "i32.add"
            | "i32.sub"
            | "i32.mul"
            | "i32.eq"
            | "i32.ne"
            | "i32.eqz"
            | "i32.gt_s"
            | "i32.lt_s"
            | "i32.ge_s"
            | "i32.le_s"
    )
}

// The compiler would interpret a registered name as an unnamed type use.
// Reserve a common prefix for the emitted bindings only. In particular,
// never substitute in a stage name, even if it looks like a local.
fn pipeline_prefix(root: &Form<'_>, fuse: bool, count: usize) -> String {
    let mut occupied = BTreeSet::new();
    for name in root
        .children
        .iter()
        .filter(|f| f.semantic_declaration())
        .filter_map(|f| identifier_key(f.children.get(1)?.text))
    {
        let bare = name.trim_start_matches('_');
        let used = if fuse {
            matches!(bare, "index" | "x")
        } else {
            bare.strip_prefix(['k', 'v']).is_some_and(|suffix| {
                suffix.len() <= 2
                    && suffix
                        .parse::<usize>()
                        .is_ok_and(|i| i < count && suffix == i.to_string())
            })
        };
        if bare == "acc" || used {
            occupied.insert(name.len() - bare.len());
        }
    }
    let mut prefix = String::new();
    while occupied.contains(&prefix.len()) {
        prefix.push('_');
    }
    prefix
}

fn pipeline(root: &Form<'_>, node: &Form<'_>, name: &str, fuse: bool) -> Result<String> {
    let [_, input, filter, map, reduce] = node.children.as_slice() else {
        anyhow::bail!("expected pipeline input, filter, map and reduce");
    };
    ensure!(
        input.head() == "values" && (2..=65).contains(&input.children.len()),
        "expected 1..64 i32 values"
    );
    let values = input.children[1..]
        .iter()
        .map(|n| n.text.parse::<i32>())
        .collect::<Result<Vec<_>, _>>()?;
    let mut stages = Vec::new();
    for (stage, kind) in [(filter, "filter"), (map, "map"), (reduce, "reduce")] {
        ensure!(
            stage.head() == kind && stage.children.len() == 2,
            "expected {kind} function"
        );
        let id = stage.children[1].text;
        ensure!(
            id.starts_with('$') && id.len() <= 256,
            "expected a stage identifier"
        );
        let f = root
            .children
            .iter()
            .find(|f| {
                f.head() == "func"
                    && f.children
                        .get(1)
                        .is_some_and(|n| same_identifier(n.text, id))
            })
            .context("unknown pipeline stage")?;
        let types = |head| {
            f.function_header()
                .filter(|n| n.head() == head)
                .flat_map(|group| {
                    group
                        .children
                        .iter()
                        .skip(1)
                        .filter(|n| !n.text.starts_with('$'))
                })
                .map(|n| n.text)
                .collect::<Vec<_>>()
        };
        let count = if kind == "reduce" { 2 } else { 1 };
        ensure!(
            types("param") == vec!["i32"; count] && types("result") == ["i32"],
            "invalid {kind} signature at {id}"
        );
        ensure!(
            !fuse || pure(f),
            "UNSAFE_FUSION at {id}: effects or traps are possible"
        );
        stages.push(id);
    }
    let (keep, transform, sum) = (stages[0], stages[1], stages[2]);
    let local = format!("${}", pipeline_prefix(root, fuse, values.len()));
    let acc = format!("{local}acc");
    let mut out = format!("(func {name} (result i32) (local {acc} i32)");
    if fuse {
        let index = format!("{local}index");
        let x = format!("{local}x");
        out.push_str(&format!(
            " (local {index} i32) (local {x} i32) (loop {local}again "
        ));
        // Literal sources need no memory or data segment. Select one input
        // per iteration. No filtered or mapped array survives fusion.
        for (i, v) in values.iter().enumerate() {
            out.push_str(&format!(
                "(if (i32.eq (local.get {index}) (i32.const {i})) \
                 (then (local.set {x} (i32.const {v})))) "
            ));
        }
        out.push_str(&format!(
            "(if (call {keep} (local.get {x})) (then (local.set {acc} \
             (call {sum} (local.get {acc}) (call {transform} (local.get {x})))))) \
             (br_if {local}again (i32.lt_u (local.tee {index} \
             (i32.add (local.get {index}) (i32.const 1))) (i32.const {}))))",
            values.len()
        ));
    } else {
        for i in 0..values.len() {
            out.push_str(&format!(" (local {local}k{i} i32) (local {local}v{i} i32)"));
        }
        for (i, v) in values.iter().enumerate() {
            out.push_str(&format!(
                " (local.set {local}k{i} (call {keep} (i32.const {v})))"
            ));
        }
        for (i, v) in values.iter().enumerate() {
            out.push_str(&format!(
                " (if (local.get {local}k{i}) (then (local.set {local}v{i} \
                 (call {transform} (i32.const {v})))))"
            ));
        }
        for i in 0..values.len() {
            out.push_str(&format!(
                " (if (local.get {local}k{i}) (then (local.set {acc} \
                 (call {sum} (local.get {acc}) (local.get {local}v{i})))))"
            ));
        }
    }
    out.push_str(&format!(" (local.get {acc}))"));
    Ok(out)
}

// TODO WATT-044 Evaluate named scalar literals against existing WATT features and require unchanged constant instructions.
pub fn lower(src: &str, fuse: bool) -> Result<Expansion> {
    lower_input(src.into(), fuse)
}

pub(crate) fn lower_input(input: super::Input<'_>, fuse: bool) -> Result<Expansion> {
    let src = input.text();
    let mut result = Expansion {
        text: src.to_owned(),
        origins: vec![],
        nested_calls: BTreeMap::new(),
    };
    if !src.contains("macro") && !src.contains("pipeline") {
        return Ok(result);
    }
    ensure!(src.len() <= 4 << 20, "expansion input too large");
    // Use the editor's complete parse, including the original tokens. Quoted
    // references can reserve helper names even when they are not definitions.
    let (fresh_tokens, fresh_root, fresh_positions);
    let (tokens, root, positions) = match (input.root, input.editor) {
        (Some(root), Some((tokens, positions))) => (tokens, root, positions),
        _ => {
            fresh_tokens = lex(src)?;
            fresh_root = tree(src, &fresh_tokens, "module")?;
            fresh_positions = super::Positions::new(src);
            (fresh_tokens.as_slice(), &fresh_root, &fresh_positions)
        }
    };
    let quoted = tokens
        .iter()
        .filter(|t| t.kind == TokenKind::Id && t.src(src).starts_with("$\""))
        .filter_map(|t| t.id(src).ok())
        .collect();
    let mut defs = BTreeMap::new();
    let mut changes = vec![];
    let mut helpers = vec![];
    for def in root.children.iter().filter(|n| n.head() == "macro") {
        ensure!(helpers.len() < 1024, "expansion limit exceeded");
        let id = def.children.get(1).context("missing macro name")?;
        ensure!(
            id.text.starts_with('$')
                && def
                    .children
                    .iter()
                    .all(|n| !matches!(n.head(), "import" | "export" | "test")),
            "expected a private macro"
        );
        let name = fresh(src, &quoted, helpers.len());
        // The helper replaces this token, so WAT validation after expansion
        // cannot diagnose a malformed declaration, even if it is unused.
        let binding = identifier_key(id.text).with_context(|| {
            Located(
                id.start,
                format!("invalid macro name near byte {}", id.start),
            )
        })?;
        let range = positions.form_span(def);
        ensure!(
            defs.insert(binding, (name.clone(), range.clone()))
                .is_none(),
            Located(id.start, format!("duplicate macro near byte {}", id.start))
        );
        let suffix = &src[id.start + id.text.len()..range.end];
        helpers.push((range.clone(), format!("(func {name}{suffix}"), Vec::new()));
        changes.push(Change {
            site: range.clone(),
            definition: range,
            replacement: def
                .text
                .char_indices()
                .map(|(index, c)| {
                    if newline_at(def.text.as_bytes(), index) {
                        c
                    } else {
                        ' '
                    }
                })
                .collect(),
        });
    }
    // Resolve macro calls in helper bodies after collecting all names, so
    // forward references work without recursive text substitution.
    let mut nested_sites = BTreeMap::new();
    for (definition, helper, sites) in &mut helpers {
        let def = root
            .children
            .iter()
            .find(|f| f.start == definition.start)
            .unwrap();
        let mut stack = vec![def];
        let mut calls = Vec::new();
        let shift = helper.len() as isize - definition.end as isize;
        while let Some(node) = stack.pop() {
            if let Some((name, target)) =
                macro_identifier(node.head()).and_then(|key| defs.get(&key))
            {
                let call = &node.children[0];
                nested_sites
                    .entry(target.start)
                    .or_insert_with(|| positions.form_span(call));
                let start = call.start.saturating_add_signed(shift);
                calls.push((start..start + call.text.len(), name, call.start));
            }
            stack.extend(
                node.children
                    .iter()
                    .rev()
                    .filter(|n| !n.children.is_empty()),
            );
        }
        // Emit in source order so each offset includes the actual lengths
        // of earlier replacements, including escaped macro identifiers.
        if !calls.is_empty() {
            let mut out = String::with_capacity(helper.len());
            let mut copied = 0;
            for (range, name, original) in calls {
                out.push_str(&helper[copied..range.start]);
                sites.push((out.len(), original));
                out.push_str("call ");
                out.push_str(name);
                copied = range.end;
            }
            out.push_str(&helper[copied..]);
            *helper = out;
        }
    }
    let mut nodes: Vec<_> = root
        .children
        .iter()
        .filter(|n| n.head() == "func")
        .collect();
    let mut generated = 0;
    while let Some(node) = nodes.pop() {
        ensure!(changes.len() < 1024, "expansion limit exceeded");
        if node.head() == "pipeline" {
            let name = fresh(src, &quoted, helpers.len());
            let site = positions.form_span(node);
            let helper = pipeline(root, node, &name, fuse)
                .with_context(|| Located(site.start, format!("{site} near byte {}", site.start)))?;
            generated += helper.len();
            ensure!(generated <= 4 << 20, "expanded source too large");
            helpers.push((site.clone(), helper, Vec::new()));
            changes.push(Change {
                site: site.clone(),
                definition: site,
                replacement: format!("(call {name})"),
            });
        } else {
            if let Some((name, def)) = macro_identifier(node.head()).and_then(|key| defs.get(&key))
            {
                changes.push(Change {
                    site: positions.form_span(&node.children[0]),
                    definition: def.clone(),
                    replacement: format!("call {name}"),
                });
            }
            nodes.extend(node.children.iter().filter(|c| !c.children.is_empty()));
        }
    }
    let end = root.start + root.text.len() - 1;
    changes.sort_by_key(|c| c.site.start);
    let mut pos = 0;
    result.text.clear();
    for change in changes {
        result.text.push_str(&src[pos..change.site.start]);
        let start = result.text.len();
        result.text.push_str(&change.replacement);
        pos = change.site.end;
        result.origins.push(Origin {
            generated: start..result.text.len(),
            replaced: change.site.start..change.site.end,
            site: change.site,
            definition: change.definition,
        });
    }
    result.text.push_str(&src[pos..end]);
    if !helpers.is_empty() {
        let declared = root
            .children
            .iter()
            .filter(|f| {
                f.head() == "func"
                    || (matches!(f.head(), "import" | "import-source")
                        && f.children.get(3).is_some_and(|ty| ty.head() == "func"))
            })
            .count()
            + root.specialized_functions().count();
        for field in root.children.iter().filter(|f| f.head() == "export") {
            if let [_, _, target] = field.children.as_slice() {
                if let [kind, id] = target.children.as_slice() {
                    ensure!(
                        kind.text != "func" || super::index(id.text).is_none_or(|n| n < declared),
                        Located(
                            id.start,
                            format!(
                                "{}: cannot export generated helper near byte {}",
                                id.span(src),
                                id.start
                            )
                        )
                    );
                }
            }
        }
        check_helper_references(src, root, &(declared..declared + helpers.len()))?;
    }
    for (definition, helper, sites) in helpers {
        let start = result.text.len();
        result.text.push('\n');
        for (offset, original) in sites {
            result
                .nested_calls
                .insert(result.text.len() + offset, original);
        }
        result.text.push_str(&helper);
        result.origins.push(Origin {
            generated: start..result.text.len(),
            site: result
                .origins
                .iter()
                .find(|o| {
                    o.definition.start == definition.start && o.site.start != definition.start
                })
                .map(|o| o.site.clone())
                // Preserve the established direct call site when one exists.
                .or_else(|| nested_sites.remove(&definition.start))
                .unwrap_or_else(|| definition.clone()),
            definition,
            replaced: end..end,
        });
    }
    result.text.push_str(&src[end..]);
    ensure!(result.text.len() <= 4 << 20, "expanded source too large");
    Ok(result)
}
