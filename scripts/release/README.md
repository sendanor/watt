# Owner guide for the separate manual 0.1.0 workflow

These controls apply only to `release.yml`. For the owner fast-forward of
protected `main` to a tested tag, use the [GitHub release procedure](../../.github/ci/README.md#promotion-to-main).
Keep `develop` as the default branch for that procedure. Do not activate
the manual workflow or its environments as part of that promotion.

This is a review candidate. Keep it inactive until an owner has verified all controls. A draft can upload public-release material and subsequent steps can publish it. There is no simulation mode in the workflow.

## What is approved

Version `0.1.0` is tied to the public source commit
`21ddb0b0b820c73eca99c25a4d0060b24294cf54afb3c79be733be4a90b87ea7`
and tree `116ee25ae6c77ba9396de7505ef5a6c1558104cd367ec434029400e36825f398`.
The [acceptance record](../../CHANGELOG.md) from `ea33abb3` covers the four profiles and isolated offline check. The gate pins that Git blob and the Cargo.lock digest. The manifest includes the original offline archive digest. Review the actual QA receipts before approving the control commit. These are provenance references, not a new acceptance run or a cryptographic signature.

The [workflow](../../.github/workflows/release.yml) has no inputs. The control revision is a separate, owner-approved commit on protected default branch `main`. Its scripts and workflow manage release of the older immutable source. The source tag must already exist and must be a lightweight tag. GitHub generates full source snapshots including 105 public Studio files under FSL-1.1-MIT for this revision. The owner's acceptance of that arrangement applies only to this revision. The attached packages omit Studio. CLI terms are MIT with separate dependency notices.

## Owner setup before enabling anything

1. Keep the public repository `sendanor/watt` (ID 1503826702). At review, the repository defaulted to `develop` at `ea33abb3` and public `main` was the initial commit `6c55be54`. The control commit must include the reviewed history and acceptance record. This candidate deliberately requires protected `main` as default. Review the impact on existing PRs, CI and branch policies before changing the default. Do not enable a fallback on develop. Check repository and organization policies, public Actions availability, billing, tag rules, environments and external integrations. No private settings were verified by the local tests.
2. Restrict write access. Require PR reviews by independent owners, dismiss stale approvals, require approval of the last push, prohibit bypasses, direct pushes, force pushes and deletion. Protect CODEOWNERS itself. Assign actual trusted owners in CODEOWNERS for `.github/**`, `scripts/release/**`, `CHANGELOG.md`, the Cargo manifests, toolchain, build scripts and release inputs. Require owner review in rulesets. Review every action pin and transitive command. A collaborator able to change a workflow can remove its in-file guards. Prevent unreviewed workflow changes on other refs too. If that cannot be enforced, do not enable publishing.
3. Set default Actions permissions to read-only. Allow only reviewed, full-SHA actions on GitHub-hosted runners. Keep self-hosted runners inaccessible. Use no repository, organization or environment secrets for this workflow. Restrict who may change Actions variables and rules. No build receives a publishing token. Never add a PAT, npm token, PR trigger, external dispatch, reusable untrusted artifact, or shared mutable build cache.
4. Pre-create **github-release** and **npm-production** as [protected environments](https://docs.github.com/en/actions/reference/workflows-and-actions/deployments-and-environments). Allow only the main branch, no tags. Require independent reviewers, prevent self-review and disable administrator bypass. Do not rely on automatically created environments. GitHub's temporary contents-write permission is repository-wide. The helper limits its use to this release, but the platform does not narrow that permission to a single tag. Limit release writers to one and audit all other automation.
5. Protect `refs/tags/v*` with creation restricted to the designated owner. Block updates and deletion even for the release workflow. Verify the rules externally. The workflow can check main protection and the exact tag value but cannot prove tag rule enforcement. Before authorizing the release, check there is no conflicting tag, release, draft or npm version. Only after owner approval, arrange for the exact lightweight `v0.1.0` tag above. The release API uses an existing tag without supplying a different target commit or attempting to create one. Review [GitHub release API semantics](https://docs.github.com/en/rest/releases/releases) and [token permissions](https://docs.github.com/en/actions/tutorials/authenticate-with-github_token).
6. Complete the [npm owner bootstrap](npm.md). For this first version only, require the exact original public npm tarball. Its Linux x64 build is independent of the hosted matrix. The workflow checks the digest before spending build time and compares the registry metadata and bytes before GitHub publication. It skips the OIDC job entirely for 0.1.0. No placeholder or alternate package is accepted. For later versions bind npm trust to the precise workflow and environment before activation.
7. Review and land the control revision only after approval. Verify the default branch and approved commit from a trusted source. Set the non-secret Actions repository variable `WATT_RELEASE_CONTROL` to that exact full 64-character main commit. Never set it from a job. Leave it absent while disabled. Review again if main changes. The workflow checks the exact main and source tag on every runner.
8. Only the owner should [run the workflow](https://docs.github.com/en/actions/how-tos/manage-workflow-runs/manually-run-a-workflow) from Actions → WATT CLI release → Run workflow → main. No tag push, PR or develop change starts this procedure. The dispatcher and any rerun initiator must match. Write access may permit dispatch, so the protected environment reviews are essential.

## Review a run

The read-only matrix uses the following [hosted image labels](https://docs.github.com/en/actions/reference/runners/github-hosted-runners). Labels pin the OS generation. GitHub can update the underlying images. Keep the actual runner image versions and logs. These are intended targets, not claims that hosted builds passed.

| Platform | Hosted label | Rust host |
| --- | --- | --- |
| Linux x64 | ubuntu-24.04 | x86_64-unknown-linux-gnu |
| Linux ARM64 | ubuntu-24.04-arm | aarch64-unknown-linux-gnu |
| macOS Intel | macos-15-intel | x86_64-apple-darwin |
| macOS ARM64 | macos-15 | aarch64-apple-darwin |
| Windows x64 | windows-2025 | x86_64-pc-windows-msvc |
| Windows ARM64 | windows-11-arm | aarch64-pc-windows-msvc |

[Rust 1.98.1](https://static.rust-lang.org/dist/channel-rust-1.98.1.toml) lists rustc, cargo and rust-std for all six. Intel macOS has [Tier 2 support](https://doc.rust-lang.org/rustc/platform-support.html). Missing images, toolchains, architecture mismatches or failed smoke cases block the entire release. No emulated substitutions. The checks use fresh locked release builds, native file headers, the real CLI version, typed tests, a result of 42, rejection with output preservation and a GC execution denial. These packages do not establish Windows signing, macOS notarization or compatibility outside the tested hosts.

Review the assembly summary and the exact distribution artifact ID, SHA256SUMS, manifest, six build receipts, smoke logs, source and control commits before approving the draft. Only this run supplies artifacts. Release jobs consume the immutable ID and expected SHA-256 from assembly and never run downloaded files. Keep the Actions run URL, attempt, workflow SHA, manifest and checksums outside the expiring artifact store. GitHub assets carry a deterministic provenance record, not a signed build attestation.

The GitHub writer creates a draft only after assembly. For the owner bootstrap it verifies nine server digests. For a later approved release it verifies fifteen, including seven [npm packages](npm.md). Approve the isolated npm job only after checking that draft and all six native name bindings. npm generates OIDC provenance for the publishing workflow commit. Compare the package's separate source pin too. Before approving the final GitHub job check the same tag, draft, exact npm versions and integrity of every public tarball again. The helper reads back the published release. Confirm the public URLs and checksums independently.

## Interruptions and reruns

GitHub and npm cannot commit atomically. A tag is public before the draft, and npm can be public while GitHub is still a draft. Keep tag and release writers exclusive. Inspect the registry and draft before retrying. Prefer rerunning only failed jobs in the same run with the original immutable assembly and dispatcher. Identical completed assets can be rechecked. If only some native npm packages have been published, reuse the reviewed assembly. The job checks each registry entry, fills missing native versions first and publishes the launcher last. A partial GitHub upload, missing receipt, expired artifact, changed context, alternate draft owner, mismatched digest or ambiguous API result requires manual investigation. No clobber, deletion, automatic rollback or repack. A new build may produce different bytes even for the same source. Clear the activation variable after verification or to prevent new runs. Stopping an in-flight publish requires operator review.

For each later version, independently approve its exact source, acceptance record, offline hash, licensing boundary and locked graph. Update the tuple in control.py and release.yml together. Check the Studio count and release text, npm policy, dependency notices and platform availability. Keep the original bootstrap digest. Repeat the local tests and obtain a fresh protected control approval. Never reuse 0.1.0 evidence for changed source.

## Offline review

From the repository root, use a clean environment with Python 3.11+, PyYAML, Node and npm. Use the following local checks before activation.

    python3 -B -m unittest discover -s scripts/release -p 'test_*.py'
    actionlint .github/workflows/release.yml

Publication calls use mocks. The packaging test invokes offline npm pack on synthetic headers with scripts disabled. No hosted run, live credentials or real release is required.
