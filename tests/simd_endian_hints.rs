mod common;

use common::Project;
use serde_json::{json, Value};

const CASES: &[(&str, &str, bool)] = &[
    (
        "negative-import-source.wat",
        include_str!("../experiments/simd-endian-hint/negative-import-source.wat"),
        false,
    ),
    (
        "invalid-duplicate-local.wat",
        include_str!("../experiments/simd-endian-hint/invalid-duplicate-local.wat"),
        false,
    ),
    (
        "negative-destination-oob.wat",
        include_str!("../experiments/simd-endian-hint/negative-destination-oob.wat"),
        false,
    ),
    (
        "negative-extra-effect.wat",
        include_str!("../experiments/simd-endian-hint/negative-extra-effect.wat"),
        false,
    ),
    (
        "negative-helper-effect.wat",
        include_str!("../experiments/simd-endian-hint/negative-helper-effect.wat"),
        false,
    ),
    (
        "negative-helper-numeric-call.wat",
        include_str!("../experiments/simd-endian-hint/negative-helper-numeric-call.wat"),
        false,
    ),
    (
        "negative-helper-wrong-mask.wat",
        include_str!("../experiments/simd-endian-hint/negative-helper-wrong-mask.wat"),
        false,
    ),
    (
        "negative-hidden-helper-effect.wat",
        include_str!("../experiments/simd-endian-hint/negative-hidden-helper-effect.wat"),
        false,
    ),
    (
        "negative-imported-helper.wat",
        include_str!("../experiments/simd-endian-hint/negative-imported-helper.wat"),
        false,
    ),
    (
        "negative-induction-not-zero.wat",
        include_str!("../experiments/simd-endian-hint/negative-induction-not-zero.wat"),
        false,
    ),
    (
        "negative-partial-write-trap.wat",
        include_str!("../experiments/simd-endian-hint/negative-partial-write-trap.wat"),
        false,
    ),
    (
        "negative-quoted-helper.wat",
        include_str!("../experiments/simd-endian-hint/negative-quoted-helper.wat"),
        false,
    ),
    (
        "negative-quoted-local.wat",
        include_str!("../experiments/simd-endian-hint/negative-quoted-local.wat"),
        false,
    ),
    (
        "negative-source-local.wat",
        include_str!("../experiments/simd-endian-hint/negative-source-local.wat"),
        false,
    ),
    (
        "negative-stride-eight.wat",
        include_str!("../experiments/simd-endian-hint/negative-stride-eight.wat"),
        false,
    ),
    (
        "negative-two-memories.wat",
        include_str!("../experiments/simd-endian-hint/negative-two-memories.wat"),
        false,
    ),
    (
        "negative-wrong-index.wat",
        include_str!("../experiments/simd-endian-hint/negative-wrong-index.wat"),
        false,
    ),
    (
        "positive-decimal-mask.wat",
        include_str!("../experiments/simd-endian-hint/positive-decimal-mask.wat"),
        true,
    ),
    (
        "positive-relocated.wat",
        include_str!("../experiments/simd-endian-hint/positive-relocated.wat"),
        true,
    ),
    (
        "positive-same-label-as-local.wat",
        include_str!("../experiments/simd-endian-hint/positive-same-label-as-local.wat"),
        true,
    ),
    (
        "positive.wat",
        include_str!("../experiments/simd-endian-hint/positive.wat"),
        true,
    ),
];

fn reports(text: &str) -> Vec<Value> {
    text.lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn endian_hint_checks_exact_bindings_control_effects_and_destination() {
    let project = Project::new("simd-endian-block");
    project.put(
        "endian-identity.watt",
        include_str!("../experiments/simd-endian-hint/endian-identity.watt"),
    );
    let mut positive = String::new();
    for &(file, source, _) in CASES {
        let source = if file == "positive.wat" {
            positive = source
                .replace("    (loop $words", "    (; θ ;) (loop $words")
                .replace('\n', "\r\n");
            positive.as_str()
        } else {
            source
        };
        project.put(file, source);
    }
    let files: Vec<_> = CASES.iter().map(|(file, _, _)| *file).collect();
    let plain = reports(&project.cli(
        &[&["lint", "--batch", "--strict", "--json", "--"][..], &files].concat(),
        1,
    ));
    let hinted = reports(
        &project.cli(
            &[
                &[
                    "lint",
                    "--batch",
                    "--strict",
                    "--simd-hints",
                    "--json",
                    "--",
                ][..],
                &files,
            ]
            .concat(),
            1,
        ),
    );
    assert_eq!(plain.len(), CASES.len());
    assert_eq!(hinted.len(), CASES.len());
    for (((file, source, expected), default), mut report) in CASES.iter().zip(plain).zip(hinted) {
        let hints = report.as_object_mut().unwrap().remove("hints").unwrap();
        assert_eq!(report, default);
        assert!(default.get("hints").is_none());
        if *expected {
            assert_eq!(hints.as_array().unwrap().len(), 1, "{file}");
            let hint = &hints[0];
            assert_eq!(hint["code"], "SIMD_ENDIAN32_BLOCK");
            assert_eq!(hint["op"], "i32.load");
            assert_eq!(hint["lanes"], 4);
            assert_eq!(hint["file"], *file);
            let message = hint["message"].as_str().unwrap();
            for term in [
                "v128.load",
                "i8x16.shuffle",
                "v128.store",
                "in bounds",
                "non-wrapping",
                "disjoint",
                "64",
                "scalar loop",
                "partial writes",
                "trap order",
            ] {
                assert!(message.contains(term));
            }
            if *file == "positive.wat" {
                assert_eq!(
                    hint["span"],
                    json!({
                        "line": 10,
                        "column": 13,
                        "start": positive.find("(loop $words").unwrap(),
                        "end": positive.find("\r\n    local.get $i").unwrap()
                    })
                );
                assert_eq!(
                    project.cli(&["lint", file, "--simd-hints"], 0),
                    format!(
                        "{file}:10:13 SIMD_ENDIAN32_BLOCK {message} [{},{})\n",
                        hint["span"]["start"], hint["span"]["end"]
                    )
                );
                assert_eq!(project.read(file), positive.as_bytes());
            } else {
                assert_eq!(project.read(file), source.as_bytes());
            }
        } else {
            assert_eq!(hints, json!([]), "{file}");
            assert_eq!(project.read(file), source.as_bytes());
        }
    }
    let annotated = include_str!("../experiments/simd-endian-hint/positive.wat").replace(
        "    (loop $words",
        "    ;; @lint-ignore SIMD_ENDIAN32_BLOCK: measured slower\n    (loop $words",
    );
    let file = "annotated.wat";
    project.put(file, &annotated.replace("@lint-ignore", "@lint-offset"));
    let active: Value = serde_json::from_str(
        &project.cli(&["lint", file, "--simd-hints", "--json", "--strict"], 0),
    )
    .unwrap();
    project.put(file, &annotated);
    let suppressed: Value = serde_json::from_str(
        &project.cli(&["lint", file, "--simd-hints", "--json", "--strict"], 0),
    )
    .unwrap();
    assert_eq!(suppressed["hints"], json!([]));
    assert_eq!(suppressed["lint_ignores"][0]["code"], "SIMD_ENDIAN32_BLOCK");
    assert_eq!(suppressed["lint_ignores"][0]["status"], "suppressed");
    assert_eq!(
        suppressed["lint_ignores"][0]["target"],
        active["hints"][0]["span"]
    );
    assert_eq!(
        suppressed["lint_ignores"][0]["target"]["start"],
        annotated.find("(loop $words").unwrap()
    );
    assert_eq!(
        suppressed["lint_ignores"][0]["target"]["end"],
        annotated.find("\n    local.get $i").unwrap()
    );
    assert_eq!(project.read(file), annotated.as_bytes());
}
