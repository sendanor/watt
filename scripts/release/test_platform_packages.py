"""Offline release fixtures. Synthetic executables are only inspected as data."""
import json
import os
from pathlib import Path
import struct
import subprocess
import tarfile
import tempfile
import unittest

import npm_platforms as npm

VERSION = "0.1.1"
SOURCE = "d" * 64


def elf_stub(platform, version=b"GLIBC_2.39", count=1):
    """Build just the ELF64 records checked by the packer, with no executable code."""
    data = bytearray(256)
    arm = platform == "linux-arm64"
    data[:6] = b"\x7fELF\x02\x01"
    struct.pack_into("<H", data, 18, 183 if arm else 62)
    struct.pack_into("<QQ", data, 32, 64, 120)
    struct.pack_into("<4H", data, 54, 56, 1, 64, 2)
    loader = b"/lib/ld-linux-aarch64.so.1\0" if arm else b"/lib64/ld-linux-x86-64.so.2\0"
    struct.pack_into("<I4xQ16xQ", data, 64, 3, 256, len(loader))
    data.extend(loader)
    struct.pack_into("<I16xQQII", data, 124, 0x6ffffffe, len(data), (count + 1) * 16, 1, 1)
    data.extend(struct.pack("<HHIII", 1, count, 0, 16, 0))
    for index in range(count):
        data.extend(struct.pack("<12xI", 16 if index + 1 < count else 0))
    struct.pack_into("<I16xQQ", data, 188, 3, len(data), len(version) + 1)
    data.extend(version + b"\0")
    return bytes(data)


# Exercise the exact packed launcher, substituting only the host and the
# child process boundary. No synthetic image is ever passed to the OS.
HARNESS = r"""
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const root = path.resolve('node_modules/@sendanor/watt');
const file = path.join(root, 'bin/watt.cjs');
const source = fs.readFileSync(file, 'utf8');
const meta = JSON.parse(fs.readFileSync(path.join(root, 'package.json')));
const args = ['file with spaces.watt', 'x&y', '*.wasm'];
function run(platform, arch, want, libc = '2.39', fail = false, code = source) {
  const mock = {platform, arch, argv:['node', file, ...args],
    report: {getReport: () => ({header: {glibcVersionRuntime: libc}})}};
  let message = '';
  let calls = 0;
  const spawnSync = (exe, argv, options) => {
    calls++;
    assert.equal(path.basename(exe), platform === 'win32' ? 'watt.exe' : 'watt');
    assert.equal(path.basename(path.dirname(path.dirname(exe))), 'watt-' + platform + '-' + arch);
    assert.deepEqual(argv, args);
    assert.equal(options.stdio, 'inherit');
    assert.equal(options.shell, false);
    return fail ? {error:new Error('spawn denied')} : {status:37};
  };
  vm.runInNewContext(code, {process:mock, __dirname:path.dirname(file),
    console:{error: line => message = line},
    require: key => key === 'node:child_process' ? {spawnSync} : require(key)});
  assert.equal(calls, (!want || fail) ? 1 : 0, message);
  assert.equal(mock.exitCode, want ? 1 : 37);
  if (want) assert.match(message, want);
}
for (const name of Object.keys(meta.optionalDependencies)) {
  const [, platform, arch] = name.split('-');
  run(platform, arch);
}
run('sunos', 'x64', /unsupported/);
run('linux', 'ia32', /unsupported/);
for (const value of ['2.38', 'musl', null]) run('linux', 'x64', /glibc/, value);
run('linux', 'x64', /spawn denied/, '2.40', true);
const dir = path.join(root, '../watt-linux-x64');
const exe = path.join(dir,'native/watt');
function mutate(target, replacement, expected, code = source) {
  fs.renameSync(target, target + '.old');
  try {
    replacement(target);
    run('linux', 'x64', expected, '2.39', false, code);
  } finally {
    fs.rmSync(target, {force:true});
    fs.renameSync(target + '.old',target);
  }
}
mutate(dir, () => {}, /missing/);
mutate(dir, p => fs.symlinkSync(p + '.old', p), /linked/);
mutate(exe, p => fs.symlinkSync(p + '.old', p), /single-link/);
mutate(exe, p => fs.linkSync(p + '.old', p), /single-link/);
mutate(exe, p => fs.writeFileSync(p, 'wrong'), /integrity/);
mutate(exe, p => {fs.copyFileSync(p + '.old', p); fs.chmodSync(p, 0o644);}, /EACCES/);
const arm = fs.readFileSync(path.join(root,'../watt-linux-arm64/native/watt'));
mutate(exe, p => fs.writeFileSync(p, arm), /architecture/, source.replace(
  meta.wattNative['@sendanor/watt-linux-x64'], meta.wattNative['@sendanor/watt-linux-arm64']));
for (const patch of [{name:'other'}, {version:'0.1.0'}, {os:['win32']},
                     {cpu:['arm64']}, {libc:['musl']}, {wattSource:{commit:'other'}}]) {
  mutate(path.join(dir,'package.json'), p => {
    const data = JSON.parse(fs.readFileSync(p + '.old'));
    fs.writeFileSync(p, JSON.stringify({...data,...patch}, null, 2) + '\n');
  }, /integrity/);
}
mutate(path.join(root,'package.json'), p => fs.writeFileSync(p,'{}'), /integrity/);
const nested = path.join(root, 'node_modules/@sendanor');
fs.mkdirSync(nested, {recursive:true});
fs.renameSync(dir, path.join(nested,'watt-linux-x64'));
run('linux','x64');
"""


class NativePackages(unittest.TestCase):
    def test_owner_version_and_glibc(self):
        names = npm.packages("0.1.0")
        self.assertEqual(names, {npm.PACKAGE: "sendanor-watt-0.1.0.tgz"})
        with self.assertRaisesRegex(ValueError, "never rebuild"):
            list(npm.layout("0.1.0", SOURCE, {}))
        for platform in ("linux-x64", "linux-arm64"):
            image = elf_stub(platform)
            npm.linux_abi(image + b"GLIBC_2.42", platform)
            for invalid in [image[:120], image.replace(b"ld-linux", b"ld-musl-"),
                            elf_stub(platform, b"GLIBC_2.40"), elf_stub(platform, b"GCC_3.0")]:
                with self.assertRaises(ValueError):
                    npm.linux_abi(invalid, platform)

    def test_elf_version_counts_must_match_links(self):
        for platform in ("linux-x64", "linux-arm64"):
            image = elf_stub(platform, count=2)
            npm.linux_abi(image, platform)
            start, = struct.unpack_from("<Q", image, 144)
            for field, offset, values in [
                ("sh_info", 164, [0, 2]),
                ("vn_cnt", start + 2, [0, 1, 3]),
                ("vn_aux", start + 8, [0, 8]),
                ("vn_next", start + 12, [8, 48]),
                ("first vna_next", start + 28, [0, 8]),
                ("last vna_next", start + 44, [8, 16]),
            ]:
                for value in values:
                    with self.subTest(platform=platform, field=field, value=value):
                        invalid = bytearray(image)
                        struct.pack_into("<H" if field == "vn_cnt" else "<I", invalid, offset, value)
                        with self.assertRaises(ValueError):
                            npm.linux_abi(invalid, platform)

    def test_offline_matrix(self):
        from test_platform import stub
        texts = {"LICENSE": (npm.TEMPLATES.parents[2] / "LICENSE").read_bytes(),
                 npm.NOTICES: (npm.TEMPLATES / npm.NOTICES).read_bytes()}
        images = {key: stub(key) for key in npm.PLATFORMS}
        hashes = {key: npm.digest(data) for key, data in images.items()}
        stage = Path(self.enterContext(tempfile.TemporaryDirectory()))
        npm.pack_packages(stage, VERSION, SOURCE, images, texts)
        names = npm.packages(VERSION)
        self.assertEqual(len(names), 7)
        self.assertEqual(set(names.values()), {p.name for p in stage.iterdir()})
        for name, filename in names.items():
            root = stage / "node_modules" / name
            with tarfile.open(stage / filename) as archive:
                manifest = json.load(archive.extractfile("package/package.json"))
                self.assertEqual(manifest["name"], name)
                self.assertEqual(manifest["version"], VERSION)
                self.assertNotIn("scripts", manifest)
                if name == npm.PACKAGE:
                    self.assertEqual(manifest["optionalDependencies"],
                                     {n: VERSION for n in names if n != name})
                    self.assertEqual(manifest["bin"], {"watt": "bin/watt.cjs"})
                else:
                    self.assertNotIn("bin", manifest)
                    self.assertNotIn("optionalDependencies", manifest)
                for member in archive:
                    relative = Path(member.name).relative_to("package")
                    self.assertNotIn("..", relative.parts)
                    target = root / relative
                    target.parent.mkdir(parents=True, exist_ok=True)
                    target.write_bytes(archive.extractfile(member).read())
                    target.chmod(member.mode)
        subprocess.run(["node", "-e", HARNESS], cwd=stage, check=True,
                       env={"PATH": os.environ["PATH"], "HOME": str(stage)}, timeout=10)
        hashes["windows-arm64"] = "0" * 64
        with self.assertRaisesRegex(ValueError, "content"):
            npm.verify_packages(stage, VERSION, SOURCE, hashes)


if __name__ == "__main__":
    unittest.main()
