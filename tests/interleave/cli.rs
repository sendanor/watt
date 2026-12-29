use crate::common::Project;

const CHAINS: &str = include_str!("chains.wat");

fn build(p: &Project, source: &str, policy: &str) -> Vec<u8> {
    p.put("entry.wat", source);
    let mut args = vec!["build", "entry.wat", "-o", "out.wasm"];
    let option = format!("--interleave={policy}");
    if !policy.is_empty() {
        args.push(&option);
    }
    p.cli(&args, 0);
    p.read("out.wasm")
}

fn run(p: &Project, expected: i32) {
    assert_eq!(p.cli(&["run", "out.wasm"], 0), format!("{expected}\n"));
}

#[test]
fn explicit_width_is_deterministic_and_preserves_storage() {
    let p = Project::new("schedule");
    let plain = build(&p, CHAINS, "");
    for serial in ["off", "1", "auto"] {
        assert_eq!(build(&p, CHAINS, serial), plain);
    }
    let mut state = [0i32; 3];
    for _ in 0..1024 {
        for (slot, (factor, bias)) in state.iter_mut().zip([(3, 7), (5, 23), (7, 12)]) {
            *slot = slot.wrapping_mul(factor).wrapping_add(bias);
        }
    }
    let result = state.into_iter().fold(0x45fec42a, i32::wrapping_add);
    assert_eq!(result, 42);
    run(&p, result);
    let first = CHAINS.find("      (local.set").unwrap();
    let last = CHAINS.find("      (br_if").unwrap();
    let lines: Vec<_> = CHAINS[first..last].split_inclusive('\n').collect();
    for (width, order) in [
        ("2", [0, 3, 1, 4, 2, 5, 6, 7, 8]),
        ("3", [0, 3, 6, 1, 4, 7, 2, 5, 8]),
    ] {
        let middle: String = order.into_iter().map(|i| lines[i]).collect();
        let ordered = format!("{}{middle}{}", &CHAINS[..first], &CHAINS[last..]);
        let oracle = build(&p, &ordered, "off");
        assert_ne!(oracle, plain);
        assert_eq!(build(&p, CHAINS, width), oracle);
        run(&p, result);
        assert_eq!(build(&p, CHAINS, width), oracle);
        assert_eq!(build(&p, &ordered, width), oracle);
    }
}

fn vectors(chains: usize, depth: usize, scalar: usize) -> String {
    let mut body = String::new();
    for id in 0..chains {
        for _ in 0..depth {
            body.push_str(&format!(
                "(local.set {id} (i32x4.add (local.get {id}) (v128.const i32x4 7 0 0 0)))\n"
            ));
        }
    }
    // Independent scalar writes leave the true depth unchanged.
    for id in chains..chains + scalar {
        body.push_str(&format!("(local.set {id} (i32.const 9))\n"));
    }
    let vectors = "(local v128)".repeat(chains);
    let extra = "(local i32)".repeat(scalar);
    format!(
        "(module (func (export \"main\") (result i32) {vectors}{extra} {body}
             (i32x4.extract_lane 0 (local.get 0))))"
    )
}

#[test]
fn auto_uses_true_depth_parallelism_and_simd_fraction() {
    let p = Project::new("schedule-auto");
    for (chains, depth, extra, accept) in [
        (3, 6, 0, true),
        (4, 6, 8, true),
        (4, 6, 9, false),
        (3, 5, 0, false),
        (2, 6, 0, false),
    ] {
        let source = vectors(chains, depth, extra);
        let plain = build(&p, &source, "");
        let scheduled = build(&p, &source, "3");
        assert_ne!(plain, scheduled);
        run(&p, (depth * 7) as i32);
        assert_eq!(
            build(&p, &source, "auto"),
            if accept { scheduled } else { plain }
        );
        run(&p, (depth * 7) as i32);
    }
}

fn module(body: &str) -> String {
    format!(
        r#"(module (memory 1) (global (mut i32) (i32.const 0))
        (func $helper)
        (func (export "main") (result i32) (local i32 i32 i32)
          {body} local.get 0 local.get 1 i32.add local.get 2 i32.add))"#
    )
}

#[test]
fn raw_war_waw_and_read_sharing_are_distinct() {
    let p = Project::new("schedule-hazards");
    // Write x twice, read it twice, replace it after the last read.
    let ops = [
        "i32.const 1 local.set 0",
        "i32.const 2 local.set 0",
        "local.get 0 local.set 1",
        "local.get 0 local.set 2",
        "i32.const 38 local.set 0",
    ];
    let deps = module(&ops.join("\n"));
    assert_eq!(build(&p, &deps, "3"), build(&p, &deps, ""));
    run(&p, 42);
    // A write that ignores x still cannot leap over a delayed write to x.
    let prefix = "i32.const 2 local.set 1 local.get 1 local.set 0";
    let waw = module(&format!("{prefix} i32.const 40 local.set 0"));
    assert_eq!(build(&p, &waw, "off"), build(&p, &waw, "3"));
    run(&p, 42);
    // A read delayed by y must precede the next otherwise independent write.
    let war = module("i32.const 1 local.set 1 local.get 0 local.get 1 i32.add local.set 2 i32.const 40 local.set 0");
    assert_eq!(build(&p, &war, "off"), build(&p, &war, "3"));
    run(&p, 42);
    // A chain of updates between two reads must not inhibit the second read.
    let a = "local.get 0 i32.const 20 i32.add local.set 1";
    let b = "local.get 1 i32.const 1 i32.add local.set 1";
    let c = "local.get 0 i32.const 21 i32.add local.set 2";
    assert_eq!(
        build(&p, &module(&[a, b, c].join("\n")), "2"),
        build(&p, &module(&[a, c, b].join("\n")), "off")
    );
    run(&p, 42);
}

#[test]
fn barriers_and_unproved_stack_or_metadata_stay_in_place() {
    let p = Project::new("schedule-barriers");
    let first = "i32.const 20 local.set 0 local.get 0 i32.const 1 i32.add local.set 0";
    let later = "i32.const 21 local.set 1";
    for gap in [
        "block nop end",
        "call $helper",
        "i32.const 0 global.set 0",
        "i32.const 0 i32.load drop",
        "i32.const 0 i32.const 0 i32.store",
        "i32.const 8 i32.const 2 i32.div_u drop",
        "i32.const 0 local.tee 2 drop",
        "f32.const 0 drop",
        "i32.const 0 i32.const 0 local.set 2 drop",
        "i32.const 0 nop local.set 2",
    ] {
        let source = module(&format!("{first} {gap} {later}"));
        assert_eq!(build(&p, &source, "3"), build(&p, &source, "off"), "{gap}");
        run(&p, 42);
    }
    let source = module(&format!("{first} {later}"));
    assert_ne!(build(&p, &source, "3"), build(&p, &source, "off"));
    for opaque in [
        source.replace("(local i32 i32 i32)", "(local i32 i32 i32 f32)"),
        source.replace(
            "(module",
            r#"(module (@custom "offsets" (after code) "opaque")"#,
        ),
    ] {
        assert_eq!(build(&p, &opaque, "3"), build(&p, &opaque, "off"));
    }
    let custom = source.replace(
        "(module",
        r#"(module (@custom "offsets" (after code) "opaque")"#,
    );
    let scheduled = build(&p, &source, "3");
    p.put("entry.wat", &custom);
    p.cli(
        &[
            "build",
            "entry.wat",
            "-o",
            "out.wasm",
            "--interleave=3",
            "--strip-custom",
        ],
        0,
    );
    assert_eq!(p.read("out.wasm"), scheduled);
    let trap = module(&format!(
        "{first} i32.const 1 i32.const 0 i32.div_s drop {later}"
    ));
    assert_eq!(build(&p, &trap, "off"), build(&p, &trap, "3"));
    assert!(p.cli(&["run", "out.wasm"], 2).contains("divide by zero"));
}

#[test]
fn invalid_options_never_publish() {
    let p = Project::new("schedule-options");
    p.put("entry.wat", CHAINS);
    p.put("out.wasm", "original");
    for args in [
        vec!["--interleave=0"],
        vec!["--interleave=256"],
        vec!["--interleave=+3"],
        vec!["--interleave=02"],
        vec!["--interleave="],
        vec!["--interleave=off", "--interleave=auto"],
        vec!["--interleave=2", "--require-verified"],
    ] {
        let mut command = vec!["build", "entry.wat", "-o", "out.wasm"];
        command.extend(args);
        assert!(p.cli(&command, 2).contains("--interleave"));
        assert_eq!(p.read("out.wasm"), b"original");
    }
    p.cli(&["run", "entry.wat", "--interleave=3"], 2);
}

#[test]
fn latest_reader_in_source_may_run_before_an_earlier_reader() {
    let p = Project::new("schedule-reader-waves");
    let source = |body: &str| {
        format!(
            r#"(module (func (export "main") (result i32)
        (local $x i32) (local $y i32) (local $z i32) (local $t i32)
        {body} local.get $z local.get $x i32.add))"#
        )
    };
    let a = "i32.const 20 local.set $y";
    let b = "local.get $y i32.const 1 i32.add local.set $y";
    let c = "local.get $y local.get $x i32.add local.set $z";
    let d = "local.get $x local.set $t";
    let e = "i32.const 21 local.set $x";
    let original = source(&[a, b, c, d, e].join("\n"));
    let expected = source(&[a, d, b, c, e].join("\n"));
    // Forgetting C when recording D would make E precede C and return 63.
    assert_eq!(build(&p, &expected, "off"), build(&p, &original, "3"));
    run(&p, 42);
    // A pure overwrite must wait for the preceding delayed write to x.
    let waw = source(
        &[
            a,
            "local.get $y i32.const 1 i32.add local.set $x",
            "i32.const 42 local.set $x",
        ]
        .join("\n"),
    );
    assert_eq!(build(&p, &waw, "off"), build(&p, &waw, "3"));
    run(&p, 42);
}
