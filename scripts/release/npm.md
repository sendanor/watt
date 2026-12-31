# npm release boundary

The only package is `@sendanor/watt` for Linux x64 with glibc 2.39 or newer.
Its CLI requires no install scripts. Keep release jobs disabled until an owner
has configured and verified both the npm and GitHub sides.

## Owner bootstrap

Check scope ownership, publish rights and version availability directly with
npm. Stop on any unexpected package or version. The approved 0.1.0 tarball
has SHA-256 `958bde4745935f6a8e281190ede3ad3c9459b9df972c42d654e22b9f7a368081`.
Use the reviewed owner handoff for a separately authorized first release.
The workflow only verifies that version. It cannot register a new name.
See [npm/cli #8544](https://github.com/npm/cli/issues/8544).

An owner with 2FA may choose a direct public first release or
[npm staged publishing](https://docs.npmjs.com/staged-publishing/).
Staging requires npm 11.15.0 or later and Node 22.14.0 or later.
For a new name, staging immediately exposes a public `0.0.0-stage`
placeholder. Treat even this step as a publication decision. The owner
should download and compare the staged tarball before approving it with
2FA. Neither a placeholder nor an unapproved upload satisfies this gate.
Use the exact reviewed tarball and disable lifecycle scripts throughout.
Never send owner credentials to Actions.

## Subsequent versions

1. Protect `main` and the GitHub environment `npm-production`, restrict
   deployments to that branch and require an independent reviewer.
2. On the existing npm package, configure a [GitHub trusted publisher](https://docs.npmjs.com/trusted-publishers/)
   for owner `sendanor`, repository `watt`, workflow filename `release.yml`
   and environment `npm-production`. Authorize direct `npm publish` only
   if that is the intended policy. A stage-only trust cannot run this job.
   Require 2FA and disallow token publishing. Configure trust just before
   the next release. npm requires its first successful publication within
   two days or the owner must recreate the connection. A read-only rerun
   cannot validate trust.
3. Use a fresh GitHub-hosted Linux x64 runner with `id-token: write` only
   in the protected publishing job. Use [Node 24.24.0 with bundled npm 11.21.3](https://nodejs.org/dist/index.json).
   Leave registry setup, npm configuration variables and authentication
   secrets unset. The job must verify the approved manifest and artifact
   digest before invoking the helper. npm checks the signed environment
   claim against the configured trust.
4. The helper publishes the reviewed tarball from a clean directory with
   explicit public access, provenance, ignored scripts and zero fetch retries.
   Only the official registry is allowed. Provenance identifies the dispatch
   commit. Compare the package's `wattSource.commit` with the approved
   source separately. Missing trust, a registry error, a conflicting version
   or a different digest stops the release. On an uncertain result, inspect
   the registry before rerunning. The helper accepts an existing version
   only if both SHA-512 integrity and downloaded bytes match. It never
   moves tags or republishes on that path.

Run `python3 -B scripts/release/test_npm.py` with Python 3.11 or newer for
offline policy checks. All registry reads and process launches are mocked.
