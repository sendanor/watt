"""Small synthetic Rust adapter receipts. No Cargo, command host or worker launch."""
from pathlib import Path
import copy
import hashlib
import runpy
import tempfile
import unittest
from unittest.mock import patch

leaf = runpy.run_path(str(Path(__file__).with_name("coverage-rust-leaf.py")))
encode, pin = leaf["encode"], leaf["pin"]


class RustLeaf(unittest.TestCase):
    def setUp(self):
        session = tempfile.TemporaryDirectory()
        self.addCleanup(session.cleanup)
        self.root = Path(session.name).resolve()
        names = sorted([leaf["OWNER"], *leaf["NAMES"], "other"])
        self.inventory = "2a" * 32
        self.unit = dict(binary_sha256="ab" * 32, cli_sha256="cd" * 32, names=names,
                         groups=[dict(names=names, leader_pid=54)], discovery=dict(schema_sha256="schema"))
        entry = "rust-llvm:rust-only@1"
        snapshot = [entry, "watt", names, "rust", self.unit["binary_sha256"], self.inventory,
                    [0xcd] * 32, pin(b"watt-rust-libtest-pretty-leaf-llvm-v1"), leaf["NAMES"]]
        submission = dict(version=1, project="rust", generation=1, recipe="Test", entry=entry,
                          job="54-123-0", compiler_sha256=self.unit["cli_sha256"],
                          snapshot=hashlib.sha256(b"watt-rust-feature-snapshot-v1\0" + encode(snapshot)).hexdigest())
        identity = [[1] * 32, 7, 42, submission]
        (self.root / "identity.json").write_bytes(encode(identity))
        job, slots = leaf["plan"](self.unit, self.inventory, identity)
        records = []
        for i, slot in enumerate(slots):
            raw = leaf["SHARDS"]["RAW_MAGIC"] + bytes([i]) * 64
            path = self.root / ("raw-" + bytes(slot["id"]).hex() + ".profraw")
            path.write_bytes(raw)
            path.chmod(0o600)
            records.append(dict(job=job, producer=slot["id"], process=slot["process"], object=job["build"],
                                role=slot["role"], format="LlvmRaw",
                                completion={"Exited": dict(code=0, reaped=True, output_closed=True)},
                                file=dict(device=7, inode=77 + i), length=len(raw), sha256=pin(raw),
                                results=[dict(case=case, outcome="Passed") for case in slot["cases"]]))
        self.manifest = dict(version=1, expected_sha256=pin(b"watt-coverage-plan-v1\0" + encode([job, slots, 1 << 29])),
                             job=job, producers=records, profile_bytes=144)

    def verify(self, manifest=None, schema="schema"):
        path = self.root / "manifest.json"
        path.write_bytes(encode(self.manifest if manifest is None else manifest))
        path.chmod(0o600)
        with patch.dict(leaf["SHARDS"], profile_schema=lambda raw: schema):
            return leaf["verify"](self.root, self.unit, self.inventory)

    def test_exact_roles_and_independent_schema(self):
        self.assertEqual(len(self.verify()), 4)
        with self.assertRaisesRegex(ValueError, "schema"):
            self.verify(schema="other unit")
        self.unit["cli_sha256"] = "ee" * 32
        with self.assertRaisesRegex(ValueError, "submission"):
            self.verify()

    def test_isolated_owner_cannot_supply_a_joint_group(self):
        self.verify()
        unit = copy.deepcopy(self.unit)
        unit["groups"][0]["names"] = [leaf["OWNER"]]
        with patch.dict(leaf["SHARDS"], profile_schema=lambda raw: "schema"):
            with self.assertRaisesRegex(ValueError, "admission"):
                leaf["verify"](self.root, unit, self.inventory)
            leaf["verify"](self.root, unit, self.inventory, isolated=True)

    def test_incomplete_duplicated_or_changed_profiles(self):
        raw = next(self.root.glob("*.profraw"))
        raw.rename(self.root / "other.profraw")
        with self.assertRaisesRegex(ValueError, "missing"):
            self.verify()
        raw.write_bytes((self.root / "other.profraw").read_bytes())
        with self.assertRaisesRegex(ValueError, "manifest"):
            self.verify()
        (self.root / "other.profraw").unlink()
        raw.write_bytes(b"x" * raw.stat().st_size)
        with self.assertRaisesRegex(ValueError, "manifest"):
            self.verify()

    def test_wrong_role_exit_or_case_never_counts(self):
        for mutate in (lambda p: p[0].update(role=p[1]["role"]),
                       lambda p: p[1].update(producer=p[0]["producer"]),
                       lambda p: p[0]["completion"]["Exited"].update(code=1),
                       lambda p: p[1]["completion"]["Exited"].update(output_closed=False),
                       lambda p: p[0].update(file=p[1]["file"]),
                       lambda p: next(r for r in p if r["results"])["results"].pop()):
            manifest = copy.deepcopy(self.manifest)
            mutate(manifest["producers"])
            with self.assertRaises(ValueError):
                self.verify(manifest)


if __name__ == "__main__":
    unittest.main()
