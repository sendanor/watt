# @sendanor/watt

Install the WATT compiler and WebAssembly test runner with npm and Node.js
20 or newer. The package targets x64 and arm64 on Linux, macOS and Windows.
Check the release evidence for the native hosts tested at your exact version.
Package selection alone cannot verify native compatibility. Linux requires
the GNU loader, glibc 2.39 or newer and the native runtime libraries.
Musl is unsupported.

    npm install -g --include=optional @sendanor/watt
    watt --version

For a project install, run these commands in the project directory.

    npm install --include=optional @sendanor/watt
    npm exec -- watt --version

npm selects one exact-version optional dependency containing the native
executable. Install the main package even if you are reading this page
on a platform package. Keep the standard npm directory layout and use a
trusted installation directory. The launcher checks both package manifests,
the executable digest and the architecture on each invocation. It does
not fetch binaries, run install scripts or search for a system watt.
Reinstall with optional dependencies enabled if the selected package is missing.

Try a trusted local example in a fresh directory. Save this as answer.watt.

    (module (func (export "main") (result i32) (test (args) (expect 42)) i32.const 42))

With a global install, run the following commands.

    watt test answer.watt
    watt build answer.watt -o answer.wasm
    watt run answer.wasm --invoke main

The test passes and the last command prints 42. Building a module does not
grant it permission to run.

See LICENSE for WATT and THIRD-PARTY-NOTICES.txt for dependency terms.
