//! Uncompressed profile.proto. Positive protobuf varints and Wasm unsigned
//! LEB128 have the same encoding. Emit only the fields needed by pprof.
use super::{probes::Site, profile::Stack};
use wasm_encoder::Encode;

fn number(out: &mut Vec<u8>, field: u8, n: u64) {
    out.push(field << 3);
    n.encode(out);
}
fn bytes(out: &mut Vec<u8>, field: u8, data: &[u8]) {
    out.push((field << 3) | 2);
    data.encode(out);
}

fn sample(out: &mut Vec<u8>, frames: impl Iterator<Item = u64>, values: &[u64]) {
    let mut entry = vec![];
    for frame in frames {
        number(&mut entry, 1, frame);
    }
    for &value in values {
        number(&mut entry, 2, value);
    }
    bytes(out, 2, &entry);
}

pub(super) fn encode(
    sites: &[Site],
    stacks: &[Stack],
    wasm_sha256: &str,
    unavailable: &[&str],
) -> Vec<u8> {
    let mut out = vec![];
    let mut strings = vec!["", "instructions", "count", "growth", "bytes"];
    let mut metrics = vec![(1, 2), (3, 4)];
    // A counter-only profile has no CPU observation. An all-zero samples
    // column would make pprof show an empty profile by default.
    let mut default_type = metrics[0].0;
    if !stacks.is_empty() {
        default_type = strings.len() as u64;
        metrics.push((default_type, 2));
        strings.push("samples");
    }
    let columns = metrics.len();
    number(&mut out, 14, default_type);
    let digest = format!("Wasm SHA-256 {wasm_sha256}");
    let missing = format!("Unavailable measurements: {}", unavailable.join(", "));
    for comment in [&digest, &missing] {
        number(&mut out, 13, strings.len() as u64);
        strings.push(comment);
    }
    for (name, unit) in metrics {
        let mut ty = vec![];
        number(&mut ty, 1, name);
        number(&mut ty, 2, unit);
        bytes(&mut out, 1, &ty);
    }
    // Reserve location and function 1 for frames without source positions.
    let mut functions = std::collections::BTreeMap::new();
    for (i, s) in std::iter::once(None)
        .chain(sites.iter().map(Some))
        .enumerate()
    {
        let id = i as u64 + 1;
        let function = s.map_or(1, |s| u64::from(s.function) + 2);
        functions.entry(function).or_insert(s);
        let mut loc = vec![];
        let mut line = vec![];
        number(&mut loc, 1, id);
        number(&mut line, 1, function);
        if let Some(site) = s {
            number(&mut loc, 3, site.offset as u64);
            number(&mut line, 2, site.line as u64);
            number(&mut line, 3, site.column as u64);
            sample(
                &mut out,
                std::iter::once(id),
                &[site.hits, site.growth_pages.unwrap_or_default() * 65536, 0][..columns],
            );
        }
        bytes(&mut loc, 4, &line);
        bytes(&mut out, 4, &loc);
    }
    for (id, s) in functions {
        let mut f = vec![];
        number(&mut f, 1, id);
        let name = strings.len() as u64;
        strings.push(s.map_or("[unattributed]", |s| &s.name));
        strings.push(s.map_or("", |s| &s.file));
        number(&mut f, 2, name);
        number(&mut f, 3, name);
        number(&mut f, 4, name + 1);
        bytes(&mut out, 5, &f);
    }
    for stack in stacks {
        let frames = stack
            .iter()
            .map(|id| id.map_or(1, |i| i as u64 + 2))
            .chain(stack.is_empty().then_some(1));
        sample(&mut out, frames, &[0, 0, 1]);
    }
    for s in strings {
        bytes(&mut out, 6, s.as_bytes());
    }
    out
}
