#!/usr/bin/env python3
"""Fast source manifest boundary checks; no packaging or Cargo invocation."""
import importlib.util
import json
from pathlib import Path
import re
import sys
import tempfile
import unittest
from unittest.mock import patch

here = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("seed", here / "seed-package.py")
seed = importlib.util.module_from_spec(spec)
spec.loader.exec_module(seed)

CARGO = b"""[package]
name = "watt"
version = "0.1.0"
[dependencies]
anyhow = "=1.0.105"
"""
LOCK = b"""version = 4
[[package]]
name = "watt"
version = "0.1.0"
dependencies = ["anyhow"]
[[package]]
name = "anyhow"
version = "1.0.105"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
"""


class ManifestTests(unittest.TestCase):
    def test_explicit_cargo_targets_match_the_reviewed_feature_and_path(self):
        operator = {"name": "native-operator-profile", "path": "tests/native_operator_profile.rs",
                    "required-features": ["native-operator-profiles"]}
        threads = {"name": "native-thread-pair", "path": "tests/native-thread-pair/verify.rs",
                   "required-features": ["native-threads"]}
        features = {"native-threads": [], "native-operator-profiles": [], "test-jit-cache": []}
        seed.check_test_targets({"features": features, "test": [threads, operator]})
        seed.check_test_targets({"features": {"native-operator-profiles": []}, "test": [operator]})
        for targets in ([operator], [threads, threads], [operator, threads, operator | {"name": "extra"}],
                        [threads, operator | {"path": threads["path"]}],
                        [operator, threads | {"name": "different"}],
                        [threads, operator | {"harness": False}],
                        [threads, operator | {"required-features": []}],
                        [threads, operator | {"required-features": ["native-threads"]}],
                        [operator, threads | {"required-features": ["native-threads", "test-jit-cache"]}]):
            with self.assertRaisesRegex(ValueError, "Cargo test target"):
                seed.check_test_targets({"features": features, "test": targets})

    def test_optional_profiles_run_in_separate_frozen_invocations(self):
        base = ["cargo", "--config", "scripts/vendor.toml"]
        ordinary = {"build": [*base, "build", "--frozen"],
                    "ordinary": [*base, "test", "--frozen"]}
        self.assertEqual(seed.frozen_commands(["test-jit-cache"]), ordinary)
        operator = [*base, "test", "--frozen", "--features", "native-operator-profiles",
                    "--test", "native-operator-profile"]
        threads = [*base, "test", "--frozen", "--features", "native-threads",
                   "--test", "native-thread-pair"]
        self.assertEqual(seed.frozen_commands(["native-operator-profiles"]),
                         {**ordinary, "operator": operator})
        self.assertEqual(seed.frozen_commands(["native-threads"]), {**ordinary, "threads": threads})
        self.assertEqual(seed.frozen_commands(["test-jit-cache", "native-threads", "native-operator-profiles"]),
                         {**ordinary, "operator": operator, "threads": threads})

    def test_operator_requires_the_exact_platform_results(self):
        source = (here.parent / "tests/native_operator_profile.rs").read_bytes()
        tests = re.findall(rb'^(?:#\[cfg\((.+)\)\]\r?\n)?#\[test\]\r?\nfn (\w+)\(', source, re.MULTILINE)
        for platform, condition, count in (("linux", b'target_os = "linux"', 11),
                                           ("darwin", b'not(target_os = "linux")', 10)):
            names = [name for guard, name in tests if not guard or guard == condition]
            self.assertEqual(len(names), count)
            rows = [b"test " + name + b" ... ok\n" for name in reversed(names)]
            summary = (f"test result: ok. {count} passed; 0 failed; 0 ignored; "
                       "0 measured; 0 filtered out; finished in 0.02s\n").encode()
            result = b"".join(rows) + summary
            with patch.object(sys, "platform", platform):
                seed.check_operator_tests(result)
                for bad in (b"", summary, result + summary, result.replace(rows[0], b""),
                            result.replace(rows[0], rows[1]), result.replace(rows[0], b"test other ... ok\n"),
                            result.replace(b" ... ok", b" ... FAILED", 1),
                            result.replace(b"0 filtered", b"1 filtered"),
                            result.replace(b"0 ignored", b"1 ignored")):
                    with self.assertRaisesRegex(ValueError, "missing native operator profile tests"):
                        seed.check_operator_tests(bad)

    def test_thread_pair_requires_unfiltered_linux_results(self):
        source = (here.parent / "tests/native-thread-pair/verify.rs").read_bytes()
        names = re.findall(rb"^#\[test\]\r?\nfn (\w+)\(", source, re.MULTILINE)
        self.assertEqual(len(names), 4)
        rows = [b"test " + name + b" ... ok\n" for name in reversed(names)]
        summary = (b"test result: ok. 4 passed; 0 failed; 0 ignored; "
                   b"0 measured; 0 filtered out; finished in 0.02s\n")
        result = b"running 4 tests\n" + b"".join(rows) + summary
        seed.check_thread_tests(result)
        for bad in (b"", summary, result + summary,
                    result.replace(b"4 passed", b"0 passed"),
                    result.replace(b"4 passed", b"3 passed"),
                    result.replace(rows[0], b"").replace(b"4 passed", b"3 passed"),
                    result.replace(rows[0], rows[1]),
                    result.replace(names[-1], names[-1] + b"_other"),
                    result.replace(b" ... ok", b" ... FAILED", 1),
                    result.replace(b"0 ignored", b"1 ignored"),
                    result.replace(b"0 filtered", b"1 filtered")):
            with self.assertRaisesRegex(ValueError, "missing native thread process tests"):
                seed.check_thread_tests(bad)

    def test_empty_audit_fails_before_git_or_packaging(self):
        for value in ("", " "):
            with patch.object(sys, "argv", ["seed-package", "--audit", value]), \
                    patch.object(sys, "stderr"), patch.object(seed, "git") as git, \
                    patch.object(seed, "package") as package, self.assertRaises(SystemExit) as error:
                seed.main()
            self.assertEqual(error.exception.code, 2)
            git.assert_not_called()
            package.assert_not_called()

    def test_serialized_manifest_pins_the_inputs_and_itself(self):
        with tempfile.TemporaryDirectory() as work:
            root = Path(work)
            seed.write(root, "main.rs", b"one")
            manifest = json.dumps({"payload": seed.file_inventory(root)}).encode()
            seed.write(root, seed.MANIFEST, manifest)
            expected = seed.manifest_inventory(manifest)
            seed.check_extraction(root, expected)
            for name in ("main.rs", seed.MANIFEST):
                path = root / name
                original = path.read_bytes()
                path.write_bytes(b"X" + original[1:])
                with self.assertRaisesRegex(ValueError, "extracted tree differs"):
                    seed.check_extraction(root, expected)
                path.write_bytes(original)
            (root / "main.rs").chmod(0o600)
            with self.assertRaisesRegex(ValueError, "extracted tree differs"):
                seed.check_extraction(root, expected)

    def test_vendor_uses_only_locked_archives_and_fresh_source(self):
        for name, path in (("x", "1/x"), ("cc", "2/cc"), ("syn", "3/s/syn"), ("wasm", "wa/sm/wasm")):
            self.assertEqual(seed.sparse_name(name), path)
        with tempfile.TemporaryDirectory() as work:
            root = Path(work)
            source, home = root / "cache", root / "home"
            index = source / "registry" / "index" / seed.REGISTRY_ID
            seed.write(index, "config.json", b"{}")
            seed.write(index, ".cache/an/yh/anyhow", b"sparse")
            cache = source / "registry" / "cache" / seed.REGISTRY_ID
            seed.write(cache, "anyhow-1.crate", b"ok")
            seed.write(cache, "extra-1.crate", b"unused")
            seed.write(source, "registry/src/anyhow-1/README", b"stale")
            registry = {("anyhow", "1"): seed.sha(b"ok")}
            seed.copy_cache(source, home, registry)
            self.assertEqual(len(seed.file_inventory(home)), 3)
            self.assertFalse((home / "registry/src").exists())
            (cache / "anyhow-1.crate").write_bytes(b"bad")
            with self.assertRaisesRegex(ValueError, "registry archive checksum"):
                seed.copy_cache(source, root / "other", registry)

    def test_vendor_manifest_requires_private_versioned_bytes(self):
        with tempfile.TemporaryDirectory() as work:
            root = Path(work)
            lock = b"lock"
            destination = root / seed.sha(lock)
            store = seed.vendor_stage(destination)
            self.assertEqual(store.parent, destination.parent)
            vendor = store / "vendor"
            crate = vendor / "example-1"
            checksum = seed.sha(b"archive")
            registry = {("example", "1"): checksum}
            checks = {"files": {"Cargo.toml": seed.sha(b"toml")}, "package": checksum}
            seed.write(crate, "Cargo.toml", b"toml")
            seed.write(crate, ".cargo-checksum.json", json.dumps(checks).encode())
            record = {"format": 1, "lock_sha256": seed.sha(lock), "archives": {"example-1": checksum},
                      "files": seed.file_inventory(vendor)}
            data = json.dumps(record).encode()
            seed.write(store, seed.VENDOR_MANIFEST, data)
            digest = seed.sha(data)
            with self.assertRaisesRegex(ValueError, "unsealed"):
                seed.verify_vendor(store, lock, registry, digest)
            seed.seal_vendor(store)
            self.assertEqual(seed.verify_vendor(store, lock, registry, digest), record)
            store.rename(destination)
            store = destination
            vendor = store / "vendor"
            crate = vendor / "example-1"
            self.assertEqual(seed.verify_vendor(store, lock, registry, digest), record)
            for bad_lock, bad_digest in ((b"other", digest), (lock, "0" * 64)):
                with self.assertRaisesRegex(ValueError, "differs"):
                    seed.verify_vendor(store, bad_lock, registry, bad_digest)
            for path in (store, vendor, crate):
                path.chmod(0o700)
            source = crate / "Cargo.toml"
            source.chmod(0o600)
            source.write_bytes(b"evil")
            with self.assertRaisesRegex(ValueError, "file checksum"):
                seed.vendor_inventory(store, registry)
            with self.assertRaisesRegex(ValueError, "package checksum"):
                seed.vendor_inventory(store, {("example", "1"): "0" * 64})
            seed.write(crate, "unlisted", b"extra")
            with self.assertRaisesRegex(ValueError, "inventory"):
                seed.vendor_inventory(store, registry)

    def test_replace_is_the_commit_point(self):
        with tempfile.TemporaryDirectory() as temp:
            target = Path(temp)
            old = target / "watt-c0.tar.gz"
            old.write_bytes(b"old")
            with patch.object(seed.shutil, "rmtree", side_effect=PermissionError), \
                    patch("builtins.print") as output, seed.retained_work(target) as work:
                candidate = work / "candidate"
                candidate.write_bytes(b"new")
                digest = seed.archive_sha(candidate)
                candidate.write_bytes(b"bad")
                with self.assertRaisesRegex(ValueError, "archive changed"):
                    seed.publish(candidate, target, digest, work)
                self.assertEqual(old.read_bytes(), b"old")
                candidate.write_bytes(b"new")
                output.side_effect = BrokenPipeError
                with self.assertRaises(BrokenPipeError):
                    seed.publish(candidate, target, digest, work)
                self.assertEqual(old.read_bytes(), b"old")
                # The warning about a failed cleanup also hits a closed pipe.
                output.side_effect = [None, BrokenPipeError()]
                seed.publish(candidate, target, digest, work)
            self.assertEqual(old.read_bytes(), b"new")
            self.assertTrue(work.exists())

    def test_only_declared_public_paths(self):
        for path in ["Cargo.toml", "src/main.rs", "tests/native_operator_profile.rs",
                     "experiments/simd-endian-hint/positive.wat",
                     "experiments/simd-endian-hint/endian-identity.watt"]:
            self.assertTrue(seed.public(path))
        for path in ["studio/runtime/src/lib.rs", ".github/workflows/test.yml", ".git/config",
                     "vendor/unreviewed", "target/debug/watt", "PLAN.md", "BACKLOG.md",
                     "CHANGELOG.md", "CONTRIBUTING.md", "experiments/private.wat"]:
            self.assertFalse(seed.public(path))

    def test_reject_unsafe_names(self):
        for path in ["", ".", "..", "/absolute", "a/../secret", "a//b",
                     "a\\b", "a\nb", "a/./b"]:
            self.assertFalse(seed.safe_name(path))
        self.assertTrue(seed.safe_name("src/main.rs"))

    def test_pins_exact_registry_and_root_dependency(self):
        _, pins, packages = seed.check_pins(CARGO, LOCK)
        self.assertEqual(pins, {"anyhow": "1.0.105"})
        self.assertEqual(len(packages), 1)
        for cargo, lock in [(CARGO.replace(b'"=', b'"'), LOCK),
                            (CARGO, LOCK.replace(b"1.0.105", b"1.0.106")),
                            (CARGO, LOCK.replace(b'["anyhow"]', b'[]')),
                            (CARGO, LOCK.replace(b"registry+", b"git+"))]:
            with self.assertRaises((ValueError, KeyError)):
                seed.check_pins(cargo, lock)

    def test_links_classified_and_missing_fail(self):
        sources = {"README.md": b"[local](docs/guide.md) [plan](PLAN.md) [studio](studio/)\n",
                   "docs/guide.md": b"[anchor](#a) [external](https://example.org)\n"}
        all_names = set(sources) | {"PLAN.md", "studio/README.md"}
        links = seed.link_scope(sources, all_names)
        self.assertEqual([x["target"] for x in links], ["PLAN.md", "studio"])
        self.assertIn(b"full checkout", seed.scope_document("commit", links))
        with self.assertRaisesRegex(ValueError, "missing local documentation"):
            seed.link_scope(sources, set(sources))
        sources["README.md"] += b"[other](unclassified.md)\n"
        with self.assertRaisesRegex(ValueError, "unclassified omitted"):
            seed.link_scope(sources, all_names | {"unclassified.md"})

    def test_file_inventory_rejects_symlink_before_read(self):
        with tempfile.TemporaryDirectory() as work:
            root = Path(work)
            seed.write(root, "regular", b"bytes", 0o644)
            self.assertEqual(seed.file_inventory(root)["regular"]["size"], 5)
            (root / "alias").symlink_to(root / "regular")
            with self.assertRaisesRegex(ValueError, "nonregular"):
                seed.file_inventory(root)


if __name__ == "__main__":
    unittest.main()
