# Local compatibility gate timing and fixture reuse

By default, `scripts/compat.sh` builds and checks the compiler fixed point,
then supplies verified C3 and C0 shell bytes from that run to
`check-capacity.mjs` and `check-name-resolution.mjs`. Each suite creates its
own disk and runs every control. Running either script by itself still builds
its own C0 shell and C1/C2/C3 compiler. No test outcomes are reused.

Set `WATT_COMPAT_REUSE=0` to force both suites to rebuild independently.
An unset variable and `WATT_COMPAT_REUSE=1` select the default. Any other
explicit value also keeps the independent setup.

On a reserved Linux worker, set `WATT_COMPAT_JOBS=N` to run independent
Node checks concurrently. Leave it unset or use `1` for the serial path.
Choose a positive decimal count within the reserved CPU and memory budget.
The launcher checks the CPU affinity and visible cgroup v2 quotas. It
does not allocate resources. Use a fresh environment without caches or
profiling. Verify the runner first with `python3 -IB scripts/test-compat-jobs.py`
on at least two reserved CPUs.

The four batches follow compiler sealing, fixture publication, the shell
and source builds, and the editor build. Each checker has private temporary
files and separate output. The two boundary suites retain their direct
private directories under the original lock so the same-run ownership
check still applies. Verification waits for both. The launcher emits
results and timing rows in command order, stops dependent work on failure
and reaps siblings before releasing scratch. Parallel rows can overlap.
Use elapsed time for the enclosing run and add CPU seconds separately.
Do not add overlapping durations to estimate elapsed time.

Timing remains optional in either mode. To time a required compatibility
run, choose a new absolute path in a private directory.

```sh
WATT_COMPAT_TIMING_FILE=/absolute/private/new-compat-timing.jsonl scripts/compat.sh
```

Do not repeat an expensive acceptance gate solely to time it.
The timing file is created exclusively, never overwritten or appended across
runs. Each timing row records the original argument vector, working directory, phase,
exit status or signal, monotonic wall time, child user/system CPU and peak RSS.
Each Node row includes the script's child work in its totals. RSS reports
the peak for a waited child or descendant. Simultaneous usage can differ.
Small shell-only comparisons are not timed. No timing is part of the test output.
A lost or incomplete sidecar cannot turn a test failure into a pass and is not
valid timing evidence. Compare all original diagnostics and status separately.

Fixture reuse is confined to the same locked `compat.XXXXXXXX` scratch
invocation. Before compilation the harness pins the executable, standalone
compiler and shell sources and host settings. After the original two guest
builds it compares and seals C2/C3 and the C1 digest. The main WABT validation
still runs. Only then may it build one **C0** shell and share exact verified
bytes with the two boundary suites. Each receives fresh copies in its own
scratch directory and creates its own disk. The shared input is independently
checked again after both suites. When timing is also enabled, that successful
`--verify` appends one `compat-bootstrap-verified` digest record to the same
private sidecar **outside** the disposable scratch. It records exact C0,
compiler/shell sources, C1/C2/C3 and C0-shell hashes and equality/settings checks,
without environment values or raw compiler output. Independent setup, untimed
runs and failed fixture verification produce no such record. Check for one
complete record before evaluating a timed reuse run. It proves input identity.
Always check the final gate status separately. An explicit grant override,
an enabled build or test cache, an unavailable scratch lock or a match for
`import-source` selects independent setup. An artifact or identity mismatch
fails verification. The `check-resource-settings.mjs`
setup and every resource and rejection check remain independent.

## Evidence for the default

The two independent boundary suites execute eight bootstrap commands
(two C0 builds and two guest self-rebuilds each). Reuse replaces these with
one C0 shell build and identity checks on the existing fixed point.

At `0ea9001`, the full opt-in compatibility run passed in 1,590.066 seconds.
Independent review confirmed 389 command records and one verified bootstrap
record. The C0 shell digest began with `7d6aac67`. C2 and C3 matched
(`efecab2b`), and the independent WASI rebuild matched C3. The reviewed
path was integrated in `e313383`. An earlier run at `694abc4` took 1,645.565
seconds with different sources and checks. These timings do not establish
how much time reuse saves.

For independent review, retain the exact candidate/source and C0 SHA, C1 and
C2/C3 digests, shell SHA, configuration, original gate output and sidecar. Verify
all expected successes, rejections, exact artifact comparisons, no changes to
private disk rollback, and unchanged original standalone scripts' fallback.
Use the sidecar to rank the actual minute-scale Node and guest phases before
considering bounded parallel execution or further optimization. Keep all
budgets and probes intact. To check the preparation logic with synthetic inputs,
run the following commands.

```sh
node --test --test-concurrency=1 tests/compat-bootstrap.mjs
PYTHONDONTWRITEBYTECODE=1 python3 tests/compat-timing.py
```
