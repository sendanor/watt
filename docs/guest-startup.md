# Where WATTLE startup time goes

The [external report test](../tests/environment.rs#L4474) compares native and
guest reports for four source layouts. It starts 24 direct shell sessions
and 12 sessions that read commands from standard input. Four scripts must
stop at the first rejection. No session inherits a previous store, disk
mutation, fuel grant or test verdict.

## Compiler selection on 29 December 2026

The [host](../src/host.rs#L1030) can run the compiler as a scoped checker or
as a child of the WATTLE shell. At `7c17283` the checker already used the
bundled engine. At `e91f297` the compiler child can also use it. Both engines
validate modules and enforce fuel and deadlines. The bundled engine asks
Cranelift to spend less time optimizing short-lived tools. It requires the
actual bundled tool bytes or the exact C0 representation before the trusted
final name section. A filename alone cannot identify code on a writable disk.

To run the underlying test in a clean checkout with matching dependencies,
unset both WATT cache directories and run the following command.

```sh
cargo test --locked --test environment -- --exact shared_external_reports_match_native_merges --show-output
```

For the comparison, a private measurement build used the same test body
and selected either host expression from Git in a single diagnostic CLI
(SHA-256 `a1f48306c85c3ef091fa42189f125ef7b0ee065014b1b16356c1a1aabebc9f6e`).
It ran the test once with each expression, old first. Both runs passed.
All 79 commands agreed on arguments, input, output, error stream, status and
disk contents. The times below cover just the 36 WATTLE processes, including
instrumentation.

| Quantity | Before | After |
| --- | ---: | ---: |
| Sum of elapsed times, s | 133.971 | 123.158 |
| CPU time, s | 132.629 | 122.072 |
| Largest single process peak RSS, KiB | 33,236 | 32,928 |
| Module compilations | 102 | 102 |
| Module cache hits | 16 | 16 |
| Fresh instantiations | 118 | 118 |
| Guest transfers | 1,279 | 1,279 |
| Bytes transferred | 34,580 | 34,580 |
| OS block inputs / outputs | 0 / 1,024 | 0 / 1,024 |

The shell invokes child commands inside its own execution interval.
Subtract each nested interval once. The following rows are disjoint.
The first includes process startup, pipe handling, trace output, teardown
and waiting. The measurement cannot isolate OS startup from those costs.

| Phase across 36 processes, ms | Before | After |
| --- | ---: | ---: |
| Outside the measured CLI main function | 285.083 | 277.176 |
| Command entry through preparation for invocation | 133,342.888 | 122,531.401 |
| Invocation excluding launches, transfers and disk callbacks | 29.770 | 30.449 |
| Transfers including their disk accesses | 6.702 | 6.847 |
| Opening, copying, viewing and publishing disks and other disk access | 263.687 | 268.876 |
| Remaining main, launch and command work | 43.319 | 43.617 |

Preparation includes module compilation (132,742.433 and 121,924.266 ms),
engine creation (12.615 and 12.353 ms) and instantiation (28.449 and
28.259 ms). These figures overlap the preparation row. Disk timings include
work on in-memory images. They do not measure storage device throughput.

The compiler child changed engine in 17 sessions. Its compilation time in
those sessions fell from 34.463 to 25.817 s. Their total elapsed time fell
from 71.666 to 62.685 s. The other 19 sessions also varied, from 62.305
to 60.473 s. One pair cannot attribute the entire elapsed difference to
engine selection or predict the duration of a full coverage run.

## Command order and failure checks

Two ordinary CLIs (SHA-256 prefixes `296a32f4` and `ea9dd3be`) ran six
pairs on private copies of the same disk. The inputs covered building
then checking the square example, reversing that order, checking twice,
a failing assertion, and checking and building the compiler source.
Every pair produced the same streams, exit status and exact disk bytes.
The assertion failed with status 2 before the next command. Both orders
used a single compiler compilation and a cache hit in both diagnostic
variants. The [fuel test](../tests/environment.rs#L693) also verifies
that a one-unit compiler grant rejects a check without changing the disk.

The independent cross-role check paired `doc square.watt --json` with
`build square.watt square.wasm` in both orders. The former uses the
scoped checker and the latter a compiler child. Each order reduced compiler
compilations from two to one and total module compilations from four to
three. All five instances remained fresh. Both ordinary CLIs and both
diagnostic variants returned the same 528 bytes and published the same
63-byte module as the only disk change.

## Editor sessions

The [language server](../src/host/loader/editor/protocol.rs#L497) needs
two instances of the same editor module. At `53c4de0` it shares the compiled
module for this session. Each instance still checks for a start section
and receives a fresh linker, store and independent fuel grant.

A separate probe measured initialization, shutdown and exit with the same
driver. Engine creation took 0.425 ms once. After a cold control, two
pairs in opposite orders gave the following medians.

| Editor measurement, ms | Compile twice | Compile once |
| --- | ---: | ---: |
| Module compilation | 647.397 | 395.464 |
| Two instantiations | 0.445 | 0.254 |
| Guest calls | 0.161 | 0.107 |
| In-memory protocol I/O | 0.041 | 0.035 |
| Setup and transcript | 659.957 | 408.794 |

The instances consumed 12,868 and 13,629 fuel units respectively in every
sample. Four additional alternating pairs of fresh native CLI processes
used the same three messages. Median elapsed time changed from 1,162.912
to 879.245 ms, CPU time from 1.147 to 0.867 s and peak RSS from 29,960
to 30,202 KiB. There were no OS block inputs or outputs. All replies
matched byte for byte and the disk remained unchanged. This transcript
does not measure general editor throughput.
