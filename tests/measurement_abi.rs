// Independent preparation for WATT-033/WATT-034. This exercises the internal
// numeric model without linking it into or altering the legacy measuring CLI.
#[path = "../src/measure/abi.rs"]
mod abi;

use abi::*;
use anyhow::Result;
use wasmparser::{FuncType, RefType, ValType};

#[test]
fn resolves_actual_signature_and_preserves_shape() -> Result<()> {
    let raw = FuncType::new([ValType::I32, ValType::I32], [ValType::I64]);
    let sig = Signature::from_wasm(&raw, false)?;
    assert_eq!(sig.params(), &[NumericType::I32, NumericType::I32]);
    assert_eq!(sig.results(), &[NumericType::I64]);
    assert_ne!(
        sig,
        Signature::from_wasm(&FuncType::new([ValType::I64], [ValType::I64]), false)?
    );
    let inputs = parse_values(sig.params(), &["-1", "0xffffffff"])?;
    assert_eq!(inputs, [Value::I32(u32::MAX), Value::I32(u32::MAX)]);
    assert_eq!(
        parse_values(sig.results(), &["0x1_0000_0000"])?,
        [Value::I64(1 << 32)]
    );
    Ok(())
}

#[test]
fn zero_and_multi_value_signatures_and_large_arity() -> Result<()> {
    let empty = Signature::from_wasm(&FuncType::new([], []), false)?;
    assert!(parse_values(empty.params(), &[])?.is_empty());
    assert_eq!(packed_size(empty.results(), usize::MAX, 0)?, 0);
    encode_values(empty.params(), &[], &mut [])?;
    decode_values(empty.results(), &[], &mut [])?;
    let many = Signature::from_wasm(
        &FuncType::new(
            vec![ValType::I32; 257],
            [ValType::F64, ValType::I64, ValType::F32],
        ),
        false,
    )?;
    assert_eq!(many.params().len(), 257);
    assert_eq!(packed_size(many.params(), 3, 3084)?, 3084);
    assert!(packed_size(many.params(), 3, 3083).is_err());
    assert_eq!(
        many.results(),
        &[NumericType::F64, NumericType::I64, NumericType::F32]
    );
    Ok(())
}

#[test]
fn feature_gate_and_references_are_rejected_in_both_positions() -> Result<()> {
    let vector = FuncType::new([ValType::V128], [ValType::I32]);
    let vector_result = FuncType::new([], [ValType::V128]);
    assert!(Signature::from_wasm(&vector, false).is_err());
    assert!(Signature::from_wasm(&vector_result, false).is_err());
    assert_eq!(
        Signature::from_wasm(&vector, true)?.params(),
        &[NumericType::V128]
    );
    assert_eq!(
        Signature::from_wasm(&vector_result, true)?.results(),
        &[NumericType::V128]
    );
    for r in [RefType::FUNCREF, RefType::EXTERNREF] {
        assert!(Signature::from_wasm(&FuncType::new([ValType::Ref(r)], []), true).is_err());
        assert!(Signature::from_wasm(&FuncType::new([], [ValType::Ref(r)]), true).is_err());
    }
    Ok(())
}

#[test]
fn scalar_literals_use_wat_bit_patterns_without_coercions() -> Result<()> {
    use NumericType::*;
    assert_eq!(I32.literal("-2147483648")?, Value::I32(0x80000000));
    assert_eq!(I32.literal("4294967295")?, Value::I32(u32::MAX));
    assert_eq!(I64.literal("-9223372036854775808")?, Value::I64(1 << 63));
    assert_eq!(I64.literal("18446744073709551615")?, Value::I64(u64::MAX));
    assert_eq!(F32.literal("-0x0p+0")?, Value::F32(1 << 31));
    assert_eq!(F64.literal("-0.0")?, Value::F64(1 << 63));
    assert_eq!(F32.literal("nan:0x400001")?, Value::F32(0x7fc00001));
    assert_eq!(
        F64.literal("-nan:0x8000000000001")?,
        Value::F64(0xfff8000000000001)
    );
    assert_eq!(
        F64.literal("0x1.0000000000001p+0")?,
        Value::F64(0x3ff0000000000001)
    );
    for (ty, bad) in [
        (I32, "4294967296"),
        (I32, "-2147483649"),
        (I64, "18446744073709551616"),
        (I64, "-9223372036854775809"),
        (I32, "1.0"),
        (I32, "1 2"),
        (F32, "nan:0x0"),
        (F64, "(f64.const 1)"),
        (F32, "not-a-value"),
    ] {
        assert!(ty.literal(bad).is_err(), "accepted {ty:?} {bad}");
    }
    Ok(())
}

#[test]
fn vector_immediates_preserve_all_lanes() -> Result<()> {
    use NumericType::V128;
    let byte_order = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
    for text in [
        "i8x16 0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15",
        "i16x8 0x0100 0x0302 0x0504 0x0706 0x0908 0x0b0a 0x0d0c 0x0f0e",
        "i32x4 0x03020100 0x07060504 0x0b0a0908 0x0f0e0d0c",
        "i64x2 0x0706050403020100 0x0f0e0d0c0b0a0908",
    ] {
        assert_eq!(V128.literal(text)?, Value::V128(byte_order));
    }
    assert_eq!(
        V128.literal("f64x2 -0.0 nan:0x8000000000001")?,
        Value::V128([0, 0, 0, 0, 0, 0, 0, 128, 1, 0, 0, 0, 0, 0, 248, 127])
    );
    assert_eq!(
        V128.literal("f32x4 -0.0 inf -inf nan:0x400001")?,
        Value::V128([0, 0, 0, 128, 0, 0, 128, 127, 0, 0, 128, 255, 1, 0, 192, 127])
    );
    for bad in [
        "i32x4 1 2 3",
        "i64x2 1 2 3",
        "i16x8 65536 0 0 0 0 0 0 0",
        "i8x16 256 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0",
        "i128x1 0",
    ] {
        assert!(V128.literal(bad).is_err(), "accepted {bad}");
    }
    Ok(())
}

#[test]
fn exact_packed_tuples_roundtrip_into_reusable_buffers() -> Result<()> {
    use NumericType::*;
    let types = [I32, I64, F32, F64, V128];
    let values = [
        Value::I32(0x12345678),
        Value::I64(0xfedcba9876543210),
        Value::F32(0x80000000),
        Value::F64(0x7ff8000000000001),
        Value::V128([0xff; 16]),
    ];
    let mut packed = vec![0; packed_size(&types, 1, 40)?];
    assert_eq!(packed.len(), 40);
    encode_values(&types, &values, &mut packed)?;
    assert_eq!(&packed[..4], &[0x78, 0x56, 0x34, 0x12]);
    assert_eq!(
        &packed[4..12],
        &[0x10, 0x32, 0x54, 0x76, 0x98, 0xba, 0xdc, 0xfe]
    );
    assert_eq!(&packed[12..16], &[0, 0, 0, 128]);
    assert_eq!(&packed[16..24], &[1, 0, 0, 0, 0, 0, 248, 127]);
    assert_eq!(&packed[24..], &[0xff; 16]);
    let mut decoded = zero_values(&types)?;
    let address = decoded.as_ptr();
    decode_values(&types, &packed, &mut decoded)?;
    assert_eq!(decoded, values);
    assert_eq!(address, decoded.as_ptr());
    packed[..4].fill(0);
    decode_values(&types, &packed, &mut decoded)?;
    assert_eq!(decoded[0], Value::I32(0));
    assert_eq!(decoded[1..], values[1..]);
    assert_ne!(Value::F64(0), Value::F64(1 << 63));
    assert_ne!(
        Value::F64(0x7ff8000000000001),
        Value::F64(0x7ff8000000000002)
    );
    Ok(())
}

#[test]
fn rejects_wrong_shape_without_partial_writes() -> Result<()> {
    use NumericType::*;
    let types = [I32, I64];
    let mut bytes = [0xaa; 12];
    assert!(parse_values(&types, &["1"]).is_err());
    assert!(parse_values(&types, &["1", "2", "3"]).is_err());
    assert!(parse_values(&types, &["1", "2.5"]).is_err());
    assert!(encode_values(&types, &[Value::I32(1), Value::F64(2)], &mut bytes).is_err());
    assert!(encode_values(&types, &[Value::I32(1)], &mut bytes).is_err());
    assert_eq!(bytes, [0xaa; 12]);
    let mut wrong_len = [0xbb; 11];
    assert!(encode_values(&types, &[Value::I32(1), Value::I64(2)], &mut wrong_len).is_err());
    assert_eq!(wrong_len, [0xbb; 11]);
    let mut values = [Value::I32(3), Value::F64(4)];
    assert!(decode_values(&types, &bytes, &mut values).is_err());
    assert_eq!(values, [Value::I32(3), Value::F64(4)]);
    let mut values = [Value::I32(3), Value::I64(4)];
    assert!(decode_values(&types, &bytes[..11], &mut values).is_err());
    assert_eq!(values, [Value::I32(3), Value::I64(4)]);
    Ok(())
}

#[test]
fn packed_series_rejects_overflow_and_enforces_caller_memory_grant() -> Result<()> {
    let types = [NumericType::V128, NumericType::I64];
    assert_eq!(packed_size(&types, 2, 48)?, 48);
    assert!(packed_size(&types, 2, 47).is_err());
    assert!(packed_size(&types, usize::MAX, usize::MAX).is_err());
    // A Rust allocation cannot have more than isize::MAX addressable bytes.
    assert!(packed_size(&[NumericType::I32], isize::MAX as usize / 4 + 1, usize::MAX).is_err());
    assert_eq!(packed_size(&types, 0, 0)?, 0);
    Ok(())
}
