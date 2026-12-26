// WATT=... node scripts/check-cr-comments.mjs shell.wasm source.wasm compiler.wasm
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { copyFileSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { defaultHostEnv } from "./default-host-env.mjs"

const cli = resolve(process.env.WATT || join(import.meta.dirname, "../target/debug/watt"))
const modules = ["watt.wasm", "source.wasm", "compiler.wasm"]
assert.equal(process.argv.length, 5, "Supply the shell, source and compiler modules")
const dir = mkdtempSync(join(tmpdir(), "watt-cr-comments-"))
const endings = { lf: "\n", crlf: "\r\n", cr: "\r" }
const names = Object.keys(endings)

function run(args, input) {
  const result = spawnSync(cli, args, { cwd: dir, env: defaultHostEnv, input, timeout: 60000 })
  if (result.error) throw result.error
  assert.equal(result.status, 0, args.join(" ") + "\n" + result.stderr)
  return result.stdout
}

function check(read, route) {
  const control = read("lf.wasm")
  for (const name of names) {
    assert.ok(read(name + ".wat").includes(";; ää 🌍"), route + " lost the comment")
    for (const suffix of [".wasm", "-formatted.wasm"]) {
      const file = name + suffix
      const bytes = read(file)
      const instance = new WebAssembly.Instance(new WebAssembly.Module(bytes))
      assert.equal(instance.exports.probe(), 7, route + " " + file)
      assert.deepEqual(bytes, control, route + " " + file)
    }
  }
}

try {
  modules.forEach((name, i) => copyFileSync(process.argv[i + 2], join(dir, name)))
  for (const [name, ending] of Object.entries(endings)) {
    // If a line comment swallows the add, this module still validates but returns 5.
    writeFileSync(join(dir, name + ".wat"),
      '(module (func $probe (export "probe") (result i32)\n' +
      '  i32.const 5 ;; ää 🌍' + ending + '  i32.const 2 i32.add\n))\n')
  }
  run(["disk", "create", "qa.disk", ...modules, ...names.map(n => n + ".wat")])
  const commands = []
  for (const name of names) {
    const file = name + ".wat"
    run(["build", file, "-o", name + ".wasm"])
    run(["fmt", file, "--write"])
    run(["fmt", file, "--check"])
    run(["build", file, "-o", name + "-formatted.wasm"])
    commands.push("build " + file + " " + name + ".wasm", "fmt " + file + " --write",
      "fmt " + file + " --check", "build " + file + " " + name + "-formatted.wasm")
  }
  check(file => readFileSync(join(dir, file)), "native")
  run(["run", "--shell", "--disk", "qa.disk", "watt.wasm"], [...commands, "exit", ""].join("\n"))
  check(file => run(["disk", "cat", "qa.disk", file]), "WATTLE")
  console.log("CR, CRLF and LF end line comments before and after formatting on both routes.")
} finally {
  rmSync(dir, { recursive: true, force: true })
}
