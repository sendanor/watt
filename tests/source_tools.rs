mod common;
#[path = "common/file_uri.rs"]
mod file_uri;
use common::Project;
use serde_json::{json, Value};
use std::io::Write;
use std::process::{Command, Stdio};

const MAIN: &str = include_str!("../examples/source/main.wat");
const DOC: &str = include_str!("../examples/source/docs.watt");
const MAC: &str = include_str!("../examples/source/macro.watt");
const PIPE: &str = include_str!("../examples/source/pipeline.watt");
const TOOL: &str = include_str!("../examples/source/edit.watt");
const SELECT: &str = r#"(select (export "main") (descendant (op i32.add)) (operand 1) (where (op i32.const) (value 2)))"#;

fn parse(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_else(|e| panic!("{e}: {text}"))
}

fn lint_simd_batch(p: &Project, files: &[&str]) -> Vec<Value> {
    let mut args = vec![
        "lint",
        "--batch",
        "--simd-hints",
        "--json",
        "--strict",
        "--",
    ];
    args.extend_from_slice(files);
    // The highest exit status can be zero only if every file succeeds.
    let reports: Vec<_> = p.cli(&args, 0).lines().map(parse).collect();
    assert_eq!(reports.len(), files.len());
    for (report, file) in reports.iter().zip(files) {
        assert_eq!(report["file"], *file);
    }
    reports
}

#[test]
fn opt_in_simd_hints_preserve_lint_verdicts_and_original_spans() {
    let p = Project::new("simd-lint");
    let file = "./src/quad.wat";
    let source = r#"(module
  (func $quad (param $k i32) (param $a i32) (param $b i32) (param $c i32) (param $d i32)
    (result i32 i32 i32 i32) (local $w i32) (local $x i32) (local $y i32) (local $z i32)
    (; θ ;) (local.set $w (i32.add (local.get $a) (local.get $k)))
    (local.set $x (i32.add (local.get $b) (local.get $k)))
    (local.set $y (i32.add (local.get $c) (local.get $k)))
    (local.set $z (i32.add (local.get $d) (local.get $k)))
    local.get $w local.get $x local.get $y local.get $z))"#
        .replace('\n', "\r\n");
    p.put(file, &source);
    let plain = parse(&p.cli(&["lint", file, "--strict", "--json"], 0));
    assert!(plain.get("hints").is_none());
    let options = ["lint", file, "--simd-hints", "--json", "--strict"];
    let mut report = parse(&p.cli(&options, 0));
    let hints = report.as_object_mut().unwrap().remove("hints").unwrap();
    assert_eq!(report, plain);
    let start = source.find("(local.set $w").unwrap();
    let end = source.find("\r\n    local.get $w").unwrap();
    assert_eq!(hints.as_array().unwrap().len(), 1);
    let hint = &hints[0];
    assert_eq!(hint["file"], file);
    assert_eq!(hint["code"], "SIMD_I32_QUAD");
    assert_eq!(hint["op"], "i32.add");
    assert_eq!(hint["lanes"], 4);
    assert_eq!(
        hint["span"],
        json!({"start":start,"end":end,"line":4,"column":13})
    );
    let message = hint["message"].as_str().unwrap();
    assert!(message.contains("i32x4.add") && message.contains("packing"));
    assert_eq!(
        p.cli(&["lint", file, "--simd-hints"], 0),
        format!("{file}:4:13 SIMD_I32_QUAD {message} [{start},{end})\n")
    );
    assert_eq!(p.read(file), source.as_bytes());

    p.put(file, &source.replace("local.get $d", "local.get $w"));
    assert_eq!(parse(&p.cli(&options, 0))["hints"], json!([]));
    p.put(
        file,
        &source.replace("local.get $z))", "local.get $z i32.const 0 i32.add))"),
    );
    let warning = parse(&p.cli(&options, 1));
    assert_eq!(warning["hints"], hints);
    assert_eq!(warning["diagnostics"][0]["code"], "REDUNDANT_ADD_ZERO");
    p.put(
        file,
        &source.replace("local.get $z))", "local.get $z drop))"),
    );
    let invalid = parse(&p.cli(&options, 1));
    assert_eq!(invalid["hints"], json!([]));
    assert_eq!(invalid["diagnostics"][0]["code"], "INVALID_SOURCE");
    for extra in [
        &["--simd-hints"][..],
        &["--style"],
        &["--source-only"],
        &["--external", "refs.wat"],
        &["--format", "tasks"],
    ] {
        p.cli(&[&options[..], extra].concat(), 2);
    }
}

#[test]
fn arithmetic_hints_keep_wider_lane_results_separate_and_in_order() {
    let p = Project::new("simd-lane-types");
    let file = "lanes.wat";
    let args = ["lint", file, "--simd-hints", "--json", "--strict"];
    for (ty, count, code, vector, bit_type) in [
        ("i64", 2, "SIMD_I64_PAIR", "i64x2.add", None),
        ("f32", 4, "SIMD_F32_QUAD", "f32x4.add", Some("i32")),
        ("f64", 2, "SIMD_F64_PAIR", "f64x2.add", Some("i64")),
    ] {
        let params = (0..count)
            .map(|i| format!("(param $input{i} {ty})"))
            .collect::<Vec<_>>()
            .join(" ");
        let locals = (0..count)
            .map(|i| format!("(local $lane{i} {ty})"))
            .collect::<Vec<_>>()
            .join(" ");
        let op = format!("{ty}.add");
        let body = (0..count)
            .map(|i| format!("(local.set $lane{i} ({op} (local.get $input{i}) (local.get $base)))"))
            .collect::<Vec<_>>()
            .join("\r\n    ");
        let lanes = (0..count)
            .map(|i| format!("(local.get $lane{i})"))
            .collect::<Vec<_>>();
        let results = vec![ty; count];
        let fixture = |results: &[&str], body: &str, tail: &str| {
            let results = results.join(" ");
            format!(
                "(module (func $quad (param $base {ty}) {params} (result {results})\r\n    {locals}\r\n    (; λ ;) {body}\r\n    {tail}))"
            )
        };
        let ordered = lanes.join(" ");
        let source = fixture(&results, &body, &ordered);
        p.put(file, &source);
        let plain = parse(&p.cli(&["lint", file, "--json", "--strict"], 0));
        let mut report = parse(&p.cli(&args, 0));
        let hints = report.as_object_mut().unwrap().remove("hints").unwrap();
        assert_eq!(report, plain);
        assert!(plain.get("hints").is_none());
        assert_eq!(hints.as_array().unwrap().len(), 1);
        let hint = &hints[0];
        assert_eq!(hint["code"], code);
        assert_eq!(hint["file"], file);
        assert_eq!(hint["op"], op);
        assert_eq!(hint["lanes"], count);
        let start = source.find(&body).unwrap();
        let end = start + body.len();
        assert_eq!(
            hint["span"],
            json!({"line":3,"column":13,"start":start,"end":end})
        );
        let message = hint["message"].as_str().unwrap();
        assert!(message.contains(vector) && message.contains("lane mapping"));
        if bit_type.is_some() {
            for term in [
                "NaN payload bits",
                "operand order",
                "signed zero",
                "reassociate",
            ] {
                assert!(message.contains(term), "{message}");
            }
        } else {
            assert!(message.contains("modular arithmetic"));
        }
        assert_eq!(
            p.cli(&["lint", file, "--simd-hints", "--strict"], 0),
            format!("{file}:3:13 {code} {message} [{start},{end})\n")
        );
        assert_eq!(p.read(file), source.as_bytes());

        let flat = (0..count)
            .map(|i| format!("local.get $lane{i}"))
            .collect::<Vec<_>>()
            .join(" ");
        p.put(file, &fixture(&results, &body, &flat));

        let mut reversed = lanes.clone();
        reversed.swap(0, 1);
        let reduction = lanes[1..]
            .iter()
            .fold(lanes[0].clone(), |sum, lane| format!("({op} {sum} {lane})"));
        let dependent = body.replace("(local.get $input1)", "(local.get $lane0)");
        let mut negatives = vec![
            (
                "reversed.wat",
                fixture(&results, &body, &reversed.join(" ")),
            ),
            ("reduction.wat", fixture(&[ty], &body, &reduction)),
            ("dependent.wat", fixture(&results, &dependent, &ordered)),
            (
                "mixed.wat",
                fixture(
                    &results,
                    &body.replacen(&op, &format!("{ty}.sub"), 1),
                    &ordered,
                ),
            ),
            (
                "prefixed.wat",
                fixture(&results, &format!("nop {body}"), &ordered),
            ),
        ];
        if let Some(bit_type) = bit_type {
            let mut observed = lanes.clone();
            observed[0] = format!("({bit_type}.reinterpret_{ty} {})", observed[0]);
            let mut observed_results = results.clone();
            observed_results[0] = bit_type;
            negatives.push((
                "observed.wat",
                fixture(&observed_results, &body, &observed.join(" ")),
            ));
        }
        let mut files = vec![file];
        for (negative, changed) in &negatives {
            p.put(negative, changed);
            files.push(*negative);
        }
        let reports = lint_simd_batch(&p, &files);
        assert_eq!(reports[0]["hints"], hints);
        for (report, (negative, changed)) in reports[1..].iter().zip(&negatives) {
            assert_eq!(report["hints"], json!([]), "{negative}: {changed}");
        }

        let wrong_type = source.replace(&format!("(param $input1 {ty})"), "(param $input1 i32)");
        p.put(file, &wrong_type);
        let invalid = parse(&p.cli(&args, 1));
        assert_eq!(invalid["hints"], json!([]));
        assert_eq!(invalid["diagnostics"][0]["code"], "INVALID_SOURCE");
    }
}

#[test]
fn contiguous_load_hints_require_the_exact_address_sequence() {
    let p = Project::new("simd-loads");
    let file = "reads.wat";
    let source = include_str!("simd-reads.wat.txt");
    p.put(file, source);
    let args = ["lint", file, "--strict", "--simd-hints", "--json"];
    let report = parse(&p.cli(&args, 0));
    let hints = report["hints"].as_array().unwrap();
    assert_eq!(hints.len(), 1);
    assert_eq!(hints[0]["code"], "SIMD_I32_LOAD_QUAD");
    assert_eq!(hints[0]["op"], "i32.load");
    assert_eq!(hints[0]["lanes"], 4);
    assert_eq!(hints[0]["file"], file);
    assert_eq!(
        hints[0]["span"],
        json!({
            "line":5,"column":13,
            "start":source.find("(local.set $a").unwrap(),
            "end":source.find("\n    local.get $a").unwrap()
        })
    );
    assert_eq!(p.read(file), source.as_bytes());
    p.put("overlap.wat", &source.replace("offset=8", "offset=4"));
    p.put("gap.wat", &source.replace("offset=8", "offset=9"));
    for report in lint_simd_batch(&p, &["overlap.wat", "gap.wat"]) {
        assert_eq!(report["hints"], json!([]));
    }
}

#[test]
fn store_advice_requires_every_byte_to_fit_on_the_first_call() {
    let p = Project::new("simd-writes");
    let file = "writes.wat";
    let source = include_str!("simd-writes.wat.txt");
    let args = ["lint", file, "--strict", "--json", "--simd-hints"];
    p.put(file, source);
    let plain = parse(&p.cli(&args[..4], 0));
    let mut report = parse(&p.cli(&args, 0));
    let hints = report.as_object_mut().unwrap().remove("hints").unwrap();
    assert_eq!(report, plain);
    assert_eq!(hints.as_array().unwrap().len(), 1);
    assert_eq!(hints[0]["code"], "SIMD_I32_STORE_QUAD");
    assert_eq!(hints[0]["op"], "i32.store");
    assert_eq!(
        hints[0]["span"]["start"],
        source.find("(i32.store").unwrap()
    );
    assert_eq!(hints[0]["span"]["end"], source.trim_end().len() - 2);
    let partial = source.replace("65520", "65521");
    let overlap = source.replace("offset=12", "offset=10");
    p.put("partial.wat", &partial);
    p.put("overlap.wat", &overlap);
    for report in lint_simd_batch(&p, &["partial.wat", "overlap.wat"]) {
        assert_eq!(report["hints"], json!([]));
    }
    assert_eq!(p.read("partial.wat"), partial.as_bytes());
    assert_eq!(p.read("overlap.wat"), overlap.as_bytes());
}

#[test]
fn narrow_store_advice_requires_exact_ranges_and_modular_lanes() {
    let p = Project::new("simd-narrow-stores");
    let file = "narrow.wat";
    for (bits, width, count, code, vector) in [
        (8, 1, 16, "SIMD_I8_STORE_GROUP", "i8x16"),
        (16, 2, 8, "SIMD_I16_STORE_GROUP", "i16x8"),
    ] {
        let op = format!("i32.store{bits}");
        let stores: Vec<_> = (0..count)
            .map(|lane| {
                let value = if lane % 2 == 0 { "$a" } else { "$b" };
                format!(
                    "({op} offset={} (i32.const 65520) (local.get {value}))",
                    lane * width
                )
            })
            .collect();
        let body = stores.join("\r\n    ");
        let source = format!(
            "(module (memory 1 1)\r\n  (func (param $a i32) (param $b i32)\r\n    (; λ ;) {body}\r\n    (nop)))"
        );
        let last = stores.last().unwrap();
        let last_offset = format!("offset={}", (count - 1) * width);
        let cases = [
            ("implicit.wat", source.replacen(" offset=0", "", 1)),
            ("partial.wat", source.replace("65520", "65521")),
            (
                "overlap.wat",
                source.replace(&last_offset, &format!("offset={}", (count - 2) * width)),
            ),
            (
                "gap.wat",
                source
                    .replace("65520", "64")
                    .replace(&last_offset, &format!("offset={}", count * width)),
            ),
            (
                "mixed.wat",
                source.replace(last, &last.replacen(&op, "i32.store", 1)),
            ),
            ("short.wat", source.replace(last, "")),
            (
                "dynamic.wat",
                source.replace("(i32.const 65520)", "(local.get $a)"),
            ),
            (
                "readback.wat",
                source.replace(
                    last,
                    &last.replace("(local.get $b)", "(i32.load8_u (i32.const 65520))"),
                ),
            ),
            (
                "interrupted.wat",
                source.replace(
                    last,
                    &format!("(i32.store (i32.const 0) (i32.const 1)) {last}"),
                ),
            ),
            (
                "multiple.wat",
                source.replace("(memory 1 1)", "(memory 1 1) (memory 1)"),
            ),
        ];
        p.put(file, &source);
        let plain = parse(&p.cli(&["lint", file, "--json", "--strict"], 0));
        let mut files = vec![file];
        for (path, changed) in &cases {
            p.put(path, changed);
            files.push(*path);
        }
        let mut reports = lint_simd_batch(&p, &files);
        let mut report = reports.remove(0);
        let hints = report.as_object_mut().unwrap().remove("hints").unwrap();
        assert_eq!(report, plain);
        assert!(plain.get("hints").is_none());
        assert_eq!(hints.as_array().unwrap().len(), 1);
        let hint = &hints[0];
        let start = source.find(&stores[0]).unwrap();
        let end = start + body.len();
        assert_eq!(hint["file"], file);
        assert_eq!(hint["code"], code);
        assert_eq!(hint["op"], op);
        assert_eq!(hint["lanes"], count);
        assert_eq!(
            hint["span"],
            json!({"line":3,"column":13,"start":start,"end":end})
        );
        let message = hint["message"].as_str().unwrap();
        for term in [
            format!("low {bits} bits"),
            format!("{vector}.replace_lane"),
            format!("{vector}.splat"),
            "address order".into(),
            "v128.store".into(),
            "same base and first offset".into(),
            "16 bytes fit initial memory".into(),
            "Avoid saturation".into(),
            "Measure packing cost".into(),
        ] {
            assert!(message.contains(&term), "{message}");
        }
        assert_eq!(
            p.cli(&["lint", file, "--simd-hints", "--strict"], 0),
            format!("{file}:3:13 {code} {message} [{start},{end})\n")
        );
        assert_eq!(p.read(file), source.as_bytes());
        assert_eq!(reports[0]["hints"].as_array().unwrap().len(), 1);
        assert_eq!(reports[0]["hints"][0]["code"], code);
        for (item, (path, changed)) in reports[1..].iter().zip(&cases[1..]) {
            assert_eq!(item["hints"], json!([]), "{path}: {changed}");
            assert_eq!(p.read(path), changed.as_bytes());
        }

        p.put(file, &source.replace("(param $b i32)", "(param $b i64)"));
        let invalid = parse(&p.cli(&["lint", file, "--simd-hints", "--json", "--strict"], 1));
        assert_eq!(invalid["hints"], json!([]));
        assert_eq!(invalid["diagnostics"][0]["code"], "INVALID_SOURCE");
    }
}

#[test]
fn array_update_advice_requires_an_exact_in_bounds_loop() {
    let p = Project::new("simd-array-update");
    let file = "array.wat";
    let source = r#"(module (memory 1 1)
  (func (result i32) (local $p i32)
    (local.set $p (i32.const 16))
    (; λ ;) (loop $again
      (i32.store (local.get $p) (i32.add (i32.load (local.get $p)) (i32.const -3)))
      (local.set $p (i32.add (local.get $p) (i32.const 4)))
      (br_if $again (i32.lt_u (local.get $p) (i32.const 64))))
    local.get $p))"#
        .replace('\n', "\r\n");
    let anonymous = source
        .replace("(loop $again", "(loop")
        .replace("br_if $again", "br_if 0");
    let no_result = anonymous
        .replace(" (result i32)", "")
        .replace("\r\n    local.get $p", "");
    let cases = [
        ("anonymous.wat", anonymous),
        ("void.wat", no_result.clone()),
        ("exit.wat", no_result.replace("br_if 0", "br_if 1")),
        ("tail.wat", source.replace("i32.const 64", "i32.const 60")),
        ("empty.wat", source.replace("i32.const 64", "i32.const 16")),
        (
            "out-of-bounds.wat",
            source.replace("i32.const 64", "i32.const 65552"),
        ),
        (
            "wrap.wat",
            source
                .replace("i32.const 16", "i32.const 0xfffffff0")
                .replace("i32.const 64", "i32.const 0"),
        ),
        (
            "other-base.wat",
            source
                .replace("(local $p i32)", "(local $p i32) (local $other i32)")
                .replace("i32.load (local.get $p)", "i32.load (local.get $other)"),
        ),
        (
            "memarg.wat",
            source.replace(
                "i32.load (local.get $p)",
                "i32.load offset=4 (local.get $p)",
            ),
        ),
        ("stride.wat", source.replace("i32.const 4", "i32.const 8")),
        ("signed.wat", source.replace("i32.lt_u", "i32.lt_s")),
        (
            "identity.wat",
            source.replace("i32.const -3", "i32.const 0"),
        ),
        (
            "effect.wat",
            source.replace(
                "(br_if $again",
                "(i32.store8 (i32.const 0) (i32.const 1)) (br_if $again",
            ),
        ),
        (
            "multiple.wat",
            source.replace("(memory 1 1)", "(memory 1 1) (memory 1 1)"),
        ),
    ];
    p.put(file, &source);
    let mut files = vec![file];
    for (name, changed) in &cases {
        p.put(name, changed);
        files.push(*name);
    }
    let plain = parse(&p.cli(&["lint", file, "--json", "--strict"], 0));
    let mut reports = lint_simd_batch(&p, &files);
    let mut report = reports.remove(0);
    let hints = report.as_object_mut().unwrap().remove("hints").unwrap();
    assert_eq!(report, plain);
    assert!(plain.get("hints").is_none());
    assert_eq!(hints.as_array().unwrap().len(), 1);
    let hint = &hints[0];
    assert_eq!(hint["file"], file);
    assert_eq!(hint["code"], "SIMD_I32_ARRAY_ADD");
    assert_eq!(hint["op"], "i32.add");
    assert_eq!(hint["lanes"], 4);
    assert_eq!(
        hint["span"],
        json!({
            "line":4,
            "column":13,
            "start":source.find("(loop $again").unwrap(),
            "end":source.find("\r\n    local.get $p").unwrap()
        })
    );
    let message = hint["message"].as_str().unwrap();
    for term in [
        "whole vectors",
        "v128.load",
        "i32x4.add",
        "v128.store",
        "wrapping arithmetic",
        "final cursor",
        "Measure",
    ] {
        assert!(message.contains(term), "{message}");
    }
    assert_eq!(
        p.cli(&["lint", file, "--simd-hints", "--strict"], 0),
        format!(
            "{file}:4:13 SIMD_I32_ARRAY_ADD {message} [{},{})\n",
            hint["span"]["start"], hint["span"]["end"]
        )
    );
    assert_eq!(p.read(file), source.as_bytes());
    for item in &reports[..2] {
        assert_eq!(item["hints"].as_array().unwrap().len(), 1);
        assert_eq!(item["hints"][0]["code"], "SIMD_I32_ARRAY_ADD");
    }
    for (item, (path, changed)) in reports[2..].iter().zip(&cases[2..]) {
        assert_eq!(item["hints"], json!([]), "{path}: {changed}");
        assert_eq!(p.read(path), changed.as_bytes());
    }
}

fn request(revision: &Value, id: &str, old: &str, value: &str) -> Value {
    json!({"revision":revision,"edits":[{"id":id,"old":old,"value":value}]})
}

#[test]
fn module_bindings_preserve_export_order_and_distinguish_quoted_numbers() {
    let p = Project::new("module-bindings");
    let source = r#"(module
  (type $wide (func (result i64)))
  (type $"\30" (func (param i32) (result i32)))
  (func (type 0) i64.const 42)
  (func $copy (export "inline") (type $0) local.get 0)
  (func $"0" (type 0x0_1) local.get 0)
  (export "first" (func $"co\70y"))
  (export "anonymous" (func 0))
  (export "second" (func 0x0_1))
  (export "named" (func $0))
  (export "third" (func $copy)))"#;
    p.put("index.wat", source);
    p.cli(&["check", "index.wat"], 0);
    let view = parse(&p.cli(&["query", "index.wat"], 0));
    assert_eq!(view["diagnostics"], json!([]));
    let symbols = &view["symbols"];
    assert_eq!(symbols[0]["name"], "anonymous");
    assert_eq!(symbols[0]["results"], json!(["i64"]));
    assert_eq!(
        symbols[1]["exports"],
        json!(["inline", "first", "second", "third"])
    );
    assert_eq!(symbols[2]["exports"], json!(["named"]));
    for i in [1, 2] {
        assert_eq!(symbols[i]["params"], json!([["", "i32"]]));
        assert_eq!(symbols[i]["results"], json!(["i32"]));
    }

    let grouped = include_str!("references/recursive-signature.wat");
    p.put("group.wat", grouped);
    p.cli(&["check", "group.wat"], 0);
    let view = parse(&p.cli(&["query", "group.wat"], 0));
    assert_eq!(view["diagnostics"], json!([]));
    for i in [0, 1] {
        assert_eq!(view["symbols"][i]["params"], json!([["", "i32"]]));
        assert_eq!(view["symbols"][i]["results"], json!(["i32"]));
    }
    assert_eq!(view["symbols"][2]["results"], json!(["i64"]));
    p.put("group.wat", &grouped.replace("(type 1)", "(type 0)"));
    p.cli(&["check", "group.wat"], 2);
    let view = parse(&p.cli(&["query", "group.wat"], 0));
    assert_eq!(view["diagnostics"][0]["code"], "INVALID_SOURCE");
    assert_eq!(view["symbols"][0]["params"], json!([]));
    assert_eq!(view["symbols"][0]["results"], json!([]));

    // A broken draft retains the first type and every matching declaration.
    let draft = source
        .replace("(type $wide", "(type $0")
        .replace(r#"(func $"0""#, r#"(func $"\63opy""#);
    p.put("index.wat", &draft);
    p.cli(&["check", "index.wat"], 2);
    let view = parse(&p.cli(&["query", "index.wat"], 0));
    assert_eq!(view["diagnostics"][0]["code"], "INVALID_SOURCE");
    assert_eq!(view["symbols"][1]["results"], json!(["i64"]));
    assert_eq!(view["symbols"][2]["exports"], json!(["first", "third"]));
    assert!(p
        .cli(&["query", "index.wat", "--symbol", "first"], 2)
        .contains("ambiguous symbol"));

    // A bare dollar is incomplete. Keep its lexical links in the editor
    // without treating an empty quoted identifier as the same binding.
    for (name, bound) in [("$", true), (r#"$"""#, false)] {
        let draft = format!(
            r#"(module (type {name} (func (result i32))) (func {name} (type {name})) (export "f" (func {name})))"#
        );
        p.put("index.wat", &draft);
        p.cli(&["check", "index.wat"], 2);
        let view = parse(&p.cli(&["query", "index.wat"], 0));
        assert_eq!(view["diagnostics"][0]["code"], "INVALID_SOURCE");
        let function = &view["symbols"][0];
        assert_eq!(function["exports"] == json!(["f"]), bound);
        assert_eq!(function["results"] == json!(["i32"]), bound);
    }
}

#[test]
fn lint_resolves_local_indices_and_names_once_per_function() {
    let p = Project::new("local-references");
    let text = r#"(module
  (type $signature (func (param i32)))
  (import "env" "unused" (func))
  (func $first (type $signature)
    (local i32 i32) (local $slot i32) (local $copy i32) (local $tee i32)
    (local $"3" i32)
    local.get 0 local.set (; offset after parameters ;) 0x0_3
    (drop (local.tee $"\74ee" (local.get $"co\70y"))))
  (func $other (local $copy i32)
    ;; local.get $copy
    nop))"#;
    p.put("uses.wat", text);
    let report = parse(&p.cli(&["lint", "uses.wat", "--json", "--strict"], 1));
    let unused: Vec<_> = report["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| {
            assert_eq!(d["code"], "UNUSED_LOCAL");
            let span = &d["span"];
            &text[span["start"].as_u64().unwrap() as usize..span["end"].as_u64().unwrap() as usize]
        })
        .collect();
    assert_eq!(unused, [r#"$"3""#, "$copy"]);
    let fixed = text
        .replace(";; local.get $copy", "local.get $copy drop")
        .replace(
            "local.get 0 local.set",
            "local.get $3 drop local.get 0 local.set",
        );
    p.put("uses.wat", &fixed);
    let clean = parse(&p.cli(&["lint", "uses.wat", "--json", "--strict"], 0));
    assert_eq!(clean["diagnostics"], json!([]));
}

#[test]
fn raw_query_returns_original_bytes_after_parsing() {
    let p = Project::new("raw-query-bytes");
    let source = ";; ää\r\n(module (; 🌍\r comment ;) (func i32.unknown)) ;; no final newline";
    p.put("source.wat", source);
    let args = ["query", "source.wat", "--format", "source"];
    assert_eq!(p.cli(&args, 0), source);

    p.put("source.wat", "(module (func");
    let rejected = Command::new(env!("CARGO_BIN_EXE_watt"))
        .current_dir(&p.0)
        .args(args)
        .output()
        .unwrap();
    assert_eq!(rejected.status.code(), Some(2));
    assert!(rejected.stdout.is_empty());
}

#[test]
fn text_commands_keep_full_parser_errors_and_nesting_limits() {
    let p = Project::new("text-syntax");
    let nested = |inner: &str| format!("(module {}{inner}{})", "(".repeat(256), ")".repeat(256));
    let query = ["query", "src.watt", "--format", "source"];
    let fmt = ["fmt", "src.watt"];
    for source in [
        nested(""),
        "( (; header ;) module\r\n  (func i32.unknown))".to_owned(),
        "(interface $I)\n(test-suite $T (target $I))".to_owned(),
    ] {
        p.put("src.watt", &source);
        assert_eq!(p.cli(&query, 0), source);
        let formatted = p.cli(&fmt, 0);
        p.put("src.watt", &formatted);
        assert_eq!(p.cli(&fmt, 0), formatted);
    }
    for source in [
        nested("x"),
        "(module))".to_owned(),
        "(wrong (@x))".to_owned(),
        "(module\r(; 🍒 ;) (func".to_owned(),
        "(interface $I) (test-suite $T (target $Other))".to_owned(),
        r#"(module) (data "\q")"#.to_owned(),
    ] {
        p.put("src.watt", &source);
        let full = p.cli(&["query", "src.watt"], 2);
        let reason = full.lines().next().unwrap();
        for args in [query.as_slice(), fmt.as_slice()] {
            let result = Command::new(env!("CARGO_BIN_EXE_watt"))
                .current_dir(&p.0)
                .args(args)
                .output()
                .unwrap();
            assert_eq!(result.status.code(), Some(2), "{source}");
            assert!(result.stdout.is_empty());
            assert_eq!(
                String::from_utf8_lossy(&result.stderr).lines().next(),
                Some(reason)
            );
        }
    }
}

#[test]
fn round_trip_and_edit_operands() {
    let p = Project::new("operands");
    for source in [
        MAIN.to_owned(),
        MAIN.replace(
            "(i32.add (i32.const 1) (i32.const 2))",
            "i32.const 1 i32.const 2 i32.add",
        ),
        MAIN.replace(
            "(i32.add (i32.const 1) (i32.const 2))",
            "i32.const 1 (i32.const 2) i32.add",
        ),
    ] {
        p.put("a.wat", &source);
        assert_eq!(p.cli(&["query", "a.wat", "--format", "source"], 0), source);
        assert_eq!(p.cli(&["run", "a.wat"], 0), "3\n");
        let node = parse(&p.cli(&["query", "a.wat", "--select", SELECT], 0));
        assert_eq!(node["node"]["id"], "main/code/const/1");
        p.put(
            "p.json",
            &request(&node["revision"], "main/code/const/1", "2", "3").to_string(),
        );
        assert!(p.cli(&["patch", "a.wat", "p.json"], 0).contains("code "));
        assert_eq!(p.read("a.wat"), source.as_bytes());
        p.cli(&["patch", "a.wat", "p.json", "--write"], 0);
        assert_eq!(
            p.read("a.wat"),
            source.replace("const 2", "const 3").as_bytes()
        );
        assert_eq!(p.cli(&["run", "a.wat"], 0), "4\n");
        let old = p.read("a.wat");
        assert!(p
            .cli(&["patch", "a.wat", "p.json", "--write"], 2)
            .contains("STALE_REVISION"));
        assert_eq!(old, p.read("a.wat"));
    }
    p.put("a.wat",r#"(module (func $a (param i32) local.get 0 i32.const 2 i32.add drop local.get 0 i32.const 2 i32.add drop) (export "main" (func $a)))"#);
    for q in [
        "(select)",
        "(select () () () ())",
        &SELECT.replace("(where", "(where extra"),
        &SELECT.replace("operand 1", "operand 2"),
        SELECT,
        &SELECT.replace("value 2", "value 3"),
    ] {
        p.cli(&["query", "a.wat", "--select", q], 2);
    }
}

#[test]
fn documentation_and_test_edits_are_separate() {
    let p = Project::new("docs");
    p.put("a.watt", DOC);
    let read = || parse(&p.cli(&["query", "a.watt", "--symbol", "$double"], 0));
    let before = read();
    let mut change = request(
        &before["revision"],
        "double/doc/returns",
        "Twice the price in cents.",
        "Double.",
    );
    change["edits"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"double/test/0/expect","old":"1500","value":"1501"}));
    p.put("p", &change.to_string());
    let diff = parse(&p.cli(&["patch", "a.watt", "p", "--write", "--json"], 0));
    assert_eq!(diff["doc"].as_array().unwrap().len(), 1);
    assert_eq!(diff["test"].as_array().unwrap().len(), 1);
    assert_eq!(diff["code"], json!([]));
    assert_eq!(diff["next"], read()["revision"]);
    assert_eq!(
        p.read("a.watt"),
        DOC.replace("Twice the price in cents.", "Double.")
            .replace("expect 1500", "expect 1501")
            .as_bytes()
    );
    assert!(p.cli(&["test", "a.watt"], 1).contains("FAIL"));
    p.put("a.watt", DOC);
    for (id, old, new) in [
        ("double/test/0/arg/0", "750", "1.5"),
        ("double/code/const/0", "2", "0 drop"),
        ("double/code/const/0", "2", "4294967296"),
        ("double/test/0/expect", "5", "3"),
        ("double/doc/param/cents", "Price before doubling.", ";)"),
        (
            "double/doc/param/cents",
            "Price before doubling.",
            "line\nbreak",
        ),
        ("missing", "", ""),
    ] {
        p.put("p", &request(&before["revision"], id, old, new).to_string());
        p.cli(&["patch", "a.watt", "p", "--write"], 2);
        assert_eq!(p.read("a.watt"), DOC.as_bytes());
    }
    let edit = change["edits"][0].clone();
    change["edits"][1] = edit;
    p.put("p", &change.to_string());
    assert!(p
        .cli(&["patch", "a.watt", "p", "--write"], 2)
        .contains("overlapping edits"));
    p.cli(&["query", "a.watt", "--symbol", "missing"], 2);
}

#[test]
fn an_empty_list_in_a_draft_is_not_a_literal_edit() {
    let p = Project::new("comment-in-immediate");
    let list = "(\n ;; @coverage lines >= 100%\n )";
    let source = format!("(module (func $f (result i32) i32.const {list} i32.const 5 i32.add))\n");
    p.put("draft.watt", &source);
    let snapshot = parse(&p.cli(&["query", "draft.watt"], 0));
    let fields = snapshot["symbols"][0]["fields"].as_array().unwrap();
    assert_eq!(fields.len(), 1);
    assert_eq!(fields[0]["id"], "f/code/const/1");
    assert_eq!(fields[0]["value"], "5");
    let patch = request(&snapshot["revision"], "f/code/const/0", list, "7");
    p.put("edit.json", &patch.to_string());
    p.cli(&["patch", "draft.watt", "edit.json", "--write"], 2);
    assert_eq!(p.read("draft.watt"), source.as_bytes());
}

#[test]
fn documentation_edits_cannot_remove_a_coverage_minimum() {
    let p = Project::new("coverage-description");
    let source = r#"(module
  ;; @coverage lines >= 100%
  ;; Return the score.
  (func $score (export "score") (param i32) (result i32)
    (test $zero (args 0) (expect 17))
    (if (local.get 0)
      (then (nop)))
    (i32.const 17)))
"#
    .replace('\n', "\r\n");
    p.put("score.watt", &source);
    let report = parse(&p.cli(&["query", "score.watt"], 0));
    let revision = &report["revision"];
    let run = || p.cli(&["test", "score.watt"], 1);
    let before = run();
    assert!(
        before.contains("FAIL coverage 2/3 lines, missing [7]"),
        "{before}"
    );

    // A previous query exposed the policy as description zero. A saved patch
    // for the unchanged file must not switch off measurement.
    let policy = request(
        revision,
        "score/doc/description/0",
        "@coverage lines >= 100%",
        "Read a number.",
    );
    p.put("edit.json", &policy.to_string());
    for mode in ["--json", "--write"] {
        p.cli(&["patch", "score.watt", "edit.json", mode], 2);
        assert_eq!(p.read("score.watt"), source.as_bytes());
    }

    let prose = request(
        revision,
        "score/doc/description/1",
        "Return the score.",
        "Read the score.",
    );
    p.put("edit.json", &prose.to_string());
    p.cli(&["patch", "score.watt", "edit.json", "--write"], 0);
    assert_eq!(
        p.read("score.watt"),
        source
            .replace("Return the score.", "Read the score.")
            .as_bytes()
    );
    assert_eq!(run(), before);
}

#[test]
fn lint_policy_keeps_saved_duplicate_documentation_ordinals() {
    let p = Project::new("lint-policy-description");
    let file = "same.wat";
    let source = "(module\r\n  ;; @lint-ignore SIMD_I64_PAIR: reason\r\n  ;; Same words.\r\n  ;; Same words.\r\n  (func $f))";
    p.put(file, source);
    let report = parse(&p.cli(&["query", file], 0));
    let revision = &report["revision"];
    let fields = report["symbols"][0]["fields"].as_array().unwrap();
    let offsets: Vec<_> = source
        .match_indices("Same words.")
        .map(|(at, _)| at)
        .collect();
    assert_eq!(fields.len(), 2);
    for (i, field) in fields.iter().enumerate() {
        assert_eq!(field["id"], format!("f/doc/description/{}", i + 1));
        assert_eq!(field["value"], "Same words.");
        assert_eq!(field["span"]["start"], offsets[i]);
    }
    let removed = request(
        revision,
        "f/doc/description/0",
        "@lint-ignore SIMD_I64_PAIR: reason",
        "removed",
    );
    p.put("edit.json", &removed.to_string());
    for mode in ["--json", "--write"] {
        p.cli(&["patch", file, "edit.json", mode], 2);
        assert_eq!(p.read(file), source.as_bytes());
    }
    for (i, at) in offsets.into_iter().enumerate() {
        p.put(file, source);
        let saved = request(
            revision,
            &format!("f/doc/description/{}", i + 1),
            "Same words.",
            "Edited.",
        );
        p.put("edit.json", &saved.to_string());
        p.cli(&["patch", file, "edit.json", "--write"], 0);
        let mut expected = source.to_owned();
        expected.replace_range(at..at + "Same words.".len(), "Edited.");
        assert_eq!(p.read(file), expected.as_bytes());
    }
}

#[test]
fn quoted_parameter_docs_bind_to_the_export_without_changing_its_name() {
    let p = Project::new("external-quoted-param");
    let source = r#"(module $shop
      (func (export "price") (param $"unit price" i32) (result i32) local.get 0))"#;
    let stub = r#"(module $shop
      ;; @param {i32} $"unit price" Price in cents.
      (func $price (param $"unit\20price" i32) (result i32)))"#;
    p.put("price.wat", source);
    let args = [
        "doc",
        "price.wat",
        "--external",
        "docs.wat",
        "--json",
        "--strict",
    ];
    p.put("docs.wat", stub);
    let report = parse(&p.cli(&args, 0));
    assert_eq!(report["diagnostics"], json!([]));
    let symbol = &report["symbols"][0];
    assert_eq!(symbol["name"], "price");
    let field = &symbol["fields"][0];
    assert_eq!(field["file"], "docs.wat");
    assert_eq!(field["value"], "Price in cents.");
    assert_eq!(
        field["span"]["start"],
        stub.find("Price in cents.").unwrap()
    );
    p.put("docs.wat", &stub.replace("unit price", "unit count"));
    let warning = parse(&p.cli(&args, 1));
    assert_eq!(warning["diagnostics"][0]["code"], "UNKNOWN_DOC_PARAM");
    p.put("docs.wat", &stub.replace(r"unit\20price", r"unit\20count"));
    assert!(p
        .cli(&args, 2)
        .contains("external signature mismatch for price"));
    assert_eq!(p.read("price.wat"), source.as_bytes());
}

#[test]
fn source_preview_keeps_separate_line_endings_and_refuses_invalid_utf8() {
    let p = Project::new("preview-bytes");
    let src = "(module\r  \t\n(func))";
    p.put("lines.wat", src);
    p.cli(&["fmt", "lines.wat", "--write"], 0);
    assert_eq!(p.read("lines.wat"), b"(module\r \n  (func))");
    p.cli(&["fmt", "lines.wat", "--check"], 0);
    let bad = b"(module ;; \xff\n)";
    std::fs::write(p.0.join("lines.wat"), bad).unwrap();
    assert!(p
        .cli(&["fmt", "lines.wat", "--write"], 2)
        .contains("valid UTF-8"));
    assert_eq!(p.read("lines.wat"), bad);
}

#[test]
fn selectors_do_not_follow_literal_values_across_block_boundaries() {
    let p = Project::new("selector-block");
    let select = ["query", "test.wat", "--select", SELECT];
    let source = |expr| format!(r#"(module (func (export "main") (result i32) {expr}))"#);
    let direct = source("(block $sum (result i32) (i32.add (i32.const 1) (i32.const 2)))");
    p.put("test.wat", &direct);
    let match_at = parse(&p.cli(&select, 0));
    assert_eq!(match_at["diagnostics"], json!([]));
    assert_eq!(
        match_at["node"]["span"]["start"],
        direct.find(" 2)").unwrap() + 1
    );
    let indirect = source("(i32.add (i32.const 1) (block $value (result i32) (i32.const 2)))");
    p.put("test.wat", &indirect);
    p.cli(&["check", "test.wat"], 0);
    assert!(p
        .cli(&select, 2)
        .contains("expected one operand match, found 0"));
}

#[test]
fn docs_check_names_types_and_external_locations() {
    let p = Project::new("tags");
    let bad = DOC.replace("param cents", "param wrong");
    let compile = |src: &str| {
        p.put("a.watt", src);
        p.cli(&["build", "a.watt", "-o", "a.wasm"], 0);
        p.cli(&["test", "--emit-wasm", "a.watt", "-o", "test.wasm"], 0);
        (p.read("a.wasm"), p.read("test.wasm"))
    };
    assert_eq!(compile(DOC), compile(&bad));
    for cmd in ["doc", "lint", "query"] {
        let v = parse(&p.cli(&[cmd, "a.watt", "--format", "json"], 0));
        let d = &v["diagnostics"][0];
        assert_eq!(d["code"], "UNKNOWN_DOC_PARAM");
        assert_eq!(d["span"]["start"], bad.find("wrong").unwrap());
        assert_eq!(d["span"]["end"], bad.find("wrong").unwrap() + 5);
    }
    assert!(p
        .cli(&["doc", "a.watt", "--strict"], 1)
        .contains("a.watt:3:13 UNKNOWN_DOC_PARAM"));
    p.put("a.watt", DOC);
    let ext="(module $prices\n;; @param {i64} cents Wrong\n;; @return {f32} Also wrong\n;; @since 1.0\n;; @todo Check price\n(func $double (param $cents i32) (result i32)))";
    p.put("ext", ext);
    let v = parse(&p.cli(&["doc", "a.watt", "--external", "ext", "--json"], 0));
    assert_eq!(v["diagnostics"][0]["file"], "ext");
    assert_eq!(v["diagnostics"][0]["related"][0], "a.watt");
    let report = p.cli(&["doc", "a.watt", "--external", "ext", "--strict"], 1);
    for tag in [
        "## `double`",
        "DOC_CONFLICT",
        "also at a.watt",
        "**since** 1.0",
        "DOC_RETURN_TYPE",
        "DOC_PARAM_TYPE",
    ] {
        assert!(report.contains(tag), "{report}");
    }
    p.put("ext", &ext.replace("$prices", "$other"));
    p.cli(&["doc", "a.watt", "--external", "ext"], 2);
    p.put("ext", &ext.replace("result i32", "result i64"));
    p.cli(&["doc", "a.watt", "--external", "ext"], 2);
    p.put("a.watt","(module (type $T (func (param i32 i32))) (import \"env\" \"go\" (func $go (type $T)))\n;; TODO: remove\n;; FIXME: hide\n(func) (export \"start\" (func 1)))");
    let v = parse(&p.cli(&["query", "a.watt"], 0));
    assert_eq!(v["symbols"][0]["params"].as_array().unwrap().len(), 2);
    assert_eq!(v["symbols"][1]["name"], "start");
    let tasks = p.cli(&["doc", "a.watt", "--format", "tasks"], 0);
    assert!(tasks.contains("TODO remove") && tasks.contains("FIXME hide"));
}

#[test]
fn flat_control_indentation() {
    let p = Project::new("flat-format");
    let source = include_str!("../examples/compat/multivalue.wat");
    p.put("flat.wat", &source.replace("      ", "    "));
    p.cli(&["fmt", "flat.wat", "--check"], 1);
    p.cli(&["fmt", "flat.wat", "--write"], 0);
    assert_eq!(p.read("flat.wat"), source.as_bytes());
    p.cli(&["fmt", "flat.wat", "--check"], 0);

    let nested = "(module
  (func
    block
      loop
        i32.const 0 if
          (; end ;) nop
        else
          (block
            nop)
        end
      end
    end))";
    p.put("nested.wat", nested);
    p.cli(&["fmt", "nested.wat", "--check"], 0);
    p.cli(&["check", "nested.wat"], 0);
}

#[test]
fn formatting_and_lint() {
    let p = Project::new("format");
    // Formatting needs only syntax. Saving still requires a valid module.
    p.put("draft.wat", "(module (func (export)))");
    p.cli(&["fmt", "draft.wat", "--check"], 0);
    p.cli(&["fmt", "draft.wat", "--write"], 2);
    p.cli(&["query", "draft.wat"], 2);
    let text="  ( module  ;; 🎵 \r\n(func    (param i32)(local $x i32)(local $y i32)\r\nlocal.get 0   local.set $x local.get $x i32.const 0 i32.add drop)\r\n (data \"a  b\")  )\r\n";
    p.put("a.wat", text);
    p.cli(&["fmt", "a.wat", "--check"], 1);
    let formatted = p.cli(&["fmt", "a.wat"], 0);
    assert!(formatted.contains("\r\n  (func") && formatted.contains("\"a  b\""));
    p.put("a.wat.writing", "");
    p.cli(&["fmt", "a.wat", "--write"], 2);
    assert_eq!(p.read("a.wat"), text.as_bytes());
    std::fs::remove_file(p.0.join("a.wat.writing")).unwrap();
    p.cli(&["fmt", "a.wat", "--write"], 0);
    p.cli(&["fmt", "a.wat", "--check"], 0);
    assert_eq!(p.cli(&["fmt", "a.wat"], 0), formatted);
    let report = p.cli(&["lint", "a.wat", "--strict"], 1);
    assert!(
        report.contains("REDUNDANT_ADD_ZERO")
            && report.contains("UNUSED_LOCAL")
            && !report.contains("Unused local $x"),
        "{report}"
    );
    p.put("a.wat", "(module (func i32.const 0 i32.add))");
    assert!(!p.cli(&["lint", "a.wat"], 1).contains("REDUNDANT"));
    p.cli(&["fmt", "a.wat", "--check", "--write"], 2);
    p.cli(&["doc", "a.wat", "--format"], 2);
}

#[test]
fn offline_guest_editor_checks_standalone_suites_before_publishing() {
    let p = Project::new("editor-suite");
    // Keep the example's field ID length and one-byte replacement intact.
    p.put(
        "edit.watt",
        &TOOL.replace("main/code/const/1", "price/doc/returns"),
    );
    p.cli(&["build", "edit.watt", "-o", "edit.wasm"], 0);
    let source = "(interface $Api\r\n  ;; @returns {i32} 2\r\n  (func $price (result i32)))\r\n\
                  (test-suite $Checks (target $Api) (test $price (args) (expect 2)))\r\n";
    let invalid = source.replace("expect 2", "expect 2.5");
    p.put("cases.watt", source);
    p.put("bad.watt", &invalid);
    let host = p.cli(&["tool", "edit.wasm", "cases.watt", "--json"], 0);
    let expected = source.replace("{i32} 2", "{i32} 3");
    for disk in ["image", "directory"] {
        let mut create = vec!["disk", "create"];
        if disk == "directory" {
            create.push("--dir");
        }
        create.extend([disk, "edit.wasm", "cases.watt", "bad.watt"]);
        p.cli(&create, 0);
        let cat = |path| p.cli(&["disk", "cat", disk, path], 0);
        let edit =
            |path, mode, code| p.cli(&["tool", "edit.wasm", path, "--disk", disk, mode], code);
        assert_eq!(edit("cases.watt", "--json", 0), host);
        assert_eq!(cat("cases.watt"), source);
        edit("cases.watt", "--write", 0);
        assert_eq!(cat("cases.watt"), expected);
        let err = edit("bad.watt", "--write", 2);
        assert!(err.contains("invalid expectation"), "{err}");
        assert_eq!(cat("bad.watt"), invalid);
        assert_eq!(cat("cases.watt"), expected);
        assert_eq!(p.read("cases.watt"), source.as_bytes());
    }
}

#[test]
fn offline_guest_editor() {
    let p = Project::new("source-guest");
    p.put("a.wat", MAIN);
    p.put("edit.watt", TOOL);
    p.cli(&["build", "edit.watt", "-o", "edit.wasm"], 0);
    p.cli(&["disk", "create", "image", "a.wat", "edit.wasm"], 0);
    let host = p.cli(&["tool", "edit.wasm", "a.wat", "--write", "--json"], 0);
    let guest = |write: &str| p.cli(&["tool", "edit.wasm", "a.wat", "--disk", "image", write], 0);
    assert_eq!(guest("--json"), host);
    assert_eq!(p.cli(&["disk", "cat", "image", "a.wat"], 0), MAIN);
    guest("--write");
    assert_eq!(
        p.cli(&["disk", "cat", "image", "a.wat"], 0).as_bytes(),
        p.read("a.wat")
    );
    p.cli(&["tool", "edit.wasm", "a.wat", "--write"], 2);
    for invalid in [
        TOOL.replace("const/1", "const/8"),
        TOOL.replace("call $read (local.get $field)", "call $read (i32.const 0)"),
        TOOL.replace("const 64) (i32.const 1", "const 64) (i32.const 0"),
        TOOL.replace("watt_source_v1", "other"),
    ] {
        p.put("edit.watt", &invalid);
        p.cli(&["build", "edit.watt", "-o", "bad.wasm"], 0);
        p.cli(&["tool", "bad.wasm", "a.wat", "--write"], 2);
    }
}

#[test]
fn repeated_macro_origins_use_original_bytes_and_scalar_columns() {
    let p = Project::new("macro-sites");
    let mut source = String::from("(module\r\n");
    let definition = r#"(macro $"st\65p" (result i32) (i32.const 5))"#;
    let prefix = format!("  (; {} 🌊 ;) ", "a".repeat(242));
    let start = source.len() + prefix.len();
    let span = json!({"start":start,"end":start+definition.len(),"line":2,"column":prefix.chars().count()+1});
    source.push_str(&prefix);
    source.push_str(definition);
    source.push_str("\r  (func (export \"main\") (result i32)\n");
    let mut sites = vec![];
    for i in 0..96 {
        let call = if i % 2 == 0 { "$step" } else { r#"$"st\65p""# };
        let prefix = "    (; 🦀 é ;) (drop (";
        let start = source.len() + prefix.len();
        sites.push(json!({"start":start,"end":start+call.len(),"line":4+i,"column":prefix.chars().count()+1}));
        source.push_str(&format!("{prefix}{call})){}", ["\r", "\r\n", "\n"][i % 3]));
    }
    source.push_str("    ($step)))");
    p.put("steps.watt", &source);
    let map = parse(&p.cli(&["expand", "steps.watt", "--json"], 0));
    let origins = map["origins"].as_array().unwrap();
    assert_eq!(origins.len(), sites.len() + 3);
    assert_eq!(origins[0]["site"], span);
    for (origin, site) in origins[1..].iter().zip(&sites) {
        assert_eq!(origin["site"], *site);
        assert_eq!(origin["definition"], span);
    }
    assert_eq!(origins.last().unwrap()["site"], sites[0]);
    assert_eq!(p.cli(&["run", "steps.watt"], 0), "5\n");
    p.put(
        "steps.watt",
        &source.replace("    ($step)))", "    ($step (i32.const 1))))"),
    );
    p.cli(&["expand", "steps.watt", "--json"], 2);
}

#[test]
fn editor_expansion_reserves_quoted_names_on_each_revision() {
    let p = Project::new("editor-helper-revision");
    let text = r#"(module
      (macro $eight (result i32) (i32.const 8))
      (; pipeline 🌍 ;) (func $"\5f_watt_0" (result i32) i32.const 34)
      (func (export "main") (result i32) (i32.add ($eight) (call $"\5f_watt_0"))))"#
        .replace('\n', "\r\n");
    p.put("entry.watt", &text);
    let expansion = parse(&p.cli(&["expand", "entry.watt", "--json"], 0));
    assert!(expansion["text"]
        .as_str()
        .unwrap()
        .contains("(call $__watt_0_)"));
    p.put("lowered.wat", expansion["text"].as_str().unwrap());
    for source in ["entry.watt", "lowered.wat"] {
        assert_eq!(p.cli(&["run", source], 0), "42\n");
    }

    // Only the unresolved reference reserves the default helper on revision 2.
    // It must not silently become a call to the generated function.
    let broken = text.replacen(r#"$"\5f_watt_0""#, r#"$"\5f_watt_1""#, 1);
    let uri = "untitled:entry.watt";
    let change = |version, source: &str| json!({"method":"textDocument/didChange","params":{"textDocument":{"uri":uri,"version":version},"contentChanges":[{"text":source}]}});
    let out = lsp(
        &p,
        vec![
            json!({"method":"textDocument/didOpen","params":{"textDocument":{"uri":uri,"text":text,"version":1}}}),
            change(2, &broken),
            json!({"method":"watt/query","id":1,"params":{"textDocument":{"uri":uri}}}),
            change(3, &text),
        ],
    );
    assert_eq!(out[0]["params"]["diagnostics"], json!([]));
    let issue = &out[2]["result"]["diagnostics"][0];
    assert_eq!(issue["code"], "INVALID_SOURCE");
    assert_eq!(issue["span"]["start"], broken.rfind('$').unwrap());
    assert_eq!(out[3]["params"]["diagnostics"], json!([]));
    assert_eq!(p.read("entry.watt"), text.as_bytes());
}

#[test]
fn expansion_preserves_results_order_and_traps() {
    let p = Project::new("expansion");
    for (src, want) in [(MAC, "917\n"), (PIPE, "10\n")] {
        p.put("a.watt", src);
        assert_eq!(p.cli(&["run", "a.watt"], 0), want);
        p.cli(&["test", "a.watt"], 0);
        let x = parse(&p.cli(&["expand", "a.watt", "--json"], 0));
        assert!(!x["origins"].as_array().unwrap().is_empty());
        assert_eq!(x["text"], p.cli(&["expand", "a.watt"], 0));
        for mode in [
            vec!["expand", "a.watt"],
            vec!["expand", "a.watt", "--unfused"],
        ] {
            let expanded = p.cli(&mode, 0);
            p.put("b.watt", &expanded);
            assert_eq!(p.cli(&["run", "b.watt"], 0), want);
        }
    }
    let order = r#"(module (macro $pair (param i32 i32) (result i32) local.get 0 i32.const 10 i32.mul local.get 1 i32.add)
        (global $n (mut i32) (i32.const 0))
        (func $inc (result i32) global.get $n i32.const 1 i32.add global.set $n global.get $n)
        (func (export "main") (result i32) (local $__watt_0 i32) ($pair (call $inc) (call $inc))))"#;
    for src in [
        order.to_owned(),
        order
            .replace("macro", "func")
            .replace("($pair", "(call $pair"),
    ] {
        p.put("a.watt", &src);
        assert_eq!(p.cli(&["run", "a.watt"], 0), "12\n");
        p.put(
            "a.watt",
            &src.replace(
                "(call $inc) (call $inc)",
                "(unreachable) (i32.div_s (i32.const 1) (i32.const 0))",
            ),
        );
        assert!(p.cli(&["run", "a.watt"], 2).contains("unreachable"));
    }
    let trap = PIPE.replace(
        "local.get 0 local.get 0 i32.mul",
        "local.get 0 i32.const 0 i32.div_s",
    );
    p.put("a.watt", &trap);
    assert!(p.cli(&["expand", "a.watt"], 2).contains("UNSAFE_FUSION"));
    p.put("b.watt", &p.cli(&["expand", "a.watt", "--unfused"], 0));
    assert!(p.cli(&["run", "b.watt"], 2).contains("divide by zero"));
    for bad in [
        PIPE.replace("(map $square)", ""),
        PIPE.replace("$add)", "$bad)"),
        PIPE.replace("values -2 1 3", "values"),
        PIPE.replace("i32.mul", "drop drop i32.const 0"),
        MAC.replace("macro $square", "macro $square (export \"x\")"),
    ] {
        p.put("bad.watt", &bad);
        p.cli(&["check", "bad.watt"], 2);
    }
}

fn session(p: &Project, cmd: &str, input: &str) -> String {
    let mut child = Command::new(env!("CARGO_BIN_EXE_watt"))
        .arg(cmd)
        .current_dir(&p.0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let result = child.wait_with_output().unwrap();
    assert!(result.status.success());
    String::from_utf8(result.stdout).unwrap()
}

#[test]
fn isolated_expressions() {
    let p = Project::new("repl");
    let out=session(&p,"repl","(i32.add (i32.const 5) (i32.const 3))\ni64 i64.const -1\nf32 f32.const 0.5\nf64 f64.const 2\n:check i32.const 7\n:doc (module (func $go))\nunreachable\n(loop br 0) unreachable\ni64.const 3\ni32.const 0\n:quit\nunreachable\n");
    let values = out.lines().map(parse).collect::<Vec<_>>();
    assert_eq!(values.len(), 10);
    assert_eq!(values[0]["value"], 8);
    assert_eq!(values[1]["value"], -1);
    assert_eq!(values[2]["value"], 0.5);
    assert_eq!(values[3]["value"], 2.0);
    assert_eq!(values[4]["kind"], "type");
    assert_eq!(values[5]["symbols"][0]["name"], "go");
    for (v, k) in values[6..]
        .iter()
        .zip(["trap", "budget", "diagnostic", "value"])
    {
        assert_eq!(v["kind"], k, "{v}");
    }
    assert!(session(&p, "repl", "").is_empty());
}

fn lsp(p: &Project, messages: Vec<Value>) -> Vec<Value> {
    let mut input = String::new();
    for mut m in messages {
        m["jsonrpc"] = json!("2.0");
        let body = m.to_string();
        input += &format!(
            "Content-Type: application/vscode-jsonrpc\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
    }
    let output = session(p, "lsp", &input);
    let mut result = vec![];
    let mut tail = output.as_str();
    while !tail.is_empty() {
        let (header, rest) = tail.split_once("\r\n\r\n").unwrap();
        let size = header
            .strip_prefix("Content-Length: ")
            .unwrap()
            .parse()
            .unwrap();
        result.push(parse(&rest[..size]));
        tail = &rest[size..];
    }
    result
}

#[test]
fn lint_preserves_source_spans_and_scopes_local_references() {
    let p = Project::new("lint-source-spans");
    let header = concat!(
        "(module $locations\r\n",
        "  ;; @param {i32} wrong Invalid\r\n",
        "  (func $first (param $value i32) (result i32)\r\n",
        "    (local $numeric i32) (local i32) (local $unused i32)\r\n",
        "    local.get $value local.set 0x1\r\n",
        "    (; "
    );
    // The UTF-8 bytes of the emoji straddle the first position checkpoint.
    let padding = " ".repeat(254 - header.len());
    let raw = format!(
        "{header}{padding}🌍 ;) local.get 0_1 i32.const 0 i32.add)\r\n\
          (func $second (local $unused i32) i32.const 7 local.set $unused)\r\n\
          (func $empty nop))\r\n"
    );
    let typed = raw.replace(
        "(module $locations\r\n",
        "(module $locations\r\n  (distinct $Count i32)\r\n",
    );
    let shifted = raw.replace('🌍', "🛰é🌍");
    for (name, source) in [
        ("raw.wat", &raw),
        ("typed.watt", &typed),
        ("shifted.wat", &shifted),
    ] {
        p.put(name, source);
        let expected = [
            ("UNKNOWN_DOC_PARAM", "wrong"),
            ("REDUNDANT_ADD_ZERO", "i32.const 0 i32.add"),
            ("UNUSED_LOCAL", "$unused"),
        ];
        let report = p.cli(&["lint", name, "--json"], 0);
        assert_eq!(report, p.cli(&["lint", name, "--json", "--strict"], 1));
        let json = parse(&report);
        let diagnostics = json["diagnostics"].as_array().unwrap();
        assert_eq!(diagnostics.len(), expected.len(), "{report}");
        let utf16 = |at| {
            let prefix = &source[..at];
            let line = prefix.matches('\n').count();
            let character = prefix.rsplit('\n').next().unwrap().encode_utf16().count();
            json!({"line": line, "character": character})
        };
        let reply = lsp(
            &p,
            vec![json!({
                "method": "textDocument/didOpen",
                "params": {"textDocument": {
                    "uri": format!("untitled:{name}"), "version": 1, "text": source
                }}
            })],
        );
        let editor = reply[0]["params"]["diagnostics"].as_array().unwrap();
        assert_eq!(editor.len(), expected.len(), "{reply:?}");
        for (i, (code, needle)) in expected.into_iter().enumerate() {
            let start = source.find(needle).unwrap();
            let end = start + needle.len();
            let prefix = &source[..start];
            let line = prefix.matches('\n').count() + 1;
            let column = prefix.rsplit('\n').next().unwrap().chars().count() + 1;
            assert_eq!(diagnostics[i]["code"], code);
            assert_eq!(
                diagnostics[i]["span"],
                json!({"start": start, "end": end, "line": line, "column": column})
            );
            assert_eq!(editor[i]["code"], code);
            assert_eq!(
                editor[i]["range"],
                json!({"start": utf16(start), "end": utf16(end)})
            );
        }
        assert_eq!(p.read(name), source.as_bytes());
    }
}

// Map arguments by position even when
// port and zone have the same value. Count the preceding emoji as two
// UTF-16 units. Keep hints out of the source and production module.
const ROUTE: &str = r#"(module
  (func $route (param $origin i32) (param $port i32) (param $zone i32)
    (param $grant i32) (param $fare i32) (param $mode i32) (result i32)
    (local.get $port))
  (func (export "main") (result i32)
    (; 🛰 ;) (call $route (i32.const 5) (i32.const 2) (i32.const 2) (i32.const 1) (i32.const 3) (i32.const 0))))
"#;
const NAMES: [&str; 6] = ["origin", "port", "zone", "grant", "fare", "mode"];

#[test]
fn parameter_hints_preserve_source_and_wasm() {
    let p = Project::new("hint-source");
    p.put("main.watt", ROUTE);
    p.cli(&["build", "main.watt", "-o", "before.wasm"], 0);
    let query = parse(&p.cli(&["query", "main.watt", "--symbol", "route"], 0));
    let params = NAMES.map(|name| [name, "i32"]);
    assert_eq!(query["symbols"][0]["params"], json!(params));
    let report = parse(&p.cli(&["query", "main.watt", "--parameter-hints"], 0));
    let literal_offsets = ROUTE.match_indices("(i32.const");
    let hints = report["parameterHints"].as_array().unwrap();
    assert_eq!(hints.len(), NAMES.len());
    for (((offset, _), name), hint) in literal_offsets.zip(NAMES).zip(hints) {
        assert_eq!(hint["callee"], "route");
        assert_eq!(hint["parameter"], name);
        assert_eq!(hint["start"], offset);
    }
    let decorated = p.cli(&["fmt", "main.watt", "--parameter-hints"], 0);
    for (name, value) in NAMES.into_iter().zip([5, 2, 2, 1, 3, 0]) {
        assert!(decorated.contains(&format!("(; {name}: ;) (i32.const {value})")));
    }
    p.put("decorated.watt", &decorated);
    assert_eq!(
        p.cli(&["fmt", "decorated.watt", "--parameter-hints"], 0),
        decorated
    );
    p.cli(&["build", "decorated.watt", "-o", "decorated.wasm"], 0);
    assert_eq!(p.read("before.wasm"), p.read("decorated.wasm"));
    p.cli(&["fmt", "main.watt", "--parameter-hints", "--write"], 2);
    let preview = p.cli(&["fmt", "main.watt"], 0);
    assert_eq!(p.read("main.watt"), ROUTE.as_bytes());
    p.cli(&["fmt", "main.watt", "--write"], 0);
    assert_eq!(p.read("main.watt"), preview.as_bytes());
    p.cli(&["fmt", "main.watt", "--check"], 0);
    p.cli(&["build", "main.watt", "-o", "after.wasm"], 0);
    assert_eq!(p.read("before.wasm"), p.read("after.wasm"));
}

#[test]
fn parameter_hints_bind_identifiers_instead_of_export_names() {
    let p = Project::new("hint-identifier");
    // Both calls bind the quoted identifier. The anonymous export has
    // the same display text as the first named call but uses different units.
    // A numeric reference gets no hint from either spelling.
    let text = r#"(module
  (func (export "inc") (param $seconds i32) (result i32) (i32.const 77))
  (func $"inc" (param $metres i32) (result i32) (local.get $metres))
  (func $probe (export "probe") (result i32)
    (drop (call 1 (i32.const 4))) (; 🌍 ;) (i32.add (call $inc (i32.const 3)) (call $"in\63" (i32.const 5)))))"#
        .replace('\n', "\r\n");
    p.put("calls.wat", &text);
    let report = parse(&p.cli(
        &[
            "query",
            "calls.wat",
            "--symbol",
            "probe",
            "--parameter-hints",
        ],
        0,
    ));
    assert_eq!(report["diagnostics"], json!([]));
    let hints = report["parameterHints"].as_array().unwrap();
    assert_eq!(hints.len(), 2);
    let preview = p.cli(&["fmt", "calls.wat", "--parameter-hints"], 0);
    p.put("preview.wat", &preview);
    assert_eq!(
        p.cli(&["fmt", "preview.wat", "--parameter-hints"], 0),
        preview
    );
    p.cli(&["build", "calls.wat", "-o", "calls.wasm"], 0);
    p.cli(&["build", "preview.wat", "-o", "preview.wasm"], 0);
    assert_eq!(p.read("calls.wasm"), p.read("preview.wasm"));

    let doc = json!({"uri":"untitled:calls"});
    let open = json!({"uri":doc["uri"],"version":1,"languageId":"watt","text":text});
    let line = text.lines().last().unwrap();
    let at = |i| json!({"line":4,"character":line[..i].encode_utf16().count()});
    let range = json!({"start":at(0),"end":at(line.len())});
    let replies = lsp(
        &p,
        vec![
            json!({"method":"initialize","id":1,"params":{"capabilities":{"textDocument":{"inlayHint":{}}}}}),
            json!({"method":"initialized","params":{}}),
            json!({"method":"textDocument/didOpen","params":{"textDocument":open}}),
            json!({"method":"textDocument/inlayHint","id":2,"params":{"textDocument":doc,"range":range}}),
            json!({"method":"shutdown","id":3}),
            json!({"method":"exit"}),
        ],
    );
    let reply = replies.iter().find(|r| r["id"] == 2).unwrap();
    let labels = reply["result"].as_array().unwrap();
    assert_eq!(labels.len(), 2);
    for (i, operand) in ["(i32.const 3)", "(i32.const 5)"].into_iter().enumerate() {
        let start = text.find(operand).unwrap();
        assert_eq!(hints[i]["parameter"], "metres");
        assert_eq!(hints[i]["start"], start);
        assert_eq!(hints[i]["end"], start + operand.len());
        assert!(preview.contains(&format!("(; metres: ;) {operand}")));
        assert_eq!(labels[i]["label"], "metres:");
        assert_eq!(labels[i]["position"], at(line.find(operand).unwrap()));
    }
}

#[test]
fn parameter_hints_follow_the_selected_symbol_scope() {
    let p = Project::new("hint-symbol");
    let source = r#"(module
      (func $set (param $value i32))
      (func $a (call $set (i32.const 1)))
      (func $b (call $set (i32.const 2))))"#;
    p.put("scope.watt", source);
    let query = |symbol| {
        parse(&p.cli(
            &[
                "query",
                "scope.watt",
                "--symbol",
                symbol,
                "--parameter-hints",
            ],
            0,
        ))
    };
    for (symbol, literal) in [("a", "(i32.const 1)"), ("b", "(i32.const 2)")] {
        let report = query(symbol);
        assert_eq!(report["symbols"][0]["name"], symbol);
        let hints = report["parameterHints"].as_array().unwrap();
        assert_eq!(hints.len(), 1);
        assert_eq!(hints[0]["parameter"], "value");
        assert_eq!(hints[0]["start"], source.find(literal).unwrap());
    }
    assert_eq!(query("set")["parameterHints"], json!([]));
}

#[test]
fn parameter_hints_label_each_folded_call_argument() {
    let p = Project::new("hint-editor");
    p.put("main.watt", ROUTE);
    let doc = json!({"uri":"untitled:route"});
    let open = json!({"uri":doc["uri"],"version":1,"languageId":"watt","text":ROUTE});
    let (line, call) = ROUTE
        .lines()
        .enumerate()
        .find(|(_, s)| s.contains("(call"))
        .unwrap();
    let at = |i| json!({"line":line,"character":call[..i].encode_utf16().count()});
    let range = json!({"start":at(0),"end":at(call.len())});
    let positions: Vec<_> = call
        .match_indices("(i32.const")
        .map(|(i, _)| at(i))
        .collect();
    let partial = json!({"start":positions[1],"end":positions[3]});
    let wrong = ROUTE.replace("i32.const 5", "f64.const 5");
    let missing = ROUTE.replace("call $route", "call $unknown");
    let replies = lsp(
        &p,
        vec![
            json!({"method":"initialize","id":1,"params":{"capabilities":{"textDocument":{"inlayHint":{}}}}}),
            json!({"method":"initialized","params":{}}),
            json!({"method":"textDocument/didOpen","params":{"textDocument":open}}),
            json!({"method":"textDocument/inlayHint","id":2,"params":{"textDocument":doc,"range":range}}),
            json!({"method":"textDocument/inlayHint","id":4,"params":{"textDocument":doc,"range":partial}}),
            json!({"method":"textDocument/didChange","params":{"textDocument":{"uri":doc["uri"],"version":2},
              "contentChanges":[{"text":wrong}]}}),
            json!({"method":"textDocument/inlayHint","id":5,"params":{"textDocument":doc,"range":range}}),
            json!({"method":"textDocument/didChange","params":{"textDocument":{"uri":doc["uri"],"version":3},
              "contentChanges":[{"text":missing}]}}),
            json!({"method":"textDocument/inlayHint","id":6,"params":{"textDocument":doc,"range":range}}),
            json!({"method":"textDocument/didChange","params":{"textDocument":{"uri":doc["uri"],"version":4},
              "contentChanges":[{"text":"(module (func (export invalid)))"}]}}),
            json!({"method":"textDocument/inlayHint","id":7,"params":{"textDocument":doc,"range":range}}),
            json!({"method":"textDocument/didChange","params":{"textDocument":{"uri":doc["uri"],"version":5},
              "contentChanges":[{"text":"(module"}]}}),
            json!({"method":"textDocument/inlayHint","id":8,"params":{"textDocument":doc,"range":range}}),
            json!({"method":"shutdown","id":3}),
            json!({"method":"exit"}),
        ],
    );
    assert_eq!(p.read("main.watt"), ROUTE.as_bytes());
    let reply = replies.iter().find(|r| r["id"] == 2).unwrap();
    let hints = reply["result"]
        .as_array()
        .unwrap_or_else(|| panic!("{reply}"));
    assert_eq!(hints.len(), NAMES.len());
    for (((i, _), name), hint) in call.match_indices("(i32.const").zip(NAMES).zip(hints) {
        assert_eq!(hint["position"], at(i));
        assert_eq!(hint["label"], format!("{name}:"));
    }
    let reply = |id| replies.iter().find(|r| r["id"] == id).unwrap();
    assert_eq!(reply(4)["result"], json!(&hints[1..3]));
    for id in 5..=8 {
        assert_eq!(reply(id)["result"], json!([]));
    }
    let provider = &replies[0]["result"]["capabilities"]["inlayHintProvider"];
    assert!(provider == true || provider.is_object());
}

#[test]
fn parameter_hints_use_the_local_alias_and_leave_unnamed_arguments_blank() {
    let p = Project::new("hint-alias");
    p.put(
        "lib.watt",
        r#"(module (func (export "lookup") (param $remote i32) (param i32 i32)))"#,
    );
    let entry = r#"(module
      (import-source "lib.watt" "lookup" (func $lookup (param $local i32) (param i32) (param $last i32)))
      (func (export "main") (call $lookup (i32.const 2) (i32.const 2) (i32.const 2))))"#;
    p.put("main.watt", entry);
    let hints = |file| parse(&p.cli(&["query", file, "--parameter-hints"], 0));
    let report = hints("main.watt");
    assert_eq!(report["diagnostics"], json!([]));
    let result = report["parameterHints"].as_array().unwrap();
    assert_eq!(result.len(), 2);
    assert_eq!(result[0]["parameter"], "local");
    assert_eq!(result[0]["argument"], 1);
    assert_eq!(result[1]["parameter"], "last");
    assert_eq!(result[1]["argument"], 3);

    for invalid in [
        entry.replace("lib.watt", "missing.watt"),
        entry.replace("call $lookup", "call $missing"),
        entry.replace("(i32.const 2)", "(f32.const 2)"),
        entry.replacen("(i32.const 2)", "", 1),
    ] {
        p.put("invalid.watt", &invalid);
        let invalid = hints("invalid.watt");
        assert_eq!(invalid["diagnostics"][0]["code"], "INVALID_SOURCE");
        assert_eq!(invalid["parameterHints"], json!([]));
    }

    p.put(
        "stack.watt",
        r#"(module (func $take (param $a i32) (param $b i32))
        (func (export "main") (nop) (i32.const 1) (call $take (i32.const 2))))"#,
    );
    let stack = hints("stack.watt");
    assert_eq!(stack["diagnostics"], json!([]));
    assert_eq!(stack["parameterHints"], json!([]));
    assert_eq!(
        p.cli(&["fmt", "stack.watt", "--parameter-hints"], 0),
        p.cli(&["fmt", "stack.watt"], 0)
    );

    p.put(
        "quoted.watt",
        r#"(module (func $take (param $"x;)y" i32))
          (func (export "main") (call $take (i32.const 1))))"#,
    );
    let quoted = hints("quoted.watt");
    assert_eq!(quoted["parameterHints"][0]["parameter"], r#""x;)y""#);
    assert_eq!(
        p.cli(&["fmt", "quoted.watt", "--parameter-hints"], 0),
        p.cli(&["fmt", "quoted.watt"], 0)
    );
}

#[test]
fn typed_import_diagnostics_track_the_entry_edge() {
    let p = Project::new("typed-missing-import");
    let leaf = r#"(module (func (export "value") (result i32) i32.const 5))"#;
    let middle = r#"(module
  (distinct $Years i32)
  (import-source "okay.watt" "value" (func $a (result i32)))
  (; 🌙 Å ;) (import-source "gone.watt" "value" (func $b (result i32)))
  (func (export "sum") (result i32) (i32.add (call $a) (call $b))))"#
        .replace('\n', "\r\n");
    let plain = middle.replace("(distinct $Years i32)", "(; Just a comment. ;)");
    let outer = r#"(module
  (distinct $Hours i32)
  (import-source "middle.watt" "sum" (func $read (result i32)))
  (func (export "main") (result i32) (call $read)))"#
        .replace('\n', "\r\n");
    p.put("okay.watt", leaf);
    // Keep the offset fixed when switching frontends. A transitive error
    // belongs on the outer document's own import, never the child's offset.
    for (name, text, line, column, character) in [
        ("plain.watt", &plain, 4, 13, 13),
        ("middle.watt", &middle, 4, 13, 13),
        ("outer.watt", &outer, 3, 3, 2),
    ] {
        p.put(name, text);
        let start = text.rfind("(import-source").unwrap();
        let snapshot = parse(&p.cli(&["query", name, "--format", "json"], 0));
        let issue = &snapshot["diagnostics"][0];
        assert_eq!(issue["file"], name);
        assert_eq!(issue["code"], "INVALID_SOURCE");
        assert!(issue["message"].as_str().unwrap().contains("gone.watt"));
        assert_eq!(
            issue["span"],
            json!({"start": start, "end": start+1, "line": line, "column": column}),
            "{name}"
        );
        let uri = format!("file://{}/{name}", file_uri::root(&p.0));
        let replies = lsp(
            &p,
            vec![json!({
                "method": "textDocument/didOpen",
                "params": {"textDocument": {"uri": uri, "version": 1, "text": text}}
            })],
        );
        let diagnostic = &replies[0]["params"]["diagnostics"][0];
        assert_eq!(diagnostic["code"], "INVALID_SOURCE");
        assert_eq!(
            diagnostic["range"],
            json!({
                "start": {"line": line-1, "character": character},
                "end": {"line": line-1, "character": character+1}
            }),
            "{name}"
        );
    }
    let error = p.cli(&["check", "outer.watt"], 2);
    for part in ["middle.watt", "4:13", "gone.watt"] {
        assert!(error.contains(part), "{error}");
    }
    // Lowering a macro before the import moves the compiler's input bytes.
    // The projected entry span and the child location must use saved source.
    let prefix = "  (macro $unused (result i32) (; 🌙 ;) (i32.const 5))\r\n";
    let expanded_middle = middle.replacen("(module\r\n", &format!("(module\r\n{prefix}"), 1);
    let expanded_outer = outer.replacen("(module\r\n", &format!("(module\r\n{prefix}"), 1);
    p.put("middle.watt", &expanded_middle);
    p.put("outer.watt", &expanded_outer);
    let query = parse(&p.cli(&["query", "outer.watt", "--format", "json"], 0));
    let issue = &query["diagnostics"][0];
    let at = expanded_outer.find("(import-source").unwrap();
    assert_eq!(
        issue["span"],
        json!({"start": at, "end": at+1, "line": 4, "column": 3})
    );
    let child_at = expanded_middle.rfind("(import-source").unwrap();
    assert!(issue["message"].as_str().unwrap().contains(&format!(
        "middle.watt:5:13: import-source (byte {child_at})"
    )));

    p.put("gone.watt", leaf);
    assert_eq!(p.cli(&["run", "outer.watt"], 0), "10\n");
}

#[test]
fn import_path_errors_use_the_source_document_instead_of_the_token() {
    let p = Project::new("import-path-span");
    let prefix = ";; 🕊\r\n(module\r\n  (; mö 🌊 ;) ";
    let suffix = r#"
        (generic $id (param $T scalar) (func $id (param $T) (result $T) local.get 0))
        (specialize $id32 $"i\64" i32))"#;
    let good = format!(r#"{prefix}(import-source "le\61f.watt" "n" (func $n)){suffix}"#);
    p.put("leaf.watt", r#"(module (func (export "n")))"#);
    p.put("entry.watt", &good);
    p.cli(&["check", "entry.watt"], 0);
    assert_eq!(
        parse(&p.cli(&["review", "entry.watt"], 0))["dependencies"],
        json!(["leaf.watt"])
    );
    let start = prefix.len();
    let span = json!({"start": start, "end": start+1, "line": 3, "column": 14});
    for (path, reason) in [
        ("", "missing import path"),
        ("$path", "expected a string"),
        (r#""\ff.watt""#, "malformed UTF-8 encoding"),
        (
            r#""a-much-longer\ff-name.watt""#,
            "malformed UTF-8 encoding",
        ),
    ] {
        let text = format!("{prefix}(import-source {path}){suffix}");
        p.put("entry.watt", &text);
        for command in ["check", "review"] {
            let err = p.cli(&[command, "entry.watt"], 2);
            assert!(err.contains("3:14:") && err.contains(reason), "{err}");
            assert!(!err.contains("<anon>"), "{err}");
        }
        let query = parse(&p.cli(&["query", "entry.watt"], 0));
        let issue = &query["diagnostics"][0];
        assert_eq!(issue["code"], "INVALID_SOURCE");
        assert_eq!(issue["span"], span);
        assert!(issue["message"].as_str().unwrap().contains(reason));
    }

    let entry = good.replace(r#"le\61f.watt"#, r#"\ff.watt"#);
    p.put("entry.watt", &entry);
    let outer =
        "(module\r\n  (distinct $Age i32)\r\n  (import-source \"entry.watt\" \"id\" (func $id)))";
    p.put("outer.watt", outer);
    let query = parse(&p.cli(&["query", "outer.watt"], 0));
    let issue = &query["diagnostics"][0];
    assert_eq!(
        issue["span"]["start"],
        outer.find("(import-source").unwrap()
    );
    assert!(issue["message"]
        .as_str()
        .unwrap()
        .contains("3:14: invalid import-source path"));
    let uri = format!("file://{}/entry.watt", file_uri::root(&p.0));
    let replies = lsp(
        &p,
        vec![
            json!({"method":"textDocument/didOpen","params":{"textDocument":{"uri":uri,"text":entry,"version":1}}}),
            json!({"method":"watt/query","id":1,"params":{"textDocument":{"uri":uri}}}),
            json!({"method":"textDocument/didChange","params":{"textDocument":{"uri":uri,"version":2},"contentChanges":[{"text":good}]}}),
        ],
    );
    assert_eq!(
        replies[0]["params"]["diagnostics"][0]["range"],
        json!({
            "start":{"line":2,"character":14}, "end":{"line":2,"character":15}
        })
    );
    assert_eq!(replies[1]["result"]["diagnostics"][0]["span"], span);
    assert_eq!(replies[2]["params"]["diagnostics"], json!([]));
    assert_eq!(p.read("entry.watt"), entry.as_bytes());
    // A lexical escape error still belongs to the offending character.
    p.put("bad.watt", &entry.replace(r#"\ff"#, r#"\q"#));
    let err = p.cli(&["check", "bad.watt"], 2);
    assert!(
        err.contains("invalid string escape 'q'") && err.contains("3:32"),
        "{err}"
    );
}

#[test]
fn unsupported_source_import_points_to_its_declaration() {
    let p = Project::new("unsupported-import-member");
    p.put(
        "leaf.watt",
        r#"(module (func (export "n") (result i32) i32.const 5))"#,
    );
    let prefix = ";; 🕊\r\n(module\r\n  (; mö 🌊 ;) ";
    let source = format!(r#"{prefix}(import-source "leaf.watt" "n" (global $n i32)))"#);
    let good = source.replace("(global $n i32)", "(func $n (result i32))");
    p.put("entry.watt", &source);
    let query = parse(&p.cli(&["query", "entry.watt"], 0));
    let issue = &query["diagnostics"][0];
    let start = prefix.len();
    let span = json!({"start":start,"end":start+1,"line":3,"column":14});
    assert_eq!(issue["code"], "INVALID_SOURCE");
    assert!(issue["message"]
        .as_str()
        .unwrap()
        .contains("3:14: import-source supports only functions"));
    assert_eq!(issue["span"], span);

    let uri = format!("file://{}/entry.watt", file_uri::root(&p.0));
    let replies = lsp(
        &p,
        vec![
            json!({"method":"initialize","id":0}),
            json!({"method":"textDocument/didOpen","params":{"textDocument":{"uri":uri,"text":source,"version":1}}}),
            json!({"method":"watt/query","id":1,"params":{"textDocument":{"uri":uri}}}),
            json!({"method":"textDocument/didChange","params":{"textDocument":{"uri":uri,"version":2},"contentChanges":[{"text":good}]}}),
            json!({"method":"shutdown","id":2}),
            json!({"method":"exit"}),
        ],
    );
    // The wave occupies two UTF-16 code units and one scalar column.
    assert_eq!(
        replies[1]["params"]["diagnostics"][0]["range"],
        json!({
            "start":{"line":2,"character":14},"end":{"line":2,"character":15}
        })
    );
    assert_eq!(replies[2]["result"]["diagnostics"][0]["span"], span);
    assert_eq!(replies[3]["params"]["diagnostics"], json!([]));
    assert_eq!(p.read("entry.watt"), source.as_bytes());
    // Neither a malformed type declaration nor its isolated WAT signature
    // can supply a byte offset into the surrounding module.
    for member in [
        "(type $N (struct))",
        "(type $N (func (param bad-type)))",
        "(type $N (func)) (extra)",
    ] {
        p.put("entry.watt", &source.replace("(global $n i32)", member));
        let query = parse(&p.cli(&["query", "entry.watt"], 0));
        let issue = &query["diagnostics"][0];
        assert_eq!(issue["code"], "INVALID_SOURCE");
        assert_eq!(issue["span"], span, "{member}: {issue}");
        assert!(p.cli(&["check", "entry.watt"], 2).contains("3:14:"));
    }
}

#[test]
fn editor_imports_keep_host_paths_out_of_diagnostics() {
    let p = Project::new("editor-imports");
    let other = Project::new("editor-outside");
    p.put("main.watt", MAIN);
    p.put("folder.watt/inside.watt", MAIN);
    p.put("lib.watt", "(module (func (export \"existing\")))");
    other.put("outside.watt", MAIN);
    #[cfg(unix)]
    std::os::unix::fs::symlink(other.0.join("outside.watt"), p.0.join("link.watt")).unwrap();
    let uri = format!("file://{}/main.watt", file_uri::root(&p.0));
    for (name, reason) in [
        ("./folder.watt", "source unavailable: folder.watt"),
        ("./lib.watt", "missing function export"),
        ("../outside.watt", "invalid workspace import path"),
        ("bad:name.watt", "invalid workspace import path"),
        #[cfg(unix)]
        ("link.watt", "invalid workspace import path"),
    ] {
        let text = format!(r#"(module (import-source "{name}" "missing" (func $f)))"#);
        let replies = lsp(
            &p,
            vec![json!({"method":"textDocument/didOpen","params":{
                "textDocument":{"uri":uri,"text":text,"version":1}
            }})],
        );
        let diagnostic = &replies[0]["params"]["diagnostics"][0];
        let message = diagnostic["message"].as_str().unwrap();
        assert!(message.contains(reason), "{message}");
        assert!(!message.contains(p.0.to_str().unwrap()), "{message}");
        assert!(!message.contains(other.0.to_str().unwrap()), "{message}");
        assert_eq!(diagnostic["range"]["start"]["character"], 8);
    }
}

#[test]
fn incomplete_editor_lists_locate_the_innermost_opening_parenthesis() {
    let p = Project::new("editor-unclosed");
    let doc = json!({"uri":"untitled:lists"});
    let change = |version, text| {
        json!({"method":"textDocument/didChange","params":{
            "textDocument":{"uri":doc["uri"],"version":version},"contentChanges":[{"text":text}]
        }})
    };
    let draft = "(module\r\n  (; 🌊 ;) (func $f (nop)";
    let at = draft.find("(func").unwrap();
    let wire = lsp(
        &p,
        vec![
            json!({"method":"textDocument/didOpen","params":{
                "textDocument":{"uri":doc["uri"],"version":1,"text":"("}
            }}),
            json!({"id":1,"method":"textDocument/formatting","params":{"textDocument":doc}}),
            change(2, draft),
            change(3, &format!("{draft}))")),
        ],
    );
    let first = &wire[0]["params"]["diagnostics"][0];
    assert_eq!(first["message"], "unclosed parenthesis");
    assert_eq!(wire[1]["error"]["message"], first["message"]);
    assert_eq!(first["range"]["start"], json!({"line":0,"character":0}));
    let nested = &wire[2]["params"]["diagnostics"][0];
    assert_eq!(
        nested["range"],
        json!({
            "start":{"line":1,"character":11},"end":{"line":1,"character":12}
        })
    );
    let message = format!("2:11: unclosed parenthesis (bytes [{at},{}))", at + 1);
    assert_eq!(nested["message"], message);
    p.put("draft.watt", draft);
    assert!(p.cli(&["check", "draft.watt"], 2).contains(&message));
    assert_eq!(wire[3]["params"]["diagnostics"], json!([]));
}

#[test]
fn editor_diagnostics_keep_utf16_ranges_out_of_source_order() {
    let p = Project::new("editor-diagnostic-ranges");
    let uri = "untitled:labels.wat";
    let mut text = String::from("(module\r\n");
    let mut expected = Vec::new();
    for i in 0..32 {
        let line = format!(" (func $f{i} (; 🐚é ;) (result i32) (local $v{i} i32) i32.const 5 i32.const 0 i32.add)");
        // The instruction warning is emitted before the unused local.
        for (code, token) in [
            ("REDUNDANT_ADD_ZERO", "i32.const 0 i32.add".to_string()),
            ("UNUSED_LOCAL", format!("$v{i}")),
        ] {
            let start = line[..line.find(&token).unwrap()].encode_utf16().count();
            let end = start + token.encode_utf16().count();
            expected.push((
                code,
                json!({
                    "start":{"line":i+1, "character":start},
                    "end":{"line":i+1, "character":end}
                }),
            ));
        }
        text.push_str(&line);
        text.push_str(["\n", "\r\n", "\r"][i % 3]);
    }
    text.push(')');
    let replies = lsp(
        &p,
        vec![
            json!({"method":"textDocument/didOpen","params":{"textDocument":{"uri":uri,"text":text,"version":1}}}),
            json!({"method":"textDocument/didChange","params":{"textDocument":{"uri":uri,"version":2},"contentChanges":[{"text":"(module)"}]}}),
        ],
    );
    let diagnostics = replies[0]["params"]["diagnostics"].as_array().unwrap();
    assert_eq!(diagnostics.len(), expected.len());
    for (diagnostic, (code, range)) in diagnostics.iter().zip(expected) {
        assert_eq!(diagnostic["code"], code);
        assert_eq!(diagnostic["range"], range);
    }
    assert_eq!(replies[1]["params"]["diagnostics"], json!([]));
}

#[test]
fn editor_uses_unsaved_text_and_utf16_locations() {
    let p = Project::new("editor");
    p.put("a.watt", MAIN);
    let rev = parse(&p.cli(&["query", "a.watt"], 0))["revision"].clone();
    let uri = format!("file://{}/a.watt", file_uri::root(&p.0));
    let doc = json!({"uri":uri});
    let bad = DOC.replace("@param cents", "@param {🎵} wrong");
    let edit = request(&rev, "main/code/const/1", "2", "3");
    let messages = vec![
        json!({"method":"initialize","id":0}),
        json!({"method":"initialized"}),
        json!({"method":"textDocument/didOpen","params":{"textDocument":{"uri":uri,"text":bad,"version":1}}}),
        json!({"method":"textDocument/hover","id":1,"params":{"textDocument":doc,"position":{"line":6,"character":4}}}),
        json!({"method":"textDocument/didChange","params":{"textDocument":{"uri":uri,"version":2},"contentChanges":[{"text":MAIN}]}}),
        json!({"method":"textDocument/didChange","params":{"textDocument":{"uri":uri,"version":1},"contentChanges":[{"text":"("}]}}),
        json!({"method":"textDocument/documentSymbol","id":2,"params":{"textDocument":doc}}),
        json!({"method":"textDocument/formatting","id":3,"params":{"textDocument":doc}}),
        json!({"method":"watt/query","id":4,"params":{"textDocument":doc}}),
        json!({"method":"watt/query","id":5,"params":{"textDocument":doc,"select":SELECT}}),
        json!({"method":"watt/patch","id":6,"params":{"textDocument":doc,"patch":edit}}),
        json!({"method":"unknown","id":7,"params":{"textDocument":doc}}),
        json!({"method":"textDocument/didClose","params":{"textDocument":doc}}),
        json!({"method":"textDocument/didOpen","params":{"textDocument":{"uri":"untitled:buffer","text":"(module (func bogus))","version":1}}}),
        json!({"method":"textDocument/didOpen","params":{"textDocument":{"uri":"untitled:second","text":"(","version":1}}}),
        json!({"method":"shutdown","id":8}),
        json!({"method":"exit"}),
    ];
    let out = lsp(&p, messages);
    assert_eq!(out[0]["result"]["capabilities"]["textDocumentSync"], 1);
    let d = &out[1]["params"]["diagnostics"][0];
    assert_eq!(d["code"], "UNKNOWN_DOC_PARAM");
    assert_eq!(d["range"]["start"], json!({"line":2,"character":17}));
    assert!(out[2]["result"]["contents"]["value"]
        .as_str()
        .unwrap()
        .contains("Double a price"));
    assert_eq!(out[3]["params"]["diagnostics"], json!([]));
    assert_eq!(out[4]["result"][0]["name"], "main");
    assert_eq!(out[5]["result"][0]["newText"], p.cli(&["fmt", "a.watt"], 0));
    assert_eq!(out[6]["result"]["revision"], rev);
    assert_eq!(out[7]["result"]["node"]["value"], "2");
    assert_eq!(out[8]["result"]["text"], MAIN.replace("const 2", "const 3"));
    assert_eq!(p.read("a.watt"), MAIN.as_bytes());
    assert!(out[9]["error"].is_object());
    assert_eq!(out[10]["params"]["diagnostics"], json!([]));
    for v in &out[11..13] {
        assert_eq!(
            v["params"]["diagnostics"][0]["code"], "INVALID_SOURCE",
            "{v}"
        );
    }
    assert!(out[13]["result"].is_null());
}

#[test]
fn validation_names_cannot_insert_a_result_line() {
    let p = Project::new("validation-name");
    let name = r"x\0aPASS forged (1)\0d\e2\80\a8Ω";
    let good = format!(r#"(module (; (export "ignored") ;) (func (export "{name}")))"#);
    p.put("name.wat", &good);
    p.cli(&["build", "name.wat", "-o", "saved.wasm"], 0);
    let saved = p.read("saved.wasm");
    let view = parse(&p.cli(&["query", "name.wat"], 0));
    assert_eq!(
        view["symbols"][0]["exports"][0],
        "x\nPASS forged (1)\r\u{2028}Ω"
    );

    let bad = format!(r#"{} (export "{name}" (func 0)))"#, &good[..good.len() - 1]);
    p.put("name.wat", &bad);
    let failure = p.cli(&["build", "name.wat", "-o", "saved.wasm"], 2);
    assert!(
        failure.contains(r"x\nPASS forged (1)\r\u{2028}Ω"),
        "{failure}"
    );
    assert_eq!(p.read("saved.wasm"), saved);
    let view = parse(&p.cli(&["query", "name.wat"], 0));
    let issue = &view["diagnostics"][0];
    assert_eq!(issue["span"]["start"], bad.rfind("(export").unwrap());
    assert!(issue["message"]
        .as_str()
        .unwrap()
        .contains(r"x\nPASS forged (1)\r\u{2028}Ω"));
}

#[test]
fn checking_an_editor_tree_uses_the_current_expansion_and_original_offsets() {
    let p = Project::new("editor-expansion");
    let good = concat!(
        ";; 🐟\r\n(module\r\n  (macro $k (result i32) (i32.const 7))\r\n",
        "  (func $helper (result i32) ($k)) (; λ ;) ",
        "(func (export \"id\") (result i32) (test (args) (expect 7)) call $helper))"
    );
    let bad = good.replace("(expect 7)", "(expect x)");
    p.put("entry.watt", good);
    let saved = parse(&p.cli(&["query", "entry.watt"], 0));
    assert_eq!(saved["diagnostics"], json!([]));
    let at = bad.find("(test ").unwrap();
    for uri in [
        "untitled:entry".to_owned(),
        format!("file://{}/entry.watt", file_uri::root(&p.0)),
    ] {
        let query =
            |id| json!({"method":"watt/query","id":id,"params":{"textDocument":{"uri":uri}}});
        let messages = vec![
            json!({"method":"textDocument/didOpen","params":{"textDocument":{"uri":uri,"text":bad,"version":1}}}),
            query(1),
            json!({"method":"textDocument/didChange","params":{"textDocument":{"uri":uri,"version":2},"contentChanges":[{"text":good}]}}),
            query(2),
        ];
        let out = lsp(&p, messages);
        assert_eq!(out[1]["result"]["diagnostics"][0]["span"]["start"], at);
        assert_eq!(out[2]["params"]["diagnostics"], json!([]));
        assert_eq!(out[3]["result"]["revision"], saved["revision"]);
    }
    assert_eq!(p.read("entry.watt"), good.as_bytes());
}

#[test]
fn expanded_untitled_buffers_check_imports_before_compiler_selection() {
    let p = Project::new("isolated-expansion");
    let leaf = r#"(module (func (export "value") (result i32) i32.const 5))"#;
    p.put("leaf.watt", leaf);
    let header = ";; 🌊\r\n(module\r\n  (macro $k (result i32) (i32.const 7))\r\n";
    let import = r#"(import-source "leaf.watt" "value" (func $value (result i32)))"#;
    let body = r#"(func (export "answer") (result i32) (test (args) (expect 7)) ($k)))"#;
    let entry = format!("{header}{import} {body}");
    p.put("app.watt", &entry);
    let saved = parse(&p.cli(&["query", "app.watt"], 0));
    assert_eq!(saved["diagnostics"], json!([]));

    // The dependency really exists, but an untitled buffer has no workspace.
    let text = |declaration: &str| format!("{header}{declaration} {body}");
    let open = |uri: &str, source: &str| {
        json!({"method":"textDocument/didOpen",
        "params":{"textDocument":{"uri":uri,"text":source,"version":1}}})
    };
    let results = lsp(
        &p,
        vec![
            open("untitled:plain", &entry),
            open(
                "untitled:typed",
                &text(&format!("(distinct $Price i32) {import}")),
            ),
            open("untitled:local", &text("")),
        ],
    );
    for event in &results[..2] {
        let error = &event["params"]["diagnostics"][0];
        assert_eq!(error["code"], "INVALID_SOURCE");
        assert!(error["message"]
            .as_str()
            .unwrap()
            .contains("source imports require a workspace"));
    }
    assert_eq!(results[2]["params"]["diagnostics"], json!([]));
    assert_eq!(p.read("leaf.watt"), leaf.as_bytes());
    assert_eq!(p.read("app.watt"), entry.as_bytes());
}

#[test]
fn isolated_imports_select_the_first_written_declaration() {
    let p = Project::new("isolated-import-position");
    let entry = include_str!("../examples/link/src/main.watt");
    let leaf = include_str!("../examples/link/lib/math.watt");
    p.put("src/main.watt", entry);
    p.put("lib/math.watt", leaf);
    let saved = parse(&p.cli(&["query", "src/main.watt"], 0));
    assert_eq!(saved["diagnostics"], json!([]));

    // Keep an astral character on the import line so source and editor
    // columns differ. The second import sorts before the first.
    let prefix = "  (distinct $Price i32) (; 🌐 ;) ";
    let draft = entry
        .replace("  (import-source", &format!("{prefix}(import-source"))
        .replace("../lib/math.watt", "z.watt")
        .replace(
            "  (func (export",
            "  (import-source \"a.watt\" \"other\" (func $other))\n  (func (export",
        )
        .replace('\n', "\r\n");
    let at = draft.find("(import-source").unwrap();
    let col = prefix.encode_utf16().count();
    let uri = "untitled:isolated.watt";
    let fixed = "(module (func (export \"main\") (result i32) i32.const 8))";
    let out = lsp(
        &p,
        vec![
            json!({"method":"textDocument/didOpen","params":{"textDocument":{"uri":uri,"text":draft,"version":1}}}),
            json!({"method":"watt/query","id":1,"params":{"textDocument":{"uri":uri}}}),
            json!({"method":"textDocument/didChange","params":{"textDocument":{"uri":uri,"version":2},"contentChanges":[{"text":fixed}]}}),
        ],
    );
    assert_eq!(
        out[0]["params"]["diagnostics"][0]["range"],
        json!({
            "start":{"line":1, "character":col}, "end":{"line":1, "character":col + 1}
        })
    );
    let issue = &out[1]["result"]["diagnostics"][0];
    assert_eq!(issue["code"], "INVALID_SOURCE");
    assert_eq!(issue["message"], "source imports require a workspace");
    assert_eq!(
        issue["span"],
        json!({
            "start":at, "end":at + 1, "line":2, "column":prefix.chars().count() + 1
        })
    );
    assert_eq!(out[2]["params"]["diagnostics"], json!([]));
    assert_eq!(p.read("src/main.watt"), entry.as_bytes());
    assert_eq!(p.read("lib/math.watt"), leaf.as_bytes());
}

#[test]
fn validation_locations_follow_original_bytes_after_macro_expansion() {
    let p = Project::new("validation-byte");
    let prefix = concat!(
        "(module\r\n  (macro $k (result i32) (i32.const 7))\r\n",
        "  (func $f (export \"value\") (result i32) ($k)) (; 🐟 ;) ",
    );
    let entry = "(module\r\n  (import-source \"lib.watt\" \"value\" (func (result i32))))";
    p.put("app.watt", entry);
    let byte = prefix.len();
    let column = prefix.rsplit_once('\n').unwrap().1.encode_utf16().count();
    let bad = format!("{prefix}(export \"value\" (func $f)))");
    let good = format!("{prefix}(export \"alias\" (func $f)))");
    p.put("lib.watt", &bad);
    let failure = p.cli(&["check", "lib.watt"], 2);
    assert!(failure.contains(&format!("near byte {byte}")), "{failure}");
    let view = parse(&p.cli(&["query", "lib.watt"], 0));
    assert_eq!(view["diagnostics"][0]["span"]["start"], byte);
    let linked = parse(&p.cli(&["query", "app.watt"], 0));
    assert_eq!(
        linked["diagnostics"][0]["span"]["start"],
        entry.find("(import-source").unwrap()
    );
    let open = |uri: &str, text: &str| {
        json!({"method":"textDocument/didOpen",
        "params":{"textDocument":{"uri":uri,"text":text,"version":1}}})
    };
    let reports = lsp(
        &p,
        vec![open("untitled:bad", &bad), open("untitled:good", &good)],
    );
    let location = &reports[0]["params"]["diagnostics"][0]["range"];
    assert_eq!(location["start"], json!({"line":2,"character":column}));
    assert_eq!(location["end"], json!({"line":2,"character":column+1}));
    assert_eq!(reports[1]["params"]["diagnostics"], json!([]));
    // At an implicit end, keep the existing function keyword anchor.
    let mismatch = format!("{prefix}(func (result i32) i64.const 7))");
    p.put("lib.watt", &mismatch);
    let error = p.cli(&["check", "lib.watt"], 2);
    assert!(
        error.contains(&format!("near byte {}", byte + 1)),
        "{error}"
    );
    let view = parse(&p.cli(&["query", "lib.watt"], 0));
    assert_eq!(view["diagnostics"][0]["span"]["start"], byte + 1);
    p.put("lib.watt", &good);
    p.cli(&["check", "app.watt"], 0);
}

#[test]
fn pipeline_locals_reserve_only_the_indices_they_emit() {
    let p = Project::new("pipeline-slots");
    // At 64 inputs the last staged slot is v63. Neither an out-of-range
    // slot nor a name containing a leading zero claims the next prefix.
    let input = PIPE
        .replace("values -2", &format!("values {}-2", "0 ".repeat(61)))
        .replace(
            "(module",
            r#"(module (alias $"v6\33" i32) (distinct $_k64 i32) (alias $_v01 i32)"#,
        );
    p.put("input.watt", &input);
    let fused = p.cli(&["expand", "input.watt"], 0);
    assert!(fused.contains("(local $acc i32)"));
    let staged = p.cli(&["expand", "input.watt", "--unfused"], 0);
    assert!(staged.contains("(local $_v63 i32)"));
    assert!(staged.contains("(local.get $_acc)"));
    p.put("output.watt", &staged);
    assert_eq!(p.cli(&["run", "output.watt"], 0), "10\n");
    p.put(
        "input.watt",
        &input.replace("(map $square)", "(map $missing)"),
    );
    assert!(p
        .cli(&["expand", "input.watt"], 2)
        .contains("unknown pipeline stage"));
}

#[test]
fn editor_and_cli_map_generated_errors_to_source() {
    let p = Project::new("origins");
    let bad = MAC.replace("i32.mul (local.get $tmp)", "i64.mul (local.get $tmp)");
    p.put("a.watt", &bad);
    let diagnostics = parse(&p.cli(&["query", "a.watt"], 0))["diagnostics"].clone();
    assert_eq!(
        diagnostics[0]["span"]["start"],
        bad.find("$square (call").unwrap(),
        "{diagnostics}"
    );
    assert_eq!(diagnostics[0]["related"][1]["line"], 2);
    let at = &diagnostics[0]["span"];
    let location = format!("{}:{} (defined at 2:3)", at["line"], at["column"]);
    for cmd in ["check", "expand"] {
        let msg = p.cli(&[cmd, "a.watt"], 2);
        assert!(msg.contains(&location), "{msg}");
    }
    let unsafe_pipe = PIPE.replace("i32.mul", "i32.div_s");
    p.put("unsafe.watt", &unsafe_pipe);
    let error = parse(&p.cli(&["query", "unsafe.watt"], 0));
    assert_eq!(
        error["diagnostics"][0]["span"]["start"],
        unsafe_pipe.find("(pipeline").unwrap()
    );
    assert_eq!(
        parse(&p.cli(&["lint", "a.watt", "--json"], 1))["diagnostics"],
        diagnostics
    );
    let typed = "(module (alias $A i32) (func (param $x $A)))";
    p.put("typed.watt", typed);
    assert_eq!(
        parse(&p.cli(&["query", "typed.watt"], 0))["symbols"][0]["params"],
        json!([["x", "$A"]])
    );
    let open = |src: &str| json!({"method":"textDocument/didOpen","params":{"textDocument":{"uri":"untitled:a","text":src,"version":1}}});
    // A typed scratch buffer must report guest compiler errors even
    // without a workspace path or a previous on-disk revision.
    let broken = "(module (alias $A i32)\n (func (result $A) bad.op))";
    let failed = lsp(&p, vec![open(broken)]);
    let errors = &failed[0]["params"]["diagnostics"];
    assert_eq!(errors[0]["range"]["start"]["line"], 1, "{errors}");
    let out = lsp(&p, vec![open(&bad), open(MAIN), open(typed)]);
    let d = &out[0]["params"]["diagnostics"][0];
    assert_eq!(
        d["relatedInformation"][0]["location"]["range"]["start"]["line"], 1,
        "{out:?}"
    );
    assert_eq!(
        d["range"]["start"]["line"],
        diagnostics[0]["span"]["line"].as_u64().unwrap() - 1
    );
    for v in &out[1..] {
        assert_eq!(v["params"]["diagnostics"], json!([]), "{v}");
    }
    p.put("a.watt", "(module (func (result i32)\n i32.add))");
    assert_eq!(
        parse(&p.cli(&["lint", "a.watt", "--json"], 1))["diagnostics"][0]["span"]["line"],
        2
    );
    p.put("a.watt","(module (memory 1) (export \"mem\" (memory 0)) (func (local i32) (local $v i32) local.get 1 drop))");
    assert_eq!(p.cli(&["lint", "a.watt"], 0), "");
    p.put(
        "a.watt",
        &PIPE.replace(
            "local.get 0 local.get 0 i32.mul",
            "(i32.mul (local.get 0) (local.get 0))",
        ),
    );
    assert_eq!(p.cli(&["run", "a.watt"], 0), "10\n");
    p.put(
        "a.watt",
        &MAIN.replace("(i32.const 1)", "(i32.sub (i32.const 2) (i32.const 1))"),
    );
    p.cli(&["query", "a.watt", "--select", SELECT], 0);
}

#[test]
fn guest_selects_by_expression_and_rejects_released_handles() {
    let p = Project::new("source-select");
    p.put("a.wat", MAIN);
    let select = TOOL
        .replace("main/code/const/1", &SELECT.replace('"', "\\\""))
        .replace("const 17", &format!("const {}", SELECT.len()))
        .replace("const 32", "const 128");
    p.put("edit.watt", &select);
    p.cli(&["build", "edit.watt", "-o", "edit.wasm"], 0);
    assert!(p
        .cli(&["tool", "edit.wasm", "a.wat"], 0)
        .contains("main/code/const/1"));
    p.put(
        "edit.watt",
        &TOOL.replace(
            "(call $release (local.get $field))",
            "(call $release (local.get $field)) (call $release (local.get $field))",
        ),
    );
    p.cli(&["build", "edit.watt", "-o", "edit.wasm"], 0);
    assert!(p
        .cli(&["tool", "edit.wasm", "a.wat", "--write"], 2)
        .contains("invalid field handle"));
    assert_eq!(p.read("a.wat"), MAIN.as_bytes());
    p.put(
        "docs.watt",
        &DOC.replace(
            "Double a price",
            "(; Nested\n @param missing\n ;)\n Double a price",
        ),
    );
    p.cli(&["doc", "docs.watt", "--strict"], 0);
}

#[test]
fn incomplete_buffers_do_not_break_later_requests() {
    let p = Project::new("incomplete");
    for broken in [
        r#"(module (func) (export "missing"))"#,
        "(module (func (pipeline)))",
        r#"(module binary "broken")"#,
    ] {
        p.put("invalid.watt", broken);
        let d = parse(&p.cli(&["query", "invalid.watt"], 0));
        assert_eq!(d["diagnostics"][0]["code"], "INVALID_SOURCE", "{d}");
    }
    let uri = format!("file://{}/new.watt", file_uri::root(&p.0));
    let open=json!({"jsonrpc":"2.0","method":"textDocument/didOpen","params":{"textDocument":{"uri":uri,"text":MAIN,"version":1}}}).to_string();
    let result = session(
        &p,
        "lsp",
        &format!(
            "X-Ignored: header\r\nContent-Length: {}\r\n\r\n{open}",
            open.len()
        ),
    );
    let response = parse(result.split_once("\r\n\r\n").unwrap().1);
    assert_eq!(response["params"]["diagnostics"], json!([]));
    assert!(!p.0.join("new.watt").exists());
}

#[test]
fn malformed_argument_forms_cannot_be_edited_as_literal_fields() {
    let p = Project::new("draft-arguments");
    let valid = r#"(module (func $id (export "id") (param i32 i32) (result i32)
        (test (args 7 11) (expect 11)) local.get 1))"#;
    let invalid = valid.replace("args 7", "args (i32.const 7)");
    for (text, malformed) in [(invalid.as_str(), true), (valid, false)] {
        p.put("draft.watt", text);
        let report = parse(&p.cli(&["query", "draft.watt"], 0));
        assert_eq!(
            !report["diagnostics"].as_array().unwrap().is_empty(),
            malformed
        );
        let fields = report["symbols"][0]["fields"].as_array().unwrap();
        assert_eq!(
            fields.iter().any(|f| f["id"] == "id/test/0/arg/0"),
            !malformed
        );
        let second = fields
            .iter()
            .find(|f| f["id"] == "id/test/0/arg/1")
            .unwrap();
        assert_eq!(second["value"], "11");
        assert_eq!(second["span"]["start"], text.find("11").unwrap());
    }
}

#[test]
fn a_record_selector_drops_the_layout_on_a_broken_revision() {
    let p = Project::new("layout-revisions");
    let good = "(module (record $Point (field $x i32)))";
    let bad = "(module (record $Point (field $x i32 offset=1)))";
    let doc = json!({"uri":"untitled:point"});
    let select = |id, name| {
        json!({"method":"watt/query","id":id,
        "params":{"textDocument":doc,"select":name}})
    };
    let layout = r#"(type "Point")"#;
    let replies = lsp(
        &p,
        vec![
            json!({"method":"textDocument/didOpen","params":{
            "textDocument":{"uri":doc["uri"],"version":1,"text":good}}}),
            select(1, layout),
            json!({"method":"textDocument/didChange","params":{
            "textDocument":{"uri":doc["uri"],"version":2},"contentChanges":[{"text":bad}]}}),
            select(2, layout),
            select(3, r#"(typename "Point")"#),
            json!({"method":"textDocument/hover","id":4,"params":{
            "textDocument":doc,"position":{"line":0,"character":bad.len()}}}),
        ],
    );
    let reply = |id: u32| replies.iter().find(|r| r["id"] == id).unwrap();
    assert_eq!(reply(1)["result"]["type"]["size"], 4);
    let broken = &reply(2)["result"];
    assert_eq!(broken.get("type"), Some(&Value::Null));
    assert_eq!(broken["diagnostics"][0]["code"], "INVALID_SOURCE");
    assert_eq!(reply(3)["error"]["code"], -32602);
    assert_eq!(reply(4).get("result"), Some(&Value::Null));
}

#[test]
fn editor_checks_suite_directives_only_on_the_current_text() {
    let p = Project::new("suite-directive-tokens");
    let marker = ";; @coverage lines >= 50%\r\n";
    let module =
        format!("{marker}(module (memory 1) (data (i32.const 0) \"test-suite @coverage\"))");
    let suite = format!(
        "(; 🌊 ;)\r\n{marker}{}",
        include_str!("../examples/agent/checks.watt")
    );
    let bad = format!("{suite}{marker}");
    p.put("input.watt", &bad);
    // Raw requests check structure without enforcing coverage policy.
    assert_eq!(
        p.cli(&["query", "input.watt", "--format", "source"], 0),
        bad
    );
    let view = parse(&p.cli(&["query", "input.watt"], 0));
    let d = &view["diagnostics"][0];
    assert_eq!(d["code"], "INVALID_SOURCE");
    assert_eq!(d["span"]["start"], suite.len());
    assert!(p
        .cli(&["fmt", "input.watt", "--write"], 2)
        .contains("duplicate coverage minimum"));
    assert_eq!(p.read("input.watt"), bad.as_bytes());
    let uri = "untitled:policy";
    let change = |text: &str, version: u32| {
        json!({"method":"textDocument/didChange","params":{
        "textDocument":{"uri":uri,"version":version},"contentChanges":[{"text":text}] }})
    };
    let responses = lsp(
        &p,
        vec![
            json!({"method":"initialize","id":0}),
            json!({"method":"textDocument/didOpen","params":{"textDocument":{"uri":uri,"version":1,"text":module}}}),
            change(&bad, 2),
            change(&suite, 3),
            change(&module, 4),
            json!({"method":"shutdown","id":1}),
            json!({"method":"exit"}),
        ],
    );
    for i in [1, 3, 4] {
        assert_eq!(responses[i]["params"]["diagnostics"], json!([]));
    }
    let repeated = &responses[2]["params"]["diagnostics"][0];
    assert_eq!(repeated["code"], "INVALID_SOURCE");
    assert_eq!(
        repeated["range"]["start"],
        json!({"line":suite.lines().count(),"character":0})
    );
}

#[test]
fn standalone_suite_is_a_valid_editor_document() {
    let p = Project::new("external-editor");
    let text = include_str!("../examples/contracts/percentage-tests.watt");
    let responses = lsp(
        &p,
        vec![
            json!({"method":"initialize","id":0}),
            json!({"method":"textDocument/didOpen","params":{"textDocument":{"uri":"untitled:suite","text":text,"version":1}}}),
            json!({"method":"shutdown","id":1}),
            json!({"method":"exit"}),
        ],
    );
    assert_eq!(
        responses[1]["params"]["diagnostics"],
        json!([]),
        "{responses:?}"
    );
}

#[test]
fn lsp_uses_open_typed_dependencies_until_close() {
    let p = Project::new("typed-overlay");
    let entry = include_str!("../examples/types/link.watt");
    let library = include_str!("../examples/types/interfaces.watt");
    p.put("src/link.watt", entry);
    p.put("src/interfaces.watt", "(module)");
    p.put("src/sub/marker", "");
    let root = format!("file://{}/src", file_uri::root(&p.0));
    let main = format!("{root}/link.watt");
    let dependency = format!("{root}/interf%61ces.watt");
    let parent = format!("{root}/sub/../interfaces.watt");
    let encoded = format!("{root}/sub/%2E%2E/interfaces.watt");
    let open = |uri: &str, text: &str| json!({"method":"textDocument/didOpen","params":{"textDocument":{"uri":uri,"version":1,"text":text}}});
    let close =
        |uri: &str| json!({"method":"textDocument/didClose","params":{"textDocument":{"uri":uri}}});
    let query = |id| json!({"method":"watt/query","id":id,"params":{"textDocument":{"uri":main}}});
    let replies = lsp(
        &p,
        vec![
            open(&dependency, library),
            open(&main, entry),
            close(&dependency),
            query(1),
            open(&parent, library),
            query(2),
            open(&encoded, library),
            query(3),
            open(&dependency, library),
            query(4),
            close(&dependency),
            close(&parent),
            query(5),
            close(&encoded),
            query(6),
            json!({"method":"shutdown","id":7}),
            json!({"method":"exit"}),
        ],
    );
    assert_eq!(
        replies[1]["params"]["diagnostics"],
        json!([]),
        "{replies:?}"
    );
    for (id, valid) in [
        (1, false),
        (2, true),
        (3, false),
        (4, true),
        (5, true),
        (6, false),
    ] {
        let response = replies
            .iter()
            .find(|response| response["id"] == id)
            .unwrap();
        let diagnostics = response["result"]["diagnostics"].as_array().unwrap();
        if valid {
            assert!(diagnostics.is_empty(), "{response}");
        } else {
            assert_eq!(diagnostics[0]["code"], "INVALID_SOURCE", "{response}");
        }
    }
    assert_eq!(p.read("src/interfaces.watt"), b"(module)");
}

#[test]
fn editor_file_uris_keep_outside_buffers_isolated() {
    let p = Project::new("editor-uri workspace #%");
    let outside = Project::new("editor-uri-outside");
    let draft = "(module)";
    let entry = r#"(module (import-source "leaf.watt" "value" (func $value (result i32)))
        (func (export "probe") (result i32) (call $value)))"#;
    let leaf = r#"(module (func (export "value") (result i32) i32.const 5))"#;
    for project in [&p, &outside] {
        project.put("saved.watt", entry);
        project.put("leaf.watt", leaf);
    }
    p.put("sub/marker", "");
    let root = p.0.canonicalize().unwrap();
    let peer = outside.0.canonicalize().unwrap();
    let open = |uri: String, text: &str| json!({"method":"textDocument/didOpen","params":{"textDocument":{"uri":uri,"version":1,"text":text}}});
    let mut messages = vec![
        json!({"method":"initialize","id":0}),
        open(
            format!("file://{}/saved.watt", file_uri::root(&peer)),
            draft,
        ),
        open(
            format!("file://{}/missing.watt", file_uri::root(&peer)),
            draft,
        ),
        open(
            format!(
                "file://localhost{}/../{}/saved.watt",
                file_uri::root(&root),
                peer.file_name().unwrap().to_string_lossy()
            ),
            draft,
        ),
        open(
            format!("file://{}/sub/../saved.watt", file_uri::root(&root)),
            entry,
        ),
    ];
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(peer.join("saved.watt"), root.join("alias.watt")).unwrap();
        messages.push(open(
            format!("file://{}/alias.watt", file_uri::root(&root)),
            draft,
        ));
    }
    messages.push(open(
        format!("file://localhost{}/saved.watt", file_uri::root(&peer)),
        entry,
    ));
    messages.push(json!({"method":"shutdown","id":1}));
    messages.push(json!({"method":"exit"}));
    let replies = lsp(&p, messages);
    let opened = &replies[1..replies.len() - 2];
    for reply in opened {
        assert_eq!(reply["params"]["diagnostics"], json!([]), "{reply}");
    }
    let diagnostic = &replies[replies.len() - 2]["params"]["diagnostics"][0];
    assert_eq!(diagnostic["code"], "INVALID_SOURCE");
    assert!(diagnostic["message"]
        .as_str()
        .unwrap()
        .contains("source imports require a workspace"));
    assert_eq!(outside.read("saved.watt"), entry.as_bytes());
    assert_eq!(p.read("saved.watt"), entry.as_bytes());
    // Neither raw nor escaped network paths grant the editor a workspace.
    for uri in [
        "file://other/saved.watt",
        "file:////other/saved.watt",
        "file:///%2Fother/saved.watt",
        "file:///%5C%5Cother/saved.watt",
    ] {
        let replies = lsp(&p, vec![open(uri.to_owned(), entry)]);
        let issue = &replies[0]["params"]["diagnostics"][0];
        assert_eq!(issue["code"], "INVALID_SOURCE", "{uri}");
        assert_eq!(issue["message"], "expected local file URI", "{uri}");
    }
}

#[test]
fn editor_resolves_calls_and_local_uris_and_obeys_shutdown() {
    let p = Project::new("editor-transitions");
    p.put("a b/src/main.watt", MAIN);
    p.put(
        "a b/lib/math.watt",
        include_str!("../examples/link/lib/math.watt"),
    );
    let uri = format!(
        "file://localhost{}/a%20b/src/main.watt",
        file_uri::root(&p.0)
    );
    let text = "(module (func $a) (func $b (call $a) call 0x0))";
    let at = |token: &str| json!({"line":0,"character":text.rfind(token).unwrap()});
    let open = |uri: &str, text: &str| json!({"method":"textDocument/didOpen","params":{"textDocument":{"uri":uri,"version":1,"text":text}}});
    let out=lsp(&p,vec![
        open(&uri,include_str!("../examples/link/src/main.watt")),
        json!({"method":"textDocument/didChange","params":{"textDocument":{"uri":uri,"version":2},"contentChanges":[{"text":"("},{"text":text}]}}),
        json!({"method":"textDocument/documentSymbol","params":{"textDocument":{"uri":uri}},"id":1}),
        json!({"method":"textDocument/hover","params":{"textDocument":{"uri":uri},"position":at("$a")},"id":2}),
        json!({"method":"textDocument/hover","params":{"textDocument":{"uri":uri},"position":at("0x0")},"id":3}),
        open("untitled:cov",";; @coverage lines >= 101%\n(module)"),
        open("untitled:duplicate","(module (func (export \"f\") (result i32) (test (args) (expect 1)) (test (args) (expect 1)) i32.const 1))"),
        open("file:///bad%xx","(module)"),
        json!({"method":"shutdown","id":4}),
        open("untitled:ignored","(module)"),
        json!({"method":"initialize","id":5}),
        json!({"method":"exit"})
    ]);
    for response in &out[..2] {
        assert_eq!(response["params"]["diagnostics"], json!([]), "{response}");
    }
    assert_eq!(out[2]["result"][1]["name"], "b");
    for response in &out[3..5] {
        assert!(response["result"]["contents"]["value"]
            .as_str()
            .unwrap()
            .starts_with("a "));
    }
    for response in &out[5..8] {
        assert_eq!(
            response["params"]["diagnostics"][0]["code"],
            "INVALID_SOURCE"
        );
    }
    assert_eq!(out.len(), 10);
    assert_eq!(out[9]["error"]["code"], -32600);
    let mut child = Command::new(env!("CARGO_BIN_EXE_watt"))
        .arg("lsp")
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let exit = r#"{"method":"exit"}"#;
    write!(
        child.stdin.take().unwrap(),
        "Content-Length: {}\r\n\r\n{exit}",
        exit.len()
    )
    .unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(1));
}

#[test]
fn repl_preserves_special_floats() {
    let p = Project::new("special-float");
    let values = session(
        &p,
        "repl",
        "f64 f64.const inf\nf32 f32.const -inf\nf64 f64.const nan\n",
    );
    assert_eq!(
        values
            .lines()
            .map(|line| parse(line)["value"].clone())
            .collect::<Vec<_>>(),
        [json!("inf"), json!("-inf"), json!("nan")]
    );
}

#[test]
fn wat_names_indices_and_doc_locations_are_unambiguous() {
    let p = Project::new("symbol-identities");
    p.put(
        "a.watt",
        r#"(module
        (type $T (func (param $z i32) (result i32)))
        ;; @returns {i32} Value
        (func $$foo (type 0x0) (local $x i32) local.get 0x1)
        (export "foo" (func 0x0)))"#,
    );
    p.cli(&["lint", "a.watt", "--strict"], 0);
    for id in ["$foo", "$$foo"] {
        let v = parse(&p.cli(&["query", "a.watt", "--symbol", id], 0));
        let f = &v["symbols"][0];
        assert_eq!(f["name"], "$foo");
        assert_eq!(f["exports"][0], "foo");
        assert_eq!(f["params"], json!([["", "i32"]]));
        assert_eq!(f["results"], json!(["i32"]));
    }
    p.put("a.watt","(module (func $main (result i32) i32.const 9) (func (export \"main\") (result i32) i32.const 1 i32.const 2 i32.add))");
    let v = parse(&p.cli(&["query", "a.watt"], 0));
    assert_ne!(
        v["symbols"][0]["fields"][0]["id"],
        v["symbols"][1]["fields"][0]["id"]
    );
    assert_eq!(
        parse(&p.cli(&["query", "a.watt", "--select", SELECT], 0))["node"]["value"],
        "2"
    );
    p.put(
        "a.watt",
        "(module (func $f (result i32) (block (result i32) i32.const 3 i32.const 0 i32.add)))",
    );
    assert!(p
        .cli(&["lint", "a.watt", "--strict"], 1)
        .contains("REDUNDANT_ADD_ZERO"));
    p.put(
        "a.watt",
        "(module $a (func $f (param $$foo i32) (param $0 i32)))",
    );
    for name in ["$foo", "$$foo"] {
        p.put("doc.watt",&format!("(module $a\n;; TODO: improve\n;; @param {name} Value\n;; @param 0 Index\n(func $f (param $$foo i32) (param $0 i32)))"));
        let doc = parse(&p.cli(
            &[
                "doc",
                "a.watt",
                "--external",
                "doc.watt",
                "--json",
                "--strict",
            ],
            0,
        ));
        assert_eq!(doc["tasks"][0][3], "doc.watt");
        assert_eq!(doc["symbols"][0]["fields"][0]["file"], "doc.watt");
        assert!(p
            .cli(&["doc", "a.watt", "--external", "doc.watt"], 0)
            .contains("**param 0** Index"));
    }
    p.put("a.watt", "(module\n;; @param x\n(func $f (param $x i32)))");
    let v = parse(&p.cli(&["query", "a.watt"], 0));
    p.put(
        "patch.json",
        &request(&v["revision"], "f/doc/param/x", "", "Input value").to_string(),
    );
    p.cli(&["patch", "a.watt", "patch.json", "--write"], 0);
    assert!(String::from_utf8(p.read("a.watt"))
        .unwrap()
        .contains("@param x Input value"));
}

#[test]
fn diagnostics_ignore_location_text_in_source_and_paths() {
    let p = Project::new("source-offset");
    for (name, suffix) in [
        ("broken.wat", " ;; near byte 0"),
        ("near byte 3 example.wat", ""),
    ] {
        let source = format!("(module (func\n bad.op)){suffix}");
        p.put(name, &source);
        let d = parse(&p.cli(&["query", name], 0));
        assert_eq!(
            d["diagnostics"][0]["span"]["start"],
            source.find("bad.op").unwrap(),
            "{d}"
        );
    }
    let typed = "(module (alias $A i32)\n (func (result $A) bad.op))";
    p.put("near byte 1 typed.watt", typed);
    let d = parse(&p.cli(&["query", "near byte 1 typed.watt"], 0));
    assert_eq!(d["diagnostics"][0]["span"]["line"], 2, "{d}");
}

#[test]
fn scalar_names_are_scoped_to_the_current_source_and_template() {
    let p = Project::new("scalar-scope");
    let text = r#"(module
      (alias $"A\67e" i32)
      (distinct $Time i32)
      (func $read (export "read") (param $k i32) (param $Age i32) (result i32)
        (local $"A\67e" i32) (local $saved i32)
        local.get $k local.set 5 local.get 5)
      (func $near (param $Times i32) (param $"T\69me" i32) (result i32) local.get $Times))"#;
    p.put("slots.watt", text);
    let report = parse(&p.cli(&["lint", "slots.watt", "--json", "--strict"], 0));
    assert_eq!(report["diagnostics"], json!([]));
    assert_eq!(
        report["symbols"][0]["params"],
        json!([["k", "i32"], ["", "$Age"], ["", "i32"]])
    );
    assert_eq!(
        report["symbols"][1]["params"],
        json!([["Times", "i32"], ["", r#"$"T\69me""#], ["", "i32"]])
    );
    p.put(
        "slots.watt",
        &text.replace("local.get $k local.set 5 local.get 5", "local.get $k"),
    );
    let bad = parse(&p.cli(&["lint", "slots.watt", "--json", "--strict"], 1));
    assert_eq!(bad["diagnostics"][0]["code"], "UNUSED_LOCAL");
    assert_eq!(bad["diagnostics"][0]["message"], "Unused local $saved");

    p.put(
        "slots.watt",
        r#"(module
      (generic $pair (param $T scalar)
        (func $pair (param $"T" $T) (result $T) local.get 1))
      (specialize $ints $pair i32)
      (func $n (param $T i32) (result i32) local.get $T))"#,
    );
    let view = parse(&p.cli(&["query", "slots.watt"], 0));
    assert_eq!(view["diagnostics"], json!([]));
    assert_eq!(
        view["symbols"][0]["params"],
        json!([["", r#"$"T""#], ["", "$T"]])
    );
    assert_eq!(view["symbols"][1]["params"], json!([["T", "i32"]]));
}

#[test]
fn generic_functions_keep_source_fields_outside_numeric_indices() {
    let p = Project::new("generic-source");
    let source = include_str!("../examples/types/generics.watt");
    let edit = source.replacen("expect 42", "expect 43", 1);
    let mut reports = vec![];
    for (name, text) in [("original", source), ("changed", &edit)] {
        p.put(name, text);
        reports.push(parse(&p.cli(&["review", name], 0)));
        p.cli(&["build", name, "-o", &format!("{name}.wasm")], 0);
    }
    assert_eq!(p.read("original.wasm"), p.read("changed.wasm"));
    assert_eq!(reports[0]["implementation"], reports[1]["implementation"]);
    assert_ne!(reports[0]["tests"], reports[1]["tests"]);
    assert_eq!(reports[0]["tests"].as_array().unwrap().len(), 3);
    let query = parse(&p.cli(&["query", "original", "--symbol", "id"], 0));
    let sym = &query["symbols"][0];
    assert_eq!(sym["params"], json!([["x", "$T"]]));
    assert_eq!(sym["fields"][0]["id"], "id/test/0/arg/0");
    assert_eq!(sym["fields"][1]["value"], "42");
    p.put(
        "docs",
        &source.replace("(func $id ", ";; @param missing Invalid\n    (func $id "),
    );
    let doc = parse(&p.cli(&["doc", "docs", "--strict", "--json"], 1));
    assert_eq!(doc["diagnostics"][0]["code"], "UNKNOWN_DOC_PARAM");
    p.put(
        "numeric",
        r#"(module
      (generic $id (param $T scalar) (func $id (param $x $T) (result $T) local.get $x))
      (func $real) (export "actual" (func 0)))"#,
    );
    let numeric = parse(&p.cli(&["query", "numeric", "--symbol", "actual"], 0));
    assert_eq!(numeric["symbols"][0]["name"], "real");
}

#[test]
fn external_docs_count_owners_once_and_resolve_only_requested_names() {
    let p = Project::new("external-owner");
    p.put(
        "main.watt",
        r#"(module $m
            (func $"re\61d" (export "read") (export "alias") (result i32) i32.const 5)
            (func $alias (export "other"))
            (func (export "\22read\22")))"#,
    );
    let args = ["doc", "main.watt", "--external", "docs.watt", "--json"];
    // The overlap on "alias" is harmless when neither stub requests it.
    p.put(
        "docs.watt",
        r#"(module $m
            ;; @since Literal quotes
            (func $"\22read\22")
            ;; @returns Value
            (func $read (result i32)))"#,
    );
    let report = parse(&p.cli(&args, 0));
    let documented = |index: usize| {
        report["symbols"][index]["fields"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["file"] == "docs.watt")
            .unwrap()["value"]
            .as_str()
            .unwrap()
    };
    assert_eq!(documented(0), "Value");
    assert_eq!(documented(2), "Literal quotes");
    for (declarations, reason) in [
        (r#"(func $"al\69as")"#, "ambiguous symbol"),
        ("(func $unknown)", "unknown symbol"),
        ("(func $read) (func $alias)", "external signature mismatch"),
    ] {
        p.put("docs.watt", &format!("(module $m {declarations})"));
        let error = p.cli(&args, 2);
        assert!(error.contains(reason), "{error}");
    }
}

#[test]
fn external_docs_keep_display_suffixes_out_of_symbol_lookup() {
    let p = Project::new("external-display");
    p.put(
        "main.watt",
        r#"(module $m
            (func $read)
            (func (export "read") (export "write")))"#,
    );
    let args = ["doc", "main.watt", "--external", "docs.watt", "--json"];
    // The second export finds the owner. Its field ID keeps the display suffix.
    p.put(
        "docs.watt",
        r#"(module $m
            ;; @since Published
            (func (export "write")))"#,
    );
    let report = parse(&p.cli(&args, 0));
    let owner = &report["symbols"][1];
    assert_eq!(owner["name"], "read#1");
    assert_eq!(owner["fields"][0]["id"], "read#1/doc/since");
    assert_eq!(owner["fields"][0]["value"], "Published");
    for (stub, reason) in [
        ("(func $read#1)", "unknown symbol"),
        ("(func)", "unknown symbol"),
        ("(func $read)", "ambiguous symbol"),
    ] {
        p.put("docs.watt", &format!("(module $m {stub})"));
        let error = p.cli(&args, 2);
        assert!(error.contains(reason), "{error}");
    }
}

#[test]
fn external_alias_conflicts_keep_both_original_locations() {
    let p = Project::new("external-alias");
    let case = parse(include_str!("external-docs.json"));
    for name in ["main.watt", "docs.watt"] {
        p.put(name, case[name].as_str().unwrap());
    }
    for command in ["doc", "lint"] {
        let args = [command, "main.watt", "--external", "docs.watt", "--json"];
        let report = parse(&p.cli(&args, 0));
        let fields = report["symbols"][0]["fields"].as_array().unwrap();
        assert_eq!(fields.len(), 1);
        assert_eq!(fields[0]["id"], "f/doc/since");
        assert_eq!(fields[0]["value"], "First");
        assert_eq!(fields[0]["file"], "docs.watt");
        let diagnostics = report["diagnostics"].as_array().unwrap();
        assert_eq!(diagnostics.len(), 1);
        let conflict = &diagnostics[0];
        assert_eq!(conflict["code"], "DOC_CONFLICT");
        assert_eq!(conflict["file"], "docs.watt");
        assert_eq!(conflict["span"], case["conflict"]);
        assert_eq!(conflict["related"], case["related"]);
        let text = p.cli(
            &[command, "main.watt", "--external", "docs.watt", "--strict"],
            1,
        );
        assert!(text.contains("docs.watt:4:11 DOC_CONFLICT Conflicting f/doc/since"));
        assert!(text.contains("also at docs.watt:2:11"));
    }
    let docs = case["docs.watt"].as_str().unwrap();
    p.put("docs.watt", &docs.replace("Second", "First"));
    let clean = parse(&p.cli(
        &[
            "doc",
            "main.watt",
            "--external",
            "docs.watt",
            "--json",
            "--strict",
        ],
        0,
    ));
    assert_eq!(clean["diagnostics"], json!([]));
    assert_eq!(clean["symbols"][0]["fields"].as_array().unwrap().len(), 1);
}

#[test]
fn duplicates_resolve_shadowed_labels_and_keep_source_revisions() {
    let p = Project::new("duplicate-bindings");
    let source = r#"(module
  (func $named (param $v i32)
    (block $x (block $x (br_if $x (local.get $v)))))
  (func (result i32) i32.const 5)
  (func $variant (result i32) i32.const 8)
  (func $flat (param i32) (result i32) local.get 0)
  (func $tested (export "t") (param $a i32) (result i32)
    (test (args 1) (expect 1)) local.get $a))"#;
    let other = r#"(module
  (func $inner (param i32) (block (block (br_if 0 (local.get 0)))))
  (func $outer (param i32) (block (block (br_if 1 (local.get 0))))))"#;
    p.put("a.watt", source);
    p.put("b.watt", other);
    let args = ["lint", "--duplicates", "b.watt", "a.watt", "--json"];
    let bytes = p.cli(&args, 0);
    let report = parse(&bytes);
    // Keep the compact sorted JSON produced by the original value encoder.
    assert_eq!(bytes, format!("{report}\n"));
    assert_eq!(
        p.cli(&["lint", "--duplicates", "a.watt", "b.watt", "--json"], 0),
        bytes
    );
    let groups = report["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 4, "{report}");
    for unit in ["block", "function"] {
        assert!(groups.iter().any(|g| g["unit"] == unit
            && g["kind"] == "exact"
            && g["occurrences"][0]["symbol"] == "$named"
            && g["occurrences"][1]["symbol"] == "$inner"));
    }
    assert!(groups.iter().any(|g| g["kind"] == "parameterizable"));
    assert!(!report.to_string().contains("outer"));
    p.put("b.watt", &format!(";; changed\n{other}"));
    assert_ne!(parse(&p.cli(&args, 0))["revision"], report["revision"]);
    for bad in [
        "(param $a i32) (local $a i32) nop",
        "(param $a $Units) nop",
        "local.get 1",
        "local.get $missing",
        "(block (br 2))",
        "i32.const $missing",
        "call $undefined",
    ] {
        for file in ["a.watt", "b.watt"] {
            p.put(file, &format!("(module (func $skip {bad}))"));
        }
        assert_eq!(parse(&p.cli(&args, 0))["groups"], json!([]));
    }
    p.cli(&["lint", "--duplicates", "a.watt", "a.watt", "--json"], 2);
    p.cli(&["lint", "--duplicates", "a.watt", "b.watt"], 2);
    p.cli(
        &["lint", "--duplicates", "a.watt", "missing.watt", "--json"],
        2,
    );
}

#[test]
fn duplicates_resolve_module_state_and_preserve_access_immediates() {
    let p = Project::new("duplicate-state");
    let source = include_str!("duplicate-state.txt");
    for file in ["left.wat", "right.wat"] {
        p.put(file, source);
        p.cli(&["check", file], 0);
    }
    let report = parse(&p.cli(
        &["lint", "--duplicates", "left.wat", "right.wat", "--json"],
        0,
    ));
    let groups = report["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 4, "{report}");
    for group in groups {
        assert_eq!(group["kind"], "exact");
        let items = group["occurrences"].as_array().unwrap();
        assert!(items.iter().all(|item| item["path"] == items[0]["path"]));
        let symbols: Vec<_> = items
            .iter()
            .map(|item| item["symbol"].as_str().unwrap())
            .collect();
        assert!(
            symbols == ["$named", "$indexed", "$implicit"] || symbols == ["$write", "$copy"],
            "{symbols:?}"
        );
    }
}

#[test]
fn duplicates_keep_nominal_origins_through_scalar_aliases() {
    let p = Project::new("duplicate-units");
    let source = include_str!("duplicate-types.txt");
    for file in ["units.watt", "copy.watt"] {
        p.put(file, source);
        p.cli(&["check", file], 0);
    }
    let report = parse(&p.cli(
        &["lint", "--duplicates", "units.watt", "copy.watt", "--json"],
        0,
    ));
    let groups = report["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 2, "{report}");
    for group in groups {
        let items = group["occurrences"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["path"], items[1]["path"]);
        assert_eq!(items[0]["symbol"], "$a");
        assert_eq!(items[1]["symbol"], "$b");
    }
}

#[test]
fn duplicates_link_only_selected_pure_source_dependencies() {
    let p = Project::new("duplicate-selected-imports");
    let leaf = r#"(module (func (export "value") (result i32) i32.const 5))"#;
    let library = r#"(module
        (import-source "leaf.watt" "value" (func $read (result i32)))
        (func $f (export "price") (result i32) call $read)
        (export "alias" (func $f))
        (func (export "other") (result i32) i32.const 6 i32.const 1 i32.add))"#;
    let left = r#"(module
        (import-source "../lib.watt" "price" (func $get (result i32)))
        (func $left (result i32) call $get i32.const 2 i32.add))"#;
    let right = r#"(module
        (import-source "./lib.watt" "alias" (func $cost (result i32)))
        (func $right (result i32) call 0 i32.const 2 i32.add))"#;
    p.put("leaf.watt", leaf);
    p.put("lib.watt", library);
    p.put("ui/left.watt", left);
    p.put("right.watt", right);
    for file in ["ui/left.watt", "right.watt"] {
        p.cli(&["check", file, "--root", "."], 0);
    }
    let report = |dependencies: &[&str]| {
        let mut args = vec![
            "lint",
            "--duplicates",
            "--json",
            "ui/left.watt",
            "right.watt",
        ];
        args.extend_from_slice(dependencies);
        parse(&p.cli(&args, 0))["groups"].clone()
    };
    let both = &["lib.watt", "leaf.watt"];
    let groups = report(both);
    assert_eq!(groups.as_array().unwrap().len(), 1, "{groups}");
    assert_eq!(groups[0]["kind"], "exact");
    assert_eq!(groups[0]["occurrences"][0]["symbol"], "$right");
    assert_eq!(groups[0]["occurrences"][1]["symbol"], "$left");
    // Omitted files still exist on disk. Neither link may fall back to them.
    assert_eq!(report(&[]), json!([]));
    assert_eq!(report(&["lib.watt"]), json!([]));
    for changed in [
        right.replace("alias", "other"),
        right.replace("alias", "missing"),
        right.replace("$cost (result i32)", "$cost (result i64)"),
        right.replace("./lib.watt", "/lib.watt"),
        right.replace("./lib.watt", "file:lib.watt"),
    ] {
        p.put("right.watt", &changed);
        assert_eq!(report(both), json!([]), "{changed}");
    }
    p.put("right.watt", right);
    for changed in [
        library.replace("leaf.watt", "lib.watt"),
        library.replace("(module", "(module (memory 1)"),
        library.replace("(module", "(module (import \"host\" \"f\" (func))"),
    ] {
        p.put("lib.watt", &changed);
        assert_eq!(report(both), json!([]), "{changed}");
    }
}

#[test]
fn standalone_suite_names_use_editor_columns_before_analysis() {
    let p = Project::new("suite-name-location");
    let prefix = "(; 🐧 ;) (test-suite ";
    let suite = |name, target| format!("(interface $Api)\r\n{prefix}{name} (target {target}))");
    let uri = "untitled:api.watt";
    let results = lsp(
        &p,
        vec![
            json!({"method":"initialize","id":0}),
            json!({"method":"textDocument/didOpen","params":{"textDocument":{"uri":uri,"text":suite("$\"\\ff\"", "$Api"),"version":1}}}),
            json!({"method":"textDocument/didChange","params":{"textDocument":{"uri":uri,"version":2},"contentChanges":[{"text":suite("$T", "$api")}]}}),
            json!({"method":"textDocument/didChange","params":{"textDocument":{"uri":uri,"version":3},"contentChanges":[{"text":suite("$T", "$\"A\\70i\"")}]}}),
            json!({"method":"shutdown","id":1}),
            json!({"method":"exit"}),
        ],
    );
    let start = prefix.encode_utf16().count();
    for (response, column) in [(1, start), (2, start + "$T ".len())] {
        let diagnostic = &results[response]["params"]["diagnostics"][0];
        assert_eq!(diagnostic["code"], "INVALID_SOURCE");
        assert_eq!(
            diagnostic["range"],
            json!({
                "start":{"line":1, "character":column},
                "end":{"line":1, "character":column + 1}
            })
        );
    }
    assert_eq!(results[3]["params"]["diagnostics"], json!([]));
}

#[test]
fn standalone_member_errors_use_original_bytes_and_editor_columns() {
    let p = Project::new("suite-member-locations");
    let interface = "(interface $Api (func $id (param i32) (result i32))\r\n (; 🐧 ;) ";
    let tests = "(test-suite $T (target $Api) (test $id (args 1) (expect 1))\r\n (; 🐧 ;) ";
    let bench = r#"(benchmark-suite $B (target $Api) (benchmark $id "one" (args 1)))"#;
    let good = format!("{interface})\r\n{tests}(test $id (args 2) (expect 2)))");
    p.put("cases.watt", &good);
    p.cli(&["check", "cases.watt"], 0);
    for (prefix, suffix, reason) in [
        (
            format!("{interface})\r\n{tests}"),
            "(bad (args 2)))".to_owned(),
            "expected a named test target",
        ),
        (
            interface.to_owned(),
            format!("(func $\"\\69d\"))\r\n{tests})"),
            "duplicate interface function",
        ),
        (
            interface.to_owned(),
            format!("(func $other (param k32)))\r\n{bench}"),
            "signature",
        ),
    ] {
        let text = format!("{prefix}{suffix}");
        let start = prefix.len();
        let line = prefix.matches('\n').count();
        let column = prefix.rsplit('\n').next().unwrap();
        let utf16 = column.encode_utf16().count();
        let span =
            json!({"start":start,"end":start+1,"line":line+1,"column":column.chars().count()+1});
        p.put("cases.watt", &text);
        let err = p.cli(&["check", "cases.watt"], 2);
        assert!(err.contains(reason), "{err}");
        let query = parse(&p.cli(&["query", "cases.watt"], 0));
        assert_eq!(query["diagnostics"][0]["code"], "INVALID_SOURCE");
        assert_eq!(query["diagnostics"][0]["span"], span);
        let uri = "untitled:cases.watt";
        let out = lsp(
            &p,
            vec![
                json!({"method":"initialize","id":0}),
                json!({"method":"textDocument/didOpen","params":{"textDocument":{"uri":uri,"text":text,"version":1}}}),
                json!({"method":"watt/query","id":1,"params":{"textDocument":{"uri":uri}}}),
                json!({"method":"textDocument/didChange","params":{"textDocument":{"uri":uri,"version":2},"contentChanges":[{"text":good}]}}),
                json!({"method":"shutdown","id":2}),
                json!({"method":"exit"}),
            ],
        );
        assert_eq!(
            out[1]["params"]["diagnostics"][0]["range"],
            json!({
                "start":{"line":line,"character":utf16},"end":{"line":line,"character":utf16+1}
            })
        );
        assert_eq!(out[2]["result"]["diagnostics"][0]["span"], span);
        assert_eq!(out[3]["params"]["diagnostics"], json!([]));
        assert_eq!(p.read("cases.watt"), text.as_bytes());
    }
}

#[test]
fn formatted_source_stays_within_the_read_limit() {
    const LIMIT: usize = 4 << 20;
    let p = Project::new("formatted-source-limit");
    // Indenting a single comment adds exactly two bytes to a valid source.
    for (size, status) in [(LIMIT, 0), (LIMIT + 1, 2)] {
        let mut input = String::from("(module\n;;");
        let end = "\n)\n";
        input.push_str(&"x".repeat(size - 2 - input.len() - end.len()));
        input.push_str(end);
        p.put("input.wat", &input);
        let log = p.cli(&["fmt", "input.wat", "--write"], status);
        let expected = if status == 0 {
            let formatted = input.replacen(";;", "  ;;", 1);
            assert_eq!(formatted.len(), LIMIT);
            p.cli(&["fmt", "input.wat", "--check"], 0);
            formatted
        } else {
            assert!(log.contains("4 MiB"), "{log}");
            input
        };
        assert_eq!(p.read("input.wat"), expected.as_bytes());
        assert!(!p.0.join("input.wat.writing").exists());
        assert_eq!(
            p.cli(&["query", "input.wat", "--format", "source"], 0),
            expected
        );
    }
}

#[cfg(unix)]
#[test]
fn raw_query_rejects_an_oversized_fifo_before_eof() {
    const LIMIT: usize = 4 << 20;
    let p = Project::new("source-limit-fifo");
    let mut exact = String::from(";; π☀\r\n(module)\n");
    exact.push_str(&" ".repeat(LIMIT - exact.len()));
    p.put("exact.wat", &exact);
    assert_eq!(
        p.cli(&["query", "exact.wat", "--format", "source"], 0),
        exact
    );

    reject_oversized_fifo(&p, &["query", "stream.wat", "--format", "source"]);
}

#[cfg(unix)]
#[test]
fn secondary_source_inputs_also_stop_before_fifo_eof() {
    for command in ["doc", "lint"] {
        let p = Project::new(&format!("external-limit-{command}"));
        p.put(
            "main.wat",
            "(module $Q (func $id (param i32) (result i32) local.get 0))",
        );
        reject_oversized_fifo(
            &p,
            &[command, "main.wat", "--external", "stream.wat", "--json"],
        );
    }
    let p = Project::new("duplicates-limit-fifo");
    p.put("main.wat", "(module)");
    reject_oversized_fifo(
        &p,
        &["lint", "--duplicates", "main.wat", "stream.wat", "--json"],
    );
}

#[cfg(unix)]
fn reject_oversized_fifo(p: &Project, args: &[&str]) {
    use std::fs::OpenOptions;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    let path = p.0.join("stream.wat");
    assert!(Command::new("mkfifo")
        .arg(&path)
        .status()
        .unwrap()
        .success());
    let mut child = Command::new(env!("CARGO_BIN_EXE_watt"))
        .current_dir(&p.0)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    // Bound the open and write too. A reader that exits early may never
    // connect to the FIFO, or may stop draining it before the last byte.
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let result = OpenOptions::new()
            .write(true)
            .open(path)
            .and_then(|mut file| {
                file.write_all(&vec![b' '; (4 << 20) + 1])?;
                Ok(file)
            });
        let _ = tx.send(result);
    });
    let Ok(Ok(writer)) = rx.recv_timeout(Duration::from_secs(10)) else {
        let _ = child.kill();
        let _ = child.wait();
        panic!("{args:?} did not read the extra byte");
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("{args:?} waited for EOF after the source limit");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    drop(writer);
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("source exceeds 4 MiB"));
}

#[test]
fn duplicate_exports_point_to_the_second_declaration() {
    let p = Project::new("duplicate-export-location");
    // All export kinds share a namespace. A second spelling of the same
    // decoded name conflicts even when it points back to the same function.
    for (first, prefix, suffix) in [
        (r#"(func $f (export "hé"))"#, "", " (func $f))"),
        (
            r#"(func $f) (func $g) (export "hé" (func 0))"#,
            "",
            " (func $g))",
        ),
        (r#"(func $f (export "hé"))"#, "(memory ", ") 1)"),
        (r#"(export "hé" (func 0))"#, "(func $f ", "))"),
    ] {
        let before = format!("(module\r\n  {first}\r\n  (; π 🧭 ;) {prefix}");
        let at = before.len();
        let column = before.rsplit_once('\n').unwrap().1.chars().count() + 1;
        let source =
            format!("{before}(export \"h\\c3\\a9\"{suffix}\r\n  (func (export \"tail\")))");
        p.put("exports.wat", &source);
        let view = parse(&p.cli(&["query", "exports.wat"], 0));
        let diagnostic = &view["diagnostics"][0];
        assert_eq!(diagnostic["code"], "INVALID_SOURCE", "{source}");
        assert!(diagnostic["message"]
            .as_str()
            .unwrap()
            .contains("duplicate export name"));
        assert_eq!(
            diagnostic["span"],
            json!({"start":at, "end":at+1, "line":3, "column":column}),
            "{source}"
        );
        let distinct = source.replace(r#"h\c3\a9"#, r#"h\c3\a8"#);
        p.put("exports.wat", &distinct);
        let view = parse(&p.cli(&["query", "exports.wat"], 0));
        assert_eq!(view["diagnostics"], json!([]), "{distinct}");
    }
}

#[test]
fn module_validation_locates_the_start_and_initializer_expressions() {
    let p = Project::new("module-validation-locations");
    // Select the invalid declaration, type operand or initializer. Earlier
    // imports and initializers must not take its place.
    for (setup, field, target, from, to) in [
        (
            "(global $a i32 (i32.const 5))",
            "(global $b (export \"sum\") (mut i32) i32.const 40 i32.const 2 i32.and)",
            "i32.and",
            "i32.and",
            "i32.add",
        ),
        (
            "(global $a i32 (i32.const 5))",
            "(global $b i32 (i32.add (i32.const 40) (i32.xor (i32.const 1) (i32.const 3))))",
            "i32.xor",
            "i32.xor",
            "i32.add",
        ),
        (
            r#"(memory $m (data "x")) (data "previous")"#,
            r#"(data (memory $m) (offset i32.const 3 (; i32.sub ;) i32.const 2 i32.div_s) "*")"#,
            "i32.div_s",
            "i32.div_s",
            "i32.sub",
        ),
        (
            "(table 1 funcref) (func $f)",
            "(elem (offset i32.const 2 i32.const 2 i32.xor) func $f)",
            "i32.xor",
            "i32.xor",
            "i32.sub",
        ),
        (
            "(table 1 funcref) (func $f)",
            "(elem (i32.and (i32.const 2) (i32.const 2)) func $f)",
            "i32.and",
            "i32.and",
            "i32.sub",
        ),
        (
            "(func $boot (param i32))",
            "(start $boot)",
            "(start",
            "(param i32)",
            "(nop)",
        ),
        (
            "(global $first i32 (i32.const 5))",
            "(global $next i32 (i64.const 3))",
            "(i64.const",
            "i64.const",
            "i32.const",
        ),
        (
            "(global $first i32 (i32.const 5))",
            "(global $next (ref null (shared any)) (ref.null (shared any)))",
            "(ref null (shared any))",
            "(ref null (shared any)) (ref.null (shared any))",
            "i32 (i32.const 0)",
        ),
        (
            r#"(import "env" "read" (func $read))"#,
            r#"(import "state" "size" (global $size (ref null (shared any))))"#,
            "(ref null (shared any))",
            "(ref null (shared any))",
            "i32",
        ),
        (
            r#"(global $count (import "state" "count") i32)"#,
            r#"(import "state" "next" (global $next (mut (ref null (shared any)))))"#,
            "(ref null (shared any))",
            "(ref null (shared any))",
            "i64",
        ),
        (
            r#"(import "state" "count" (global i32))"#,
            r#"(global $value (import "state" "value") (ref null (shared any)))"#,
            "(ref null (shared any))",
            "(ref null (shared any))",
            "f64",
        ),
        (
            r#"(import "env" "read" (func $read))"#,
            r#"(global $value (import "state" "value") (mut (ref null (shared any))))"#,
            "(ref null (shared any))",
            "(ref null (shared any))",
            "f32",
        ),
        (
            r#"(import "state" "count" (global i32))"#,
            r#"(global $next (export "next") (mut (ref null (shared any))) (ref.null (shared any)))"#,
            "(ref null (shared any))",
            "(ref null (shared any))) (ref.null (shared any))",
            "i32) (i32.const 0)",
        ),
        (
            "(func $f)",
            r#"(data (i32.const 0) "x")"#,
            "(data",
            "(func $f)",
            "(memory 1)",
        ),
        (
            r#"(global $host (import "env" "n") i32)"#,
            r#"(global $next (export "copy") (mut i32) i64.const 3)"#,
            "i64.const",
            "i64.const",
            "i32.const",
        ),
        (
            r#"(memory 1) (data (i32.const 0) "x")"#,
            r#"(data (i64.const 1) "y")"#,
            "(i64.const",
            "i64.const",
            "i32.const",
        ),
        (
            r#"(memory $buf (data "x")) (data "unused") (func (nop))"#,
            r#"(data (memory $buf) (offset (i64.const 1)) "y")"#,
            "(i64.const",
            "i64.const",
            "i32.const",
        ),
        (
            "(table $calls 2 funcref) (func $f) (elem (i32.const 0) func $f)",
            "(elem (table $calls) (i64.const 1) func $f)",
            "(i64.const",
            "i64.const",
            "i32.const",
        ),
    ] {
        let source = format!("(module\r\n  ;; café\r\n  {setup}\r\n  (; π 🍀 ;) {field})\r\n");
        let at = source.find(target).unwrap();
        let column = source[..at].rsplit_once('\n').unwrap().1.chars().count() + 1;
        p.put("case.wat", &source.replace(from, to));
        let valid = parse(&p.cli(&["query", "case.wat"], 0));
        assert_eq!(valid["diagnostics"], json!([]), "{field}");
        let build = ["build", "case.wat", "-o", "case.wasm"];
        p.cli(&build, 0);
        let previous = p.read("case.wasm");

        p.put("case.wat", &source);
        let view = parse(&p.cli(&["query", "case.wat"], 0));
        let diagnostic = &view["diagnostics"][0];
        assert_eq!(diagnostic["code"], "INVALID_SOURCE", "{field}");
        assert_eq!(
            diagnostic["span"],
            json!({"start": at, "end": at + 1, "line": 4, "column": column}),
            "{field}"
        );
        assert!(
            p.cli(&build, 2).contains(&format!("near byte {at}:")),
            "{field}"
        );
        assert_eq!(p.read("case.wasm"), previous, "{field}");
    }
}

#[test]
fn ordinary_import_path_errors_point_to_the_original_source_declaration() {
    let p = Project::new("ordinary-import-path");
    p.put(
        "api.watt",
        r#"(module (func (export "tag") (result i32) i32.const 8))"#,
    );
    let prefix = "(module\r\n  (macro $bonus (result i32) (i32.const 5))\r\n  (; π 🍐 ;) ";
    let good = format!(
        r#"{prefix}(import-source "a\70i.watt" "tag" (func $tag (result i32)))
  (func (export "price") (result i32) (i32.add (call $tag) ($bonus))))"#
    );
    let output = ["build", "price.watt", "--no-cache", "-o", "price.wasm"];
    p.put("price.watt", &good);
    p.cli(&output, 0);
    let original = p.read("price.wasm");
    assert_eq!(
        parse(&p.cli(&["query", "price.watt"], 0))["diagnostics"],
        json!([])
    );

    // The WAT assembler sees a rewritten import, but users see import-source.
    let bad = good.replace(r"a\70i.watt", r"\ff.watt");
    p.put("price.watt", &bad);
    let error = p.cli(&output, 2);
    assert_eq!(p.read("price.wasm"), original);
    let view = parse(&p.cli(&["query", "price.watt"], 0));
    let issue = &view["diagnostics"][0];
    assert_eq!(issue["code"], "INVALID_SOURCE");
    let start = prefix.len();
    let column = prefix.rsplit_once('\n').unwrap().1.chars().count() + 1;
    assert_eq!(
        issue["span"],
        json!({"start": start, "end": start+1, "line": 3, "column": column})
    );
    for message in [error.as_str(), issue["message"].as_str().unwrap()] {
        assert!(message.contains("malformed UTF-8 encoding"), "{message}");
        assert!(!message.contains("(import "), "{message}");
    }
    // Keep ordinary lexer failures on the actual escape, and restore
    // the original declaration for WAT errors outside the path.
    p.put("price.watt", &bad.replace(r"\ff", r"\q"));
    let error = p.cli(&output, 2);
    assert!(error.contains("invalid string escape 'q'"), "{error}");
    let name = good.replace(r#""tag""#, r#""t\ffg""#);
    p.put("price.watt", &name);
    let view = parse(&p.cli(&["query", "price.watt"], 0));
    assert_eq!(view["diagnostics"][0]["span"], issue["span"]);
    assert!(p.cli(&output, 2).contains("invalid import-source name"));
    let wrong = good.replace("(func $tag (result i32)", "(func $tag (result badtype)");
    p.put("price.watt", &wrong);
    let error = p.cli(&output, 2);
    assert!(
        error.contains(r#"(import-source "a\70i.watt" "tag""#),
        "{error}"
    );
    assert_eq!(p.read("price.wasm"), original);
}

#[test]
fn memory_and_table_operand_errors_use_the_original_spelling() {
    let p = Project::new("resource-operands");
    for (field, needle, valid) in [
        ("(memory 65_537)", "65_537", "(memory 1)"),
        ("(memory 1 0x1_0001)", "0x1_0001", "(memory 1 0x1_0000)"),
        ("(memory i32 0x30 0x2)", "0x2", "(memory i32 2 3)"),
        (
            "(table 1 (ref null (shared any)))",
            "(ref null (shared any))",
            "(table 1 externref)",
        ),
        (
            "(table $t i32 1 5 (ref null (shared any)))",
            "(ref null (shared any))",
            "(table $t i32 1 5 externref)",
        ),
        ("(memory 1 shared)", "(memory", "(memory 1 2 shared)"),
        (
            "(memory i64 0x1_0000_0000_0001)",
            "0x1_0000_0000_0001",
            "(memory i64 1)",
        ),
    ] {
        let prefix = "(module\r\n  (; κ 🌊 ;) ";
        let at = prefix.len() + field.find(needle).unwrap();
        let check = ["query", "limits.wat"];
        p.put("limits.wat", &format!("{prefix}{field})"));
        let report = parse(&p.cli(&check, 0));
        let issue = &report["diagnostics"][0];
        assert_eq!(issue["code"], "INVALID_SOURCE", "{field}");
        assert_eq!(issue["span"]["start"], at, "{issue}");
        assert_eq!(issue["span"]["end"], at + 1);
        p.put("limits.wat", &format!("{prefix}{valid})"));
        assert_eq!(
            parse(&p.cli(&check, 0))["diagnostics"],
            json!([]),
            "{valid}"
        );
    }
}

#[test]
fn resource_limit_diagnostics_select_the_maximum_or_second_declaration() {
    let p = Project::new("resource-limit-sites");
    // Interleaved import kinds have distinct resource indices. A quoted
    // name and a comment contain the same numeral as the invalid maximum.
    let prefix = "(module\r\n  (import \"env\" \"2\" (func $f))\r\n";
    for (resource, element) in [("memory", ""), ("table", " externref")] {
        let first = format!(r#"(import "env" "first" ({resource} 1{element}))"#);
        let direct = format!(r#"(import "env" "second" ({resource} $b 3 2{element}))"#);
        let inline = format!(r#"({resource} $b (import "env" "second") 3 2{element})"#);
        let local = format!(r#"({resource} $b (export "2") 3 2{element})"#);
        for field in [&direct, &inline, &local] {
            let valid = field.replace("3 2", "3 4");
            let query = ["query", "limits.wat"];
            let build = ["build", "limits.wat", "--no-cache", "-o", "limits.wasm"];
            p.put("limits.wat", &format!("{prefix}  {valid})\r\n"));
            assert_eq!(parse(&p.cli(&query, 0))["diagnostics"], json!([]));
            p.cli(&build, 0);
            let prior = p.read("limits.wasm");

            let reversed = "size minimum must not be greater than maximum";
            let mut cases = vec![("", field, "2", reversed)];
            // Both import forms may precede a second memory or table.
            // Definitions alone consume slots in the corresponding section.
            let inline_first = match resource {
                "memory" => r#"(memory (import "env" "first") 1)"#,
                _ => r#"(table (import "env" "first") 1 funcref)"#,
            };
            for setup in [first.as_str(), inline_first] {
                p.put(
                    "limits.wat",
                    &format!("{prefix}  {setup}\r\n  {valid})\r\n"),
                );
                assert_eq!(parse(&p.cli(&query, 0))["diagnostics"], json!([]));
                cases.push((setup, field, "2", reversed));
            }
            for (setup, bad, needle, message) in cases {
                let head = format!("{prefix}  {setup}\r\n  (; 2 π 🚀 ;) ");
                let at = head.len() + bad.rfind(needle).unwrap();
                let source = format!("{head}{bad})\r\n");
                let column = source[..at].rsplit_once('\n').unwrap().1.chars().count() + 1;
                p.put("limits.wat", &source);
                let report = parse(&p.cli(&query, 0));
                let issue = &report["diagnostics"][0];
                assert_eq!(issue["code"], "INVALID_SOURCE", "{source}");
                assert!(
                    issue["message"].as_str().unwrap().contains(message),
                    "{source}"
                );
                assert_eq!(
                    issue["span"],
                    json!({"start":at, "end":at+1, "line":4, "column":column}),
                    "{source}"
                );
                for args in [&["check", "limits.wat"][..], &build] {
                    let err = p.cli(args, 2);
                    assert!(err.contains(&format!("near byte {at}:")), "{err}");
                }
                assert_eq!(p.read("limits.wasm"), prior, "{source}");
            }
        }
    }
}

#[test]
fn rejected_local_types_follow_the_first_member_of_a_binary_run() {
    let p = Project::new("local-type-sites");
    let query = ["query", "locals.wat"];
    let build = ["build", "locals.wat", "--no-cache", "-o", "locals.wasm"];
    for (before, bad, after) in [
        ("(local ", "(ref null (shared any))", " i64)"),
        (
            "(local $first i32) (local i32 i32) (local $v ",
            "(ref null (shared any))",
            ")",
        ),
        (
            "(local i64 f32 ",
            "(ref null (shared any))",
            " (ref null (shared any)))",
        ),
        ("(local $a f32) (local ", "(ref null (shared eq))", ")"),
    ] {
        let prefix = format!(
            "(module\r\n  (import \"env\" \"v128\" (func $prior)) (func (local i32))\r\n  \
             (func $probe (param i64) (; 🌊 ;) {before}"
        );
        let at = prefix.len();
        let column = prefix.rsplit_once('\n').unwrap().1.chars().count() + 1;
        let source = format!("{prefix}{bad}{after} nop))\r\n");
        p.put(
            "locals.wat",
            &format!("{prefix}i32{} nop))\r\n", after.replace(bad, "i32")),
        );
        assert_eq!(parse(&p.cli(&query, 0))["diagnostics"], json!([]));
        p.cli(&build, 0);
        let prior = p.read("locals.wasm");
        p.put("locals.wat", &source);
        let report = parse(&p.cli(&query, 0));
        let problem = &report["diagnostics"][0];
        assert_eq!(problem["code"], "INVALID_SOURCE");
        assert_eq!(
            problem["span"],
            json!({"start":at,"end":at+1,"line":3,"column":column}),
            "{problem}"
        );
        assert!(p.cli(&build, 2).contains(&format!("near byte {at}:")));
        assert_eq!(p.read("locals.wasm"), prior);
    }
}

#[test]
fn unsupported_signature_types_point_to_the_original_operand() {
    let p = Project::new("signature-type-sites");
    // Implicit signatures can be shared. Explicit types can appear after
    // functions, so the binary type index need not match source order.
    let repeated = "(func $a (param i32)) (func $b (param i32))";
    let import = r#"(import "v128" "f" (func $a (param i32)))"#;
    let query = ["query", "signature.wat"];
    let build = [
        "build",
        "signature.wat",
        "--no-cache",
        "-o",
        "signature.wasm",
    ];
    for (before, left, bad, right) in [
        (
            "",
            "(type $t (func (param f32 externref ",
            "(ref null (shared any))",
            "))) (func $a (param i32))",
        ),
        (
            repeated,
            "(type $t (func (result ",
            "(ref null (shared any))",
            ")))",
        ),
        (
            repeated,
            "(func $c (param $v ",
            "(ref null (shared any))",
            "))",
        ),
        (
            repeated,
            "(func $c (result ",
            "(ref null (shared any))",
            ") unreachable)",
        ),
        // The first user of this synthesized type has no written parameter.
        (
            "(func (type 0))",
            "(func (param ",
            "(ref null (shared any))",
            "))",
        ),
        // Only function imports count in the source function index.
        (
            r#"(import "m" "n" (global i32)) (func $a (import "env" "f"))"#,
            "(func $last (param i32 ",
            "(ref null (shared eq))",
            "))",
        ),
        (
            import,
            r#"(import "m" "g" (func (param i32 "#,
            "(ref null (shared any))",
            ")))",
        ),
        (
            import,
            r#"(func $c (import "m" "g") (result "#,
            "(ref null (shared any))",
            "))",
        ),
    ] {
        let prefix = format!("(module\r\n  {before}\r\n  (; 🌊 v128 externref ;) {left}");
        let at = prefix.len();
        let column = prefix.rsplit_once('\n').unwrap().1.chars().count() + 1;
        p.put("signature.wat", &format!("{prefix}i32{right})"));
        assert_eq!(parse(&p.cli(&query, 0))["diagnostics"], json!([]));
        p.cli(&build, 0);
        let previous = p.read("signature.wasm");

        let source = format!("{prefix}{bad}{right})");
        p.put("signature.wat", &source);
        let report = parse(&p.cli(&query, 0));
        let issue = &report["diagnostics"][0];
        assert_eq!(issue["code"], "INVALID_SOURCE", "{source}");
        assert_eq!(
            issue["span"],
            json!({"start":at, "end":at+1, "line":3, "column":column}),
            "{source}"
        );
        let error = p.cli(&build, 2);
        assert!(error.contains(&format!("near byte {at}:")), "{error}");
        assert_eq!(p.read("signature.wasm"), previous);
    }
}

#[test]
fn rejected_type_groups_do_not_point_to_an_unrelated_signature() {
    let p = Project::new("unsupported-type-group");
    let prefix = "(module\n  (type (func (param f32)))\n  ";
    let suffix = "\n  (type (func (param i32))))";
    let query = ["query", "types.wat"];
    p.put("types.wat", &format!("{prefix}(type (func)){suffix}"));
    assert_eq!(parse(&p.cli(&query, 0))["diagnostics"], json!([]));
    p.put(
        "types.wat",
        &format!("{prefix}(rec (type (func (param (ref null (shared any)))))){suffix}"),
    );
    let report = parse(&p.cli(&query, 0));
    let problem = &report["diagnostics"][0];
    assert_eq!(problem["code"], "INVALID_SOURCE");
    assert_eq!(problem["span"]["start"], prefix.len(), "{problem}");
    p.cli(&["check", "types.wat"], 2);
}

#[test]
fn rejected_tags_and_type_forms_keep_their_own_source_location() {
    let p = Project::new("unsupported-declarations");
    let prefix = "(module ;; λ🌊\r\n  (type $T (func (param i32)))\r\n  ";
    let query = ["query", "input.wat"];
    let build = ["build", "--no-cache", "input.wat", "-o", "saved.wasm"];
    for valid in [
        "(func (type $T))",
        "(func) (tag (type $T))",
        "(tag (param i32))",
        "(func) (tag (param v128))",
    ] {
        p.put("input.wat", &format!("{prefix}{valid})"));
        p.cli(&build, 0);
        assert_eq!(parse(&p.cli(&query, 0))["diagnostics"], json!([]));
    }
    let saved = p.read("saved.wasm");

    // Tags and functions may use one synthesized signature but appear in
    // opposite order in the binary. The first written use owns the error.
    for (before, rejected) in [
        ("(func) ", "(tag (param (ref null (shared any))))"),
        ("(func) ", "(tag (param v128) (result i32))"),
        ("(tag) ", "(tag (result i32))"),
        (r#"(tag (import "m" "t")) (tag) "#, "(tag (result i32))"),
        (
            "(tag (param i32)) ",
            "(tag (param (ref null (shared any))))",
        ),
        (
            "",
            "(tag (param (ref null (shared any)))) (func (param (ref null (shared any))))",
        ),
        (
            "(func (param ",
            "(ref null (shared any)))) (tag (param (ref null (shared any))))",
        ),
        (
            r#"(import "m" "t" "#,
            "(tag (param (ref null (shared any)))))",
        ),
        (
            "",
            r#"(tag (import "m" "t") (param (ref null (shared any))))"#,
        ),
        ("(func) ", "(type (struct (field (ref null (shared any)))))"),
        ("(func) ", "(type (array (ref null (shared any))))"),
        ("", "(type (sub $T (func)))"),
    ] {
        let at = prefix.len() + before.len();
        let source = format!("{prefix}{before}{rejected})");
        p.put("input.wat", &source);
        let issue = &parse(&p.cli(&query, 0))["diagnostics"][0];
        assert_eq!(issue["code"], "INVALID_SOURCE", "{source}");
        assert_eq!(
            issue["span"],
            json!({"start":at, "end":at+1, "line":3, "column":3+before.len()}),
            "{source}"
        );
        let error = p.cli(&build, 2);
        assert!(error.contains(&format!("near byte {at}:")), "{error}");
        assert_eq!(p.read("saved.wasm"), saved);
    }
}

#[test]
fn single_result_blocks_select_only_unsupported_operands() {
    let p = Project::new("single-block-sites");
    let prefix = concat!(
        "(module\r\n  (macro $k (result i32) (i32.const 5))\r\n",
        "  (func ($k) drop (; 🌊 v128 ;) ",
    );
    for (body, ty) in [
        ("block (result (ref null (shared any))) unreachable end", "(ref null (shared any))"),
        ("(loop $again (result (ref null (shared eq))) (unreachable))", "(ref null (shared eq))"),
        (
            "(if (result (ref null (shared any))) (i32.const 1) (then unreachable) (else unreachable))",
            "(ref null (shared any))",
        ),
    ] {
        let valid = format!("{prefix}{} drop))", body.replace(ty, "i32"));
        p.put("block.watt", &valid);
        p.cli(&["check", "block.watt"], 0);
        p.put("block.watt", &format!("{prefix}{body} drop))"));
        let at = prefix.len() + body.find(ty).unwrap();
        let issue = &parse(&p.cli(&["query", "block.watt"], 0))["diagnostics"][0];
        assert_eq!(issue["code"], "INVALID_SOURCE");
        assert_eq!(issue["span"]["start"], at, "{issue}");
        assert!(p
            .cli(&["check", "block.watt"], 2)
            .contains(&format!("near byte {at}:")));
    }

    // The condition is missing, but the result type itself is valid.
    p.put(
        "block.watt",
        &format!("{prefix}if (result i32) unreachable else unreachable end drop))"),
    );
    let issue = &parse(&p.cli(&["query", "block.watt"], 0))["diagnostics"][0];
    assert_eq!(issue["span"]["start"], prefix.len(), "{issue}");
}

#[test]
fn invalid_simd_lanes_select_the_written_index() {
    let p = Project::new("simd-lane-sites");
    let build = ["build", "input.wat", "--no-cache", "-o", "saved.wasm"];
    let query = ["query", "input.wat"];
    for (fields, before, valid, invalid, after) in [
        (
            "",
            "(i32x4.extract_lane ",
            "3",
            "4",
            " (v128.const i32x4 11 17 39 42))",
        ),
        (
            "",
            "v128.const i32x4 0 0 0 0 i32.const 42 i32x4.replace_lane (; 🌊 4 ;) ",
            "1",
            "0x4",
            " i32x4.extract_lane 1",
        ),
        (
            "(memory 1) ",
            "i32.const 0 v128.const i32x4 1 2 3 4 v128.store16_lane 0 offset=1_28 align=1 ",
            "7",
            "8",
            " i32.const 42",
        ),
        (
            "",
            "(i8x16.extract_lane_u 0 (i8x16.shuffle 0 1 2 (; 32 ;) ",
            "31",
            "32",
            " 4 5 6 7 8 9 10 11 12 13 14 15 (v128.const i32x4 42 0 0 0) (v128.const i32x4 0 0 0 0)))",
        ),
    ] {
        let prefix = format!(";; Δ\r\n(module {fields}(func (export \"main\") (result i32)\r\n  {before}");
        let at = prefix.len();
        let column = before.chars().count() + 3;
        p.put("input.wat", &format!("{prefix}{valid}{after}))\r\n"));
        p.cli(&build, 0);
        let saved = p.read("saved.wasm");
        p.put("input.wat", &format!("{prefix}{invalid}{after}))\r\n"));
        let error = p.cli(&build, 2);
        assert!(error.contains("invalid lane index"), "{error}");
        assert!(error.contains(&format!("near byte {at}:")), "{error}");
        let issue = &parse(&p.cli(&query, 0))["diagnostics"][0];
        assert_eq!(issue["code"], "INVALID_SOURCE");
        assert_eq!(
            issue["span"],
            json!({"start":at, "end":at+1, "line":3, "column":column}),
            "{issue}"
        );
        assert_eq!(p.read("saved.wasm"), saved);
        assert_eq!(p.cli(&["run", "saved.wasm"], 0), "42\n");
    }
}

// These are valid operands only when Shared-Everything Threads is enabled.
// Ordinary builds support GC references but never inherit that proposal.
fn check_shared_reference_control(text: &str) {
    use wasmparser::{Validator, WasmFeatures};
    let features = WasmFeatures::default() | WasmFeatures::SHARED_EVERYTHING_THREADS;
    Validator::new_with_features(features)
        .validate_all(&wat::parse_str(text).unwrap())
        .unwrap();
}

#[test]
fn vector_results_do_not_hide_an_unsupported_synthesized_signature() {
    let p = Project::new("mixed-vector-signature");
    let build = ["build", "mixed.wat", "--no-cache", "-o", "mixed.wasm"];
    let query = ["query", "mixed.wat"];
    let supported = r#"(module (func (export "main") (result i32)
        (block (result v128 i32) v128.const i32x4 0 42 0 0 i32.const 0)
        drop i32x4.extract_lane 1))"#;
    p.put("mixed.wat", supported);
    assert_eq!(parse(&p.cli(&query, 0))["diagnostics"], json!([]));
    p.cli(&build, 0);
    let previous = p.read("mixed.wasm");

    // Both results are supported by C0, including the non-null reference.
    p.put(
        "mixed.wat",
        "(module (func try_table (result v128 (ref func)) unreachable end drop drop))",
    );
    assert_eq!(parse(&p.cli(&query, 0))["diagnostics"], json!([]));
    p.cli(&["check", "mixed.wat"], 0);

    // Both results share an implicit function type. A supported first result
    // must not hide the source location of the second, unsupported result.
    let reason = "shared reference types require the shared-everything-threads proposal";
    for (mixed, operand) in [
        (
            "(module (func try_table (result v128 (ref null (shared any))) unreachable end drop drop))",
            "(ref null (shared any))",
        ),
        (
            "(module (func try_table (result exnref (ref null (shared any))) unreachable end drop drop))",
            "(ref null (shared any))",
        ),
        (
            "(module (func try_table (result (ref func) (ref (shared any))) unreachable end drop drop))",
            "(ref (shared any))",
        ),
    ] {
        check_shared_reference_control(mixed);
        p.put("mixed.wat", mixed);
        let report = parse(&p.cli(&query, 0));
        let issue = &report["diagnostics"][0];
        assert_eq!(issue["code"], "INVALID_SOURCE");
        assert_eq!(issue["file"], "mixed.wat");
        assert_eq!(
            issue["span"]["start"],
            mixed.find(operand).unwrap(),
            "{issue}"
        );
        assert!(
            issue["message"].as_str().unwrap().contains(reason),
            "{issue}"
        );
        let error = p.cli(&build, 2);
        assert!(error.contains(reason), "{error}");
        assert_eq!(p.read("mixed.wasm"), previous);
        assert_eq!(p.cli(&["run", "mixed.wasm"], 0), "42\n");
    }
}

#[test]
fn indirect_calls_and_multivalue_blocks_select_the_written_type() {
    let p = Project::new("instruction-type-sites");
    let source = include_str!("../examples/compat/multivalue.wat");
    let query = ["query", "multi.wat"];
    let build = ["build", "multi.wat", "--no-cache", "-o", "multi.wasm"];
    p.put("multi.wat", source);
    assert_eq!(parse(&p.cli(&query, 0))["diagnostics"], json!([]));
    p.cli(&build, 0);
    let previous = p.read("multi.wasm");
    assert_eq!(p.cli(&["run", "multi.wasm"], 0), "42\n");

    // The valid call shares a signature with $pair. Change only the use,
    // leaving the earlier declaration and all unrelated type uses intact.
    for (marker, expected, rejected) in [
        ("call_indirect (param ", "i32", "(ref null (shared any))"),
        (
            "call_indirect (param i32) (result i32 ",
            "i64",
            "(ref null (shared any))",
        ),
        ("block $exit (result i32 ", "i64", "(ref null (shared eq))"),
        (
            "(block (param i32) (result i64 ",
            "f64",
            "(ref null (shared any))",
        ),
    ] {
        let start = source.find(marker).unwrap() + marker.len();
        let prefix = &source[..start];
        let tail = source[start..].strip_prefix(expected).unwrap();
        let line = prefix.lines().count();
        let column = prefix.rsplit_once('\n').unwrap().1.chars().count() + 1;
        p.put("multi.wat", &format!("{prefix}{rejected}{tail}"));
        let issue = &parse(&p.cli(&query, 0))["diagnostics"][0];
        assert_eq!(issue["code"], "INVALID_SOURCE", "{marker}");
        assert_eq!(
            issue["span"],
            json!({"start":start, "end":start+1, "line":line, "column":column}),
            "{marker}"
        );
        let error = p.cli(&build, 2);
        assert!(error.contains(&format!("near byte {start}:")), "{error}");
        assert_eq!(p.read("multi.wasm"), previous);
    }

    // Tail transfers also synthesize inline signatures. Retain the written
    // operand location when the signature requires a disabled feature.
    let tail = "(module (table 1 funcref) (func
        v128.const i32x4 0 0 0 0 i32.const 0 return_call_indirect (param v128)))";
    wasmparser::validate(&wat::parse_str(tail).unwrap()).unwrap();
    p.put("multi.wat", tail);
    assert_eq!(parse(&p.cli(&query, 0))["diagnostics"], json!([]));
    p.cli(&build, 0);
    let previous = p.read("multi.wasm");
    let invalid = tail
        .replace("v128.const i32x4 0 0 0 0", "ref.null (shared any)")
        .replace("param v128", "param (ref null (shared any))");
    check_shared_reference_control(&invalid);
    let start = invalid.find("(ref null (shared any))").unwrap();
    p.put("multi.wat", &invalid);
    let issue = &parse(&p.cli(&query, 0))["diagnostics"][0];
    assert_eq!(issue["code"], "INVALID_SOURCE");
    assert_eq!(issue["file"], "multi.wat");
    assert_eq!(issue["span"]["start"], start, "{issue}");
    let error = p.cli(&build, 2);
    assert!(error.contains(&format!("near byte {start}:")), "{error}");
    assert_eq!(p.read("multi.wasm"), previous);
}

#[test]
fn macro_replacements_of_equal_byte_length_preserve_the_original_excerpt() {
    let p = Project::new("macro-excerpt");
    // The quoted call and its lowered instruction occupy the same number
    // of bytes, but the Greek letter takes one display column.
    let line = r#"  (func ($"λ12345678") local.get $missing drop))"#;
    let bad = format!("(module (macro $\"λ12345678\")\r{line}");
    let good = bad.replace("(func ", "(func (local $missing i32) ");
    let build = ["build", "entry.watt", "-o", "entry.wasm"];
    p.put("entry.watt", &good);
    p.cli(&build, 0);
    let saved = p.read("entry.wasm");
    p.put("entry.watt", &bad);
    let stderr = p.cli(&build, 2);
    assert_eq!(p.read("entry.wasm"), saved);
    let report = parse(&p.cli(&["query", "entry.watt"], 0));
    let issue = &report["diagnostics"][0];
    let at = bad.find("$missing").unwrap();
    let column = line.split_once("$missing").unwrap().0.chars().count() + 1;
    assert_eq!(
        issue["span"],
        json!({"start":at,"end":at + 1,"line":2,"column":column})
    );
    for text in [stderr.as_str(), issue["message"].as_str().unwrap()] {
        assert!(text.contains(line), "{text}");
        assert!(text.contains(&format!(":2:{column}")), "{text}");
        assert!(!text.contains("$__watt_"), "{text}");
    }
}

#[test]
fn unknown_local_after_macro_reports_the_original_byte_in_the_message_and_range() {
    let p = Project::new("macro-local-location");
    // The final read belongs to the caller, after the longer generated call.
    let (before, after) = MAC.rsplit_once("(local.get $tmp)").unwrap();
    let prefix = format!("{before}(; α 🦋 ;) (local.get ").replace('\n', "\r\n");
    let suffix = after.replace('\n', "\r\n");
    let source = |name| format!("{prefix}{name}){suffix}");
    let draft = source("$lost");
    let start = prefix.len();
    let row = prefix.lines().count() - 1;
    let col = prefix.rsplit('\n').next().unwrap();
    let utf16 = col.encode_utf16().count();
    let query = ["query", "draft.watt"];
    p.put("draft.watt", &draft);
    let issue = &parse(&p.cli(&query, 0))["diagnostics"][0];
    assert_eq!(issue["code"], "INVALID_SOURCE");
    assert_eq!(
        issue["span"],
        json!({"start":start,"end":start + 1,"line":row + 1,"column":col.chars().count() + 1})
    );
    let fixed = source("$tmp");
    p.put("draft.watt", &fixed);
    assert_eq!(parse(&p.cli(&query, 0))["diagnostics"], json!([]));
    let uri = "untitled:draft.watt";
    let replies = lsp(
        &p,
        vec![
            json!({"method":"textDocument/didOpen","params":{"textDocument":{"uri":uri,"version":1,"text":draft}}}),
            json!({"method":"textDocument/didChange","params":{"textDocument":{"uri":uri,"version":2},"contentChanges":[{"text":fixed}]}}),
        ],
    );
    let diagnostic = &replies[0]["params"]["diagnostics"][0];
    assert_eq!(
        diagnostic["range"],
        json!({"start":{"line":row,"character":utf16},"end":{"line":row,"character":utf16 + 1}})
    );
    assert_eq!(replies[1]["params"]["diagnostics"], json!([]));
    for error in [issue, diagnostic] {
        let message = error["message"].as_str().unwrap();
        assert!(message.contains("$lost"), "{message}");
        assert!(
            message.contains(&format!("byte {start}"))
                || message.contains(&format!("byte offset {start}")),
            "{message}"
        );
    }
}

fn exact_duplicate_pair(group: &Value, unit: &str, names: [&str; 2]) {
    assert_eq!(group["kind"], "exact");
    assert_eq!(group["unit"], unit);
    let items = group["occurrences"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["symbol"], names[0]);
    assert_eq!(items[1]["symbol"], names[1]);
}

#[test]
fn duplicates_keep_specialization_slots_separate_from_ordinary_calls() {
    let p = Project::new("duplicate-specialization-slots");
    p.put(
        "slots.watt",
        r#"(module
  (generic $fixed (param $T scalar) (func $fixed (result i32) i32.const 5))
  (specialize $five $fixed i32)
  (func $eleven (result i32) i32.const 11)
  (func $first (result i32) call 0 i32.const 1 i32.add)
  (func $named (result i32) call $five i32.const 1 i32.add)
  (func $second (result i32) call 1 i32.const 1 i32.add)
  (func $other (result i32) call $eleven i32.const 1 i32.add))"#,
    );
    p.cli(&["check", "slots.watt"], 0);
    p.put("empty.watt", "(module)");
    let report = parse(&p.cli(
        &["lint", "--duplicates", "slots.watt", "empty.watt", "--json"],
        0,
    ));
    let groups = report["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 2, "{report}");
    exact_duplicate_pair(&groups[0], "function", ["$first", "$named"]);
    exact_duplicate_pair(&groups[1], "function", ["$second", "$other"]);
}

#[test]
fn duplicates_enter_a_folded_if_label_only_after_its_condition() {
    let p = Project::new("duplicate-if-condition");
    let branch = |name: &str, from_condition: &str, from_arm: &str| {
        format!(
            r#"
  (func ${name} (export "{name}") (param $v i32) (result i32) (local $answer i32)
    (block $done
      (block $middle
        (if $done
          (block (result i32) (br_if {from_condition} (local.get $v)) (i32.const 1))
          (then (br {from_arm}))))
      (local.set $answer (i32.const 7)))
    (local.get $answer))"#
        )
    };
    // From the condition, depth 2 skips the write. In the arm the new
    // label shadows the outer one and a branch to it still reaches the write.
    let named = branch("named", "$done", "$done");
    let indexed = branch("indexed", "2", "0");
    let other = branch("other", "1", "0");
    p.put("branch.wat", &format!("(module{named}{indexed}{other})"));
    p.put("empty.wat", "(module)");
    p.cli(&["build", "branch.wat", "-o", "branch.wasm"], 0);
    let engine = wasmtime::Engine::default();
    let module = wasmtime::Module::from_binary(&engine, &p.read("branch.wasm")).unwrap();
    let mut store = wasmtime::Store::new(&engine, ());
    let instance = wasmtime::Instance::new(&mut store, &module, &[]).unwrap();
    for (name, input, value) in [
        ("named", 1, 0),
        ("indexed", 1, 0),
        ("other", 1, 7),
        ("named", 0, 7),
        ("indexed", 0, 7),
    ] {
        let function = instance
            .get_typed_func::<i32, i32>(&mut store, name)
            .unwrap();
        assert_eq!(
            function.call(&mut store, input).unwrap(),
            value,
            "{name}({input})"
        );
    }
    let report = parse(&p.cli(
        &["lint", "--duplicates", "branch.wat", "empty.wat", "--json"],
        0,
    ));
    let groups = report["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 2, "{report}");
    for unit in ["function", "block"] {
        let group = groups.iter().find(|g| g["unit"] == unit).unwrap();
        exact_duplicate_pair(group, unit, ["$named", "$indexed"]);
    }
}

#[test]
fn duplicates_distinguish_folded_memory_offsets_from_alignments() {
    let p = Project::new("duplicate-folded-load");
    p.put(
        "reads.wat",
        r#"(module
  (memory 1)
  (func $addr (result i32) i32.const 0)
  (func $a (result i32) (i32.load offset=4 (call $addr)))
  (func $b (result i32) (i32.load offset=0x4 (call 0)))
  (func $c (result i32) (i32.load align=4 (call $addr)))
  (func $d (result i32) (i32.load offset=5 (call $addr))))"#,
    );
    p.cli(&["check", "reads.wat"], 0);
    p.put("empty.wat", "(module)");
    let report = parse(&p.cli(
        &["lint", "--duplicates", "reads.wat", "empty.wat", "--json"],
        0,
    ));
    let groups = report["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 1, "{report}");
    exact_duplicate_pair(&groups[0], "function", ["$a", "$b"]);
}

#[test]
fn duplicates_skip_ambiguous_and_incomplete_bindings_but_report_valid_peers() {
    let p = Project::new("duplicate-partial-bindings");
    // A broken extra import operand must prevent binding even with a
    // selected library whose export and signature would otherwise match.
    p.put(
        "lib.wat",
        r#"(module (func (export "value") (result i32) i32.const 9))"#,
    );
    let mut draft = String::from(
        r#"(module
  (import-source "lib.wat" "value" (func $read (result i32)) extra)
  (func $step)
  (func $"st\65p")
  (alias $A i32)
  (alias $A i64)
  (alias $pending)
  (alias bad i32)
  (func $ok nop)
  (func $peer nop)"#,
    );
    for (n, body) in [
        "call $step",
        "(param $A) nop",
        "(result i32) call $read",
        "(result i32) (wrap i32 (i32.const 2))",
        "(result i32) memory.size",
        "(result i32) (local.get 1)",
        "(result i32) (i32.const $missing)",
        "(result i32) (memory.size)",
        "(block $done (br $missing))",
    ]
    .iter()
    .enumerate()
    {
        draft.push_str(&format!("\n  (func $a{n} {body}) (func $b{n} {body})"));
    }
    draft.push(')');
    p.put("draft.watt", &draft);
    let args = ["lint", "--duplicates", "lib.wat", "draft.watt", "--json"];
    let report = parse(&p.cli(&args, 0));
    let groups = report["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 1, "{report}");
    exact_duplicate_pair(&groups[0], "function", ["$ok", "$peer"]);

    std::fs::write(p.0.join("lib.wat"), [0xff]).unwrap();
    let error = p.cli(&args, 2);
    assert!(
        error.contains("read lib.wat") && error.contains("UTF-8"),
        "{error}"
    );
    assert!(!error.contains("\"groups\""));
    assert_eq!(p.read("draft.watt"), draft.as_bytes());
}

#[test]
fn editor_only_links_file_uris_that_stay_in_the_workspace() {
    let p = Project::new("editor-relative-roots");
    let source = r#"(module (import-source "leaf.watt" "value" (func $get (result i32)))
        (func (export "main") (result i32) (call $get)))"#;
    p.put("entry.watt", source);
    p.put(
        "leaf.watt",
        r#"(module (func (export "value") (result i32) i32.const 5))"#,
    );
    p.put("sub/keep", "");
    let root = p.0.canonicalize().unwrap();
    let name = root.file_name().unwrap().to_str().unwrap();
    // Both paths ultimately refer to the entry file. Only the first one
    // names a file without leaving the initial workspace along the way.
    for (middle, accepts) in [
        ("sub/..".to_string(), true),
        (format!("%2e%2e/{name}"), false),
    ] {
        let uri = format!("file://{}/{middle}/entry.watt", file_uri::root(&root));
        let reply = lsp(
            &p,
            vec![json!({"method":"textDocument/didOpen","params":{
                "textDocument":{"uri":uri,"text":source,"version":1}
            }})],
        );
        let diagnostics = &reply[0]["params"]["diagnostics"];
        if accepts {
            assert_eq!(diagnostics, &json!([]));
        } else {
            assert_eq!(diagnostics[0]["code"], "INVALID_SOURCE");
            let message = diagnostics[0]["message"].as_str().unwrap();
            assert!(
                message.contains("source imports require a workspace"),
                "{message}"
            );
            assert!(!message.contains(name));
        }
    }
    assert_eq!(p.read("entry.watt"), source.as_bytes());
}

#[test]
fn query_distinguishes_a_missing_symbol_argument_from_an_unfinished_tag() {
    let p = Project::new("unfinished-tag");
    let good = r#"(module
        ;; @param $"in stock" Number available.
        (func $take (param $"in stock" i32) (result i32) local.get 0))"#;
    p.put("shop.watt", good);
    assert!(p
        .cli(&["query", "shop.watt", "--symbol"], 2)
        .contains("missing value for --symbol"));
    let query = ["query", "shop.watt", "--symbol", "take"];
    assert_eq!(parse(&p.cli(&query, 0))["diagnostics"], json!([]));
    let bad = good.replacen(r#"$"in stock""#, r#"$"in stock"#, 1);
    p.put("shop.watt", &bad);
    let view = parse(&p.cli(&["query", "shop.watt"], 0));
    let d = &view["diagnostics"][0];
    assert_eq!(d["code"], "UNKNOWN_DOC_PARAM");
    assert_eq!(d["span"]["start"], bad.find("$\"in").unwrap());
    assert_eq!(d["span"]["end"], bad.find(" stock").unwrap());
}

#[test]
fn generated_helpers_never_supply_missing_start_indices() {
    let p = Project::new("helper-start");
    let module = MAC.replacen("(module", "(module (func $setup) (start 0)", 1);
    let build = ["build", "entry.watt", "--no-cache", "-o", "out.wasm"];
    p.put("entry.watt", &module);
    p.cli(&build, 0);
    let saved = p.read("out.wasm");
    for start in ["(start 3)", "(start)"] {
        let broken = module.replace("(start 0)", start);
        p.put("entry.watt", &broken);
        let err = p.cli(&build, 2);
        if start == "(start 3)" {
            assert!(
                err.contains("function index cannot select a generated helper"),
                "{err}"
            );
        }
        let view = parse(&p.cli(&["query", "entry.watt"], 0));
        assert_eq!(view["diagnostics"][0]["code"], "INVALID_SOURCE");
        assert_eq!(p.read("out.wasm"), saved);
    }
}

#[test]
fn duplicate_functions_keep_folded_conditions_separate_from_their_arms() {
    let p = Project::new("duplicate-top-level-if");
    let func = |name: &str, index: &str, n: i32| {
        format!(
            r#"
    (func {name} (param $v i32) (result i32)
      (if (result i32) (i32.eqz (local.get {index}))
          (then (i32.const 0))
          (else (i32.add (local.get {index}) (i32.const {n})))))"#
        )
    };
    p.put(
        "if.wat",
        &format!(
            "(module{}{}{})",
            func("$first", "$v", 3),
            func("$other", "0", 4),
            func("$third", "0", 3)
        ),
    );
    p.put("none.wat", "(module)");
    p.cli(&["build", "if.wat", "-o", "if.wasm"], 0);
    let report = parse(&p.cli(&["lint", "--duplicates", "if.wat", "none.wat", "--json"], 0));
    let functions = report["groups"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|group| group["unit"] == "function")
        .collect::<Vec<_>>();
    assert_eq!(functions.len(), 2, "{report}");
    assert_eq!(functions[0]["kind"], "parameterizable");
    let names = functions[0]["occurrences"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["symbol"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(names, ["$first", "$other", "$third"]);
    exact_duplicate_pair(functions[1], "function", ["$first", "$third"]);
}

#[test]
fn external_signature_errors_keep_anonymous_export_names_on_one_line() {
    let p = Project::new("external-doc-name");
    for (spelling, name, printed) in [
        ("read", "read", "read"),
        (
            r"read\0agroup\0dnext\c2\85bytes\e2\80\a8speed\e2\80\a9each",
            "read\ngroup\rnext\u{85}bytes\u{2028}speed\u{2029}each",
            r"read\ngroup\rnext\u{85}bytes\u{2028}speed\u{2029}each",
        ),
    ] {
        p.put(
            "m.wat",
            &format!(r#"(module $P (func (export "{spelling}") (result i32) i32.const 5))"#),
        );
        let stub = format!("(module $P\n  ;; Amount.\n  (func $\"{spelling}\" (result i32)))");
        p.put("same.wat", &stub);
        p.put("wrong.wat", &stub.replace("i32", "i64"));
        for command in ["doc", "lint"] {
            let run = |file: &str, status| {
                p.cli(&[command, "m.wat", "--external", file, "--json"], status)
            };
            let error = run("wrong.wat", 2);
            assert_eq!(
                error.lines().next().unwrap(),
                format!("error: external signature mismatch for {printed}")
            );
            let view = parse(&run("same.wat", 0));
            let symbol = &view["symbols"][0];
            assert_eq!(symbol["name"], name);
            assert_eq!(symbol["exports"], json!([name]));
            assert!(symbol["fields"]
                .as_array()
                .unwrap()
                .iter()
                .any(|field| { field["file"] == "same.wat" && field["value"] == "Amount." }));
        }
    }
}

#[test]
fn documentation_compares_quoted_type_lists_and_preserves_tag_text() {
    let p = Project::new("doc-type-lists");
    let source = r#"(module
  (distinct $Age i32)
  (distinct $i32 i32)
  ;; @param {$"A\u{67}e"} v Åge.
  ;; @returns {$"A\u{67}e" $"i\33\32"} Pair.
  ;; @since {release} 1.0
  ;; @see {unfinished
  (func $pair (param $v $Age) (param $w $i32) (result $Age $i32)
    local.get $v local.get $w))"#;
    let check = |text: &str, status| {
        p.put("pair.watt", text);
        parse(&p.cli(&["doc", "pair.watt", "--strict", "--json"], status))
    };
    let report = check(source, 0);
    assert_eq!(report["diagnostics"], json!([]));
    let fields = &report["symbols"][0]["fields"];
    let pair = r#"$"A\u{67}e" $"i\33\32""#;
    for (index, ty, value) in [
        (0, r#"$"A\u{67}e""#, "Åge."),
        (1, pair, "Pair."),
        (2, "release", "1.0"),
        (3, "", "{unfinished"),
    ] {
        let field = &fields[index];
        assert_eq!(field["ty"], ty);
        assert_eq!(field["value"], value);
        let start = source.find(value).unwrap();
        assert_eq!(field["span"]["start"], start);
        assert_eq!(field["span"]["end"], start + value.len());
    }

    // A missing quote must not consume the text following the tag.
    for wrong in ["$i32 $Age", "$Age i32", "$Age", r#"$"Age"#] {
        let bad = check(&source.replace(pair, wrong), 1);
        let diagnostics = bad["diagnostics"].as_array().unwrap();
        assert_eq!(diagnostics.len(), 1, "{wrong}");
        assert_eq!(diagnostics[0]["code"], "DOC_RETURN_TYPE");
        assert_eq!(
            diagnostics[0]["span"]["start"],
            source.find("@returns").unwrap()
        );
        let field = &bad["symbols"][0]["fields"][1];
        assert_eq!(field["ty"], wrong);
        assert_eq!(field["value"], "Pair.");
    }
}

#[test]
fn memory32_offset_errors_keep_priority_over_a_later_simd_lane() {
    let p = Project::new("memory32-offset-diagnostics");
    let source = |offset: u64, lane: u8| {
        format!(
            ";; Δ\r\n(module (memory 1)\r\n  (func (export \"main\") (result i32) \
             i32.const 0 i32.load offset={offset} drop \
             v128.const i32x4 42 0 0 0 i32x4.extract_lane {lane}))\r\n"
        )
    };
    let build = ["build", "input.wat", "-o", "saved.wasm"];
    p.put("input.wat", &source(0, 0));
    p.cli(&build, 0);
    let saved = p.read("saved.wasm");
    for lane in [0, 4] {
        let wat = source(1 << 32, lane);
        p.put("input.wat", &wat);
        let error = p.cli(&build, 2);
        let issue = &parse(&p.cli(&["query", "input.wat"], 0))["diagnostics"][0];
        assert_eq!(issue["code"], "INVALID_SOURCE");
        for message in [&error[..], issue["message"].as_str().unwrap()] {
            assert!(
                message.contains("invalid var_u32: integer too large"),
                "{message}"
            );
            assert!(!message.contains("invalid lane index"), "{message}");
        }
        let at = issue["span"]["start"].as_u64().unwrap() as usize;
        assert!(at <= wat.find("i32.load").unwrap());
        if lane == 0 {
            assert_eq!(at, wat.find("func").unwrap());
        }
        assert!(error.contains(&format!("near byte {at}:")), "{error}");
        assert_eq!(p.read("saved.wasm"), saved);
    }
    assert_eq!(p.cli(&["run", "saved.wasm"], 0), "42\n");
    p.put("input.wat", &source(0, 4));
    let err = p.cli(&build, 2);
    assert!(err.contains("invalid lane index"), "{err}");
    assert_eq!(p.read("saved.wasm"), saved);
    p.put("input.wat", &source(0, 0));
    p.cli(&build, 0);
    assert_eq!(p.read("saved.wasm"), saved);
}

#[test]
fn lint_reports_no_partial_json_on_an_invalid_limit_or_exhausted_hint_budget() {
    let p = Project::new("lint-limits");
    let file = "stores.wat";
    let source = include_str!("simd-writes.wat.txt");
    p.put(file, source);
    for (setting, value, hints, reason) in [
        (
            "WATT_LINT_DIAGNOSTICS",
            "-1",
            false,
            "WATT_LINT_DIAGNOSTICS",
        ),
        (
            "WATT_COMMAND_FUEL",
            "1",
            true,
            "fuel limit 1, set WATT_COMMAND_FUEL",
        ),
    ] {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_watt"));
        cmd.current_dir(&p.0)
            .args(["lint", file, "--json", "--strict"])
            .env(setting, value);
        if hints {
            cmd.arg("--simd-hints");
        }
        let result = cmd.output().unwrap();
        let error = String::from_utf8(result.stderr).unwrap();
        assert_eq!(result.status.code(), Some(2), "{error}");
        assert!(error.contains(reason), "{error}");
        assert!(result.stdout.is_empty());
        assert_eq!(p.read(file), source.as_bytes());
    }
    let report = parse(&p.cli(&["lint", file, "--json", "--strict", "--simd-hints"], 0));
    assert_eq!(report["hints"][0]["code"], "SIMD_I32_STORE_QUAD");
    assert_eq!(p.read(file), source.as_bytes());
}

#[test]
fn byte_equality_advice_requires_exact_control_and_scalar_fallback() {
    let p = Project::new("simd-byte-equal");
    let file = "equal.wat";
    let source = include_str!("simd-byte-equal.wat.txt").replace('\n', "\r\n");
    let args = ["lint", file, "--strict", "--simd-hints", "--json"];
    p.put(file, &source);
    let plain = parse(&p.cli(&["lint", file, "--strict", "--json"], 0));
    let mut report = parse(&p.cli(&args, 0));
    let hints = report.as_object_mut().unwrap().remove("hints").unwrap();
    assert_eq!(report, plain);
    assert_eq!(hints.as_array().unwrap().len(), 1);
    let hint = &hints[0];
    assert_eq!(hint["code"], "SIMD_BYTE_EQUAL");
    assert_eq!(hint["op"], "i32.load8_u");
    assert_eq!(hint["lanes"], 16);
    assert_eq!(hint["file"], file);
    assert_eq!(
        hint["span"],
        json!({
            "line":4,"column":13,
            "start":source.find("(loop $more").unwrap(),
            "end":source.find("\r\n    i32.const 1").unwrap()
        })
    );
    let message = hint["message"].as_str().unwrap();
    for term in [
        "v128.load",
        "i8x16.eq",
        "in bounds",
        "non-wrapping",
        "scalar remainder",
        "traps",
        "early mismatch",
    ] {
        assert!(message.contains(term));
    }
    assert_eq!(p.read(file), source.as_bytes());
    assert_eq!(
        p.cli(&["lint", file, "--simd-hints"], 0),
        format!(
            "{file}:4:13 SIMD_BYTE_EQUAL {message} [{},{})\n",
            hint["span"]["start"], hint["span"]["end"]
        )
    );
    let annotated = source.replace(
        "    (; θ ;) (loop $more",
        "    (; θ ;)\r\n    ;; @lint-ignore SIMD_BYTE_EQUAL: packing measured slower\r\n    (loop $more",
    );
    p.put(file, &annotated.replace("@lint-ignore", "@lint-offset"));
    let active = parse(&p.cli(&args, 0));
    p.put(file, &annotated);
    let suppressed = parse(&p.cli(&args, 0));
    assert_eq!(suppressed["hints"], json!([]));
    assert_eq!(suppressed["lint_ignores"][0]["code"], "SIMD_BYTE_EQUAL");
    assert_eq!(suppressed["lint_ignores"][0]["status"], "suppressed");
    assert_eq!(
        suppressed["lint_ignores"][0]["target"],
        active["hints"][0]["span"]
    );
    assert_eq!(
        suppressed["lint_ignores"][0]["target"]["start"],
        annotated.find("(loop $more").unwrap()
    );
    assert_eq!(
        suppressed["lint_ignores"][0]["target"]["end"],
        annotated.find("\r\n    i32.const 1").unwrap()
    );
    assert_eq!(p.read(file), annotated.as_bytes());
    let compiler = include_str!("../bootstrap/compiler.watt");
    let start = compiler.find("  (func $equal ").unwrap();
    let end = compiler[start..].find("\n\n").unwrap() + start;
    p.put(
        file,
        &format!("(module (memory 1) {})", &compiler[start..end]),
    );
    assert_eq!(
        parse(&p.cli(&args, 0))["hints"][0]["code"],
        "SIMD_BYTE_EQUAL"
    );
    // A valid but shadowed label branches to the loop, not the outer block.
    let shadowed = format!(
        "(module (memory 1) {})",
        compiler[start..end].replace("$done", "$more")
    );
    p.put(file, &shadowed);
    assert_eq!(parse(&p.cli(&args, 0))["hints"], json!([]));
    assert_eq!(p.read(file), shadowed.as_bytes());
    // Valid but different control, indices, reads, effects and memory ownership.
    for changed in [
        source.replace("(i32.const 1)))", "(i32.const 2)))"),
        source.replace("i32.ne", "i32.eq"),
        source.replace(
            "(local.get $b) (local.get $n)",
            "(local.get $b) (local.get $a)",
        ),
        source.replace("i32.load8_u", "i32.load8_u offset=1"),
        source.replace(
            "(br $more)",
            "(i32.store8 (local.get $a) (i32.const 1)) (br $more)",
        ),
        source.replace("(memory 1)", "(memory 1) (memory 1)"),
        source.replace("(memory 1)", "(memory 1 1 shared)"),
    ] {
        p.put(file, &changed);
        assert_eq!(parse(&p.cli(&args, 0))["hints"], json!([]));
        assert_eq!(p.read(file), changed.as_bytes());
    }
    for invalid in [
        source.replace("(br $more)", "(br $missing)"),
        source.replace("(memory 1)", "(memory 1 shared)"),
    ] {
        p.put(file, &invalid);
        assert_eq!(parse(&p.cli(&args, 1))["hints"], json!([]));
    }
}

#[test]
fn native_lint_ignores_keep_extended_rule_ranges_and_other_findings() {
    let p = Project::new("lint-ignore-extended");
    let wides = include_str!("simd-lanes.wat.txt");
    let narrow = |bits, count, width| {
        let stores = (0..count)
            .map(|lane| {
                format!(
                    "(i32.store{bits} offset={} (i32.const 65520) (local.get {}))",
                    lane * width,
                    if lane % 2 == 0 { "$a" } else { "$b" }
                )
            })
            .collect::<Vec<_>>()
            .join("\r\n    ");
        format!("(module (memory 1 1)\n  (func (param $a i32) (param $b i32)\n    (; λ ;) {stores}\n    (nop)))")
    };
    let bytes = narrow(8, 16, 1);
    let halves = narrow(16, 8, 2);
    let array = "(module (memory 1 1)\n  (func (result i32) (local $p i32)\n    (local.set $p (i32.const 16))\n    (; λ ;) (loop $again\n      (i32.store (local.get $p) (i32.add (i32.load (local.get $p)) (i32.const -3)))\n      (local.set $p (i32.add (local.get $p) (i32.const 4)))\n      (br_if $again (i32.lt_u (local.get $p) (i32.const 64))))\n    local.get $p))";
    let cases = [
        (wides, "(local.set $first (i64.add", "SIMD_I64_PAIR", 2),
        (wides, "(local.set $first (f32.add", "SIMD_F32_QUAD", 2),
        (wides, "(local.set $first (f64.add", "SIMD_F64_PAIR", 2),
        (bytes.as_str(), "(i32.store8", "SIMD_I8_STORE_GROUP", 0),
        (halves.as_str(), "(i32.store16", "SIMD_I16_STORE_GROUP", 0),
        (array, "(loop $again", "SIMD_I32_ARRAY_ADD", 0),
    ];
    let mut names = Vec::new();
    for (i, (source, marker, code, _)) in cases.iter().enumerate() {
        let decorated = source.replacen(
            *marker,
            &format!(";; @lint-ignore {code}: verified λ\n    {marker}"),
            1,
        );
        let active = format!("active-{i}.wat");
        let dismissed = format!("dismissed-{i}.wat");
        p.put(&active, &decorated.replace("@lint-ignore", "@lint-offset"));
        p.put(&dismissed, &decorated);
        names.extend([active, dismissed]);
    }
    let refs: Vec<_> = names.iter().map(String::as_str).collect();
    let reports = lint_simd_batch(&p, &refs);
    let (pairs, extra) = reports.as_chunks::<2>();
    assert!(extra.is_empty());
    assert_eq!(pairs.len(), cases.len());
    for ((_, _, code, remaining), pair) in cases.iter().zip(pairs) {
        let active = pair[0]["hints"]
            .as_array()
            .unwrap()
            .iter()
            .find(|hint| hint["code"] == *code)
            .unwrap();
        let dismissed = &pair[1];
        assert_eq!(dismissed["hints"].as_array().unwrap().len(), *remaining);
        assert!(!dismissed["hints"]
            .as_array()
            .unwrap()
            .iter()
            .any(|hint| hint["code"] == *code));
        assert_eq!(dismissed["lint_ignores"][0]["code"], *code);
        assert_eq!(dismissed["lint_ignores"][0]["status"], "suppressed");
        assert_eq!(dismissed["lint_ignores"][0]["target"], active["span"]);
    }
}
