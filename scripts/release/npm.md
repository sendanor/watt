# npm release boundary

This candidate is inactive. The [release controls](README.md) still select
`@sendanor/watt@0.1.0`, the separately approved Linux x64 package. Its
SHA-256 is `958bde4745935f6a8e281190ede3ad3c9459b9df972c42d654e22b9f7a368081`.
The workflow checks those exact public bytes and skips the OIDC job.
Never repack this version. Tests use `0.1.1` as a fixture only.

## Later releases

The main package provides the `watt` command for Node.js 20 or newer.
Its six optional dependencies each pin the exact same version. npm selects
the applicable native package when optional dependencies are enabled.

| System | x64 | arm64 | ABI |
| --- | --- | --- | --- |
| Linux | `@sendanor/watt-linux-x64` | `@sendanor/watt-linux-arm64` | GNU glibc 2.39+ |
| macOS | `@sendanor/watt-darwin-x64` | `@sendanor/watt-darwin-arm64` | Darwin |
| Windows | `@sendanor/watt-win32-x64` | `@sendanor/watt-win32-arm64` | MSVC |

After an approved release, substitute its exact version for VERSION in
a trusted npm project.

    npm install --ignore-scripts --include=optional @sendanor/watt@VERSION
    npm exec --offline -- watt --version

Keep the standard nested or sibling npm layout. The launcher checks the
Node platform and CPU, Linux runtime glibc, pinned manifests, file types,
binary SHA-256 and executable architecture. It starts the selected program
directly with the original arguments. A missing dependency, unsupported
platform or integrity error stops execution. There is no binary download,
install hook, system watt fallback or emulation selection. The packer checks
the Linux GNU interpreter and rejects glibc symbol requirements above
2.39. Musl is unsupported. npm installation alone does not establish
runtime compatibility.

## Owner checklist before activation

1. Check scope ownership, rights, 2FA, names and version availability.
   Stop on conflicts. Any first public release requires separate owner
   approval. Use the reviewed owner handoff for the original package.
   Each native name also needs its own owner bootstrap with an approved
   stable tarball. Never bootstrap by dispatching the workflow. Even
   [staging](https://docs.npmjs.com/staged-publishing/) a new name can
   create a public placeholder. A placeholder cannot satisfy the gate.
2. Compare the public registry metadata and downloaded bytes with each
   approved tarball. Record each native package's first stable version
   and SHA-512 SRI in `NATIVE_BOOTSTRAPS` in [npm_release.py](npm_release.py)
   through a separate review. The empty mapping blocks later releases.
   Retain the original launcher's separate bootstrap pin.
3. Configure [trusted publishing](https://docs.npmjs.com/trusted-publishers/)
   for **each** package, with repository `sendanor/watt`, workflow
   `release.yml` and protected environment `npm-production`. Require
   independent approval on protected default branch `main`. Review the
   first-use window before activation. A read-only rerun cannot exercise
   trust. Allow direct publishing only with owner approval. Disable token
   publishing and keep credentials and npm configuration out of Actions.
4. Review the exact release tuple, same-run artifact, draft, all seven
   tarballs and the six native smoke receipts. The protected Linux job
   uses Node 24.24.0, npm 11.21.3 and OIDC. It checks all names before
   writing, confirms every native package before publishing the launcher
   and checks public bytes against SHA-512 integrity and the local assets.
   Compare provenance for the workflow commit and `wattSource.commit`
   for the source separately. Inspect any interruption before a retry.
   Preserve the original tarballs. Existing identical versions are read
   back, conflicting bytes stop the release.

## Offline review

Run the following from the repository root with Python 3.11+, PyYAML,
Node and npm.

    python3 -B -m unittest discover -s scripts/release -p 'test_*.py'

The tests use offline npm packing, synthetic ELF, Mach-O and PE images,
mocked child launches and simulated registry responses. They cover six
selections, wrong or missing packages, ABI and integrity failures, and
publication ordering. **UNTESTED by this matrix** are real native execution
on the six hosted runners, registry installation, live OIDC trust and
publication. Require separate platform evidence before claiming support.
