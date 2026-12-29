#!/usr/bin/env python3
"""Synthetic grouped inventory and inherited lock controls; no WATTLE build."""

import fcntl
import hashlib
import json
import os
from pathlib import Path
import subprocess
import select
import signal
import time
import sys
import tempfile
import unittest

RUNNER = Path(__file__).with_name("coverage-shards.py").resolve()
NAMES = ["alpha", "beta", "delta", "gamma"]
TARGETS = ("ai", "cli", "environment", "guest_coverage", "measure", "qa_regressions", "source_tools", "watt")
FAKE = r"""import fcntl, os, sys, time
from pathlib import Path
mode = os.environ["FAKE_MODE"]
args = sys.argv[1:]
scratch = Path(os.environ["TMPDIR"])
assert str(scratch) == os.environ["WATT_TEST_SCRATCH"]
assert os.fstat(9).st_ino == (scratch.parent / ".watt-test-lock").stat().st_ino
with (scratch.parent / ".watt-test-lock").open("rb") as other:
    try:
        fcntl.flock(other, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        pass
    else:
        raise AssertionError("lease not held")
profile = Path(os.environ["LLVM_PROFILE_FILE"].replace("%m", "module").replace("%p", str(os.getpid())))
names = ["alpha", "beta", "delta", "gamma"]
if "--list" in args:
    profile.write_bytes(b"discovery")
    for name in reversed(names): print(name + ": test")
    if mode == "duplicate": print("alpha: test")
    sys.exit(0)
selected = [name for name in names if name in args] if "--exact" in args else names
(scratch / "own").write_text(",".join(selected))
if mode == "hold":
    (scratch.parent / "held-child").write_text(str(os.getpid()))
    time.sleep(30)
time.sleep(0.1)
if mode != "missing-profile": profile.write_bytes(",".join(selected).encode())
print(f"running {len(selected)} tests")
for name in selected:
    if mode == "omitted" and name == selected[0]: continue
    if name == "alpha": print(f"test {name} ... native output\nok")
    elif name == "beta": print(f"test {name} - should panic ... ok")
    else: print(f"test {name} ... ok")
print("\nsuccesses:\n\nsuccesses:")
for name in selected:
    if mode != "terminal-omitted" or name != selected[0]: print(f"    {name}")
print(f"\ntest result: ok. {len(selected)} passed; 0 failed; 0 ignored; 0 measured; {len(names)-len(selected)} filtered out; finished in 0.01s\n")
"""


class ShardTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name).resolve()
        self.work = self.root / "run"
        self.work.mkdir(mode=0o700)
        (self.work / ".watt-test-owner").write_text("watt-sharded-retained-v1\n")
        lock = os.open(self.work / ".watt-test-lock", os.O_CREAT | os.O_RDWR, 0o600)
        # The test process owns this descriptor; restore it on cleanup if
        # the caller already had a descriptor at the lease slot.
        try:
            saved = os.dup(9) if lock != 9 else -1
        except OSError:
            saved = -1
        if lock != 9:
            os.dup2(lock, 9)
            os.close(lock)
        fcntl.flock(9, fcntl.LOCK_EX | fcntl.LOCK_NB)
        def close_lease():
            try:
                os.close(9)
            except OSError:
                pass
            if saved >= 0:
                os.dup2(saved, 9)
                os.close(saved)
        self.addCleanup(close_lease)
        self.target = self.root / "target"
        self.binary = self.target / "debug" / "deps" / "environment-fake"
        self.binary.parent.mkdir(parents=True)
        self.binary.write_text(f"#!{sys.executable}\n" + FAKE)
        self.binary.chmod(0o700)
        (self.target / "debug" / "watt").write_bytes(b"fake sealed CLI")
        tree = subprocess.check_output(["git", "rev-parse", "HEAD^{tree}"], text=True).strip()
        self.manifest = self.root / "inventory.json"
        self.manifest.write_text(json.dumps({"tree": tree, "total": len(TARGETS)*len(NAMES),
                                            "targets": {kind: NAMES for kind in TARGETS}}))
        (self.work / "reviewed-inventory.json").write_bytes(self.manifest.read_bytes())

    def command(self, mode="ok", slots=2, binary=None, action=None):
        cpus = sorted(os.sched_getaffinity(0))[:slots]
        if len(cpus) < slots:
            self.skipTest(f"{slots} CPU pilot needs sufficient available CPUs")
        env = os.environ | {"WATT_COVERAGE_SHARDS": str(slots), "WATT_TEST_SCRATCH": str(self.work),
                            "CARGO_TARGET_DIR": str(self.target), "CARGO_BUILD_JOBS": "1",
                            "LLVM_PROFILE_FILE": str(self.work / "%m-%p.profraw"), "FAKE_MODE": mode,
                            "WATT_COVERAGE_INVENTORY": str(self.manifest),
                            "WATT_COVERAGE_INVENTORY_SHA256": hashlib.sha256(self.manifest.read_bytes()).hexdigest()}
        command = ["taskset", "-c", ",".join(map(str, cpus)), sys.executable, RUNNER]
        command += [action] if action else [binary or self.binary, "--show-output"]
        return command, env

    def run_case(self, mode="ok", slots=2, binary=None, action=None):
        command, env = self.command(mode, slots, binary, action)
        return subprocess.run(command, env=env, pass_fds=(9,), capture_output=True, text=True, timeout=10)

    def test_exact_grouped_inventory_and_independent_profiles(self):
        result = self.run_case()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        profiles = sorted(p.read_bytes() for p in self.work.glob("*.profraw"))
        self.assertEqual(profiles, [b"alpha,delta", b"beta,gamma"])
        self.assertEqual((self.work / "inventory-environment").read_text(), "alpha\nbeta\ndelta\ngamma\n")
        self.assertLess(result.stdout.index("environment/0 PASS"), result.stdout.index("environment/1 PASS"))
        self.assertEqual(json.loads((self.work / "receipt-environment.json").read_bytes())["names"], NAMES)

    def test_configurable_three_workers(self):
        result = self.run_case(slots=3)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(len(list(self.work.glob("*.profraw"))), 3)

    def test_complete_target_receipts(self):
        (self.work / "reviewed-inventory.json").unlink()
        self.assertEqual(self.run_case(action="--prepare").returncode, 0)
        self.assertEqual(self.run_case(action="--verify").returncode, 2)
        for kind in TARGETS:
            binary = self.binary.with_name(kind + "-fake")
            if binary != self.binary:
                binary.write_bytes(self.binary.read_bytes())
                binary.chmod(0o700)
            result = self.run_case(binary=binary)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(self.run_case(action="--verify").returncode, 0)
        self.assertEqual(set(json.loads((self.work / "shard-receipts.json").read_bytes())), set(TARGETS))

    def test_runner_hard_stop_reaps_owned_child(self):
        if not hasattr(os, "pidfd_open") or not hasattr(signal, "pidfd_send_signal"):
            self.skipTest("pidfd required for owned hard-stop control")
        command, env = self.command("hold", slots=1)
        runner = subprocess.Popen(command, env=env, pass_fds=(9,), stdout=subprocess.PIPE,
                                  stderr=subprocess.STDOUT)
        runner_fd = os.pidfd_open(runner.pid)
        try:
            marker = self.work / "held-child"
            deadline = time.monotonic() + 5
            while not marker.is_file() and time.monotonic() < deadline:
                time.sleep(0.02)
            self.assertTrue(marker.is_file())
            child_fd = os.pidfd_open(int(marker.read_text()))
            try:
                # Other holders, not this test process, now protect scratch.
                os.close(9)
                with (self.work / ".watt-test-lock").open("rb") as other:
                    with self.assertRaises(BlockingIOError):
                        fcntl.flock(other, fcntl.LOCK_EX | fcntl.LOCK_NB)
                    signal.pidfd_send_signal(runner_fd, signal.SIGKILL)
                    runner.communicate(timeout=6)
                    poll = select.poll()
                    poll.register(child_fd, select.POLLIN)
                    self.assertTrue(poll.poll(6000), "owned test child survived watchdog EOF")
                    deadline = time.monotonic() + 3
                    while True:
                        try:
                            fcntl.flock(other, fcntl.LOCK_EX | fcntl.LOCK_NB)
                            break
                        except BlockingIOError:
                            self.assertLess(time.monotonic(), deadline)
                            time.sleep(0.02)
                    self.assertTrue(marker.is_file(), "abandoned evidence unexpectedly removed")
            finally:
                os.close(child_fd)
        finally:
            if runner.poll() is None:
                signal.pidfd_send_signal(runner_fd, signal.SIGKILL)
                runner.communicate(timeout=6)
            os.close(runner_fd)

    def test_duplicate_inventory(self):
        self.assertEqual(self.run_case("duplicate").returncode, 2)
        self.assertFalse(list(self.work.glob("*.profraw")))

    def test_missing_profile(self):
        self.assertEqual(self.run_case("missing-profile").returncode, 2)

    def test_omitted_case(self):
        self.assertEqual(self.run_case("omitted").returncode, 2)

    def test_omitted_terminal_success(self):
        self.assertEqual(self.run_case("terminal-omitted").returncode, 2)


if __name__ == "__main__":
    unittest.main()
