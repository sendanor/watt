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
        save(root / "request.json", dict(coverage=True, cpu=1, floor=12345, pins=pins))
        save(root / "launch.json", ["run", broker["digest"](root / "request.json")])
        save(root / "launch-status.json", 0)
        save(root / "service.json", {})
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
        save(root / "verified.json", dict(output_sha256=broker["digest"](root / "restart.stdout")))
        save(root / "controller.json", dict(unit=str(root), invocation="1" * 32))
        request = proof["gate_request"](root, "1" * 32, 44, root, root, pins["WATT_BUILD_CLI_SHA256"])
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
            (self.root / "verified.json").write_text(json.dumps(dict(output_sha256=sha(changed))))
            with self.assertRaises(ValueError):
                self.verify()


if __name__ == "__main__":
    unittest.main()
