#!/bin/sh
# Bootstrap on both disks. Native tools prepare inputs and observe results.
# Guest builds, the shell and all its children run without a tool search path.
set -eu
cd "$(dirname "$0")/.."
watt=${WATT:-target/debug/watt}
mkdir -p target
. ./scripts/scratch.sh
watt_testdir "$PWD/target/environment.XXXXXXXX"
work=$watt_tmp
if [ -n "${WATT_SEED:-}" ]; then
    cp "$WATT_SEED" "$work/seed.wasm"
else
    "$watt" build bootstrap/compiler.watt -o "$work/seed.wasm"
fi
(cd "$work" && sha256sum seed.wasm) > "$work/inputs.sha256"
sha256sum bootstrap/*.watt examples/hello-wasi.wat examples/square/square.watt examples/square/bad.wat \
    examples/link/src/main.watt examples/link/lib/math.watt examples/types/records.watt examples/agent/checks.watt examples/agent/math.watt >> "$work/inputs.sha256"

# Compare numeric records byte for byte, including results that would lose
# precision if parsed through JavaScript numbers. Trap wording is host-specific.
cat > "$work/expressions" <<'EXPRESSIONS'
(i32.add (i32.const 5) (i32.const 3))
i32.const -2147483648
i64 i64.const 9223372036854775807
f32 f32.const 0.125
f64 f64.const -inf
f64 f64.const nan
:check i64 unreachable
i32.const 7
:quit
EXPRESSIONS
"$watt" repl < "$work/expressions" > "$work/reference.jsonl"

seed_disk() {
    WATT_SEED="$work/seed.wasm" WATT="$watt" scripts/workspace.sh "$@"
    "$watt" disk put "$disk" checks.watt examples/agent/checks.watt
    "$watt" disk put "$disk" math.watt examples/agent/math.watt
    "$watt" disk put "$disk" records.watt examples/types/records.watt
}
shell() {
    PATH=/nonexistent "$watt" run --shell --disk "$disk" shell.wasm -- "$@"
}
# WATT-002 Check launch limits and rollback independently of the two disk restart checks.
exercise() {
    for tool in c2 compiler editor shell tools source library; do
        "$watt" disk cat "$disk" "$tool.wasm" > "$work/$tool.wasm"
        wasm-validate "$work/$tool.wasm"
    done
    cmp "$work/c2.wasm" "$work/compiler.wasm"
    "$watt" disk cat "$disk" watt.wasm > "$work/watt.wasm"
    cmp "$work/watt.wasm" "$work/shell.wasm"
    shell repl < "$work/expressions" > "$work/guest.jsonl"
    cmp "$work/reference.jsonl" "$work/guest.jsonl"
    test "$(PATH=/nonexistent "$watt" run --shell --disk "$disk" watt.wasm -- run square.watt --invoke square 9)" = 81
    shell <<'COMMANDS' > "$work/session"
build compiler.watt rebuilt.wasm
build editor.watt rebuilt-editor.wasm
build shell.watt rebuilt-shell.wasm
build tools.watt rebuilt-tools.wasm
build source.watt rebuilt-source.wasm
build library.watt rebuilt-library.wasm
library orgs
fmt --check source.watt
lint --style source.watt --strict
cp square.watt copy.watt
test copy.watt square.wasm square-tests.wasm square.json
test src/main.watt linked.wasm linked-tests.wasm
test records.watt records.wasm record-tests.wasm records.json
run linked.wasm
build hello-wasi.wat hello.wasm
exec hello.wasm
build bad.wat bad.wasm
ls
exit
COMMANDS
    for name in compiler editor shell tools source library; do
        rebuilt=rebuilt-$name
        if [ "$name" = compiler ]; then rebuilt=rebuilt; fi
        "$watt" disk cat "$disk" "$rebuilt.wasm" > "$work/$rebuilt.wasm"
        cmp "$work/$name.wasm" "$work/$rebuilt.wasm"
    done
    grep -Fx 'watt  Sendanor' "$work/session"
    shell library export > "$work/guest.json"
    "$watt" library export > "$work/host.json"
    cmp "$work/guest.json" "$work/host.json"
    shell doc --format markdown source.watt --strict > "$work/guest.md"
    "$watt" doc bootstrap/source.watt --strict > "$work/reference.md"
    cmp "$work/guest.md" "$work/reference.md"
    # No provider process is needed to inspect the exact selected text.
    PATH=/nonexistent "$watt" run --shell --disk "$disk" --allow-ai echo --ai-command explain \
        watt.wasm -- explain src/main.watt --lines 2 > "$work/excerpt"
    grep -Fq 'import-source' "$work/excerpt"
    if grep -Fq '(module' "$work/excerpt"; then exit 1; fi
    # The same selected sources must produce byte-identical requests
    # across both disk formats, including after a Git checkout.
    PATH=/nonexistent "$watt" run --shell --disk "$disk" --allow-ai echo --ai-command generate \
        watt.wasm -- generate "Reuse add" --output sum.watt --use math.watt --suite checks.watt > "$work/generate"
    PATH=/nonexistent "$watt" run --shell --disk "$disk" --allow-ai echo --ai-command optimize \
        watt.wasm -- optimize src/main.watt --use lib/math.watt > "$work/optimize"
    grep -Fq '"suite":"checks.watt"' "$work/generate"
    grep -Fq '"file":"lib/math.watt"' "$work/optimize"
    # Keep each selection within 1 MiB and check every tool with the
    # disk's own compiler, without a Node host.
    set -- compiler.watt editor.watt shell.watt tools.watt source.watt library.watt
    index_batch bootstrap index.json "$1" "$2" "$3" "$4"
    index_batch bootstrap index-source.json "$5" "$6"
    total=0
    for file in "$@"; do
        bytes=$(wc -c < "bootstrap/$file")
        total=$((total + bytes))
    done
    if [ "$total" -gt 1048576 ]; then
        index_too_large "$@"
    else
        index_batch bootstrap index-complete.json "$@"
    fi
    for operation in generate optimize index.json index-source.json; do
        if [ -f "$work/$operation.first" ]; then
            cmp "$work/$operation.first" "$work/$operation"
        else
            cp "$work/$operation" "$work/$operation.first"
        fi
    done
    shell test checks.watt --impl math.watt > "$work/impl"
    grep -Fx 'PASS test_add#2 (1)' "$work/impl"
    shell test --emit-wasm checks.watt -o checks.wasm
    "$watt" disk cat "$disk" checks.wasm > "$work/checks.wasm"
    "$watt" test "$work/checks.wasm" --target examples/agent/math.watt > "$work/native"
    grep -Fx 'PASS test_add#2 (1)' "$work/native"
    shell cat square.json > "$work/report.json"
    grep -Fq '"test_square"' "$work/report.json"
    shell test --emit-wasm copy.watt -o separate.wasm --report separate.json
    shell test separate.wasm --target square.wasm > "$work/target"
    grep -Fx 'PASS test_square (1)' "$work/target"
    shell cat separate.json > "$work/separate.json"
    cmp "$work/report.json" "$work/separate.json"
    "$watt" disk cat "$disk" square-tests.wasm > "$work/paired.wasm"
    "$watt" disk cat "$disk" separate.wasm > "$work/separate.wasm"
    cmp "$work/paired.wasm" "$work/separate.wasm"
    grep -Fx 'PASS test_square (1)' "$work/session"
    grep -Fx 'PASS test_main (1)' "$work/session"
    grep -Fx 'PASS test_age (1)' "$work/session"
    grep -Fx '8' "$work/session"
    grep -Fx 'Hello world!' "$work/session"
    grep -Fx 'linked.wasm' "$work/session"
    shell cat copy.watt > "$work/copy"
    cmp examples/square/square.watt "$work/copy"
    status=0
    shell check square-tests.wasm bad.wasm > "$work/mutant" || status=$?
    test "$status" = 1
    grep -Fxq 'FAIL test_square (0)' "$work/mutant"
    echo 'PASS mutant rejected'
}

# Compare the guest pins with the exact bytes selected for this batch.
index_batch() (
    dir=$1
    report=$2
    shift 2
    shell index "$@" --json > "$work/$report"
    for file in "$@"; do
        digest=$(sha256sum "$dir/$file")
        grep -Fq "\"$file\":\"${digest%% *}\"" "$work/$report"
    done
)

index_too_large() (
    # The revision covers the entire disk, including non-source files.
    "$watt" disk snapshot "$disk" --paths > "$work/index.before"
    status=0
    shell index "$@" --json > "$work/index.out" 2> "$work/index.err" || status=$?
    test "$status" = 2
    test ! -s "$work/index.out"
    grep -Fq 'workspace exceeds 1 MiB' "$work/index.err"
    "$watt" disk snapshot "$disk" --paths > "$work/index.after"
    cmp "$work/index.before" "$work/index.after"
)

# Keep synthetic files off the two restart paths. Add one byte at a time
# to check the selections immediately below, at and above 1 MiB.
index_boundary() (
    disk="$work/index-limit.wdisk"
    cp "$work/image.wdisk" "$disk"
    printf '%-524288s' '(module (func (export "left")))' > "$work/left.watt"
    printf '%-524287s' '(module (func (export "right")))' > "$work/right.watt"
    test "$(wc -c < "$work/left.watt")" -eq 524288
    test "$(wc -c < "$work/right.watt")" -eq 524287
    "$watt" disk put "$disk" left.watt "$work/left.watt"
    "$watt" disk put "$disk" right.watt "$work/right.watt"
    index_batch "$work" index-limit-minus-one.json left.watt right.watt
    printf ' ' >> "$work/right.watt"
    test "$(wc -c < "$work/right.watt")" -eq 524288
    "$watt" disk put "$disk" right.watt "$work/right.watt"
    index_batch "$work" index-limit.json left.watt right.watt
    printf ' ' >> "$work/right.watt"
    test "$(wc -c < "$work/right.watt")" -eq 524289
    "$watt" disk put "$disk" right.watt "$work/right.watt"
    index_too_large left.watt right.watt
)

disk="$work/image.wdisk"
seed_disk "$disk"
exercise
cp "$disk" "$work/restarted.wdisk"
disk="$work/restarted.wdisk"
exercise
cmp "$work/image.wdisk" "$disk"
index_boundary

disk="$work/tree"
seed_disk --dir "$disk"
exercise
# Reconstruct the tree only from Git's index. No metadata cache is copied.
unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE
git -C "$disk" init -q
git -C "$disk" add -- .
git -C "$disk" checkout-index --all --prefix="$work/checkout/"
disk="$work/checkout"
test "$(shell run linked.wasm)" = 8
exercise
diff -r "$work/tree/files" "$disk/files"
(cd "$work" && sha256sum index.json index-source.json index-limit-minus-one.json index-limit.json)
cp "$work/inputs.sha256" target/mvp2-inputs.sha256
echo "PASS offline guest bootstrap, shell, local linking, suites and both restarts"
