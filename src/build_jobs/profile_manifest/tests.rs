use super::*;
use std::io::Cursor;

fn case(phase: Phase, target: &str, name: &str) -> Case {
    Case {
        phase,
        target: target.into(),
        name: name.into(),
    }
}
fn job() -> Job {
    Job {
        project: "compiler".into(),
        job: "job-1".into(),
        generation: 9,
        submission: [7; 32],
        worker: [1; 32],
        snapshot: [2; 32],
        build: [3; 32],
        toolchain: [4; 32],
        adapter: [5; 32],
        instrumentation: [6; 32],
    }
}
fn fixtures() -> (Vec<Case>, Vec<Producer>, Vec<Observed>) {
    let cases = vec![
        case(Phase::Rust, "cli", "same"),
        case(Phase::Rust, "cli", "other"),
        case(Phase::Wattle, "shell", "smoke"),
        case(Phase::Rust, "unit", "same"),
        case(Phase::Watt, "compiler", "smoke"),
        case(Phase::Studio, "ui", "smoke"),
    ];
    let producers = vec![
        Producer {
            id: [11; 32],
            process: [31; 32],
            object: [21; 32],
            role: Role::Discovery,
            format: Format::LlvmRaw,
            expected_exit: 0,
            cases: vec![],
        },
        Producer {
            id: [12; 32],
            process: [32; 32],
            object: [21; 32],
            role: Role::Execution,
            format: Format::LlvmRaw,
            expected_exit: 0,
            cases: cases[..2].to_vec(),
        },
        Producer {
            id: [13; 32],
            process: [33; 32],
            object: [22; 32],
            role: Role::Execution,
            format: Format::WattCoverage,
            expected_exit: 0,
            cases: cases[2..3].to_vec(),
        },
        Producer {
            id: [14; 32],
            process: [32; 32],
            object: [21; 32],
            role: Role::Support,
            format: Format::LlvmRaw,
            expected_exit: 0,
            cases: vec![],
        },
        Producer {
            id: [15; 32],
            process: [35; 32],
            object: [23; 32],
            role: Role::Execution,
            format: Format::LlvmRaw,
            expected_exit: 0,
            cases: cases[3..4].to_vec(),
        },
        Producer {
            id: [16; 32],
            process: [36; 32],
            object: [24; 32],
            role: Role::Execution,
            format: Format::WattCoverage,
            expected_exit: 0,
            cases: cases[4..5].to_vec(),
        },
        Producer {
            id: [17; 32],
            process: [37; 32],
            object: [25; 32],
            role: Role::Execution,
            format: Format::WattCoverage,
            expected_exit: 0,
            cases: cases[5..].to_vec(),
        },
    ];
    let evidence = b"same bytes can come from independent producers";
    let observed = producers
        .iter()
        .enumerate()
        .map(|(i, p)| Observed {
            job: job(),
            producer: p.id,
            process: p.process,
            object: p.object,
            role: p.role,
            format: p.format,
            completion: Completion::Exited {
                code: p.expected_exit,
                reaped: true,
                output_closed: true,
            },
            file: FileId {
                device: 1,
                inode: i as u64 + 1,
            },
            length: evidence.len() as u64,
            sha256: Sha256::digest(evidence).into(),
            results: p
                .cases
                .iter()
                .map(|c| CaseResult {
                    case: c.clone(),
                    outcome: Outcome::Passed,
                })
                .collect(),
        })
        .collect();
    (cases, producers, observed)
}
fn read(record: &Observed) -> Result<Opened<Cursor<Vec<u8>>>> {
    Ok(Opened {
        file: record.file,
        reader: Cursor::new(b"same bytes can come from independent producers".to_vec()),
    })
}

#[test]
fn exact_union_is_canonical_and_distinguishes_listing_and_execution() -> Result<()> {
    let (cases, producers, observed) = fixtures();
    let expected = Expected::new(job(), &cases, producers.clone(), 4096)?;
    let changed = Expected::new(job(), &cases, producers, 4097)?;
    assert_ne!(expected.sha256(), changed.sha256());
    let a = expected.verify_successful(observed.clone(), read)?;
    let mut reversed = observed;
    reversed.reverse();
    for record in &mut reversed {
        record.results.reverse();
    }
    let b = expected.verify_successful(reversed, read)?;
    assert_eq!(a.manifest(), b.manifest());
    assert_eq!(a.sha256(), b.sha256());
    let json: serde_json::Value = serde_json::from_slice(a.manifest()).unwrap();
    assert_eq!(json["producers"].as_array().unwrap().len(), 7);
    assert_eq!(json["producers"][0]["role"], "Discovery");
    assert_eq!(json["producers"][0]["results"].as_array().unwrap().len(), 0);
    assert_eq!(json["job"]["generation"], 9);
    assert_eq!(
        json["expected_sha256"],
        serde_json::json!(expected.sha256())
    );
    Ok(())
}

#[test]
fn malformed_expected_plan_fails_before_any_result_can_be_accepted() {
    let (cases, producers, _) = fixtures();
    let check = |cases: &[Case], producers: Vec<Producer>| {
        assert!(Expected::new(job(), cases, producers, 4096).is_err())
    };
    check(&[], producers.clone());
    check(&cases, vec![]);
    let mut duplicate = cases.clone();
    duplicate.push(cases[0].clone());
    check(&duplicate, producers.clone());
    let mut bad = producers.clone();
    bad.remove(2);
    check(&cases, bad);
    let mut bad = producers.clone();
    bad[2].cases.push(cases[0].clone());
    check(&cases, bad);
    let mut bad = producers.clone();
    bad[0].cases.push(cases[0].clone());
    check(&cases, bad);
    let mut bad = producers.clone();
    bad[3].id = bad[0].id;
    check(&cases, bad);
    let mut bad = producers.clone();
    bad[3].object = [99; 32];
    check(&cases, bad);
    let mut bad = producers.clone();
    bad[2].process = bad[1].process;
    bad[2].object = bad[1].object;
    check(&cases, bad);
    let mut bad = producers.clone();
    bad[1].cases.push(cases[3].clone());
    bad[4].cases.clear();
    check(&cases, bad);
    let mut bad = producers;
    bad[2].cases[0].name = "unregistered".into();
    check(&cases, bad);
}

// A valid inventory must open every slot. A metadata refusal must open none.
fn check_open_boundary(expected: &Expected, records: Vec<Observed>, valid: bool) {
    let count = records.len();
    for substitute in [false, true] {
        let mut opened = 0;
        let result = expected.verify_successful(records.clone(), |record| {
            assert!(
                valid,
                "invalid metadata or failed producer opened a profile"
            );
            opened += 1;
            let mut input = read(record)?;
            if substitute {
                input.file.inode += 1;
            }
            Ok(input)
        });
        if substitute {
            assert_eq!(opened, 1, "stop at the first substituted output");
            assert_eq!(
                result.err().unwrap().to_string(),
                "opened coverage output identity mismatch"
            );
        } else {
            assert_eq!(result.is_ok(), valid);
            assert_eq!(opened, if valid { count } else { 0 });
        }
        if !valid {
            break;
        }
    }
}

#[test]
fn rejects_missing_duplicates_swaps_wrong_job_and_failed_cases_before_open() -> Result<()> {
    let (cases, producers, observed) = fixtures();
    let expected = Expected::new(job(), &cases, producers, 4096)?;
    check_open_boundary(&expected, observed.clone(), true);
    let check = |bad| check_open_boundary(&expected, bad, false);
    let mut overflow = observed.clone();
    overflow[1].length = u64::MAX;
    assert_eq!(
        expected
            .verify_successful(overflow.clone(), read)
            .err()
            .unwrap()
            .to_string(),
        "coverage byte total overflow"
    );
    check(overflow);
    let mut unconfirmed = observed.clone();
    unconfirmed[1].completion = Completion::Unconfirmed;
    check(unconfirmed);
    let mut bad = observed.clone();
    bad.pop();
    check(bad);
    let mut bad = observed.clone();
    bad[3] = bad[0].clone();
    check(bad);
    let mut bad = observed.clone();
    bad[3].file = bad[0].file;
    check(bad);
    let mut bad = observed.clone();
    bad[3].producer = [99; 32];
    check(bad);
    let mut bad = observed.clone();
    bad[1].object = [99; 32];
    check(bad);
    let mut bad = observed.clone();
    bad[1].process = [99; 32];
    check(bad);
    let mut bad = observed.clone();
    bad[1].job.submission = [99; 32];
    check(bad);
    let mut bad = observed.clone();
    bad[1].role = Role::Discovery;
    check(bad);
    let mut bad = observed.clone();
    bad[1].format = Format::WattCoverage;
    check(bad);
    let mut bad = observed.clone();
    bad[1].job.generation += 1;
    check(bad);
    let mut bad = observed.clone();
    bad[1].job.worker = [99; 32];
    check(bad);
    let mut bad = observed.clone();
    bad[1].job.instrumentation = [99; 32];
    check(bad);
    let mut bad = observed.clone();
    bad[1].results.pop();
    check(bad);
    let mut bad = observed.clone();
    bad[1].results[1] = bad[1].results[0].clone();
    check(bad);
    let mut bad = observed.clone();
    bad[1].results[0].case = cases[2].clone();
    check(bad);
    let mut bad = observed.clone();
    bad[0].results = bad[1].results.clone();
    check(bad);
    for outcome in [Outcome::Failed, Outcome::Cancelled, Outcome::Skipped] {
        let mut bad = observed.clone();
        bad[1].results[0].outcome = outcome;
        check(bad);
    }
    let mut bad = observed.clone();
    bad[0].length = 0;
    check(bad);
    let mut bad = observed;
    bad[0].length = 4097;
    check(bad);
    Ok(())
}

#[test]
fn raw_bytes_and_pinned_output_identity_must_match() -> Result<()> {
    let (cases, producers, observed) = fixtures();
    let expected = Expected::new(job(), &cases, producers, 4096)?;
    let collect = |substitute: bool| {
        expected.verify_successful(observed.clone(), |r| {
            let mut input = read(r)?;
            if substitute {
                input.file.inode += 1;
            }
            Ok(input)
        })
    };
    collect(false)?;
    assert_eq!(
        collect(true).err().unwrap().to_string(),
        "opened coverage output identity mismatch"
    );
    for replacement in [b"".to_vec(), b"different".to_vec(), vec![0; 10000]] {
        assert!(expected
            .verify_successful(observed.clone(), |r| Ok(Opened {
                file: r.file,
                reader: Cursor::new(replacement.clone())
            }))
            .is_err());
    }
    let mut bad = observed.clone();
    bad[0].sha256 = [99; 32];
    assert!(expected.verify_successful(bad, read).is_err());
    let mut bad = observed;
    bad[0].length -= 1;
    assert!(expected.verify_successful(bad, read).is_err());
    Ok(())
}

#[test]
fn actual_private_output_slots_reject_symlinks_hardlinks_and_unknown_files() -> Result<()> {
    use std::os::unix::fs::{symlink, DirBuilderExt, OpenOptionsExt};
    struct Scratch(PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }
    let uuid = fs::read_to_string("/proc/sys/kernel/random/uuid")?;
    let root = PathBuf::from(std::env::var_os("HOME").unwrap())
        .join(format!(".watt-manifest-test-{}", uuid.trim()));
    fs::DirBuilder::new().mode(0o700).create(&root)?;
    let scratch = Scratch(root);
    let (cases, producers, mut observed) = fixtures();
    let expected = Expected::new(job(), &cases, producers.clone(), 4096)?;
    let bytes = b"same bytes can come from independent producers";
    let pin = pin_path(&scratch.0)?;
    assert_eq!(
        ProfileDirectory::for_worker(&scratch.0.join("%p"), &pin)
            .err()
            .unwrap()
            .to_string(),
        "invalid LLVM profile root"
    );
    let parent = pin_path(scratch.0.parent().unwrap())?;
    assert_eq!(
        ProfileDirectory::for_worker(&scratch.0, &parent)
            .err()
            .unwrap()
            .to_string(),
        "profile directory differs from reservation"
    );
    let store = ProfileDirectory::for_worker(&scratch.0, &pin)?;
    assert_eq!(
        store
            .open_slot(producers[0].id, producers[0].format)
            .err()
            .unwrap()
            .kind(),
        io::ErrorKind::NotFound
    );
    let listing = |check: &dyn Fn() -> Result<()>| {
        store.capture(
            &expected,
            &producers[0],
            &[],
            observed[0].completion,
            vec![],
            check,
        )
    };
    let allowed = || Ok(());
    assert!(listing(&allowed).is_err());
    let first = scratch
        .0
        .join(slot_name(producers[0].id, producers[0].format));
    use std::io::Write;
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&first)?
        .write_all(bytes)?;
    assert!(ProfileDirectory::for_worker(&scratch.0, &pin).is_err());
    assert!(listing(&|| Err(invalid("cancelled"))).is_err());
    for length in [0, 4097] {
        fs::write(&first, vec![0; length])?;
        assert_eq!(
            listing(&allowed).unwrap_err().to_string(),
            "invalid coverage output size"
        );
    }
    fs::write(&first, bytes)?;
    let discovery = listing(&allowed)?;
    // Replace the name between pin and open without changing any bytes.
    let name = slot_name(producers[0].id, producers[0].format);
    let pinned = store.pin_slot(&name)?;
    let saved = scratch.0.join("original");
    fs::rename(&first, &saved)?;
    fs::copy(&saved, &first)?;
    assert_eq!(
        store
            .open_pinned_slot(&name, pinned)
            .err()
            .unwrap()
            .to_string(),
        "coverage output changed while opening"
    );
    fs::rename(saved, &first)?;
    assert_eq!(store.open_record(&discovery)?.file, discovery.file);
    assert_eq!(
        hash_bytes(&mut Cursor::new(bytes), u64::MAX)
            .unwrap_err()
            .to_string(),
        "coverage output size overflow"
    );
    let mut stale = discovery.clone();
    stale.length += 1;
    assert_eq!(
        store.open_record(&stale).err().unwrap().to_string(),
        "coverage output identity or size changed"
    );
    assert_eq!(discovery.sha256, observed[0].sha256);
    // Capture the second real output at the exact remaining allowance.
    // Replaying the same prior receipt under a shorter grant must not wrap.
    let second = scratch
        .0
        .join(slot_name(producers[1].id, producers[1].format));
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&second)?
        .write_all(bytes)?;
    let capture_next = |limit| {
        let plan = Expected::new(job(), &cases, producers.clone(), limit)?;
        store.capture(
            &plan,
            &producers[1],
            std::slice::from_ref(&discovery),
            observed[1].completion,
            observed[1].results.clone(),
            &allowed,
        )
    };
    let total = discovery.length + bytes.len() as u64;
    let executed = capture_next(total)?;
    assert_eq!(executed.sha256, observed[1].sha256);
    assert_eq!(executed.length, bytes.len() as u64);
    assert_eq!(
        capture_next(total - 1).unwrap_err().to_string(),
        "invalid coverage output size"
    );
    assert_eq!(
        capture_next(discovery.length - 1).unwrap_err().to_string(),
        "coverage byte budget exceeded"
    );
    fs::remove_file(second)?;
    fs::remove_file(first)?;
    for record in &mut observed {
        let path = scratch.0.join(slot_name(record.producer, record.format));
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?
            .write_all(bytes)?;
        record.file = file_id(&fs::metadata(path)?);
    }
    // A later child cannot supply a discovery record or replace earlier
    // profile bytes, even if the filename and file length are unchanged.
    assert!(store
        .capture(
            &expected,
            &producers[0],
            &[],
            observed[0].completion,
            vec![],
            &allowed
        )
        .is_err());
    assert!(store
        .verify_monitored(&expected, observed.clone(), &|| Err(invalid("cancelled")))
        .is_err());
    assert!(store.verify_successful(&expected, observed.clone()).is_ok());
    fs::write(scratch.0.join("unexpected"), b"extra")?;
    assert!(store
        .verify_successful(&expected, observed.clone())
        .is_err());
    fs::remove_file(scratch.0.join("unexpected"))?;
    let first = scratch
        .0
        .join(slot_name(observed[0].producer, observed[0].format));
    let rest = scratch
        .0
        .join(slot_name(observed[1].producer, observed[1].format));
    fs::write(&first, vec![b'X'; bytes.len()])?;
    assert!(store
        .verify_successful(&expected, observed.clone())
        .is_err());
    fs::remove_file(&first)?;
    assert!(store
        .verify_successful(&expected, observed.clone())
        .is_err());
    symlink(&rest, &first)?;
    assert!(store
        .verify_successful(&expected, observed.clone())
        .is_err());
    fs::remove_file(&first)?;
    fs::hard_link(&rest, &first)?;
    assert!(store
        .verify_successful(&expected, observed.clone())
        .is_err());
    fs::remove_file(&first)?;
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&first)?
        .write_all(bytes)?;
    observed[0].file = file_id(&fs::metadata(&first)?);
    assert!(store.verify_successful(&expected, observed).is_ok());
    Ok(())
}

#[test]
fn invalid_target_and_job_names_are_not_paths() {
    let (cases, producers, _) = fixtures();
    for name in [
        "../escape",
        "/absolute",
        "foo/../escape",
        "a//b",
        "a\\b",
        ".hidden",
    ] {
        let mut bad = cases.clone();
        bad[0].target = name.into();
        assert!(Expected::new(job(), &bad, producers.clone(), 4096).is_err());
        let mut bad = job();
        bad.job = name.into();
        assert!(Expected::new(bad, &cases, producers.clone(), 4096).is_err());
    }
    let mut bad = cases.clone();
    bad[0].name = "bad\0name".into();
    assert!(Expected::new(job(), &bad, producers, 4096).is_err());
}

#[test]
fn final_pass_and_raw_output_cannot_hide_a_later_failed_or_unknown_exit() -> Result<()> {
    let (cases, producers, observed) = fixtures();
    let expected = Expected::new(job(), &cases, producers.clone(), 4096)?;
    for completion in [
        Completion::Exited {
            code: 1,
            reaped: true,
            output_closed: true,
        },
        Completion::Exited {
            code: 0,
            reaped: false,
            output_closed: true,
        },
        Completion::Exited {
            code: 0,
            reaped: true,
            output_closed: false,
        },
        Completion::Signalled,
        Completion::Unconfirmed,
    ] {
        let mut bad = observed.clone();
        bad[1].completion = completion;
        check_open_boundary(&expected, bad, false);
    }
    let mut bad = producers.clone();
    bad[1].expected_exit = 1;
    bad[3].expected_exit = 1;
    assert!(Expected::new(job(), &cases, bad, 4096).is_err());
    // A distinct, explicitly expected negative support command may yield
    // real fresh coverage after exact normal exit, but owns no test PASS.
    let mut support = producers;
    support[3].process = [88; 32];
    support[3].expected_exit = 2;
    let expected = Expected::new(job(), &cases, support, 4096)?;
    let mut negative = observed;
    negative[3].process = [88; 32];
    assert!(expected.verify_successful(negative.clone(), read).is_err());
    negative[3].completion = Completion::Exited {
        code: 2,
        reaped: true,
        output_closed: true,
    };
    assert!(expected.verify_successful(negative, read).is_ok());
    Ok(())
}
