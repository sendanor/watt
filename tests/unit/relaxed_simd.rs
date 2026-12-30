use super::*;

const RELAXED: ExecutionProfile = ExecutionProfile::RelaxedSimd;
const DEFAULT: ExecutionProfile = ExecutionProfile::Deterministic;

// Reuse the reviewed independent WABT/V8 fixture sources. Both native sets
// execute through the same module selection used by run_with_profile.
struct Probe {
    store: Store<StoreLimits>,
    memory: wasmtime::Memory,
    call: wasmtime::TypedFunc<(), ()>,
}

impl Probe {
    fn new(source: &str, profile: ExecutionProfile) -> Result<Self> {
        let bytes = wat::parse_str(source)?;
        let (engine, module) = run_module(&bytes, profile)?;
        let mut store = store(&engine)?;
        let instance = Instance::new(&mut store, &module, &[])?;
        let memory = instance
            .get_memory(&mut store, "memory")
            .context("probe memory")?;
        let call = instance.get_typed_func::<(), ()>(&mut store, "probe")?;
        Ok(Self {
            store,
            memory,
            call,
        })
    }

    fn result(&mut self, input: [u8; 16]) -> Result<[u8; 16]> {
        self.memory.write(&mut self.store, 0, &input)?;
        self.memory.write(&mut self.store, 16, &[0xaa; 16])?;
        self.call.call(&mut self.store, ())?;
        let mut actual = [0; 32];
        self.memory.read(&self.store, 0, &mut actual)?;
        assert_eq!(&actual[..16], &input);
        Ok(actual[16..].try_into()?)
    }
}

#[test]
fn private_relaxed_simd_preserves_the_full_swizzle_result_set_and_default_gate() -> Result<()> {
    let source = include_str!("../relaxed-simd/swizzle.wat.txt");
    let bytes = wat::parse_str(source)?;
    crate::compiler::validate_for_build(&bytes)?;
    assert!(run_module(&bytes, DEFAULT).is_err());
    assert!(Module::validate(&engine()?, &bytes).is_err());
    let mut relaxed = Probe::new(source, RELAXED)?;
    let mut stable = Probe::new(
        &source.replace("i8x16.relaxed_swizzle", "i8x16.swizzle"),
        DEFAULT,
    )?;
    assert!(!Engine::same(relaxed.store.engine(), stable.store.engine()));
    for index in 0..=255u8 {
        let input = [index, 0, 15, 128, 255, 1, 7, 10, 9, 8, 2, 3, 4, 5, 6, 11];
        let exact = input.map(|i| if i < 16 { i + 1 } else { 0 });
        let masked = input.map(|i| if i < 128 { (i & 15) + 1 } else { 0 });
        assert_eq!(stable.result(input)?, exact);
        let got = relaxed.result(input)?;
        assert!(got == exact || got == masked, "index {index}: {got:?}");
    }
    // A previous opt-in must not alter subsequent ordinary validation.
    assert!(run_module(&bytes, DEFAULT).is_err());
    assert!(run(&bytes, "probe").is_err());
    Ok(())
}

#[test]
fn private_relaxed_simd_q15_rounding_and_operand_rejection() -> Result<()> {
    let source = include_str!("../relaxed-simd/q15.wat.txt");
    let mut relaxed = Probe::new(source, RELAXED)?;
    let mut stable = Probe::new(
        &source.replace("i16x8.relaxed_q15mulr_s", "i16x8.q15mulr_sat_s"),
        DEFAULT,
    )?;
    let signed = |lanes: [i16; 8]| {
        let mut bytes = [0; 16];
        for (pair, lane) in bytes.as_chunks_mut::<2>().0.iter_mut().zip(lanes) {
            pair.copy_from_slice(&lane.to_le_bytes());
        }
        bytes
    };
    let input = signed([-32768, 32767, 16384, 16384, 16384, 16384, 16384, -32768]);
    let exact = signed([32767, 32766, 8192, -8192, -16384, 1, 0, 0]);
    let wrapped = signed([-32768, 32766, 8192, -8192, -16384, 1, 0, 0]);
    assert_eq!(stable.result(input)?, exact);
    let got = relaxed.result(input)?;
    assert!(got == exact || got == wrapped, "{got:?}");
    for source in [source, include_str!("../relaxed-simd/swizzle.wat.txt")] {
        // The text assembler can encode the wrong operand; prove that both
        // independent binary validators reject it even with opt-in.
        let invalid = wat::parse_str(source.replace("v128.load", "i32.load"))?;
        assert!(crate::compiler::validate_for_build(&invalid).is_err());
        assert!(crate::compiler::validate_with_profile(&invalid, RELAXED).is_err());
        assert!(Module::validate(&Engine::new(&runtime_config_for(RELAXED))?, &invalid).is_err());
    }
    Ok(())
}

#[test]
fn private_relaxed_simd_scalar_entry_has_no_ambient_authority_or_module_cache() -> Result<()> {
    let bytes = wat::parse_str("(module (func (export \"main\") (result i32) v128.const i8x16 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 v128.const i8x16 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 i8x16.relaxed_swizzle i8x16.extract_lane_u 0))")?;
    let scalar = wat::parse_str("(module (func (export \"main\") (result i32) i32.const 42))")?;
    assert_eq!(run(&scalar, "main")?, 42);
    assert!(run(&bytes, "main").is_err());
    assert_eq!(run_with_profile(&bytes, "main", RELAXED)?, 1);
    let (first, _) = run_module(&bytes, RELAXED)?;
    let (second, _) = run_module(&bytes, RELAXED)?;
    assert!(!Engine::same(&first, &second));
    assert!(!Engine::same(&first, &engine()?));
    assert!(run(&bytes, "main").is_err());
    assert_eq!(run(&scalar, "main")?, 42);
    // Opting in to exactly this proposal does not enable others.
    for source in include_str!("../references/disabled.txt")
        .lines()
        .chain(include_str!("../typed-references/ordinary.txt").lines())
        .chain([
            "(module (memory i64 1))",
            "(module (memory 1 1 shared))",
            include_str!("../exceptions.wat.txt"),
        ])
    {
        if source.contains("relaxed") {
            continue;
        }
        let denied = wat::parse_str(source)?;
        assert!(run_module(&denied, RELAXED).is_err(), "{source}");
        assert!(Module::validate(&first, &denied).is_err(), "{source}");
    }
    Ok(())
}
