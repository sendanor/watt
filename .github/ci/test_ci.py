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
import tomllib
import unittest
from unittest.mock import patch

import yaml

import ci
import platform_build as native
from test_platform import DENIED, PASSES, stub

ROOT = Path(__file__).resolve().parents[2]
SOURCE = "d" * 64
REF = "refs/tags/v0.1.12"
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
        self.assertEqual(set(doc), {"name", "run-name", "on", "permissions", "concurrency", "jobs"})
        self.assertEqual(doc["concurrency"], {"group": "watt-native-${{ github.sha }}",
                                              "cancel-in-progress": "false"})
        self.assertEqual(doc["run-name"], "Native checks for ${{ github.ref }}")
        self.assertEqual(doc["on"], {"push": {"tags": ["v0.1.[1-9]", "v0.1.[1-9][0-9]+"]}})
        self.assertEqual(doc["permissions"], {})
        self.assertEqual(list(doc["jobs"]), ["native"])
        job = doc["jobs"]["native"]
        self.assertEqual(job["concurrency"], {"group": "watt-tag-test-${{ github.ref_name }}-${{ matrix.platform }}",
                                              "cancel-in-progress": "false"})
        self.assertEqual(set(job), {"concurrency", "name", "if", "permissions", "strategy", "runs-on",
                                    "timeout-minutes", "env", "steps"})
        self.assertEqual(job["permissions"], {"contents": "read", "actions": "read", "checks": "read"})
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
            "github.event.repository.default_branch == 'develop'",
            "github.event_name == 'push'", "github.ref_type == 'tag'",
            "github.event.ref == github.ref", "toJSON(github.event.created) == 'true'",
            "github.event.before == '" + "0" * 64 + "'",
            "toJSON(github.event.deleted) == 'false'", "toJSON(github.event.forced) == 'false'",
            "github.event.after == github.sha", "github.workflow_sha == github.sha",
            "github.workflow_ref == format('sendanor/watt/.github/workflows/tag-test.yml@{0}', github.ref)",
            "github.actor == github.triggering_actor",
            "(github.run_attempt == '1' || (github.run_attempt == '2'", "github.actor_id == '905840'))",
            "github.event.sender.type == 'User'", "github.event.sender.login == github.actor",
            "format('{0}', github.event.sender.id) == github.actor_id",
        ])
        runner = {"RUNNER_ENVIRONMENT": "${{ runner.environment }}", "CI_CHECK_ID": "${{ job.check_run_id }}"}
        self.assertEqual(len(job["steps"]), 8)
        self.assertEqual(text.count("github.token"), 1)
        self.assertEqual(job["steps"][1:6], [
            {"uses": "actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1",
             "with": {"ref": "${{ github.sha }}", "path": "source",
                      "fetch-depth": "0", "persist-credentials": "false"}},
            {"uses": "actions/setup-python@6d4fd22b20465ccc0f7354476588e8df7c9ca0e0",
             "with": {"python-version": "3.14.11", "architecture": "${{ matrix.arch }}"}},
            {"uses": "actions/setup-node@8fccf151e3ba8038c300f83b40c8fd1e94f9c5ce",
             "with": {"node-version": "24.24.0", "architecture": "${{ matrix.arch }}",
                      "package-manager-cache": "false"}},
            dict(name="Verify repository tag rules", id="rules", **{"timeout-minutes": "4"},
                 env=dict(runner, ARTIFACT_POLICY="public-cli-7d-v1", RULES_READER="${{ github.token }}",
                          CI_PLATFORM="${{ matrix.platform }}", CI_IMAGE="${{ matrix.image }}",
                          CI_MATRIX_SIZE="${{ strategy.job-total }}"),
                 run="python -IBS source/.github/ci/tag_test.py --check-rules"),
            dict(name="Run native suites and smoke on the tagged develop commit", id="package",
                 env=dict(runner, ARTIFACT_POLICY="public-cli-7d-v1",
                          RULES_EVIDENCE="${{ steps.rules.outputs.evidence }}",
                          CI_PLATFORM="${{ matrix.platform }}", CI_IMAGE="${{ matrix.image }}",
                          CI_MATRIX_SIZE="${{ strategy.job-total }}"),
                 run="python -IBS source/.github/ci/tag_test.py"),
        ])

        # Pin the complete reviewed shell bodies, conditions and upload policy.
        self.assertEqual(ci.digest(text.encode()),
                         "3d87a578ee0e45d778f990d6032ace12c82abd1ed3d0a15f42364615ff22f311")

    def test_policy_and_mutations(self):
        self.check_policy(FLOW)
        for old, new in [
            ("push:", "pull_request_target:"), ("push:", "workflow_run:"),
            ("push:", "workflow_dispatch:"), ("push:", "pull_request:"),
            ("tags: [", "branches: [develop]\n    tags: ["), ("v0.1.[1-9]", "v*"),
            ("github.ref_type == 'tag'", "github.ref_type == 'branch'"),
            ("GITHUB_REF_PROTECTED", "GITHUB_REF"), ("github.ref_name", "github.actor"),
            ("cancel-in-progress: false", "cancel-in-progress: true"), ("github.workflow_sha", "github.sha"),
            ("github.actor_id", "github.event.sender.id"), ("public-cli-7d-v1", "public-cli-1d-v1"),
            ("overwrite: false", "overwrite: true"), ("retention-days: 7", "retention-days: 8"),
            ("archive: false", "archive: true"), ("tag-test.yml@{0}", "tag-test.yml@refs/heads/develop"),
            ("permissions: {}", "permissions: write-all"),
            ("github.token", "secrets.TOKEN"), ("--check-rules", "--trust-rules"),
            ("steps.rules.outputs.evidence", "github.token"),
            ("contents: read", "contents: read\n      id-token: write"),
            ("contents: read", "contents: read\n      contents: write"),
            ("persist-credentials: false", "persist-credentials: true"),
            ("fetch-depth: 0", "fetch-depth: 1"),
            ("ref: ${{ github.sha }}", "ref: develop"),
            ("ref: ${{ github.sha }}", "ref: ${{ github.ref }}"),
            ("ubuntu-24.04-arm", "self-hosted"), ("3d3c42e5", "aaaa0000"),
            ("8fccf151", "bbbb0000"), ("24.24.0", "24"),
            ("package-manager-cache: false", "package-manager-cache: true"),
            ("fail-fast: false", "fail-fast: true"), ("github.event.repository.fork", "false"),
            ("github.sha &&", "github.sha ||"), ("jobs:", "env: {BAD: '${{ secrets.TOKEN }}'}\njobs:"),
            ("steps:", "environment: github-release\n    steps:"),
            ("tag_test.py", "tag_test.py || true"), ("tag_test.py", "github_release.py"),
        ]:
            self.assertIn(old, FLOW)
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
            GITHUB_REF=REF, GITHUB_REF_NAME="v0.1.12", GITHUB_REF_TYPE="tag", GITHUB_REF_PROTECTED="true",
            GITHUB_ACTOR_ID="123", GITHUB_OUTPUT="outputs",
            GITHUB_WORKFLOW_REF=f"sendanor/watt/{ci.WORKFLOW}@{REF}",
            GITHUB_WORKFLOW_SHA=SOURCE, GITHUB_ACTOR="writer", GITHUB_TRIGGERING_ACTOR="writer",
            GITHUB_RUN_ID="42", GITHUB_RUN_ATTEMPT="1", GITHUB_EVENT_PATH="event.json",
            GITHUB_STEP_SUMMARY="summary", RUNNER_ENVIRONMENT="github-hosted",
            WATT_BUILD_CACHE_DIR="stale", RUSTC_WRAPPER="override", CI_MATRIX_SIZE="6",
            NODE_OPTIONS="stale", NODE_PATH="stale")))
        self.event = dict(ref=REF, after=SOURCE, deleted=False, forced=False,
                          before="0" * 64, created=True, sender={"login": "writer", "id": 123, "type": "User"},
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
        self.version = "0.1.12"
        self.lookups = 0
        for path in (".github/ci/tag_package.py", "scripts/release/package_cli.py",
                     ".github/ci/windows_native.py", ".github/ci/develop.py"):
            Path("source", path).write_bytes((ROOT / path).read_bytes())
        current = tomllib.loads(Path("source/Cargo.toml").read_text())["package"]["version"]
        for name in ("Cargo.toml", "Cargo.lock"):
            path = Path("source", name)
            prior = f'name = "watt"\nversion = "{current}"'.encode()
            self.assertEqual(path.read_bytes().count(prior), 1)
            path.write_bytes(path.read_bytes().replace(prior, prior.replace(current.encode(), self.version.encode())))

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
            self.assertEqual(args[0].parent.name, "smoke")
            if args[1] == "--version":
                work = args[0].parents[1]
                if self.fault == "smoke-binary":
                    args[0].write_bytes(b"changed")
                if self.fault == "changed-harness":
                    next((work / "target" / self.target / "release/deps").glob("cli-*")).write_bytes(b"changed")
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


if __name__ == "__main__":
    unittest.main()
