# @sendanor/watt

The WATT compiler and WebAssembly test runner for Linux x86-64 only.
Requires glibc 2.39 or newer, the GNU loader at
`/lib64/ld-linux-x86-64.so.2`, libgcc_s, /bin/sh, uname, getconf and readlink -f.
Musl, macOS, Windows and ARM are unsupported. npm declares platform
package constraints. The launcher checks the glibc version before running the bundled
binary. No lifecycle scripts, external binaries to fetch or npm dependencies.

Install globally and check the version.

    npm install -g @sendanor/watt
    watt --version

Or use npm exec.

    npm exec --package=@sendanor/watt -- watt --version

Try a trusted local example in a fresh directory.

    printf '%s\n' '(module (func (export "main") (result i32) (test (args) (expect 42)) i32.const 42))' > answer.watt
    watt test answer.watt
    watt build answer.watt -o answer.wasm
    watt run answer.wasm --invoke main

The test passes and the last command prints 42. Building a module does not
grant it permission to run.

See LICENSE for WATT and THIRD-PARTY-NOTICES.txt for dependency terms.
