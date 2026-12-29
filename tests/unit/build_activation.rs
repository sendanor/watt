use super::super::tests::fixture;
use super::*;
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;

fn settings_json(root: &Path) -> Value {
    json!({
        "action": "initialize",
        "journal": root.join("journal"),
        "journal_bytes": 131072,
        "products": root.join("products"),
        "systemctl": {"path": root.join("ctl"), "sha256": "a".repeat(64)},
        "systemd_run": {"path": root.join("run"), "sha256": "b".repeat(64)},
        "cpu_percent": 50,
        "control_ms": 6000,
        "stop_ms": 1500,
        "trust": "cooperative-user-manager"
    })
}

#[test]
fn durable_config_requires_explicit_build_or_read_only_restart() -> Result<()> {
    let (root, mut input) = fixture()?;
    let path = root.0.join("service.json");
    File::create(&path)?.set_permissions(fs::Permissions::from_mode(0o600))?;
    let parse = |value: &Value| -> Result<Config> {
        fs::write(&path, serde_json::to_vec(value)?)?;
        config(&path)
    };
    assert!(parse(&input)?.durable.is_none());
    let settings = settings_json(&root.0);
    for invalid in [Value::Null, json!([settings]), json!({})] {
        input["durable"] = invalid;
        assert!(parse(&input).is_err());
    }
    input["durable"] = settings;
    let validate = |value: &Value| -> Result<journal::Binding> {
        let config = parse(value)?;
        let durable = config.durable.as_ref().unwrap();
        durable.limits(&config)?;
        durable.binding()
    };
    assert!(validate(&input).is_err());
    input["immutable_source"] = json!(true);
    input["grants"]["cancel"] = json!(true);
    let initialization = validate(&input)?;
    for (field, invalid) in [
        ("/durable/action", json!("auto")),
        ("/durable/trust", json!("inherited")),
        ("/durable/cpu_percent", json!(101)),
        ("/durable/stop_ms", json!(0)),
        ("/durable/control_ms", json!(20001)),
        ("/limits/time_ms", json!(5999)),
        ("/grants/pull", json!(true)),
        ("/grants/test", json!(true)),
        ("/grants/read", json!(false)),
        ("/grants/cancel", json!(false)),
        ("/durable/systemctl", json!(["ctl", "a".repeat(64)])),
    ] {
        let mut bad = input.clone();
        *bad.pointer_mut(field).unwrap() = invalid;
        assert!(validate(&bad).is_err(), "{field}");
    }
    let mut longer = input.clone();
    longer["limits"]["time_ms"] = json!(120000);
    let config = parse(&longer)?;
    assert_eq!(
        config.durable.as_ref().unwrap().limits(&config)?.runtime,
        Duration::from_secs(120)
    );
    input["grants"]["build"] = json!(false);
    input["grants"]["cancel"] = json!(false);
    assert!(validate(&input).is_err());
    input["durable"]["action"] = json!("open");
    assert_eq!(validate(&input)?, initialization);
    input["durable"]["systemctl"]["sha256"] = json!("c".repeat(64));
    assert_ne!(validate(&input)?, initialization);
    input["durable"]["gate"] = json!("another-program");
    assert!(validate(&input).is_err());
    Ok(())
}

#[test]
fn durable_authority_requires_the_original_private_configuration() -> Result<()> {
    let (root, mut input) = fixture()?;
    input["durable"] = settings_json(&root.0);
    let bytes = serde_json::to_vec(&input)?;
    let path = root.0.join("service.json");
    fs::write(&path, &bytes)?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
    let (authority, config) = Authority::open(&path)?;
    authority.check()?;
    let replacement = root.0.join("new.json");
    fs::write(&replacement, &bytes)?;
    fs::set_permissions(&replacement, fs::Permissions::from_mode(0o600))?;
    fs::rename(replacement, &path)?;
    assert!(authority.check().is_err());
    let durable = config.durable.as_ref().unwrap();
    assert_eq!(hash(&durable.systemctl.sha256)?, [0xaa; 32]);
    assert!(hash(&"A".repeat(64)).is_err());
    assert!(hash("1234").is_err());
    assert!(disjoint(&durable.journal, &durable.journal.join("products")).is_err());
    Ok(())
}

#[test]
fn durable_eof_never_confirms_an_unsettled_worker() -> Result<()> {
    let cancelled = AtomicBool::new(true);
    let unresolved = || Err(anyhow::anyhow!("no retirement proof"));
    let contended = || Err(io::Error::from(io::ErrorKind::WouldBlock).into());
    for serving in [false, true] {
        assert!(continue_serving(serving, false, &cancelled, unresolved()).is_err());
        assert!(continue_serving(serving, false, &cancelled, contended()).is_err());
        assert_eq!(
            continue_serving(serving, false, &cancelled, Ok(true))?,
            serving
        );
        assert_eq!(
            continue_serving(serving, true, &cancelled, unresolved())?,
            serving
        );
    }
    cancelled.store(false, Ordering::Release);
    assert!(continue_serving(true, true, &cancelled, unresolved()).is_err());
    assert!(continue_serving(true, true, &cancelled, contended())?);
    Ok(())
}
