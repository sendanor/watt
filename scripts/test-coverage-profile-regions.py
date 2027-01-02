#!/usr/bin/env python3
"""Fast independent mapping fixtures; does not compile or run WATT."""
import hashlib
import importlib.util
from pathlib import Path
import tempfile
import unittest

here = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("profile_regions", here / "coverage-profile-regions.py")
profile = importlib.util.module_from_spec(spec)
spec.loader.exec_module(profile)


class ExternalMappingTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name).resolve()
        self.rustc = "commit-hash: " + profile.RUSTC_COMMIT
        self.tracked, self.blobs = set(), {}
        self.source("src/compiler.rs", '#[cfg(test)]\n#[path = "../tests/unit/compiler.rs"]\nmod tests;')
        self.source("tests/unit/compiler.rs", "fn sample() {}")
        self.test_path = str(self.root / "src/../tests/unit/compiler.rs")
        self.main = str(self.root / "src/compiler.rs")

    def source(self, name, text):
        path = self.root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        data = (text + "\n").encode()
        path.write_bytes(data)
        if name.startswith("src/"):
            self.tracked.add(name)
        else:
            self.blobs[name] = hashlib.sha256(f"blob {len(data)}\0".encode() + data).hexdigest()

    def allowed(self, mode="ordinary", role="watt-unit"):
        return profile.external_sources(self.root, self.tracked, self.rustc, self.blobs)[mode, role]

    def function(self, *names, count=1):
        return dict(name="sample", count=count, filenames=list(names), regions=[[1, 1, 1, 5, count, 0, 0, 0]])

    def parse(self, *functions, role="watt-unit"):
        doc = {"type": "llvm.coverage.json.export", "version": "3.0.1",
               "data": [{"functions": list(functions)}]}
        return profile.parse_json(self.root, self.tracked, doc, self.allowed(role=role))

    def test_external_hits_cannot_cover_an_identically_shaped_src_function(self):
        functions, regions = self.parse(self.function(profile.NATIVE_TLS), self.function(self.test_path),
                                        self.function(self.main, count=0))
        key = ("src/compiler.rs", 1, 1, 1, 5)
        self.assertEqual(functions, {(key,): False})
        self.assertEqual(regions, {key: False})
        self.assertEqual(self.parse(self.function(self.main)), ({(key,): True}, {key: True}))
        # File summaries remain restricted to Rust sources.
        with self.assertRaises(ValueError):
            profile.source_path(self.root, self.test_path, self.tracked)

    def test_mixed_and_aliased_filename_tables_fail_even_with_only_one_used_id(self):
        for names in ((self.main, self.test_path), (self.test_path, self.main),
                      (profile.NATIVE_TLS, self.main), (self.test_path, profile.NATIVE_TLS),
                      (self.test_path, self.test_path), (self.main, self.main)):
            with self.subTest(names=names), self.assertRaises(ValueError):
                self.parse(self.function(*names))

    def test_virtual_source_must_match_the_compiler_and_full_path(self):
        for bad in (profile.NATIVE_TLS.replace(profile.RUSTC_COMMIT, "f" * 40),
                    profile.NATIVE_TLS.replace("native/", "native/./"), profile.NATIVE_TLS + ".extra"):
            with self.assertRaises((ValueError, OSError)):
                self.parse(self.function(bad))
        self.rustc = "commit-hash: " + "1" * 40
        with self.assertRaisesRegex(ValueError, "rustc"):
            self.allowed()

    def test_external_mapping_is_still_validated(self):
        for index, value in ((0, 0), (4, -1), (5, 1), (6, 1), (7, 4), (7, 3)):
            item = self.function(self.test_path)
            item["regions"][0][index] = value
            with self.subTest(index=index), self.assertRaises(ValueError):
                self.parse(item)

    def test_not_a_blanket_test_directory_or_role_exception(self):
        self.source("tests/unit/unrelated.rs", "fn another() {}")
        for path in (str(Path(self.test_path).resolve()), str(self.root / "src/../tests/unit/unrelated.rs")):
            with self.assertRaises(ValueError):
                self.parse(self.function(path))
        with self.assertRaises(ValueError):
            self.parse(self.function(self.test_path), role="watt-cli")
        self.source("src/compiler.rs", '#[cfg(test)]\n#[path = "../tests/unit/compiler.rs"]\nmod other;')
        with self.assertRaises(ValueError):
            self.parse(self.function(self.test_path))

    def test_git_membership_content_and_real_path(self):
        path = Path(self.test_path)
        path.write_text("changed")
        with self.assertRaisesRegex(ValueError, "changed Git"):
            self.allowed()
        path.unlink()
        path.symlink_to(self.main)
        with self.assertRaisesRegex(ValueError, "untracked test"):
            self.allowed()
        self.blobs.clear()
        with self.assertRaises(ValueError):
            self.allowed()

    def test_nested_broker_fixture_and_shared_include_have_exact_owners(self):
        self.source("src/build_jobs/server.rs", '#[cfg(test)]\n'
                    '#[path = "../../tests/build-service/containment/broker_fixture.rs"]\npub mod broker_fixture;')
        self.source("tests/build-service/containment/broker_fixture.rs",
                    '#[path = "service_cases.rs"]\nmod service_cases;')
        self.source("tests/build-service/containment/service_cases.rs", "fn body() {}")
        fixture = str(self.root / "src/build_jobs/../../tests/build-service/containment/service_cases.rs")
        self.assertIn(fixture, self.allowed())
        self.source("src/host/cache.rs", '#[cfg(test)]\n#[path = "../../tests/unit/cache.rs"]\nmod tests;')
        self.source("src/measure/profile/reports.rs",
                    '#[cfg(test)]\n#[path = "../../../tests/unit/profile_reports.rs"]\nmod tests;')
        for owner in ("cache", "profile_reports"):
            self.source(f"tests/unit/{owner}.rs", 'include!("engine_profile.rs");')
        self.source("tests/unit/engine_profile.rs", "fn helper() {}")
        first = str(self.root / "src/host/../../tests/unit/engine_profile.rs")
        second = str(self.root / "src/measure/profile/../../../tests/unit/engine_profile.rs")
        self.assertEqual(self.parse(self.function(first), self.function(second)), ({}, {}))
        with self.assertRaises(ValueError):
            self.parse(self.function(first, second))
        self.source("tests/unit/cache.rs", "fn changed() {}")
        self.assertNotIn(first, self.allowed())
        self.assertIn(second, self.allowed())

    def test_thread_helper_requires_the_matching_feature_role_and_complete_chain(self):
        self.source("src/thread_pair/main.rs",
                    '#[cfg(all(target_os = "linux", watt_coverage))]\n'
                    '#[path = "../../tests/common/coverage_process.rs"]\nmod coverage_process;\n'
                    '#[cfg(all(test, target_os = "linux"))]\n#[path = "../../tests/unit/thread_pair.rs"]\nmod tests;')
        self.source("tests/common/coverage_process.rs", "fn process() {}")
        self.source("tests/unit/thread_pair.rs", "fn check() {}")
        helper = str(self.root / "src/thread_pair/../../tests/common/coverage_process.rs")
        pair_test = str(self.root / "src/thread_pair/../../tests/unit/thread_pair.rs")
        self.assertIn(helper, self.allowed("threads", "watt-thread-pair"))
        self.assertNotIn(helper, self.allowed("threads"))
        self.source("src/main.rs", '#[cfg(all(feature = "native-threads", test, target_os = "linux"))]\n'
                    '#[path = "thread_pair/main.rs"]\nmod thread_pair;')
        self.assertTrue({helper, pair_test} <= self.allowed("threads"))
        self.assertNotIn(helper, self.allowed())
        self.assertNotIn(pair_test, self.allowed("threads", "watt-thread-pair"))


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

    def test_proof_unit_must_be_measured_in_every_mode(self):
        module = "src/proof/tests.rs"
        sources = self.sources | {module}
        scopes = {mode: self.maps(scope["files"] | {module}) for mode, scope in self.scopes().items()}
        profile.compare(scopes, sources)
        for mode, scope in scopes.items():
            missing = self.maps(scope["files"] - {module})
            with self.subTest(mode=mode), self.assertRaisesRegex(ValueError, f"{mode} source inventory"):
                profile.compare({**scopes, mode: missing}, sources)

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
