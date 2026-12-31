"""Offline packaging checks using non-executable synthetic native headers."""

from contextlib import chdir
import json
from pathlib import Path
import tarfile
import tempfile
import unittest
from unittest.mock import patch

import package_cli as cli
import platform_build as build
from test_platform import stub


ROOT = Path(__file__).resolve().parents[2]


class Package(unittest.TestCase):
    def setUp(self):
        self.enterContext(chdir(self.enterContext(tempfile.TemporaryDirectory())))
        self.enterContext(patch.dict("os.environ", GITHUB_SHA="b" * 64))
        self.source = "f" * 64
        self.version = "0.1.1"
        Path("source").mkdir()

    def prepare(self):
        for name in ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml", "LICENSE"):
            data = (ROOT / name).read_bytes()
            Path("source", name).write_bytes(data.replace(
                b'name = "watt"\nversion = "0.1.0"',
                f'name = "watt"\nversion = "{self.version}"'.encode()))
        for platform in build.PLATFORMS:
            folder = Path("incoming", platform)
            folder.mkdir(parents=True)
            data = stub(platform)
            (folder / build.executable(platform)).write_bytes(data)
            receipt = dict(build.metadata(platform, self.source), sha256=cli.digest(data))
            (folder / "build.json").write_bytes(build.encode(receipt))

    def assemble(self):
        cli.assemble(self.version, self.source, Path("incoming"), Path("dist"))

    def test_future_release(self):
        self.prepare()
        self.assemble()
        root = Path("dist")
        manifest = json.loads((root / "MANIFEST.json").read_bytes())
        self.assertEqual(len(manifest["assets"]), 7)
        self.assertEqual(len(manifest["builds"]), 6)
        for platform in build.PLATFORMS:
            prefix = f"watt-{self.version}-{platform}"
            with tarfile.open(root / (prefix + ".tar.gz")) as archive:
                binary = f"{prefix}/{build.executable(platform)}"
                self.assertEqual(archive.getmember(binary).mode, 0o755)
                self.assertEqual(archive.extractfile(binary).read(), stub(platform))
                self.assertEqual(set(archive.getnames()), {
                    binary, f"{prefix}/LICENSE", f"{prefix}/{cli.NOTICE}", f"{prefix}/build.json"})
        with tarfile.open(root / "sendanor-watt-0.1.1.tgz") as archive:
            self.assertEqual(archive.extractfile("package/native/watt").read(), stub("linux-x64"))
            package = json.load(archive.extractfile("package/package.json"))
            self.assertEqual(package["wattSource"]["commit"], self.source)
            self.assertNotIn("scripts", package)
        expected = dict(manifest["assets"])
        expected["MANIFEST.json"] = cli.digest((root / "MANIFEST.json").read_bytes())
        self.assertEqual((root / "SHA256SUMS").read_text().splitlines(),
                         [f"{expected[name]}  {name}" for name in sorted(expected)])
        for name, sha in expected.items():
            self.assertEqual(cli.digest((root / name).read_bytes()), sha)
        with self.assertRaisesRegex(ValueError, "must be new"):
            self.assemble()

    def test_bootstrap(self):
        self.version, self.source = "0.1.0", cli.BOOTSTRAP_SOURCE
        self.prepare()
        Path("bootstrap.tgz").write_bytes(b"fixture")
        with self.assertRaisesRegex(ValueError, "digest"):
            self.assemble()
        self.assertFalse(Path("dist").exists())
        with patch.object(cli, "BOOTSTRAP_SHA", cli.digest(b"fixture")), patch.object(
                cli, "pack_npm", side_effect=AssertionError):
            self.assemble()
        self.assertEqual(Path("dist/sendanor-watt-0.1.0.tgz").read_bytes(), b"fixture")
        self.assertIn("independently", json.loads(Path("dist/MANIFEST.json").read_bytes())["note"])

    def test_rejections_leave_no_products(self):
        self.prepare()
        for path in ("incoming/linux-arm64/watt", "incoming/linux-arm64/build.json",
                     "source/Cargo.lock", "source/LICENSE"):
            with self.subTest(path=path):
                data = Path(path).read_bytes()
                Path(path).write_bytes(data + b"x")
                with self.assertRaises(ValueError):
                    self.assemble()
                self.assertFalse(Path("dist").exists())
                Path(path).write_bytes(data)
        Path("incoming/windows-arm64").rename("incoming/extra")
        with self.assertRaisesRegex(ValueError, "matrix"):
            self.assemble()


if __name__ == "__main__":
    unittest.main()
