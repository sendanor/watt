// Stage Studio assets for a private Sites checkout or a separate local host.
import { cpSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { inventory, stageIgnored, sha } from "./local/ui/integrity.mjs";
import { privateDirectory, secureAncestors } from "./local/ui/paths.mjs";
import { execFileSync } from "node:child_process";
import { resolve, join } from "node:path";
import { fileURLToPath } from "node:url";
const root = fileURLToPath(new URL("../", import.meta.url));
const local = process.argv[2] === "--local";
if (process.argv.length !== (local ? 4 : 3))
  throw Error("Usage: node studio/stage.mjs SITES_CHECKOUT | --local NEW_STAGE");
const site = resolve(process.argv[local ? 3 : 2]);
const watt = process.env.WATT ? resolve(process.env.WATT) : join(root, "target/debug/watt");
// WATT-050 Compare the approved staged toolset, catalog and access boundaries with the deployed installation.
const cleanRevision = () => {
  const status = execFileSync("git", ["-C", root, "status", "--porcelain", "--untracked-files=all"], { encoding: "utf8" });
  if (status) throw Error("Stage Studio from a clean Git checkout");
  const flags = execFileSync("git", ["-C", root, "ls-files", "-v"], { encoding: "utf8" });
  if (flags.trimEnd().split("\n").some(line => !line.startsWith("H ")))
    throw Error("Stage Studio from ordinary tracked files");
  return execFileSync("git", ["-C", root, "rev-parse", "HEAD"], { encoding: "utf8" }).trim();
};
const revision = cleanRevision();
if (local) {
  // Never overwrite an existing local stage or copy Sites metadata.
  secureAncestors(resolve(site, ".."));
  mkdirSync(site, { mode: 0o700 });
  privateDirectory(site);
  cpSync(join(root, "studio/local/ui"), site, { recursive: true });
} else {
  const manifest = join(site, ".openai/hosting.json");
  const settings = JSON.parse(readFileSync(manifest));
  if (!settings.project_id || settings.static) throw Error("Select a registered Worker checkout");
  if (settings.d1 !== "DB" || !settings.capabilities?.includes("mcp"))
    throw Error("Verify the existing Studio DB and MCP bindings before staging");
}
const siteSource = join(root, "studio/site");
const hostingOnly = new Set(["app/page.tsx", "app/layout.tsx", "worker/index.ts", "cloudflare-env.d.ts", "db", "public/sitemap.xml", "public/robots.txt"]);
cpSync(siteSource, site, { recursive: true,
  filter: source => !local || !hostingOnly.has(source.slice(siteSource.length + 1)),
});
// A loopback-only Studio has no public sitemap or crawler-accessible routes.
if (local) writeFileSync(join(site, "public/robots.txt"), "User-agent: *\nDisallow: /\n");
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

if (local) {
  const names = ["compiler", "runtime", "ask", "watt", "tools", "source", "library", "measure", "editor"];
  const files = Object.fromEntries([...names.map(name => "worker/" + name + ".wasm"), "public/library.json"]
    .map(name => [name, sha(readFileSync(join(site, name)))]));
  if (revision !== cleanRevision()) throw Error("Local source revision changed during staging");
  writeFileSync(join(site, "local-stage.json"),
    JSON.stringify({ version: 2, revision, watt_sha256: sha(readFileSync(watt)), files,
      inputs: inventory(site, stageIgnored) }, null, 2) + "\n", { flag: "wx", mode: 0o600 });
} else {
  const { stageReceipt } = await import("./sites-receipt.mjs");
  if (revision !== cleanRevision()) throw Error("Source revision changed during staging");
  console.log(JSON.stringify(stageReceipt(root, site, revision), null, 2));
}
