// Local-only Node server for the existing Studio service. No Cloudflare
// binding, Sites credentials or second browser-side execution engine.
import { createServer } from "node:http";
import { Readable } from "node:stream";
import { mkdirSync, lstatSync, readFileSync, realpathSync, writeFileSync } from "node:fs";
import { createHash, randomBytes } from "node:crypto";
import { resolve, join, sep } from "node:path";
import { fileURLToPath } from "node:url";
import { execFileSync } from "node:child_process";
import evidence from "../../scripts/mcp/evidence.cjs";
import { d1, openDatabase } from "./database.mjs";
import { initOwner, localAuth } from "./auth.mjs";
import { localHandler } from "./handler.mjs";

const root = fileURLToPath(new URL("../../", import.meta.url));
const migrations = join(root, "studio/site/drizzle");
const names = ["compiler", "runtime", "ask", "watt", "tools", "source", "library", "measure", "editor"];
const sha = bytes => createHash("sha256").update(bytes).digest("hex");

function privatePath(path, directory) {
  const stat = lstatSync(path);
  if (!(directory ? stat.isDirectory() : stat.isFile()) || stat.isSymbolicLink() ||
      (stat.mode & 0o077) !== 0 || (process.getuid && stat.uid !== process.getuid()))
    throw Error("Local Studio state must be private and owned by this user");
  return realpathSync(path);
}

export function initialize(path) {
  const dir = resolve(path);
  mkdirSync(dir, { mode: 0o700 }); // Refuse to overwrite any existing state.
  const key = randomBytes(32).toString("hex");
  writeFileSync(join(dir, "settings.key"), key, { flag: "wx", mode: 0o600 });
  const dbPath = join(dir, "studio.sqlite");
  writeFileSync(dbPath, "", { flag: "wx", mode: 0o600 });
  const database = openDatabase(dbPath, migrations);
  try { return initOwner(database); }
  finally { database.close(); }
}

export function openState(path) {
  const dir = privatePath(resolve(path), true);
  const key = readFileSync(privatePath(join(dir, "settings.key"), false), "utf8");
  if (!/^[0-9a-f]{64}$/.test(key)) throw Error("Invalid local settings key");
  const database = openDatabase(privatePath(join(dir, "studio.sqlite"), false), migrations);
  try {
    return { dir, database, auth: localAuth(database), env: { DB: d1(database), WATT_SETTINGS_KEY: key } };
  } catch (error) {
    database.close();
    throw error;
  }
}

function loadStage(path) {
  const dir = realpathSync(resolve(path));
  const manifest = JSON.parse(readFileSync(join(dir, "local-stage.json"), "utf8"));
  const revision = execFileSync("git", ["-C", root, "rev-parse", "HEAD"], { encoding: "utf8" }).trim();
  if (manifest.version !== 1 || manifest.revision !== revision) throw Error("Stage and server source revisions differ");
  const modules = { reviewFindings: evidence.reviewFindings };
  const expected = [...names.map(name => "worker/" + name + ".wasm"), "public/library.json"];
  const files = Object.keys(manifest.files ?? {});
  if (files.length !== expected.length || expected.some(name => !files.includes(name))) throw Error("Incomplete local stage");
  for (const name of names) {
    const file = "worker/" + name + ".wasm";
    const bytes = readFileSync(join(dir, file));
    if (sha(bytes) !== manifest.files[file]) throw Error("Staged module digest mismatch");
    modules[name] = new WebAssembly.Module(bytes);
    if (["compiler", "editor", "source"].includes(name)) modules[name + "Bytes"] = bytes;
  }
  const catalog = readFileSync(join(dir, "public/library.json"));
  if (sha(catalog) !== manifest.files["public/library.json"]) throw Error("Staged catalog digest mismatch");
  modules.catalog = catalog.toString("utf8").trimEnd();
  if (!lstatSync(join(dir, "dist")).isDirectory()) throw Error("Build the local UI in this stage");
  const publicRoot = realpathSync(join(dir, "dist"));
  if (!publicRoot.startsWith(dir + sep) || !lstatSync(join(publicRoot, "index.html")).isFile())
    throw Error("Build the local UI first");
  if (sha(readFileSync(join(publicRoot, "library.json"))) !== manifest.files["public/library.json"])
    throw Error("Local UI catalog differs from the runner");
  return { modules, publicRoot, stage: dir };
}

// Bridge Node HTTP streams to Fetch Request/Response without reading an
// unbounded body. The shared service already enforces encoded byte limits.
export function listener(context) {
  const server = createServer({ maxHeaderSize: 16384, requestTimeout: 30_000 }, async (incoming, outgoing) => {
    try {
      const host = "127.0.0.1:" + incoming.socket.localPort;
      const hosts = incoming.rawHeaders.filter((value, i) => i % 2 === 0 && value.toLowerCase() === "host");
      if (incoming.headers.host !== host || hosts.length !== 1 ||
          !incoming.url?.startsWith("/") || incoming.url.startsWith("//") || incoming.url.includes("\\")) {
        outgoing.writeHead(403, { "Cache-Control": "no-store" }).end("Invalid local request");
        return;
      }
      const origin = "http://" + host;
      const options = { method: incoming.method, headers: incoming.headers };
      if (!["GET", "HEAD"].includes(incoming.method)) {
        options.body = Readable.toWeb(incoming);
        options.duplex = "half";
      }
      const request = new Request(origin + incoming.url, options);
      const response = await localHandler({ ...context, origin })(request);
      outgoing.writeHead(response.status, Object.fromEntries(response.headers));
      if (response.body) {
        const stream = Readable.fromWeb(response.body);
        outgoing.on("close", () => stream.destroy());
        stream.on("error", () => outgoing.destroy());
        stream.pipe(outgoing);
      } else outgoing.end();
    } catch {
      if (!outgoing.headersSent) outgoing.writeHead(400, { "Cache-Control": "no-store" }).end("Invalid local request");
      else outgoing.destroy();
    }
  });
  return server;
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.umask(0o077);
  const [command, statePath, stagePath, rawPort = "8787"] = process.argv.slice(2);
  if (command === "init" && statePath && !stagePath) {
    // The operator owns this terminal. This one-time value is not a server
    // log, URL, environment variable or stored plaintext credential.
    console.log("Save this local sign-in token in your password manager:");
    console.log(initialize(statePath));
  } else if (command === "serve" && statePath && stagePath && /^[0-9]+$/.test(rawPort) &&
             Number(rawPort) >= 1024 && Number(rawPort) <= 65535) {
    const state = openState(statePath);
    try {
      const staged = loadStage(stagePath);
      if (state.dir === staged.stage || state.dir.startsWith(staged.stage + sep)) throw Error("Keep private state outside the stage");
      const server = listener({ ...state, ...staged });
      server.on("close", () => state.database.close());
      for (const signal of ["SIGINT", "SIGTERM"]) process.once(signal, () => server.close());
      server.listen(Number(rawPort), "127.0.0.1", () => console.log("WATT Studio listening on http://127.0.0.1:" + rawPort));
    } catch (error) {
      state.database.close();
      throw error;
    }
  } else throw Error("Usage: node studio/local/server.mjs init STATE_DIR | serve STATE_DIR LOCAL_STAGE [PORT]");
}
