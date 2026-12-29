#!/usr/bin/env python3
"""Synthetic libtest protocol tests; no WATTLE compilation or suite."""

import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

RUNNER = Path(__file__).with_name("run-environment-exact.py").resolve()


class ExactTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.binary = Path(temp.name) / "fake-libtest"
        self.binary.write_text(f"#!{sys.executable}\n" + '''import os, sys
mode = os.environ.get("FAKE_MODE", "ok")
names = [name for name in sys.argv[1:] if name in ("a", "b")]
if "--list" in sys.argv:
    if mode == "missing": names = []
    if mode == "extra": names += ["c"]
    if mode == "duplicate": names += [names[0]]
    for name in names: print(name + ": test")
    sys.exit(0)
print("running", len(names), "tests")
for name in names:
    if mode != "omitted" or name != "b": print(f"test {name} ... ok")
if mode == "ignored": print(f"test result: ok. {len(names)-1} passed; 0 failed; 1 ignored; 0 measured;")
else: print(f"test result: ok. {len(names)} passed; 0 failed; 0 ignored; 0 measured;")
if mode == "failure": sys.exit(1)
''')
        self.binary.chmod(0o700)

    def run_group(self, mode="ok", *names):
        return subprocess.run([sys.executable, RUNNER, "--binary", self.binary,
                               *(names or ("a", "b"))], env=os.environ | {"FAKE_MODE": mode},
                              capture_output=True, text=True, timeout=5)

    def test_exact_group(self):
        self.assertEqual(self.run_group().returncode, 0)

    def test_missing_extra_duplicate_listing(self):
        for mode in ("missing", "extra", "duplicate"):
            with self.subTest(mode=mode):
                result = self.run_group(mode)
                self.assertEqual(result.returncode, 2)
                self.assertIn("Refused execution", result.stderr)
                self.assertNotIn("running", result.stdout)

    def test_omitted_ignored_or_failed_actual_runs(self):
        for mode in ("omitted", "ignored", "failure"):
            with self.subTest(mode=mode):
                self.assertNotEqual(self.run_group(mode).returncode, 0)

    def test_duplicate_requested_name(self):
        self.assertEqual(self.run_group("ok", "a", "a").returncode, 2)


if __name__ == "__main__":
    unittest.main()
