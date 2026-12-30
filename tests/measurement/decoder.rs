//! Decoder-only checks. Neither the input nor either rewritten copy runs.
use anyhow::Result;
use wasmparser::{Operator, Parser, Payload, Validator, WasmFeatures};
use wasmtime::{Instance, Store};

// An unreachable stack lets each operation stand alone. The instructions
// are in subopcode order, with ref.eq and a sentinel following the last one.
const GC: &str = r#"(module
  (rec
    (type $node (sub (struct (field (mut i8)) (field (ref null $list)))))
    (type $list (array (mut (ref null $node)))))
  (type $child (sub final $node (struct (field (mut i8)) (field (ref null $list)))))
  (type $bytes (array (mut i8)))
  (type $box (struct (field i32)))
  (global (ref $node) (struct.new_default $node))
  (data $d "x")
  (elem $e (ref null $node) (ref.null $node))
  (func
    unreachable struct.new $node
    unreachable struct.new_default $child
    unreachable struct.get $box 0
    unreachable struct.get_s $node 0
    unreachable struct.get_u $node 0
    unreachable struct.set $node 0
    unreachable array.new $bytes
    unreachable array.new_default $list
    unreachable array.new_fixed $list 2
    unreachable array.new_data $bytes $d
    unreachable array.new_elem $list $e
    unreachable array.get $list
    unreachable array.get_s $bytes
    unreachable array.get_u $bytes
    unreachable array.set $list
    unreachable array.len
    unreachable array.fill $list
    unreachable array.copy $list $list
    unreachable array.init_data $bytes $d
    unreachable array.init_elem $list $e
    unreachable ref.test (ref $node)
    unreachable ref.test (ref null i31)
    unreachable ref.cast (ref $node)
    unreachable ref.cast (ref null eq)
    unreachable
    block (result (ref null $node))
      ref.null any br_on_cast 0 (ref null any) (ref null $node) unreachable
    end
    block (result (ref null any))
      ref.null any br_on_cast_fail 0 (ref null any) (ref $node) unreachable
    end
    unreachable any.convert_extern
    unreachable extern.convert_any
    unreachable ref.i31
    unreachable i31.get_s
    unreachable i31.get_u
    unreachable ref.eq nop drop))"#;

const RELAXED: &str = r#"(module (func
  unreachable i8x16.relaxed_swizzle nop
  unreachable i32x4.relaxed_trunc_f32x4_s nop
  unreachable i32x4.relaxed_trunc_f32x4_u nop
  unreachable i32x4.relaxed_trunc_f64x2_s_zero nop
  unreachable i32x4.relaxed_trunc_f64x2_u_zero nop
  unreachable f32x4.relaxed_madd nop
  unreachable f32x4.relaxed_nmadd nop
  unreachable f64x2.relaxed_madd nop
  unreachable f64x2.relaxed_nmadd nop
  unreachable i8x16.relaxed_laneselect nop
  unreachable i16x8.relaxed_laneselect nop
  unreachable i32x4.relaxed_laneselect nop
  unreachable i64x2.relaxed_laneselect nop
  unreachable f32x4.relaxed_min nop
  unreachable f32x4.relaxed_max nop
  unreachable f64x2.relaxed_min nop
  unreachable f64x2.relaxed_max nop
  unreachable i16x8.relaxed_q15mulr_s nop
  unreachable i16x8.relaxed_dot_i8x16_i7x16_s nop
  unreachable i32x4.relaxed_dot_i8x16_i7x16_add_s nop
  drop))"#;

const WIDE: &str = r#"(module
  (type $sig (func))
  (table $narrow 0 funcref)
  (table $wide (export "wide") i64 2 4294967296 funcref (ref.func $f))
  (elem (table $wide) (i64.const 1) func $f)
  (func $f (type $sig)
    i64.const 1 call_indirect $wide (type $sig)
    table.size $wide drop
    ref.null func i64.const 0 table.grow $wide drop
    i64.const 0 i32.const 0 i32.const 0 table.copy $wide $narrow
    i64.const 0 ref.null func i64.const 1 table.fill $wide))"#;

// Keep the original offsets and raw proposal instructions. Injected hit
// updates and tick calls use only scalar operations.
fn sites(bytes: &[u8]) -> Result<(Vec<usize>, Vec<&[u8]>)> {
    let mut offsets = vec![];
    let mut proposal = vec![];
    for payload in Parser::new(0).parse_all(bytes) {
        if let Payload::CodeSectionEntry(body) = payload? {
            let mut reader = body.get_operators_reader()?;
            while !reader.eof() {
                let at = reader.original_position();
                if !matches!(reader.read()?, Operator::End | Operator::Else) {
                    offsets.push(at);
                }
                if matches!(bytes[at], 0xfb..=0xfd | 0xd3 | 0x11) {
                    proposal.push(&bytes[at..reader.original_position()]);
                }
            }
        }
    }
    Ok((offsets, proposal))
}

// A valid trace could still initialize a funcref table with the tick
// import. Verify both original references to function zero shifted.
fn check_wide(bytes: &[u8], target: u32) -> Result<()> {
    use wasmparser::{ElementItems, TableInit};
    let mut references = vec![];
    for payload in Parser::new(0).parse_all(bytes) {
        match payload? {
            Payload::TableSection(tables) => {
                let mut tables = tables.into_iter();
                assert!(!tables.next().unwrap()?.ty.table64);
                let wide = tables.next().unwrap()?;
                assert!(wide.ty.table64);
                assert_eq!((wide.ty.initial, wide.ty.maximum), (2, Some(1 << 32)));
                let TableInit::Expr(init) = wide.init else {
                    anyhow::bail!("missing table initializer");
                };
                let Operator::RefFunc { function_index } = init.get_operators_reader().read()?
                else {
                    anyhow::bail!("missing ref.func");
                };
                references.push(function_index);
            }
            Payload::ElementSection(elements) => {
                for segment in elements {
                    let ElementItems::Functions(indices) = segment?.items else {
                        anyhow::bail!("missing element functions");
                    };
                    for index in indices {
                        references.push(index?);
                    }
                }
            }
            _ => {}
        }
    }
    assert_eq!(references, [target, target]);
    Ok(())
}

// Each marker occurs once. Mutate its last byte without moving any
// section or body boundary, so an unrelated length error cannot help.
fn corrupt(bytes: &[u8], marker: &[u8], value: u8) -> Vec<u8> {
    let mut positions = bytes
        .windows(marker.len())
        .enumerate()
        .filter(|(_, s)| *s == marker);
    let at = positions.next().unwrap().0;
    assert!(positions.next().is_none());
    let mut bad = bytes.to_vec();
    bad[at + marker.len() - 1] = value;
    bad
}

pub(super) fn check(store: &mut Store<()>, driver: &Instance) -> Result<()> {
    let features = WasmFeatures::WASM2
        | WasmFeatures::FUNCTION_REFERENCES
        | WasmFeatures::GC
        | WasmFeatures::RELAXED_SIMD
        | WasmFeatures::MEMORY64;
    let memory = driver.get_memory(&mut *store, "memory").unwrap();
    let gc = wat::parse_str(GC)?;
    let relaxed = wat::parse_str(RELAXED)?;
    let wide = wat::parse_str(WIDE)?;
    for mode in ["instrument", "trace"] {
        let rewrite = driver.get_typed_func::<u32, u32>(&mut *store, mode)?;
        for bad in [
            corrupt(&gc, &[0xfb, 0x1e], 31),
            corrupt(&gc, &[0xfb, 0x18, 3], 4),
            corrupt(&gc, &[0xfb, 0x15, 0x6c], 0x65),
            corrupt(&relaxed, &[0xfd, 0x93], 0x94),
            corrupt(&wide, &[0x40, 0, 0x70, 5], 1),
            corrupt(&wide, &[0x40, 0, 0x70, 5], 13),
            corrupt(&wide, &[0x40, 0], 1),
            corrupt(&wide, &[0x80, 0x80, 0x80, 0x80, 16], 0),
        ] {
            assert!(Validator::new_with_features(features)
                .validate_all(&bad)
                .is_err());
            memory.write(&mut *store, 0, &bad)?;
            assert!(rewrite.call(&mut *store, bad.len() as u32).is_err());
            let data = memory.data(&*store);
            assert_eq!(&data[..bad.len()], bad);
            assert_eq!(&data[4_001_200..4_001_204], &[0; 4]);
        }
        // Reuse the same instance after the failures. The rec group has
        // two members, so tick must refer to type 6, not group count 5.
        for (input, total, instructions, globals) in
            [(&gc, 71, 32, 1), (&relaxed, 61, 20, 0), (&wide, 16, 5, 0)]
        {
            Validator::new_with_features(features).validate_all(input)?;
            let (offsets, expected) = sites(input)?;
            assert_eq!((offsets.len(), expected.len()), (total, instructions));
            memory.write(&mut *store, 0, input)?;
            let n = rewrite.call(&mut *store, input.len() as u32)? as usize;
            let data = memory.data(&*store);
            assert_eq!(&data[..input.len()], input);
            let copy = &data[2_097_152..2_097_152 + n];
            Validator::new_with_features(features).validate_all(copy)?;
            assert_eq!(sites(copy)?.1, expected);
            if input == &wide {
                check_wide(copy, u32::from(mode == "trace"))?;
            }
            let word = |at| u32::from_le_bytes(data[at..at + 4].try_into().unwrap()) as usize;
            assert_eq!((word(4_001_200), word(4_001_208)), (total, total));
            for (index, offset) in offsets.into_iter().enumerate() {
                let slot = 1_048_576 + 16 * index;
                assert_eq!(
                    [word(slot), word(slot + 4), word(slot + 8), word(slot + 12)],
                    [0, offset, globals + index, 0]
                );
            }
        }
    }
    Ok(())
}
