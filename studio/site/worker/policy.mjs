// Wrap shared modules per request. Only fresh instances receive the grant.
export function casePolicy(modules, raw) {
  if (raw === undefined) return modules;
  const caseLimit = Number(raw);
  if (!/^[0-9]+$/.test(raw) || caseLimit < 1 || caseLimit > 4096)
    throw Error("WATT_TEST_CASES must be an integer from 1 to 4096");
  const wrap = module => ({ module, caseLimit });
  return { ...modules, compiler: wrap(modules.compiler), runtime: wrap(modules.runtime) };
}

export function runtimeExports(runtime) {
  const vm = new WebAssembly.Instance(runtime.module ?? runtime, {}).exports;
  if (runtime.caseLimit) vm.set_test_cases(runtime.caseLimit);
  return vm;
}
