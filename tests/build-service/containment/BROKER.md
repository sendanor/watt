# Supervised build and broker restart proof

The [operator test](broker-proof.rs) sits outside ordinary Cargo discovery.
It has an ignored entry point and a required explicit opt-in. The
[fixture](broker_fixture.rs) uses the real local broker, shared ledger,
private journal, cooperative gate and sealed products. This proof targets a
cooperative build host with an enforced **dedicated service volume**. It
does not establish smaller per-job quotas on a shared filesystem, allow
untrusted native programs, recover a crashed process or expose a new command.

## Provision the proof

Obtain explicit approval for this worker, its storage and the physical host
reservation. Keep the existing host lock and the same mount namespace.
Reserve the controller, manager helpers and one gate with its compiler at
a time. Exclude all other writers to the project, tools and service volume.
Refuse the run if the operator cannot establish this isolation. Use Linux
with the [cooperative Rust supervisor prerequisites](README.md) and a
controller running inside its own capped service unit.

Use the [private operator configuration](../../../docs/build-tools.md) with
a provisioned ledger and epoch. Set `WATT_BROKER_CONFIG` to the canonical
absolute path of this mode-0600 file in a private directory. Use these
settings and retain the original configuration for the whole run.

- Grant build, read and cancel only. Require immutable source and no saved
  test. Reserve at least three jobs, at least 60 seconds per job and exactly
  65536 output bytes. Use the exact worker CPU set as the launching thread's
  affinity. Each transient unit uses a 50% CPU quota, the configured worker
  memory and host task request, a 60 s runtime and 1.5 s stop limit.
- Configure `admission.host.service_unit`. The proof verifies live controls
  and checks the volume's **total** capacity against `volume_bytes`, bounded
  by the approved host budget. Free space alone never qualifies. Allow space
  for the sealed CLI, source, ledger, journal and retained products as well
  as the active worker. Keep the scratch and profile roots empty.
- Set `WATT_BROKER_JOURNAL` and `WATT_BROKER_PRODUCTS` to separate fresh
  mode-0700 directories on the same approved mount. Use fresh private output storage. Keep the journal,
  ledger, tools, source, output and worker paths disjoint.
- Set `WATT_SYSTEMCTL`, `WATT_SYSTEMD_RUN`, `WATT_BUILD_CLI` and `WATT_GATE`
  to the canonical approved executables, each with a matching variable
  ending in `_SHA256`. The CLI is the ordinary uninstrumented executable.
  Build the gate from [proof.rs](proof.rs) with the same compile-time CLI
  pins as in the optional gated source build instructions.

Prepare the two source files below **before** sealing the source directory.
Run the reference commands inside a separate approved private workspace.
Pin the accepted module's independently verified SHA-256 as lowercase hex
in `WATT_BROKER_MODULE_SHA256` and confirm that its exported main returns 42.

```sh
printf '%s' '(module (func (export "main") (result i32) i32.const 42))' > accept.watt
printf '%s' '(module (func (result i32) f32.const 0))' > reject.watt
"$WATT_BUILD_CLI" build ./accept.watt --root . --no-cache -o reference.wasm
"$WATT_BUILD_CLI" run reference.wasm
sha256sum reference.wasm
```

## Explicit operator run

Build the standalone test with the matching locked native unit build's
Rust compiler, edition 2021, `--test`, dependency search path, exact
`--extern` artifacts, build-script output and Cargo environment. Use
`tests/build-service/containment/broker-proof.rs` in place of the ordinary
unit root. Give the output its own path in `BROKER_PROOF`. Check that the
exact name below occurs once in its test inventory. Clear cache overrides
and run only that name on the approved host.

```sh
"$BROKER_PROOF" --list --ignored --exact supervised_build_restart_on_verified_volume
WATT_BROKER_PROOF=1 "$BROKER_PROOF" --ignored --exact \
  supervised_build_restart_on_verified_volume --nocapture --test-threads=1
```

Require one executed test, zero failures and exit zero. The test checks a
queued cancellation, a successful source build and a rejected build with
exit 2 and no module. It checks the original terminal identities, removed
scratch and empty profile directories, exact generation retirement receipts
and rejected access with the previous session. It drops the original broker,
reopens the journal and compares every restored receipt and artifact byte
under a fresh read grant. The reader cannot install a result. Retain the
private evidence, all pins and exact test output for independent review.
An interrupted proof or an unmet prerequisite cannot count as success.
Never reset an unsettled ledger or reuse the test's private directories.
