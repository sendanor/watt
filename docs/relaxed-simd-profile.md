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
Git or AI grants, and is currently refused because the CLI has no independently
established operator capability. Neither a request argument nor an additional
request-supplied flag can create the operator grant. Other commands retain
their ordinary profile and reject this option; proof, replay, result reuse,
benchmark/profile and coverage are not relaxed execution transports.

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
