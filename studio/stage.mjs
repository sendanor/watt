// Populate a private Sites Vinext checkout without copying Site identity or credentials.
import { cpSync, readFileSync, writeFileSync } from "node:fs";
import { execFileSync } from "node:child_process";
import { resolve, join } from "node:path";
import { fileURLToPath } from "node:url";
const root = fileURLToPath(new URL("../", import.meta.url));
if (process.argv.length !== 3) throw Error("Usage: node studio/stage.mjs SITES_CHECKOUT");
const site = resolve(process.argv[2]);
const watt = process.env.WATT ? resolve(process.env.WATT) : join(root, "target/debug/watt");
// TODO WATT-050 Compare the approved staged toolset, catalog and access boundaries with the deployed installation.
const manifest = join(site, ".openai/hosting.json");
const settings = JSON.parse(readFileSync(manifest));
if (!settings.project_id || settings.static) throw Error("Select a registered Worker checkout");
settings.d1 = "DB";
settings.capabilities = [...new Set([...(settings.capabilities ?? []), "mcp"])];
writeFileSync(manifest, JSON.stringify(settings, null, 2) + "\n");
cpSync(join(root, "studio/site"), site, { recursive: true });
// Package the same MIT evidence validator for the ESM Worker.
const validator = readFileSync(join(root, "scripts/mcp/evidence.cjs"), "utf8");
writeFileSync(join(site, "worker/evidence.mjs"),
  validator.replace("module.exports = {reviewFindings};", "export { reviewFindings };"));
for (const [source, name] of [
  ["bootstrap/compiler.watt", "compiler"],
  ["examples/ask.watt", "ask"],
]) {
  execFileSync(watt, [
    "build",
    join(root, source),
    "-o",
    join(site, "worker", name + ".wasm"),
  ]);
}
cpSync(
  join(root, "target/studio-runtime/wasm32-unknown-unknown/release/watt_studio_runtime.wasm"),
  join(site, "worker/runtime.wasm"),
);
// The CLI manifest is the only source of public library entries.
writeFileSync(
  join(site, "public/library.json"),
  execFileSync(watt, ["library", "export"], { maxBuffer: (4 << 20) + 1 }), // JSON plus LF
);
// Keep the exact byte order and escaping consumed by the WATT guest.
const catalog = readFileSync(join(site, "public/library.json"), "utf8").trimEnd();
writeFileSync(join(site, "worker/catalog.mjs"), "export default " + JSON.stringify(catalog) + ";\n");
cpSync(join(root, "LICENSE"), join(site, "public/LICENSE.txt"));
cpSync(join(root, "studio/LICENSE.md"), join(site, "public/STUDIO-LICENSE.txt"));

// Compile the CLI and the disk tools with WATT itself. Developer disks
// build the same sources through scripts/workspace.sh.
const { compile } = await import("./site/worker/wasm.mjs");
const compiler = new WebAssembly.Module(readFileSync(join(site, "worker/compiler.wasm")));
for (const [source, name] of [
  ["editor.watt", "editor"],
  ["shell.watt", "watt"],
  ["measure.watt", "measure"],
  ["tools.watt", "tools"],
  ["source.watt", "source"],
  ["library.watt", "library"],
]) {
  const files = { [source]: readFileSync(join(root, "bootstrap", source), "utf8") };
  writeFileSync(join(site, "worker", name + ".wasm"), compile(compiler, files, source));
}
// The interpreter consumes trusted session bytes alongside the untrusted editor.
for (const name of ["editor", "source", "compiler"]) {
  const bytes = readFileSync(join(site, "worker", name + ".wasm"));
  writeFileSync(join(site, "worker", name === "editor" ? "editor.mjs" : name + "-bytes.mjs"), "export default new Uint8Array([" + bytes.join(",") + "]);\n");
}
