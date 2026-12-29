"""Small inventory and coverage admission controls. No compilation required."""
from pathlib import Path
from hashlib import sha256
import runpy
import subprocess
import tempfile
import unittest

gate = runpy.run_path(str(Path(__file__).with_name("coverage-jit.py")))
guard, shared = gate["GUARD"], gate["SHARED"]


def record(path):
    return (f"SF:{path}\nFN:1,fixture\nFNDA:1,fixture\nFNF:1\nFNH:1\n"
            "DA:1,1\nLF:1\nLH:1\nend_of_record\n")


class Admission(unittest.TestCase):
    def test_inventory(self):
        stock = [shared] + [f"src/{i}.rs" for i in range(68)]
        all_files = stock + [guard]
        gate["inventory"](all_files, stock)
        for invalid in (stock[:-1], all_files, stock[:-1] + [shared], stock[:-1] + [guard]):
            with self.assertRaises(ValueError):
                gate["inventory"](all_files, invalid)

    def test_both_files_need_full_counts(self):
        paths = {guard: True, shared: True}
        for path, other in ((guard, shared), (shared, guard)):
            one, two = record(path), record(other)
            self.assertEqual(gate["report"](one + two, paths)[path], {1: 1})
            for bad in ("", two, one + one, one.replace("FNH:1", "FNH:0"),
                        one.replace("LH:1", "LH:0"), one.replace("DA:1,1", "DA:1,0"),
                        one.replace("FNDA:1,fixture", "FNDA:0,fixture"),
                        one.replace("FNDA:1,fixture\n", ""), one.replace("FN:1,fixture", "FN:1,stale"),
                        one.replace("FNF:1\n", ""), one.replace("LF:1\n", "")):
                with self.assertRaises(ValueError):
                    gate["report"](bad + two, paths)

    def test_mapped_namespace_requires_exactly_one_current_uid(self):
        uid = "1000"
        self.assertTrue(gate["mapped_uid"]([uid, "0", "1"], uid))
        self.assertTrue(gate["mapped_uid"]([uid, uid, "1"], uid))
        for bad in ([uid, uid, "2"], [uid, "1", "1"], [uid, "0", "1", "1"]):
            self.assertFalse(gate["mapped_uid"](bad, uid))

    def test_pair_requires_each_process_once(self):
        with tempfile.TemporaryDirectory() as tmp:
            stage = Path(tmp)
            for pid in range(1, 108):
                (stage / f"pair-111_0-{pid}.profraw").write_bytes(b"cli")
            with self.assertRaises(ValueError):
                gate["pair_inventory"](stage, 108)
            for name, data in (("222_0-1", b"suite"), ("222_0-108", b""),
                               ("foreign-108", b"suite")):
                bad = stage / f"pair-{name}.profraw"
                bad.write_bytes(data)
                with self.assertRaises(ValueError):
                    gate["pair_inventory"](stage, 108)
                bad.unlink()
            (stage / "pair-222_0-108.profraw").write_bytes(b"suite")
            self.assertEqual(gate["pair_inventory"](stage, 108), {"111_0": 107, "222_0": 1})
            for pid in (1, 999):
                with self.assertRaises(ValueError):
                    gate["pair_inventory"](stage, pid)
            (stage / "pair-333_0-109.profraw").write_bytes(b"extra")
            with self.assertRaises(ValueError):
                gate["pair_inventory"](stage, 108)

    def test_incomplete_or_extra_profiles_fail_before_llvm(self):
        with tempfile.TemporaryDirectory() as tmp:
            stage = Path(tmp)
            for name in ("unit-off", "unit-leftover", "unit-17"):
                (stage / f"{name}.profraw").write_bytes(b"fixture")
                with self.assertRaisesRegex(ValueError, "incomplete unit counters"):
                    gate["export"](stage, "unit", {})

    def test_joint_receipt_requires_both_scopes_and_valid_manifest(self):
        helper = Path(__file__).with_name("coverage-evidence.sh").resolve()
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            repo = root / "source"
            repo.mkdir()
            subprocess.run(["git", "init", "-q", repo], check=True)
            (repo / "fixture").write_bytes(b"tracked input")
            subprocess.run(["git", "add", "fixture"], cwd=repo, check=True)
            subprocess.run(["git", "-c", "user.name=JIT fixture", "-c", "user.email=fixture@example.invalid",
                            "commit", "-qm", "fixture"], cwd=repo, check=True)
            source_hash = sha256(b"tracked input").hexdigest()
            for label, valid, gate_exit, expected in (
                ("missing", False, 0, False),
                ("corrupt", True, 0, False),
                ("complete", True, 0, True),
                ("ordinary-failed", False, 1, True),
            ):
                with self.subTest(label=label):
                    receipt = root / label
                    receipt.mkdir()
                    for name in ("identity.txt", "source-files.nul", "watt.instrumented", "unit.instrumented",
                                 "summary.profdata", "rust.lcov", "rust.txt", "tests.log"):
                        (receipt / name).write_bytes(b"fixture")
                    (receipt / "source.sha256").write_text(f"{source_hash}  fixture\n")
                    (receipt / "ordinary.status").write_text(f"{gate_exit}\n")
                    (receipt / "jit.status").write_text("0\n" if valid else "not-run\n")
                    if valid:
                        (receipt / "jit.measured").write_text(guard + "\n")
                        stage = receipt / "jit"
                        stage.mkdir()
                        (stage / "proof").write_bytes(b"feature proof")
                        (stage / "SHA256SUMS").write_text(f"{sha256(b'feature proof').hexdigest()}  proof\n")
                        if label == "corrupt":
                            (stage / "proof").write_bytes(b"changed")
                    script = '''
                        . "$1"
                        coverage_evidence=$2
                        coverage_commit=$(git rev-parse HEAD)
                        coverage_tree=$(git rev-parse 'HEAD^{tree}')
                        jit_gate=1
                        WATT_COVERAGE_SHARDS=
                        coverage_evidence_finish "$3"
                    '''
                    result = subprocess.run(["sh", "-eu", "-c", script, "fixture", str(helper),
                                             str(receipt), str(gate_exit)], cwd=repo,
                                            stdout=subprocess.PIPE, stderr=subprocess.PIPE)
                    self.assertEqual(result.returncode == 0, expected, result.stderr.decode())
                    self.assertEqual((receipt / "COMPLETE").exists(), expected)
                    if expected:
                        self.assertEqual((receipt / "outcome.txt").read_text(), f"coverage_gate_exit={gate_exit}\n")

    def test_positive_totals_do_not_replace_actual_engine_lines(self):
        anchor = "test_jit_cache::configure"
        with self.assertRaisesRegex(ValueError, "missing src/host/cache.rs"):
            gate["anchors"]({shared: {1: 1}}, shared, anchor)
        line, = [i for i, t in enumerate(Path(shared).read_text().splitlines(), 1) if anchor in t]
        gate["anchors"]({shared: {line: 1}}, shared, anchor)


if __name__ == "__main__":
    unittest.main()
