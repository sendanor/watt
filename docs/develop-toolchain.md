# Develop WATT inside WATT

Use a private compiler for one command, keep a reviewed toolset in your Studio profile, or give an agent its own development disk. Start with a small observable change. In `compiler.watt`, change the diagnostic string `compiler: invalid or unsupported source near byte` to a shorter string such as `my compiler: error at byte`. Keep the terminator and the surrounding memory layout. Save a separate `bad.watt` containing `(broken)` to check which compiler ran.

## Try one compiler

In [Studio](https://studio.wattlang.site/), select **Library → Copy WATT toolchain**. Open `watt/bootstrap/compiler.watt`, edit it and save. In the terminal, start at home.

```sh
cd
build watt/bootstrap/compiler.watt next.wasm
watt --compiler next.wasm build watt/bootstrap/compiler.watt rebuilt.wasm
watt --compiler next.wasm test main.watt
watt --compiler next.wasm run main.watt
```

With the starter program, expect two passing cases and 144. The first build uses the active compiler. The second runs your new compiler on its own source. Download both artifacts and compare them byte for byte. Run `watt --compiler next.wasm check bad.watt` and then `check bad.watt` to compare diagnostics. The flag lasts one command. Use distinct artifact names.

A [local development disk](../bootstrap/mvp2.md) uses the same shell. Here the compiler source lives at the disk root. Edit `my-disk/files/compiler.watt` between sessions.

```sh
scripts/workspace.sh --dir my-disk
target/debug/watt run --shell --disk my-disk watt.wasm -- <<'COMMANDS'
build compiler.watt next.wasm
--compiler next.wasm build compiler.watt rebuilt.wasm
--compiler next.wasm test square.watt
--compiler next.wasm run square.watt square 9
COMMANDS
cmp my-disk/files/next.wasm my-disk/files/rebuilt.wasm
```

A successful comparison establishes a fixed point on this input. It cannot establish that a modified compiler is correct. Keep independent tests and repeat them with a trusted toolchain.

## Assign one disk to each ticket

Start from a trusted checkout. Build the host and create a worktree for an unused ticket name. The script starts at the current commit. Commit any changes you want the agent to see first.

```sh
cargo build --locked
scripts/ticket.sh new issue-123 ../watt-123
node scripts/mcp/server.cjs --disk ../watt-123/target/ticket --write --execute --timeout 30000
```

The script creates branch `codex/issue-123` and a private directory disk under the new worktree. Give the agent only the [MCP connection](../bootstrap/mcp.md). Use one server process per disk. For HTTP, set a different secret token and port for each server. Keep the Git checkout, CLI executable, provider credentials and general terminal access outside the agent's grants.

1. Read `compiler.watt` and the disk revision. Use `preview_edit` and `apply_edit` to update the disk copy.
2. Call `build` with `{"path":"compiler.watt","compiler":"compiler.watt"}`. Compare its artifact with the first generation, then call `test` with `{"path":"square.watt","compiler":"compiler.watt"}`.
3. Call `run` with `{"path":"src/main.watt","compiler":"compiler.watt"}` and expect 8. Repeat the test without the compiler argument to use the native reference.
4. Stop the agent. Run `scripts/ticket.sh review ../watt-123` to see changes to the five bootstrap files. Inspect new tests and other files separately under `../watt-123/target/ticket/files`.

Only the host operator moves reviewed changes into tracked files and runs repository checks. The disk is a copy. Save wanted edits before cleaning the Cargo target or removing the worktree. The agent has no tool for Git, direct host paths or changing the server's own executable. Run `scripts/test-ticket.sh` to exercise two tickets in a disposable repository.

## Know the boundary

One Studio profile owns one virtual disk. Its folders share the same access boundary. A profile's tools can read the owner's source files, including dependencies in other folders. A modified compiler can put source content in diagnostics and artifacts or produce misleading results. Review code before enabling it. The library command receives the public catalog and no private source files. An agent authorized for that disk can already read every source file on it.

The hosted runtime runs each custom tool inside a fresh Wasm interpreter. It supplies explicit byte strings and collects outputs. No guest gets a database handle, an account selector, a network client, a host path or an API key. Ordinary scalar programs have no host imports. An inline suite can link to its target. The trusted host checks identity and disk revision, validates requested effects and publishes changes. This separation depends on the authentication service, host code and runtime. It does not allocate a separate operating system for each user.
