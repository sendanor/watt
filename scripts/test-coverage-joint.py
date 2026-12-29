#!/usr/bin/env python3
"""Fast independent seal/final-review controls; no WATT build or execution."""
import copy
import importlib.util
import hashlib
import json
from pathlib import Path
import tempfile
import unittest

here = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("joint", here / "coverage-joint.py")
joint = importlib.util.module_from_spec(spec)
spec.loader.exec_module(joint)


class Joint(unittest.TestCase):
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


if __name__ == "__main__":
    unittest.main()
