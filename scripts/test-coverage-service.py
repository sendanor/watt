"""Tiny receipt checks. No service authority, real children or LLVM invocation."""
import hashlib
import json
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
        self.pids.update({"saved-writer": 18, "saved-reader": 19, "saved-list": 20, "saved-aux": 21})
        rows = {}
        for role, pid in self.pids.items():
            short = role.removeprefix("saved-")
            folder = "s" if role.startswith("saved-") else "d"
            if short in ("list", "aux"):
                label = "list" if short == "list" else "provision"
                path = self.root / folder / "aux-raw" / f"{label}-{pid}.profraw"
            elif short in ("writer", "reader"):
                path = self.root / folder / "controller-raw" / f"{role}-999_0-{pid}.profraw"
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

    def test_only_seven_successes(self):
        rows = self.verify()
        self.assertEqual(list(rows), ["provision", "withdraw", "recover", "writer", "reader",
                                      "saved-writer", "saved-reader"])
        self.assertEqual([r["profile"]["pid"] for r in rows.values()], [10, 11, 13, 14, 15, 18, 19])

    def test_saved_auxiliary_profiles_are_required_but_not_credited(self):
        (self.root / "s/aux-raw/list-20.profraw").unlink()
        with self.assertRaises(ValueError):
            self.verify()

    def test_saved_reader_cannot_come_from_build_directory(self):
        raw = self.root / "s/controller-raw/saved-reader-999_0-19.profraw"
        raw.rename(self.root / "d/controller-raw" / raw.name)
        with self.assertRaises((ValueError, FileNotFoundError)):
            self.verify()

    def test_saved_writer_cannot_reuse_provision_pid(self):
        self.pids["saved-writer"] = self.pids["saved-aux"]
        with self.assertRaises(ValueError):
            self.verify()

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


class SavedJournal(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        root = self.root = Path(temp.name)
        store = root / "products"
        directory = store / "receipt-job"
        directory.mkdir(parents=True)
        (root / "journal").mkdir()
        (root / "ledger").mkdir()
        gate = root / "ledger/gate"
        gate.touch()
        identity = SERVICE["PROOF"]["identity"]
        epoch = "ef" * 16
        ids = identity(root / "ledger") + identity(gate)
        ticket = hashlib.sha256(b"watt-admission-ticket-v1\0")
        for value in ids:
            ticket.update(value.to_bytes(8, "little"))
        ticket.update(bytes.fromhex(epoch))
        ticket.update((1).to_bytes(8, "little"))
        self.binding = dict(generation=1, ticket=list(ticket.digest()))
        items, files = [], []
        for name in ("stdout", "stderr"):
            data = SERVICE["DISPATCH"]["SAVED_" + name.upper()]
            path = directory / name
            path.write_bytes(data)
            path.chmod(0o400)
            items.append(dict(name=name, length=len(data), sha256=hashlib.sha256(data).hexdigest()))
            files.append([*identity(path), 7])
        self.envelope = [{}, items, "supervised-saved-test-v1", {}, 123]
        self.state = dict(state="WorkerTerminal", status="Succeeded", retained_bytes=20480,
                          products=[*identity(directory), 7], files=files)
        fields = "\t".join(map(str, [*identity(gate), epoch, 5, 6, 7, 4, 1024, 65536, 12, 3]))
        (root / "ledger-1.tsv").write_text(f"watt-admission-v3\t{fields}\t1\n")
        dev, ino = identity(store)
        settled = (f"watt-admission-v5\t{fields}\t2\n"
                   f"store\t{bytes(store).hex()}\t{dev}\t{ino}\t{'11' * 32}\t20480\n")
        (root / "ledger-2.tsv").write_text(settled)
        (root / "ledger/ledger").write_text(settled)

    def verify(self):
        self.state["envelope"] = list(json.dumps(self.envelope).encode())
        record = dict(job="job", binding=self.binding, state=self.state)
        data = json.dumps(dict(binding=[17] * 32, records=[record], generation=1)).encode()
        (self.root / "journal/journal").write_bytes(
            b"WATT build journal v2\n" + hashlib.sha256(data).digest() + data)
        budget = dict(cpus=[4], memory_bytes=1024, disk_bytes=65536, tasks=12, jobs=3)
        config = dict(admission=dict(budget=budget, worker=dict(disk_bytes=65536)))
        return SERVICE["journal_state"](self.root, config, dict(namespace=[5, 6], mount=7),
                                        dispatch=True, module=None, saved=True)

    def test_exact_saved_ticket_and_report(self):
        self.assertEqual([r["job"] for r in self.verify()], ["job"])
        self.binding["ticket"][0] ^= 1
        with self.assertRaisesRegex(ValueError, "wrong saved service ticket"):
            self.verify()

    def test_build_adapter_cannot_claim_saved_result(self):
        self.envelope[2] = "supervised-build-v1"
        with self.assertRaisesRegex(ValueError, "unexpected service manifest"):
            self.verify()

    def test_saved_report_rejects_an_extra_module(self):
        (self.root / "products/receipt-job/module.wasm").touch()
        with self.assertRaisesRegex(ValueError, "wrong retained product set"):
            self.verify()

    def test_saved_report_must_include_both_expected_cases(self):
        path = self.root / "products/receipt-job/stdout"
        data = b"PASS test_main (1)\n"
        path.chmod(0o600)
        path.write_bytes(data)
        path.chmod(0o400)
        self.envelope[1][0].update(length=len(data), sha256=hashlib.sha256(data).hexdigest())
        with self.assertRaisesRegex(ValueError, "service product changed"):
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
