#!/usr/bin/env python3
"""Lightweight isolated receipt protocol regression tests (no compiler build)."""

import json
import hashlib
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


RUNNER = Path(__file__).with_name("dev-test-receipt.py").resolve()


class Receipts(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.cache = self.root / "cache"
        self.input = self.root / "input"
        self.input.write_text("A")
        self.program = self.root / "assertion.py"
        self.program.write_text("import pathlib, sys\nassert pathlib.Path('input').read_text() == sys.argv[1]\n")
        self.manifest = self.root / "contract.json"
        self.contract = {"closed_inputs": True,
                         "command": [sys.executable, str(self.program), "A"],
                         "inputs": [str(self.program), str(self.input)]}
        self.save_contract()

    def save_contract(self):
        self.manifest.write_text(json.dumps(self.contract))

    def run_group(self, *args, extra_env=None):
        return subprocess.run([sys.executable, RUNNER, "--cache", self.cache,
                               self.manifest, *args], cwd=self.root, text=True,
                              capture_output=True, env=os.environ | (extra_env or {}))

    def test_exact_repeat_and_fresh(self):
        first = self.run_group("--reuse")
        self.assertEqual(first.returncode, 0, first.stderr)
        self.assertIn("Fresh PASS receipt", first.stdout)
        self.assertIn("CACHED PASS", self.run_group("--reuse").stdout)
        self.assertNotIn("CACHED PASS", self.run_group("--reuse", "--fresh").stdout)
        self.assertNotIn("CACHED PASS", self.run_group().stdout)
        self.assertIn("Fresh PASS receipt", self.run_group("--reuse").stdout)

    def test_changed_input_failure_never_cached(self):
        self.assertEqual(self.run_group("--reuse").returncode, 0)
        self.input.write_text("B")
        for _ in range(2):
            failure = self.run_group("--reuse")
            self.assertNotEqual(failure.returncode, 0)
            self.assertNotIn("CACHED PASS", failure.stdout)
        self.assertEqual(len([p for p in self.cache.iterdir() if p.suffix != ".lock"]), 1)

    def test_environment_and_arguments_invalidate(self):
        self.assertEqual(self.run_group("--reuse").returncode, 0)
        self.assertIn("Fresh PASS receipt", self.run_group("--reuse", extra_env={"RECEIPT_TEST": "new"}).stdout)
        self.contract["command"][-1] = "B"
        self.save_contract()
        self.assertNotEqual(self.run_group("--reuse").returncode, 0)

    def test_unknown_and_missing_inputs_bypass(self):
        self.contract["closed_inputs"] = False
        self.save_contract()
        for _ in range(2):
            self.assertEqual(self.run_group("--reuse").stdout, "")
        self.contract["closed_inputs"] = True
        self.contract["inputs"].append(str(self.root / "missing"))
        self.save_contract()
        self.assertEqual(self.run_group("--reuse").returncode, 0)
        self.assertEqual(list(self.cache.iterdir()), [])

    def test_tampered_or_nonprivate_receipt_bypasses(self):
        self.assertEqual(self.run_group("--reuse").returncode, 0)
        receipt = next(p for p in self.cache.iterdir() if p.suffix != ".lock")
        receipt.chmod(0o644)
        self.assertIn("Fresh PASS receipt", self.run_group("--reuse").stdout)
        self.cache.chmod(0o755)
        self.assertNotIn("CACHED PASS", self.run_group("--reuse").stdout)

    def test_reviewed_hash_and_absence_mismatches_bypass(self):
        digest = hashlib.sha256(self.input.read_bytes()).hexdigest()
        absent = self.root / "optional"
        self.contract["expected_sha256"] = {str(self.input): digest}
        self.contract["absent_inputs"] = [str(absent)]
        self.save_contract()
        first = self.run_group("--reuse")
        self.assertIn("Fresh PASS receipt", first.stdout, first.stderr)
        self.assertIn("CACHED PASS", self.run_group("--reuse").stdout)
        absent.write_text("appeared")
        self.assertNotIn("CACHED PASS", self.run_group("--reuse").stdout)
        absent.unlink()
        self.contract["expected_sha256"][str(self.input)] = "0" * 64
        self.save_contract()
        mismatch = self.run_group("--reuse")
        self.assertEqual(mismatch.returncode, 0)
        self.assertNotIn("PASS receipt", mismatch.stdout)

    def test_strict_contract_refuses_missing_changed_or_unpinned_inputs(self):
        self.program.write_text("print('REAL TEST')\n")
        self.contract["expected_sha256"] = {str(self.input): hashlib.sha256(self.input.read_bytes()).hexdigest()}
        self.contract["absent_inputs"] = [str(self.root / "optional")]
        self.save_contract()
        opts = ("--strict-contract", "--manifest-sha256", hashlib.sha256(self.manifest.read_bytes()).hexdigest())
        missing_review = self.run_group("--reuse", "--strict-contract")
        self.assertEqual(missing_review.returncode, 2)
        self.assertNotIn("REAL TEST", missing_review.stdout)
        first = self.run_group("--reuse", *opts)
        self.assertEqual(first.returncode, 0, first.stderr)
        self.assertIn("REAL TEST", first.stdout)
        self.assertIn("CACHED PASS", self.run_group("--reuse", *opts).stdout)
        for path, value in ((self.root / "optional", "appeared"), (self.input, "B")):
            path.write_text(value)
            result = self.run_group("--reuse", *opts)
            self.assertEqual(result.returncode, 2)
            self.assertNotIn("REAL TEST", result.stdout)
            self.assertNotIn("CACHED PASS", result.stdout)
            path.unlink()
        result = self.run_group("--fresh", *opts)
        self.assertEqual(result.returncode, 2)
        self.assertNotIn("REAL TEST", result.stdout)

    def test_untrusted_anchor_and_linked_lock_bypass(self):
        self.root.chmod(0o755)
        try:
            self.assertNotIn("CACHED PASS", self.run_group("--reuse").stdout)
            self.assertFalse(self.cache.exists())
        finally:
            self.root.chmod(0o700)
        self.assertIn("Fresh PASS receipt", self.run_group("--reuse").stdout)
        lock = next(self.cache.glob("*.lock"))
        lock.unlink()
        lock.symlink_to(self.input)
        self.assertNotIn("CACHED PASS", self.run_group("--reuse").stdout)
        self.assertEqual(self.input.read_text(), "A")

    def start_group(self, *args):
        return subprocess.Popen([sys.executable, RUNNER, "--cache", self.cache,
                                 self.manifest, *args], cwd=self.root, text=True,
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE)

    def test_concurrent_reuse_executes_once_and_fresh_invalidates(self):
        # The print/sleep is only protocol instrumentation; cached production
        # tests must not use timing as an assertion or rely on reused output.
        self.program.write_text("import time\nprint('REAL TEST', flush=True)\ntime.sleep(0.2)\n")
        first = self.start_group("--reuse")
        second = self.start_group("--reuse")
        outputs = [process.communicate(timeout=10)[0] for process in (first, second)]
        self.assertEqual([first.returncode, second.returncode], [0, 0])
        self.assertEqual(sum(log.count("REAL TEST") for log in outputs), 1)
        self.assertEqual(sum(log.count("CACHED PASS") for log in outputs), 1)
        fresh = self.start_group("--fresh")
        self.assertEqual(fresh.stdout.readline().strip(), "REAL TEST")
        after = self.start_group("--reuse")
        fresh.communicate(timeout=10)
        out, err = after.communicate(timeout=10)
        self.assertEqual(after.returncode, 0, err)
        self.assertIn("REAL TEST", out)
        self.assertIn("Fresh PASS receipt", out)
        self.assertNotIn("CACHED PASS", out)


if __name__ == "__main__":
    unittest.main()
