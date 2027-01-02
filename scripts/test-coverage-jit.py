"""Small inventory and coverage admission controls. No compilation required."""
from pathlib import Path
from hashlib import sha256
import fcntl
import os
import runpy
import shutil
import subprocess
import sys
import tempfile
import unittest

gate = runpy.run_path(str(Path(__file__).with_name("coverage-jit.py")))
guard, shared = gate["GUARD"], gate["SHARED"]


def record(path):
    return (f"SF:{path}\nFN:1,fixture\nFNDA:1,fixture\nFNF:1\nFNH:1\n"
            "DA:1,1\nLF:1\nLH:1\nend_of_record\n")


class Admission(unittest.TestCase):
    def test_inventory(self):
        all_files = sorted(str(path) for path in Path("src").rglob("*.rs") if path.is_file())
        stock = sorted(gate["ordinary_paths"](all_files))
        self.assertEqual(len(gate["JOB_SOURCES"]), 19)
        gate["inventory"](all_files, stock)
        for invalid in (stock[:-1], all_files, stock[:-1] + [shared], stock[:-1] + [guard]):
            with self.assertRaises(ValueError):
                gate["inventory"](all_files, invalid)
        with self.assertRaises(ValueError):
            gate["inventory"](stock, stock)
        # Replacing a source in both the checkout and the measured paths
        # must fail even though the counts and ordinary/guard split agree.
        for path in all_files:
            with self.subTest(path=path), self.assertRaises(ValueError):
                changed = ["src/unexpected.rs" if p == path else p for p in all_files]
                gate["inventory"](changed, sorted(gate["ordinary_paths"](changed)))

    def test_interleave_is_required_in_every_coverage_scope(self):
        regions = runpy.run_path(str(Path(__file__).with_name("coverage-profile-regions.py")))
        root = Path.cwd()
        paths = {str(path) for path in Path("src").rglob("*.rs") if path.is_file()}
        module = "src/compiler/interleave.rs"
        self.assertEqual(len(paths), 107)
        self.assertIn(module, gate["ordinary_paths"](paths))
        scopes = regions["scope_inventory"](root, paths)
        self.assertEqual({name: len(scope["mapped_sources"]) for name, scope in scopes.items()},
                         {"ordinary": 102, "jit": 103, "operator": 103, "threads": 104})
        for scope in scopes.values():
            self.assertIn(module, scope["mapped_sources"])
            self.assertIn("src/proof/tests.rs", scope["mapped_sources"])
        replaced = (paths - {module}) | {"src/compiler/unreviewed.rs"}
        with self.assertRaisesRegex(ValueError, "review changed production inventory"):
            regions["scope_inventory"](root, replaced)

    def test_durable_inventory_is_indivisible_and_unit_sources_stay_measured(self):
        regions = runpy.run_path(str(Path(__file__).with_name("coverage-profile-regions.py")))
        production = gate["DURABLE_PRODUCTION"]
        units = gate["DURABLE_UNITS"]
        self.assertFalse(production & units)
        extra = production | units
        paths = {str(path) for path in Path("src").rglob("*.rs")} | extra
        ordinary = gate["ordinary_paths"](paths)
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "src/build_jobs").mkdir(parents=True)
            (root / "src/build_jobs.rs").write_text("mod durable_queue;\n")
            for name in units:
                module = Path(name).parent
                (root / module.with_suffix(".rs")).write_text(
                    f'#[cfg(test)]\n#[path = "{module.name}/tests.rs"]\nmod tests;\n')
            for name in ["Cargo.toml", "src/proof.rs", *(value[0] for value in regions["EXPECTED_TARGETS"].values())]:
                target = root / name
                target.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(name, target)
            scopes = regions["scope_inventory"](root, paths)
            self.assertEqual(set(scopes["ordinary"]["mapped_sources"]), ordinary)
            for scope in scopes.values():
                self.assertTrue(extra <= set(scope["mapped_sources"]))
            for missing in [extra] + [{name} for name in sorted(extra)]:
                with self.assertRaisesRegex(ValueError, "incomplete durable"):
                    regions["scope_inventory"](root, paths - missing)
                with self.assertRaisesRegex(ValueError, "ordinary mapped"):
                    gate["inventory"](paths, ordinary - missing, root)
            (root / "src/build_jobs/journal.rs").write_text("mod tests;\n")
            with self.assertRaisesRegex(ValueError, "unit-only declaration"):
                regions["scope_inventory"](root, paths)

    def test_proof_unit_requires_its_exact_path_and_test_declaration(self):
        module = "src/proof/tests.rs"
        paths = {str(path) for path in Path("src").rglob("*.rs")}
        stock = gate["ordinary_paths"](paths)
        for replacement in (set(), {"src/proof/renamed.rs"}):
            changed = paths - {module} | replacement
            with self.assertRaisesRegex(ValueError, "review changed production inventory"):
                gate["inventory"](changed, gate["ordinary_paths"](changed))
        with self.assertRaisesRegex(ValueError, "ordinary mapped"):
            gate["inventory"](paths, stock - {module})
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for name in gate["DURABLE_UNITS"]:
                owner = Path(name).parent.with_suffix(".rs")
                (root / owner).parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(owner, root / owner)
            declaration = "#[cfg(test)]\nmod tests;"
            original = Path("src/proof.rs").read_text()
            section = "mod search;\n" + declaration
            commented = original.replace(section, "/*\n" + section + "\n*/\nmod search;")
            variants = ("", "mod tests;", "#[cfg(not(test))]\nmod tests;",
                        '#[path = "other.rs"]\n' + declaration, declaration + "\n" + declaration)
            for changed in [commented, *(original.replace(declaration, v) for v in variants)]:
                (root / "src/proof.rs").write_text(changed)
                with self.subTest(changed=changed), self.assertRaisesRegex(ValueError, "unit-only declaration"):
                    gate["inventory"](paths, stock, root)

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

    def test_feature_expectation_rejects_missing_guard_before_coverage(self):
        helper = Path(__file__).with_name("coverage-evidence.sh").resolve()
        for label, feature, module, source, tracked, expected in (
            ("baseline", False, False, False, False, 0),
            ("complete", True, True, True, False, 1),
            ("missing-guard", True, True, False, False, 2),
            ("manifest-only", True, False, False, False, 2),
            ("module-only", False, True, False, False, 2),
            ("orphan-guard", False, False, True, False, 2),
            ("tracked-deleted", False, False, False, True, 2),
        ):
            with self.subTest(label=label), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                host = root / "src/host"
                host.mkdir(parents=True)
                (root / "Cargo.toml").write_text('[features]\n' + ('test-jit-cache = ["wasmtime/cache"]\n' if feature else ''))
                (host / "cache.rs").write_text('mod test_jit_cache;\n' if module else '// ordinary\n')
                path = host / "test_jit_cache.rs"
                if source or tracked:
                    path.write_text('// guard\n')
                if tracked:
                    subprocess.run(["git", "init", "-q", root], check=True)
                    subprocess.run(["git", "add", "src/host/test_jit_cache.rs"], cwd=root, check=True)
                    path.unlink()
                result = subprocess.run(["sh", "-eu", "-c", '. "$1"; coverage_jit_mode',
                                         "fixture", str(helper)], cwd=root, capture_output=True, text=True)
                if expected == 2:
                    self.assertEqual(result.returncode, 2, result.stdout)
                    self.assertIn("Incomplete private JIT coverage scope", result.stderr)
                    if label == "missing-guard":
                        # Exercise the actual launcher, not merely its helper.
                        scripts = root / "scripts"
                        scripts.mkdir()
                        shutil.copyfile(helper, scripts / helper.name)
                        shutil.copyfile(helper.with_name("coverage.sh"), scripts / "coverage.sh")
                        tools = root / "tools"
                        tools.mkdir()
                        compiler = tools / "rustc"
                        compiler.write_text('#!/bin/sh\ntouch "$PROBE"\nexit 99\n')
                        compiler.chmod(0o700)
                        probe = root / "compiler-called"
                        env = dict(os.environ, PATH=str(tools) + os.pathsep + os.environ["PATH"], PROBE=str(probe))
                        env.pop("WATT_COVERAGE_WRAPPER", None)
                        launch = subprocess.run(["sh", scripts / "coverage.sh"], cwd=root,
                                                env=env, capture_output=True, text=True, timeout=5)
                        self.assertEqual(launch.returncode, 2, launch.stderr)
                        self.assertFalse(probe.exists(), "compiler invoked before missing-guard rejection")
                else:
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertEqual(result.stdout.strip(), str(expected))

    def test_scratch_lease_requires_the_actual_held_description(self):
        with tempfile.TemporaryDirectory() as tmp:
            work = Path(tmp)
            lock = work / ".watt-test-lock"
            fd = os.open(lock, os.O_CREAT | os.O_EXCL | os.O_RDWR, 0o600)
            try:
                with self.assertRaisesRegex(ValueError, "scratch is unlocked"):
                    gate["require_scratch_lease"](work, fd)
                fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                gate["require_scratch_lease"](work, fd)
                # A different descriptor to the same locked inode cannot
                # impersonate the inherited open description.
                with lock.open("rb") as foreign:
                    with self.assertRaisesRegex(ValueError, "does not hold the scratch lease"):
                        gate["require_scratch_lease"](work, foreign.fileno())
                    with self.assertRaises(BlockingIOError):
                        fcntl.flock(foreign, fcntl.LOCK_EX | fcntl.LOCK_NB)
                # A separate process opens its own descriptor while this
                # process holds the actual lease. Passing the matching
                # inode alone must not authorize the child.
                probe = """
import runpy, sys
from pathlib import Path
work = Path(sys.argv[2])
check = runpy.run_path(sys.argv[1])["require_scratch_lease"]
with (work / ".watt-test-lock").open("rb") as foreign:
    try:
        check(work, foreign.fileno())
    except ValueError as error:
        if "does not hold the scratch lease" not in str(error):
            raise
    else:
        raise RuntimeError("foreign process impersonated the lease owner")
"""
                subprocess.run([sys.executable, "-IB", "-c", probe,
                                str(Path(__file__).with_name("coverage-jit.py").resolve()), str(work)],
                               check=True, timeout=5)
                lock.chmod(0o644)
                with self.assertRaisesRegex(ValueError, "ownership descriptor missing"):
                    gate["require_scratch_lease"](work, fd)
                lock.chmod(0o600)
                gate["require_scratch_lease"](work, fd)
            finally:
                os.close(fd)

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
