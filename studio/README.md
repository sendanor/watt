# WATT Studio

[Open Studio](https://studio.wattlang.site/) and choose **Continue with ChatGPT**. Your site account owns a persistent virtual disk. The editor, terminal, compiler and MCP tools work without an OpenAI API key.

## Run your first program

Open `main.watt` and select **Run**. The starter program returns 144. **Test** runs two checks on `square`. **Build** downloads the production Wasm without the tests. Try these commands in **Terminal**.

```sh
mkdir src
cd src
pwd
cp ../main.watt demo.watt
ls
run demo.watt square 9
test demo.watt
mv demo.watt ../demo.watt
cd ..
rmdir src
```

Expect `/home/src`, a listing containing `demo.watt`, the result `81` and two passing tests. The last three commands move your copy back to `/home` and remove the empty directory. Use `cd` to return home. The explorer and terminal share a working directory for the tab. The editor keeps its open file when you change directories. Type `help` for the other commands.

The disk holds up to 64 source files, 128 directories and 256 KiB of serialized data. Use relative paths or paths under `/home`. Each `.wat` or `.watt` file can hold 64 KiB. Empty directories persist. Paths use letters, digits, underscores, dots and hyphens, with a letter, digit or underscore first in each component. If another client saved a change, copy your edits somewhere safe before reloading the disk.

Studio runs scalar exports with a fresh interpreter, a two-million-unit fuel budget and an 8 MiB limit per guest memory. Tests can import the target module. User programs have no host imports, network, OS shell or access to your settings. Use the [local toolchain](../README.md#run-locally) for programs that need other host capabilities.

## Connect an agent

Use the server URL `https://studio.wattlang.site/api/mcp` in a remote MCP client. Keep the same domain throughout authorization. The Sites integration has a separate platform-managed route at `/mcp`.

- **OAuth** — In a compatible ChatGPT or Claude client, select automatic registration. Sign in to Studio and review the permissions. Public clients must support authorization code exchange with S256 PKCE, the exact server URL as the resource and one of the [registered callback URLs](site/worker/oauth.mjs).
- **Bearer token** — In **Settings → MCP connections**, name the agent and choose **Create token**. Copy it once to the client's secure credential field. The client sends it as a bearer token in the Authorization header. Keep it out of prompts, URLs, source files and version control.

Every external connection can read **all files on your disk**, build modules, run exports and execute tests. Only grant write access to agents you trust to create and replace files, make directories and remove empty directories. Agents use `list_files` to get the revision for each change. They cannot manage credentials, delete source files or use Ask AI. Treat source and agent output as untrusted input.

You can have 12 active or pending connections. External access expires after 24 hours. Reconnect to renew. Reload the disk after connecting via OAuth. Choose **Revoke** next to a connection to block subsequent requests. Revocation cannot recall files already shared with a client.

## Optional OpenAI settings

**Ask AI** stays off until you save your own key. You are responsible for API charges. Use a dedicated, restricted project key and monitor spending.

1. In **Settings → OpenAI**, enter your project key. Choose **Load models** to [list models](https://developers.openai.com/api/reference/resources/models/methods/list) without saving the key.
2. Select a model or type its ID. Studio suggests [GPT-6.2 Sol](https://developers.openai.com/api/docs/models/gpt-6.2-sol) (`gpt-6.2-sol`). Check that the selected model accepts text through the Responses API. Listing a model does not guarantee that it supports this operation.
3. Review the storage and billing terms. To opt in, check the box and select **Save encrypted key**. To change the model later, leave the key field empty and choose **Save model**.

Only the message you submit goes to Ask AI. It does not automatically include your files. **Remove key** disables Ask AI. Revoke a compromised key separately at OpenAI. **Erase my workspace** removes stored files, directories, credentials and connections. Rate counters and provider backups may outlive deletion.

## Build and host a copy

Start with a registered ChatGPT Sites Vinext Worker checkout at `target/sites/watt-studio` and install the starter dependencies there. Keep its identity helpers and deployment metadata in the private checkout. The [staging script](stage.mjs) overlays this directory's app, Worker and D1 migrations. Use a dedicated checkout because staging replaces files.

From the WATT repository root, use Node.js 24 and the pinned Rust toolchain with the Wasm target, Clippy, rustfmt and LLVM tools.

```sh
rustup target add wasm32-unknown-unknown
rustup component add clippy rustfmt llvm-tools-preview
cargo build --locked
CARGO_TARGET_DIR="$PWD/target/studio-runtime" cargo build --locked --release \
  --manifest-path studio/runtime/Cargo.toml --target wasm32-unknown-unknown
node studio/stage.mjs target/sites/watt-studio
studio/check.sh
(cd target/sites/watt-studio && node node_modules/typescript/bin/tsc --noEmit)
```

The build bundles the [WATT compiler](../bootstrap/compiler.watt), the [Ask AI command](../examples/ask.watt) and a [Rust interpreter adapter](runtime/src/lib.rs). The browser terminal and the Sites host use TypeScript and JavaScript. The test gate measures executable lines and functions in the Rust adapter and Worker JavaScript modules. Provider tests use synthetic responses.

Apply the migrations in order to the `DB` binding. Preserve the Sites authentication boundary. Never expose a raw origin where callers can supply identity headers. Review the operator, contact details, privacy notice, allowed callbacks and [rate limits](site/worker/access.mjs) for your deployment. Start with a private audience. External OAuth clients need access to the discovery and MCP routes.

Set the Sites runtime secret `WATT_SETTINGS_KEY` to 32 random bytes encoded as 64 hex characters. Keep it separate from D1, source and build output. The host uses AES-256-GCM with a fresh nonce and authenticates the owner and model. The host can decrypt saved keys for explicit model listing and requests. A database copy alone cannot decrypt them. Protect deployment access as carefully as the master key. Replacing or losing it without re-encryption requires users to re-enter their keys. The server does not need a shared OpenAI API key.
