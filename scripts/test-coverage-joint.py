#!/usr/bin/env python3
"""Fast independent seal/final-review controls; no WATT build or execution."""
import copy
import importlib.util
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

here = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("joint", here / "coverage-joint.py")
joint = importlib.util.module_from_spec(spec)
spec.loader.exec_module(joint)


class Joint(unittest.TestCase):
    def test_parallel_queue_fills_all_eight_slots_before_short_groups(self):
        dispatch = joint.SHARDS["dispatch_order"]
        times = joint.SHARDS["GROUP_MS"]
        plans = {name: ([[str(i)] for i in range(len(weights))], None, None)
                 for name, weights in times.items()}
        original = json.dumps(plans)
        partition = hashlib.sha256(json.dumps(plans["environment"][0]).encode()).hexdigest()
        with patch.dict(os.environ, WATT_COVERAGE_GROUPS="1"), patch.dict(
                dispatch.__globals__, ENVIRONMENT_PARTITION=partition):
            order = dispatch(plans, 8)
            self.assertCountEqual(order, [(k, i) for k, v in times.items() for i in range(len(v))])
            self.assertEqual([k for k, _ in order[:8]], ["environment"] * 8)
            self.assertEqual(json.dumps(plans), original)
            weights = [times[k][i] for k, i in order]
            self.assertEqual(weights, sorted(weights, reverse=True))
            plans["environment"][0][0][0] += "_different"
            self.assertEqual(dispatch(plans, 8), dispatch(plans, 7))

    def test_group_publication_includes_all_attempts_and_initial_log(self):
        with tempfile.TemporaryDirectory() as parent:
            work, receipt = [Path(parent) / name for name in ("work", "receipt")]
            files = {"1-cli-0.json": "a" * 64, "2-cli-0.json": "b" * 64}
            for folder in (work, receipt):
                folder.mkdir()
                log = folder / "tests.failed.log"
                log.write_text("first failure")
                joint.json_new(folder / "group-review.json", {"log": joint.digest(log)})
                joint.json_new(folder / "group-complete.json", {"records": files})
            with patch.dict(joint.SHARDS["GROUPS"], verify_complete=lambda *a, **k: {"group-resume.json": "c" * 64}):
                proof = joint.group_evidence(work, receipt, {})
                for name, sha in files.items():
                    self.assertEqual(proof["group-records/" + name], sha)
                self.assertEqual(proof["tests.failed.log"], joint.digest(log))
                log.write_text("partial")
                with self.assertRaisesRegex(ValueError, "initial failure"):
                    joint.group_evidence(work, receipt, {})

    def test_selfgate_cfg_is_exclusive_to_the_ordinary_cli_link(self):
        target = Path("/source/target")
        classify = joint.ORDINARY["cli_output"]
        args = ["rustc", "--crate-name", "watt", "src/main.rs", "--crate-type", "bin",
                "--emit=dep-info,link", "--out-dir", str(target / "debug/deps"),
                "-C", "extra-filename=-1234abcd", "--check-cfg", "cfg(watt_selfgate_proof)"]
        self.assertEqual(classify(args, target), target / "debug/deps/watt-1234abcd")
        self.assertIsNone(classify(args + ["--test"], target))
        for name in ("watt_native_profile", "watt_thread_pair", "build_script_build", "cli"):
            self.assertIsNone(classify([*args[:2], name, *args[3:]], target))
        for flags in (["--cfg", 'feature="test-jit-cache"'], ["--cfg=watt_selfgate_proof"],
                      ["--test", "--cfg", "watt_selfgate_proof"], ["--emit=metadata"], ["@flags"]):
            with self.subTest(flags=flags), self.assertRaises(ValueError):
                classify(args + flags, target)


    def test_cargo_membership_includes_separate_rustdoc_decision(self):
        target = dict(name="watt", kind=["bin"], test=True, doctest=False)
        optional = {**target, "name": "pair", "required-features": ["threads"]}
        package = dict(name="watt", id="p", targets=[target, optional])
        data = dict(workspace_members=["p"], packages=[package])
        scope = joint.cargo_targets(data, ["watt"])
        self.assertEqual((scope["library_targets"], scope["doctest_targets"]), ([], []))
        self.assertEqual([x["name"] for x in scope["targets"]], ["pair", "watt"])
        for change in (dict(doctest=True), dict(kind=["lib"]), dict(test=False)):
            with self.subTest(change=change), self.assertRaises(ValueError):
                package["targets"] = [{**target, **change}, optional]
                joint.cargo_targets(data, ["watt"])

    def test_cargo_receipts_bind_to_original_registration_at_seal(self):
        with tempfile.TemporaryDirectory() as temp:
            work = Path(temp)
            pin = "a" * 64
            registered = dict(binary="unit", binary_sha256="b" * 64,
                              context=dict(cli_sha256="c" * 64, slots=2, runtime_sha256=pin))
            joint.json_new(work / "registered-watt.json", registered)
            joint.json_new(work / "cargo-targets.json", {"ordinary": ["watt"]})
            row = dict(binary="unit", binary_sha256="b" * 64, cli_sha256="c" * 64,
                       runtime_sha256=pin, groups=[dict(runtime_sha256=pin)])
            with patch.object(joint, "capture_cargo_targets", return_value={"ordinary": ["watt"]}):
                self.assertEqual(joint.cargo_evidence(work, {"watt": row}, 2)["runtime_sha256"], pin)
                row["groups"][0]["runtime_sha256"] = "d" * 64
                with self.assertRaises(ValueError):
                    joint.cargo_evidence(work, {"watt": row}, 2)
                row["runtime_sha256"] = "d" * 64
                with self.assertRaises(ValueError):
                    joint.cargo_evidence(work, {"watt": row}, 2)
            with patch.object(joint, "capture_cargo_targets", return_value={}):
                row["runtime_sha256"] = row["groups"][0]["runtime_sha256"] = pin
                with self.assertRaisesRegex(ValueError, "metadata changed"):
                    joint.cargo_evidence(work, {"watt": row}, 2)

    def test_source_checksums_require_the_whole_tracked_list(self):
        with tempfile.TemporaryDirectory() as work:
            root = Path(work)
            tracked = b"a\0two words\0"
            listing, hashes = root / "source-files.nul", root / "source.sha256"
            listing.write_bytes(tracked)
            rows = []
            for name in ("a", "two words"):
                (root / name).write_text(name)
                rows.append(f"{joint.digest(root / name)}  {name}\n")
            hashes.write_text("".join(rows))
            with listing.open("rb") as lease:
                joint.check_source_hashes(root, root, tracked, lease.fileno())
                for bad in (rows[:1], rows[:1] * 2, rows[::-1]):
                    hashes.write_text("".join(bad))
                    with self.assertRaisesRegex(ValueError, "source hashes"):
                        joint.check_source_hashes(root, root, tracked, lease.fileno())

    def test_copied_supervisor_stop_evidence_must_match(self):
        with tempfile.TemporaryDirectory() as work:
            original = Path(work)
            kept = original / "kept"
            kept.mkdir()
            for name in ("trace.101", "trace.102"):
                (original / name).write_text(name)
                (kept / name).write_text(name)
            joint.check_supervisor_traces(original, kept)
            (kept / "trace.101").write_text("different sender")
            with self.assertRaisesRegex(ValueError, "supervisor traces"):
                joint.check_supervisor_traces(original, kept)
            (kept / "trace.101").unlink()
            with self.assertRaisesRegex(ValueError, "supervisor traces"):
                joint.check_supervisor_traces(original, kept)

    def test_exact_harness_and_tracer_must_succeed_even_when_cli_rejection_is_expected(self):
        objects = {"watt-unit": Path("/unit"), "integration": Path("/suite")}
        child = {"role": "watt-cli", "path": "/cli", "exit": "exited with 2"}
        for kind, role in (("unit", "watt-unit"), ("integration", "integration")):
            command = joint.EXTRA.harness_command(objects, kind, ["one"])
            attempt = {"command": command, "status": 0, "tracer_pid": 50}
            harness = {"role": role, "path": str(objects[role]), "exit": "exited with 0"}
            processes = {51: harness, 52: child}
            joint.check_harness(attempt, processes, objects, kind, ["one"])
            for bad in (dict(attempt, status=2), dict(attempt, command=command[:-1])):
                with self.assertRaisesRegex(ValueError, "test attempt"):
                    joint.check_harness(bad, processes, objects, kind, ["one"])
            for bad in ({52: child}, {51: harness, 53: harness}, {51: dict(harness, exit="exited with 1")}):
                with self.assertRaisesRegex(ValueError, "test harness"):
                    joint.check_harness(attempt, bad, objects, kind, ["one"])

    def mapping(self):
        spec = {"commit": "commit", "tree": "tree", "sources": {}, "config": {},
                "scope_inventory": {}, "toolchain": {}}
        delta = {mode: {kind: [["source", 1]] for kind in ("lines", "functions", "regions")}
                 for mode in ("jit", "operator", "threads")}
        missed = {mode: {kind: [] for kind in ("lines", "functions", "regions")}
                  for mode in delta}
        binding = dict(spec, delta=delta)
        sha = hashlib.sha256(joint.REGIONS.canonical(binding)).hexdigest()
        return spec, {"delta_sha256": sha, "delta": delta, "uncovered": missed}

    def review(self, spec, value, status=2, message="Coverage profile supplement: exact feature mapping review required"):
        joint.reviewed_mapping(spec, status, json.dumps(value) + "\n" + message + "\n",
                               value["delta_sha256"])

    def test_exact_pending_mapping_can_finalize_without_reexecution(self):
        spec, value = self.mapping()
        self.review(spec, value)
        self.review(spec, value, 0, "Verified independently mapped additional feature source coverage.")
        # Stderr may precede the buffered finding on an older invocation.
        joint.reviewed_mapping(spec, 2, "Coverage profile supplement: exact feature mapping review required\n"
                               + json.dumps(value) + "\n", value["delta_sha256"])

    def test_missing_stale_or_uncovered_mapping_never_passes(self):
        spec, value = self.mapping()
        for kind in ("lines", "functions", "regions"):
            altered = copy.deepcopy(value)
            altered["uncovered"]["threads"][kind].append(["source", 1])
            with self.assertRaisesRegex(ValueError, "uncovered"):
                self.review(spec, altered)
        altered = copy.deepcopy(value)
        del altered["delta"]["operator"]
        with self.assertRaises(ValueError):
            self.review(spec, altered)
        altered = dict(spec, commit="another")
        with self.assertRaisesRegex(ValueError, "reviewed exact mapping"):
            self.review(altered, value)
        with self.assertRaisesRegex(ValueError, "classifier failed"):
            self.review(spec, value, 2, "arbitrary failure")

    def test_classifier_binds_input_bytes_and_pipe_even_with_same_mapping(self):
        spec, clean = self.mapping()
        missed = copy.deepcopy(clean)
        missed["uncovered"]["operator"]["lines"] = [["source", 1]]
        suffix = "\nCoverage profile supplement: exact feature mapping review required\n"
        raw = (json.dumps(missed) + suffix).encode()
        replacement = (json.dumps(clean) + suffix).encode()

        def run(command, stdout, stderr, pass_fds):
            self.assertEqual(stdout, subprocess.PIPE)
            self.assertEqual(stderr, subprocess.STDOUT)
            self.assertEqual(pass_fds, (9,))
            path = Path(command[3])
            pin = command[command.index("--spec-sha256") + 1]
            original = path.read_bytes()
            path.write_bytes(b"{}")
            with self.assertRaisesRegex(ValueError, "classifier input digest"):
                joint.REGIONS.read_spec(path, pin)
            path.write_bytes(original)
            self.assertEqual(joint.REGIONS.read_spec(path, pin), spec)
            return subprocess.CompletedProcess(command, 2, raw)

        with tempfile.TemporaryDirectory() as work, patch.object(subprocess, "run", run):
            root = Path(work)
            self.assertEqual(joint.EXTRA.classify(root, spec, None), 2)
            result, status, text = joint.classifier_result(root)
            self.assertEqual(status["review_log_sha256"], hashlib.sha256(raw).hexdigest())
            with self.assertRaisesRegex(ValueError, "uncovered"):
                joint.reviewed_mapping(result, 2, text, clean["delta_sha256"])
            (root / "four-profile-review.log").write_bytes(replacement)
            with self.assertRaisesRegex(ValueError, "classifier status"):
                joint.classifier_result(root)
        with tempfile.TemporaryDirectory() as work, patch.object(subprocess, "run", run):
            root = Path(work)
            (root / "four-profile-review.log").write_bytes(replacement)
            with self.assertRaises(FileExistsError):
                joint.EXTRA.classify(root, spec, None)
            self.assertFalse((root / "four-profile-status.json").exists())

    def test_classifier_status_pins_both_spec_and_exact_review_log(self):
        spec, clean = self.mapping()
        missed = copy.deepcopy(clean)
        missed["uncovered"]["threads"]["lines"].append(["source", 1])
        pending = "\nCoverage profile supplement: exact feature mapping review required\n"
        with tempfile.TemporaryDirectory() as work:
            root = Path(work)
            source = root / "four-profile-spec.json"
            log = root / "four-profile-review.log"
            result = root / "four-profile-status.json"
            source.write_text(json.dumps(spec))
            log.write_text(json.dumps(missed) + pending)
            status = {"status": 2, "spec_sha256": joint.digest(source), "review_log_sha256": joint.digest(log)}
            result.write_text(json.dumps(status))
            self.assertEqual(joint.classifier_result(root), (spec, status, log.read_text()))
            log.write_text(json.dumps(clean) + pending)
            with self.assertRaisesRegex(ValueError, "classifier status"):
                joint.classifier_result(root)
            log.write_text(json.dumps(missed) + pending)
            source.write_text(json.dumps(dict(spec, tree="other")))
            with self.assertRaisesRegex(ValueError, "classifier status"):
                joint.classifier_result(root)
            source.write_text(json.dumps(spec))
            del status["review_log_sha256"]
            result.write_text(json.dumps(status))
            with self.assertRaisesRegex(ValueError, "classifier status"):
                joint.classifier_result(root)

    def test_retry_after_lease_failure_requires_identical_assessment(self):
        with tempfile.TemporaryDirectory() as work:
            root = Path(work)
            result = {"status": 0, "source": "fixture"}
            final = root / "four-profile-final.json"
            joint.record_assessment(root, result)
            original = final.stat()
            joint.record_assessment(root, result)
            self.assertEqual(original.st_ino, final.stat().st_ino)
            with self.assertRaisesRegex(ValueError, "existing final assessment"):
                joint.record_assessment(root, dict(result, source="changed"))
            self.assertEqual(json.loads(final.read_bytes()), result)
            self.assertFalse((root / "COMPLETE").exists())

    def test_manifest_exact_membership_and_content(self):
        with tempfile.TemporaryDirectory() as work:
            root = Path(work).resolve()
            data = root / "artifact"
            data.write_bytes(b"fixture")
            (root / "SHA256SUMS").write_text(joint.digest(data) + "  artifact\n")
            self.assertEqual(joint.manifest_tree(root), joint.digest(root / "SHA256SUMS"))
            (root / "extra").write_bytes(b"extra")
            with self.assertRaisesRegex(ValueError, "hash/file inventory"):
                joint.manifest_tree(root)
            (root / "extra").unlink()
            data.write_bytes(b"changed")
            with self.assertRaisesRegex(ValueError, "hash/file inventory"):
                joint.manifest_tree(root)

    def test_failed_scope_status_is_not_success(self):
        with tempfile.TemporaryDirectory() as work:
            path = Path(work) / "scope.status"
            with self.assertRaises(ValueError):
                joint.file_status(path)
            for value in ("2\n", "not-run\n", "0", "00\n"):
                path.write_text(value)
                with self.assertRaises(ValueError):
                    joint.file_status(path)
            path.write_text("0\n")
            joint.file_status(path)


def publication_fixture(work, receipt):
    """Populate only synthetic receipts for the shell lease/publication test."""
    spec, clean = Joint().mapping()
    scopes = {}
    for name in ("jit", "extra-operator", "extra-threads", "broker", "rust-leaf", "service", "selfgate"):
        stage = receipt / name
        stage.mkdir()
        (stage / "profile").write_bytes(b"data")
        (stage / "SHA256SUMS").write_text(joint.digest(stage / "profile") + "  profile\n")
        scopes[name] = joint.manifest_tree(stage)
    for name in ("reviewed-inventory.json", "shard-receipts.json", "ordinary-cli.json", "base-spec.json", "jit-cli-joint.profdata"):
        (receipt / name).write_bytes(b"fixture")
    joint.json_new(receipt / "build-profile-receipts.json", [])
    (receipt / "jit.measured").write_text("src/host/test_jit_cache.rs\n")
    for mode in ("ordinary", "jit"):
        (receipt / (mode + ".status")).write_text("0\n")
    files = {path.name: joint.digest(path) for path in receipt.iterdir() if path.is_file()}
    groups = {}
    (receipt / "group-records").mkdir()
    for name in ("group-base.json", "group-plan.json", "group-complete.json", "group-records/1-watt-0.json"):
        joint.json_new(receipt / name, {})
        groups[name] = joint.digest(receipt / name)
    joint.json_new(receipt / "base-seal.json", {"run": joint.run_identity(work, receipt), "files": files,
                                                "ordinary": {"group_evidence": groups,
                                                             "broker_manifest_sha256": scopes["broker"],
                                                             "service_manifest_sha256": scopes["service"],
                                                             "selfgate_manifest_sha256": scopes["selfgate"],
                                                             "rust_leaf_manifest_sha256": scopes["rust-leaf"]},
                                                "jit": {"manifest_sha256": scopes["jit"]}})
    joint.json_new(receipt / "approved-extra-plan.json", {})
    approved = joint.digest(receipt / "approved-extra-plan.json")
    (receipt / "approved-extra-plan.sha256").write_text(approved + "\n")
    joint.json_new(receipt / "four-profile-spec.json", spec)
    (receipt / "four-profile-review.log").write_text(json.dumps(clean) +
        "\nCoverage profile supplement: exact feature mapping review required\n")
    status = {"status": 2, "spec_sha256": joint.digest(receipt / "four-profile-spec.json"),
              "review_log_sha256": joint.digest(receipt / "four-profile-review.log")}
    joint.json_new(receipt / "four-profile-status.json", status)
    joint.record_assessment(receipt, {**status, "status": 0, "classifier_status": 2,
        "reviewed_delta_sha256": clean["delta_sha256"], "approved_plan_sha256": approved,
        "base_seal_sha256": joint.digest(receipt / "base-seal.json"),
        "extra_manifests": {mode: scopes["extra-" + mode] for mode in ("operator", "threads")}})
    return joint.digest(receipt / "four-profile-final.json")


if __name__ == "__main__":
    if len(sys.argv) == 4 and sys.argv[1] == "--publication-fixture":
        print(publication_fixture(Path(sys.argv[2]), Path(sys.argv[3])))
    else:
        unittest.main()
