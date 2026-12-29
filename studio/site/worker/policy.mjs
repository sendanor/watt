// Wrap shared modules per request. Only fresh instances receive the grants.
function allowance(env, key, fallback, maximum) {
  const raw = env[key] ?? String(fallback);
  const value = Number(raw);
  if (!/^[0-9]+$/.test(raw) || value < 1 || value > maximum)
    throw Error(`${key} must be an integer from 1 to ${maximum}`);
  return value;
}

export function hostPolicy(modules, env) {
  const caseLimit = allowance(env, "WATT_TEST_CASES", 1024, 0xffffffff);
  const explainLimit = allowance(env, "WATT_EXPLAIN_BYTES", 8192, 0xffffffff);
  const lintLimit = allowance(env, "WATT_LINT_DIAGNOSTICS", 100, 0xffffffff);
  const header = allowance(env, "WATT_LSP_HEADER_BYTES", 8192, 65536);
  const body = allowance(env, "WATT_LSP_BODY_BYTES", 8388608, 8388608);
  // This is operator configuration, never a request or interpreted guest
  // option. The wasm32 runtime can represent at most u32::MAX bytes.
  const key = "WATT_STUDIO_PROGRAM_MEMORY_BYTES";
  const raw = env[key];
  if (raw !== undefined && typeof raw !== "string")
    throw Error(`${key} must be an integer from 1 to 4294967295`);
  const programMemoryBytes = raw === undefined ? undefined : allowance(env, key, 8 << 20, 0xffffffff);
  return {
    ...modules,
    explainReplyBytes: allowance(env, "WATT_EXPLAIN_REPLY_BYTES", 32768, Number.MAX_SAFE_INTEGER),
    compiler: { module: modules.compiler, caseLimit },
    source: { module: modules.source, lintLimit, explainLimit },
    runtime: { module: modules.runtime, caseLimit, lintLimit, header, body, programMemoryBytes },
  };
}

export function runtimeExports(runtime) {
  const vm = new WebAssembly.Instance(runtime.module ?? runtime, {}).exports;
  if (runtime.programMemoryBytes !== undefined) {
    if (typeof vm.set_program_memory_bytes !== "function")
      throw Error("Runtime does not support WATT_STUDIO_PROGRAM_MEMORY_BYTES");
    vm.set_program_memory_bytes(runtime.programMemoryBytes);
  }
  if (runtime.caseLimit) {
    vm.set_test_cases(runtime.caseLimit);
    vm.set_lint_limit(runtime.lintLimit);
    vm.set_lsp_limits(runtime.header, runtime.body);
  }
  return vm;
}
