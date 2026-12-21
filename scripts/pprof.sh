#!/bin/sh
# Optional end-to-end check with Google's pprof reader. The regular Cargo
# tests check the wire data against JSON without requiring Go.
set -eu
cd "$(dirname "$0")/.."
watt=${WATT:-target/debug/watt}
. ./scripts/scratch.sh
watt_scratch pprof
work=$watt_tmp
# Some distributions ship the Go sources without the pprof executable.
# Build that bundled command offline and keep the cache in the temporary tree.
if [ -z "${PPROF:-}" ] && ! go tool | grep -qx pprof; then
    PPROF="$work/pprof"
    CGO_ENABLED=0 GOPROXY=off GOTOOLCHAIN=local GOCACHE="$work/cache" go build -o "$PPROF" cmd/pprof
fi
pprof() {
    if [ -n "${PPROF:-}" ]; then
        "$PPROF" "$@"
    else
        go tool pprof "$@"
    fi
}

source=examples/measure/profile.watt
"$watt" build "$source" -o "$work/plain.wasm"
"$watt" profile "$source" --iterations 4 --report "$work/run.json" --pprof "$work/run.pb" > /dev/null
"$watt" profile "$source" --no-sampling --pprof "$work/counts.pb" > /dev/null

# Check the reader's default selection and the attribution it displays.
pprof -top -lines "$work/counts.pb" > "$work/counts"
grep '^Type: instructions' "$work/counts"
grep 'cpu_samples' "$work/counts"
pprof -top -lines -sample_index=instructions "$work/run.pb" > "$work/instructions"
grep 'sum examples/measure/profile.watt:10' "$work/instructions"
pprof -top -lines -unit=bytes -sample_index=growth "$work/run.pb" > "$work/growth"
grep '262144B.*grow examples/measure/profile.watt:5' "$work/growth"
pprof -top -lines "$work/run.pb" > "$work/default"

node - "$work" <<'JS'
const assert = require('node:assert/strict');
const fs = require('node:fs');
const read = file => fs.readFileSync(process.argv[2] + '/' + file);
const report = JSON.parse(read('run.json'));
const digest = require('node:crypto').createHash('sha256').update(read('plain.wasm')).digest('hex');
const top = read('default').toString();
assert.equal(report.wasm_sha256, digest);
assert(top.includes(digest));
assert.equal(report.instructions, 40000032);
assert.equal(report.growth_bytes, 262144);
if (report.cpu.samples) {
    assert.match(top, /^Type: samples/m);
    assert(top.includes('of ' + report.cpu.samples + ' total'));
    if (report.sites.some(site => site.name === 'sum' && site.exclusive > 0)) {
        assert.match(top, /sum examples\/measure\/profile\.watt:/);
    }
} else {
    assert.match(top, /^Type: instructions/m);
    assert(top.includes('cpu_samples'));
}
JS
echo "PASS pprof source attribution and counter-only fallback"

# Read a real shell export independently of the native profiler.
"$watt" disk create "$work/dev"
for name in shell compiler; do
    "$watt" build "bootstrap/$name.watt" -o "$work/$name.wasm"
    "$watt" disk put "$work/dev" "$name.wasm" "$work/$name.wasm"
done
echo '(module (memory 1 2) (func (export "grow") (result i32) (memory.grow (i32.const 1))))' > "$work/count.watt"
"$watt" disk put "$work/dev" count.watt "$work/count.watt"
"$watt" run --shell --disk "$work/dev" shell.wasm -- profile count.watt --invoke grow --no-sampling --iterations 2 --pprof count.pb
"$watt" disk cat "$work/dev" count.pb > "$work/count.pb"
pprof -top -lines "$work/count.pb" > "$work/instructions.txt"
pprof -top -sample_index=growth -unit=bytes "$work/count.pb" > "$work/growth.txt"
grep -F 'of 4 total' "$work/instructions.txt"
grep -F 'wasm-function[0] count.watt:1' "$work/instructions.txt"
grep -F 'of 65536B total' "$work/growth.txt"
echo "PASS shell pprof instructions and growth"

"$watt" disk put "$work/dev" hot.watt "$source"
"$watt" run --shell --disk "$work/dev" shell.wasm -- profile hot.watt --iterations 4 --json --pprof hot.pb > "$work/hot.json"
"$watt" disk cat "$work/dev" hot.pb > "$work/hot.pb"
pprof -top -lines "$work/hot.pb" > "$work/hot.txt"
node - "$work/hot.json" "$work/hot.txt" <<'JS'
const assert = require("node:assert/strict")
const fs = require("node:fs")
const report = JSON.parse(fs.readFileSync(process.argv[2]))
const top = fs.readFileSync(process.argv[3], "utf8")
assert.equal(report.cpu.enabled, true)
assert.equal(report.instructions, 40000032)
assert.equal(report.growth_bytes, 262144)
if (report.cpu.samples) {
    assert.match(top, /^Type: samples/m)
    assert.ok(top.includes("of " + report.cpu.samples + " total"))
} else {
    assert.match(top, /^Type: instructions/m)
    assert.ok(report.unavailable.includes("cpu_samples"))
}
JS
echo "PASS shell sampled pprof and JSON agree"
