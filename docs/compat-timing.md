# Local compatibility gate timing and fixture reuse

The default `scripts/compat.sh` still independently builds its fixed point and
runs every compatibility control. The separate `check-capacity.mjs` and
`check-name-resolution.mjs` commands still build their own C0 shell and
C1/C2/C3 compiler when run by themselves. There is no test-outcome cache.

For the next **already required** compatibility gate, choose a new absolute,
private evidence file and opt in:

```sh
WATT_COMPAT_TIMING_FILE=/absolute/private/new-compat-timing.jsonl \
WATT_COMPAT_REUSE=1 scripts/compat.sh
```

The switches are independent. Unset `WATT_COMPAT_REUSE` to measure the original
fresh setup. Do not repeat an expensive acceptance gate solely to time it.
The timing file is created exclusively, never overwritten or appended across
runs. Each timing row records the original argument vector, working directory, phase,
exit status or signal, monotonic wall time, child user/system CPU and peak RSS.
The Node rows include the scripts' child work, not separate nested timings; RSS
is a peak for the waited child/descendants, not a simultaneous process-tree sum.
Small shell-only comparisons are not timed. No timing is part of the test output.
A lost or incomplete sidecar cannot turn a test failure into a pass and is not
valid timing evidence. Compare all original diagnostics and status separately.

Fixture reuse is confined to the same locked `compat.XXXXXXXX` scratch
invocation. Before compilation the harness pins the executable, standalone
compiler and shell sources and host settings; after the original two guest
builds it compares and seals C2/C3 and the C1 digest. The main WABT validation
still runs. Only then may it build one **C0** shell and share exact verified
bytes with the two boundary suites. Each receives fresh copies in its own
scratch directory and creates its own disk. The shared input is independently
checked again after both suites. When timing is also enabled, that successful
`--verify` appends one `compat-bootstrap-verified` digest record to the same
private sidecar **outside** the disposable scratch. It records exact C0,
compiler/shell sources, C1/C2/C3 and C0-shell hashes and equality/settings checks,
not environment values or raw compiler output. Standalone/default runs and
failed fixture verification produce no such record. A missing, unsafe or
incomplete evidence append cannot establish accepted reuse; check that the
record is present before evaluating timing. It is an input-identity proof,
not a verdict for the entire compatibility gate. An ambient grant override, an enabled build
or test cache, an unavailable owned lock or unfamiliar source imports selects
the original setup. An artifact or identity mismatch cannot be accepted as a
reuse hit. The `check-resource-settings.mjs` setup and every resource/negative
control are independent and unchanged.

The two boundary suites originally execute eight bootstrap compiler commands
(two C0 builds and two guest self-rebuilds each). Enabled same-run reuse removes
seven redundant compiler invocations, adding one C0 shell build plus identity
checks to the already-existing fixed-point commands. Their elapsed savings and
any reduction in the overall gate are **not yet measured**.

Independent acceptance: retain the exact candidate/source and C0 SHA, C1 and
C2/C3 digests, shell SHA, configuration, original gate output and sidecar; verify
all expected successes, rejections, exact artifact comparisons, no changes to
private disk rollback, and unchanged original standalone scripts' fallback.
Use the sidecar to rank the actual minute-scale Node and guest phases before
considering bounded parallel execution or further optimization. Once an
independent reviewer accepts the real opt-in gate and its exact evidence,
make same-run reuse the main compat default in a separate reviewed change.
Keep standalone commands independent and retain the original fallback. No
relaxed budgets or removed probes. The synthetic preparation checks are:

```sh
node --test --test-concurrency=1 tests/compat-bootstrap.mjs
PYTHONDONTWRITEBYTECODE=1 python3 tests/compat-timing.py
```
