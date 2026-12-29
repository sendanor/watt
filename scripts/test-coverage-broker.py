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
                         tools=tools, cpu=1, free_floor_bytes=12345)
        save(root / "approved.json", self.plan)
        pins = broker["validate"](self.plan, "reviewed")
        pins.update(BROKER_PROOF=self.unit["binary"], BROKER_PROOF_SHA256=self.unit["binary_sha256"])
        unit = proof["CGROUP"] / "watt-broker-control.service"
        floor = self.plan["free_floor_bytes"]
        free = floor + proof["DISK"]
        save(root / "request.json", dict(coverage=True, cpu=1, floor=floor, pins=pins, unit=unit.name))
        save(root / "launch.json", [pins["WATT_SYSTEMD_RUN"], "--unit=" + unit.name, "--controller",
                                     str(root), broker["digest"](root / "request.json")])
        save(root / "launch-status.json", 0)
        config = proof["configuration"](root, pins, 1, unit, floor)
        save(root / "plan.json", config)
        epoch = "ff" * 16
        config["admission"]["epoch"] = epoch
        save(root / "service.json", config)
        save(root / "controller.json", dict(unit=str(unit), invocation="1" * 32,
             values={"cpu.max": "50000 100000", "memory.max": "1073741824",
                     "memory.swap.max": "0", "pids.max": "48"}, free=free, cpu=1,
             identity=[1, 2], namespace=[7, 8], mount=9))
        budget = f"1\t2\t{epoch}\t7\t8\t9\t1\t1610612736\t67108864\t60\t3"
        save(root / "ledger-1.tsv", f"watt-admission-v3\t{budget}\t1\n".encode())
        binding = b"x" * 32
        products = str(root / "products").encode().hex()
        final = (f"watt-admission-v4\t{budget}\t4\n"
                 f"store\t{products}\t3\t4\t{binding.hex()}\t300\n").encode()
        (root / "ledger").mkdir()
        save(root / "ledger-4.tsv", final)
        save(root / "ledger/ledger", final)
        (root / "journal").mkdir()
        states = [dict(state="Terminal", status="Cancelled"),
                  dict(state="WorkerTerminal", status="Succeeded", retained_bytes=100),
                  dict(state="WorkerTerminal", status="Failed", retained_bytes=200)]
        journal = json.dumps(dict(binding=list(binding), records=[dict(state=s) for s in states])).encode()
        save(root / "journal/journal", b"WATT build journal v2\n" + hashlib.sha256(journal).digest() + journal)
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
        for name, old, bad in [("ledger-1.tsv", b"v3", b"v4"), ("ledger-4.tsv", b"300", b"301"),
                               ("ledger/ledger", b"v4", b"v3"), ("controller.json", b"50000", b"50001"),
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

    def test_strict_operator_policy(self):
        for changed in (dict(tree="other"), dict(trust="implicit"), dict(storage="auto"),
                        dict(cpu=True), dict(free_floor_bytes=0), dict(free_floor_bytes=2**64),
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
