# Native tests and GitHub releases

## Automatic develop tag tests

[WATT develop tag tests](../workflows/tag-test.yml) starts when the owner
creates a protected lightweight tag such as `v0.1.1` on a reviewed commit
from `develop`. The patch number must be positive with no leading zeros.
Only the public `sendanor/watt` repository (ID 1503826702) qualifies.
A develop push, pull request or manual dispatch cannot start this workflow.

Each of the [six native jobs](#platform-checks) builds once, tests its own
CLI, packages those same bytes, tests the packaged CLI and retains one
verified ZIP for seven days. Only a separate [owner promotion](#promotion-to-main)
can publish the original CLI archives on GitHub. Neither stage publishes to npm.

### Before the first tag

1. An administrator must enable two **Active** repository tag rulesets in
   [Settings → Rules → Rulesets](https://docs.github.com/en/repositories/configuring-branches-and-merges-in-your-repository/managing-rulesets/creating-rulesets-for-a-repository).
   Target `v0.1.*` without exclusions in both. The first restricts creation.
   Allow only the designated owner, for example through a verified single-member
   owner team, to bypass creation. The second restricts updates and deletions
   with an **empty bypass list**, including for administrators and apps.
   Preserve any broader `v*` release protections and check all overlapping rules.
2. Verify effective bypass rights and team membership with administrator access.
   The [test driver](tag_test.py) checks the protected-ref flag and the public
   rule definitions. It requires separate active creation and immutability rules
   with no exclusions and an explicit `refs/tags/v0.1.*` or `refs/tags/v*`
   inclusion. Missing public evidence blocks the job. GitHub [hides bypass lists
   from read-only clients](https://docs.github.com/en/rest/repos/rules#get-a-repository-ruleset).
3. Review the exact public `develop` commit, workflows, tests and dependencies
   independently. GitHub [uses the workflow at the event revision](https://docs.github.com/en/actions/concepts/workflows-and-actions/workflows).
   A workflow cannot prevent its own replacement. Check the version in
   `Cargo.toml`, the root `watt` entry in `Cargo.lock` and the WATTLE shell.
4. Review [visibility and retention](#artifact-policy)
   **before** tagging. Verify that protected `main` permits an authorized,
   independently reviewed fast-forward from its current commit. Restrict
   updates to the designated maintainer, prevent force pushes and deletion,
   and verify all applicable bypasses. If the branch requires a new merge,
   squash or rebase commit, stop. Keep branch protections in place.
5. Check existing runs. Use the tag run alone for a version undergoing
   promotion. Avoid a manual Windows run for the same change.

### Verify a tagged revision

After explicit authorization, the owner creates **one new lightweight tag**
pointing directly to the reviewed commit. Record its full SHA and tree.
The [tag workflow](https://github.com/sendanor/watt/actions/workflows/tag-test.yml)
requires a new tag, matching actor and sender and identical event and
workflow SHAs. Each runner checks the raw tag against that SHA before
checkout, before building, after tests and packaging, and after upload.
Missing, moved or annotated tags, version mismatches and incomplete results
block verification. Only the [capacity exception](#one-unassigned-mac) can
admit a second attempt.

The [raw tag reader](tag_refs.py) invokes Git anonymously over HTTPS in an
empty directory, without redirects or inherited Git configuration. Before
checkout, the workflow carries the same code and uses the runner's Python 3.
The policy test compares that copy byte for byte. The result reader and the
joint tag and main check use the same lookup.

Each observation has a 65-second budget. If Git times out after 30 seconds,
the reader allows up to two seconds to confirm termination and drain both
pipes. Only a confirmed timeout with zero bytes on **both** streams allows
one more identical lookup after one second. A Git error, a partial response,
a changed ref or an uncertain shutdown stops verification. This never repeats
the build or tests. The packaged smoke test uses a temporary archive. The
final ZIP requires a successful post-test check, and a failed post-upload
check prevents promotion even if GitHub already holds the ZIP.

Each runner first checks the [repository ruleset list](https://docs.github.com/en/rest/repos/rules#get-all-repository-rulesets)
and [individual rulesets](https://docs.github.com/en/rest/repos/rules#get-a-repository-ruleset)
with the read-only [job token](https://docs.github.com/en/actions/concepts/security/github_token).
Both endpoints require only the built-in metadata read permission. A separate
step passes the two public rule IDs and a digest bound to this event, actor,
commit, workflow, attempt and platform to the native step. The token stays out
of Git, build and test commands, step outputs and receipts. The main reviewer
uses its own job token for both ruleset checks.

Ruleset reads use direct HTTPS GETs to the fixed repository on `api.github.com`.
There is no redirect, proxy lookup or anonymous fallback. Incomplete pages,
conflicting rules, ordinary permission errors and missing evidence fail closed.
Only transient transport errors, selected server errors and [rate limits](https://docs.github.com/en/rest/using-the-rest-api/rate-limits-for-the-rest-api#exceeding-the-rate-limit)
permit retries. The reader shares two retries and 65 seconds of total waiting
across the ruleset requests. It honors the longer server delay, waits at least
60 seconds for an unqualified HTTP 429 and stops if the required wait exceeds
the remaining budget. An API retry never repeats a build, test or workflow.

Each runner checks out only the event SHA with [full history](https://github.com/actions/checkout/tree/3d3c42e5aac5ba805825da76410c181273ba90b1).
Before building, it reads `refs/remotes/origin/develop` once from that fetch
and uses [git merge-base --is-ancestor](https://git-scm.com/docs/git-merge-base)
to prove that the tagged commit belongs to that history. Missing or shallow
history and unrelated commits fail the check. The owner still reviews the
selected revision. Ancestry alone cannot establish that review.

Development and synchronization continue normally. For example, if the
owner tags A, one runner can see develop at B and another at C. Both build A
if A is in both histories. Each receipt records its own observation. Only A
receives test results. Later advances to D cannot invalidate those results
or substitute D as the promotion source.

Job concurrency is per tag and platform. Six 90-minute jobs can run in
parallel. A failure leaves the other jobs running. Both manual checks and
the automatic tag workflow share a workflow concurrency group keyed by
commit. GitHub serializes these runs for the same SHA. This does not prevent
a later duplicate request. Check the queue before choosing a single path.

## Artifact policy

Treat uploaded files as public. [Signed-in readers](https://docs.github.com/en/actions/how-tos/manage-workflow-runs/download-workflow-artifacts)
can download individual packages even if a different job fails. Review
license scope, [storage costs](https://docs.github.com/en/billing/concepts/product-billing/github-actions)
and access before tagging. The reviewed policy `public-cli-7d-v1` is part
of the source in both workflows. No repository variable, custom token or
per-run input is needed. A different or absent policy blocks the job.
A skipped upload or missing binding blocks validation.

Each successful job retains one ZIP named `watt-ci-vVERSION-RUN_ID-ATTEMPT-PLATFORM.zip`.
The attempt is `1` for every original success. Only the replacement Mac can use `2`.
It contains a deterministic CLI tarball, a separate `receipt.json` and
`SHA256SUMS` for both. The tarball contains only the executable, `LICENSE`,
`THIRD-PARTY-NOTICES.txt` and `build.json`. The [packer](tag_package.py)
fixes file order, times and modes. The same tested bytes and metadata yield
the same package under the pinned tools. The receipt includes run-specific
timestamps. Independent builds need separate verification of reproducibility.
The ZIP and uncompressed tar are each limited to 64 MiB. The receipt limit is
128 KiB. Upload is by single file, without repacking or overwrite. A final step
compares GitHub's artifact URL and SHA-256 with the expected run and local
bytes, recording the immutable artifact ID and digest in the job steps.

The MIT-licensed WATT CLI contains third-party code under licenses listed in
its notices. If every dependency must be MIT-only, do not tag.
The packages exclude Studio, npm packages, source trees and credentials.
Public Git tags still expose the repository snapshot, including separately
licensed Studio sources, independently of Actions uploads.

Retention is **seven days**. Finish review before the earliest expiry
across all six uploads. The main checker enforces the earlier of the service
expiry and 604,800 seconds after each upload. Record each ZIP size in bytes
and the combined total from the first real [result check](#read-a-result).
The main receipt independently records all six sizes and `total_zip_bytes`.
Do not start a build to estimate storage.

A failed job, deletion, expiry or incomplete evidence blocks promotion.
Never move or recreate a tag, replay the whole run, substitute a new build or combine
runs. Preserve the failure, resolve the cause and obtain owner approval for
the next unused patch version after a new review. If seven days cannot cover
review, defer tagging and review a new retention policy first.
Longer retention increases exposure and storage. For restricted distribution
require separate approval of private immutable storage, retrieval controls
and original ID and digest preservation.

## One unassigned Mac

This procedure applies only to tags whose own workflow already includes this
check. **Do not retry v0.1.3.** Its original workflow accepts only attempt 1.
The [v0.1.4 Intel Mac](https://github.com/sendanor/watt/actions/runs/53222863199/job/164817469158#step:7:840)
ran its tests before the tag lookup timed out, so it is also ineligible.
GitHub [reuses the original event SHA and ref](https://docs.github.com/en/actions/how-tos/manage-workflow-runs/re-run-workflows-and-jobs).
Ordinary development can continue.

1. Keep the failed first attempt and its exact tag, run ID and evidence.
   The other five jobs must have succeeded with five distinct, unexpired ZIP
   IDs and matching digests. Only `Build and test on macos-arm64` on
   `macos-15` may have been cancelled. Confirm zero steps, both runner IDs
   zero, both runner names empty, a 900-second wait and GitHub's two notices
   for failure to acquire a hosted runner and ARM Mac capacity. Any executed
   step, unclear history, other failure or expired upload ends this procedure.
2. Only the original owner `thejhh` (ID `905840`) may request attempt 2.
   In that same Actions run select **Re-run job** for that individual Mac
   only. Never select all jobs or all failed jobs. There is no automatic
   retry and no third attempt. A failed admission consumes the opportunity.
3. Before any native command, [the verifier](capacity.py) checks the owner
   and triggering actor, both attempts, the original GitHub Actions check and
   its annotations, and the five uploads. It requires six original jobs,
   one new job matching the current check ID and exactly those seven jobs
   across all attempts. Inconsistent or unavailable API data means HOLD,
   even if the UI offers a retry. The Mac receipt binds the cancelled and
   replacement job IDs and the digest of the original evidence.
4. [Check the result](#read-a-result) again. Match the five attempt-1 ZIPs
   and the Mac attempt-2 ZIP to their own steps, IDs and SHA-256 digests.
   Retention still starts at each original upload. Never combine separate
   runs. If verification fails, preserve both attempts and obtain a fresh
   review and owner decision on the next unused version.

## Promotion to main

**A push to main authorizes publication.** The owner must first review the
tagged workflow and source, resolve release blockers and [check the six
results](#read-a-result). Leave enough time for both jobs before the first
ZIP expires. The workflow on the immutable `v0.1.5` tag only verifies.
Later changes on `develop` cannot add a publisher to that tag.

Before any promotion, an administrator must configure and audit two separate
**Active** branch rulesets on this repository. Target exactly `main`
(`refs/heads/main` in the API) with no exclusions.

1. Restrict updates. Only `@thejhh` (user ID 905840) may bypass this rule,
   with **Always** access. If using a team, verify that it has only that member
   and check inherited membership. Leave fetch-and-merge exceptions off.
2. Block force pushes and restrict deletions. The bypass list must be empty,
   including for the owner, administrators and apps.

Check the effective permissions and all overlapping protections in the
administrator view. The API can hide bypass lists. The jobs check the
public rules and reject visible conflicts, but cannot prove hidden membership.
Do not require a pull request or linear history for this promotion path.
Existing merges in the tested history must remain intact. Stop if any
applicable policy prevents a direct fast-forward. Never bypass it.

Only the owner may advance existing `main` directly to the exact tested tag
commit. Verify the old main tip is its ancestor. Do not merge the latest
`develop`, create a merge commit or retag. This starts the [GitHub release
workflow](../workflows/ci.yml) at the pushed commit. The branch has already
advanced when the workflow starts. A failed check cannot undo this update.

The [reviewer](promote.py) uses the push SHA, the previous main tip and full
history. It checks ancestry and requires the same commit, source inventory
and Git tree. A new merge commit fails even with an identical tree. It derives
the tag from the checked-out version. It checks the raw tag and live `main`
against the main push SHA before and after review. It never uses a later
`develop` tip. Missing protection, stale refs and ambiguous evidence fail.

Exactly one tag-workflow run must match the source, with the original
actor, six successful hosted jobs and successful upload and binding steps.
All six must be from attempt 1 or match the exact five-plus-one history above.
Each receipt must fit its corresponding native step and each original ZIP
must match the upload step on the same runner.
The run must have completed before the main push. The reviewer
rereads the run, jobs, tag rules and six artifact identities before recording
a result. It checks each original ID, run, name, size, expiry and SHA-256,
then [validates the bytes](verify_package.py) in memory, including native
headers, canonical archive layout, licenses, checksums and test receipts.
It never extracts or runs downloaded code. Missing, malformed, altered or
expired evidence leaves the review on hold.

The read-only job records `VERIFIED_FOR_REVIEW_ONLY` and `publication=false`.
It passes only a SHA-256 digest of the evidence to the [writer](publish.py).
The writer checks out the same main event SHA in a fresh hosted job and
repeats the review, including downloading and verifying all six ZIPs.
The observations must match apart from the two jobs' local read times.
No job rebuilds or runs these packages.

The writer lists releases including drafts and requires the existing raw tag
and live main tip to name the same commit before each write. It creates a
draft with the version, commit, test run and counts and uploads exactly
the six original `.tar.gz` files and a sorted `SHA256SUMS`. It compares the
IDs, names, sizes, upload states and GitHub SHA-256 digests with the original
bytes across the uploads, release listing, release detail and asset listing.
Only after rechecking the evidence and refs may it set `draft` to false.
It checks the published result again. Expect `PUBLISHED` and all seven
asset IDs and digests. These public release assets persist independently
of Actions retention. GitHub also provides source archives for the tag.
Those include the separately licensed Studio sources. The six CLI packages
contain the MIT CLI, license, third-party notices and build metadata only.

### If publication stops

The writer accepts an identical, already public release as `ALREADY_PUBLISHED`
without writing. An existing draft, even a complete one, conflicting release,
unavailable digest, pagination or ambiguous response stops the job. The
writer never overwrites, deletes or automatically repeats a mutation.
GitHub [may deny creation](https://docs.github.com/en/rest/releases/releases#create-a-release)
with 403 or 404 when workflow files differ from the default branch. Stop
without changing the target, privileges or token. An [upload failure](https://docs.github.com/en/rest/releases/assets#upload-a-release-asset)
can leave a partial asset. A lost response or a failed final read can also
follow a successful write. GitHub does not atomically lock the branch,
tag, draft and uploads together. Keep other updates out of the promotion
window and inspect the actual release state, IDs and checksums on any error.
Preserve the evidence and require owner review before recovery. Never rerun
the main workflow, move the tag or force the branch back.

The [manual release workflow](../workflows/release.yml) has separate owner
controls. The first npm publish of `0.1.0` remains manual and owner-only.

## Platform checks

| Standard GitHub-hosted runner | Native target | CLI | UX | Disk | Environment | Proof | Exact cases | Tag total |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `ubuntu-24.04` | `x86_64-unknown-linux-gnu` | 83 | 17 | 23 | 108 | 12 | 1 | 244 |
| `ubuntu-24.04-arm` | `aarch64-unknown-linux-gnu` | 83 | 17 | 23 | 108 | 12 | 1 | 244 |
| `macos-15-intel` | `x86_64-apple-darwin` | 81 | 13 | 22 | 108 | 12 | 1 | 237 |
| `macos-15` | `aarch64-apple-darwin` | 81 | 13 | 22 | 108 | 12 | 1 | 237 |
| `windows-2025` | `x86_64-pc-windows-msvc` | 80 | 13 | 20 | 107 | 12 | 13 | 245 |
| `windows-11-arm` | `aarch64-pc-windows-msvc` | 80 | 13 | 20 | 107 | 12 | 13 | 245 |

The [tag checks](windows_native.py) require 1,452 named results across the six
hosts. All run `cargo build --locked --release --bin watt` followed by
`cargo test --locked --release --no-fail-fast --test NAME` separately for
`cli`, `ux`, `disk`, `environment` and the complete [proof suite](../../tests/proof.rs).
Each also runs the [instrumented regression](../../src/proof/tests.rs)
`proof::tests::build_never_enters_replay_in_either_scope` with
`--bin watt` and the libtest `--exact` selector. On Windows the same command
also selects the workspace-depth unit test. Eleven exact editor cases run
in the Windows `source_tools` harness.

Each command selects the native target and the same fresh, job-private
target directory. Cargo gets a
new home and two build jobs. Libtest and Rayon each use one thread. No cache or
artifact is imported from another run.

Linux includes the service, generation gate, Linux output and disk checks.
Unix also covers invalid OS arguments, special paths, sockets and the review fixture.
These differences come from existing Rust `cfg` conditions. CI runs each complete
target without filters. A nonzero exit, missing or duplicate name, unexpected
status, filtered test, ignored test or incorrect summary fails the job. Review
`INVENTORY`, `PROOF` and the exact selections with any test change. The name
digests cover sorted full names encoded as UTF-8, each followed by LF.
Only the exact subsets may report filtered cases, and they must report
a positive filtered count.

Each job checks Python 3.14.11, native Rust 1.98.1 and native Node.js 24.24.0.
The environment suite calls the [bundled adapter](../../bootstrap/agent.md)
through `watt index`. CI checks the Node executable's version, OS and architecture
before the build. It installs no npm packages and disables package manager caching.
Each job preserves fixture line endings and verifies a clean Git SHA-256 checkout.
The [native checks](../../scripts/release/platform_build.py) verify the executable
header. The [license verifier](../../scripts/release/package_cli.py) checks
the lock, MIT text and dependency notices. Smoke checks on both copies of the
tested CLI include the version, a typed build, three named test results,
execution returning 42, preservation of a prior output on invalid input
and denied GC execution.

## Evidence and boundaries

Each completed tag test step records a `watt-tested-package-v3` receipt.
The driver checks all 54 three-line findings printed during the instrumented
unit test, normalizing CRLF to LF for that report digest alone. The receipt
also retains the digest of the original stdout bytes. Promotion requires
the complete proof suite, the selected unit names and the pinned report
digest. Earlier v2 receipts lack this evidence and cannot pass this gate.
A failed ruleset lookup after event admission records HOLD before native testing.
Check the repository, commit, tree, workflow and driver digests, run URL
and attempt, tag creator,
rule IDs, raw tag observations, native platform, toolchains, lockfile, suite counts,
test name and output hashes, CLI and harness digests and both smoke results.
Each harness must appear in the fresh target during its suite. The driver
checks the tested executables again before reporting success. The receipt
digest covers the indented sorted JSON with a final LF. Match each retained
receipt to the job summary. The `ancestry` fields record the tested ancestor
and the local develop snapshot for each runner. The original ZIP digest binds
that evidence. The two tag observations and the ancestor must match the
event SHA. Earlier receipts without this check cannot qualify. The receipts
are unsigned and carry no release authority.

Both workflows start with no permissions. Native jobs and the main verifier
have `contents: read`. Only the separate writer has `contents: write`.
All three use `actions: read` for
[job history](https://docs.github.com/en/rest/actions/workflow-jobs) and
`checks: read` for [provider annotations](https://docs.github.com/en/rest/checks/runs).
Both main jobs use the Actions permission to
[retrieve the original packages](https://docs.github.com/en/rest/actions/artifacts#download-an-artifact).
Checkout discards credentials. The [reader](artifact_reader.py) sends the
built-in job token only to GitHub's repository API. It permits
one HTTPS redirect to Azure Blob storage without credentials and never
logs the signed URL. For releases the writer also sends its own job token
to the fixed GitHub uploads endpoint. It never follows an upload URL from
a response or passes the token to Git. Neither workflow uses repository secrets, OIDC,
publishing environments or private sources.

Keep the full acceptance inventory, special runtime profiles, Rust and WATT coverage
requirements and all 39 pinned offline speed budgets separate. Hosted runner times
provide no benchmark or coverage credit. A release-profile Cargo build only selects
compiler settings.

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
220 CLI, UX, disk and environment checks, one workspace-depth unit test,
eleven editor tests and the native CLI smoke checks. Missing, filtered
or repeated cases in a full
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
Any failed, skipped or missing required check,
an unavailable ref or an incomplete receipt leaves validation on hold.
A completed GitHub run is historical. It cannot change when the branch moves.
Immediately before using a result, run this read-only check from a checkout
with Python 3.14 and Git, replacing `RUN_ID` with the numeric Actions run ID.

```sh
python3 -IBS .github/ci/check_develop.py RUN_ID
```

[The checker](check_develop.py) reads GitHub’s run and job metadata. It
reports the event commit and tree, exits unsuccessfully on a mismatch and
never starts a run. It cannot approve a main promotion.

- For tag runs, `TAG_VERIFIED_AT_SHA` requires the exact live lightweight
  tag and all six native jobs including their rules checks. GitHub reports
  the expanded tag title in the run's `name` and `display_title`. The checker
  matches the workflow ID, static name, path and active state against the
  separate workflow metadata. It matches ZIP IDs and digests to
  the successful jobs and reports individual and combined byte counts.
  The result covers only the tagged commit, regardless of later development.
- For manual diagnostics, `CURRENT` still requires the live public develop
  head to match the tested commit at the time of use. A changed head gives
  `STALE`. Point-in-time observations cannot detect a change reverted
  between checks.

Verify every original job summary and its SHA-256 digest independently.
Match the run URL, event, ref, attempt, source, tree, inventory, workflow
and test results. For Windows also verify both machine identities, all
seven tag harnesses (six in the manual Windows job), the CLI, toolchains
and smoke evidence. A status check alone
cannot approve a product, coverage, a timing comparison or a release.
For a stale manual diagnostic, report its actual tested SHA as historical.
Validate a new revision with a separately authorized new event.

Run `python3 -B .github/ci/test_windows_native.py` with PyYAML for offline
controls. These use a local Git fixture and simulated native commands.
