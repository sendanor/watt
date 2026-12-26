// Run with WATT set to the CLI and the shell, source and compiler Wasm paths.
import assert from "node:assert/strict"
import { spawn, spawnSync } from "node:child_process"
import { once } from "node:events"
import { copyFileSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { defaultHostEnv } from "./default-host-env.mjs"

const cli = resolve(process.env.WATT || "target/debug/watt")
const modules = ["watt.wasm", "source.wasm", "compiler.wasm"]
assert.equal(process.argv.length, modules.length + 2)
const cwd = mkdtempSync(join(tmpdir(), "watt-query-names-"))
const options = { cwd, env: defaultHostEnv }
const names = ["--root", "--stdin", "--parameter-hints", "--type"]
const source = "(module $saved\n" + names.map(n => "  (func $" + n + ")").join("\n") + ")\n"
const draft = source.replace("$saved", "$draft")

function run(args, input) {
  const result = spawnSync(cli, args, { ...options, input, timeout: 60000 })
  if (result.error) throw result.error
  assert.equal(result.status, 0, args.join(" ") + "\n" + result.stderr)
  return result.stdout.toString("utf8")
}

async function rejectBeforeRead(args, message) {
  // Leave the writer open. A malformed query must terminate before reading a draft.
  const child = spawn(cli, args, { ...options, timeout: 30000 })
  let stdout = "", stderr = ""
  child.stdout.on("data", chunk => { stdout += chunk })
  child.stderr.on("data", chunk => { stderr += chunk })
  const [status, signal] = await once(child, "close")
  assert.equal(signal, null, args.join(" "))
  assert.equal(status, 2, args.join(" "))
  assert.equal(stdout, "")
  assert.ok(stderr.includes(message), stderr)
}

try {
  modules.forEach((name, i) => copyFileSync(process.argv[i + 2], join(cwd, name)))
  writeFileSync(join(cwd, "flags.wat"), source)
  run(["disk", "create", "qa.disk", ...modules, "flags.wat"])
  const before = readFileSync(join(cwd, "qa.disk"))
  const saved = names.map(name => ["query", "flags.wat", "--symbol", name])
  saved.push(["query", "--root", ".", "flags.wat", "--symbol", "--root"],
    ["query", "flags.wat", "--symbol", "--root", "--root", "."])
  const formats = ["json", "source"].flatMap(format => [
    ["query", "--format", format, "flags.wat"],
    ["query", "flags.wat", "--format", format],
  ])
  const input = [...saved, ...formats].map(args => args.join(" ") + "\n").join("") + "exit\n"
  const shell = ["run", "--shell", "--disk", "qa.disk", "watt.wasm"]
  const transcript = run(shell, input)
  const json = run(["query", "flags.wat"])
  const expected = json.repeat(2) + source.repeat(2)
  assert.equal(formats.map(args => run(args)).join(""), expected)
  assert.ok(transcript.endsWith(expected))
  const guest = transcript.slice(0, -expected.length).trimEnd().split("\n").map(line => JSON.parse(line))
  assert.equal(guest.length, saved.length)
  for (const [i, args] of saved.entries()) {
    const name = args[args.indexOf("--symbol") + 1]
    assert.equal(guest[i].module, "$saved")
    assert.deepEqual(guest[i].symbols.map(s => s.name), [name])
    assert.deepEqual(JSON.parse(run(args)), guest[i])
  }
  for (const args of [
    ["query", "--stdin", "flags.wat", "--symbol", "--stdin"],
    ["query", "flags.wat", "--symbol", "--stdin", "--stdin"],
  ]) {
    const expected = JSON.parse(run([...shell, "--", ...args], draft))
    assert.equal(expected.module, "$draft")
    assert.deepEqual(expected.symbols.map(s => s.name), ["--stdin"])
    assert.deepEqual(JSON.parse(run(args, draft)), expected)
  }
  for (const option of ["--symbol", "--root", "--format"]) {
    await rejectBeforeRead(["query", "flags.wat", "--stdin", option], option)
  }
  for (const prefix of [[], [...shell, "--"]]) {
    const message = prefix.length ? "usage:" : "unknown query format"
    await rejectBeforeRead([...prefix, "query", "absent.wat", "--format", "unknown"], message)
    await rejectBeforeRead([...prefix, "query", "--format", "tasks", "flags.wat", "--stdin"], message)
  }
  assert.equal(readFileSync(join(cwd, "flags.wat"), "utf8"), source)
  assert.deepEqual(readFileSync(join(cwd, "qa.disk")), before)
} finally {
  rmSync(cwd, { recursive: true, force: true })
}
