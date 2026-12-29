//! Experimental C0 scheduling of stack-closed assignment expressions.
//! Work only on validated Wasm. Keep every operator's original encoding and
//! the existing locals, including the compiler's choice of spill locations.
use anyhow::{bail, Context, Result};
use std::collections::BTreeMap;
use std::ops::Range;
use wasmparser::{FunctionBody, Operator, Parser, Payload, ValType};

#[derive(Default)]
pub(crate) enum Policy {
    #[default]
    Off,
    Auto,
    Width(u8),
}

impl Policy {
    pub(crate) fn parse(text: &str) -> Result<Self> {
        match text {
            "off" | "1" => Ok(Self::Off),
            "auto" => Ok(Self::Auto),
            _ => match text.parse::<u8>() {
                Ok(n @ 2..=255) if n.to_string() == text => Ok(Self::Width(n)),
                _ => bail!("expected --interleave=off, auto or a width from 1 to 255"),
            },
        }
    }

    pub(crate) fn enabled(&self) -> bool {
        !matches!(self, Self::Off)
    }
}

// These bounds limit compile-time scratch, not the number of chains.
// Split only at assignment boundaries so a second pass sees the same windows.
pub(crate) const AUTO_WIDTH: usize = 3;
const WINDOW: usize = 256;
const MAX_OPERATORS: usize = 128;

#[derive(Default)]
struct Expression {
    reads: Vec<u32>,
    depth: usize,
    operators: usize,
    simd: bool,
}

impl Expression {
    // Every accepted operator produces one value. A consumer must find all
    // its operands inside this expression, even after an unreachable edge.
    fn push(&mut self, op: Operator<'_>) -> bool {
        use Operator::*;
        let (inputs, vector) = match op {
            LocalGet { local_index } => {
                self.reads.push(local_index);
                (0, false)
            }
            I32Const { .. } | I64Const { .. } => (0, false),
            V128Const { .. } => (0, true),
            I32Add | I32Sub | I32Mul | I32And | I32Or | I32Xor | I32Shl | I32ShrU | I32ShrS
            | I32Rotl | I32Rotr | I64Add | I64Sub | I64Mul | I64And | I64Or | I64Xor | I64Shl
            | I64ShrU | I64ShrS | I64Rotl | I64Rotr => (2, false),
            I32x4Splat | V128Not => (1, true),
            V128And
            | V128Or
            | V128Xor
            | I8x16Shuffle { .. }
            | I32x4Add
            | I32x4Sub
            | I32x4Mul
            | I32x4Shl
            | I32x4ShrU
            | I32x4ShrS => (2, true),
            _ => return false,
        };
        self.effect(inputs, vector)
    }

    fn effect(&mut self, inputs: usize, vector: bool) -> bool {
        self.operators += 1;
        if self.depth < inputs || self.operators > MAX_OPERATORS {
            return false;
        }
        self.depth = self.depth - inputs + 1;
        self.simd |= vector;
        true
    }
}

#[derive(Default)]
struct Access {
    // Last writer constrains a read (RAW). Last access constrains a write
    // (WAR and WAW). Zero means there is no predecessor in this window.
    writer: usize,
    access: usize,
}

#[derive(Default)]
struct Levels(BTreeMap<u32, Access>);

impl Levels {
    fn earliest(&self, reads: &[u32], target: u32) -> usize {
        let mut previous = self.0.get(&target).map_or(0, |row| row.access);
        for id in reads {
            if let Some(row) = self.0.get(id) {
                previous = previous.max(row.writer);
            }
        }
        previous + 1
    }

    fn record(&mut self, reads: &[u32], target: u32, level: usize) {
        for &id in reads {
            let row = self.0.entry(id).or_default();
            row.access = row.access.max(level);
        }
        self.0.insert(
            target,
            Access {
                writer: level,
                access: level,
            },
        );
    }
}

#[derive(Default)]
struct Window {
    graph: Levels,
    schedule: Levels,
    waves: Vec<Vec<Range<usize>>>,
    depth: usize,
    count: usize,
    vectors: usize,
}

impl Window {
    fn add(&mut self, expr: &Expression, target: u32, bytes: Range<usize>, width: usize) {
        // Compute depth without a width cap. A full wave is a resource
        // constraint, never evidence of a true dependency for auto mode.
        let depth = self.graph.earliest(&expr.reads, target);
        self.graph.record(&expr.reads, target, depth);
        self.depth = self.depth.max(depth);
        self.count += 1;
        self.vectors += usize::from(expr.simd);

        // Visit in source order. No later assignment may displace a ready
        // earlier one from its wave. Independent reads may share a wave.
        let mut index = self.schedule.earliest(&expr.reads, target) - 1;
        while index < self.waves.len() && self.waves[index].len() == width {
            index += 1;
        }
        if index == self.waves.len() {
            self.waves.push(Vec::new());
        }
        self.waves[index].push(bytes);
        self.schedule.record(&expr.reads, target, index + 1);
    }

    fn eligible(&self) -> bool {
        self.depth >= 6 && self.count >= 3 * self.depth && 4 * self.vectors >= 3 * self.count
    }

    fn flush(&mut self, policy: &Policy, input: &[u8], output: &mut [u8]) {
        if self.count == 0 {
            return;
        }
        let window = std::mem::take(self);
        if matches!(policy, Policy::Auto) && !window.eligible() {
            return;
        }
        // Every slice ends in one local.set and consumes only its own stack.
        // No lower stack value or control-flow offset changes. Read from the
        // original buffer even when two moved byte ranges overlap.
        let mut dest = window.waves[0][0].start;
        for range in window.waves.into_iter().flatten() {
            let end = dest + range.len();
            output[dest..end].copy_from_slice(&input[range]);
            dest = end;
        }
    }
}

// Advisory source review shares the exact stack effects, dependencies,
// window boundaries and automatic scheduling policy. Ranges here refer to
// source bytes only. No Wasm buffer is needed or rewritten.
#[derive(Default)]
pub(crate) struct Review {
    expr: Expression,
    window: Window,
}

impl Review {
    pub(crate) fn push(&mut self, op: Operator<'_>) -> bool {
        self.expr.push(op)
    }

    pub(crate) fn literal(&mut self, vector: bool) -> bool {
        self.expr.effect(0, vector)
    }

    pub(crate) fn shuffle(&mut self) -> bool {
        self.expr.effect(2, true)
    }

    pub(crate) fn set(&mut self, target: u32, span: Range<usize>) -> bool {
        if self.expr.depth != 1 {
            return false;
        }
        let expr = std::mem::take(&mut self.expr);
        self.window.add(&expr, target, span, AUTO_WIDTH);
        self.window.count < WINDOW
    }

    pub(crate) fn finish(&mut self) -> Option<Range<usize>> {
        let window = std::mem::take(self).window;
        if !window.eligible() {
            return None;
        }
        // The first assignment always wins the first wave. Only an
        // inversion can change source order. The final source assignment
        // may move earlier, so retain the furthest end across all waves.
        let first = window.waves[0][0].start;
        let mut end = first;
        let mut changed = false;
        for range in window.waves.iter().flatten() {
            changed |= range.start < end;
            end = end.max(range.end);
        }
        changed.then_some(first..end)
    }
}

fn numeric(ty: ValType) -> bool {
    matches!(ty, ValType::I32 | ValType::I64 | ValType::V128)
}

fn schedule_body(
    body: FunctionBody<'_>,
    policy: &Policy,
    input: &[u8],
    output: &mut [u8],
) -> Result<()> {
    // A window cannot cross a function boundary. A large data segment
    // containing 0xfd bytes must not trigger a walk of every scalar body.
    if matches!(policy, Policy::Auto) && !enough_prefixes(&input[body.range()]) {
        return Ok(());
    }
    for local in body.get_locals_reader()? {
        if !numeric(local?.1) {
            return Ok(());
        }
    }
    let width = match policy {
        Policy::Width(n) => usize::from(*n),
        Policy::Auto => AUTO_WIDTH,
        Policy::Off => return Ok(()),
    };
    let mut ops = body.get_operators_reader()?;
    let mut start = ops.original_position();
    let mut expr = Expression::default();
    let mut window = Window::default();
    while !ops.eof() {
        let op = ops.read()?;
        let end = ops.original_position();
        if let Operator::LocalSet { local_index } = op {
            if expr.depth == 1 {
                window.add(&expr, local_index, start..end, width);
                if window.count == WINDOW {
                    window.flush(policy, input, output);
                }
            } else {
                window.flush(policy, input, output);
            }
        } else if expr.push(op) {
            continue;
        } else {
            // Unknown instructions, calls, control, memory, aliases, traps,
            // tee and stack underflow all cut the region at the same point.
            window.flush(policy, input, output);
        }
        start = end;
        // Preserve the bounded scratch allocation across assignments.
        expr.reads.clear();
        expr.depth = 0;
        expr.operators = 0;
        expr.simd = false;
    }
    // A validated function ends with an end operator, itself a barrier.
    Ok(())
}

fn enough_prefixes(bytes: &[u8]) -> bool {
    bytes.iter().filter(|&&b| b == 0xfd).nth(13).is_some()
}

// The native linker, typed compiler and cache reader each validate the
// returned bytes. The CLI separately validates stripped bytes. Reuse that
// check for the original, but always validate an actual permutation.
pub(crate) fn apply_validated(input: Vec<u8>, policy: &Policy) -> Result<Vec<u8>> {
    // Auto needs at least 6 * 3 assignments and ceil(18 * 3/4) SIMD
    // expressions. Each contains a distinct 0xfd opcode prefix. Every
    // whitelisted vector op returns v128 and none reduce to scalar, so a
    // completed vector expression needs a v128 (0x7b) local or parameter.
    // Other sections and immediates can only cause extra work. Returning
    // unchanged bytes preserves the build and cache validators upstream.
    if matches!(policy, Policy::Auto) && (!input.contains(&0x7b) || !enough_prefixes(&input)) {
        return Ok(input);
    }
    let mut output = input.clone();
    if schedule_module(&input, &mut output, policy)?
        && output != input
        && super::validate_for_build(&output).is_ok()
    {
        Ok(output)
    } else {
        Ok(input)
    }
}

fn schedule_module(input: &[u8], output: &mut [u8], policy: &Policy) -> Result<bool> {
    let mut supported = Vec::new();
    let mut signatures = Vec::new();
    let mut index = 0;
    for section in Parser::new(0).parse_all(input) {
        match section? {
            // Opaque metadata can refer to offsets inside a moved slice.
            // Even a custom section after code cancels the entire pass.
            Payload::CustomSection(_) => return Ok(false),
            Payload::TypeSection(types) => {
                for ty in types.into_iter_err_on_gc_types() {
                    let Ok(ty) = ty else { return Ok(false) };
                    supported.push(ty.params().iter().chain(ty.results()).copied().all(numeric));
                }
            }
            Payload::FunctionSection(functions) => {
                for ty in functions {
                    signatures.push(
                        *supported
                            .get(ty? as usize)
                            .context("missing assignment scheduler type")?,
                    );
                }
            }
            Payload::CodeSectionEntry(body) => {
                if *signatures
                    .get(index)
                    .context("missing assignment scheduler signature")?
                {
                    schedule_body(body, policy, input, output)?;
                }
                index += 1;
            }
            _ => {}
        }
    }
    Ok(true)
}
