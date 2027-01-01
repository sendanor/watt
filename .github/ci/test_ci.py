"""Offline hosted-CI controls. Only these local tests require PyYAML."""

from contextlib import chdir, redirect_stdout
import io
import json
import os
import re
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import yaml

import ci
import platform_build as native
from test_platform import DENIED, PASSES, stub

ROOT = Path(__file__).resolve().parents[2]
SOURCE = "d" * 64
FLOW = (ROOT / ci.WORKFLOW).read_text("utf8")


class Unique(yaml.BaseLoader):
    def construct_mapping(self, node, deep=False):
        result = super().construct_mapping(node, deep)
        if len(node.value) != len(result):
            raise ValueError("duplicate YAML key")
        return result


class Workflow(unittest.TestCase):
    def check_policy(self, text):
        doc = yaml.load(text, Loader=Unique)
        self.assertEqual(set(doc), {"name", "on", "permissions", "jobs"})
        self.assertEqual(doc["on"], {"push": {"branches": ["develop"]}})
        self.assertEqual(doc["permissions"], {})
        self.assertEqual(list(doc["jobs"]), ["native"])
        job = doc["jobs"]["native"]
        self.assertEqual(job["concurrency"], {"group": "watt-native-ci-develop-${{ matrix.platform }}",
                                              "cancel-in-progress": "true"})
        self.assertEqual(set(job), {"concurrency", "name", "if", "permissions", "strategy", "runs-on",
                                    "timeout-minutes", "env", "steps"})
        self.assertEqual(job["permissions"], {"contents": "read"})
        self.assertEqual(job["runs-on"], "${{ matrix.image }}")
        self.assertEqual(job["timeout-minutes"], "90")
        self.assertEqual(job["env"], {"GIT_TERMINAL_PROMPT": "0"})
        matrix = [dict(platform=p, image=row[0], arch=p.split("-")[1])
                  for p, row in native.PLATFORMS.items()]
        self.assertEqual(len(matrix), 6)
        self.assertEqual(job["strategy"], {"fail-fast": "false", "matrix": {"include": matrix}})
        self.assertEqual(job["if"].split(" && "), [
            "github.server_url == 'https://github.com'",
            "github.repository == 'sendanor/watt'", "github.repository_id == '1503826702'",
            "github.event.repository.id == 1503826702", "github.event.repository.visibility == 'public'",
            "toJSON(github.event.repository.private) == 'false'",
            "toJSON(github.event.repository.fork) == 'false'",
            "github.event_name == 'push'", "github.ref_type == 'branch'",
            "github.ref == 'refs/heads/develop'", "github.event.ref == github.ref",
            "toJSON(github.event.deleted) == 'false'", "toJSON(github.event.forced) == 'false'",
            "github.event.after == github.sha", "github.workflow_sha == github.sha",
            "github.workflow_ref == 'sendanor/watt/.github/workflows/ci.yml@refs/heads/develop'",
            "github.actor == github.triggering_actor", "github.run_attempt == '1'",
        ])
        runner = {"RUNNER_ENVIRONMENT": "${{ runner.environment }}"}
        self.assertEqual(job["steps"], [
            dict(name="Require a hosted runner and preserve fixture bytes", shell="bash", env=runner,
                 run='test "$RUNNER_ENVIRONMENT" = github-hosted\ngit config --global core.autocrlf false\n'),
            {"uses": "actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1",
             "with": {"ref": "${{ github.sha }}", "path": "source", "persist-credentials": "false"}},
            {"uses": "actions/setup-python@6d4fd22b20465ccc0f7354476588e8df7c9ca0e0",
             "with": {"python-version": "3.14.11", "architecture": "${{ matrix.arch }}"}},
            {"uses": "actions/setup-node@8fccf151e3ba8038c300f83b40c8fd1e94f9c5ce",
             "with": {"node-version": "24.24.0", "architecture": "${{ matrix.arch }}",
                      "package-manager-cache": "false"}},
            dict(name="Build the native CLI, run all four suites and smoke-test the binary",
                 env=dict(runner, CI_PLATFORM="${{ matrix.platform }}", CI_IMAGE="${{ matrix.image }}",
                          CI_MATRIX_SIZE="${{ strategy.job-total }}"),
                 run="python -I -B -X utf8 source/.github/ci/ci.py"),
        ])

    def test_policy_and_mutations(self):
        self.check_policy(FLOW)
        for old, new in [
            ("push:", "pull_request_target:"), ("push:", "workflow_run:"),
            ("push:", "workflow_dispatch:"), ("develop", "main"), ("permissions: {}", "permissions: write-all"),
            ("contents: read", "contents: read\n      id-token: write"),
            ("contents: read", "contents: read\n      contents: write"),
            ("persist-credentials: false", "persist-credentials: true"),
            ("ubuntu-24.04-arm", "self-hosted"), ("3d3c42e5", "aaaa0000"),
            ("8fccf151", "bbbb0000"), ("24.24.0", "24"),
            ("package-manager-cache: false", "package-manager-cache: true"),
            ("fail-fast: false", "fail-fast: true"), ("github.event.repository.fork", "false"),
            ("github.sha &&", "github.sha ||"), ("jobs:", "env: {BAD: '${{ secrets.TOKEN }}'}\njobs:"),
            ("steps:", "environment: github-release\n    steps:"),
            ("ci.py", "ci.py || true"), ("ci.py", "github_release.py"),
        ]:
            with self.subTest(old=old, new=new), self.assertRaises((AssertionError, ValueError)):
                self.check_policy(FLOW.replace(old, new, 1))


def fixture_names(suite, system):
    """Project the current d82 test modules independently of the workflow digests."""
    files = [("", suite + ".rs")]
    if suite == "cli":
        files.extend([("interleave::", "interleave/cli.rs"), ("threads_suite::", "threads/suite.rs"),
                      ("threads_targets::", "threads/targets.rs")])
    if suite == "environment":
        files.append(("", "threads/environment.rs"))
    names = []
    for prefix, filename in files:
        text = (ROOT / "tests" / filename).read_text("utf8")
        for cfg, name in re.findall(r'(?m)^(?:#\[cfg\((.+)\)\]\n)?#\[test\]\nfn (\w+)\(', text):
            if cfg not in ("", "unix", 'target_os = "linux"'):
                raise ValueError(f"review new condition {cfg}")
            if not cfg or system == "linux" or (system == "macos" and cfg == "unix"):
                names.append(prefix + name)
    return sorted(names)


class NativeFixture(unittest.TestCase):
    def setUp(self):
        self.enterContext(chdir(self.enterContext(tempfile.TemporaryDirectory())))
        for name in ("Cargo.lock", "Cargo.toml", "rust-toolchain.toml", "LICENSE", ci.WORKFLOW,
                     ".github/ci/ci.py", "scripts/release/platform_build.py"):
            dest = Path("source", name)
            dest.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(ROOT / name, dest)
        for name in ("examples/types/branches.watt", "tests/gc/shared/i31-cast.wat.txt"):
            dest = Path("source", name)
            dest.parent.mkdir(parents=True, exist_ok=True)
            dest.write_text("fixture")
        self.enterContext(patch.dict(os.environ, dict(
            GITHUB_ACTIONS="true", GITHUB_SHA=SOURCE, GITHUB_SERVER_URL="https://github.com", GITHUB_EVENT_NAME="push",
            GITHUB_REPOSITORY="sendanor/watt", GITHUB_REPOSITORY_ID="1503826702",
            GITHUB_REF="refs/heads/develop", GITHUB_REF_TYPE="branch",
            GITHUB_WORKFLOW_REF="sendanor/watt/.github/workflows/ci.yml@refs/heads/develop",
            GITHUB_WORKFLOW_SHA=SOURCE, GITHUB_ACTOR="writer", GITHUB_TRIGGERING_ACTOR="writer",
            GITHUB_RUN_ID="42", GITHUB_RUN_ATTEMPT="1", GITHUB_EVENT_PATH="event.json",
            GITHUB_STEP_SUMMARY="summary", RUNNER_ENVIRONMENT="github-hosted",
            WATT_BUILD_CACHE_DIR="stale", RUSTC_WRAPPER="override", CI_MATRIX_SIZE="6",
            NODE_OPTIONS="stale", NODE_PATH="stale")))
        self.event = dict(ref="refs/heads/develop", after=SOURCE, deleted=False, forced=False,
                          repository=dict(id=1503826702, full_name="sendanor/watt",
                                          private=False, fork=False, visibility="public"))
        Path("event.json").write_text(json.dumps(self.event))
        self.enterContext(patch.object(ci.platform, "python_version", return_value="3.14.11"))
        self.machine = self.enterContext(patch.object(ci.platform, "machine"))
        self.system = self.enterContext(patch.object(ci.platform, "system"))
        self.select("linux-x64")
        self.enterContext(patch.object(subprocess, "run", self.command))
        self.enterContext(redirect_stdout(io.StringIO()))
        self.fault = ""
        self.version = "0.1.0"
        self.tagged = False

    def select(self, key):
        self.key = key
        self.calls = []
        system, arch = key.split("-")
        self.target = native.PLATFORMS[key][1]
        self.machine.return_value = self.target.split("-")[0]
        self.system.return_value = dict(linux="Linux", macos="Darwin", windows="Windows")[system]
        os.environ.update(CI_PLATFORM=key, CI_IMAGE=native.PLATFORMS[key][0],
                          RUNNER_OS=dict(linux="Linux", macos="macOS", windows="Windows")[system],
                          RUNNER_ARCH=arch.upper(), GITHUB_STEP_SUMMARY=key + ".md")

    def command(self, args, **kwargs):
        def reply(stdout="", code=0, stderr=""):
            return subprocess.CompletedProcess(args, code, stdout, stderr)

        if args[0] == "git":
            return reply(SOURCE if args[1] == "rev-parse" else "")
        if args[0] == "node":
            self.assertEqual(args[1:], ("-p", "[process.versions.node, process.platform, process.arch].join(' ')"))
            self.assertNotIn("NODE_OPTIONS", os.environ)
            self.assertNotIn("NODE_PATH", os.environ)
            system, arch = self.key.split("-")
            host = dict(linux="linux", windows="win32", macos="darwin")[system]
            output = {"node-version": "24.23.0 linux x64", "node-arch": "24.24.0 linux arm64",
                      "node-platform": "24.24.0 darwin x64"}.get(self.fault, f"24.24.0 {host} {arch}")
            return reply(output + "\n", 1 if self.fault == "node-exit" else 0)
        if args[0] != "rustup":
            self.assertEqual(args[0].parent.name, "smoke" if self.tagged else "release")
            if args[1] == "--version":
                work = args[0].parents[1]
                if self.fault == "smoke-binary":
                    args[0].write_bytes(b"changed")
                if self.fault == "changed-harness":
                    next((args[0].parent / "deps").glob("cli-*")).write_bytes(b"changed")
                if self.fault == "swap":
                    next(work.glob("*.tar.gz")).write_bytes(b"replacement")
                if self.fault == "receipt":
                    (work / "cli" / "build.json").write_bytes(b"replaced")
                if self.fault == "staged":
                    (work / "cli" / args[0].name).write_bytes(b"changed")
                return reply(f"watt {self.version}")
            if args[1] == "test":
                return reply(PASSES if self.fault != "smoke" else "")
            if args[2] == "bad.wat":
                return reply("", 2, "type mismatch")
            if args[2] == "gc.wasm":
                return reply("", 2, DENIED)
            if args[1] == "build":
                (kwargs["cwd"] / args[-1]).write_bytes(b"fixture")
                return reply()
            self.assertEqual(args[2], "branches.wasm")
            return reply("42")

        self.assertNotIn("WATT_BUILD_CACHE_DIR", os.environ)
        self.assertNotIn("RUSTC_WRAPPER", os.environ)
        toolchain = "1.98.1-" + self.target
        if args[1] == "toolchain":
            self.assertEqual(args[2:4], ["install", toolchain])
            return reply()
        self.assertEqual(args[2], toolchain)
        if args[3] == "rustc":
            return reply(f"host: {self.target}\nrelease: 1.98.1")
        self.assertEqual(args[3], "cargo")
        self.assertEqual(args[5:7], ["--locked", "--release"])
        self.assertEqual(args[-4:-1], ["--target", self.target, "--target-dir"])
        path = args[-1] / self.target / "release" / native.executable(self.key)
        if args[4] == "build":
            self.assertTrue(kwargs["check"])
            self.assertEqual(args[7:9], ["--bin", "watt"])
            path.parent.mkdir(parents=True)
            (path.parent / "deps").mkdir()
            if self.fault == "stale":
                (path.parent / "deps" / ("cli-" + "0" * 16 + path.suffix)).write_bytes(stub(self.key))
            path.write_bytes(stub("windows-arm64" if self.fault == "arch" else self.key))
            return reply()
        self.assertEqual(args[7:9], ["--no-fail-fast", "--test"])
        suite = args[9]
        self.calls.append(suite)
        harness = path.parent / "deps" / (suite + "-" + "1" * 16 + path.suffix)
        if self.fault != "missing":
            harness.write_bytes(stub(self.key) + suite.encode())
        if self.fault == "ambiguous":
            harness.with_name(suite + "-" + "2" * 16 + path.suffix).write_bytes(stub(self.key))
        names = fixture_names(suite, self.key.split("-")[0])
        if self.fault == "binary":
            path.write_bytes(b"changed")
        if self.fault == "empty":
            names = []
        if self.fault == "renamed":
            names[0] = "different_case"
        if self.fault == "duplicate":
            names[0] = names[1]
        n = len(names)
        lines = f"\nrunning {n} tests\n" + "".join(f"test {name} ... ok\n" for name in names)
        if self.fault in ("FAILED", "ignored", "truncated"):
            lines = lines.replace("... ok", "... " + self.fault, 1)
        filtered = int(self.fault == "filter")
        result = f"test result: ok. {n} passed; 0 failed; 0 ignored; 0 measured; {filtered} filtered out; finished in 0.41s\n\n"
        return reply((lines + result).encode(), 1 if self.fault == suite else 0)


class NativeCI(NativeFixture):
    def test_six_manifests(self):
        for key in native.PLATFORMS:
            with self.subTest(key=key):
                self.select(key)
                with patch("package_cli.cli_archive", side_effect=AssertionError("archive in develop")):
                    ci.main()
                self.assertEqual(self.calls, ["cli", "ux", "disk", "environment"])
                text = Path(os.environ["GITHUB_STEP_SUMMARY"]).read_text("utf8")
                raw = text.split("```json\n")[1].split("```")[0].encode()
                self.assertIn(ci.digest(raw), text)
                doc = json.loads(raw)
                self.assertEqual(doc["kind"], "watt-native-test-v1")
                system, arch = key.split("-")
                host = dict(linux="linux", windows="win32", macos="darwin")[system]
                self.assertEqual(doc["node"], dict(version="24.24.0", platform=host, arch=arch))
                self.assertEqual(doc["workflow_sha"], SOURCE)
                self.assertEqual(doc["build"]["target"], self.target)
                self.assertEqual(doc["build"]["sha256"], ci.digest(stub(key)))
                self.assertEqual(doc["smoke"], "passed")
                self.assertEqual(set(doc["tests"]), set(ci.SUITES))
                for suite, result in doc["tests"].items():
                    self.assertEqual(result["harness_sha256"], ci.digest(stub(key) + suite.encode()))
                self.assertNotIn("archive", doc)
                self.assertNotIn("archive_sha256", doc)
                self.assertNotIn("seal", doc)

    def test_reject_node_before_install(self):
        with patch.object(ci, "install") as install:
            for failure in ("node-version", "node-arch", "node-platform", "node-exit"):
                self.fault = failure
                with self.subTest(failure=failure), self.assertRaises(ValueError):
                    ci.main()
                install.assert_not_called()
                self.assertFalse(Path(os.environ["GITHUB_STEP_SUMMARY"]).exists())

    def test_reject_redirected_executable(self):
        work = Path.cwd()
        binary = work / "watt"
        binary.write_bytes(stub(self.key))
        hashes = ci.check_cli(work, binary, self.key)
        alias = work / "watt-0"
        alias.hardlink_to(binary)
        self.assertEqual(ci.check_cli(work, alias, self.key), hashes)
        if os.name == "posix":
            link = work / "redirect"
            link.symlink_to(binary)
            with self.assertRaises(ValueError):
                ci.check_cli(work, link, self.key)

    def test_no_receipt_for_bad_inputs(self):
        for failure in ("arch", "binary", "smoke-binary", "changed-harness", "missing", "ambiguous", "stale",
                        "empty", "filter", "smoke", "renamed", "duplicate",
                        "FAILED", "ignored", "truncated", *ci.SUITES):
            self.fault = failure
            self.calls = []
            with self.subTest(failure=failure), self.assertRaises(ValueError):
                ci.main()
            if failure in ci.SUITES:
                self.assertEqual(tuple(self.calls), ci.SUITES)
            self.assertFalse(Path(os.environ["GITHUB_STEP_SUMMARY"]).exists())
        Path("source/Cargo.lock").write_text("different")
        with self.assertRaises(ValueError):
            ci.main()

    def test_reject_context_before_build(self):
        for key, bad in dict(GITHUB_REPOSITORY="another/watt", GITHUB_EVENT_NAME="pull_request",
                             GITHUB_REF="refs/heads/main", GITHUB_WORKFLOW_SHA="c" * 64,
                             GITHUB_TRIGGERING_ACTOR="other", GITHUB_RUN_ATTEMPT="2", CI_MATRIX_SIZE="5",
                             RUNNER_ENVIRONMENT="self-hosted", RUNNER_ARCH="ARM64").items():
            with patch.dict(os.environ, {key: bad}), self.subTest(key=key), self.assertRaises(ValueError):
                ci.main()
        with self.assertRaises(ValueError):
            Path("event.json").write_text(json.dumps(dict(self.event, inputs={})))
            ci.main()
        for key, bad in (("after", "a" * 64), ("deleted", True), ("forced", True),
                         ("fork", True), ("private", None), ("id", 1), ("visibility", "private")):
            target = self.event if key in self.event else self.event["repository"]
            with patch.dict(target, {key: bad}), self.subTest(key=key), self.assertRaises(ValueError):
                Path("event.json").write_text(json.dumps(self.event))
                ci.main()
        self.assertFalse(self.calls)


if __name__ == "__main__":
    unittest.main()
