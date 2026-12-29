# Explicit WebAssembly profile selection (WATT-068)

A requested profile is not permission. The closed request values are
`deterministic` (default when absent) and `relaxed-simd`. Reject unknown,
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
