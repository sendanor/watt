// Public release evidence only. Keep both receipts outside the Sites checkout.
// The caller reads the approved head and hosted version from QA and Sites
// immediately before promotion. This tool cannot deploy or change either.
import { execFileSync } from "node:child_process";
import { readFileSync, readdirSync } from "node:fs";
import { join } from "node:path";
import { deepStrictEqual, equal, match, ok } from "node:assert/strict";
import { sha } from "./local/ui/integrity.mjs";

const names = ["ask", "compiler", "editor", "library", "measure", "runtime", "source", "tools", "watt"];
const modules = names.map(name => name + ".wasm");
const paths = [...modules.map(file => "worker/" + file), "public/library.json"];
const git = (cwd, ...args) => execFileSync("git", ["-C", cwd, ...args], { maxBuffer: 8 << 20 });
const object = /^(?:[a-f0-9]{40}|[a-f0-9]{64})$/;
const rev = (cwd, expr) => git(cwd, "rev-parse", "--verify", expr).toString().trim();

export function stageReceipt(root, site, commit) {
  match(commit, object);
  equal(rev(root, "HEAD"), commit);
  const project = JSON.parse(readFileSync(join(site, ".openai/hosting.json"))).project_id;
  match(project, /^appgprj_[a-zA-Z0-9_-]+$/);
  deepStrictEqual(readdirSync(join(site, "worker")).filter(x => x.endsWith(".wasm")).sort(), modules);
  const files = Object.fromEntries(paths.map(path => [path, sha(readFileSync(join(site, path)))]));
  return { schema: 1, project, commit, tree: rev(root, "HEAD^{tree}"), files };
}

export function verify(stage, observed, work, final) {
  const { approved, project, source, version, latest } = observed;
  equal(stage.schema, 1);
  match(stage.commit, object);
  match(stage.tree, object);
  equal(rev(join(import.meta.dirname, ".."), stage.commit + "^{tree}"), stage.tree);
  equal(approved, stage.commit, "An updated approval requires a new comparison");
  equal(project, stage.project);
  match(source, object);
  equal(rev(work, "HEAD"), source, "Work changed after packaging");
  equal(git(work, "status", "--porcelain", "--untracked-files=all").length, 0);
  equal(JSON.parse(git(work, "show", source + ":.openai/hosting.json")).project_id, project);
  ok(Number.isSafeInteger(version) && version > 0);
  equal(latest, version, "A newer Sites version exists");
  deepStrictEqual(Object.keys(stage.files).sort(), paths.slice().sort());
  for (const path of paths)
    equal(sha(git(work, "show", source + ":" + path)), stage.files[path], path);
  const receipt = { ...stage, source, version };
  if (!final) return receipt;
  equal(observed.status, "succeeded");
  equal(observed.liveCatalog, stage.files["public/library.json"]);
  const url = new URL(observed.url);
  equal(url.protocol, "https:");
  equal(url.href, "https://studio.wattlang.site/", "Unexpected Studio deployment origin");
  return { ...receipt, status: "succeeded", url: url.href, liveCatalog: observed.liveCatalog };
}

if (import.meta.main) {
  const [mode, stageFile, metadata, work] = process.argv.slice(2);
  ok(["preflight", "published"].includes(mode) && process.argv.length === 6,
    "Usage: node studio/sites-receipt.mjs preflight|published STAGE.json METADATA.json WORK");
  const stage = JSON.parse(readFileSync(stageFile));
  const result = verify(stage, JSON.parse(readFileSync(metadata)), work, mode === "published");
  console.log(JSON.stringify(result, null, 2));
}
