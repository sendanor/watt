import { runtimeExports } from "./policy.mjs";
// The compiler can read a snapshot and write only the requested artifacts. It has
// no handles for D1, the network, settings, or the user's live disk.
const utf8 = new TextEncoder();
const fileBytes = input => input instanceof Uint8Array ? input : utf8.encode(input);
const decode = (bytes) => new TextDecoder().decode(bytes);

// A profile operand is one complete WAT literal. Neither the bundled
// shell nor a pin may drop a leading U+FEFF or replace malformed UTF-8.
const profileWord = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true });
function launchWord(mode, words, bytes) {
  return mode === 3 && words[0] === "profile2" ? profileWord.decode(bytes) : decode(bytes);
}

export function executeWasi(module, args, files, prompt, generate, host = {}) {
  const argv = args.map((s) => utf8.encode(s + "\0"));
  const handles = new Map([[0, { bytes: fileBytes(prompt), offset: 0 }]]);
  const output = [];
  const writes = new Map();
  let descriptor = 4,
    memory,
    view;
  const get = (p) => view.getUint32(p, true);
  const put = (p, v) => view.setUint32(p, v, true);
  const stop = {};
  const wasi = {
    args_sizes_get(n, p) {
      put(n, argv.length);
      put(
        p,
        argv.reduce((sum, v) => sum + v.length, 0),
      );
      return 0;
    },
    args_get(list, base) {
      for (const arg of argv) {
        put(list, base);
        memory.set(arg, base);
        list += 4;
        base += arg.length;
      }
      return 0;
    },
    fd_prestat_get(fd, p) {
      if (fd !== 3) return 8;
      put(p, 0);
      put(p + 4, 5);
      return 0;
    },
    fd_prestat_dir_name(fd, p) {
      memory.set(utf8.encode("/home"), p);
      return 0;
    },
    path_open(fd, _, p, n, flags, rights, inherit, options, out) {
      const name = decode(memory.subarray(p, p + n));
      if (fd !== 3) return 8;
      if (host.exclusive && (flags !== 5 || rights !== 64n || writes.has(name))) return 76;
      const write = flags !== 0;
      if (write && !(host.outputs ?? ["result.wasm"]).includes(name)) return 76;
      if (write) writes.set(name, new Uint8Array());
      if (!write && !Object.hasOwn(files, name)) return 44;
      handles.set(++descriptor, {
        write: write ? name : null,
        offset: 0,
        bytes: write ? null : fileBytes(files[name]),
      });
      put(out, descriptor);
      return 0;
    },
    fd_read(fd, vec, count, done) {
      const handle = handles.get(fd);
      if (!handle?.bytes || count !== 1) return 8;
      const bytes = handle.bytes.subarray(handle.offset, handle.offset + get(vec + 4));
      memory.set(bytes, get(vec));
      handle.offset += bytes.length;
      put(done, bytes.length);
      return 0;
    },
    fd_write(fd, vec, count, done) {
      const file = handles.get(fd)?.write;
      if (count !== 1 || (!file && fd !== 1 && fd !== 2)) return 8;
      const bytes = memory.slice(get(vec), get(vec) + get(vec + 4));
      if (file) {
        const previous = writes.get(file);
        const next = new Uint8Array(previous.length + bytes.length);
        next.set(previous);
        next.set(bytes, previous.length);
        writes.set(file, next);
      } else output.push(bytes);
      put(done, bytes.length);
      return 0;
    },
    fd_close(fd) {
      handles.delete(fd);
      return 0;
    },
    proc_exit(code) {
      if (code) throw wasiError(module, code, stdout().trim());
      throw stop;
    },
  };
  // A UTF-8 character may straddle successive writes from tools.wasm.
  function stdout() {
    const decoder = new TextDecoder();
    return output.map((bytes) => decoder.decode(bytes, { stream: true })).join("") + decoder.decode();
  }
  const imports = {
    watt_host_v1: {
      launch(mode, count, table) {
        const args = [];
        for (let i = 0; i < count; i++) {
          const start = get(table + i * 4);
          args.push(launchWord(mode, args, memory.subarray(start, memory.indexOf(0, start))));
        }
        host.launch(mode, args);
        return 0;
      },
      name(index, pointer) {
        const bytes = utf8.encode(host.names[index] ?? "");
        memory.set(bytes, pointer);
        return bytes.length;
      },
    },
    wasi_snapshot_preview1: wasi,
    watt_ai_v1: {
      generate: (p, n, to, max) => {
        const bytes = utf8.encode(generate(decode(memory.subarray(p, p + n))));
        if (bytes.length > max) return -2;
        memory.set(bytes, to);
        return bytes.length;
      },
    },
  };
  // memory.grow detaches previous views. Refresh at the import boundary
  // before reading pointers, including paths and iovecs in the old pages.
  for (const namespace of Object.values(imports)) {
    for (const [name, invoke] of Object.entries(namespace)) {
      namespace[name] = (...args) => {
        const buffer = instance.exports.memory.buffer;
        if (memory?.buffer !== buffer) {
          memory = new Uint8Array(buffer);
          view = new DataView(buffer);
        }
        return invoke(...args);
      };
    }
  }
  const instance = new WebAssembly.Instance(module.module ?? module, imports);
  if (module.explainLimit) instance.exports.watt_explain_bytes.value = module.explainLimit;
  if (module.lintLimit) instance.exports.watt_lint_diagnostics.value = module.lintLimit;
  if (module.caseLimit) instance.exports.watt_test_cases.value = module.caseLimit;
  try {
    instance.exports._start();
  } catch (e) {
    if (e !== stop) throw e;
  }
  return { artifact: writes.get("result.wasm"), writes, output: stdout() };
}

// Only the bundled ask.watt command gets this capability. Replay it with the
// answer after the async host call. The guest never sees a key or a URL.
export async function ask(module, prompt, send) {
  let question;
  const input = prompt.replace(/[\r\n]+/g, " ") + "\n";
  if (utf8.encode(input).length > 8193) throw Error("Question exceeds 8192 bytes");
  executeWasi(module, [], {}, input, (text) => {
    question = text;
    return "pending";
  });
  const reply = await send(question);
  return executeWasi(module, [], {}, input, () => reply).output.trim();
}

export function compile(compiler, files, path, test = false) {
  const args = ["watt", ...(test ? ["test", "--emit-wasm"] : ["build"]), path, "-o", "result.wasm"];
  const { artifact } = executeWasi(compiler, args, files, "");
  if (!artifact) throw Error("Compiler returned no module");
  return artifact;
}

// The WATT shell supplies a complete module. No source on the user's
// disk, private compiler or other tool is part of this evaluation.
export function evaluate(modules, operation, source) {
  try {
    if (operation === "doc")
      return executeWasi(modules.source, ["source.wasm", "repl", "repl"], { repl: source }, "").output;
    const binary = compile(modules.compiler, { "expr.watt": source }, "expr.watt");
    const vm = runtimeExports(modules.runtime);
    const start = vm.prepare(binary.length);
    new Uint8Array(vm.memory.buffer, start, binary.length).set(binary);
    const length = vm.evaluate(operation === "type");
    return decode(new Uint8Array(vm.memory.buffer, vm.output(), length));
  } catch (e) {
    return JSON.stringify({ kind: "diagnostic", message: e.message.slice(0, 600) });
  }
}

// Keep product validation separate from execution. Only the trusted Worker
// can fill this request-local buffer. Pinned index results have already passed
// the same validator in candidate.rs before crossing the candidate boundary.
export function productValidator(runtime, alreadyChecked = false) {
  let validator;
  return bytes => {
    if (!(bytes instanceof Uint8Array) || !bytes.length || bytes.length > (4 << 20)) return false;
    if (alreadyChecked) return true;
    validator ??= runtimeExports(runtime);
    const pointer = validator.prepare_product(bytes.length);
    new Uint8Array(validator.memory.buffer, pointer, bytes.length).set(bytes);
    return validator.valid_product() === 1;
  };
}

// The bundled compiler verifies hints as it builds. Pinned and replacement
// compilers must pass the interpreter's role 10 checks first. Compact the
// private result in place, retaining even nonminimal section size encodings.
export function stripCustom(runtime, bytes) {
  // Validate the full module before relying on its u32 section lengths.
  // This checks structure only and never instantiates the output.
  if (!productValidator(runtime)(bytes)) throw Error("Invalid Wasm compiler output");
  let write = 8;
  for (let read = 8; read < bytes.length;) {
    const start = read, id = bytes[read++];
    let size = 0, shift = 0, byte;
    do {
      byte = bytes[read++];
      size += (byte & 127) * 2 ** shift;
      shift += 7;
    } while (byte & 128);
    read += size;
    if (id !== 0) {
      bytes.copyWithin(write, start, read);
      write += read - start;
    }
  }
  return bytes.subarray(0, write);
}

// Preserve test provenance across execution adapters as specified in docs/studio-execution-service.md.
export function invoke(runtime, binary, suite = new Uint8Array(), call = "main", probes, measure, origin) {
  const vm = runtimeExports(runtime);
  // The trusted shell already parsed the arguments. WASI words cannot
  // contain NUL. Keep an explicit empty export distinct from no export.
  const argv = Array.isArray(call);
  const input = probes ?? utf8.encode(argv ? (call.length ? call.join("\0") : "main") : call);
  const size = binary.length + suite.length + input.length;
  if (size > 1048576) throw Error("Module exceeds 1 MiB");
  const start = vm.prepare(size);
  const bytes = new Uint8Array(vm.memory.buffer, start, size);
  bytes.set(binary);
  bytes.set(suite, binary.length);
  bytes.set(input, binary.length + suite.length);
  // Match execute in studio/runtime. Text calls retain their original format.
  const mode = probes !== undefined ? 1 : argv ? 2 : 0;
  // A paired build puts its entire policy in the suite. Both objects
  // must still belong to the same invocation, including a coverage retry.
  let role = 0;
  if (suite.length && origin) {
    if (binary === origin.target) role = 4;
    else if (binary === origin.binary && suite === origin.suite) role = 8;
  }
  const length = vm.execute(binary.length, suite.length, mode | role);
  if (length === -1) {
    if (!measure) return "Error: required coverage unavailable: provide source";
    return invoke(runtime, binary, suite, call, measure(), undefined, origin);
  }
  return decode(new Uint8Array(vm.memory.buffer, vm.output(), length));
}

// Never instantiate a user compiler in the Worker. Only the prebuilt
// interpreter sees its bytes. Frame lengths are little-endian u32 values.
export function candidate(runtime, code, args, files, outputs, role = 0, stdin = "", names = []) {
  return runCandidate(runtime, code, args, files, outputs, role, stdin, names);
}

// Only the bundled catalog travels separately. The private reader, arguments
// and trusted installation grants still have to fit in the ordinary frame.
export function pinnedLibrary(runtime, code, args, outputs, catalog) {
  return runCandidate(runtime, code, args, {}, outputs, 4, "", [], catalog);
}

function runCandidate(runtime, code, args, files, outputs, role, stdin, names, catalog) {
  const fields = [
    code,
    ...[stdin, ...args, ...outputs, ...names, ...Object.entries(files).flat()].map(fileBytes),
  ];
  const size = fields.reduce((n, field) => n + 4 + field.length, 0);
  if (size > 1048576) throw Error("compiler: snapshot exceeds 1 MiB");
  const vm = runtimeExports(runtime);
  if (catalog) {
    const ptr = vm.prepare_catalog(catalog.length);
    new Uint8Array(vm.memory.buffer, ptr, catalog.length).set(catalog);
  }
  let p = vm.prepare(size);
  const bytes = new Uint8Array(vm.memory.buffer);
  const view = new DataView(bytes.buffer);
  for (const field of fields) {
    view.setUint32(p, field.length, true);
    bytes.set(field, p + 4);
    p += 4 + field.length;
  }
  const length = vm.candidate(args.length, outputs.length, names.length, role);
  if (length < 0) throw Error("compiler: " + decode(new Uint8Array(vm.memory.buffer, vm.output(), -length)));
  const result = new DataView(vm.memory.buffer, vm.artifact(), length);
  // Only the trusted interpreter can produce the length of a verified export.
  // Empty guest output, including empty stdout, still has two frame prefixes.
  if (catalog && catalog.length + 9 > 1048576 && role === 4 && !outputs.length &&
      args.length === 2 && args[0] === "library.wasm" && args[1] === "export") {
    if (length !== 4 || result.getUint32(0, true) !== catalog.length + 1)
      throw Error("Incomplete library export");
    return null;
  }
  const writes = new Map();
  p = 0;
  function next() {
    const n = result.getUint32(p, true);
    const field = new Uint8Array(result.buffer, result.byteOffset + p + 4, n).slice();
    p += 4 + n;
    return field;
  }
  for (const path of outputs) writes.set(path, next());
  // Private index records must retain every byte for canonical comparison.
  const metadata = role === 2 && args.length === 5 && args[0] === "source.wasm" &&
    args[1] === "index-entry" && args[3] === "meta";
  const output = metadata
    ? new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(next())
    : decode(next());
  if (role === 5 || role === 6 || role === 9) {
    const stderr = decode(next());
    const status = result.getUint8(p++);
    const paths = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true });
    while (p < length) writes.set(paths.decode(next()), next());
    return { stdout: output, stderr, status, writes };
  }
  const data = next();
  const calls = [];
  for (let i = 0; i < data.length; ) {
    const mode = data[i++],
      count = data[i++];
    const argv = [];
    for (let j = 0; j < count; j++) {
      const end = data.indexOf(0, i);
      argv.push(launchWord(mode, argv, data.subarray(i, end)));
      i = end + 1;
    }
    calls.push([mode, argv]);
  }
  return { writes, output, calls };
}

// Keep the diagnostic tied to its original error and WASI module. A trap
// or host exception with the same text must not pass as compiler output.
const diagnostics = new WeakMap();
function wasiError(module, code, output) {
  const error = new Error(output || "WASI exit " + code);
  if (code === 2) diagnostics.set(error, { module, message: error.message });
  return error;
}

export function wasiDiagnostic(error, module) {
  const exit = diagnostics.get(error);
  return exit && exit.module === module ? exit.message : "";
}
