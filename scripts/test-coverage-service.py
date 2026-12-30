"""Tiny receipt checks. No service authority, real children or LLVM invocation."""
import hashlib
from pathlib import Path
import runpy
import tempfile
import unittest
from unittest.mock import patch

SERVICE = runpy.run_path(str(Path(__file__).with_name("coverage-service.py")))
SHARDS = SERVICE["SHARDS"]
save = SERVICE["save"]


class ServiceProfiles(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.discovery = dict(profile=dict(module="999_0"), schema_sha256="unit")
        self.pids = dict(provision=10, withdraw=11, abandon=12, recover=13,
                         writer=14, reader=15, list=16, aux=17)
        rows = {}
        for role, pid in self.pids.items():
            if role in ("list", "aux"):
                label = "list" if role == "list" else "provision"
                path = self.root / "d/aux-raw" / f"{label}-{pid}.profraw"
            elif role in ("writer", "reader"):
                path = self.root / "d/controller-raw" / f"{role}-999_0-{pid}.profraw"
            else:
                folder = "loss/interrupted-raw" if role == "abandon" else "loss/raw"
                path = self.root / folder / f"999_0-{pid}.profraw"
            path.parent.mkdir(parents=True, exist_ok=True)
            data = SHARDS["RAW_MAGIC"] + bytes([pid]) * 64
            path.write_bytes(data)
            path.chmod(0o600)
            if role in ("provision", "withdraw", "recover"):
                rows[path.name] = dict(role=role, pid=pid, sha256=hashlib.sha256(data).hexdigest())
        save(self.root / "loss/case-producers.json", rows)

    def verify(self, schema="unit"):
        with patch.dict(SHARDS, profile_schema=lambda path: schema):
            return SERVICE["profiles"](self.root, self.discovery, self.pids)

    def test_only_five_successes(self):
        rows = self.verify()
        self.assertEqual(list(rows), ["provision", "withdraw", "recover", "writer", "reader"])
        self.assertEqual([r["profile"]["pid"] for r in rows.values()], [10, 11, 13, 14, 15])

    def test_uncredited_owner_cannot_supply_a_profile(self):
        (self.root / "loss/interrupted-raw/999_0-12.profraw").rename(self.root / "loss/raw/999_0-12.profraw")
        with self.assertRaises(ValueError):
            self.verify()

    def test_wrong_counter_layout(self):
        with self.assertRaises(ValueError):
            self.verify("other")

    def test_wrong_raw_identity(self):
        path = self.root / "d/controller-raw/writer-999_0-14.profraw"
        path.rename(path.with_name("writer-444_0-14.profraw"))
        with self.assertRaises((ValueError, FileNotFoundError)):
            self.verify()

    def test_changed_withdrawal_bytes(self):
        path = self.root / "loss/raw/999_0-11.profraw"
        path.write_bytes(path.read_bytes() + b"x")
        with self.assertRaises(ValueError):
            self.verify()

    def test_pid_reuse(self):
        self.pids["writer"] = self.pids["abandon"]
        with self.assertRaises(ValueError):
            self.verify()


class Drain(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name).resolve()
        self.locks = [[61, 11], [61, 12]]
        self.enterContext(patch.dict(SERVICE["GATE"]["GATE"], locks=lambda: self.locks))
        self.enterContext(patch.dict(SERVICE["PROOF"], CGROUP=self.root))
        self.root = SERVICE["service_slice"]()
        self.root.mkdir(parents=True)

    def test_existing_generation_blocks_launch(self):
        (self.root / "watt-generation-2-live.service").mkdir()
        with self.assertRaisesRegex(ValueError, "already active"):
            with SERVICE["drain"](self.root, "d"):
                self.fail("launched with an earlier generation alive")

    def test_missing_controller_receipt_does_not_skip_drain(self):
        child = self.root / "watt-broker-live.service"
        with patch("time.sleep", side_effect=lambda _: child.rmdir()) as sleep:
            with self.assertRaisesRegex(RuntimeError, "original failure"):
                with SERVICE["drain"](self.root, "loss"):
                    child.mkdir()
                    raise RuntimeError("original failure")
        sleep.assert_called_once()
        self.assertEqual(SERVICE["read"](self.root / "loss-drain.json")["locks"], self.locks)

    def test_reader_timeout_does_not_skip_drain(self):
        import signal
        child = self.root / "watt-generation-2-live.service"
        with patch("time.sleep", side_effect=lambda _: child.rmdir()) as sleep:
            with self.assertRaises(TimeoutError):
                with SERVICE["drain"](self.root, "d"):
                    child.mkdir()
                    signal.getsignal(signal.SIGALRM)(signal.SIGALRM, None)
        sleep.assert_called_once()
        self.assertEqual(signal.getitimer(signal.ITIMER_REAL), (0, 0))

    def test_interruption_during_drain_is_terminal(self):
        import signal
        child = self.root / "watt-service-live.service"

        def interrupt(_):
            signal.getsignal(signal.SIGTERM)(signal.SIGTERM, None)
            child.rmdir()

        with patch("time.sleep", side_effect=interrupt):
            with self.assertRaisesRegex(ValueError, "interrupted during"):
                with SERVICE["drain"](self.root, "d"):
                    child.mkdir()
        self.assertEqual(SERVICE["read"](self.root / "d-drain.json")["interrupted"], [signal.SIGTERM])


if __name__ == "__main__":
    unittest.main()
