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
runner = importlib.util.spec_from_file_location("offline", here / "seed-offline.py")
offline = importlib.util.module_from_spec(runner)
runner.loader.exec_module(offline)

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
        base = ["cargo", "--config", "scripts/vendor.toml",
                "--config", "profile.dev.package.cranelift-codegen.opt-level=1",
                "--config", "profile.dev.package.sha2.opt-level=3",
                "--config", "profile.dev.package.regalloc2.opt-level=1"]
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
        for platform, condition, count in (("linux", b'target_os = "linux"', 14),
                                           ("darwin", b'not(target_os = "linux")', 11)):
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

    def test_digest_tree_and_reviewed_targets_match_cargo(self):
        names = {"watt": ["unit::works"], "suite": ["integration"]}
        inventory = {"tree": "tree", "total": 2, "targets": names}
        selected = {"tests/suite.rs", "tests/native_operator_profile.rs", "tests/helpers/sample.rs"}
        data = json.dumps(inventory).encode()
        self.assertEqual(seed.reviewed_inventory(data, seed.sha(data), "tree", selected), names)
        with self.assertRaisesRegex(ValueError, "digest differs"):
            seed.reviewed_inventory(data, "0" * 64, "tree", selected)
        for change in ({"tree": "wrong"}, {"total": 0}, {"targets": {"watt": ["unit::works"]}},
                       {"targets": names | {"suite": []}},
                       {"targets": names | {"suite": ["x", "x"]}},
                       {"targets": names | {"suite": ["x", "--ignored"]}}):
            altered = json.dumps(inventory | change).encode()
            with self.assertRaises(ValueError):
                seed.reviewed_inventory(altered, seed.sha(altered), "tree", selected)

    def test_private_environment_starts_empty_and_excludes_host_settings(self):
        excluded = (
            "WATT", "WATT_BUILD_CLI", "WATT_BUILD_SOCKET", "WATT_MODEL", "OPENAI_API_KEY",
            "WATT_OPENAI_BASE_URL", "CODEX_HOME", "WATT_MCP_PORT", "WATT_MCP_TOKEN", "NODE_OPTIONS",
            "RUSTC_WORKSPACE_WRAPPER", "RUSTFLAGS", "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER",
            "LLVM_PROFILE_FILE", "WATT_COVERAGE_LEASE_ROOT", "WATT_COVERAGE_SHARDS", "WATT_TEST_SCRATCH",
            "WATT_COVERAGE_INVENTORY_SHA256", "WATT_COVERAGE_RUST_LEAF", "WATT_TEST_RUST_LEAF",
            "WATT_TEST_RUST_LEAF_SHA256", "WATT_TEST_JIT_CACHE_DIR", "WATT_TEST_JIT_CACHE_TOKEN",
        )
        with tempfile.TemporaryDirectory(dir="/tmp") as work, patch.dict(seed.os.environ, {
            "PATH": "/bin", "CARGO_HOME": "/stale", "CARGO_TARGET_DIR": "/old",
            "CARGO_BUILD_JOBS": "1", "RUST_TEST_THREADS": "1", "RAYON_NUM_THREADS": "1",
            "RUSTC_WRAPPER": "bad", "HTTPS_PROXY": "bad", "WATT_TEST_CACHE_DIR": "bad",
            "WATT_BUILD_CACHE_DIR": "bad", "SSH_AUTH_SOCK": "bad", "TOKEN": "bad",
            **dict.fromkeys(excluded, "bad"),
        }, clear=True):
            env = seed.isolated_environment(Path(work))
            self.assertEqual(env["CARGO_NET_OFFLINE"], "true")
            self.assertNotIn("bad", env.values())
            self.assertTrue(set(excluded).isdisjoint(env))
            directories = [Path(env[key]) for key in
                           ("HOME", "CARGO_HOME", "CARGO_TARGET_DIR", "TMPDIR", "XDG_CACHE_HOME")]
            self.assertEqual(len(set(directories)), 5)
            self.assertTrue(all(path.parent == Path(work) and not any(path.iterdir()) for path in directories))
            with self.assertRaises(FileExistsError):
                seed.isolated_environment(Path(work))

    def test_build_cache_allows_one_peer_with_room_for_both_writers(self):
        names = [f"case_{index:02}" for index in range(14)]
        suites = {"ordinary": {"build_cache": names, "watt": names},
                  "threads": {"build_cache": names}, "operator": {"build_cache": names}}
        with patch.object(seed.os, "sched_getaffinity", return_value=set(range(8))), \
                patch.dict(seed.os.environ, {}, clear=True):
            for limit in (1, 2, 3, 8):
                seed.os.environ["WATT_SEED_TEST_THREADS"] = str(limit)
                plan = seed.test_settings(suites) | {"suites": suites}
                self.assertEqual(plan["parallel_targets"], {"build_cache": 2} if limit >= 3 else {})
                expected = (2, ["--test-threads=2", "--show-output", "--color", "never"])
                self.assertEqual(offline.target_args(plan, "ordinary", "build_cache"),
                                 expected if limit >= 3 else (1, []))
                for mode in ("threads", "operator"):
                    self.assertEqual(offline.target_args(plan, mode, "build_cache"), (1, []))
            single = {"ordinary": {"build_cache": ["only"]}}
            self.assertEqual(seed.test_settings(single)["parallel_targets"], {})

    def test_lint_stdin_reserves_at_most_two_ordinary_sessions(self):
        names = ["bounds", "order", "writes"]
        suites = {mode: {"lint_stdin": names} for mode in ("ordinary", "operator", "threads")}
        pair = (2, ["--test-threads=2", "--show-output", "--color", "never"])
        with patch.object(seed.os, "sched_getaffinity", return_value=set(range(8))), \
                patch.dict(seed.os.environ, {}, clear=True):
            for limit in (1, 2, 3, 8):
                seed.os.environ["WATT_SEED_TEST_THREADS"] = str(limit)
                plan = seed.test_settings(suites) | {"suites": suites}
                self.assertEqual(plan["parallel_targets"], {"lint_stdin": 2} if limit >= 2 else {})
                self.assertEqual(offline.target_args(plan, "ordinary", "lint_stdin"),
                                 pair if limit >= 2 else (1, []))
                for mode in ("operator", "threads"):
                    self.assertEqual(offline.target_args(plan, mode, "lint_stdin"), (1, []))
            for count in (1, 2):
                plan = seed.test_settings({"ordinary": {"lint_stdin": names[:count]}})
                self.assertEqual(plan["parallel_targets"], {"lint_stdin": 2} if count == 2 else {})

    def test_only_reviewed_ordinary_binaries_may_use_test_threads(self):
        names = ["accept", "reject"]
        safe = {"ai", "cli", "environment", "guest_coverage", "measure", "source_tools"}
        suites = {"ordinary": dict.fromkeys(safe | {"watt", "qa_regressions", "new_target"}, names),
                  "threads": {"environment": names}}
        with patch.object(seed.os, "sched_getaffinity", return_value={4, 5, 6}), \
                patch.dict(seed.os.environ, {"PATH": "/bin"}, clear=True):
            self.assertEqual(seed.test_settings(suites)["parallel_targets"], {})
            seed.os.environ.update(WATT_SEED_TEST_THREADS="3", CARGO_BUILD_JOBS="2",
                                   RUST_TEST_THREADS="1", RAYON_NUM_THREADS="1")
            plan = seed.test_settings(suites) | {"suites": suites}
            self.assertEqual(plan["parallel_targets"], dict.fromkeys(safe, 2))
            self.assertEqual(plan["build_jobs"], 2)
            offline.check_reservation(plan)
            for name in safe:
                self.assertEqual(offline.target_args(plan, "ordinary", name),
                                 (2, ["--test-threads=2", "--show-output", "--color", "never"]))
            for name in ("watt", "qa_regressions", "new_target"):
                self.assertEqual(offline.target_args(plan, "ordinary", name), (1, []))
            self.assertEqual(offline.target_args(plan, "threads", "environment"), (1, []))
            for key in ("CARGO_BUILD_JOBS", "WATT_SEED_TEST_THREADS"):
                for bad in ("0", "4", "-1", "1x"):
                    with patch.dict(seed.os.environ, {key: bad}), self.assertRaises(ValueError):
                        seed.test_settings(suites)
            for field in ("build_jobs", "seed_test_threads", "affinity"):
                with self.assertRaises(ValueError):
                    offline.check_reservation(plan | {field: [0, 1, 2] if field == "affinity" else 4})
            with self.assertRaises(ValueError):
                offline.target_args(plan | {"parallel_targets": {"cli": 3}}, "ordinary", "cli")
            for key in ("RUST_TEST_THREADS", "RAYON_NUM_THREADS"):
                with patch.dict(seed.os.environ, {key: "2"}), self.assertRaises(ValueError):
                    seed.isolated_environment(Path("unused"))

    def test_parallel_output_needs_unique_starts_and_terminal_successes(self):
        names = ["accept", "reject"]
        log = (b"running 2 tests\ntest reject - should panic ... ok\n"
               b"test accept ... native output\nok\n\nsuccesses:\n\nsuccesses:\n"
               b"    reject\n    accept\n\ntest result: ok. 2 passed; 0 failed; 0 ignored; "
               b"0 measured; 0 filtered out; finished in 0.01s\n")
        offline.passed(log, names, parallel=True)
        for before, after in [(b"    accept", b""), (b"    reject", b"    accept"),
                              (b"    reject", b"    wrong"), (b"test accept", b"test reject"),
                              (b"0 filtered out", b"1 filtered out")]:
            with self.assertRaises(ValueError):
                offline.passed(log.replace(before, after), names, parallel=True)

    def test_discovery_and_the_terminal_result_are_both_required(self):
        names = ["accept", "reject"]
        offline.listed("reject: test\naccept: test", names)
        for lines in ("", "reject: test", "reject: test\nreject: test",
                      "accept: test\nreject: test\nother: test", "accept: benchmark\nreject: test"):
            with self.assertRaises(ValueError):
                offline.listed(lines, names)
        good = (b"test accept ... ok\ntest reject - should panic ... ok\n"
                b"test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s\n")
        offline.passed(good, names)
        for changed in (b"", good + good, good.replace(b"0 ignored", b"1 ignored"),
                        good.replace(b"2 passed", b"0 passed"), good.replace(b"0 filtered", b"1 filtered"),
                        good.replace(b"test accept", b"test reject")):
            with self.assertRaises(ValueError):
                offline.passed(changed, names)

    def test_frozen_product_identity_survives_feature_replacement(self):
        with tempfile.TemporaryDirectory() as work:
            root = Path(work)
            cargo = {"package": {"name": "watt"}, "bin": [
                {"name": "watt-native-profile", "required-features": ["native-operator-profiles"]},
                {"name": "watt-thread-pair", "required-features": ["native-threads"]}]}
            seed.write(root, "watt", b"ordinary", 0o700)
            first = offline.products(root, "ordinary", cargo)
            (root / "watt").write_bytes(b"changed")
            self.assertEqual(first["watt"]["sha256"], seed.sha(b"ordinary"))
            with self.assertRaisesRegex(ValueError, "missing frozen product"):
                offline.products(root, "threads", cargo)
            for mode, companion in (("operator", "watt-native-profile"), ("threads", "watt-thread-pair")):
                seed.write(root, companion, b"companion", 0o700)
                products = offline.products(root, mode, cargo)
                self.assertEqual(set(products), {"watt", companion})
                self.assertEqual(products["watt"]["sha256"], seed.sha(b"changed"))

    def test_shell_and_socket_probes_fail_before_cargo(self):
        with tempfile.TemporaryDirectory() as work:
            for outputs, error in [
                (["", "bad"], "PATH sh"),
                (["", "seed-ok", "bad"], "/bin/sh"),
            ]:
                with patch.object(offline, "output", side_effect=outputs):
                    with self.assertRaisesRegex(ValueError, error):
                        offline.host_probes(Path(work))
            with patch.object(offline, "output", side_effect=["", "seed-ok", "seed-ok"]), \
                    patch.object(offline, "unix_peer", side_effect=[None, PermissionError()]) as check:
                with self.assertRaises(PermissionError):
                    offline.host_probes(Path(work))
                self.assertTrue(check.call_args_list[0].args[0].endswith("/peer.sock"))
                self.assertTrue(check.call_args_list[1].args[0].startswith(b"\x00"))
            self.assertFalse(any(Path(work).iterdir()))

    @unittest.skipUnless(sys.platform == "linux", "Linux Unix peer credentials required")
    def test_linux_worker_shells_and_unix_peers(self):
        with tempfile.TemporaryDirectory(dir="/tmp") as work:
            probes = offline.host_probes(Path(work))
            self.assertEqual(probes["shell_probes"], ["sh", "/bin/sh"])
            self.assertEqual(probes["unix_peer_credentials"], ["pathname", "abstract"])
            self.assertTrue(probes["mkfifo"])
            self.assertFalse(any(Path(work).iterdir()))
            with patch.object(offline.os, "getpid", return_value=-1):
                with self.assertRaisesRegex(ValueError, "unexpected Unix socket peer"):
                    offline.unix_peer(str(Path(work) / "wrong.sock"))

    def test_network_fails_closed_before_cargo(self):
        with patch.object(offline.os, "readlink", return_value="inside"), \
                patch.object(offline.os, "getuid", return_value=1000), \
                patch.object(offline.os, "getgid", return_value=1000), \
                patch.object(Path, "read_text", side_effect=lambda: next(records)), \
                patch.object(offline.socket, "if_nameindex") as links, \
                patch.object(offline, "output") as output:
            plan = {"outer_net": "outside", "uid": 1000, "gid": 1000}
            for outer, cap, interfaces, route in [
                ("inside", 0, ["lo"], ""), ("outside", 1, ["lo"], ""),
                ("outside", 0, ["lo", "extra"], ""), ("outside", 0, ["lo"], "default"),
                ("outside", 0, ["lo"], "")
            ]:
                records = iter(["1000 0 1", "1000 0 1", f"CapEff: {cap}\n"])
                links.return_value = list(enumerate(interfaces))
                output.return_value = route
                if outer == "outside" and cap == 0 and interfaces == ["lo"] and not route:
                    self.assertFalse(offline.network(plan)["external_routes"])
                else:
                    with self.assertRaises(ValueError):
                        offline.network(plan | {"outer_net": outer})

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


def smoke(scratch):
    """Optional Linux check of the actual namespace and Cargo runner, without WATT."""
    seed.store_root(scratch, here.parent)
    with seed.retained_work(scratch) as fresh:
        fixture = fresh / "fixture"
        seed.write(fixture, "Cargo.toml", b'[package]\nname="seed-smoke"\nversion="0.0.1"\nedition="2021"\n')
        seed.write(fixture, "Cargo.lock", b'version=4\n[[package]]\nname="seed-smoke"\nversion="0.0.1"\n')
        seed.write(fixture, "src/main.rs", b'fn main() { print!("seed-smoke"); }\n#[test] fn unit_probe() {}\n')
        seed.write(fixture, "tests/named-case.rs", b"""
#[test]
#[should_panic(expected = "intentional rejection")]
fn rejection_probe() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_seed-smoke")).output().unwrap();
    assert!(output.status.success() && output.stderr.is_empty());
    assert_eq!(output.stdout, b"seed-smoke");
    panic!("intentional rejection");
}
""")
        for name in ("scripts/vendor.toml", "scripts/seed-offline.py", "rust-toolchain.toml"):
            seed.write(fixture, name, (here.parent / name).read_bytes())
        (fixture / "vendor").mkdir()
        tests = {"ordinary": {"seed_smoke": ["unit_probe"], "named_case": ["rejection_probe"]}}
        if seed.admitted("WATT_SEED_TEST_THREADS") > 1:
            # One process, one immutable setup and two overlapping libtest
            # cases. A timeout panic cannot satisfy the expected rejection.
            seed.write(fixture, "tests/environment.rs", b"""
use std::{io::Write, sync::{OnceLock, atomic::{AtomicUsize, Ordering}}, time::{Duration, Instant}};
static READY: OnceLock<AtomicUsize> = OnceLock::new();
fn meet() {
    let count = READY.get_or_init(|| AtomicUsize::new(0));
    count.fetch_add(1, Ordering::SeqCst);
    let deadline = Instant::now() + Duration::from_secs(5);
    while count.load(Ordering::SeqCst) != 2 {
        assert!(Instant::now() < deadline, "other case did not start");
        std::thread::sleep(Duration::from_millis(5));
    }
}
#[test]
fn direct_output() {
    writeln!(std::io::stdout(), "direct fixture output").unwrap();
    meet();
}
#[test]
#[should_panic(expected = "expected overlap rejection")]
fn rejected() {
    meet();
    panic!("expected overlap rejection");
}
""")
            tests["ordinary"]["environment"] = ["direct_output", "rejected"]
        result = seed.run_frozen(fresh, fixture, seed.frozen_commands([]), tests)
        print((result / "platform.json").read_text())
        print((result / "ordinary.log").read_text())
        if "environment" in tests["ordinary"]:
            print((result / "ordinary/environment.json").read_text())
        count = sum(map(len, tests["ordinary"].values()))
        print(f"PASS isolated dependency-free Cargo smoke ({count} probes only)")


if __name__ == "__main__":
    if len(sys.argv) == 3 and sys.argv[1] == "--smoke":
        smoke(Path(sys.argv[2]))
    else:
        unittest.main()
