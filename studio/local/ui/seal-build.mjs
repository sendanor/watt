// Run before and after the pinned local UI build; no output is trusted
// merely because Vite exited successfully.
import { lstatSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { checkInputs, inventory, sha, stageFile } from "./integrity.mjs";
import { privateDirectory } from "./paths.mjs";

const stage = privateDirectory(process.cwd());
const source = stageFile(join(stage, "local-stage.json"));
const manifest = JSON.parse(source);
checkInputs(stage, manifest);
const receipt = join(stage, "local-ui.json");
if (process.argv[2] === "--check-inputs") {
  // Every build gets a fresh receipt, not a prior successful verdict.
  try { lstatSync(receipt); throw Error("Select a new local stage for rebuilding"); }
  catch (error) { if (error.code !== "ENOENT") throw error; }
} else if (process.argv[2] === "--seal") {
  const files = inventory(join(stage, "dist"));
  if (!Object.hasOwn(files, "index.html") || !Object.hasOwn(files, "library.json"))
    throw Error("Local UI output is incomplete");
  if (files["library.json"].sha256 !== manifest.files["public/library.json"])
    throw Error("Local UI catalog differs from the runner");
  writeFileSync(receipt, JSON.stringify({
    version: 1, revision: manifest.revision, stage_sha256: sha(source), files,
  }, null, 2) + "\n", { flag: "wx", mode: 0o600 });
} else throw Error("Use --check-inputs or --seal");
