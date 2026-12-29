# Explicit WebAssembly profile selection (WATT-068)

A requested profile is not permission. The closed request values are
`deterministic` (default when absent), `relaxed-simd` and `exceptions`. Reject unknown,
duplicate or conflicting selections and incompatible operations before loading
input or opening a mutable workspace. No request may derive a selection from
module metadata, source text, the environment or engine defaults.

## Native CLI transport

This delivery parses `watt run FILE --wasm-profile PROFILE`. Explicit
deterministic selection uses the existing native run path. Relaxed selection
is restricted to a saved native `.wasm` with no WASI, disk, host root, shell,
Git or AI grants, and is refused because the ordinary CLI has no independently
established operator capability. Neither a request argument nor an additional
request-supplied flag can create the operator grant. Other commands retain
their ordinary profile and reject this option; proof, replay, result reuse,
benchmark/profile and coverage are not relaxed execution transports.

## Separate local operator entrypoint (candidate)

The optional `native-operator-profiles` Cargo feature builds
`watt-native-profile`. Installation and invocation are controlled by the local
host operator, separately from any ordinary CLI, agent, worker or Studio/MCP
request. Install it only for the authorized local operator, in a private
directory (for example mode 0700 on Unix) with private executable access.
Do not install it in a hosted service account, share the operator's OS account
with an untrusted request-driven launcher, or expose the executable to such a
launcher. Anyone able to execute this binary as the operator could request a
relaxed run; the compiled identity separates entrypoints but is not OS
authentication. The identity is not derived from its filename, argv,
environment or a module, nor does the Cargo feature grant authority to
`watt`. A closed request is still required:

```sh
watt-native-profile run FILE.wasm --wasm-profile relaxed-simd --invoke main
```

This path consumes one in-process authority bound to the exact raw binary and
selected export. It grants no host, disk, WASI, Git or AI capabilities, uses the
existing native memory and fuel budgets, and starts a fresh engine and store.
Even a stable-only module uses this uncached profile when explicitly selected.
The ordinary `watt` executable still refuses relaxed requests even when both
executables are compiled with the feature. Unknown or repeated options and all
other commands are rejected before the input is read. There is no profile
fallback, persistent result reuse, proof, coverage, benchmark or profiling
transport. Additional operator profiles require their own closed variant,
validated authority and engine checks. This candidate is not a public release
or a permission for Studio or MCP; actual native controls require QA.

## Host authority and later transports

Enable relaxed native execution only after its private engine and allowed
result-set controls pass independent QA, and an operator-controlled host
initialization supplies a compatible, non-serializable capability directly
to the trusted dispatcher. The capability is independent of request input,
nonambient and bound to the exact operation, host/engine identity and allowed
profile. The authorization method must be part of the reviewed host trust
boundary, not a path or environment value chosen by the request. The dispatcher
checks both the closed requested profile and the operator grant before
validating/instantiating; if either is missing or incompatible, refuse instead
of retrying under another profile. Use fresh stores, existing fuel and resource
limits, unchanged import grants, and no deterministic artifact/proof/replay
or test verdict reuse, even for an opt-in module with stable instructions.

For MCP/Studio use a closed optional `wasmProfile` enum in the typed operation
schema, defaulting to deterministic. The authenticated request cannot bring its
own host capability or widen it across delegation, child invocations or
another workspace. A trusted controller selects the authorized worker and
binds the profile to immutable operation/engine identity, validates before
dispatch, and carries the selected profile in the result provenance. Unknown
values, incompatible operations, missing capability, and unsupported engines
are explicit errors. WATTLE, C1/C3, Wasmi Studio, remote build workers,
measurement and cache/proof paths stay deterministic until each matching
compiler/validator/engine/report transport and associated rejection controls
are independently accepted. No implicit engine swap or fallback is authorized.

The private native engine pilot and actual positive execution gates are
separate. Parser/denial acceptance alone does not close WATT-068.


## Standard exception operator profile (WATT-066)

The same local operator-only companion also has the closed `exceptions`
profile; it does not authorize relaxed SIMD or any other disabled proposal.
An ordinary `watt` request cannot establish either capability, even if the
optional companion feature is built. No new per-feature executable or public
service is used. Native exception requests accept a pure source or saved
module, or a separately selected saved WASI Preview 1 command:

```sh
watt-native-profile run FILE.wat --wasm-profile exceptions --invoke caught
watt-native-profile run FILE.wasm --wasm-profile exceptions --invoke main
watt-native-profile run COMMAND.wasm --wasm-profile exceptions --wasi -- arg
```

Source compilation is the existing deterministic compiler with the current
workspace as root; only its exact emitted Wasm bytes are authorized for the
fresh exception engine. The direct WASI route executes the exact bytes read
once by the companion, uses the pinned ordinary Preview 1 import allowlist,
fuel, memory and command deadline, but has no filesystem preopens, disk,
shell, child, Git or AI authority. Guest arguments after `--` remain data, not
operator flags. Pure results retain the usual scalar output; WASI exit
status is preserved. Uncaught standard exceptions retain their owning
store's typed signal, not an ordinary trap or a WASI process exit.
The feature remains outside Studio/MCP, WATTLE, ordinary test/coverage,
benchmark/profile and proof/replay until each route is separately reviewed.

Compile-time companion identity is route separation, not OS authentication.
Keep executable access private to the authorized operator as specified above.
The exact 066 private raw and semantic probe sources are retained for
coverage and independent review. This combined delivery needs its own
coordinated native operator acceptance; it does not claim Studio support.
