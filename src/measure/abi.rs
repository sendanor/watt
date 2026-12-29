//! Internal numeric values shared by benchmark and profile drivers.
//!
//! Only type names and signatures are serialized directly. The existing
//! scalar measurement ABI remains unchanged. A signature supplies the types
//! and ordering for a packed tuple of little-endian numeric bit patterns;
//! no reference or ambient host object can enter this representation.
use anyhow::{bail, ensure, Result};
use wasmparser::{FuncType, ValType};
use wast::parser::{parse, ParseBuffer};

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum NumericType {
    I32,
    I64,
    F32,
    F64,
    V128,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Value {
    I32(u32),
    I64(u64),
    F32(u32),
    F64(u64),
    V128([u8; 16]),
}

impl NumericType {
    fn from_wasm(ty: &ValType, fixed_simd: bool) -> Result<Self> {
        Ok(match ty {
            ValType::I32 => Self::I32,
            ValType::I64 => Self::I64,
            ValType::F32 => Self::F32,
            ValType::F64 => Self::F64,
            ValType::V128 if fixed_simd => Self::V128,
            ValType::V128 => bail!("measurement requires enabled fixed-width SIMD"),
            _ => bail!("unsupported measurement value type {ty}"),
        })
    }

    pub(crate) fn width(self) -> usize {
        match self {
            Self::I32 | Self::F32 => 4,
            Self::I64 | Self::F64 => 8,
            Self::V128 => 16,
        }
    }

    // Parse the immediate of a WAT numeric constant, not an instruction or
    // expression. The caller has already resolved the corresponding type.
    // SIMD is representation-only here; no guest code is invoked.
    pub(crate) fn literal(self, text: &str) -> Result<Value> {
        let buf = ParseBuffer::new(text)?;
        Ok(match self {
            Self::I32 => Value::I32(parse::<i32>(&buf)? as u32),
            Self::I64 => Value::I64(parse::<i64>(&buf)? as u64),
            Self::F32 => Value::F32(parse::<wast::token::F32>(&buf)?.bits),
            Self::F64 => Value::F64(parse::<wast::token::F64>(&buf)?.bits),
            Self::V128 => Value::V128(parse::<wast::core::V128Const>(&buf)?.to_le_bytes()),
        })
    }

    fn zero(self) -> Value {
        match self {
            Self::I32 => Value::I32(0),
            Self::I64 => Value::I64(0),
            Self::F32 => Value::F32(0),
            Self::F64 => Value::F64(0),
            Self::V128 => Value::V128([0; 16]),
        }
    }

    fn decode(self, bytes: &[u8]) -> Value {
        // The tuple reader checked the total length and takes exactly width()
        // bytes for each entry, so these array conversions cannot fail.
        match self {
            Self::I32 => Value::I32(u32::from_le_bytes(bytes.try_into().unwrap())),
            Self::I64 => Value::I64(u64::from_le_bytes(bytes.try_into().unwrap())),
            Self::F32 => Value::F32(u32::from_le_bytes(bytes.try_into().unwrap())),
            Self::F64 => Value::F64(u64::from_le_bytes(bytes.try_into().unwrap())),
            Self::V128 => Value::V128(bytes.try_into().unwrap()),
        }
    }
}

impl Value {
    pub(crate) fn ty(self) -> NumericType {
        match self {
            Self::I32(_) => NumericType::I32,
            Self::I64(_) => NumericType::I64,
            Self::F32(_) => NumericType::F32,
            Self::F64(_) => NumericType::F64,
            Self::V128(_) => NumericType::V128,
        }
    }

    fn encode(self, bytes: &mut [u8]) {
        match self {
            Self::I32(value) | Self::F32(value) => bytes.copy_from_slice(&value.to_le_bytes()),
            Self::I64(value) | Self::F64(value) => bytes.copy_from_slice(&value.to_le_bytes()),
            Self::V128(value) => bytes.copy_from_slice(&value),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Signature {
    params: Vec<NumericType>,
    results: Vec<NumericType>,
}

impl Signature {
    // Resolve from the actual Wasm export type before instantiating or timing
    // a workload. The caller supplies its explicitly enabled feature profile.
    pub(crate) fn from_wasm(signature: &FuncType, fixed_simd: bool) -> Result<Self> {
        let types = |values: &[ValType]| -> Result<Vec<NumericType>> {
            let mut types = Vec::new();
            types.try_reserve_exact(values.len())?;
            for ty in values {
                types.push(NumericType::from_wasm(ty, fixed_simd)?);
            }
            Ok(types)
        };
        Ok(Self {
            params: types(signature.params())?,
            results: types(signature.results())?,
        })
    }

    pub(crate) fn params(&self) -> &[NumericType] {
        &self.params
    }

    pub(crate) fn results(&self) -> &[NumericType] {
        &self.results
    }
}

// Keep the checked offset arithmetic independent of slice length. Its
// upper boundary can be exercised without allocating an enormous signature.
pub(super) fn tuple_end(offset: usize, ty: &NumericType) -> Result<usize> {
    offset
        .checked_add(ty.width())
        .ok_or_else(|| anyhow::anyhow!("measurement tuple size overflow"))
}

// Derive the packed tuple length from the signature, including zero and
// multiple values. Never cap arity independently of the actual work grant.
// A driver passes its own memory allowance before reserving an input series.
pub(crate) fn packed_size(types: &[NumericType], tuples: usize, budget: usize) -> Result<usize> {
    let width = types.iter().try_fold(0usize, tuple_end)?;
    let size = width
        .checked_mul(tuples)
        .ok_or_else(|| anyhow::anyhow!("measurement series size overflow"))?;
    ensure!(
        size <= budget && size <= isize::MAX as usize,
        "measurement series exceeds memory allowance"
    );
    Ok(size)
}

pub(crate) fn validate_values(types: &[NumericType], values: &[Value]) -> Result<()> {
    ensure!(
        types.len() == values.len(),
        "expected {} measurement values, got {}",
        types.len(),
        values.len()
    );
    for (index, (&ty, &value)) in types.iter().zip(values).enumerate() {
        ensure!(
            value.ty() == ty,
            "measurement value {}: expected {:?}, got {:?}",
            index + 1,
            ty,
            value.ty()
        );
    }
    Ok(())
}

pub(crate) fn parse_values(types: &[NumericType], literals: &[&str]) -> Result<Vec<Value>> {
    ensure!(
        types.len() == literals.len(),
        "expected {} measurement values, got {}",
        types.len(),
        literals.len()
    );
    let mut values = Vec::new();
    values.try_reserve_exact(types.len())?;
    for (&ty, literal) in types.iter().zip(literals) {
        values.push(ty.literal(literal)?);
    }
    Ok(values)
}

// Allocate a reusable value buffer before entering a timed loop.
pub(crate) fn zero_values(types: &[NumericType]) -> Result<Vec<Value>> {
    let mut values = Vec::new();
    values.try_reserve_exact(types.len())?;
    values.extend(types.iter().map(|ty| ty.zero()));
    Ok(values)
}

// Neither conversion allocates or parses. Validate the entire tuple and
// destination length first so an invalid input cannot partially overwrite
// a caller's buffer. The supplied signature remains part of its identity.
pub(crate) fn encode_values(
    types: &[NumericType],
    values: &[Value],
    bytes: &mut [u8],
) -> Result<()> {
    validate_values(types, values)?;
    ensure!(
        bytes.len() == packed_size(types, 1, usize::MAX)?,
        "wrong measurement tuple byte length"
    );
    let mut offset = 0;
    for (&ty, &value) in types.iter().zip(values) {
        value.encode(&mut bytes[offset..offset + ty.width()]);
        offset += ty.width();
    }
    Ok(())
}

pub(crate) fn decode_values(
    types: &[NumericType],
    bytes: &[u8],
    values: &mut [Value],
) -> Result<()> {
    validate_values(types, values)?;
    ensure!(
        bytes.len() == packed_size(types, 1, usize::MAX)?,
        "wrong measurement tuple byte length"
    );
    let mut offset = 0;
    for (&ty, value) in types.iter().zip(values) {
        *value = ty.decode(&bytes[offset..offset + ty.width()]);
        offset += ty.width();
    }
    Ok(())
}
