#!/usr/bin/env python3
"""Synthetic provenance controls; no real environment executable is launched."""

import hashlib
import json
from pathlib import Path
import runpy
import struct
import tempfile
import unittest

MODULE = runpy.run_path(str(Path(__file__).with_name("dev-environment-receipt.py")))
VALIDATE = MODULE["validate_review"]
NAMES = MODULE["NAMES"]
REQUIRED = MODULE["REQUIRED_SOURCES"]


def elf(path, payload=b"", coverage=False):
    header = bytearray(64)
    header[:6] = b"\x7fELF\x02\x01"
    struct.pack_into("<Q", header, 40, 64)
    struct.pack_into("<HHH", header, 58, 64, 2, 1)
    sections = bytearray(128)
    names = b"\0.shstrtab\0" + (b"__llvm_covmap\0" if coverage else b"")
    struct.pack_into("<QQ", sections, 64 + 24, 192, len(names))
    path.write_bytes(header + sections + names + payload)


class ReviewTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        for name in REQUIRED:
            path = self.root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(name)
        self.binary = self.root / "environment"
        self.watt = self.root / "watt"
        elf(self.binary, str(self.watt).encode())
        elf(self.watt)
        self.env_dep = self.root / "environment.d"
        self.watt_dep = self.root / "watt.d"
        self.env_dep.write_text(f"{self.binary}: tests/environment.rs bootstrap/compiler.watt\n\n# env-dep:CARGO_BIN_EXE_watt={self.watt}\n")
        self.watt_dep.write_text(f"{self.watt}: build.rs Cargo.lock\n")
        self.cargo = self.root / "cargo.jsonl"
        self.cargo.write_text("\n".join(json.dumps({"reason": "compiler-artifact", "executable": str(path),
              "target": {"name": name, "kind": [kind], "src_path": str(self.root / "build.rs")},
              "profile": {"test": test}}) for path, name, kind, test in (
                  (self.binary, "environment", "test", True), (self.watt, "watt", "bin", False))))
        self.build = self.root / "build-evidence"
        self.build.write_text("synthetic uninstrumented build provenance")
        self.review_path = self.root / "review.json"
        self.review = {"schema": 1, "build_kind": "uninstrumented", "names": NAMES,
                       "source_commit": "a" * 40, "source_root": str(self.root),
                       "test_binary": str(self.binary), "watt_binary": str(self.watt),
                       "environment_dep_info": str(self.env_dep), "watt_dep_info": str(self.watt_dep),
                       "cargo_artifacts": str(self.cargo), "build_evidence": str(self.build),
                       "runtime_inputs": [], "absent_inputs": [], "runtime_reviewed": False}
        self.pin()

    def pin(self):
        self.review["expected_sha256"] = {str(path): hashlib.sha256(path.read_bytes()).hexdigest()
            for path in self.root.rglob("*") if path.is_file() and path != self.review_path}
        self.write()

    def write(self):
        self.review_path.write_text(json.dumps(self.review))

    def test_exact_review_and_stale_source(self):
        self.assertEqual(VALIDATE(self.review_path, verify_hashes=True)[0]["names"], NAMES)
        (self.root / "bootstrap/compiler.watt").write_text("changed")
        with self.assertRaisesRegex(ValueError, "stale artifact/source"):
            VALIDATE(self.review_path, verify_hashes=True)

    def test_approved_review_digest_rejects_replaced_manifest(self):
        approved = hashlib.sha256(self.review_path.read_bytes()).hexdigest()
        self.assertEqual(VALIDATE(self.review_path, approved)[0]["names"], NAMES)
        self.review["absent_inputs"].append(str(self.root / "additional"))
        self.write()
        with self.assertRaisesRegex(ValueError, "review file changed"):
            VALIDATE(self.review_path, approved)

    def test_stale_binary(self):
        elf(self.watt, b"changed")
        with self.assertRaisesRegex(ValueError, "stale artifact/source"):
            VALIDATE(self.review_path, verify_hashes=True)

    def test_missing_cargo_record_and_c0_mismatch(self):
        original = self.cargo.read_text()
        self.cargo.write_text(original.splitlines()[0])
        self.pin()
        with self.assertRaisesRegex(ValueError, "compiler-artifact for watt"):
            VALIDATE(self.review_path)
        self.cargo.write_text(original)
        self.env_dep.write_text(f"{self.binary}: tests/environment.rs\n# env-dep:CARGO_BIN_EXE_watt=/wrong/watt\n")
        self.pin()
        with self.assertRaisesRegex(ValueError, "embedded C0 path mismatch"):
            VALIDATE(self.review_path)

    def test_instrumented_or_unpinned_dependency_rejected(self):
        elf(self.watt, coverage=True)
        self.pin()
        with self.assertRaisesRegex(ValueError, "coverage-instrumented"):
            VALIDATE(self.review_path)
        elf(self.watt)
        self.pin()
        del self.review["expected_sha256"][str(self.root / "bootstrap/compiler.watt")]
        self.write()
        with self.assertRaisesRegex(ValueError, "unpinned"):
            VALIDATE(self.review_path)

    def test_runtime_audit_must_be_pinned(self):
        self.review["runtime_reviewed"] = True
        self.review["runtime_audit_evidence"] = str(self.root / "missing-audit")
        self.write()
        with self.assertRaisesRegex(ValueError, "unpinned"):
            VALIDATE(self.review_path)


if __name__ == "__main__":
    unittest.main()
