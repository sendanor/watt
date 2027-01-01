# Native checks for owner-approved tags

[WATT verified tag packages](https://github.com/sendanor/watt/actions/workflows/ci.yml)
uses only a tag push filter. No push to develop, main or another branch
starts this workflow. It has no pull request, dispatch or workflow chaining
trigger. The separate manual validation and release workflows are unchanged.

**Leave the owner grant unset until all prerequisites below are verified.**
Without it no native job is eligible. A matching push may still leave a
skipped workflow record. Never count that as a successful build.

## Source and owner controls

[The workflow](../workflows/ci.yml) accepts the first push of a **new protected
lightweight tag** matching `^refs/tags/v0[.]1[.][1-9][0-9]*$` in the public,
non-fork `sendanor/watt` repository (ID 1503826702). Leave the existing
`v0.1.0` and the owner's npm bootstrap untouched. Reject leading zeros,
prereleases, annotated tags, updates, deletions and reruns. The package
version, lock and tested CLI must match the tag.

GitHub [loads the workflow from the event revision](https://docs.github.com/en/actions/concepts/workflows-and-actions/workflows).
Review the exact workflow and source **outside that revision** before granting
permission to tag. Require the exact reviewed, protected `main` tip. This
excludes historical ancestors and commits present only on develop. Check
the live tag and branch before checkout, before building and before handing
off the artifact. A moved branch invalidates the run. Never move or reuse
a tag to recover a failure.

### Owner prerequisites

1. Require independent reviews on `main`, including workflow and dependency
   changes. Prevent direct or forced pushes and deletion. Confirm runner
   access and review host compatibility, including any unresolved Windows
   failures, before granting tag creation rights.
2. Enforce two **active** [tag rulesets](https://docs.github.com/en/repositories/configuring-branches-and-merges-in-your-repository/managing-rulesets/available-rules-for-rulesets)
   for `v0.1.*` with no exclusions. Restrict creation in the first, allowing
   only a verified one-person owner team to bypass that restriction.
   Restrict updates and deletions in the second with **no bypass**, including
   administrators, owners and apps. Verify effective rules and team membership
   with admin visibility. The protected-ref flag alone cannot establish either
   condition. The workflow at a tag cannot protect against its own replacement.
3. Approve public access, retention, storage costs and license scope as
   described below. Do not authorize a tag while any prerequisite is unresolved.
4. Only after review, the owner may grant one exact tuple in the
   non-secret repository variable `WATT_CI_PACKAGE_APPROVAL` before creating
   the tag. Its format is
   `refs/tags/v0.1.<patch>@<64 lowercase hex commit>:<numeric actor ID>:<login>`.
   Match the creating user, sender, actor and triggering actor. Clear that
   approval after the attempt. Do not grant the next version until the
   previous run finishes. Do not change the release workflow's controls.

Each native job has 90 minutes. Its concurrency key includes both the
tag and the platform. Cancellation is disabled and a failure on one runner
leaves the others running. Each runner builds from source and tests its own
executable. No cross-run artifacts or mutable build caches are consumed.

## Platform checks

| Standard GitHub-hosted runner | Native target | CLI | UX | Disk | Environment | Total |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| `ubuntu-24.04` | `x86_64-unknown-linux-gnu` | 83 | 17 | 23 | 108 | 231 |
| `ubuntu-24.04-arm` | `aarch64-unknown-linux-gnu` | 83 | 17 | 23 | 108 | 231 |
| `macos-15-intel` | `x86_64-apple-darwin` | 81 | 13 | 22 | 108 | 224 |
| `macos-15` | `aarch64-apple-darwin` | 81 | 13 | 22 | 108 | 224 |
| `windows-2025` | `x86_64-pc-windows-msvc` | 80 | 13 | 20 | 107 | 220 |
| `windows-11-arm` | `aarch64-pc-windows-msvc` | 80 | 13 | 20 | 107 | 220 |

[The tag driver](tag_package.py) uses [shared native checks](ci.py) and builds `watt` with `cargo build --locked --release --bin watt`.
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
Each job preserves fixture line endings and verifies a clean Git SHA-256 checkout.
The [native checks](../../scripts/release/platform_build.py) verify the executable
header. CI uses the [license verifier](../../scripts/release/package_cli.py)
to check the lock, MIT text and dependency notices. On success the driver
packages the CLI, verifies the archive and exercises the binary read back
from it. Smoke checks include the version, typed
build, three named test results, execution returning 42, preservation of a
prior output on invalid input and denied GC execution.

## Evidence and boundaries

The step log and job summary contain a `watt-tag-package-v1` JSON receipt.
Earlier branch receipts cover a different procedure. Check the
repository, commit, workflow path, workflow revision and file digest, run URL
and attempt, native platform, toolchain, lockfile, suite counts and name
digests, harness and test output digests, smoke result and binary SHA-256.
Each harness must appear in the fresh target during its suite. The driver
checks the tested executables again before reporting success. The receipt
digest covers the indented sorted JSON with a final LF. Only the verified
ZIP leaves the runner as an artifact. The receipt is unsigned and carries
no release authority.

The token starts with no permissions. Only the native job reads repository contents.
Checkout discards credentials. The workflow references no secrets, publishing
environments or private sources. Control of the tag and reviewed main tip is essential.
Review changes to the workflow, build scripts and dependencies before they land.
The separate [release workflow](../workflows/release.yml) has its own owner controls.
CI cannot approve tags, publication or the owner's first npm 0.1.0 package.

Keep the full acceptance inventory, special runtime profiles, Rust and WATT coverage
requirements and all 39 pinned offline speed budgets separate. Hosted runner times
provide no benchmark or coverage credit. A release-profile Cargo build only selects
compiler settings.

## Contents and visibility

The single ZIP per platform, tag, run and attempt contains the native
`.tar.gz`, `receipt.json` and `SHA256SUMS` over the first two files. The archive
contains only `watt` or `watt.exe`, `LICENSE`, `THIRD-PARTY-NOTICES.txt` and
`build.json`. Check the entire gzip stream and canonical tar including padding.
The `watt-tag-package-v1` receipt adds tag, creator, source ref, packer,
archive and member hashes. Match its SHA-256 to the job summary. The upload
uses a single file with no repacking or overwrite. Match the GitHub artifact
ID, URL and SHA-256 against the job output and downloaded ZIP. Require all
six successful jobs from one run and attempt. These are temporary unsigned
test artifacts with no GitHub Release or npm publication.

Treat any uploaded file as public. [Signed-in readers](https://docs.github.com/en/actions/how-tos/manage-workflow-runs/download-workflow-artifacts)
can download individual artifacts even if another job fails. The requested
retention is one day. Expiry or deletion can remove an immutable upload.
Review [storage usage](https://docs.github.com/en/billing/concepts/product-billing/github-actions)
before enabling uploads.

Only the MIT-licensed WATT CLI component is in scope. Exclude Studio, npm
packages, source trees and credentials. The executable includes third-party
code under other licenses documented in its notices. A requirement that
*every dependency* be MIT-only blocks activation. A public Git tag also makes
a source snapshot of the whole repository, including separately licensed
Studio files, available independently of Actions artifacts.

## Local review

With Python 3.11 or later, PyYAML and actionlint available, run from the project root.

```sh
python3 -B -m unittest discover -s .github/ci -p 'test_*.py' -v
actionlint .github/workflows/ci.yml
```

The tests use synthetic executable headers and mock every external command.
They exercise all six manifests, the real archive format and failure paths.
Only an actual hosted run establishes platform results.

## One-time Windows diagnosis for candidate 33504656

[Verify Windows candidate 33504656](../workflows/windows-native.yml) has
only a manual dispatch event. It cannot run on a push, a pull request or
a tag. It has read access to public repository contents and no release
step, package upload, shared cache or connection to another run.

Use it only after independent review of the exact control commit on
`develop`. In Actions, select **Verify Windows candidate 33504656**, choose
**Run workflow**, select `develop` and paste the full lowercase 64-character
**control commit** into the required field. Check the current tip first.
Only run number 1, attempt 1 can execute. A wrong dispatch can consume
this slot. A skipped job, a missing receipt or any failure leaves the
candidate on hold. Never use a release, tag or rerun to fill a missing result.

The driver requires a control commit directly on `aa464010`. In a second
detached checkout it reconstructs the candidate using the reviewed
[patch](windows-33504656.patch). It verifies commit `33504656`, tree
`6465823c` and all 835 file contents before loading any candidate code.
These files never replace the control checkout. Both native Windows
jobs must pass the four full locked release suites above (220 tests per
machine), one additional unit test, eleven editor tests and the native
CLI smoke checks. The summary records the control and source separately.
Verify both job results, the run URL, platform, toolchain, binaries,
inventories and checksums before reviewing a separate integration.
No diagnostic result grants tag, package or release approval.

Run the offline controls with `python3 -B .github/ci/test_windows_native.py`
using PyYAML. They exercise the driver with simulated external commands.
