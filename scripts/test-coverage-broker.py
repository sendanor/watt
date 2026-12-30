"""Small synthetic broker evidence controls. No manager, WATT or Cargo invocation."""
import hashlib
import json
from pathlib import Path
import runpy
import tempfile
import unittest
from unittest.mock import patch

broker = runpy.run_path(str(Path(__file__).with_name("coverage-broker.py")))
case = broker["CASE"]
proof = broker["PROOF"]
save = proof["save"]


def sha(data):
    return hashlib.sha256(data).hexdigest()


def encode(obj):
    return list(json.dumps(obj).encode())


def journal_bytes(record):
    payload = json.dumps(record).encode()
    return b"WATT build journal v2\n" + hashlib.sha256(payload).digest() + payload


class BrokerEvidence(unittest.TestCase):
    def setUp(self):
        session = tempfile.TemporaryDirectory()
        self.addCleanup(session.cleanup)
        root = self.root = Path(session.name).resolve()
        self.unit = dict(binary="/unit", binary_sha256="b" * 64, cli_sha256="c" * 64,
                         discovery=dict(profile=dict(module="57_0"), schema_sha256="schema"),
                         names=[case, "other"])
        tools = {}
        for key in ("WATT_BUILD_CLI", "WATT_SYSTEMCTL", "WATT_SYSTEMD_RUN"):
            tools[key], tools[key + "_SHA256"] = "/" + key.lower(), sha(key.encode())
        self.plan = dict(tree="reviewed", trust="cooperative-user-manager", storage="trusted-cooperative",
                         service_cases="withdraw-loss-recover-dispatch-saved", tools=tools, cpu=4, free_floor_bytes=12345)
        save(root / "approved.json", self.plan)
        pins = broker["validate"](self.plan, "reviewed")
        pins.update(BROKER_PROOF=self.unit["binary"], BROKER_PROOF_SHA256=self.unit["binary_sha256"])
        unit = proof["CGROUP"] / "watt-broker-control.service"
        floor = self.plan["free_floor_bytes"]
        free = floor + proof["DISK"]
        save(root / "request.json", dict(coverage=True, cpu=4, floor=floor, pins=pins, unit=unit.name))
        save(root / "launch.json", [pins["WATT_SYSTEMD_RUN"], "--unit=" + unit.name,
                                     "--property=CPUQuota=100%", "--property=CPUQuotaPeriodSec=100ms",
                                     "--property=CPUAffinity=4", "--controller",
                                     str(root), broker["digest"](root / "request.json")])
        save(root / "launch-status.json", 0)
        config = proof["configuration"](root, pins, 4, unit, floor, coverage=True)
        save(root / "plan.json", config)
        epoch = "ff" * 16
        config["admission"]["epoch"] = epoch
        save(root / "service.json", config)
        save(root / "controller.json", dict(unit=str(unit), invocation="1" * 32,
             values={"cpu.max": "100000 100000", "memory.max": "1073741824",
                     "memory.swap.max": "0", "pids.max": "48"}, free=free, cpu=4,
             identity=[1, 2], namespace=[7, 8], mount=9))
        budget = f"1\t2\t{epoch}\t7\t8\t9\t4\t1610612736\t67108864\t60\t3"
        save(root / "ledger-1.tsv", f"watt-admission-v3\t{budget}\t1\n".encode())
        binding = b"x" * 32
        products = str(root / "products").encode().hex()
        final = (f"watt-admission-v5\t{budget}\t4\n"
                 f"store\t{products}\t3\t4\t{binding.hex()}\t32768\n").encode()
        (root / "ledger").mkdir()
        save(root / "ledger-4.tsv", final)
        save(root / "ledger/ledger", final)
        (root / "journal").mkdir()
        journal = dict(binding=list(binding), records=[])
        module = b"module"
        (root / "reference").mkdir()
        save(root / "reference/reference.wasm", module)
        products = {"module.wasm": module, "stderr": proof["DIAGNOSTIC"]}
        jobs = []
        for status, code, items in [("Cancelled", None, {}), ("Succeeded", 0, products),
                                    ("Failed", 2, {"stderr": b"rejected"})]:
            receipt = dict(identity=dict(job=status), status=status, exit_code=code)
            artifacts = [dict(name=k, length=len(v), sha256=sha(v)) for k, v in items.items()]
            jobs.append(dict(job=status, receipt=encode(receipt), manifest=encode(artifacts),
                             products={k: list(v) for k, v in items.items()}))
            state = dict(state="Terminal", status=status)
            if items:
                state.update(state="WorkerTerminal", retained_bytes=20480 if code == 0 else 12288,
                             envelope=encode([receipt, artifacts, "supervised-build-v1", {}, 55]))
            journal["records"].append(dict(job=status, state=state))
        save(root / "journal/journal", journal_bytes(journal))
        config = list(bytes.fromhex(broker["digest"](root / "service.json")))
        witness = json.dumps(dict(producer=33, config=config, jobs=jobs))
        reap = json.dumps(dict(producer=33, reader=22, exit=0))
        data = (f"WATT_BROKER_WITNESS {witness}\nWATT_BROKER_REAP {reap}\n"
                f"WATT_BROKER_RESTART {witness}\n")
        for label, count, pid in (("provision", 1, 11), ("restart", 2, 22), ("gate", 1, 44)):
            args = ["/unit", "--exact", case, "--nocapture", "--test-threads=1"]
            save(root / (label + ".json"), dict(argv=args, pid=pid, status=0))
            save(root / (label + ".stderr"), b"")
            out = f"test {case} ... ok\n" * count
            if label == "restart":
                out += data
            out += "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 1 filtered out;\n" * count
            save(root / (label + ".stdout"), out.encode())
        save(root / "verified.json", dict(event="verified", free=free, module=sha(module),
             output_sha256=broker["digest"](root / "restart.stdout")))
        with patch.dict(proof["gate_request"].__globals__, identity=lambda _: [1, 2], mount=lambda _: 9):
            request = proof["gate_request"](unit, "1" * 32, 44, root, root, pins["WATT_BUILD_CLI_SHA256"])
        save(root / "gate-request.bin", request)
        streams = [b"", proof["DIAGNOSTIC"], module]
        header = dict(request=list(hashlib.sha256(b"watt-gated-build-v1\0" + request).digest()),
                      child_pid=55, exit_code=0, streams=list(map(len, streams)),
                      hashes=[list(hashlib.sha256(stream).digest()) for stream in streams])
        data = json.dumps(header).encode()
        save(root / "gate-result.bin", b"\x02" + len(data).to_bytes(4, "little") + data + b"".join(streams))
        (root / "raw").mkdir()
        for pid in (11, 22, 33, 44):
            save(root / "raw" / f"57_0-{pid}.profraw", broker["SHARDS"]["RAW_MAGIC"] + bytes(64))
        schema = patch.dict(broker["SHARDS"], profile_schema=lambda path: "schema")
        schema.start()
        self.addCleanup(schema.stop)

    def verify(self):
        return broker["verify"](self.root, self.unit, "reviewed")

    def test_wrong_event_module_headroom_or_output(self):
        path = self.root / "verified.json"
        receipt = json.loads(path.read_bytes())
        self.verify()
        for key, value in (("event", "failed"), ("module", "0" * 64), ("output_sha256", "0" * 64),
                           ("free", receipt["free"] - 1), ("free", float(receipt["free"]))):
            path.write_text(json.dumps(receipt | {key: value}))
            with self.subTest(key=key), self.assertRaisesRegex(ValueError, "broker final"):
                self.verify()
        for key in receipt:
            path.write_text(json.dumps({k: v for k, v in receipt.items() if k != key}))
            with self.subTest(missing=key), self.assertRaisesRegex(ValueError, "broker final"):
                self.verify()

    def test_missing_or_changed_controller_ledger_and_journal(self):
        for name, old, bad in [("ledger-1.tsv", b"v3", b"v4"), ("ledger-4.tsv", b"32768", b"32769"),
                               ("ledger/ledger", b"v5", b"v3"), ("controller.json", b"100000 100000", b"50000 100000"),
                               ("journal/journal", b"Succeeded", b"Cancelled")]:
            path = self.root / name
            data = path.read_bytes()
            path.unlink()
            with self.subTest(missing=name), self.assertRaises(FileNotFoundError):
                self.verify()
            path.write_bytes(data.replace(old, bad))
            with self.subTest(changed=name), self.assertRaises(ValueError):
                self.verify()
            path.write_bytes(data)

    def test_reserved_ledger_requires_v5_and_exact_total_in_both_copies(self):
        copies = [self.root / name for name in ("ledger-4.tsv", "ledger/ledger")]
        original = copies[0].read_bytes()
        for old, bad in ((b"v5", b"v4"), (b"32768", b"32767"), (b"32768", b"32769")):
            for path in copies:
                path.write_bytes(original.replace(old, bad))
            with self.subTest(bad=bad), self.assertRaisesRegex(ValueError, "retained ledger"):
                self.verify()

    def test_reserves_are_exact_per_receipt_even_if_total_is_unchanged(self):
        path = self.root / "journal/journal"
        journal = json.loads(path.read_bytes().split(b"\n", 1)[1][32:])
        _, success, failure = journal["records"]
        success["state"]["retained_bytes"] -= 4096
        failure["state"]["retained_bytes"] += 4096
        path.write_bytes(journal_bytes(journal))
        with self.assertRaisesRegex(ValueError, "retained storage reserve"):
            self.verify()

    def test_same_block_length_change_must_match_live_manifest(self):
        path = self.root / "journal/journal"
        journal = json.loads(path.read_bytes().split(b"\n", 1)[1][32:])
        state = journal["records"][2]["state"]
        envelope = json.loads(bytes(state["envelope"]))
        envelope[1][0]["length"] += 1
        state["envelope"] = encode(envelope)
        path.write_bytes(journal_bytes(journal))
        with self.assertRaisesRegex(ValueError, "retained manifest"):
            self.verify()

    def test_reserve_rounds_each_file_separately(self):
        self.assertEqual(proof["retention_reserve"]([0, 1, 4096, 4097]), 40960)

    def test_only_coverage_on_cpu4_uses_a_full_controller_cpu(self):
        for cpu, coverage, quota in [(4, False, 50000), (1, True, 50000), (4, True, 100000)]:
            self.assertEqual(proof["controller_quota"](cpu, coverage), quota)
        self.verify()
        for name, old, bad in [("launch.json", b"CPUQuota=100%", b"CPUQuota=50%"),
                               ("launch.json", b"CPUAffinity=4", b"CPUAffinity=3"),
                               ("launch.json", b"QuotaPeriodSec=100ms", b"QuotaPeriodSec=50ms"),
                               ("plan.json", b'"cpu_quota_us": 100000', b'"cpu_quota_us": 50000'),
                               ("service.json", b'"cpu_quota_us": 100000', b'"cpu_quota_us": 50000')]:
            path = self.root / name
            data = path.read_bytes()
            self.assertIn(old, data)
            path.write_bytes(data.replace(old, bad))
            with self.subTest(name=name, old=old), self.assertRaises(ValueError):
                self.verify()
            path.write_bytes(data)

    def test_strict_operator_policy(self):
        for changed in (dict(tree="other"), dict(trust="implicit"), dict(storage="auto"),
                        dict(cpu=True), dict(free_floor_bytes=0), dict(free_floor_bytes=2**64),
                        dict(service_cases="implicit"), dict(service_cases="withdraw-loss-recover-dispatch"),
                        dict(bin="arbitrary"), dict(tools={})):
            with self.subTest(changed=changed), self.assertRaises(ValueError):
                broker["validate"](self.plan | changed, "reviewed")
        with self.assertRaises(ValueError):
            broker["decode"](b'{"cpu":1,"cpu":2}')

    def test_four_producers_separate_from_both_cli_images(self):
        records = self.verify()
        self.assertEqual({k: v["pid"] for k, v in records.items()}, dict(provision=11, restart=22, producer=33, gate=44))
        self.unit["cli_sha256"] = self.plan["tools"]["WATT_BUILD_CLI_SHA256"]
        with self.assertRaisesRegex(ValueError, "approved normal CLI"):
            self.verify()

    def test_missing_extra_or_substituted_profile(self):
        with patch.dict(broker["SHARDS"], profile_schema=lambda path: "different"):
            with self.assertRaisesRegex(ValueError, "schema"):
                self.verify()
        source = self.root / "raw/57_0-33.profraw"
        for name in ("64_0-33.profraw", "57_0-66.profraw"):
            alt = source.with_name(name)
            source.rename(alt)
            with self.assertRaisesRegex(ValueError, "wrong real libtest"):
                self.verify()
            alt.rename(source)
        source.rename(self.root / "worker.profraw")
        with self.assertRaisesRegex(ValueError, "extra broker"):
            self.verify()

    def test_bad_launch_status_or_selector(self):
        for name, old, bad in (("launch-status.json", b"0", b"2"),
                               ("provision.json", b'"status": 0', b'"status": 1'),
                               ("provision.json", b"--exact", b"--ignored"),
                               ("gate-result.bin", b'"exit_code": 0', b'"exit_code": 2'),
                               ("gate-result.bin", b"module", b"modulX"),
                               ("gate-request.bin", b'"main_pid":44', b'"main_pid":55'),
                               ("provision.stdout", b"1 filtered", b"0 filtered")):
            path = self.root / name
            data = path.read_bytes()
            path.write_bytes(data.replace(old, bad))
            with self.subTest(name=name), self.assertRaises(ValueError):
                self.verify()
            path.write_bytes(data)

    def test_wrong_reap_and_changed_reopened_output(self):
        path = self.root / "restart.stdout"
        output = path.read_bytes()
        for original, bad in ((b'"exit": 0', b'"exit": 2'), (b'"reader": 22', b'"reader": 33'),
                              (b'"producer": 33', b'"producer": 11'), (b"97, 99", b"97, 98")):
            changed = output.replace(original, bad, 1)
            self.assertNotEqual(changed, output)
            path.write_bytes(changed)
            receipt = self.root / "verified.json"
            receipt.write_text(json.dumps(dict(json.loads(receipt.read_bytes()), output_sha256=sha(changed))))
            with self.assertRaises(ValueError):
                self.verify()


if __name__ == "__main__":
    unittest.main()
