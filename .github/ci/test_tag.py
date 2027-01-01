"""Offline checks for the inactive owner-tag packaging workflow."""

import gzip
import io
import json
import os
from pathlib import Path
import subprocess
import tarfile
import tomllib
import unittest
from unittest.mock import patch
import zipfile

import yaml

import ci
import tag_package as tag
import test_ci as fixtures

SOURCE = fixtures.SOURCE
REF = "refs/tags/v0.1.12"
TEMPLATE = Path(__file__).with_name("package-tags.yml")


class TagPolicy(unittest.TestCase):
    def test_isolated_template(self):
        self.assertFalse((fixtures.ROOT / tag.WORKFLOW).exists())
        template = yaml.load(TEMPLATE.read_text(), Loader=fixtures.Unique)
        develop = yaml.load(fixtures.FLOW, Loader=fixtures.Unique)["jobs"]["native"]
        self.assertEqual(template["on"], {"push": {"tags": ["v0.1.[1-9]", "v0.1.[1-9][0-9]+"]}})
        self.assertEqual(template["permissions"], {})
        self.assertEqual(list(template["jobs"]), ["native"])
        job = template["jobs"]["native"]
        self.assertEqual(set(job), set(develop))
        for key in ("permissions", "runs-on", "timeout-minutes", "strategy"):
            self.assertEqual(job[key], develop[key])
        self.assertEqual(job["env"], dict(develop["env"], CI_APPROVAL="${{ vars.WATT_CI_PACKAGE_APPROVAL }}"))
        conditions = job["if"].split(" && ")
        self.assertEqual(conditions[:7], develop["if"].split(" && ")[:7])
        self.assertIn("github.ref_protected", conditions)
        self.assertIn("toJSON(github.event.created) == 'true'", conditions)
        self.assertNotIn("||", job["if"])
        steps = job["steps"]
        self.assertEqual(len(steps), 7)
        self.assertEqual(steps[1:4], develop["steps"][1:4])
        self.assertEqual(steps[4], dict(develop["steps"][4], id="package",
                                      name="Test the tagged CLI and verify the package",
                                      run="python -I -B -X utf8 source/.github/ci/tag_package.py"))
        self.assertEqual(steps[5], {
            "name": "Store only this run's verified ZIP",
            "id": "upload", "uses": "actions/upload-artifact@cf430e030ddbb5b0abf93d22962f4752f3646cd9",
            "with": {"path": "verified/watt-ci-${{ github.ref_name }}-${{ github.run_id }}-"
                             "${{ github.run_attempt }}-${{ matrix.platform }}.zip",
                     "archive": "false", "overwrite": "false", "include-hidden-files": "false",
                     "if-no-files-found": "error", "retention-days": "1"}})
        # Re-review the entire inactive workflow, including shell commands,
        # expressions, dependencies and upload paths, before activation.
        self.assertEqual(ci.native.digest(TEMPLATE),
                         "29302450c413296875ccff7a46bfc627aaa2fcdcf4a23e57f397f84276f459d8")


class Tagged(fixtures.NativeFixture):
    def setUp(self):
        super().setUp()
        self.version = "0.1.12"
        self.tagged = True
        self.lookups = 0
        self.event.update(ref=REF, before="0" * 64, created=True,
                          sender={"login": "writer", "id": 123, "type": "User"})
        Path("event.json").write_text(json.dumps(self.event))
        os.environ.update(GITHUB_REF=REF, GITHUB_REF_NAME="v0.1.12", GITHUB_REF_TYPE="tag",
                          GITHUB_REF_PROTECTED="true",
                          GITHUB_WORKFLOW_REF=f"sendanor/watt/{tag.WORKFLOW}@{REF}",
                          GITHUB_ACTOR_ID="123", CI_APPROVAL=f"{REF}@{SOURCE}:123:writer",
                          GITHUB_OUTPUT="outputs")
        Path("source", tag.WORKFLOW).write_bytes(TEMPLATE.read_bytes())
        for path in (".github/ci/tag_package.py", "scripts/release/package_cli.py"):
            Path("source", path).write_bytes((fixtures.ROOT / path).read_bytes())
        current = tomllib.loads(Path("source/Cargo.toml").read_text())["package"]["version"]
        for name in ("Cargo.toml", "Cargo.lock"):
            path = Path("source", name)
            prior = f'name = "watt"\nversion = "{current}"'.encode()
            self.assertEqual(path.read_bytes().count(prior), 1)
            path.write_bytes(path.read_bytes().replace(prior, prior.replace(current.encode(), self.version.encode())))

    def command(self, args, **kwargs):
        if args[:2] == ("git", "ls-remote"):
            self.assertEqual(args[2:], ("--refs", "--exit-code", tag.REMOTE, tag.MAIN, REF))
            self.lookups += 1
            main = "e" * 64 if self.fault == "main" else SOURCE
            stale = self.fault == "moved" and self.lookups == 2
            oid = "a" * 64 if self.fault == "annotated" or stale else SOURCE
            lines = f"{main}\t{tag.MAIN}\n{oid}\t{REF}\n"
            return subprocess.CompletedProcess(args, 0, lines, "")
        return super().command(args, **kwargs)

    def test_six_tested_archives(self):
        for key in ci.native.PLATFORMS:
            with self.subTest(key=key):
                self.select(key)
                self.lookups = 0
                os.environ["GITHUB_OUTPUT"] = key + ".output"
                tag.main()
                self.assertEqual(self.calls, list(ci.SUITES))
                self.assertEqual(self.lookups, 2)
                path, = Path("verified").iterdir()
                self.assertEqual(path.name, f"watt-ci-v0.1.12-42-1-{key}.zip")
                self.assertEqual(Path(key + ".output").read_text(), f"sha256={ci.native.digest(path)}\n")
                with zipfile.ZipFile(path) as z:
                    name = f"watt-0.1.12-{key}.tar.gz"
                    self.assertEqual(z.namelist(), [name, "receipt.json", "SHA256SUMS"])
                    raw = z.read("receipt.json")
                    body = z.read(name)
                    sums = z.read("SHA256SUMS")
                self.assertEqual(sums, f"{ci.digest(raw)}  receipt.json\n{ci.digest(body)}  {name}\n".encode())
                receipt = json.loads(raw)
                self.assertEqual(receipt["kind"], "watt-tag-package-v1")
                self.assertEqual(receipt["workflow_sha256"], ci.native.digest(TEMPLATE))
                self.assertEqual(receipt["ref"], REF)
                self.assertEqual(receipt["archive_sha256"], ci.digest(body))
                self.assertIn(ci.digest(raw), Path(key + ".md").read_text())
                self.assertEqual(receipt["build"]["sha256"], ci.digest(fixtures.stub(key)))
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
                             CI_APPROVAL="", GITHUB_EVENT_NAME="pull_request_target", GITHUB_RUN_ATTEMPT="2",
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
            with self.assertRaisesRegex(ValueError, "MIT package"):
                tag.main()
        self.assertEqual(self.lookups, 0)
        self.assertFalse(self.calls)

    def test_reject_incomplete_or_extended_archive(self):
        real = tag.package.cli_archive
        for change in (lambda b: b[:-8], lambda b: b + b"x", lambda b: b + gzip.compress(b""),
                       lambda b: gzip.compress(gzip.decompress(b) + bytes(512), mtime=0),
                       lambda b: b[:-8] + bytes(8)):
            def broken(path, *args):
                real(path, *args)
                path.write_bytes(change(path.read_bytes()))

            self.select("linux-x64")
            with patch.object(tag.package, "cli_archive", broken), self.assertRaisesRegex(
                    ValueError, "archive|gzip"):
                tag.main()
            self.assertFalse(Path("verified").exists())
            self.assertFalse(Path("outputs").exists())

    def test_no_upload_on_failure(self):
        for failure in ("main", "annotated", "moved", "binary", "swap", "receipt", "staged",
                        "smoke", "smoke-binary", "missing", "ambiguous", "renamed", *ci.SUITES):
            self.lookups = 0
            self.fault = failure
            with self.subTest(failure=failure), self.assertRaises(ValueError):
                tag.main()
            self.assertFalse(Path("verified").exists())
            self.assertFalse(Path("outputs").exists())
            self.assertFalse(Path(os.environ["GITHUB_STEP_SUMMARY"]).exists())


if __name__ == "__main__":
    unittest.main()
