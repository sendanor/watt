# Explicit WebAssembly profile selection

## Native CLI transport

`watt run FILE` defaults to `deterministic`. Explicit
`--wasm-profile deterministic` uses that same path. The ordinary CLI
recognizes `relaxed-simd`, `exceptions`, `memory64` and `gc` but refuses to
authorize them, even when built with the optional feature. It rejects
unknown and repeated selections. Neither a request argument, an environment
variable nor a module can enable a profile.

## Separate local operator entrypoint

Build the companion with
`cargo build --locked --features native-operator-profiles --bin watt-native-profile`.
Keep it private to the authorized operator, for example in a directory
with mode 0700 on Unix. Anyone able to run that executable can select
these profiles. Keep it out of hosted service accounts and untrusted
request handlers. The compile-time binary identity separates entrypoints.
The operating system controls access. Do not share the operator's OS
account with an untrusted request-driven launcher.

The [dispatcher](../src/native_operator.rs) accepts a single explicit operator profile.
Use `run` for direct execution or `profile` for a saved Memory64 module on Linux. It checks the operation before reading input
and binds a single-use grant to the operation, profile and exact bytes.
The [native host](../src/host.rs) validates the exact bytes for that one
profile and starts a fresh engine and store with fuel and memory limits.
No profile implies another. The [typed calls](wasm-features.md#typed-function-references)
in the deterministic profile are also available in the private
[GC operator](gc-native-operator.md). Relaxed SIMD, exceptions and Memory64
continue to exclude them.
A pure run invokes a zero-argument i32 export
(`main` by default) without host imports. There is no fallback, test
verdict reuse, proof, replay, coverage or benchmark transport.

## WebAssembly GC operator profile (WATT-067)

```sh
watt-native-profile run FILE.watt --wasm-profile gc
watt-native-profile run FILE.wasm --wasm-profile gc --invoke main
```

On Linux with procfs, the [GC operator](gc-native-operator.md) compiles
`.wat` and `.watt` sources in memory for one run. Start in the workspace
that contains the entry and every `import-source` dependency. The operator
can also run a saved binary. Both paths require an import-free module.
No test, profile or build output is available under this grant.

## Relaxed SIMD operator profile (WATT-068)

```sh
watt-native-profile run FILE.wasm --wasm-profile relaxed-simd --invoke main
```

This profile accepts only a saved pure module. It permits relaxed results
even when an instruction has several valid outcomes. The
[lane checks](../tests/unit/relaxed_simd.rs) exercise swizzle and Q15.
The selected operation bypasses the ordinary module and result caches even
when the module uses only stable instructions. Ordinary WATT builds can
[emit relaxed instructions](../tests/relaxed-simd/README.md). Running the
result still requires a separate operator grant.

## Memory64 operator profile

```sh
watt-native-profile run FILE.wasm --wasm-profile memory64 --invoke main
```

Use a saved pure module without imports and with at least one memory64
declaration. Memory32 and memory64 may coexist. The validator rejects
table64, shared memory, relaxed SIMD and exceptions. The
[memory64 fixtures](../tests/memory64/README.md) describe the aggregate
byte allowance, address checks and growth behavior.

On Linux, use the separate measurement operation for a raw module.

```sh
watt-native-profile profile FILE.wasm --wasm-profile memory64 --invoke main
```

This operation uses an explicit input grant. No profile permission is
inherited from a previous run. For output and error semantics see the
[measurement checks](../tests/memory64/README.md#native-measurements).

## Standard exception operator profile (WATT-066)

The `exceptions` profile accepts pure source or saved modules. Only this
profile can also run a saved WASI Preview 1 command.

```sh
watt-native-profile run FILE.wat --wasm-profile exceptions --invoke caught
watt-native-profile run FILE.wasm --wasm-profile exceptions --invoke main
watt-native-profile run COMMAND.wasm --wasm-profile exceptions --wasi -- arg
```

The companion compiles source with the existing compiler rooted at the
current workspace. It authorizes only the emitted bytes. The direct WASI
route uses the ordinary Preview 1 import allowlist, fuel, memory and
command deadline. It has no filesystem preopens, disk, shell, child,
Git or AI grants. Arguments after `--` are guest data. The host
distinguishes an uncaught exception from a trap and a WASI process exit.

## Checks and other hosts

Run `cargo test --locked --features native-operator-profiles --test native-operator-profile`
for the [companion and ordinary CLI controls](../tests/native_operator_profile.rs).
The tests cover invalid requests, allowed outcomes, unavailable grants
and rejection of unrelated proposals. The [exception host tests](../tests/unit/exception_native_host.rs)
also check the owning store and trap diagnostics.

WATTLE, Studio, MCP and build workers receive no operator capability.
Any later transport needs a separate reviewed host grant bound to the
operation, engine, profile and immutable input. Keep nested requests
deterministic. Before enabling a new route, verify rejected requests,
isolation, profile-specific results and the absence of deterministic
verdict reuse on that host.

The proposed Studio and MCP field `wasmProfile` would be a closed enum
defaulting to deterministic. An authenticated client could select a
profile but could not authorize it. A trusted controller would select the worker, verify a separate
grant and record the selected profile in the result. No such transport is
enabled here.
