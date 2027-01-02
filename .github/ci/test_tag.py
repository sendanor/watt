"""Offline checks for the protected owner-tag packaging workflow."""

import gzip
import io
import json
import os
from pathlib import Path
import tarfile
import unittest
from unittest.mock import patch
import zipfile

import yaml
import windows_native as win

import ci
import tag_package as package
import tag_test as tag
import test_tag_test as event
import test_ci as fixtures

SOURCE = fixtures.SOURCE
REF = event.REF


class TagPolicy(unittest.TestCase):
    def test_upload_policy(self):
        doc = yaml.load(fixtures.FLOW, Loader=fixtures.Unique)
        steps = doc["jobs"]["native"]["steps"]
        gate = "success() && steps.package.outputs.retain == 'true'"
        self.assertNotIn("if", steps[-1])
        self.assertNotIn("vars.", fixtures.FLOW)
        self.assertEqual(steps[-2], {"if": gate,
            "name": "Store only this run's verified ZIP",
            "id": "upload", "uses": "actions/upload-artifact@cf430e030ddbb5b0abf93d22962f4752f3646cd9",
            "with": {"path": "verified/watt-ci-${{ github.ref_name }}-${{ github.run_id }}-"
                             "${{ github.run_attempt }}-${{ matrix.platform }}.zip",
                     "archive": "false", "overwrite": "false", "include-hidden-files": "false",
                     "if-no-files-found": "error", "retention-days": "7"}})


class Retained(event.TagFixture):
    def setUp(self):
        super().setUp()
        os.environ["ARTIFACT_POLICY"] = package.POLICY

    def assert_no_product(self):
        self.assertFalse(Path("verified").exists())
        self.assertFalse(Path("outputs").exists())
        summary = Path(os.environ["GITHUB_STEP_SUMMARY"])
        if summary.exists():
            self.assertNotIn("CASES_PASSED_AT_SHA", summary.read_text())


class Tagged(Retained):
    def test_no_branch_or_external_events(self):
        for ref in ("refs/heads/develop", "refs/heads/main", "refs/heads/v0.1.12", "refs/pull/1/merge"):
            event = dict(self.event, ref=ref)
            Path("event.json").write_text(json.dumps(event))
            with patch.dict(os.environ, GITHUB_REF=ref, GITHUB_REF_TYPE="branch",
                            GITHUB_REF_NAME=ref.split("/")[-1],
                            GITHUB_WORKFLOW_REF=f"sendanor/watt/{ci.WORKFLOW}@{ref}"), self.assertRaises(ValueError):
                tag.main()
        Path("event.json").write_text(json.dumps(self.event))
        for event in ("pull_request", "workflow_dispatch", "workflow_run", "repository_dispatch"):
            with patch.dict(os.environ, GITHUB_EVENT_NAME=event), self.assertRaises(ValueError):
                tag.main()
        self.assertEqual(self.lookups, 0)
        self.assertFalse(self.calls)

    def test_six_tested_archives(self):
        for key in ci.native.PLATFORMS:
            with self.subTest(key=key):
                self.select(key)
                Path("python.exe").write_bytes(fixtures.stub(key))
                self.lookups = 0
                os.environ["GITHUB_OUTPUT"] = key + ".output"
                tag.main()
                self.assertEqual(self.calls, [*ci.SUITES, "proof", "watt"]
                                 + (["source_tools"] if key in win.MACHINES else []))
                self.assertEqual(self.lookups, 2)
                path, = Path("verified").iterdir()
                self.assertEqual(path.name, f"watt-ci-v0.1.1-42-1-{key}.zip")
                self.assertEqual(Path(key + ".output").read_text(), f"sha256={ci.native.digest(path)}\nretain=true\n")
                with zipfile.ZipFile(path) as z:
                    name = f"watt-0.1.1-{key}.tar.gz"
                    self.assertEqual(z.namelist(), [name, "receipt.json", "SHA256SUMS"])
                    raw = z.read("receipt.json")
                    body = z.read(name)
                    sums = z.read("SHA256SUMS")
                self.assertEqual(sums, f"{ci.digest(raw)}  receipt.json\n{ci.digest(body)}  {name}\n".encode())
                receipt = json.loads(raw)
                self.assertIn(f"{path.stat().st_size} bytes", Path(key + ".md").read_text())
                self.assertEqual(receipt["retention"], "public-cli-7d-v1")
                self.assertEqual(receipt["kind"], "watt-tested-package-v3")
                self.assertEqual(receipt["workflow_sha256"], ci.digest(fixtures.FLOW.encode()))
                self.assertEqual(receipt["ref"], REF)
                self.assertEqual(receipt["archive_sha256"], ci.digest(body))
                self.assertIn(ci.digest(raw), Path(key + ".md").read_text())
                self.assertEqual(receipt["binary"]["sha256"], ci.digest(fixtures.stub(key)))
                self.assertEqual(receipt["smoke"], "passed")
                with tarfile.open(fileobj=io.BytesIO(body), mode="r:gz") as t:
                    members = [ci.native.executable(key), "LICENSE", "THIRD-PARTY-NOTICES.txt", "build.json"]
                    self.assertEqual(t.getnames(), [name[:-7] + "/" + m for m in members])
                    for item in t:
                        self.assertTrue(item.isfile())
                        self.assertEqual(ci.digest(t.extractfile(item).read()),
                                         receipt["members_sha256"][Path(item.name).name])
                Path("verified").rename(key)

    def test_denied_before_build(self):
        for suffix in ("0", "00", "01", "", "١", "-1", "1.0", "1-rc", "1+other", "1/x", "1\n"):
            with patch.dict(os.environ, GITHUB_REF="refs/tags/v0.1." + suffix), self.assertRaises(ValueError):
                tag.main()
        for key, bad in dict(GITHUB_REF_NAME="v0.1.13", GITHUB_REF_TYPE="branch",
                             GITHUB_ACTOR_ID="7", GITHUB_REF_PROTECTED="false",
                             GITHUB_ACTOR="", GITHUB_EVENT_NAME="pull_request_target", GITHUB_RUN_ATTEMPT="2",
                             GITHUB_WORKFLOW_REF="other", GITHUB_WORKFLOW_SHA="c" * 64).items():
            with patch.dict(os.environ, {key: bad}), self.subTest(key=key), self.assertRaises(ValueError):
                tag.main()
        for container, key, value in ((self.event, "inputs", {}), (self.event, "before", "b" * 64),
                                      (self.event, "created", 1),
                                      (self.event, "deleted", True), (self.event, "forced", True),
                                      (self.event["repository"], "fork", True), (self.event["sender"], "login", "bot"),
                                      (self.event["sender"], "type", "Bot"), (self.event["sender"], "id", 123.0)):
            with patch.dict(container, {key: value}), self.subTest(key=key), self.assertRaises(ValueError):
                Path("event.json").write_text(json.dumps(self.event))
                tag.main()
        Path("event.json").write_text(json.dumps(self.event))
        Path("source/Cargo.toml").write_text('[package]\nname = "watt"\nversion = "0.1.13"\n')
        with self.assertRaises(ValueError):
            tag.main()
        self.assertEqual(self.lookups, 0)
        self.assertFalse(self.calls)

    def test_reject_license_change(self):
        manifest = Path("source/Cargo.toml")
        original = manifest.read_text()
        for change in ('license = "FSL-1.1-MIT"', 'license = "MIT"\nlicense-file = "other"'):
            manifest.write_text(original.replace('license = "MIT"', change))
            with patch.dict(os.environ), self.assertRaisesRegex(ValueError, "MIT package"):
                tag.main()
        self.assertEqual(self.lookups, 0)
        self.assertFalse(self.calls)

    def test_reject_incomplete_or_extended_archive(self):
        real = package.package.cli_archive
        for change in (lambda b: b[:-8], lambda b: b + b"x", lambda b: b + gzip.compress(b""),
                       lambda b: gzip.compress(gzip.decompress(b) + bytes(512), mtime=0),
                       lambda b: b[:-8] + bytes(8)):
            def broken(path, *args):
                real(path, *args)
                path.write_bytes(change(path.read_bytes()))

            self.select("linux-x64")
            with patch.object(package.package, "cli_archive", broken), self.assertRaisesRegex(
                    ValueError, "archive|gzip"):
                tag.main()
            self.assertFalse(Path("verified").exists())
            self.assertFalse(Path("outputs").exists())

    def test_no_upload_on_failure(self):
        for failure in ("deleted", "lost", "annotated", "moved", "binary", "swap", "receipt", "staged",
                        "smoke", "smoke-binary", "missing", "ambiguous", "renamed", *ci.SUITES, "proof", "watt"):
            self.lookups = 0
            self.fault = failure
            with self.subTest(failure=failure), self.assertRaises(ValueError):
                tag.main()
            self.assert_no_product()


class NativeCI(Retained):
    def test_six_manifests(self):
        for key in ci.native.PLATFORMS:
            with self.subTest(key=key):
                self.select(key)
                Path("python.exe").write_bytes(fixtures.stub(key))
                tag.main()
                self.assertEqual(self.calls, [*ci.SUITES, "proof", "watt"]
                                 + (["source_tools"] if key in win.MACHINES else []))
                text = Path(os.environ["GITHUB_STEP_SUMMARY"]).read_text("utf8")
                raw = text.split("```json\n")[1].split("```")[0].encode()
                self.assertIn(ci.digest(raw), text)
                doc = json.loads(raw)
                self.assertEqual(doc["kind"], "watt-tested-package-v3")
                system, arch = key.split("-")
                host = dict(linux="linux", windows="win32", macos="darwin")[system]
                self.assertEqual(doc["node"], dict(version="24.24.0", platform=host, arch=arch))
                self.assertEqual(doc["workflow_sha"], SOURCE)
                self.assertEqual(doc["binary"]["target"], self.target)
                self.assertEqual(doc["binary"]["sha256"], ci.digest(fixtures.stub(key)))
                self.assertEqual(doc["smoke"], "passed")
                self.assertEqual(set(doc["suites"]), {*ci.SUITES, "proof"})
                for suite, result in doc["suites"].items():
                    self.assertEqual(result["harness_sha256"], ci.digest(fixtures.stub(key) + suite.encode()))
                self.assertEqual(doc["archive"], f"watt-{self.version}-{key}.tar.gz")
                self.assertRegex(doc["archive_sha256"], r"^[0-9a-f]{64}$")
                Path("verified").rename(key)
                self.assertNotIn("seal", doc)

    def test_reject_node_before_install(self):
        with patch.object(ci, "install") as install:
            for failure in ("node-version", "node-arch", "node-platform", "node-exit"):
                self.fault = failure
                with patch.dict(os.environ), self.subTest(failure=failure), self.assertRaises(ValueError):
                    tag.main()
                install.assert_not_called()
                self.assert_no_product()

    def test_reject_redirected_executable(self):
        work = Path.cwd()
        binary = work / "watt"
        binary.write_bytes(fixtures.stub(self.key))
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
                        "FAILED", "ignored", "truncated", *ci.SUITES, "proof", "watt"):
            self.fault = failure
            self.calls = []
            with patch.dict(os.environ), self.subTest(failure=failure), self.assertRaises(ValueError):
                tag.main()
            if failure in (*ci.SUITES, "proof", "watt"):
                self.assertEqual(tuple(self.calls), (*ci.SUITES, "proof", "watt"))
            self.assert_no_product()
        Path("source/Cargo.lock").write_text("[[package]]\nname=\"watt\"\nversion=\"0.1.1\"\n")
        with self.assertRaises(ValueError):
            tag.main()

    def test_reject_context_before_build(self):
        for key, bad in dict(GITHUB_REPOSITORY="another/watt", GITHUB_EVENT_NAME="pull_request",
                             GITHUB_REF="refs/heads/main", GITHUB_WORKFLOW_SHA="c" * 64,
                             GITHUB_TRIGGERING_ACTOR="other", GITHUB_RUN_ATTEMPT="2", CI_MATRIX_SIZE="5",
                             RUNNER_ENVIRONMENT="self-hosted", RUNNER_ARCH="ARM64").items():
            with patch.dict(os.environ, {key: bad}), self.subTest(key=key), self.assertRaises(ValueError):
                tag.main()
        with self.assertRaises(ValueError):
            Path("event.json").write_text(json.dumps(dict(self.event, inputs={})))
            tag.main()
        for key, bad in (("after", "a" * 64), ("deleted", True), ("forced", True),
                         ("fork", True), ("private", None), ("id", 1), ("visibility", "private")):
            target = self.event if key in self.event else self.event["repository"]
            with patch.dict(target, {key: bad}), self.subTest(key=key), self.assertRaises(ValueError):
                Path("event.json").write_text(json.dumps(self.event))
                tag.main()
        self.assertFalse(self.calls)


if __name__ == "__main__":
    unittest.main()
