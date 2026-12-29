// The boundary suites exercise the documented defaults unless a test
// explicitly overrides one. Keep the parent process and its WATT path intact.
export const defaultHostEnv = { ...process.env }
for (const key of [
  "WATT_COMMAND_FUEL", "WATT_COMMAND_TIMEOUT_MS", "WATT_COMPILER_FUEL", "WATT_COMPILER_TIMEOUT_MS",
  "WATT_SHELL_LAUNCHES",
  "WATT_MEMORY_BYTES", "WATT_TABLE_ELEMENTS", "WATT_RUN_FUEL", "WATT_TEST_FUEL", "WATT_TEST_CASES",
  "WATT_PROFILE_FUEL", "WATT_PROFILE_DRIVER_FUEL", "WATT_PROFILE_PERIOD_US", "WATT_PROFILE_TICKS",
  "WATT_BENCH_FUEL", "WATT_BENCH_SETUP_FUEL", "WATT_BENCH_RECHECK_FUEL", "WATT_BENCH_RESULT_BYTES",
]) {
  delete defaultHostEnv[key]
}
