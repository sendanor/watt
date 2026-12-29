#!/bin/sh
# WATT-072 Check standard WAT independently of the common C0, fixed point and WABT profile.
set -eu
cd "$(dirname "$0")/.."
# Keep the ordinary serial path free of Python and Linux requirements.
# The operator reserves a whole-job budget before enabling concurrent checks.
jobs=${WATT_COMPAT_JOBS-1}
if [ "$jobs" != 1 ]; then
    python3 -IB scripts/compat-jobs.py --check
fi
watt=${WATT:-target/debug/watt}
mkdir -p target
. ./scripts/scratch.sh
watt_testdir target/compat.XXXXXXXX
work=$watt_tmp
# Timing is optional; the uninstrumented path launches the original commands.
# Require a new evidence file so runs cannot overwrite or mingle observations.
if [ -n "${WATT_COMPAT_TIMING_FILE:-}" ]; then
    compat_python=$(command -v python3)
    "$compat_python" scripts/compat-time.py --init "$WATT_COMPAT_TIMING_FILE"
fi
timed() {
    phase=$1
    shift
    if [ -n "${WATT_COMPAT_TIMING_FILE:-}" ]; then
        "$compat_python" scripts/compat-time.py "$WATT_COMPAT_TIMING_FILE" "$phase" "$@"
    else
        "$@"
    fi
}
# Queue each original argv exactly once. A barrier owns the whole batch,
# waits for all its children and fails before any dependent command.
check_node() {
    kind=$1
    shift
    if [ "$jobs" != 1 ]; then
        printf '%s\0' "$kind" "$#" "$@" >> "$work/node-commands"
    elif [ "$kind" = plain-node ]; then
        timed node "$@"
    else
        WATT="$watt" timed node "$@"
    fi
}
interrupt_batch() {
    trap '' HUP INT TERM
    kill -TERM "$scheduler" 2>/dev/null || :
    wait "$scheduler" || :
    # A supervisor killed without notice may have left children holding
    # the private lease. Let watt_testdir recover it after their exit.
    trap - EXIT
    exit "$1"
}
barrier() {
    if [ "$jobs" != 1 ]; then
        python3 -IB scripts/compat-jobs.py "$watt" < "$work/node-commands" &
        scheduler=$!
        trap 'interrupt_batch 129' HUP
        trap 'interrupt_batch 130' INT
        trap 'interrupt_batch 143' TERM
        status=0
        wait "$scheduler" || status=$?
        trap 'exit 129' HUP
        trap 'exit 130' INT
        trap 'exit 143' TERM
        if [ "$status" -ne 0 ]; then
            if [ "$status" -ge 128 ]; then trap - EXIT; fi
            return "$status"
        fi
        : > "$work/node-commands"
    fi
}
cp examples/compat/* examples/types/* bootstrap/compiler.watt "$work/"
# Only this gate may supply the verified inputs to its two boundary suites.
reuse_bootstrap=${WATT_COMPAT_REUSE-1}
if [ "$reuse_bootstrap" = 1 ]; then
    WATT="$watt" timed node node scripts/compat-bootstrap.mjs --pin "$work"
fi
WATT="$watt" timed node node tests/duplicates-qa.cjs
WATT="$watt" timed node node tests/review-qa.cjs
timed node node scripts/scalars.cjs > "$work/scalars.wat"
echo "Reference assembler: WABT $(timed wabt wat2wasm --version)"
guest() {
    module=$1
    shift
    PATH=/nonexistent timed guest "$watt" run --wasi --root "$work" "$work/$module.wasm" -- "$@"
}
timed native "$watt" build "$work/compiler.watt" -o "$work/c1.wasm"
guest c1 build compiler.watt -o c2.wasm
guest c2 build compiler.watt -o c3.wasm
cmp "$work/c2.wasm" "$work/c3.wasm"
if [ -f "$work/bootstrap-inputs.json" ]; then
    WATT="$watt" timed node node scripts/compat-bootstrap.mjs --seal "$work"
fi
# Each checker reads the sealed compiler and creates a private workspace.
check_node node node --disable-warning=ExperimentalWarning scripts/check-simd.mjs "$work/c1.wasm" "$work/c3.wasm"
check_node node node --disable-warning=ExperimentalWarning scripts/check-tail-calls.mjs "$work/c1.wasm" "$work/c3.wasm"
check_node node node --disable-warning=ExperimentalWarning scripts/check-extended-const.mjs "$work/c1.wasm" "$work/c3.wasm"
check_node node node --disable-warning=ExperimentalWarning scripts/check-references.mjs "$work/c1.wasm" "$work/c3.wasm"
check_node node node --disable-warning=ExperimentalWarning scripts/check-multi-memory.mjs --candidate "$work/c1.wasm" "$work/c3.wasm"
check_node node node --disable-warning=ExperimentalWarning --no-experimental-wasm-legacy-eh scripts/check-exceptions.mjs --native-compile
check_node node node --disable-warning=ExperimentalWarning --no-experimental-wasm-legacy-eh scripts/check-exceptions.mjs --guest-compile "$work/c1.wasm" "$work/c3.wasm"
check_node plain-node node scripts/check-library-bindings.mjs "$work/c3.wasm"
check_node node node scripts/check-field-memargs.mjs "$work/c3.wasm"
check_node plain-node node tests/field-offset-qa.mjs "$work/c3.wasm"
check_node plain-node node tests/external-layout-qa.mjs "$work/c3.wasm"
barrier
for src in "$work"/*.wat "$work"/*.watt; do
    file=${src##*/}
    name=${file%.*}
    if [ "$name" = compiler ]; then continue; fi
    case "$file" in
        *.wat) timed wabt wat2wasm "$src" -o "$work/ref-$name.wasm" ;;
    esac
    timed native "$watt" build "$src" -o "$work/c0-$name.wasm"
    guest c3 build "$file" -o "c3-$name.wasm"
done
for name in aliases bindings linked-pair report type-only branches identity records generics immutable interfaces points link; do
    timed native "$watt" test --emit-wasm "$work/$name.watt" -o "$work/c0-$name-tests.wasm" --report "$work/c0-$name.json"
    guest c3 test --emit-wasm "$name.watt" -o "c3-$name-tests.wasm" --report "c3-$name.json"
    guest c3 test --emit-wasm "$name.watt" -o paired-tests.wasm --module paired.wasm --report paired.json
    guest c3 cover "$name.watt" -o "covered-$name.wasm"
    cmp "$work/c3-$name.wasm" "$work/paired.wasm"
    cmp "$work/c3-$name-tests.wasm" "$work/paired-tests.wasm"
    cmp "$work/c3-$name.json" "$work/paired.json"
done
validate() {
    timed wabt wasm-validate --disable-reference-types "$1"
}
for file in "$work"/*.wasm; do validate "$file"; done
# Some inputs assemble under a newer proposal but fail profile validation.
while IFS= read -r source; do
    printf '%s\n' "$source" > "$work/invalid.wat"
    if timed wabt wat2wasm "$work/invalid.wat" -o "$work/reference.wasm" 2>"$work/diagnostic" &&
        validate "$work/reference.wasm" 2>"$work/diagnostic"; then
        echo "Reference accepted invalid module $source" >&2
        exit 1
    fi
    test -s "$work/diagnostic"
done < tests/compat-invalid.txt
timed node node scripts/compat.cjs "$work"

# Expand once on the host. Assemble the same code independently with
# the fixed point and WABT, then compare observable behavior.
for example in macro pipeline unfused; do
    case "$example" in
        unfused) timed native "$watt" expand examples/source/pipeline.watt --unfused > "$work/$example.watt" ;;
        *) timed native "$watt" expand "examples/source/$example.watt" > "$work/$example.watt" ;;
    esac
    guest c3 build "$example.watt" -o "$example.wasm"
    sed '/^[[:space:]]*(test /d' "$work/$example.watt" > "$work/$example.wat"
    timed wabt wat2wasm "$work/$example.wat" -o "$work/reference.wasm"
    validate "$work/$example.wasm"
    expected=$(timed native "$watt" run "$work/reference.wasm")
    test "$expected" = "$(timed native "$watt" run "$work/$example.wasm")"
    test "$expected" = "$(timed native "$watt" run "$work/$example.watt")"
done
cp examples/source/edit.watt examples/source/main.wat "$work/"
guest c3 build edit.watt -o edit.wasm
timed native "$watt" tool "$work/edit.wasm" "$work/main.wat" --write
timed wabt wat2wasm "$work/main.wat" -o "$work/edited.wasm"
test "$(timed native "$watt" run "$work/edited.wasm")" = 4
echo "Source tools passed with C0, C3 and WABT."

# One generated suite must discriminate between independently built C3 targets.
cp examples/contracts/percentage.watt examples/contracts/faulty.watt "$work/"
guest c3 build percentage.watt -o percentage.wasm
guest c3 build faulty.watt -o faulty.wasm
timed native "$watt" test examples/contracts/percentage-tests.watt --emit-wasm -o "$work/property.wasm"
validate "$work/property.wasm"
timed native "$watt" test "$work/property.wasm" --target "$work/percentage.wasm"
status=0
timed native "$watt" test "$work/property.wasm" --target "$work/faulty.wasm" > "$work/failure" 2>&1 || status=$?
test "$status" = 1
grep 'FAIL test_' "$work/failure"
echo "Shared property suite caught the faulty C3 implementation."

# Check final modules directly. Each certificate names one exact artifact.
cp examples/proof/identity.wat "$work/"
guest c3 build identity.wat -o guest-identity.wasm
timed wabt wat2wasm "$work/identity.wat" -o "$work/reference-identity.wasm"
for target in guest-identity reference-identity; do
    validate "$work/$target.wasm"
    timed native "$watt" prove "$work/$target.wasm" --claims examples/proof/identity-spec.watt -o "$work/$target.cert"
    timed native "$watt" verify "$work/$target.wasm" --claims examples/proof/identity-spec.watt --certificate "$work/$target.cert"
done
echo "Checked the identity contract on both C3 and WABT outputs."

# A fresh host supplies arguments that never appear in the benchmark cases.
cp examples/square/a.wat "$work/bench-target.wat"
guest c3 build bench-target.wat -o bench-target.wasm
timed native "$watt" bench examples/measure/square.watt --emit-wasm -o "$work/bench.wasm"
timed native "$watt" bench examples/measure/square-bench.watt --emit-wasm -o "$work/external.wasm"
cmp "$work/bench.wasm" "$work/external.wasm"
for spec in square square-bench; do
    cp "examples/measure/$spec.watt" "$work/"
    guest c3 bench --emit-wasm "$spec.watt" -o "workload-$spec.wasm"
    cmp "$work/bench.wasm" "$work/workload-$spec.wasm"
    validate "$work/workload-$spec.wasm"
done
timed native "$watt" bench "$work/workload-square.wasm" --target "$work/bench-target.wasm"
timed native "$watt" build examples/measure/profile.watt -o "$work/before.wasm"
timed native "$watt" profile examples/measure/profile.watt --report "$work/profile.json" --pprof "$work/profile.pb" >/dev/null
timed native "$watt" build examples/measure/profile.watt -o "$work/after.wasm"
cmp "$work/before.wasm" "$work/after.wasm"
timed node node - "$work" <<'JS'
const assert = require("node:assert/strict");
const read = file => require("node:fs").readFileSync(process.argv[2] + "/" + file);
const load = (file, imports) => new WebAssembly.Instance(new WebAssembly.Module(read(file)), imports).exports;
const target = load("bench-target.wasm");
const harness = load("workload-square-bench.wasm", {target});
assert.equal(harness.bench_small(-17), 289);
assert.equal(harness.bench_other(11), 121);
const report = JSON.parse(read("profile.json"));
assert.deepEqual(report.results, [load("before.wasm").main()]);
assert.equal(report.wasm_sha256, require("node:crypto").createHash("sha256").update(read("before.wasm")).digest("hex"));
assert.equal(report.growth_bytes, 65536);
JS
echo "Checked the benchmark ABI with C3 and Node and verified unchanged production Wasm."

# Once accepted, the source must rebuild with neither Node nor an agent on PATH.
mkdir "$work/author"
cp examples/agent/math.watt examples/agent/checks.watt examples/agent/reuse.json "$work/author/"
timed native "$watt" generate 'Reuse add' --root "$work/author" --use math.watt --suite checks.watt \
    --output answer.watt --mock reuse.json --write
PATH=/nonexistent timed native "$watt" build "$work/author/answer.watt" -o "$work/author/c0.wasm"
guest c3 build author/answer.watt -o author/c3.wasm
guest c3 test --emit-wasm author/answer.watt -o author/combined.wasm --module author/paired.wasm \
    --report author/suite.json --suite author/checks.watt
cmp "$work/author/c3.wasm" "$work/author/paired.wasm"
validate "$work/author/combined.wasm"
for compiler in c0 c3; do
    validate "$work/author/$compiler.wasm"
    timed native "$watt" test "$work/author/combined.wasm" --target "$work/author/$compiler.wasm"
    timed native "$watt" test "$work/author/checks.watt" --target "$work/author/$compiler.wasm"
done
timed node node - "$work/author" <<'JS'
const assert = require("node:assert/strict");
for (const name of ["c0", "c3"]) {
    const bytes = require("node:fs").readFileSync(process.argv[2] + "/" + name + ".wasm");
    const module = new WebAssembly.Module(bytes);
    assert.deepEqual(WebAssembly.Module.imports(module), []);
    const {add} = new WebAssembly.Instance(module).exports;
    assert.equal(add(2, 3), 5);
    assert.equal(add(2147483647, 1), -2147483648);
}
JS
echo "Rebuilt the accepted agent draft offline with C0 and C3."

# C3 embeds the strictest line minimum only in the suite. C0 must still
# enforce it when the target's source no longer asks for a measurement.
cp examples/contracts/clamp*.watt "$work/"
sed '/^;; @coverage/d' "$work/clamp.watt" > "$work/relaxed.watt"
guest c3 test --emit-wasm clamp.watt -o partial.wasm --module clean.wasm
guest c3 build relaxed.watt -o plain.wasm
cmp "$work/clean.wasm" "$work/plain.wasm"
status=0
timed native "$watt" test "$work/partial.wasm" --target "$work/relaxed.watt" >"$work/partial.log" 2>&1 || status=$?
test "$status" = 1
grep -F 'FAIL coverage 2/3 lines' "$work/partial.log"
guest c3 test --emit-wasm clamp.watt -o all.wasm --report all.json --suite clamp-tests.watt
timed native "$watt" test "$work/all.wasm" --target "$work/relaxed.watt" >"$work/all.log" 2>&1
grep -F 'PASS coverage 3/3 lines' "$work/all.log"
timed node node - "$work" <<'JS'
const assert = require("node:assert/strict");
const read = file => require("node:fs").readFileSync(process.argv[2] + "/" + file);
const report = JSON.parse(read("all.json"));
assert.equal(report.minimum, 100);
assert.equal(report.suite_sha256, require("node:crypto").createHash("sha256").update(read("all.wasm")).digest("hex"));
JS
echo "Verified C3 coverage metadata and replay with C0."

# Compare numeric reports without rounding f64 payloads through JavaScript.
cp examples/contracts/numbers.watt "$work/"
timed native "$watt" test --emit-wasm "$work/numbers.watt" -o "$work/native-numbers.wasm" --report "$work/native-numbers.json"
guest c3 test --emit-wasm numbers.watt -o cases.wasm --module numbers.wasm --report numbers.json
validate "$work/cases.wasm"
for suite in native-numbers cases; do
    timed native "$watt" test "$work/$suite.wasm" --target "$work/numbers.wasm" > "$work/$suite.log"
done
cmp "$work/native-numbers.log" "$work/cases.log"
timed node node - "$work" <<'JS'
const assert = require("node:assert/strict");
const read = file => require("node:fs").readFileSync(process.argv[2] + "/" + file);
const tests = name => JSON.parse(read(name), (_, value, ctx) =>
    typeof value === "number" ? BigInt(ctx.source) : value).tests;
const native = tests("native-numbers.json");
const guest = tests("numbers.json");
assert.equal(guest.length, 7);
for (const [i, test] of guest.entries()) {
    assert.equal(test.id, native[i].export);
    for (const key of ["target", "span", "args", "expect", "trap", "result", "params"])
        assert.deepEqual(test[key], native[i][key]);
}
const mod = new WebAssembly.Module(read("numbers.wasm"));
assert.deepEqual(WebAssembly.Module.customSections(mod, "watt.tests.v1"), []);
JS
echo "Verified C3 test labels, float bits and trap expectations against C0."
shared_bootstrap=
if [ -f "$work/bootstrap-fixedpoint.json" ]; then
    shared_bootstrap=$(WATT="$watt" timed node node scripts/compat-bootstrap.mjs "$work")
fi
# The two consumers each make a fresh copy. Verify the shared fixture after both.
WATT_COMPAT_REUSE="$reuse_bootstrap" WATT_COMPAT_BOOTSTRAP="$shared_bootstrap" check_node boundary node scripts/check-capacity.mjs
WATT_COMPAT_REUSE="$reuse_bootstrap" WATT_COMPAT_BOOTSTRAP="$shared_bootstrap" check_node boundary node scripts/check-name-resolution.mjs
WATT_COMPAT_REUSE="$reuse_bootstrap" WATT_COMPAT_BOOTSTRAP="$shared_bootstrap" barrier
if [ -n "$shared_bootstrap" ]; then
    WATT="$watt" timed node node scripts/compat-bootstrap.mjs --verify "$shared_bootstrap"
fi
WATT="$watt" timed node node scripts/check-resource-settings.mjs
cp bootstrap/shell.watt bootstrap/source.watt "$work/"
guest c3 build shell.watt -o query-shell.wasm
guest c3 build source.watt -o query-source.wasm
# The shell and source modules are immutable until this batch completes.
check_node node node scripts/check-profile-output.mjs "$work/query-shell.wasm"
check_node node node scripts/check-query-quoted-exports.mjs "$work/query-shell.wasm" "$work/query-source.wasm" "$work/c3.wasm"
check_node node node scripts/check-query-option-names.mjs "$work/query-shell.wasm" "$work/query-source.wasm" "$work/c3.wasm"
check_node node node scripts/check-selector-sequences.mjs "$work/query-shell.wasm" "$work/query-source.wasm" "$work/c3.wasm"
check_node node node --disable-warning=ExperimentalWarning scripts/check-nul-comments.mjs "$work/query-source.wasm" "$work/c3.wasm"
check_node plain-node node --disable-warning=ExperimentalWarning scripts/check-explain-lines.mjs "$work/query-source.wasm"
check_node node node scripts/check-escape-locations.mjs "$work/query-shell.wasm" "$work/query-source.wasm" "$work/c3.wasm"
check_node node node --disable-warning=ExperimentalWarning scripts/check-wat-whitespace.mjs "$work/c3.wasm"
check_node node node scripts/check-cr-comments.mjs "$work/query-shell.wasm" "$work/query-source.wasm" "$work/c3.wasm"
check_node node node scripts/check-cr-macro.mjs "$work/query-shell.wasm" "$work/query-source.wasm" "$work/c3.wasm"
check_node node node scripts/check-private-helper-indices.mjs "$work/query-shell.wasm" "$work/query-source.wasm" "$work/c3.wasm"
check_node node node scripts/check-nested-macro-origins.mjs "$work/query-shell.wasm" "$work/query-source.wasm" "$work/c3.wasm"
check_node node node scripts/check-cr-coverage.mjs "$work/query-shell.wasm" "$work/c3.wasm"
check_node node node scripts/check-suite-query.mjs "$work/query-shell.wasm" "$work/query-source.wasm" "$work/c3.wasm"
check_node node node scripts/check-shell-suite.mjs "$work/query-shell.wasm" "$work/query-source.wasm" "$work/c3.wasm"
check_node node node scripts/check-missing-import.mjs "$work/query-shell.wasm" "$work/query-source.wasm" "$work/c3.wasm"
barrier
cp bootstrap/editor.watt "$work/"
# WATT-001 Run the CR transcript against the same editor build as the other query checks.
guest c3 build editor.watt -o query-editor.wasm
# These checks can start only after the editor has been built.
check_node node node scripts/check-cr-positions.mjs "$work/query-shell.wasm" "$work/query-source.wasm" "$work/c3.wasm" "$work/query-editor.wasm"
check_node node node scripts/check-suite-editor.mjs "$work/query-shell.wasm" "$work/query-source.wasm" "$work/c3.wasm" "$work/query-editor.wasm"
check_node plain-node node scripts/check-hover-positions.mjs "$watt"
check_node node node scripts/check-record-query.mjs "$work/query-shell.wasm" "$work/query-source.wasm" "$work/c3.wasm" "$work/query-editor.wasm"
check_node node node scripts/check-query-layout-boundary.mjs "$work/query-shell.wasm" "$work/query-source.wasm" "$work/c3.wasm"
check_node node node scripts/check-assert.mjs "$work/query-shell.wasm" "$work/query-source.wasm" "$work/c3.wasm"
check_node node node scripts/check-assert-layout.mjs "$work/query-shell.wasm" "$work/query-source.wasm" "$work/c3.wasm" "$work/query-editor.wasm"
check_node node node scripts/check-assert-evaluation.mjs "$work/query-shell.wasm" "$work/query-source.wasm" "$work/c3.wasm" "$work/query-editor.wasm"
check_node node node scripts/check-assert-policy.mjs "$work/query-shell.wasm" "$work/query-source.wasm" "$work/c3.wasm" "$work/query-editor.wasm"
barrier
