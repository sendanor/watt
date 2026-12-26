# Develop the WATT toolchain

[WATTLE](../bootstrap/mvp2.md) is the WATT Light Environment. You can run it locally or use it through WATT Studio.

Use a private compiler for one command, keep a reviewed toolset in your Studio profile, or give an agent its own development disk. Start with a small observable change. In `compiler.watt`, change the diagnostic string `compiler: invalid or unsupported source near byte` to a shorter string such as `my compiler: error at byte`. Keep the terminator and the surrounding memory layout. Save a separate `bad.watt` containing `(broken)` to check which compiler ran.

## Run native development checks

Use `scripts/dev-watt.sh build` and `scripts/dev-watt.sh test` for repeated
native work in each Git worktree. The launcher shares a private local
artifact cache across worktrees. Source tests execute again on artifact
hits.

```sh
cargo build --locked
scripts/dev-watt.sh test examples/types/records.watt
scripts/dev-watt.sh --fresh test examples/types/records.watt
```

Use the fresh form for acceptance and measurements. Follow the
[development cache settings](cli.md#use-caches-during-development) when
using a separate Cargo target directory or overriding the cache location.

When sharing a Cargo target directory, invoke Cargo from the desired
worktree. Cargo uses that worktree's configuration to refresh WATT's
embedded tools on a checkout switch while reusing compiled dependencies.
A shared target directory exposes one output at each profile path. Copy
the resulting executable if you need to keep both toolchains available.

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

## Open a WATTLE shell in a Git worktree

From the project checkout, give the launcher a ticket name and a worktree path. Build the host with `cargo build --locked` in the WATT checkout first, or set `WATT` to an existing host executable.

```sh
scripts/wattle.sh issue-123 ../watt-123
scripts/wattle.sh issue-123 ../watt-123 -- test square.watt
```

The launcher creates `codex/issue-123` from the current commit if the branch is new. Subsequent runs reuse the same worktree and workspace, including any saved edits. For a project that tracks the [directory layout](../bootstrap/mvp2.md#git-and-ordinary-files), call the launcher from that project with the path to the script in your WATT checkout. The worktree needs `.watt-disk` and `files/watt.wasm`. The latter can be tracked or supplied by the host. WATTLE edits under `/home` appear under `files/` in Git. For the ordinary WATT source checkout, the launcher uses the private workspace at `target/ticket`, which it initializes with Python 3 and the checked-out toolchain sources. Use `scripts/ticket.sh review ../watt-123` to compare edits in that workspace with the checkout.

With `OPENAI_API_KEY` and `WATT_MODEL` set in the host environment and Node.js 24 on its PATH, add an explicit grant before the guest command.

```sh
scripts/wattle.sh issue-123 ../watt-123 --allow-ai openai --ai-command explain -- \
  explain square.watt --lines 2-5 --question "How does square work?"
```

## Use Git from WATTLE

For a project whose worktree root is a WATTLE directory disk, pass `--allow-git` when opening its shell.

```sh
/path/to/watt/scripts/wattle.sh piper-fix ../piper-fix --allow-git
```

Inside the shell, use `git status`, `git diff` and `git diff --cached` to review changes. Use `git add piper.watt` to stage a saved file and `git commit -m "Fix the cockpit marker"` to commit the staged changes. Stage both names to record a rename. Finish an editing session before starting Git commands so they operate on the saved worktree. The Git output ceiling defaults to 8 MiB. Adjust `WATT_GIT_OUTPUT_BYTES` on the host.

Set `user.name` and `user.email` in the project Git configuration before committing. The grant targets a trusted directory layout at the Git worktree root. The host checks saved disk revisions and supplies Git with a fixed set of commands. The Git client reads and stages only paths under `files/` and rejects a commit if the index contains changes outside that tree. It disables hooks, external diff, signing, network protocols and inherited Git credentials. Worktrees with configured filters require a separate host workflow. The private copy at `target/ticket` uses the review workflow below.

The local commands cover the OpenAI API and MCP editing workflow through a local commit. Keep branch transfer on the trusted host for now. A future remote grant would need to pin the remote, branch and allowed operation before checkout or execution. Credentials would stay in a host-side transport, with tests against a local fixture.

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
4. Stop the agent. Run `scripts/ticket.sh review ../watt-123` to see changes to all `bootstrap/*.watt` sources, including the measurement driver. Inspect new tests and other files separately under `../watt-123/target/ticket/files`.

Only the host operator moves reviewed changes into tracked files and runs repository checks. The disk is a copy. Save wanted edits before cleaning the Cargo target or removing the worktree. The agent has no tool for Git, direct host paths or changing the server's own executable. Run `scripts/test-ticket.sh` to exercise two tickets in a disposable repository.

### Temporary builds

The workspace and ticket scripts create a private directory under `TMPDIR` (default `/tmp`). Their child tools inherit that directory. The scripts remove it on success, failure, HUP, INT or TERM. The stdio MCP server cancels pending work on these signals so the request can release its own files. Your ticket worktree and development disk persist.

The bootstrap, compatibility, disk, environment, coverage and Studio checks use private build directories under `target`. They also clean up on exit and on HUP, INT or TERM. Where `flock` is available, the next run of the same check removes abandoned directories with its ownership marker and a free lock. This recovery step skips unmarked directories, active runs and shared temporary directories.

A forced kill or power loss can leave temporary files behind. Check that the run has stopped and identify its scratch directory before deleting anything. A `.wasm` file may be a saved program or part of a dependency.

### Compare two tickets

From the trusted checkout, create an unused parent directory and one worktree per ticket in a single command. The script pins the current commit, builds a clean development disk once and copies it independently into each worktree. It checks names and branch conflicts before starting. If provisioning fails partway through, inspect `git worktree list` before retrying.

```sh
scripts/ticket.sh batch ../tickets issue-123 issue-124
```

Configure one stdio connection per agent. Run each command separately from the trusted checkout. Each connection grants write and execution access to its ticket disk. The client starts the process, so there is no need to allocate HTTP ports or share tokens.

```sh
scripts/ticket.sh serve ../tickets/issue-123
scripts/ticket.sh serve ../tickets/issue-124
```

Keep both MCP sessions open. Try editing `compiler.watt` in the first session and `source.watt` in the second. Use each session's own revision and preview. Check that the other session still reads the original text. On shared machines, stagger builds and test runs.

After stopping the clients, verify the compiler in the first worktree from the trusted host:

```sh
disk=../tickets/issue-123/target/ticket
target/debug/watt run --shell --disk "$disk" watt.wasm -- build compiler.watt candidate.wasm
target/debug/watt run --shell --disk "$disk" watt.wasm -- --compiler candidate.wasm build compiler.watt rebuilt.wasm
cmp "$disk/files/candidate.wasm" "$disk/files/rebuilt.wasm"
sha256sum "$disk/files/candidate.wasm"
```

Compare the hash with the MCP build's `artifact` value for the same source and compiler. In the other worktree, build `source.watt` to its own `candidate.wasm` and check its hash against that session's build. Run `scripts/ticket.sh review` for each worktree. A missing file warning can indicate an older disk. New disks include both `measure.watt` and its build, `measure.wasm`.

## Know the boundary

One Studio profile owns one virtual disk. Its folders share the same access boundary. A profile's tools can read the owner's source files, including dependencies in other folders. A modified compiler can put source content in diagnostics and artifacts or produce misleading results. Review code before enabling it. The library command receives the public catalog and no private source files. An agent authorized for that disk can already read every source file on it.

The hosted runtime runs each custom tool inside a fresh Wasm interpreter. It supplies explicit byte strings and collects outputs. No guest gets a database handle, an account selector, a network client, a host path or an API key. Ordinary scalar programs have no host imports. An inline suite can link to its target. The trusted host checks identity and disk revision, validates requested effects and publishes changes. This separation depends on the authentication service, host code and runtime. It does not allocate a separate operating system for each user.
