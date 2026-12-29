// Operator-only acceptance for a pre-authorized native build worker. The
// launcher pins the endpoint and command, passes a fresh ChildProcess with
// binary pipes and separately drains/checks its stderr. No paths, commands or
// authority come from the peer. The expected Wasm is an independent local build.
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { hrtime } from 'node:process';
import { setTimeout as sleep } from 'node:timers/promises';

const entry = 'main.watt';
const digest = bytes => createHash('sha256').update(bytes).digest();
const hex = bytes => digest(bytes).toString('hex');

// Match snapshot::seal, including path order and binary member digests.
function snapshotOf(directory, names) {
  const sha = createHash('sha256').update('watt-source-snapshot-v1\0');
  function number(n) {
    const bytes = Buffer.alloc(8);
    bytes.writeBigUInt64LE(BigInt(n));
    sha.update(bytes);
  }
  function field(name) {
    number(Buffer.byteLength(name));
    sha.update(name);
  }
  field(entry);
  number(names.length);
  for (const name of names) {
    const bytes = readFileSync(new URL(directory + name, import.meta.url));
    field(name);
    number(bytes.length);
    sha.update(digest(bytes));
  }
  return sha.digest('hex');
}

export function fixtureSnapshot() {
  return snapshotOf('./project/', ['lib/size.watt', entry]);
}

export function secondProjectSnapshot() {
  const snapshot = snapshotOf('./scheduler/short/', [entry]);
  assert.equal(snapshot, '77a3013ade91bf074f50f75a51828dd4becd2fcdb664ee14e25195d628bb609f');
  return snapshot;
}

// One request at a time. Reject extra lines, banners, invalid UTF-8,
// duplicate keys and numbers that cannot round-trip in the native replies.
async function* replies(pipe) {
  let partial = Buffer.alloc(0);
  for await (const chunk of pipe) {
    assert(Buffer.isBuffer(chunk) && partial.length + chunk.length <= 65536, 'bad MCP frame');
    partial = Buffer.concat([partial, chunk]);
    const end = partial.indexOf(10);
    if (end < 0) continue;
    assert.equal(end, partial.length - 1, 'unexpected extra MCP data');
    const line = new TextDecoder('utf-8', { fatal: true, ignoreBOM: true })
      .decode(partial.subarray(0, end));
    const reply = JSON.parse(line);
    assert(JSON.stringify(reply) === line, 'noncanonical MCP reply');
    partial = Buffer.alloc(0);
    yield reply;
  }
  assert.equal(partial.length, 0, 'truncated MCP reply');
}

function duration(value) {
  assert(Number.isSafeInteger(value.secs) && value.secs >= 0);
  assert(Number.isInteger(value.nanos) && value.nanos >= 0 && value.nanos < 1e9);
  return BigInt(value.secs) * 1000000000n + BigInt(value.nanos);
}

// Call immediately after spawn. This routine owns stdin/stdout and waits for
// close even on failure. Closing the transport does not cancel a server job.
export async function confirmRemote(child, manifest, expectedWasm, timeoutMs = 30000) {
  return confirm(child, manifest, expectedWasm, timeoutMs, false);
}

// Separate, explicitly authorized acceptance on an ordinary reserved socket.
// The operator must exclude every source writer for the full lifetime and
// verify short.wasm independently in the fresh private output directory.
// The manifest is a local expectation. It never grants access over MCP.
export async function confirmSecondProject(child, manifest, expectedWasm, timeoutMs = 30000) {
  return confirm(child, manifest, expectedWasm, timeoutMs, true);
}

async function confirm(child, manifest, expectedWasm, timeoutMs, second) {
  const start = hrtime.bigint();
  const started_at = new Date().toISOString();
  const stages = [];
  const closed = new Promise(resolve => {
    child.once('close', (code, signal) => resolve({ code, signal }));
  });
  const control = new AbortController();
  const stop = error => {
    if (control.signal.aborted) return;
    control.abort(error);
    child.stdin.destroy();
    child.stdout.destroy();
    if (child.exitCode === null && child.signalCode === null) child.kill('SIGKILL');
  };
  child.on('error', stop);
  child.stdin.on('error', stop);
  child.stdout.on('error', stop);
  const responses = replies(child.stdout);
  let timer;
  let id = 0;
  function stamp(name, time, details = {}) {
    const end = hrtime.bigint();
    stages.push({ name, start_ns: String(time), end_ns: String(end),
      elapsed_ns: String(end - time), ...details });
  }
  async function send(method, params, notification = false) {
    control.signal.throwIfAborted();
    const message = { jsonrpc: '2.0', method, params };
    if (!notification) message.id = ++id;
    child.stdin.write(JSON.stringify(message) + '\n');
    if (notification) return;
    const { value, done } = await responses.next();
    assert(!done && value.jsonrpc === '2.0' && value.id === id && !('error' in value),
      'missing, rejected or mismatched MCP response');
    return value.result;
  }
  async function call(name, args, op) {
    const time = hrtime.bigint();
    const result = await send('tools/call', { name, arguments: args });
    const data = result.structuredContent;
    assert(result.isError === false && data?.op === op && result.content.length === 1 &&
      result.content[0].type === 'text' && result.content[0].text === JSON.stringify(data),
      'unexpected ' + name + ' response');
    if ('job' in args) assert.equal(data.job ?? data.receipt?.identity.job, args.job);
    stamp(name, time, op === 'status' ? { status: data.status } : args);
    return data;
  }

  async function denied(name, args) {
    const time = hrtime.bigint();
    const result = await send('tools/call', { name, arguments: args });
    assert.deepEqual(result, { isError: true, content: [{ type: 'text', text: 'Build operation failed.' }] });
    stamp(name, time, { ...args, denied: true });
  }
  async function exercise(recipe, expected, { project, compiler_sha256, snapshot }) {
    const chunks = [];
    const { identity } = await call('build_submit', { recipe, source: entry }, 'submit');
    const { job } = identity;
    assert.match(job, /^\d+-\d+-\d+$/);
    assert.equal(identity.version, 1);
    assert.equal(identity.project, project);
    assert.equal(identity.snapshot, snapshot);
    assert.equal(identity.compiler_sha256, compiler_sha256);
    assert.equal(identity.entry, entry);
    assert.equal(identity.recipe, recipe === 'build' ? 'Build' : 'Test');
    assert(Number.isSafeInteger(identity.generation) && identity.generation > 0);

    let queued = 0n;
    let running = false;
    for (;;) {
      const row = await call('build_status', { job }, 'status');
      assert.equal(row.project, project);
      assert.equal(row.worker, 'local'); // The remote broker owns its worker.
      const wait = duration(row.queued_for);
      assert(running ? wait === queued : wait >= queued);
      queued = wait;
      if (row.status === 'Succeeded') break;
      assert(row.status === 'Running' || (!running && row.status === 'Queued'),
        'build failed, was cancelled or returned an invalid state');
      running = row.status === 'Running';
      await sleep(50, undefined, { signal: control.signal });
    }
    const { receipt } = await call('build_result', { job }, 'result');
    assert.deepEqual(receipt.identity, identity);
    assert.equal(receipt.status, 'Succeeded');
    assert.equal(receipt.exit_code, 0);
    assert.equal(receipt.error, null);
    assert.equal(duration(receipt.queued_for), queued);
    duration(receipt.elapsed);

    const { artifacts } = await call('build_artifact_list', { job }, 'list');
    assert.deepEqual(artifacts, expected.map(([name, media_type, bytes]) =>
      ({ name, media_type, length: bytes.length, sha256: hex(bytes) })));
    for (const [i, artifact] of artifacts.entries()) {
      const bytes = expected[i][2];
      const received = createHash('sha256');
      // Deliberately exercise a nonzero offset even for the small fixture.
      for (let offset = 0; offset < bytes.length;) {
        const length = Math.min(offset === 0 ? 8 : 4096, bytes.length - offset);
        const part = await call('build_artifact_get',
          { job, artifact: artifact.name, offset, length }, 'get');
        assert.equal(part.offset, offset);
        assert.deepEqual(part.artifact, artifact);
        const slice = bytes.subarray(offset, offset + length);
        assert.deepEqual(part.bytes, [...slice]);
        const data = Buffer.from(part.bytes);
        chunks.push({ artifact: artifact.name, offset, length, sha256: hex(data) });
        received.update(data);
        offset += length;
      }
      assert.equal(received.digest('hex'), artifact.sha256);
    }
    return { receipt, artifacts, chunks };
  }

  try {
    assert(Number.isInteger(timeoutMs) && timeoutMs > 0 && timeoutMs <= 2147483647);
    timer = setTimeout(() => stop(new Error('MCP acceptance deadline exceeded')), timeoutMs);
    const { project, compiler_sha256, snapshot } = manifest;
    assert(typeof project === 'string' && project.length > 0);
    assert(typeof compiler_sha256 === 'string' && /^[0-9a-f]{64}$/.test(compiler_sha256));
    if (second) {
      assert(!('durable' in manifest) && !('saved_test' in manifest));
      assert.equal(manifest.immutable_source, true);
      assert.deepEqual(manifest.grants,
        { build: true, test: true, read: true, cancel: false, pull: true });
      assert.equal(snapshot, secondProjectSnapshot());
    } else {
      assert.equal(snapshot, fixtureSnapshot());
    }
    assert(expectedWasm instanceof Uint8Array && expectedWasm.length >= 8);
    const module = Buffer.from(expectedWasm);
    assert(module.subarray(0, 8).equals(Buffer.from('0061736d01000000', 'hex')));
    const expected = [
      ['stderr', 'application/octet-stream', Buffer.from('build cache: bypass (disabled)\n')],
      ['module.wasm', 'application/wasm', module],
    ];
    const pin = { project, compiler_sha256, snapshot };
    const protocolVersion = '2025-11-25';
    const init = hrtime.bigint();
    const hello = await send('initialize', { protocolVersion, capabilities: {},
      clientInfo: { name: 'watt-acceptance', version: '1' } });
    assert.equal(hello.protocolVersion, protocolVersion);
    assert.equal(hello.serverInfo.name, 'watt-build');
    assert.deepEqual(hello.capabilities.tools, {});
    await send('notifications/initialized', {}, true);
    stamp('initialize', init);
    const build = await exercise('build', expected, pin);
    if (second) {
      const job = build.receipt.identity.job;
      const args = { job, artifact: 'module.wasm', destination: 'short.wasm' };
      build.pull = await call('build_artifact_pull', args, 'pull');
      assert.deepEqual(build.pull,
        { op: 'pull', job, artifact: build.artifacts[1], destination: args.destination });
      // Only after a complete positive reply, deliberately check no-replace
      // at the same name. An uncertain reply never causes a second request.
      await denied('build_artifact_pull', args);
      build.test = await exercise('test', [
        ['stdout', 'application/octet-stream', Buffer.from('PASS test_main (1)\nPASS test_add (1)\n')],
        ['stderr', 'application/octet-stream', Buffer.from('build cache: bypass (disabled)\n' +
          'test cache: bypass (requires an ordinary compiled suite and target)\n')],
      ], pin);
      const test = build.test.receipt.identity;
      assert.notEqual(test.job, job);
      assert.equal(test.generation, build.receipt.identity.generation);
      await denied('build_artifact_get', { job: test.job, artifact: 'module.wasm' });
      const old = await call('build_result', { job }, 'result');
      assert.deepEqual(old.receipt, build.receipt);
    }
    const shutdown = hrtime.bigint();
    child.stdin.end();
    assert((await responses.next()).done, 'trailing MCP reply');
    const transport = await closed;
    control.signal.throwIfAborted();
    assert.deepEqual(transport, { code: 0, signal: null });
    stamp('shutdown', shutdown);
    return { started_at, elapsed_ns: String(hrtime.bigint() - start),
      stages, ...build, transport };
  } catch (error) {
    stop(error);
    throw control.signal.reason;
  } finally {
    await closed;
    clearTimeout(timer);
  }
}
