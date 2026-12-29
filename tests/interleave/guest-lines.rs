{
    // Match the native CLI fixture in both source encodings. Positions are
    // byte offsets in the original file, including the CRLFs and UTF-8.
    let folded = include_str!("lint.wat");
    let mut flat = folded.replace(";; @license MIT", ";; @license MIT\n;; λ");
    for id in ["$x", "$y", "$z"] {
        flat = flat.replace(
            &format!("(local.set {id} (v128.not (local.get {id})))"),
            &format!("local.get {id} v128.not local.set {id}"),
        );
    }
    let flat = flat.replace('\n', "\r\n");
    let message = "Possible independent SIMD chains. Try --interleave=auto and compare with --interleave=off.";
    for (source, marker, line) in [(folded, "(local.set $x", 6), (&flat[..], "local.get $x", 7)] {
        let start = source.find(marker).unwrap();
        let end = source[..source.find("    (i32x4.extract_lane").unwrap()].trim_end().len();
        let expected = json!([{
            "code":"SIMD_INTERLEAVE", "op":"local.set", "lanes":3,
            "message":message, "file":"simd-probe.wat",
            "span":{"start":start,"end":end,"line":line,"column":5}
        }]);
        fs::write(&file, source)?;
        for args in [
            &["lint", "simd-probe.wat", "--json", "--strict"][..],
            &["lint", "simd-probe.wat", "--simd-hints", "--json", "--strict"][..],
        ] {
            let report: Value = serde_json::from_slice(&run(args, "", 0)?)?;
            assert_eq!(report["diagnostics"], json!([]));
            assert_eq!(report["hints"], expected);
        }
        let text = run(&["lint", "simd-probe.wat"], "", 0)?;
        assert_eq!(
            std::str::from_utf8(&text)?,
            format!("simd-probe.wat:{line}:5 SIMD_INTERLEAVE {message} [{start},{end})\n")
        );
        assert_eq!(fs::read(&file)?, source.as_bytes());
    }

    let annotated = folded.replacen(
        "    (local.set $x",
        "    ;; @lint-ignore SIMD_INTERLEAVE: measured slower\n    (local.set $x",
        1,
    );
    fs::write(&file, &annotated)?;
    for args in [
        &["lint", "simd-probe.wat", "--json", "--strict"][..],
        &["lint", "simd-probe.wat", "--simd-hints", "--json", "--strict"][..],
    ] {
        let report: Value = serde_json::from_slice(&run(args, "", 0)?)?;
        assert_eq!(report["diagnostics"], json!([]));
        assert_eq!(report["hints"], json!([]));
        assert_eq!(report["lint_ignores"], json!([{
            "code":"SIMD_INTERLEAVE", "file":"simd-probe.wat",
            "status":"suppressed", "reason":"measured slower",
            "span":{"start":164,"end":212,"line":6,"column":5},
            "target":{"start":217,"end":1022,"line":7,"column":5}
        }]));
    }
    assert_eq!(fs::read_to_string(&file)?, annotated);

    // Independent but already ordered, too short, too deep, or split by a trap.
    let writes: Vec<_> = folded.lines().filter(|line| line.contains("(local.set")).collect();
    assert_eq!(writes.len(), 18);
    let wave = [writes[0], writes[6], writes[12]].join("\n");
    for source in [
        folded.replace(&writes.join("\n"), &[wave.as_str(); 6].join("\n")),
        folded.replacen(writes[0], "", 1),
        folded.replacen("(local.set $x", "(local.set $x (v128.const i64x2 0 0))\n    (local.set $x", 1),
        flat.replacen("local.get $x", "v128.const i64x2 0 0 local.set $x\n    local.get $x", 1),
        folded.replacen(writes[6], &format!("i32.const 1 i32.const 0 i32.div_s drop\n{}", writes[6]), 1),
    ] {
        fs::write(&file, &source)?;
        let report: Value = serde_json::from_slice(&run(
            &["lint", "simd-probe.wat", "--json", "--strict"], "", 0,
        )?)?;
        assert_eq!(report["diagnostics"], json!([]));
        assert!(report.get("hints").is_none(), "{report}");
        assert_eq!(fs::read_to_string(&file)?, source);
    }

    // Three isolated windows exercise both sides of the lookup for a
    // suppressed middle site. Numeric bindings must refer to the same locals.
    let numeric = writes.join("\n").replace("$x", "0").replace("$y", "1").replace("$z", "2");
    let nested = format!(
        "(module (func (local v128 v128 v128)\n(block $first\n{numeric})\n\
         (loop $middle\n    ;; @lint-ignore SIMD_INTERLEAVE: measured slower\n{numeric})\n\
         (block\n{numeric})))"
    );
    fs::write(&file, &nested)?;
    let multi: Value = serde_json::from_slice(&run(
        &["lint", "simd-probe.wat", "--json"], "", 0,
    )?)?;
    let starts: Vec<_> = nested.match_indices(&numeric).map(|(i, _)| i + 4).collect();
    assert_eq!(starts.len(), 3);
    assert_eq!(multi["hints"].as_array().unwrap().len(), 2);
    assert_eq!(multi["hints"][0]["span"]["start"], starts[0]);
    assert_eq!(multi["hints"][1]["span"]["start"], starts[2]);
    assert_eq!(multi["lint_ignores"][0]["target"]["start"], starts[1]);
    assert_eq!(multi["lint_ignores"][0]["status"], "suppressed");

    // A literal in any lane layout extends the first chain and removes
    // the three-way scheduling advantage. A fourth chain fills a wave.
    for (shape, count) in [
        ("i8x16", 16), ("i16x8", 8), ("i32x4", 4), ("f32x4", 4), ("f64x2", 2),
    ] {
        let lanes = " 0".repeat(count);
        let source = folded.replacen(
            "(local.set $x",
            &format!("(local.set $x (v128.const {shape}{lanes}))\n    (local.set $x"),
            1,
        );
        fs::write(&file, source)?;
        let report: Value = serde_json::from_slice(&run(
            &["lint", "simd-probe.wat", "--json"], "", 0,
        )?)?;
        assert!(report.get("hints").is_none(), "{report}");
    }
    let fourth = format!(
        "(module (func (local v128 v128 v128 v128)\n{numeric}\n{}))",
        numeric.lines().take(6).collect::<Vec<_>>().join("\n").replace('0', "3")
    );
    fs::write(&file, fourth)?;
    let four: Value = serde_json::from_slice(&run(
        &["lint", "simd-probe.wat", "--json"], "", 0,
    )?)?;
    assert_eq!(four["hints"][0]["code"], "SIMD_INTERLEAVE");

    // A later unsupported instruction must retract a completed window.
    for tail in [
        "(drop (v128.bitselect (local.get 0) (local.get 1) (local.get 2)))",
        "(loop $tail (drop (f32.const 0)))",
        "i32.const 1 (drop (i32.const 2)) drop",
    ] {
        fs::write(&file, format!("(module (func (local v128 v128 v128) (block {numeric}) {tail}))"))?;
        let report: Value = serde_json::from_slice(&run(
            &["lint", "simd-probe.wat", "--json"], "", 0,
        )?)?;
        assert!(report.get("hints").is_none(), "{report}");
    }

    // $Ab and $BA share the source tool's 33-based bucket. The first
    // declaration is behind the second one in its chain. Conflating their
    // slots would turn two independent chains into a single long chain.
    let collision = folded.replace("$x", "$Ab").replace("$y", "$BA");
    // A flat local.set may leave another value on the stack. It closes the
    // old expression, and the next complete window starts after the drop.
    let stacked = format!(
        "(module (func (local v128 v128 v128 i32) \
         i32.const 5 i32.const 9 local.set 3 drop\n{numeric}))"
    );
    for (text, marker) in [
        (collision.as_str(), "(local.set $Ab"),
        (stacked.as_str(), "(local.set 0"),
    ] {
        Validator::new().validate_all(&wat::parse_str(text)?)?;
        fs::write(&file, text)?;
        let report: Value =
            serde_json::from_slice(&run(&["lint", "simd-probe.wat", "--json"], "", 0)?)?;
        let hints = report["hints"].as_array().unwrap();
        assert_eq!(hints.len(), 1);
        assert_eq!(hints[0]["code"], "SIMD_INTERLEAVE");
        assert_eq!(hints[0]["span"]["start"], text.find(marker).unwrap());
        assert_eq!(fs::read(&file)?, text.as_bytes());
    }

    // These are valid signatures, but an indirect type use or a floating
    // local is outside the source tool's supported slot model.
    for text in [
        format!("(module (type $T (func)) (func (type $T) (local v128 v128 v128) {numeric}))"),
        format!("(module (func (local v128 v128 v128 f32) {numeric}))"),
    ] {
        Validator::new().validate_all(&wat::parse_str(&text)?)?;
        fs::write(&file, &text)?;
        let report: Value =
            serde_json::from_slice(&run(&["lint", "simd-probe.wat", "--json"], "", 0)?)?;
        assert!(report.get("hints").is_none(), "{report}");
        assert_eq!(fs::read_to_string(&file)?, text);
    }

    // The source-only parser sees unfinished editor buffers before binary
    // validation. An unknown lane shape, a nested assignment or a missing
    // binding must retract even a completed window in the same function.
    for tail in [
        "(drop (v128.const i3x9 0))",
        "(drop (local.get 0) (local.set 0 (local.get 0)))",
        "(drop (local.get $missing))",
        "(drop (local.get 3))",
    ] {
        let text = format!("(module (func (local v128 v128 v128) (block {numeric}) {tail}))");
        fs::write(&file, &text)?;
        let report: Value =
            serde_json::from_slice(&run(&["lint", "simd-probe.wat", "--json"], "", 0)?)?;
        assert!(report.get("hints").is_none(), "{tail}: {report}");
        assert_eq!(fs::read_to_string(&file)?, text);
    }
}
