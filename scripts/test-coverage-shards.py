#!/usr/bin/env python3
"""Synthetic grouped inventory and inherited lock controls; no WATTLE build."""

import fcntl
import hashlib
import json
import os
from pathlib import Path
import runpy
import subprocess
import select
import signal
import time
import sys
import tempfile
import unittest
from unittest.mock import patch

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
signature = os.environ["FAKE_SIGNATURE"]
profile = Path(os.environ["LLVM_PROFILE_FILE"].replace("%m", signature).replace("%p", str(os.getpid())))
raw = Path(os.environ["FAKE_RAW"]).read_bytes()
names = ["alpha", "beta", "delta", "gamma"]
if "--list" in args:
    profile.write_bytes(raw)
    for name in reversed(names): print(name + ": test")
    if mode == "duplicate": print("alpha: test")
    sys.exit(0)
selected = [name for name in names if name in args] if "--exact" in args else names
(scratch / "own").write_text(",".join(selected))
if mode in ("overlap", "peer-fail"):
    root = scratch.parent
    kind = Path(sys.argv[0]).name.rsplit("-", 1)[0]
    group = profile.name.rsplit("-", 2)[0]
    def wait_for(marker):
        deadline = time.monotonic() + 4
        while not (root / marker).is_file():
            assert time.monotonic() < deadline, "other target did not progress"
            time.sleep(0.01)
    assert scratch.name.startswith(group + "-")
    with (root / "events").open("a") as out:
        out.write("start " + group + "\n")
    if group == "group-environment-0":
        (root / "started").touch()
        wait_for("second-peer")
        lines = (root / "runner.log").read_text().splitlines()
        assert any(line.startswith("Coverage dispatch: watt/0 ") and "verified_ns=" in line
                   and line.endswith("count=4 cases=alpha,beta,delta,gamma") for line in lines)
    elif kind == "watt":
        wait_for("started")
        if mode == "peer-fail":
            sys.exit(7)
        (root / "first-peer").touch()
    elif group == "group-cli-0":
        wait_for("first-peer")
        (root / "second-peer").touch()
    with (root / "events").open("a") as out:
        out.write("end " + group + "\n")
if mode == "hold":
    (scratch.parent / "held-child").write_text(str(os.getpid()))
    time.sleep(30)
time.sleep(0.1)
if mode in ("producer-child", "producer-family"):
    import subprocess
    subprocess.run([sys.executable, "-c", 'import os,pathlib; pathlib.Path(os.environ["LLVM_PROFILE_FILE"].replace("%m",os.environ["FAKE_SIGNATURE"]).replace("%p",str(os.getpid()))).write_bytes(pathlib.Path(os.environ["FAKE_RAW"]).read_bytes())'], check=True, pass_fds=(9,))
if mode == "producer-foreign":
    profile.with_name(profile.name.replace(signature + "-", "1003_0-")).write_bytes(raw)
elif mode == "producer-short":
    profile.write_bytes(b"x")
elif mode == "producer-schema":
    profile.write_bytes(Path(os.environ["FAKE_FOREIGN_RAW"]).read_bytes())
elif mode not in ("missing-profile", "producer-child"):
    profile.write_bytes(raw)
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


class AdmissionTests(unittest.TestCase):
    """No compiler, test binary or inherited lease required."""

    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name).resolve()
        self.cwd = self.root / "project" / "src"
        self.home = self.root / "cache"
        self.cwd.mkdir(parents=True)
        self.home.mkdir()
        self.module = runpy.run_path(str(RUNNER))

    def preflight(self, **overrides):
        env = {"HOME": str(self.root), "CARGO_HOME": str(self.home)} | overrides
        return subprocess.run([sys.executable, "-IB", RUNNER, "--preflight-cargo"], cwd=self.cwd,
                              env=env, capture_output=True, text=True, timeout=5)

    def test_eight_slot_dispatch_is_only_a_permutation(self):
        order = self.module["dispatch_order"]
        times = self.module["GROUP_MS"]
        plans = {k: ([[f"{k}_{i}"] for i in range(len(costs))], None, None)
                 for k, costs in times.items()}
        expected = [(k, i) for k, (groups, _, _) in plans.items() for i in range(len(groups))]
        before = json.dumps(plans)
        fallback = order(plans, 8)
        partition = hashlib.sha256(json.dumps(plans["environment"][0]).encode()).hexdigest()
        with patch.dict(order.__globals__, ENVIRONMENT_PARTITION=partition):
            weighted = order(plans, 8)
            self.assertCountEqual(weighted, expected)
            self.assertEqual(json.dumps(plans), before)
            self.assertEqual(weighted[0], ("measurement_abi", 0))
            self.assertEqual([k for k, _ in weighted[1:8]], ["environment"] * 7)
            self.assertEqual(weighted[8:10], [("watt", 0), ("cli", 0)])
            self.assertEqual(weighted[10][0], "environment")
            costs = [times[k][i] for k, i in weighted[1:8] + weighted[10:]]
            self.assertEqual(costs, sorted(costs, reverse=True))
            for slots in (1, 2, 7, 9, 10, 12):
                self.assertEqual(order(plans, slots), fallback)
            plans["environment"][0][0][0] += "_changed"
            self.assertEqual(order(plans, 8), fallback)

    def test_unmeasured_targets_keep_the_original_cancellation_order(self):
        order = self.module["dispatch_order"]
        plans = {k: ([NAMES[::2], NAMES[1::2]] if k in self.module["SHARDED"] else [NAMES], None, None)
                 for k in TARGETS}
        for slots in (2, 8):
            self.assertEqual(order(plans, slots)[:3], [("environment", 0), ("watt", 0), ("cli", 0)])

    def test_config_ancestors_and_home(self):
        for folder in (self.cwd / ".cargo", self.cwd.parent / ".cargo", self.home):
            folder.mkdir(exist_ok=True)
            for name in ("config", "config.toml"):
                path = folder / name
                with self.subTest(path=path):
                    path.write_text("""[target.'cfg(unix)']
runner = ["other", "arg"]
""")
                    result = self.preflight()
                    self.assertEqual(result.returncode, 2)
                    self.assertIn(str(path), result.stderr)
                    path.unlink()

    def test_legacy_or_indirect_configuration_is_not_hidden(self):
        (self.home / "config").write_text('[build]\njobs=1\n[target.host]\nlinker="ld"\n')
        self.assertEqual(self.preflight().returncode, 0)
        path = self.home / "config.toml"
        for text in ('target.x86_64-unknown-linux-gnu.runner="other"', 'build.target=["elsewhere"]',
                     'include=["override.toml"]', 'invalid='):
            with self.subTest(text=text):
                path.write_text(text)
                self.assertEqual(self.preflight().returncode, 2)
        path.unlink()
        (self.root / ".cargo").mkdir()
        (self.root / ".cargo" / "config.toml").write_text('build.target="other"')
        self.assertEqual(self.preflight(CARGO_HOME="").returncode, 2)

    def test_config_cannot_force_a_different_test_environment(self):
        path = self.home / "config.toml"
        for key in ("HOME", "RUST_TEST_THREADS", "RAYON_NUM_THREADS", "WATT_TEST_CACHE_DIR",
                    "WATT_BUILD_CACHE_DIR", "OUT_DIR", "LLVM_PROFILE_FILE"):
            with self.subTest(key=key):
                path.write_text('[env]\n' + key + ' = {value="other", force=true}\n')
                self.assertEqual(self.preflight().returncode, 2)
        local = self.cwd / ".cargo"
        local.mkdir(exist_ok=True)
        marker = '[env]\nWATT_NATIVE_WORKTREE={value=".",relative=true,force=true}\n'
        path.write_text(marker)
        self.assertEqual(self.preflight().returncode, 2)
        (local / "config.toml").write_text(marker)
        path.write_text('[env]\nUNRELATED_SETTING="value"\n')
        self.assertEqual(self.preflight().returncode, 0)

    def test_inherited_dispatch_override(self):
        for name in ("CARGO_BUILD_TARGET", "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER"):
            self.assertEqual(self.preflight(**{name: "other"}).returncode, 2)

    def test_only_the_expected_host_callback_is_authorized(self):
        check = self.module["preflight_cargo"]
        key = self.module["host_runner_key"]()
        value = str(RUNNER) + " --register"
        with patch.dict(os.environ, {key: value}):
            check(callback=True)
            with self.assertRaises(ValueError):
                check()
        wrong = "CARGO_TARGET_UNAPPROVED_RUNNER"
        for runners in ({}, {wrong: value}, {key: ""}, {key: value + " bad"}, {key: value, wrong: value}):
            with self.subTest(runners=runners), patch.dict(os.environ, runners):
                with self.assertRaisesRegex(ValueError, "target runner"):
                    check(callback=True)

    def test_every_runtime_component_is_pinned_before_dispatch(self):
        digest = self.module["runtime_sha256"]
        register = self.module["register_target"]
        env = dict(PATH="bin", LD_LIBRARY_PATH="libs", CARGO_MANIFEST_DIR="src", OUT_DIR="build")
        expected = digest(env)
        self.assertNotEqual(digest({}), digest({"LD_LIBRARY_PATH": ""}))
        targets = {"watt": NAMES, "cli": NAMES}
        register(self.root, "watt", targets, {"context": {"runtime_sha256": expected}})
        with patch.object(os, "getcwd", return_value=str(self.cwd)):
            changed = [digest(env)]
        changed.extend(digest(env | {key: "changed"}) for key in env)
        for actual in changed:
            with self.assertRaisesRegex(ValueError, "runtime changed"):
                register(self.root, "cli", targets, {"context": {"runtime_sha256": actual}})
            self.assertFalse((self.root / "registered-cli.json").exists())
            self.assertFalse((self.root / "inventory-cli").exists())
        self.assertEqual(len(register(self.root, "cli", targets, {"context": {"runtime_sha256": expected}})), 2)

    def test_receipt_must_bind_registration_and_group(self):
        verify = self.module["verify_runtimes"]
        runtime = self.module["runtime_sha256"]({})
        receipts = {}
        for kind in ("watt", "cli"):
            context = {"cli_sha256": "a" * 64, "runtime_sha256": runtime, "slots": 2}
            item = {"binary": kind, "binary_sha256": "b" * 64}
            (self.root / f"registered-{kind}.json").write_text(json.dumps(dict(item, context=context)))
            receipts[kind] = dict(item, cli_sha256=context["cli_sha256"], runtime_sha256=runtime,
                                  groups=[{"runtime_sha256": runtime}])
        verify(self.root, receipts, 2)
        for entry in (receipts["cli"], receipts["watt"]["groups"][0]):
            with patch.dict(entry, runtime_sha256="0" * 64), self.assertRaisesRegex(ValueError, "runtime changed"):
                verify(self.root, receipts, 2)
        (self.root / "registered-cli.json").unlink()
        with self.assertRaisesRegex(ValueError, "registrations"):
            verify(self.root, receipts, 2)


class ShardTests(unittest.TestCase):
    def test_nested_cargo_keeps_group_instrumentation_without_outer_link_policy(self):
        execution_env = runpy.run_path(str(RUNNER))["execution_env"]
        with tempfile.TemporaryDirectory() as tmp:
            work = Path(tmp)
            outer = str(work / "ordinary-rustc")
            group = {"LLVM_PROFILE_FILE": str(work / "group-%m-%p.profraw")}
            self.assertEqual(execution_env(work, group), group)
            original = dict(group, WATT_COVERAGE_RUST_LEAF=tmp, WATT_COVERAGE_WRAPPER="1",
                            RUSTC_WORKSPACE_WRAPPER=outer)
            child = execution_env(work, original)
            self.assertEqual(original["RUSTC_WORKSPACE_WRAPPER"], outer)
            self.assertEqual(child, dict(original, RUSTC_WORKSPACE_WRAPPER=str(RUNNER.with_name("coverage.sh"))))
            for key in ("WATT_COVERAGE_WRAPPER", "WATT_COVERAGE_RUST_LEAF", "RUSTC_WORKSPACE_WRAPPER"):
                with self.assertRaises(ValueError):
                    execution_env(work, original | {key: "different"})


    @classmethod
    def setUpClass(cls):
        fixture = tempfile.TemporaryDirectory()
        cls.addClassCleanup(fixture.cleanup)
        root = Path(fixture.name)
        source = root / "fixture.rs"
        source.write_text("#[test] fn alpha() { assert_eq!(1, 1); }\n")
        binary = root / "fixture"
        subprocess.run(["rustc", "--test", "-C", "instrument-coverage", source, "-o", binary], check=True, timeout=20)
        subprocess.run([binary, "--list", "--format", "terse"], check=True, capture_output=True,
                       env=os.environ | {"LLVM_PROFILE_FILE": str(root / "%m-%p.profraw")}, timeout=5)
        profiles = list(root.glob("*.profraw"))
        if len(profiles) != 1:
            raise AssertionError("expected one real LLVM discovery profile")
        cls.raw = profiles[0]
        cls.signature = cls.raw.name.rsplit("-", 1)[0]
        other = root / "other.rs"
        other.write_text("#[test] fn different_schema() { let x = 1; assert_eq!(x, 1); }\n")
        other_binary = root / "other"
        subprocess.run(["rustc", "--test", "-C", "instrument-coverage", other, "-o", other_binary], check=True, timeout=20)
        subprocess.run([other_binary, "--list", "--format", "terse"], check=True, capture_output=True,
                       env=os.environ | {"LLVM_PROFILE_FILE": str(root / "other-%m-%p.profraw")}, timeout=5)
        cls.foreign_raw = next(root.glob("other-*.profraw"))

    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name).resolve()
        self.work = self.root / "run"
        self.work.mkdir(mode=0o700)
        (self.work / "build-profiles").mkdir(mode=0o700)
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
                            "LLVM_PROFILE_FILE": str(self.work / "build-profiles" / "%m-%p.profraw"), "FAKE_MODE": mode,
                            "WATT_COVERAGE_INVENTORY": str(self.manifest), "FAKE_RAW": str(self.raw), "FAKE_FOREIGN_RAW": str(self.foreign_raw), "FAKE_SIGNATURE": self.signature,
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
        self.assertEqual(profiles, [self.raw.read_bytes()] * 2)
        self.assertEqual((self.work / "inventory-environment").read_text(), "alpha\nbeta\ndelta\ngamma\n")
        self.assertLess(result.stdout.index("environment/0 PASS"), result.stdout.index("environment/1 PASS"))
        self.assertEqual(json.loads((self.work / "receipt-environment.json").read_bytes())["names"], NAMES)

    def test_child_of_same_binary_cannot_replace_the_group_leader(self):
        self.assertNotEqual(self.run_case("producer-child", slots=1).returncode, 0)
        self.assertFalse((self.work / "receipt-environment.json").exists())

    def test_wrong_module_signature_is_rejected(self):
        self.assertNotEqual(self.run_case("producer-foreign", slots=1).returncode, 0)
        self.assertFalse((self.work / "receipt-environment.json").exists())

    def test_truncated_leader_profile_is_rejected(self):
        self.assertNotEqual(self.run_case("producer-short", slots=1).returncode, 0)
        self.assertFalse((self.work / "receipt-environment.json").exists())

    def test_other_valid_module_cannot_be_renamed_as_leader(self):
        result = self.run_case("producer-schema", slots=1)
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn("leader module schema differs", result.stdout)
        self.assertNotIn("verified_ns=", result.stdout)
        self.assertFalse((self.work / "receipt-environment.json").exists())

    def test_same_module_child_may_accompany_the_leader(self):
        result = self.run_case("producer-family", slots=1)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        receipt = json.loads((self.work / "receipt-environment.json").read_bytes())
        group = receipt["groups"][0]
        self.assertEqual(len(group["profiles"]), 2)
        self.assertEqual(sum(p["pid"] == group["leader_pid"] for p in group["profiles"]), 1)
        self.assertTrue(all(p["sha256"] == hashlib.sha256(self.raw.read_bytes()).hexdigest() for p in group["profiles"]))

    def test_configurable_three_workers(self):
        result = self.run_case(slots=3)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(len(list(self.work.glob("*.profraw"))), 3)

    def register_all(self, mode, tamper=False):
        for kind in TARGETS:
            binary = self.binary.with_name(kind + "-fake")
            if binary != self.binary:
                binary.write_bytes(self.binary.read_bytes())
                binary.chmod(0o700)
            command, env = self.command(mode, binary=binary)
            command.insert(-2, "--register")
            env.update(self.callback_env())
            log = self.work / "runner.log"
            with log.open("w") as out:
                result = subprocess.run(command, env=env, pass_fds=(9,), stdout=out, stderr=subprocess.PIPE,
                                        text=True, timeout=12)
            result.stdout = log.read_text()
            if kind == TARGETS[-1]:
                return result
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertFalse(list(self.work.glob("*.profraw")))
            self.assertFalse(list(self.work.glob("receipt-*.json")))
            if tamper and kind == TARGETS[0]:
                binary.write_bytes(binary.read_bytes() + b"\n")

    def callback_env(self):
        key = runpy.run_path(str(RUNNER))["host_runner_key"]()
        return {key: str(RUNNER) + " --register"}

    def check_interrupted_registration(self, lose_parent):
        _, env = self.command(slots=1)
        env.update(self.callback_env())
        register = runpy.run_path(str(RUNNER))["test_target"]
        scope = register.__globals__
        write = scope["write_json"]

        def interrupted(path, value):
            write(path, value)
            if lose_parent:
                scope["PARENT"] = -1
            else:
                scope["stop"](signal.SIGTERM, None)

        args = [str(RUNNER), "--register", str(self.binary), "--show-output"]
        with patch.dict(os.environ, env), patch.object(sys, "argv", args), patch.dict(scope, write_json=interrupted):
            with self.assertRaisesRegex(ValueError, "cancelled during Cargo registration"):
                register(self.work)
        self.assertFalse(list(self.work.glob("receipt-*.json")))
        self.assertFalse(list(self.work.glob("registered-*.json")))
        self.assertFalse(list(self.work.glob("inventory-*")))

    def test_registration_cannot_acknowledge_interruption(self):
        self.check_interrupted_registration(False)

    def test_registration_cannot_acknowledge_parent_loss(self):
        self.check_interrupted_registration(True)

    def test_interrupt_after_link_removes_only_the_new_claim(self):
        scope = runpy.run_path(str(RUNNER))
        registered = self.work / "registered-watt.json"
        registered.write_text("prior")
        link = os.link

        def interrupted(source, dest):
            link(source, dest)
            if dest.name == "registered-ai.json":
                scope["stop"](signal.SIGHUP, None)

        with patch.object(os, "link", interrupted):
            with self.assertRaisesRegex(ValueError, "cancelled during Cargo registration"):
                scope["register_target"](self.work, "ai", {"ai": NAMES, "watt": NAMES}, {})
        self.assertEqual(registered.read_text(), "prior")
        self.assertFalse((self.work / "registered-ai.json").exists())
        self.assertFalse((self.work / "inventory-ai").exists())

    def test_registration_rechecks_the_original_object(self):
        result = self.register_all("ok", tamper=True)
        self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
        self.assertIn("registered coverage executable changed", result.stderr)
        self.assertFalse(list(self.work.glob("receipt-*.json")))

    def test_peer_failure_cancels_running_and_queued_targets(self):
        result = self.register_all("peer-fail")
        self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
        self.assertIn("leader=", result.stdout)
        self.assertIn("status=7", result.stdout)
        self.assertIn("status=124", result.stdout)
        self.assertEqual(set((self.work / "events").read_text().splitlines()),
                         {"start group-environment-0", "start group-watt-0"})
        self.assertFalse(list(self.work.glob("receipt-*.json")))

    def test_complete_target_receipts(self):
        (self.work / "reviewed-inventory.json").unlink()
        self.assertEqual(self.run_case(action="--prepare").returncode, 0)
        self.assertEqual(self.run_case(action="--verify").returncode, 2)
        result = self.register_all("overlap")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        events = (self.work / "events").read_text().splitlines()
        active = set()
        for event in events:
            action, group = event.split()
            if action == "start":
                self.assertNotIn(group, active)
                active.add(group)
                self.assertLessEqual(len(active), 2)
            else:
                active.remove(group)
        self.assertFalse(active)
        self.assertEqual(len(events), 28)
        self.assertEqual(result.stdout.count("verified_ns="), 14)
        self.assertLess(events.index("end group-watt-0"), events.index("start group-cli-0"))
        self.assertLess(events.index("start group-cli-0"), events.index("end group-environment-0"))
        self.assertEqual(len(list(self.work.glob("group-*/own"))), 14)
        self.assertEqual((self.work / "unit-object").read_text(),
                         str(self.binary.with_name("watt-fake")) + "\n")
        # A genuine build profile is excluded; a measured raw file altered
        # after group acceptance must fail even with unchanged path/length.
        (self.work / "build-profiles" / self.raw.name).write_bytes(self.raw.read_bytes())
        profile = next(self.work.glob("group-*.profraw"))
        saved = profile.read_bytes()
        profile.write_bytes(saved[:-1] + bytes([saved[-1] ^ 1]))
        changed = self.run_case(action="--verify")
        self.assertEqual(changed.returncode, 2)
        self.assertIn("changed raw profile", changed.stderr)
        profile.write_bytes(saved)
        receipt_path = self.work / "receipt-environment.json"
        original_receipt = receipt_path.read_bytes()
        receipt = json.loads(original_receipt)
        receipt["discovery"]["schema_sha256"] = "0" * 64
        receipt_path.write_text(json.dumps(receipt))
        changed = self.run_case(action="--verify")
        self.assertEqual(changed.returncode, 2)
        self.assertIn("discovery module schema changed", changed.stderr)
        receipt = json.loads(original_receipt)
        group = receipt["groups"][0]
        leader = next(p for p in group["profiles"] if p["id"] == group["leader_profile"])
        leader_path = self.work / leader["id"]
        leader_bytes = leader_path.read_bytes()
        foreign = self.foreign_raw.read_bytes()
        leader_path.write_bytes(foreign)
        leader["bytes"] = len(foreign)
        leader["sha256"] = hashlib.sha256(foreign).hexdigest()
        receipt_path.write_text(json.dumps(receipt))
        changed = self.run_case(action="--verify")
        self.assertEqual(changed.returncode, 2)
        self.assertIn("final leader module schema changed", changed.stderr)
        leader_path.write_bytes(leader_bytes)
        receipt_path.write_bytes(original_receipt)
        result = self.run_case(action="--verify")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("Excluded Cargo build profiles: 1", result.stdout)
        receipts = json.loads((self.work / "shard-receipts.json").read_bytes())
        self.assertEqual(set(receipts), set(TARGETS))
        expected = runpy.run_path(str(RUNNER))["runtime_sha256"](self.command()[1])
        for kind, receipt in receipts.items():
            registration = json.loads((self.work / f"registered-{kind}.json").read_bytes())
            self.assertEqual(registration["context"]["runtime_sha256"], expected)
            self.assertEqual(receipt["runtime_sha256"], expected)
            self.assertEqual({group["runtime_sha256"] for group in receipt["groups"]}, {expected})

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
