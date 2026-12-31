#!/usr/bin/env python3
"""Exercise ordinary checkpoints with local stand-ins, no real builds or counters."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import redirect_stdout, redirect_stderr
import io
import os
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

RUNNER = Path(__file__).with_name("coverage-shards.py").resolve()


class GroupTests(unittest.TestCase):
    def setUp(self):
        module = runpy.run_path(str(RUNNER))
        self.s = module["dispatch"].__globals__
        self.g = self.s["GROUPS"]["control"].__globals__
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name).resolve()
        self.work = self.root / "work"
        self.work.mkdir(mode=0o700)
        self.cli = self.root / "debug/watt"
        self.cli.parent.mkdir()
        self.cli.write_bytes(b"cli")
        self.env = dict(WATT_COVERAGE_GROUPS="1", CARGO_TARGET_DIR=str(self.root),
                        WATT_TEST_SCRATCH=str(self.work), PRIVATE_VALUE="not a retained value")
        self.enterContext(patch.dict(os.environ, self.env, clear=True))
        self.enterContext(redirect_stdout(io.StringIO()))
        self.enterContext(redirect_stderr(io.StringIO()))
        self.enterContext(patch.dict(self.s, workers=lambda: 1, work_directory=lambda: self.work,
                                    preflight_cargo=lambda: None, inventory=lambda _: self.inventory,
                                    profile_schema=lambda path: path.read_bytes()[8:].decode()))
        self.enterContext(patch.dict(self.g, source=lambda *_: dict(slots=1, tree="first"),
                                    artifacts=lambda *_: {"cli": self.s["digest"](self.cli)}))
        self.s["STOP"].clear()
        self.inventory = {"cli": ["first"], "measure": ["second"], "watt": ["third"]}
        (self.work / "reviewed-inventory.json").write_text("fixture")
        (self.work / "tests.log").write_text("original failure")
        self.control("--group-base")
        self.parent = dict(os.environ, OUT_DIR="cargo")
        targets = {}
        self.modules = {"cli": "10_0", "measure": "20_0", "watt": "30_0", "image": "40_0"}
        for kind, names in self.inventory.items():
            path = self.cli.with_name(kind + "-fixture")
            path.write_text(kind)
            discovery = self.reference(kind) | {"listing": names[0] + ": test\n"}
            targets[kind] = dict(names=names, binary=str(path), binary_sha256=self.s["digest"](path),
                                 cli_sha256=self.s["digest"](self.cli), discovery=discovery,
                                 runtime_sha256=self.s["runtime_sha256"](self.parent))
        self.plan = dict(targets=targets, certificates={}, artifacts=self.g["artifacts"](), cli=self.reference("image"),
                         base=self.s["digest"](self.work / "group-base.json"), delta={"OUT_DIR": "cargo"},
                         environment=self.g["pin"](self.g["encode"](self.g["environment"](self.parent))))
        self.g["write"](self.work / "group-plan.json", self.plan)
        (self.work / "group-records").mkdir()
        self.calls = []
        self.failure = "measure"
        self.s["run"] = self.run_group

    def control(self, *args):
        self.g["control"](self.work, list(args), self.s)

    def proof(self, pid, status):
        return dict(pid=pid, status=status, eof=True, reaped=True, adopted=0, watchdog=pid + 1)

    def raw(self, path, kind, pid, prefix=""):
        name = f"{self.modules[kind]}-{pid}.profraw"
        path = path / (prefix + "-" + name if prefix else name)
        path.write_bytes(self.s["RAW_MAGIC"] + kind.encode() * 64)
        return path

    def reference(self, kind):
        directory = self.work / ("discovery-" + kind)
        directory.mkdir()
        path = self.raw(directory, kind, 12)
        raw = self.s["profile_record"](path)
        return dict(directory=directory.name, profile=raw, writer=self.proof(12, 0),
                    raw_pins=self.g["raw_pins"](directory, [raw]),
                    schema_sha256=self.s["profile_schema"](path))

    def run_group(self, command, env, timeout, *, proof):
        traced = command[0] == "strace"
        if traced:
            folder, command = Path(command[8]).parent, command[9:]
        kind = Path(command[0]).name.split("-")[0]
        self.calls.append(kind)
        self.assertEqual(env["OUT_DIR"], "cargo")
        pid = 10 * len(self.calls) + 10
        prefix = f"group-{kind}-0"
        self.raw(self.work, kind, pid, prefix)
        if kind == "cli":
            self.raw(self.work, "image", pid + 2, prefix)
        status = 101 if self.failure == kind else 0
        if traced:
            argv = self.s["json"].dumps(list(map(str, command)))
            lines = [f'execve("{command[0]}", {argv}, 0x7ffe) = 0']
            if kind == "cli":
                lines.append(f'clone3(0x1, 0x2) = {pid+2}')
                (folder / f"trace.{pid+2}").write_text(
                    f'execve("{self.cli}", ["{self.cli}"], 0x7ffe) = 0\n+++ exited with 2 +++\n')
            lines.append(f'+++ exited with {status} +++')
            (folder / f"trace.{pid}").write_text("\n".join(lines)+"\n")
            pid += 4
        proof.update(self.proof(pid, status))
        name, = self.inventory[kind]
        output = ("running 1 test\ntest " + name + " ... ok\nsuccesses:\n    " + name +
                  "\n\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s\n")
        return status, output if not status else "FAILED\n", pid

    def start(self):
        plans = {k: self.s["group_plan"](self.work, k, row.copy(), 1, self.parent)
                 for k, row in self.plan["targets"].items()}
        checkpoint = self.g["Checkpoint"](self.work, self.plan, {})
        with ThreadPoolExecutor(max_workers=1) as pool:
            self.s["dispatch"](pool, self.work, plans, self.cli, self.s["digest"](self.cli), 1, checkpoint)

    def failed(self):
        with self.assertRaisesRegex(ValueError, "incomplete sharded"):
            self.start()
        self.failure = None
        self.assertTrue((self.work / "group-failed.json").exists())
        self.assertFalse(list(self.work.glob("receipt-*")))

    def approve(self):
        self.control("--group-review")
        return self.s["digest"](self.work / "group-review.json")

    def verify(self):
        records = {k: self.s["json"].loads((self.work / f"receipt-{k}.json").read_bytes()) for k in self.inventory}
        self.g["verify_complete"](self.work, records, self.s)
        return {(kind, name) for kind, row in records.items() for group in row["groups"] for name in group["names"]}

    def test_exact_resumed_inventory_matches_uninterrupted(self):
        self.failed()
        sha = self.approve()
        self.control("--group-resume", sha)
        resumed = self.verify()
        self.assertEqual(self.calls, ["cli", "measure", "measure", "watt"])
        self.assertEqual(len(list((self.work / "excluded-attempt").glob("*.profraw"))), 1)
        with self.assertRaises((ValueError, FileExistsError)):
            self.control("--group-resume", sha)
        other = GroupTests()
        self.addCleanup(other.doCleanups)
        other.setUp()
        other.failure = None
        other.start()
        self.assertEqual(other.calls, ["cli", "measure", "watt"])
        self.assertEqual(resumed, other.verify())

    def test_nested_cargo_partition_is_always_fresh(self):
        nested = ("qa_regressions", 7)
        other = ("qa_regressions", 6)
        fixture = "shared_cargo_target_refreshes_embedded_tools_on_worktree_switch"
        completed = {nested: (True, "ok", {"names": ["other", fixture]}),
                     other: (True, "ok", {"names": ["adjacent"]})}
        pending = {("watt", 0): None}
        self.g["retry_nested"](completed, pending)
        self.assertEqual(set(completed), {other})
        self.assertEqual(set(pending), {nested, ("watt", 0)})

    def test_writer_type_confusion_and_undeclared_fields(self):
        proof = self.proof(13, 0)
        for invalid in (dict(status=0.0), dict(status=False), dict(pid=13.0), dict(unexpected=1)):
            with self.assertRaises(ValueError):
                self.g["writer"](proof | invalid, 13, 0)

    def test_callback_delta_only_contains_approved_cargo_injections(self):
        base = self.g["environment"](self.env)
        delta = self.g["cargo_delta"]
        for key in ("CARGO_PKG_NAME", "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER", "WATT_NATIVE_WORKTREE"):
            self.assertEqual(delta(base, self.env | {key: "."}), {key: "."})
        self.assertEqual(self.g["environment"](self.env | {"_": "python"}), base)
        self.assertEqual(delta(base, self.env | {"_": "volatile"}), {})
        self.assertEqual(delta(base, self.env | {"CARGO_BIN_EXE_watt": str(self.cli)}),
                         {"CARGO_BIN_EXE_watt": str(self.cli)})
        with self.assertRaises(ValueError):
            self.g["certificates"]({"SSL_CERT_DIR": "relative"})
        with self.assertRaises(ValueError):
            delta(base | {"SSL_CERT_FILE": "old"}, self.env | {"SSL_CERT_FILE": "/changed"})
        for suffix in ("native-profile", "thread-pair"):
            name = "watt-" + suffix
            key = "CARGO_BIN_EXE_" + name
            valid = {key: str(self.cli.parent / name)}
            self.assertEqual(delta(base, self.env | valid), valid)
            with self.assertRaises(ValueError):
                delta(base, self.env | {key: "/other"})
        with self.assertRaisesRegex(ValueError, "search path"):
            delta(self.g["environment"](self.env | {"PATH": "/bin"}), self.env | {"PATH": "/bin:/other"})
        for injection in (dict(WATT_NATIVE_WORKTREE="/"), dict(RUSTFLAGS="new"), dict(API_KEY="value"),
                          dict(CARGO_BIN_EXE_watt="/other")):
            with self.assertRaises(ValueError):
                delta(base, self.env | injection)


    def test_unit_failure_retries_only_unit_and_preserves_partial_trace(self):
        self.failure = "watt"
        self.failed()
        for name in ("owner-trace", "rust-leaf"):
            (self.work / name).mkdir()
        self.control("--group-resume", self.approve())
        self.assertEqual(self.calls, ["cli", "measure", "watt", "watt"])
        self.assertTrue((self.work / "excluded-attempt/owner-trace").is_dir())
        self.verify()

    def test_reject_changed_review_environment_source_or_object(self):
        self.failed()
        sha = self.approve()
        with self.assertRaisesRegex(ValueError, "approval"):
            self.control("--group-resume", "0" * 64)
        self.assertNotIn(self.env["PRIVATE_VALUE"], (self.work / "group-base.json").read_text())
        with patch.dict(os.environ, PRIVATE_VALUE="changed"), self.assertRaisesRegex(ValueError, "environment"):
            self.control("--group-resume", sha)
        with patch.dict(self.g, source=lambda *_: {"tree": "different"}), self.assertRaises(ValueError):
            self.control("--group-resume", sha)
        self.cli.write_text("changed mapping")
        with self.assertRaisesRegex(ValueError, "original object"):
            self.control("--group-resume", sha)
        self.assertEqual(self.calls, ["cli", "measure"])

    def test_reject_foreign_extra_and_substituted_profiles(self):
        self.failed()
        path = self.raw(self.work, "image", 32, "group-cli-0")
        with self.assertRaisesRegex(ValueError, "additional raw"):
            self.approve()
        path.unlink()
        path = self.raw(self.work / "discovery-cli", "image", 32)
        with self.assertRaisesRegex(ValueError, "discovery"):
            self.approve()
        path.unlink()
        path = next(self.work.glob("group-cli-0-40_0-*.profraw"))
        original = self.s["profile_schema"]
        with patch.dict(self.s, profile_schema=lambda p: "other" if p == path else original(p)):
            with self.assertRaisesRegex(ValueError, "incompatible child"):
                self.approve()
        sha = self.approve()
        data = path.read_bytes()
        path.rename(self.work / "retained")
        path.write_bytes(data)
        with self.assertRaisesRegex(ValueError, "original raw identity"):
            self.control("--group-resume", sha)

    def test_final_verification_rejects_lost_exit_or_failed_attempt(self):
        self.failed()
        self.control("--group-resume", self.approve())
        self.verify()
        trace = self.work / "lineage-1-cli-0/trace.22"
        text = trace.read_text()
        trace.write_text(text.replace("exited with 2", "exited with 1"))
        with self.assertRaisesRegex(ValueError, "lineage changed"):
            self.verify()
        trace.write_text(text)
        failed = next((self.work / "excluded-attempt").iterdir())
        failed.unlink()
        with self.assertRaisesRegex(ValueError, "excluded profiles"):
            self.verify()
        failed.parent.rmdir()
        with self.assertRaises(FileNotFoundError):
            self.verify()

    def test_foreign_pid_cannot_claim_a_matching_cli_image(self):
        self.failed()
        folder = self.work / "lineage-1-cli-0"
        command = [self.cli.with_name("cli-fixture"), "--show-output", "--format", "pretty",
                   "--exact", "first", "--test-threads=1", "--color", "never"]
        for pid in (404, 24):
            with self.assertRaisesRegex(ValueError, "producer"):
                self.g["lineage"](folder, command, 24, [{"pid": pid}], self.s["OWNER"]["trace_bytes"])
        trace = folder / "trace.22"
        text = trace.read_text()
        trace.write_text(text.replace("exited with 2", "killed by SIGKILL"))
        with self.assertRaisesRegex(ValueError, "producer"):
            self.approve()
        trace.write_text(text.replace("exited with 2", "exited with 0"))
        with self.assertRaisesRegex(ValueError, "lineage changed"):
            self.approve()

    def test_missing_writer_or_case_or_record_refused(self):
        self.failed()
        folder = self.work / "group-records"
        item = folder / "1-cli-0.json"
        row = self.g["read"](item)
        manifest = self.g["read"](self.work / "group-failed.json")
        jobs = self.g["jobs_for"](self.plan["targets"], self.s, 1)
        for field in ("eof", "reaped", "status", "case"):
            changed = self.s["json"].loads(self.g["encode"](row))
            if field == "case":
                changed["group"]["names"] = ["other"]
            else:
                changed["group"]["writer"][field] = 1 if field == "status" else False
            item.unlink()
            manifest["records"][item.name] = self.g["write"](item, changed)
            with self.assertRaises(ValueError):
                self.g["read_attempt"](self.work, manifest, self.plan, jobs, self.s, partial=True)
        item.unlink()
        with self.assertRaisesRegex(ValueError, "inventory"):
            self.approve()

    def test_adopted_child_that_drops_the_lease_is_still_waited_for(self):
        # Never replace the invoking shell's real fd9.
        script = """
import fcntl, os, runpy, sys
from pathlib import Path
root = Path(os.environ["WATT_TEST_SCRATCH"])
(root / ".watt-test-owner").write_text("watt-sharded-retained-v1\\n")
fd = os.open(root / ".watt-test-lock", os.O_RDWR | os.O_CREAT, 0o600)
os.dup2(fd, 9)
fcntl.flock(9, fcntl.LOCK_EX)
run = runpy.run_path(sys.argv[1])["run"]
producer = '''
import os, time
from pathlib import Path
if not os.fork():
    os.setsid()
    os.closerange(0, 10)
    time.sleep(.15)
    Path(os.environ["WATT_TEST_SCRATCH"], "done").touch()
    os._exit(0)
os._exit(0)
'''
proof = {}
code, out, pid = run([sys.executable, "-c", producer], dict(os.environ), 5, proof=proof)
assert code == 0 and proof["pid"] == pid and proof["adopted"] == 1 and (root / "done").is_file(), proof
assert run([sys.executable, "-c", "import time; time.sleep(3)"], dict(os.environ), 0, proof={})[0] == 124
"""
        result = subprocess.run([sys.executable, "-IB", "-c", script, str(RUNNER)],
                                capture_output=True, timeout=10)
        self.assertEqual(result.returncode, 0, result.stderr)


if __name__ == "__main__":
    unittest.main()
