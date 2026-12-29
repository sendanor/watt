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

#[test]
fn engines_support_external_values_without_typed_calls_gc_or_relaxed_simd() -> Result<()> {
    use wasmtime::{ExternRef, Instance, Rooted};
    type External = Option<Rooted<ExternRef>>;

    let pure = engine(false)?;
    let bytes = wat::parse_str(include_str!("../references/extern.wat"))?;
    let denied = include_str!("../references/disabled.txt")
        .lines()
        .map(wat::parse_str)
        .collect::<Result<Vec<_>, _>>()?;
    // Check each Wasmtime configuration directly, before the C0 validator
    // can mask a missing runtime feature restriction.
    for lane in [&pure, &engine(true)?, &bundled_engine()?, &test_engine()?] {
        Module::validate(lane, &bytes)?;
        for binary in &denied {
            assert!(Module::validate(lane, binary).is_err());
        }
    }

    // Only the test embedding supplies an object. Both tables, the global
    // and the return value must preserve its identity within one store.
    let mut store = crate::host::store(&pure)?;
    let instance = Instance::new(&mut store, &load(&pure, &bytes)?, &[])?;
    let pick = instance.get_typed_func::<(External, i32), External>(&mut store, "pick")?;
    let value = ExternRef::new(&mut store, "opaque")?;
    assert!(pick.call(&mut store, (Some(value), 0))?.is_none());
    let observed = pick.call(&mut store, (Some(value), 1))?.unwrap();
    assert!(Rooted::ref_eq(&store, &value, &observed)?);
    Ok(())
}

#[cfg(all(feature = "test-jit-cache", target_os = "linux", debug_assertions))]
#[test]
fn image_engine_slots_respect_the_grant_before_and_after_reuse() -> Result<()> {
    // Run once without opt-in and separately inside the private experiment.
    // These are host-engine identities. No code or test verdict is cached here.
    let requested = std::env::var_os("WATT_TEST_JIT_CACHE_DIR").is_some()
        || std::env::var_os("WATT_TEST_JIT_CACHE_TOKEN").is_some();
    let mut images = Vec::new();
    for (bundled, ordinary) in [(false, engine(true)?), (true, bundled_engine()?)] {
        let check_granted = || -> Result<()> {
            if requested {
                let Err(error) = image_engine(bundled, false) else {
                    panic!("accepted a granted image with the optional cache");
                };
                assert_eq!(
                    error.to_string(),
                    "test JIT cache experiment cannot combine with host grants"
                );
            } else {
                assert!(Engine::same(&ordinary, &image_engine(bundled, false)?));
            }
            Ok(())
        };
        check_granted()?;
        let image = image_engine(bundled, true)?;
        assert_eq!(Engine::same(&image, &ordinary), !requested);
        assert!(Engine::same(&image, &image_engine(bundled, true)?));
        check_granted()?;
        assert!(!Engine::same(&image, &engine(false)?));
        assert!(!Engine::same(&image, &test_engine()?));
        images.push(image);
    }
    assert!(!Engine::same(&images[0], &images[1]));
    Ok(())
}
