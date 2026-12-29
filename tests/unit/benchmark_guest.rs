use super::*;

#[test]
fn fixed_budget_and_clock_reject_overflow_and_zero_without_a_target() -> Result<()> {
    use fixed::{result_bytes, sample_time};
    assert_eq!(
        result_bytes([16; 16].into_iter(), 10_000_000)?,
        2_560_000_000
    );
    assert_eq!(result_bytes([].into_iter(), 10_000_000)?, 0);
    for overflow in [
        result_bytes([u64::MAX, 1].into_iter(), 1),
        result_bytes([16].into_iter(), u64::MAX),
    ] {
        assert!(overflow.unwrap_err().is::<host::Rejection>());
    }
    let error = sample_time(0, 2).unwrap_err();
    assert!(error.is::<host::Rejection>());
    assert_eq!(error.to_string(), "benchmark clock did not advance");
    assert_eq!(sample_time(1, 2)?, 0.5);
    Ok(())
}

#[test]
fn benchmark_guest_v2_checks_saved_rows_and_output_boundaries() -> Result<()> {
    let source = include_str!("../measurement-bench.wat.txt");
    let cases = spec::benchmarks(source)?;
    let suite = harness(&cases)?;
    let target = wat::parse_str(include_str!("../measurement-args.wat.txt"))?;
    let run = |bytes: &[u8], room| {
        measure_guest(
            &target,
            bytes,
            None,
            ["3", "2", "42", ""],
            None,
            None,
            (room, true),
        )
    };
    // A v1 label must not smuggle a v2 declaration through the decoder.
    let mut mislabelled = suite.clone();
    let at = suite
        .windows(FIXED.len())
        .position(|w| w == FIXED.as_bytes())
        .unwrap();
    mislabelled[at + FIXED.len() - 1] = b'1';
    assert!(run(&mislabelled, None).is_err());
    let error = run(&suite, Some(1)).err().unwrap();
    assert!(error.is::<host::Rejection>());
    assert!(error.to_string().contains("exceeds disk quota"));

    let report = run(&suite, None)?;
    let bytes = serde_json::to_vec_pretty(&report)?;
    let mut published = Vec::new();
    for space in [bytes.len() - 1, bytes.len()] {
        let save = |data| {
            published = data;
            Ok(())
        };
        let result = report.publish_guest(false, Some((space, save)));
        if space < bytes.len() {
            let error = result.unwrap_err();
            assert!(error.is::<host::Rejection>());
            assert!(error.to_string().contains("exceeds disk quota"));
            assert!(published.is_empty());
        } else {
            assert_eq!(result?, 0);
            assert_eq!(published, bytes);
        }
    }
    let mut saved: Value = serde_json::from_slice(&bytes)?;
    assert_eq!(
        saved["runtime"][0]["checksum"],
        7_476_964_169_420_789_066_i64
    );
    saved["runtime"][0]["samples_ns_per_op"] = json!([99, 101]);
    let raw = serde_json::to_vec(&saved)?;
    assert!(!recheck_guest(&raw, "101")?.passed);
    assert!(recheck_guest(&raw, "102")?.passed);
    for (field, value) in [
        ("/format", json!(SECTION)),
        ("/runtime/0/results/5/0", json!("0x0000000000000028")),
        ("/runtime/0/checksum", json!(0)),
    ] {
        let mut bad = saved.clone();
        *bad.pointer_mut(field).unwrap() = value;
        assert!(recheck_guest(&serde_json::to_vec(&bad)?, "102").is_err());
    }
    Ok(())
}

#[test]
fn benchmark_guest_v2_mixed_runs_keep_exact_rows_even_when_checksums_collide() -> Result<()> {
    let source = r#"(interface $Api
      (func $id (param i32) (result i32))
      (func $advance (param i64) (result i64))
      (func $discard (param i32))
      (func $echo (param i32 i64 f32 f64 v128) (result i32 i64 f32 f64 v128)))
      (benchmark-suite $B (target $Api)
        (benchmark $id "scalar" (args 4) (expect 4) (range -1 -1))
        (benchmark $advance "next" (args 2))
        (benchmark $discard "empty" (args 0) (expect))
        (benchmark $echo "bits"
          (args -1 -1 -0.0 -nan:0x8000000000001 (v128.const i32x4 1 2 -1 0x03020100))
          (expect -1 -1 -0.0 -nan:0x8000000000001 (v128.const i64x2 0x200000001 0x03020100ffffffff))))"#;
    let suite = harness(&spec::benchmarks(source)?)?;
    let target = wat::parse_str(include_str!("../measurement-args.wat.txt").replacen(
        "(module",
        r#"(module (func (export "id") (param i32) (result i32) local.get 0)"#,
        1,
    ))?;
    let mut report = measure_guest(
        &target,
        &suite,
        None,
        ["2", "2", "42", ""],
        None,
        None,
        (Some(65_536), false),
    )?;
    let text = measure_guest(
        &target,
        &suite,
        None,
        ["2", "2", "42", ""],
        None,
        None,
        (None, false),
    )?;
    assert_eq!(report.runtime.len(), text.runtime.len());
    for (full, summary) in report.runtime.iter().zip(&text.runtime) {
        assert!(summary.results.is_none());
        assert_eq!(full.checksum, summary.checksum);
        assert!(full.result == summary.result);
        assert!(summary.median_ns_per_op > 0.0);
    }
    report.environment["cpu"] = json!("test CPU");
    let mut earlier = serde_json::to_value(&report)?;
    let rows = &mut earlier["runtime"];
    assert_eq!(rows[0]["checksum"], -30_784);
    assert!(rows[0].get("results").is_none());
    assert_eq!(rows[1]["result"], json!(["0x0000000000000002"]));
    assert_eq!(
        rows[1]["results"],
        json!([
            ["0x0000000000000044"],
            ["0x0000000000000046"],
            ["0x0000000000000048"],
            ["0x000000000000004a"]
        ])
    );
    assert_eq!(rows[2]["results"], json!([[], [], [], []]));
    assert_eq!(
        rows[3]["results"][3],
        json!([
            "0xffffffff",
            "0xffffffffffffffff",
            "0x80000000",
            "0xfff8000000000001",
            "0x03020100ffffffff0000000200000001"
        ])
    );
    // Replacing little-endian 44 00 by 43 1f preserves 31*a+b.
    rows[1]["results"][0][0] = json!("0x0000000000001f43");
    let (old, mut policy) = saved(&serde_json::to_vec(&earlier)?)?;
    let comparison = policy.pair(&old, &report)?;
    assert_eq!(comparison["cases"][1]["status"], "result_changed");
    assert_eq!(comparison["cases"][2]["status"], "inconclusive");
    Ok(())
}

#[test]
fn benchmark_guest_v2_checks_every_call_and_counts_empty_tuples() -> Result<()> {
    let suite = |sig: &str, expectation: &str| {
        let source = format!(
            r#"(interface $I (func $f {sig}))
          (benchmark-suite $B (target $I) (benchmark $f "changing" (args) (expect {expectation})))"#
        );
        harness(&spec::benchmarks(&source)?)
    };
    let run = |target: &[u8], bytes: &[u8], iters: &str, samples: &str, room| {
        measure_guest(
            target,
            bytes,
            None,
            [iters, samples, "42", ""],
            None,
            None,
            (room, true),
        )
    };
    let empty = suite("", "")?;
    let trap = wat::parse_str(r#"(module (func (export "f") unreachable))"#)?;
    for (samples, room, message) in [
        ("11", None, "invalid benchmark work budget"),
        ("10", Some(4096), "exceeds disk quota"),
    ] {
        let error = run(&trap, &empty, "1000000", samples, room).err().unwrap();
        assert!(error.to_string().contains(message), "{error}");
    }
    let checked = suite("(result i32)", "0")?;
    for n in [1, 33, 34, 37] {
        let target = wat::parse_str(format!(
            r#"(module (global $n (mut i32) (i32.const 0))
            (func (export "f") (result i32)
              (global.set $n (i32.add (global.get $n) (i32.const 1)))
              (i32.eq (global.get $n) (i32.const {n}))))"#
        ))?;
        let error = run(&target, &checked, "2", "2", None).err().unwrap();
        assert!(
            error.to_string().contains("changing: expected"),
            "{n}: {error}"
        );
    }
    Ok(())
}
