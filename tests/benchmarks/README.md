# WATT benchmark corpus

Use this directory for both the article and Circuit Lab. The entry point is
`corpus.py`. The two consumers produce reports. Neither owns a second runner.
[The manifest](manifest.json) names the workload, input, source, oracle and reason
for inclusion. [Source digests](sources.sha256) cover the harness and local inputs.
The original ZIPs are immutable evidence. Never run their drivers as part of this suite.

## Publication scope

| Profile | Measured operation | Comparison |
| --- | --- | --- |
| published24 | One call per batch, four arguments, seeded return value | C0 and Blood 0.0.25, Node 26.14.0 and Bun 1.4.4 |
| edit | Source replacement to correct feedback in a persistent Node 24.24.0 worker | C0, Blood 0.0.26, C, Rust and Go, each on one and two logical CPUs, ZFS and tmpfs separately |

The fixed WATT revision is dd29455e. The benchmark sources come from c750b24c.
A new checkout can have a different compiler.watt. The checker reads the historical
blob from Git when necessary and records both hashes. A current compiler needs its
own evidence. No historical timing establishes that a later compiler passed.

### Check existing evidence first

From this directory, use Python 3.11+ and Node 24. The check regenerates fixtures,
assembles source text and validates expected values. It never invokes a compiler
or runs a Wasm benchmark. Use a full clone when verifying older compiler sources.

```sh
python3 -B corpus.py check
python3 -B corpus.py check --targets "$FIXTURES" --evidence "$RESULTS"
python3 -B corpus.py plan published24
python3 -B corpus.py plan edit --storage tmpfs
```

RESULTS is WATT-nix-results.zip. FIXTURES is a directory matching
[targets.sha256](targets.sha256) or WATT-dd29455e-testikartta.zip. Only the listed
target files are read. The publication edit run needs just the 05-feedback entries.
The receipt check validates recorded module hashes, controls, sample gates, arm
order and direct elapsed times. With fixtures it also reconstructs every edit and
checks its source digest. A dry dispatch reads recorded replies. This does not
exercise new live builds. Keep all excluded samples with the archive.

### Fresh runs only in an authorized quiet window

Use the exact Linux tool binaries in the manifest, including the original loader
setup. Hashes of patched executables can depend on installation paths. Set PATH
to the pinned Node 24 and offline build tools. Supply a fresh output directory
outside the checkout. The caller owns the host lock, placement, load monitor and
interruption log. These commands do not acquire a host reservation.

```sh
taskset -c 6 python3 -B corpus.py run published24 --watt "$WATT" --runtime "$NODE26" --bun "$BUN" --out "$NEW"
taskset -c 6,8 python3 -B corpus.py run edit --watt "$WATT" --targets "$FIXTURES" --storage zfs --out "$DISK"
```

For one CPU use 6. For tmpfs provide a fresh tmpfs output and select tmpfs.
Check actual affinity and filesystem before interpreting a receipt. Use both
engines together to alternate the starting engine. A single engine run is a
diagnostic. Do not rank any flagged session or any run without a host audit.

The six upstream tasks use the same fixtures, return semantics and modules on
both engines. The primary pair is the first two source IDs before rotation.
Five use combined-off. BLAKE3 uses four-off on both engines. Keep every alternate,
including regressions. Use each distinct binary once per task, engine and setting.
The auto/off builds match byte for byte for all four full variants. The separate
schedule profile delegates to the existing tests/interleave driver. Lint suggests
interleaving by default. Compiler reordering requires explicit opt-in.

initMs covers synchronous module construction, import checks and instantiation.
firstMs includes the first call and conversion to an unsigned result. Neither
includes reading the file or starting the process. Report both separately from the six warmups and 24
measured batches. Divide by the pass count, then take the median of three session
medians. Keep the paired observations. Withhold a session for any measured batch
below 25 ms or a median tenfold scaling ratio outside 8.5–11.5. Inputs are
resident. File reads and answer checks are outside the timed call.

The edit profile keeps check and build projects separate. Report the first project
observation, no-op cache hit, type error, wrong result and repair separately.
A good edit starts timing just after replacement. Use to_full_ns directly for ten
sessions. The first 26 cases include an over-limit field at case 20. The remaining
59,066 complete the suite with 46,869 total rejections. Disk runs also test stale
production output and time resident calls, dropping three warmups before six batches.
There are 515 disk commands and 510 tmpfs commands per CPU setting. Scalar C, Rust
and Go source and explicit SIMD in Blood and WATT describe implementation choices.
Clang permits SIMD. Initial project state does not imply a cold OS cache.

## Separate questions

The 881,124-byte file has three answers. Strict counting packs rows and fields
as 77313706385301. The upstream counter mixes them to 17577162451458092539.
The span checksum is 13248063396657084256. Never substitute one for another.
The reference for upstream dialect compatibility is Blood's original binary.
The strict grammar has its own independent oracle.

Inventory-only profiles are visible via plan and blocked from run pending review.
They are outside the article's comparison.

* features records 36 probes rather than 36 performance sessions.
* strict covers 19 scanner implementations. parity compares generated code for
  the same six sources across C0, C1 and C3. Reuse artifacts by hash.
* portable11 covers seven input distributions. paired21 uses five C1 pairs
  and 21 measured batches. The CSV and JSON pairs use different Blood modules.
  Sharing one binary on other tasks does not make the pair equivalent.
* open_reports lists unverified peak memory, compiler bootstrap timing and
  native, WATTLE and Studio tool reports. Do not infer them from runtime data.

## Provenance and review

Keep the Blood MIT notice with the published module and source and the noble
license with its independent reference. The notices directory preserves fixture
attribution. Source redistribution rights for the external target set still
need review. No target code from that set is vendored here. After clearance,
move approved fixtures under their existing IDs and hashes. Do not import old
runners. The Go checker is a target dependency. Review inputs before running.

Dev and QA own integration. Circuit Lab should independently inspect the raw
receipts and compare the two tables. Reuse accepted receipts for unchanged
inputs, binaries, semantics and timing boundaries. If any change affects a claim,
isolate the affected comparison and retain both records.
The vendored noble utils.js has one trailing space removed on line 103.
