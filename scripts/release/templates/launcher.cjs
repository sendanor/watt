#!/usr/bin/env node
'use strict';

const fs = require('node:fs');
const path = require('node:path');
const { createHash } = require('node:crypto');
const { spawnSync } = require('node:child_process');
const pins = __WATT_RECEIPTS__;

function requireValid(condition, message) {
  if (!condition) throw new Error(message);
}

function checkDirectory(dir) {
  requireValid(fs.lstatSync(dir).isDirectory(), 'linked or invalid package directory');
}

function verifiedFile(file, expected) {
  const stat = fs.lstatSync(file);
  requireValid(stat.isFile() && stat.nlink === 1 && stat.size <= 64 * 1024 * 1024,
    'expected a regular single-link file');
  const bytes = fs.readFileSync(file);
  requireValid(createHash('sha256').update(bytes).digest('hex') === expected,
    'integrity check failed for ' + path.basename(file));
  return bytes;
}

function correctArchitecture(bytes, system, cpu) {
  if (bytes.length < 64) return false;
  const arm = cpu === 'arm64';
  if (system === 'linux') {
    return bytes.toString('hex', 0, 6) === '7f454c460201'
      && bytes.readUInt16LE(18) === (arm ? 183 : 62);
  }
  if (system === 'darwin') {
    return bytes.readUInt32LE(0) === 0xfeedfacf
      && bytes.readUInt32LE(4) === (arm ? 0x100000c : 0x1000007);
  }
  const pe = bytes.readUInt32LE(60);
  return system === 'win32' && bytes.readUInt16LE(0) === 0x5a4d
    && pe <= bytes.length - 6 && bytes.readUInt32LE(pe) === 0x4550
    && bytes.readUInt16LE(pe + 4) === (arm ? 0xaa64 : 0x8664);
}

// npm installs optional dependencies under the package or hoists them to
// its sibling scope. Never search the caller's directory, NODE_PATH or PATH.
function dependency(root, name) {
  const nested = path.join(root, 'node_modules');
  const sibling = path.dirname(root);
  requireValid(path.basename(sibling) === '@sendanor'
    && path.basename(path.dirname(sibling)) === 'node_modules', 'unexpected npm package layout');
  for (const dir of [nested, path.dirname(sibling)]) {
    try {
      checkDirectory(dir);
      checkDirectory(path.join(dir, '@sendanor'));
      const candidate = path.join(dir, name);
      checkDirectory(candidate);
      return candidate;
    } catch (error) {
      if (error.code !== 'ENOENT') throw error;
    }
  }
  throw new Error('missing ' + name + '@' + pins.version + '. Reinstall with --include=optional.');
}

function launch() {
  const { platform, arch } = process;
  const name = '@sendanor/watt-' + platform + '-' + arch;
  requireValid(Object.hasOwn(pins.native, name), 'unsupported platform ' + platform + '-' + arch);
  if (platform === 'linux') {
    const glibc = process.report?.getReport()?.header?.glibcVersionRuntime;
    const match = /^(\d+)\.(\d+)$/.exec(glibc);
    requireValid(match && (+match[1] > 2 || (+match[1] === 2 && +match[2] >= 39)),
      'Linux requires glibc 2.39 or newer');
  }
  const root = path.dirname(__dirname);
  checkDirectory(root);
  verifiedFile(path.join(root, 'package.json'), pins.manifest);
  const dir = dependency(root, name);
  const pin = pins.native[name];
  // The pinned manifest covers name, version, source, OS, CPU and ABI.
  verifiedFile(path.join(dir, 'package.json'), pin.manifest);
  checkDirectory(path.join(dir, 'native'));
  const exe = path.join(dir, 'native', platform === 'win32' ? 'watt.exe' : 'watt');
  const bytes = verifiedFile(exe, pin.binary);
  requireValid(correctArchitecture(bytes, platform, arch), 'wrong executable architecture');
  fs.accessSync(exe, fs.constants.X_OK);
  const result = spawnSync(exe, process.argv.slice(2), { stdio: 'inherit', shell: false });
  if (result.error) throw result.error;
  if (result.signal) {
    process.exitCode = 1;
    process.kill(process.pid, result.signal);
  } else {
    process.exitCode = result.status ?? 1;
  }
}

try {
  launch();
} catch (error) {
  console.error('watt: ' + error.message);
  process.exitCode = 1;
}
