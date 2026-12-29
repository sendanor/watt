#!/usr/bin/env python3
"""Fast independent exact-scope/producer controls; no WATT build or suite."""
import copy
import importlib.util
from pathlib import Path
import re
import tempfile
import unittest

here = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("extra", here / "coverage-extra.py")
extra = importlib.util.module_from_spec(spec)
spec.loader.exec_module(extra)


class Tests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name).resolve()

    def plan(self):
        return {"commit": "commit", "tree": "tree", "modes": {
            mode: {kind: {"all": sorted(names), "run": sorted(names)}
                   for kind, names in cases.items()}
            for mode, cases in extra.CASES.items()}}

    def test_exact_case_inventory(self):
        plan = self.plan()
        self.assertEqual(extra.validated_plan(plan, plan), plan["modes"])
        for bad in ("missing", "filtered", "duplicate"):
            altered = self.plan()
            entry = altered["modes"]["threads"]["integration"]
            if bad == "missing":
                entry["all"].pop()
                entry["run"].pop()
            elif bad == "filtered":
                entry["all"].append("new")
                entry["all"].sort()
            else:
                entry["run"].append(entry["run"][-1])
            with self.assertRaises(ValueError):
                extra.validated_plan(altered, plan)

    def test_exact_unfiltered_linux_targets_match_source_and_deny_substitutions(self):
        for mode, (_, _, _, target) in extra.TARGETS.items():
            source = (here.parent / target).read_text()
            rows = re.findall(r'^(?:#\[cfg\((.+)\)\]\n)?#\[test\]\nfn (\w+)\(', source, re.MULTILINE)
            cases = [name for guard, name in rows if not guard or guard == 'target_os = "linux"']
            self.assertEqual(sorted(cases), sorted(extra.CASES[mode]["integration"]))
            for case in [*cases, "unreviewed"]:
                plan = self.plan()
                selected = sorted(set(cases) ^ {case})
                plan["modes"][mode]["integration"] = {"all": selected, "run": selected}
                with self.assertRaises(ValueError):
                    extra.validated_plan(plan, plan)

    def test_required_unit_selectors_exist_before_discovery(self):
        files = {
            "host::cache::tests": "tests/unit/cache.rs",
            "measure::profile::reports::tests": "tests/unit/profile_reports.rs",
            "native_operator::tests": "src/native_operator.rs",
            "host::exception_native_host_tests": "tests/unit/exception_native_host.rs",
        }
        for mode, cases in extra.CASES.items():
            for case in cases["unit"]:
                prefix, name = case.rsplit("::", 1)
                source = (here.parent / files[prefix]).read_text()
                self.assertRegex(source, rf"(?m)^ *#\[test\]\n *fn {name}\(")
                plan = self.plan()
                plan["modes"][mode]["unit"]["run"].remove(case)
                with self.assertRaisesRegex(ValueError, "missing required case"):
                    extra.validated_plan(plan, plan)

    def test_actual_process_path_and_terminal_status(self):
        path = self.root / "binary"
        (self.root / "trace.100").write_text(
            f'execve("{path}", ["{path}", "--worker"], 0x0) = 0\n'
            '+++ killed by SIGKILL +++\n')
        (self.root / "trace.101").write_text(
            f'execve("{path}", ["{path}"], 0x0) = 0\n'
            '+++ exited with 0 +++\n')
        (self.root / "trace.102").write_text(
            'execve("/other", ["/other"], 0x0) = 0\n+++ exited with 0 +++\n')
        evidence = extra.trace_processes(self.root, {"watt-thread-pair": path})
        self.assertEqual(set(evidence), {100, 101})
        self.assertTrue(evidence[100]["worker"])
        self.assertEqual(evidence[100]["exit"], "killed by SIGKILL")
        self.assertEqual(evidence[101]["exit"], "exited with 0")

    def test_thread_profile_writer_cannot_be_substituted(self):
        raw = self.root / "1_0-100.profraw"
        (self.root / "trace.100").write_text(
            "clone(child_stack=0, flags=CLONE_VM|CLONE_THREAD) = 101\n")
        (self.root / "trace.101").write_text(
            f'openat(AT_FDCWD, "{raw}", O_RDWR|O_CREAT, 0600) = 4\n')
        self.assertEqual(extra.traced_profile_writers(self.root), {str(raw): {100}})
        (self.root / "trace.201").write_text(
            f'openat(AT_FDCWD, "{raw}", O_RDONLY) = 5\n')
        self.assertEqual(extra.traced_profile_writers(self.root), {str(raw): {100}})
        (self.root / "trace.200").write_text(
            f'openat(AT_FDCWD, "{raw}", O_RDWR|O_CREAT, 0600) = 7\n')
        self.assertEqual(extra.traced_profile_writers(self.root), {str(raw): {100, 200}})

    def test_missing_normal_exit_or_wrong_writer_fail_closed(self):
        raw = self.root / "1_0-100.profraw"
        raw.write_bytes(b"synthetic")
        record = {"id": raw.name, "module": "1_0", "pid": 100, "sha256": "fixture"}
        refs = {"watt-thread-pair": {"module": "1_0", "schema": "test"}}
        processes = {100: {"role": "watt-thread-pair", "exit": "exited with 0", "worker": False},
                     101: {"role": "watt-thread-pair", "exit": "killed by SIGKILL", "worker": True}}
        previous = extra.SHARDS.copy()
        try:
            extra.SHARDS["profile_record"] = lambda path: record
            extra.SHARDS["profile_schema"] = lambda path: "test"
            (self.root / "trace.100").write_text(
                f'openat(AT_FDCWD, "{raw}", O_RDWR|O_CREAT, 0600) = 4\n')
            self.assertEqual(extra.bind_raw(self.root, processes, refs, True),
                             {"watt-thread-pair": [record]})
            normal = copy.deepcopy(processes)
            normal[101]["exit"] = "exited with 0"
            with self.assertRaisesRegex(ValueError, "no raw profile"):
                extra.bind_raw(self.root, normal, refs, True)
            with self.assertRaisesRegex(ValueError, "no raw profile"):
                extra.bind_raw(self.root, processes, refs, False)
            (self.root / "trace.102").write_text(
                f'openat(AT_FDCWD, "{raw}", O_RDWR|O_CREAT, 0600) = 4\n')
            with self.assertRaisesRegex(ValueError, "profile writer"):
                extra.bind_raw(self.root, processes, refs, True)
        finally:
            extra.SHARDS.clear()
            extra.SHARDS.update(previous)

    def test_second_raw_schema_is_verified(self):
        refs = {"watt-thread-pair": {"module": "1_0", "schema": "good"}}
        records = {}
        processes = {}
        previous = extra.SHARDS.copy()
        try:
            for pid in (100, 101):
                path = self.root / f"1_0-{pid}.profraw"
                path.write_bytes(b"synthetic")
                records[path.name] = {"id": path.name, "module": "1_0", "pid": pid, "sha256": str(pid)}
                processes[pid] = {"role": "watt-thread-pair", "exit": "exited with 0", "worker": False}
                (self.root / f"trace.{pid}").write_text(
                    f'openat(AT_FDCWD, "{path}", O_RDWR|O_CREAT, 0600) = 4\n')
            extra.SHARDS["profile_record"] = lambda path: records[path.name]
            extra.SHARDS["profile_schema"] = lambda path: "good" if path.name.endswith("100.profraw") else "bad"
            with self.assertRaisesRegex(ValueError, "raw layout differs"):
                extra.bind_raw(self.root, processes, refs, False)
        finally:
            extra.SHARDS.clear()
            extra.SHARDS.update(previous)

    def test_cargo_artifact_role_path_feature_and_freshness(self):
        root, target = self.root, self.root / "target"
        debug = target / "debug"
        (debug / "deps").mkdir(parents=True)
        mode = "operator"
        events = []
        roles = [("watt", ["bin"], False, "src/main.rs", debug / "watt"),
                 ("watt", ["bin"], True, "src/main.rs", debug / "deps/watt-unit"),
                 ("watt-native-profile", ["bin"], False, "src/native_profile_main.rs", debug / "watt-native-profile"),
                 ("native-operator-profile", ["test"], True, "tests/native_operator_profile.rs", debug / "deps/suite")]
        for name, kind, is_test, source, path in roles:
            source_path = root / source
            source_path.parent.mkdir(parents=True, exist_ok=True)
            source_path.touch()
            path.write_bytes(b"dummy")
            events.append({"reason": "compiler-artifact", "fresh": False,
                           "target": {"name": name, "kind": kind, "src_path": str(source_path)},
                           "profile": {"test": is_test, "debug_assertions": True},
                           "features": ["native-operator-profiles"], "executable": str(path)})
        suite = debug / "deps/suite"
        suite.write_bytes(str(debug / "watt").encode() + b"\0" + str(debug / "watt-native-profile").encode())
        suite.with_suffix(".d").write_text(
            f"# env-dep:CARGO_BIN_EXE_watt={debug / 'watt'}\n"
            f"# env-dep:CARGO_BIN_EXE_watt-native-profile={debug / 'watt-native-profile'}\n")
        events.append({"reason": "build-finished", "success": True})
        objects = extra.cargo_artifacts(events, mode, target, root)
        self.assertEqual(set(objects), {"watt-cli", "watt-unit", "watt-native-profile", "integration"})
        for key, value in (("fresh", True), ("features", ["test-jit-cache"])):
            altered = copy.deepcopy(events)
            altered[0][key] = value
            with self.assertRaises(ValueError):
                extra.cargo_artifacts(altered, mode, target, root)
        suite.with_suffix(".d").write_text("wrong\n")
        with self.assertRaisesRegex(ValueError, "depfile"):
            extra.cargo_artifacts(events, mode, target, root)


if __name__ == "__main__":
    unittest.main()
