use std::{cell::RefCell, fs, path::PathBuf};

// Trace the actual synchronous replay path, without sharing state between
// libtest workers or exposing a switch on the production CLI.
thread_local! {
    static EVENTS: RefCell<Vec<&'static str>> = const { RefCell::new(Vec::new()) };
}

pub(super) fn event(name: &'static str) {
    EVENTS.with_borrow_mut(|events| events.push(name));
}

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn build_never_enters_replay_in_either_scope() {
    let dir = std::env::temp_dir().join(format!("watt-proof-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let scratch = Scratch(dir.canonicalize().unwrap());
    let path = |name| scratch.0.join(name);
    let src = path("input.wat");
    let spec = path("claims.watt");
    let cert = path("certificate");
    let out = path("output.wasm");
    fs::write(
        &spec,
        include_str!("../../examples/proof/identity-spec.watt"),
    )
    .unwrap();
    let run = |cmd, args: &[&str], code, events: &[&str]| {
        let s = |p: &PathBuf| p.to_str().unwrap().to_owned();
        let mut argv = vec![
            String::from(cmd),
            s(&src),
            "--root".into(),
            s(&scratch.0),
            "--claims".into(),
            s(&spec),
        ];
        argv.extend(args.iter().map(|arg| arg.to_string()));
        assert_eq!(crate::cli(argv).unwrap(), code);
        assert_eq!(EVENTS.take(), events, "{cmd} {args:?}");
    };
    let build = |code, events: &[&str]| {
        run(
            "build",
            &[
                "--require-verified",
                "--certificate",
                cert.to_str().unwrap(),
                "-o",
                out.to_str().unwrap(),
            ],
            code,
            events,
        );
    };
    let id = include_str!("../../examples/proof/identity.wat");
    fs::write(&src, id).unwrap();
    let certificate = cert.to_str().unwrap();
    run("prove", &["-o", certificate], 0, &["proof"]);
    build(0, &["proof"]);
    let original = fs::read(&out).unwrap();
    let valid = fs::read(&cert).unwrap();
    let bad = include_str!("../../examples/proof/increment.wat");
    let mixed = bad.replacen(
        "(module",
        r#"(module
        (func (export "a") (param i32) (result i32) (effects) local.get 0)"#,
        1,
    );
    for (source, earlier) in [(bad, vec![]), (mixed.as_str(), vec!["proof"])] {
        fs::write(&src, source).unwrap();
        for scope in ["ir", "wasm"] {
            // Prove finds and rechecks the witness. Verify replays it once.
            let replay = ["replay", "engine", "instantiate", "call"];
            let mut trace = earlier.clone();
            trace.extend(replay);
            let args = ["--scope", scope, "--certificate", certificate];
            run(
                "prove",
                &["--scope", scope, "-o", certificate],
                1,
                &[trace.as_slice(), &replay].concat(),
            );
            run("verify", &args, 1, &trace);
            // Even the first, valid proof must not be checked in a mixed bundle.
            build(1, &[]);
            assert_eq!(fs::read(&out).unwrap(), original);
        }
    }
    fs::write(&cert, &valid).unwrap();
    build(1, &[]); // stale
    for prefix in [
        "(module (func $init unreachable) (start $init)",
        r#"(module (import "host" "missing" (func (result i32)))"#,
    ] {
        fs::write(&src, id.replacen("(module", prefix, 1)).unwrap();
        build(1, &[]);
    }
    fs::write(&src, id).unwrap();
    let mut forged: serde_json::Value = serde_json::from_slice(&valid).unwrap();
    forged["entries"][0]["evidence"]["steps"][0]["at"] = 99.into();
    fs::write(&cert, forged.to_string()).unwrap();
    build(1, &["proof"]);
    fs::write(&cert, "{").unwrap();
    build(1, &[]);
    fs::remove_file(&cert).unwrap();
    build(1, &[]);
    assert_eq!(fs::read(out).unwrap(), original);
}
