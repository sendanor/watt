#!/usr/bin/env python3
"""Fast independent mapping fixtures; does not compile or run WATT."""
import importlib.util
from pathlib import Path
import tempfile
import unittest

here = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("profile_regions", here / "coverage-profile-regions.py")
profile = importlib.util.module_from_spec(spec)
spec.loader.exec_module(profile)


class MappingTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name).resolve()
        self.a = "src/main.rs"
        self.jit = "src/host/test_jit_cache.rs"
        self.op = "src/native_operator.rs"
        self.thread = set(profile.SPECIAL["threads"])
        self.sources = {self.a, self.jit, self.op, profile.INCLUDE} | self.thread
        for source in self.sources:
            path = self.root / source
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text("test\n" * 10)

    def maps(self, sources, extra=(), absent=()):
        code = {(name, 1, 1, 2, 1) for name in sources} | set(extra)
        return {"files": set(sources),
                "lines": {(r[0], r[1]): r not in absent for r in code},
                "regions": {r: r not in absent for r in code},
                "functions": {(r,): r not in absent for r in code}}

    def scopes(self, extra=(), absent=()):
        return {"ordinary": self.maps({self.a}),
                "jit": self.maps({self.a, self.jit}),
                "operator": self.maps({self.a, self.op}, extra, absent),
                "threads": self.maps({self.a} | self.thread)}

    def test_feature_only_shared_region_must_receive_own_hit(self):
        new = (self.a, 1, 3, 1, 4)
        scopes = self.scopes([new], [new])
        # Ordinary execution covered the physical line; it cannot cover
        # the distinct feature-only region or function.
        scopes["operator"]["lines"][(self.a, 1)] = True
        review, missed = profile.compare(scopes, self.sources)
        self.assertIn(new, review["operator"]["regions"])
        self.assertIn(new, missed["operator"]["regions"])
        self.assertIn((new,), missed["operator"]["functions"])
        self.assertNotIn((self.a, 1), missed["operator"]["lines"])

    def test_same_new_region_in_jit_cannot_cover_operator(self):
        new = (self.a, 3, 1, 4, 1)
        scopes = self.scopes([new], [new])
        scopes["jit"] = self.maps({self.a, self.jit}, [new])
        _, missed = profile.compare(scopes, self.sources)
        self.assertEqual(missed["jit"]["regions"], [])
        self.assertEqual(missed["operator"]["regions"], [new])

    def test_each_scope_has_exact_source_inventory(self):
        scopes = self.scopes()
        scopes["operator"]["files"].add(profile.INCLUDE)
        with self.assertRaisesRegex(ValueError, "source inventory"):
            profile.compare(scopes, self.sources)
        scopes = self.scopes()
        scopes["ordinary"]["files"].remove(self.a)
        with self.assertRaisesRegex(ValueError, "ordinary source inventory"):
            profile.compare(scopes, self.sources)

    def test_include_only_is_not_a_blanket_file_exemption(self):
        scopes = self.scopes()
        scopes["operator"].update(self.maps({self.a}))
        with self.assertRaisesRegex(ValueError, "source inventory"):
            profile.compare(scopes, self.sources)

    def test_positive_mapping(self):
        review, missed = profile.compare(self.scopes(), self.sources)
        self.assertEqual(review["jit"]["lines"], [(self.jit, 1)])
        self.assertEqual(review["operator"]["lines"], [(self.op, 1)])
        self.assertEqual(review["threads"]["lines"], sorted((name, 1) for name in self.thread))
        self.assertFalse(any(items for mode in missed.values() for items in mode.values()))

    def test_thread_child_scope_cannot_be_substituted_by_operator(self):
        new = (self.a, 4, 1, 5, 1)
        scopes = self.scopes([new])
        scopes["threads"] = self.maps({self.a} | self.thread, [new], [new])
        _, missed = profile.compare(scopes, self.sources)
        self.assertEqual(missed["operator"]["regions"], [])
        self.assertEqual(missed["threads"]["regions"], [new])

    def test_future_test_only_source_belongs_to_ordinary(self):
        extra = "src/host/gc_profile.rs"
        sources = self.sources | {extra}
        scopes = self.scopes()
        with self.assertRaisesRegex(ValueError, "ordinary source inventory"):
            profile.compare(scopes, sources)
        for mode, scope in scopes.items():
            scope["files"].add(extra)
            region = (extra, 1, 1, 2, 1)
            scope["lines"][(extra, 1)] = True
            scope["regions"][region] = True
            scope["functions"][(region,)] = True
        _, missed = profile.compare(scopes, sources)
        self.assertFalse(any(items for mode in missed.values() for items in mode.values()))

    def test_ordinary_missing_hit_fails(self):
        scopes = self.scopes()
        scopes["ordinary"]["lines"][(self.a, 1)] = False
        with self.assertRaisesRegex(ValueError, "ordinary mapped source"):
            profile.compare(scopes, self.sources)

    def test_lcov_duplicate_or_wrong_totals_fails(self):
        text = f"SF:{self.root / self.a}\nFN:1,foo\nFNDA:1,foo\nFNF:1\nFNH:1\nDA:1,2\nLF:1\nLH:1\nend_of_record\n"
        self.assertEqual(profile.parse_lcov(self.root, self.sources, text)[1], {(self.a, 1): True})
        for bad in (text.replace("LH:1", "LH:0"), text + text,
                    text.replace("DA:1,2", "DA:1,2\nDA:1,2"), text[:-1]):
            with self.assertRaises(ValueError):
                profile.parse_lcov(self.root, self.sources, bad)

    def test_lcov_summary_may_include_non_da_lines(self):
        text = f"SF:{self.root / self.a}\nFNF:1\nFNH:1\nDA:1,1\nLF:2\nLH:2\nend_of_record\n"
        files, lines, totals = profile.parse_lcov(self.root, self.sources, text)
        doc = {"data": [{"files": [{"filename": str(self.root / self.a),
            "summary": {"lines": {"count": 2, "covered": 2},
                        "functions": {"count": 1, "covered": 1}},
            "segments": [[1, 1, 1, True, True, False], [3, 1, 0, False, False, False]]}]}]}
        profile.verify_line_evidence(self.root, self.sources, doc, files, lines, totals)
        bad = dict(lines)
        bad[(self.a, 1)] = False
        with self.assertRaisesRegex(ValueError, "DA line differs"):
            profile.verify_line_evidence(self.root, self.sources, doc, files, bad, totals)
        doc["data"][0]["files"][0]["summary"]["lines"]["count"] = 1
        with self.assertRaisesRegex(ValueError, "summary differs"):
            profile.verify_line_evidence(self.root, self.sources, doc, files, lines, totals)

    def test_json_exact_lexical_shape_not_symbol_name(self):
        def function(name, count, end):
            return {"name": name, "count": count, "filenames": [str(self.root / self.a)],
                    "regions": [[1, 1, end, 1, count, 0, 0, 0]]}
        document = {"type": "llvm.coverage.json.export", "version": "3.0.1",
                    "data": [{"functions": [function("watt::foo", 0, 2),
                                           function("companion::foo", 1, 2),
                                           function("watt::different", 0, 3)]}]}
        functions, regions = profile.parse_json(self.root, self.sources, document)
        self.assertEqual(len(functions), 2)
        self.assertTrue(regions[(self.a, 1, 1, 2, 1)])
        self.assertFalse(regions[(self.a, 1, 1, 3, 1)])


if __name__ == "__main__":
    unittest.main()
