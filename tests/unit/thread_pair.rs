//! Linux launch boundaries shared by the standalone pair and the feature unit.
use super::*;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::process::ExitStatusExt;

// Check the standalone entry point's signature without consuming libtest argv.
const _: fn() -> ExitCode = super::main;

fn malformed_arguments(grants: Grants) {
    let bad = OsString::from_vec(vec![0xff]);
    let mut worker =
        ["--worker", "/missing", "hash", "1", "2", "3", "a", "b", "1"].map(OsString::from);
    let error = |args: &[OsString]| execute_granted(args, grants).unwrap_err().to_string();
    assert_eq!(error(&worker), "expected the pinned lowercase SHA-256");
    worker[2] = "0".repeat(64).into();
    for i in 2..=7 {
        let mut args = worker.clone();
        args[i] = bad.clone();
        assert_eq!(error(&args), "expected UTF-8 argument");
    }
    for i in 3..=5 {
        let mut args = worker.clone();
        args[i] = "NaN".into();
        assert_eq!(error(&args), "invalid digit found in string");
    }
    worker[8] = "2".into();
    assert_eq!(error(&worker), "invalid child frame");
    let run = ["run", "missing", "hash", "a", "b"].map(OsString::from);
    for i in 2..=4 {
        let mut args = run.clone();
        args[i] = bad.clone();
        assert_eq!(error(&args), "expected UTF-8 argument");
    }
    let overflow = Grants {
        timeout: Duration::MAX,
        ..grants
    };
    assert_eq!(
        execute_granted(&run, overflow).unwrap_err().to_string(),
        "native pair timeout exceeds host clock"
    );
}

fn pinned_reads(grants: Grants) {
    let path = std::env::temp_dir().join(format!("pair-input-{}", process::id()));
    let mut opened = File::create_new(&path).unwrap();
    // The test owns this inode. Keep its descriptor alive while verifying
    // absence by name, empty-file refusal and changes to the pinned length.
    fs::remove_file(&path).unwrap();
    let mut input = Input {
        path,
        hash: "0".repeat(64),
        identity: FileIdentity {
            dev: 0,
            ino: 0,
            len: 1,
        },
        entries: ["first".into(), "second".into()],
    };
    assert_eq!(
        read_pinned(&input)
            .unwrap_err()
            .downcast_ref::<std::io::Error>()
            .unwrap()
            .kind(),
        std::io::ErrorKind::NotFound
    );
    assert_eq!(
        read_verified(&mut opened, &input).unwrap_err().to_string(),
        "expected a regular Wasm binary"
    );
    opened.write_all(b"input").unwrap();
    assert_eq!(
        read_verified(&mut opened, &input).unwrap_err().to_string(),
        "pinned module identity changed"
    );
    assert!(read_bounded(&mut opened, u64::MAX).is_err());
    let mut directory = File::open(std::env::temp_dir()).unwrap();
    assert_eq!(
        read_bounded(&mut directory, 4)
            .unwrap_err()
            .downcast_ref::<std::io::Error>()
            .unwrap()
            .kind(),
        std::io::ErrorKind::IsADirectory
    );
    assert_eq!(
        process_start(0)
            .unwrap_err()
            .downcast_ref::<std::io::Error>()
            .unwrap()
            .kind(),
        std::io::ErrorKind::NotFound
    );
    assert_eq!(
        parse_start("missing").unwrap_err().to_string(),
        "invalid child process identity"
    );
    assert_eq!(
        parse_start("123 (child)").unwrap_err().to_string(),
        "missing child starttime"
    );
    assert_eq!(
        parse_start(&format!("123 (child) {}bad", "0 ".repeat(19)))
            .unwrap_err()
            .to_string(),
        "invalid child starttime"
    );
    input.identity = file_identity(&opened).unwrap();
    let overflow = Grants {
        timeout: Duration::MAX,
        ..grants
    };
    assert_eq!(
        child(input, false, overflow).unwrap_err().to_string(),
        "native pair timeout exceeds host clock"
    );
}

fn command_failures() {
    let active = AtomicBool::new(false);
    let cancelled = AtomicBool::new(true);
    let end = Instant::now() + Duration::from_secs(10);
    let mut missing = Command::new("/proc/self/no-such-command");
    assert_eq!(
        start(&mut missing, false, &active, end)
            .unwrap_err()
            .downcast_ref::<std::io::Error>()
            .unwrap()
            .kind(),
        std::io::ErrorKind::NotFound
    );
    // Keep a real subprocess alive on an open pipe while the launch fails.
    // The owner's Drop must kill and reap it even without an explicit stop.
    let mut cmd = Command::new("cat");
    cmd.stdin(Stdio::piped()).stdout(Stdio::null());
    let mut job = Job(cmd.spawn().unwrap());
    let pid = job.0.id();
    let control = job.0.stdin.take().unwrap();
    assert_eq!(
        exchange(&mut job, &active, end).unwrap_err().to_string(),
        "missing control pipe"
    );
    assert!(job.0.try_wait().unwrap().is_none());
    let before = process_start(pid).unwrap();
    drop(job);
    assert_ne!(process_start(pid).ok(), Some(before));
    drop(control);
    assert_eq!(
        start(&mut cmd, false, &cancelled, end)
            .unwrap_err()
            .to_string(),
        "native pair cancelled before launch"
    );
    // A reaped process has closed its read end even if the owner retained
    // the launch pipe. Sending a ticket must surface the broken pipe.
    let mut finished = Job(Command::new("true").stdin(Stdio::piped()).spawn().unwrap());
    let control = finished.0.stdin.take();
    assert!(finished.0.wait().unwrap().success());
    finished.0.stdin = control;
    assert_eq!(
        exchange(&mut finished, &active, end)
            .unwrap_err()
            .downcast_ref::<std::io::Error>()
            .unwrap()
            .kind(),
        std::io::ErrorKind::BrokenPipe
    );
    let mut no_output = Command::new("head");
    no_output
        .args(["-c", "1"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null());
    assert_eq!(
        start(&mut no_output, false, &active, end)
            .unwrap_err()
            .to_string(),
        "missing result pipe"
    );
    let exit = |code| process::ExitStatus::from_raw(code << 8);
    for (status, reason) in [
        (TIMEOUT, "native pair deadline exceeded"),
        (CANCELLED, "native pair cancelled"),
    ] {
        assert_eq!(
            check_exit(exit(status), &active, end)
                .unwrap_err()
                .to_string(),
            reason
        );
    }
    assert_eq!(
        check_exit(exit(0), &active, Instant::now())
            .unwrap_err()
            .to_string(),
        "late native pair response"
    );
    assert_eq!(
        check_exit(exit(0), &cancelled, end)
            .unwrap_err()
            .to_string(),
        "native pair cancelled"
    );
    assert_eq!(
        response(File::open(std::env::temp_dir()).unwrap(), &active, end)
            .unwrap_err()
            .downcast_ref::<std::io::Error>()
            .unwrap()
            .kind(),
        std::io::ErrorKind::IsADirectory
    );
    for size in [0, 7, 9] {
        assert_eq!(
            response(&[0; 9][..size], &active, end)
                .unwrap_err()
                .to_string(),
            "invalid native pair response"
        );
    }
    assert_eq!(
        response(&[0; 8][..], &cancelled, end)
            .unwrap_err()
            .to_string(),
        "native pair response no longer authorized"
    );
}

#[test]
fn supervisor_refuses_invalid_frames_and_reaps_failed_launches() {
    let grants = Grants {
        memory: None,
        fuel: 2,
        timeout: Duration::from_secs(5),
    };
    malformed_arguments(grants);
    pinned_reads(grants);
    command_failures();

    let pair = [0x0403_0201, -2];
    let expected = [1, 2, 3, 4, 0xfe, 0xff, 0xff, 0xff];
    let mut bytes = [0u8; 8];
    write_pair(&mut &mut bytes[..], pair).unwrap();
    assert_eq!(bytes, expected);
    // The second scalar cannot fit. A prefix is never a successful reply.
    let mut short = [0u8; 5];
    let error = write_pair(&mut &mut short[..], pair).unwrap_err();
    assert_eq!(
        error.downcast_ref::<std::io::Error>().unwrap().kind(),
        std::io::ErrorKind::WriteZero
    );
    assert_eq!(short, expected[..5]);
    let (reader, mut writer) = std::io::pipe().unwrap();
    drop(reader);
    let error = write_pair(&mut writer, pair).unwrap_err();
    assert_eq!(
        error.downcast_ref::<std::io::Error>().unwrap().kind(),
        std::io::ErrorKind::BrokenPipe
    );
    engine::check_failures();
}
