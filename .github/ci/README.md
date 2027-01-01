# Native checks for owner-approved tags

## Automatic develop tag tests

[WATT develop tag tests](../workflows/tag-test.yml) starts on creation of a
protected lightweight tag such as `v0.1.1` at the reviewed `develop` tip.
The patch number must be a positive decimal integer without leading zeros.
A branch push, pull request or manual dispatch cannot start this workflow.
It runs six native builds, the [platform checks](#platform-checks) and CLI
smoke tests. Windows runs 12 additional cases on each architecture. Test
logs and job summaries stay on GitHub. There is no package, artifact upload,
release, publishing credential or per-run approval field in this workflow.

### Before the first tag

1. An administrator must enable two **Active** repository tag rulesets in
   [Settings → Rules → Rulesets](https://docs.github.com/en/repositories/configuring-branches-and-merges-in-your-repository/managing-rulesets/creating-rulesets-for-a-repository).
   Target `v0.1.*` without exclusions in both. The first restricts creation.
   Allow only the designated owner, for example through a verified single-member
   owner team, to bypass creation. The second restricts updates and deletions
   with an **empty bypass list**, including for administrators and apps.
   Preserve any broader `v*` release protections and check all overlapping rules.
2. Verify the effective bypass lists and team membership with administrator
   access. The [test driver](tag_test.py) checks the protected-ref flag and
   the public ruleset definitions before building. It requires separate active
   creation and immutability rules with no exclusions and an explicit
   `refs/tags/v0.1.*` or `refs/tags/v*` inclusion. A failed public lookup blocks
   testing. GitHub [hides bypass lists from read-only clients](https://docs.github.com/en/rest/repos/rules#get-a-repository-ruleset).
   Public checks alone cannot prove who has bypass rights.
3. Review the exact public `develop` commit, including its workflow, dependencies
   and build scripts, before permitting the owner to tag it. GitHub [loads the
   workflow from the event revision](https://docs.github.com/en/actions/concepts/workflows-and-actions/workflows).
   A workflow cannot defend against its own replacement. Verify the version
   in `Cargo.toml`, the root `watt` entry in `Cargo.lock` and the WATTLE shell.
   Keep the separate package grant unset for build and test alone.

### Verify a tagged revision

After explicit authorization, the owner creates **one new lightweight tag**
on that exact current commit. Check for an existing tag or run first. Never
move, delete or reuse a tag to recover a failure. The [test run](https://github.com/sendanor/watt/actions/workflows/tag-test.yml)
requires the creation event, matching sender and actor, first attempt and
exact workflow SHA. Before checkout, before building and after testing, the
raw tag ref and live develop head must both equal the event SHA. Only that
SHA is checked out. A different develop head makes the result `STALE`.
An annotated tag, changed or missing tag, version mismatch or incomplete
evidence cannot pass.

Each job records a `watt-develop-tag-tests-v1` receipt for its exact commit,
tree, workflow, actor, ruleset IDs, host, toolchains, CLI, test harnesses and
results. Require all six matching summaries from the same attempt and
[compare the live refs again](#read-a-result) when using the result.
A successful test is never permission to publish.

## Optional packages from protected main

[WATT verified tag packages](https://github.com/sendanor/watt/actions/workflows/ci.yml)
is an independent packaging workflow. Leave `WATT_CI_PACKAGE_APPROVAL`
unset for test-only tags. A skipped **package** record is expected in that
case. It has no bearing on the separate develop tests. The remaining
approval requirements in this section apply only to package uploads.

[The workflow](../workflows/ci.yml) accepts the first push of a **new protected
lightweight tag** matching `^refs/tags/v0[.]1[.][1-9][0-9]*$` in the public,
non-fork `sendanor/watt` repository (ID 1503826702). Leave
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

The totals cover the four complete integration targets. The automatic
[development checks](windows_native.py) also require one workspace-depth unit
test and eleven exact editor cases on each Windows host, for 232 in total.
The optional [package driver](tag_package.py) keeps its separate inventory.
Both use [shared native checks](ci.py) with
`cargo build --locked --release --bin watt`. Each runs `cargo test --locked --release --no-fail-fast --test NAME` separately for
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
header. Development tag tests exercise the built executable directly.
Only the optional package workflow uses the [license verifier](../../scripts/release/package_cli.py)
to check the lock, MIT text and dependency notices. On success the package driver
packages the CLI, verifies the archive and exercises the binary read back
from it. Smoke checks include the version, typed
build, three named test results, execution returning 42, preservation of a
prior output on invalid input and denied GC execution.

## Evidence and boundaries

The package job records a `watt-tag-package-v1` JSON receipt. The development
test job records its own `watt-develop-tag-tests-v1` receipt.
Earlier branch receipts cover a different procedure. Check the
repository, commit, workflow path, workflow revision and file digest, run URL
and attempt, native platform, toolchain, lockfile, suite counts and name
digests, harness and test output digests, smoke result and binary SHA-256.
Each harness must appear in the fresh target during its suite. The driver
checks the tested executables again before reporting success. The receipt
digest covers the indented sorted JSON with a final LF. Only the optional package
workflow can upload a verified ZIP. The receipt is unsigned and carries
no release authority.

The token starts with no permissions. Only the native job reads repository contents.
Checkout discards credentials. The workflow references no secrets, publishing
environments or private sources. Review the branch tip required by each workflow.
Review changes to the workflow, build scripts and dependencies before they land.
The separate [release workflow](../workflows/release.yml) has its own owner controls.
CI cannot approve tags, publication or the owner's first npm 0.1.0 package.

Keep the full acceptance inventory, special runtime profiles, Rust and WATT coverage
requirements and all 39 pinned offline speed budgets separate. Hosted runner times
provide no benchmark or coverage credit. A release-profile Cargo build only selects
compiler settings.

## Optional package contents and visibility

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
actionlint .github/workflows/*.yml
```

The tests use synthetic executable headers and simulate the external services and builds.
They exercise all six manifests, the real archive format and failure paths.
Only an actual hosted run establishes platform results.

## Manual develop validation

Use **Actions → Verify Windows on develop → Run workflow** and select
`develop`. There are no source inputs. Check the existing runs first to
avoid duplicate work. The [Windows workflow](../workflows/windows-native.yml)
uses native `windows-2025` and `windows-11-arm` runners. Each runs the full
220 checks above, one workspace-depth unit test, eleven editor tests and
the native CLI smoke checks. Missing, filtered or repeated cases in a full
suite fail validation. Supplemental selectors are exact and checked by name.

The separate [Validate WATT CLI and WATTLE](../workflows/validate-platforms.yml)
workflow retains the four unfiltered integration targets in one locked release
command on `macos-latest` and `windows-latest`. It does not replace the two
Windows architecture checks. Neither manual workflow runs on a branch push,
PR or tag. Both have read-only contents access and no packaging or publication
steps. Version tags retain their own exact source and approval requirements.

Both workflows require the first attempt of a manual dispatch from the
public repository’s default branch, `refs/heads/develop`. The event SHA
and workflow SHA must match. The [shared guard](develop.py) checks the
public branch before testing and at the end. There is also a live check
before the single checkout of the event SHA. No step checks out a newer
commit to replace a queued one. The guard checks the Git tree, every
tracked file and the clean checkout before and after the tests.

## Read a result

A job can report `CASES_PASSED_AT_SHA` only for the recorded commit and tree.
A different observed tip means `STALE`. A failed, skipped or missing check,
an unavailable ref or an incomplete receipt leaves validation on hold.
A completed GitHub run is historical. It cannot change when the branch moves.
Immediately before using a result, run this read-only check from a checkout
with Python 3.14 and Git, replacing `RUN_ID` with the numeric Actions run ID.

```sh
python3 -IBS .github/ci/check_develop.py RUN_ID
```

[The checker](check_develop.py) reads GitHub’s run and job metadata and the
live public develop ref. For a development tag it also requires the exact live
lightweight tag and all six native jobs. It reports the event commit and tree, exits unsuccessfully
on a mismatch, and never starts a run. A current ref is a point-in-time
observation. It cannot detect a change that was reverted between checks.
Verify every original job summary and its SHA-256 digest independently.
Match the run URL, event, ref, attempt, source, tree, inventory, workflow
and test results. For Windows also verify both machine identities, the
six harnesses, CLI, toolchains and smoke evidence. A status check alone
cannot approve a product, coverage, a timing comparison or a release.
For a moved branch, report the actual tested SHA as historical. Validate a new revision
with a separately authorized new event.

Run `python3 -B .github/ci/test_windows_native.py` with PyYAML for offline
controls. These use a local Git fixture and simulated native commands.
