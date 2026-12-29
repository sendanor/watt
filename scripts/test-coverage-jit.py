"""Small inventory and coverage admission controls. No compilation required."""
from pathlib import Path
import runpy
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

    def test_positive_totals_do_not_replace_actual_engine_lines(self):
        anchor = "test_jit_cache::configure"
        with self.assertRaisesRegex(ValueError, "missing src/host/cache.rs"):
            gate["anchors"]({shared: {1: 1}}, shared, anchor)
        line, = [i for i, t in enumerate(Path(shared).read_text().splitlines(), 1) if anchor in t]
        gate["anchors"]({shared: {line: 1}}, shared, anchor)


if __name__ == "__main__":
    unittest.main()
