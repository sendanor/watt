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

The develop path produces test evidence only. It never makes a distribution
archive or uploads binaries. [Owner tag packaging](#owner-tag-packaging) is
a separate, inactive template.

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
Each job preserves fixture line endings and verifies a clean Git SHA-256 checkout.
The [native checks](../../scripts/release/platform_build.py) verify the executable
header. CI uses the [license verifier](../../scripts/release/package_cli.py)
to check the lock, MIT text and dependency notices. On success the driver
exercises the built CLI directly. Smoke checks include the version, typed
build, three named test results, execution returning 42, preservation of a
prior output on invalid input and denied GC execution.

## Evidence and boundaries

The step log and job summary contain a `watt-native-test-v1` JSON receipt.
Older `watt-native-ci-*` receipts cover a different procedure. Check the
repository, commit, workflow path, workflow revision and file digest, run URL
and attempt, native platform, toolchain, lockfile, suite counts and name
digests, harness and test output digests, smoke result and binary SHA-256.
Each harness must appear in the fresh target during its suite. The driver
checks the tested executables again before reporting success. The receipt
digest covers the indented sorted JSON with a final LF. Binaries stay on the
disposable runner. The receipt is unsigned and carries no release authority.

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

## Owner tag packaging

**Inactive.** [The tag template](package-tags.yml) lives outside the workflows
directory. [Its driver](tag_package.py) shares the matrix, locked build, test
inventory and identity checks with develop. No tag currently starts it. Each
native job would build its own binary from the tag and run all four test suites.
It would then assemble one CLI archive and smoke-test its extracted binary.
No download from another workflow is involved.

### Source policy

Use only the first push of a **new lightweight tag** matching
`^refs/tags/v0[.]1[.][1-9][0-9]*$` in the same public repository.
Leave the existing `v0.1.0` and the owner's npm bootstrap untouched. Reject
leading zeros, prereleases, annotated tags, updates, deletions and reruns.
Require the checked-out package version, lock and tested CLI to match.

Require the exact reviewed, protected `main` tip. This excludes historical
ancestors with obsolete workflows and commits present only on develop. Check
the live tag and branch before checkout, before building and before handing
off the artifact. A moved branch invalidates the run. Never move or reuse
a tag to recover a failure.

### Owner prerequisites

1. Require independent reviews on `main`, including workflow and dependency
   changes. Prevent direct or forced pushes and deletion. Confirm all six
   native checks on the intended source. Review the workflow at that commit
   before granting any tag creation rights.
2. Enforce two **active** [tag rulesets](https://docs.github.com/en/repositories/configuring-branches-and-merges-in-your-repository/managing-rulesets/available-rules-for-rulesets)
   for `v0.1.*` with no exclusions. Restrict creation in the first, allowing
   only a verified one-person owner team to bypass that restriction.
   Restrict updates and deletions in the second with **no bypass**, including
   administrators, owners and apps. Verify effective rules and team membership
   with admin visibility. The protected-ref flag alone cannot establish either
   condition. The workflow at a tag cannot protect against its own replacement.
3. Approve public access, retention, storage costs and license scope as
   described below. Keep packaging disabled if any prerequisite is unresolved.
   Activation requires a separate reviewed change placing the template at
   `.github/workflows/package-tags.yml` and updating the inactive-path test.
4. Only after activation, the owner would grant one exact tuple in the
   non-secret repository variable `WATT_CI_PACKAGE_APPROVAL` before creating
   the tag. Its format is
   `refs/tags/v0.1.<patch>@<64 lowercase hex commit>:<numeric actor ID>:<login>`.
   Match the creating user, sender, actor and triggering actor. Clear that
   approval after the attempt. Do not change the release workflow's controls.

### Contents and visibility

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
actionlint .github/workflows/ci.yml .github/ci/package-tags.yml
```

The tests use synthetic executable headers and mock every external command.
They exercise all six manifests, the real archive format and failure paths.
Only an actual hosted run establishes platform results.
