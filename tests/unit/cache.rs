use super::*;

#[test]
fn reuse_code_only_for_identical_inputs_and_engine() -> Result<()> {
    let a = engine(false)?;
    let b = engine(true)?;
    assert!(!Engine::same(&a, &b));
    assert!(Engine::same(&a, &engine(false)?));
    let bytes = wat::parse_str("(module (func i32.const 1 drop))")?;
    let changed = wat::parse_str("(module (func i32.const 2 drop))")?;
    let original = load(&a, &bytes)?;
    assert_eq!(original.image_range(), load(&a, &bytes)?.image_range());
    assert_ne!(original.image_range(), load(&b, &bytes)?.image_range());
    assert_ne!(original.image_range(), load(&a, &changed)?.image_range());
    assert!(load(&a, b"invalid").is_err());
    Ok(())
}

#[test]
fn bounded_eviction_and_recency() -> Result<()> {
    let engine = engine(false)?;
    let module = Module::from_binary(&engine, &wat::parse_str("(module)")?)?;
    let mut cache = Cache::new();
    cache.insert(&[0], &module, 0);
    assert_eq!(cache.bytes, 0);
    for key in 0..MAX_MODULES as u8 {
        cache.insert(&[key], &module, MAX_BYTES);
    }
    assert!(cache.lookup(&engine, &[0]).is_some());
    cache.insert(&[99], &module, MAX_BYTES);
    assert!(cache.lookup(&engine, &[1]).is_none());
    assert!(cache.lookup(&engine, &[0]).is_some());
    cache.insert(&[100], &module, cache.bytes / MAX_MODULES);
    assert_eq!(cache.recent.len(), 1);
    Ok(())
}
