"""Offline build contract tests with synthetic headers and no native execution."""
from contextlib import chdir
import os
from pathlib import Path
import tempfile
import tomllib
import unittest
from unittest.mock import patch

import platform_build as build
from test_platform_packages import elf_stub

COMMIT = "a" * 64
PASSES = "PASS test_choose (1)\nPASS test_choose#2 (1)\nPASS test_main (1)\n"
DENIED = "WebAssembly GC is not supported by the Wasmtime runtime"


def stage_manifest(version):
    """Project just the root version for a historical or future release fixture."""
    root = Path(__file__).resolve().parents[2]
    current = tomllib.loads((root / "Cargo.toml").read_text("utf8"))["package"]["version"]
    stanza = f'name = "watt"\nversion = "{current}"\n'.encode()
    for name in ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml", "LICENSE"):
        data = (root / name).read_bytes()
        if name in ("Cargo.toml", "Cargo.lock"):
            if data.count(stanza) != 1:
                raise ValueError(f"expected exactly one matching root package in {name}")
            data = data.replace(stanza, stanza.replace(current.encode(), version.encode()))
        Path("source", name).write_bytes(data)


def stub(platform):
    system, arch = platform.split("-")
    arm = arch == "arm64"
    if system == "windows":
        return b"MZ".ljust(60, b"\0") + b"\x40\0\0\0PE\0\0" + (b"d\xaa" if arm else b"d\x86")
    if system == "macos":
        header = b"\xcf\xfa\xed\xfe" + (b"\x0c" if arm else b"\x07") + b"\0\0\x01"
    else:
        return elf_stub(platform)
    return header.ljust(64, b"\0")


class Platforms(unittest.TestCase):
    def setUp(self):
        self.enterContext(chdir(self.enterContext(tempfile.TemporaryDirectory())))
        self.enterContext(patch.dict(os.environ, {"WATT_BUILD_CACHE_DIR": "forbidden"}))
        for filename, text in {
            "rust-toolchain.toml": '[toolchain]\nchannel="1.98.1"',
            "Cargo.toml": '[package]\nname="watt"\nversion="0.1.0"',
            "Cargo.lock": "locked",
            "examples/types/branches.watt": "positive",
            "tests/gc/shared/i31-cast.wat.txt": "negative",
        }.items():
            file = Path("source", filename)
            file.parent.mkdir(parents=True, exist_ok=True)
            file.write_text(text)

    def test_native_headers(self):
        self.assertEqual(len(build.PLATFORMS), 6)
        for actual in build.PLATFORMS:
            path = Path("stub")
            path.write_bytes(stub(actual))
            for expected in build.PLATFORMS:
                with self.subTest(actual=actual, expected=expected):
                    if expected == actual:
                        build.check_architecture(path, expected)
                    else:
                        with self.assertRaises(ValueError):
                            build.check_architecture(path, expected)

    def test_mislabeled_runner(self):
        with patch.dict(os.environ, RUNNER_ENVIRONMENT="github-hosted",
                        RUNNER_OS="macOS", RUNNER_ARCH="ARM64"), \
                patch.object(build.host, "system", return_value="Darwin"), \
                patch.object(build.host, "machine", return_value="arm64"):
            build.check_host("macos-arm64", "macos-15")
            for label, runner in [("macos-x64", "macos-15-intel"), ("macos-arm64", "macos-15-intel")]:
                with self.assertRaises(ValueError):
                    build.check_host(label, runner)
            os.environ["RUNNER_ENVIRONMENT"] = "self-hosted"
            with self.assertRaises(ValueError):
                build.check_host("macos-arm64", "macos-15")

    def test_fresh_locked_build_and_receipt(self):
        target = "x86_64-unknown-linux-gnu"

        def fake(args, **kwargs):
            self.assertTrue(kwargs["check"])
            self.assertNotIn("WATT_BUILD_CACHE_DIR", os.environ)
            if "build" in args:
                self.assertEqual(args[:-1], ["rustup", "run", "1.98.1-" + target, "cargo", "build",
                                             "--locked", "--release", "--bin", "watt",
                                             "--target", target, "--target-dir"])
                binary = args[-1] / target / "release" / "watt"
                binary.parent.mkdir(parents=True)
                binary.write_bytes(stub("linux-x64"))

        replies = [(COMMIT, ""), ("", ""), (f"host: {target}\nrelease: 1.98.1", ""),
                   ("watt 0.1.0", ""), ("", ""), (PASSES, ""), ("42", ""),
                   ("", "type mismatch"), ("", ""), ("", DENIED), ("", "")]
        def reply(*args, **kwargs):
            if args[1:3] == ("build", "branches.watt"):
                (kwargs["cwd"] / "branches.wasm").write_bytes(b"fixture")
            return replies.pop(0)

        with patch.object(build, "check_host"), patch.object(build.subprocess, "run", fake), \
                patch.object(build, "run", side_effect=reply) as run:
            build.build("linux-x64", "ubuntu-24.04", COMMIT)
            self.assertEqual(run.call_args_list[-2].kwargs["code"], 2)
        out = Path("out")
        self.assertEqual({p.name for p in out.iterdir()}, {"watt", "build.json"})
        for source in ("b" * 64, "a" * 40):
            with self.assertRaises(ValueError):
                build.validate_receipt(out, "linux-x64", source)
        for file in ("out/watt", "out/build.json", "source/Cargo.lock", "source/rust-toolchain.toml"):
            path = Path(file)
            old = path.read_bytes()
            path.write_bytes(old.replace(b"1.98.1", b"1.98.2") + b" ")
            with self.assertRaises(ValueError):
                build.validate_receipt(out, "linux-x64", COMMIT)
            path.write_bytes(old)
        (out / "extra").touch()
        with self.assertRaises(ValueError):
            build.validate_receipt(out, "linux-x64", COMMIT)

    def test_reject_incomplete_or_wrong_smoke(self):
        Path("branches.wasm").write_bytes(b"fixture")
        for tests, answer, error in [("", "42", DENIED), (PASSES, "41", DENIED),
                                     (PASSES, "42", "missing input")]:
            with patch.object(build, "run", side_effect=[
                ("watt 0.1.0", ""), ("", ""), (tests, ""), (answer, ""),
                ("", "type mismatch"), ("", ""), ("", error)
            ]), self.assertRaises(ValueError):
                build.smoke(Path("mock"), "0.1.0", Path("."))


if __name__ == "__main__":
    unittest.main()
