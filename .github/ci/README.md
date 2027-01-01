# Native build and test

Open [WATT native build and test](https://github.com/sendanor/watt/actions/workflows/ci.yml)
and select the push commit. Require six successful native jobs for that same commit
and attempt. A skipped, cancelled, incomplete or missing job leaves the check open.

[The workflow](../workflows/ci.yml) accepts the first attempt of a regular push
to `develop` in the public, non-fork `sendanor/watt` repository (ID 1503826702).
The event, repository, branch, checkout and workflow must agree on the source.
There is no dispatch, PR, tag or chained trigger. A newer eligible push can cancel
older work on the same platform. Each job has 90 minutes. A failure on one platform
leaves the others running.

## Platform checks

| Standard GitHub-hosted runner | Native target | CLI | UX | Disk | Environment | Total |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| `ubuntu-24.04` | `x86_64-unknown-linux-gnu` | 83 | 17 | 23 | 108 | 231 |
| `ubuntu-24.04-arm` | `aarch64-unknown-linux-gnu` | 83 | 17 | 23 | 108 | 231 |
| `macos-15-intel` | `x86_64-apple-darwin` | 81 | 13 | 22 | 108 | 224 |
| `macos-15` | `aarch64-apple-darwin` | 81 | 13 | 22 | 108 | 224 |
| `windows-2025` | `x86_64-pc-windows-msvc` | 80 | 13 | 20 | 107 | 220 |
| `windows-11-arm` | `aarch64-pc-windows-msvc` | 80 | 13 | 20 | 107 | 220 |

[The driver](ci.py) builds `watt` with `cargo build --locked --release --bin watt`.
It runs `cargo test --locked --release --no-fail-fast --test NAME` separately for
`cli`, `ux`, `disk` and `environment`, the four targets of the
[manual platform check](../workflows/validate-platforms.yml). Each command selects
the native target and the same fresh, job-private target directory. Cargo gets a
new home and two build jobs. Libtest and Rayon each use one thread. No cache or
artifact is imported from another run.

Linux includes the service, generation gate, Linux output and disk checks.
Unix also covers invalid OS arguments, special paths, sockets and the review fixture.
These differences come from existing Rust `cfg` conditions. CI runs each complete
target without filters. A nonzero exit, missing or duplicate name, unexpected
status, filtered test, ignored test or incorrect summary fails the job. Review
`INVENTORY` with any test change. Its digests cover sorted full names encoded
as UTF-8, each followed by LF.

Each job checks Python 3.14.11, native Rust 1.98.1 and native Node.js 24.24.0.
The environment suite calls the [bundled adapter](../../bootstrap/agent.md)
through `watt index`. CI checks the Node executable's version, OS and architecture
before the build. It installs no npm packages and disables package manager caching.
Each job preserves fixture line endings and verifies the clean Git SHA-256 checkout. The
[native checks](../../scripts/release/platform_build.py) verify the executable
header and the receipt. The [CLI packer](../../scripts/release/package_cli.py)
checks the dependency notices and produces one temporary native archive. CI checks
every member, then exercises the executable read back from that archive. The smoke
checks include the version, typed build, three named test results, execution
returning 42, preservation of a prior output on invalid input and denied GC execution.

## Evidence and boundaries

The step log and job summary contain a `watt-native-ci-v2` JSON receipt.
Earlier v1 receipts contain no evidence of the Node runtime. Check
the repository and commit, workflow path, workflow revision and file digest,
run URL and attempt, native platform, toolchain, lockfile, suite counts and name
digests, smoke result, binary SHA-256 and archive SHA-256. The receipt digest
covers the indented sorted JSON with a final LF. Binaries and archives stay on
the disposable runner. The workflow uploads no artifacts. The receipt is
unsigned and carries no release authority.

The token starts with no permissions. Only the native job reads repository contents.
Checkout discards credentials. The workflow references no secrets, publishing
environments or private sources. Access to write `develop` remains a trust boundary.
Review changes to the workflow, build scripts and dependencies before they land.
The separate [release workflow](../workflows/release.yml) has its own owner controls.
CI cannot approve tags, publication or the owner's first npm 0.1.0 package.

Keep the full acceptance inventory, special runtime profiles, Rust and WATT coverage
requirements and all 39 pinned offline speed budgets separate. Hosted runner times
provide no benchmark or coverage credit. A release-profile Cargo build only selects
compiler settings.

## Local review

With Python 3.11 or later, PyYAML and actionlint available, run from the project root.

```sh
python3 -B .github/ci/test_ci.py -v
actionlint .github/workflows/ci.yml
```

The tests use synthetic executable headers and mock every external command.
They exercise all six manifests, the real archive format and failure paths.
Only an actual hosted run establishes platform results.
