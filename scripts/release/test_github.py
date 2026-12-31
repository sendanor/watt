"""Offline release protocol tests. No credentials or external requests."""

import base64
import hashlib
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import github_release as gh


VERSION = "0.1.0"
PIN = "a" * 64
TAG = "v" + VERSION
PACKAGE = "sendanor-watt-0.1.0.tgz"


class ReleaseTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.dist = Path(tmp.name)
        files = [PACKAGE, "SHA256SUMS", "MANIFEST.json"]
        for system in ("macos", "linux", "windows"):
            for cpu in ("arm64", "x64"):
                files.append(f"watt-0.1.0-{system}-{cpu}.tar.gz")
        for name in files:
            (self.dist / name).write_bytes(name.encode())
        self.repo = dict(id=1503826702, full_name="sendanor/watt", private=False)
        self.ref = dict(ref="refs/tags/" + TAG, object=dict(type="commit", sha=PIN))
        self.npm = dict(name="@sendanor/watt", version=VERSION, dist=dict(
            tarball="https://registry.npmjs.org/@sendanor/watt/-/watt-0.1.0.tgz",
            integrity="sha512-" + base64.b64encode(hashlib.sha512(PACKAGE.encode()).digest()).decode()))
        self.row = None
        self.extra = []
        self.writes = []
        mock = patch.object(gh, "request", side_effect=self.api)
        mock.start()
        self.addCleanup(mock.stop)

    def api(self, host, path, method="GET", body=None):
        if host == gh.REGISTRY:
            self.assertEqual((method, path), ("GET", "/@sendanor%2fwatt"))
            return {"name": "@sendanor/watt", "versions": {VERSION: self.npm}}
        root = "/repos/sendanor/watt"
        if method != "GET":
            self.writes.append(method)
        if host == gh.UPLOAD:
            self.assertEqual(method, "POST")
            name = path.split("?name=")[1]
            self.assertEqual(path, root + "/releases/77/assets?name=" + name)
            self.assertTrue(self.row["draft"])
            asset = dict(state="uploaded", uploader=dict(login="github-actions[bot]"),
                         name=name, size=len(body), digest="sha256:" + hashlib.sha256(body).hexdigest())
            self.row["assets"].append(asset)
            return asset
        self.assertEqual(host, gh.API)
        if method == "POST":
            self.assertEqual(path, root + "/releases")
            self.assertNotIn("target_commitish", body)
            self.assertTrue(body["draft"])
            self.assertIsNone(self.row)
            self.row = dict(body, id=77, published_at=None, assets=[],
                            author=dict(login="github-actions[bot]"), target_commitish="main")
            return self.row
        if method == "PATCH":
            self.assertEqual(path, root + "/releases/77")
            self.assertEqual(body, {"draft": False})
            self.row.update(draft=False, published_at="2026-01-01")
            return self.row
        self.assertEqual(method, "GET")
        if path == root:
            return self.repo
        if path == root + "/git/ref/tags/" + TAG:
            return self.ref
        if path == root + "/releases?per_page=100&page=1":
            return [{"tag_name": "old"}] * 100
        if path == root + "/releases?per_page=100&page=2":
            return ([self.row] if self.row else []) + self.extra
        self.assertEqual(path, root + "/releases/77")
        return self.row

    def phase(self, action):
        self.assertEqual(gh.publish(action, VERSION, PIN, self.dist), 77)

    def stopped(self, action):
        before = self.writes.copy()
        with self.assertRaises(ValueError):
            self.phase(action)
        self.assertEqual(before, self.writes)

    def test_exact_draft_and_published_are_idempotent(self):
        for action in ("draft", "draft", "finalize", "finalize", "draft"):
            self.phase(action)
        self.assertEqual(self.writes, ["POST"] * 10 + ["PATCH"])
        self.assertFalse(self.row["draft"])
        self.assertIn("FSL-1.1-MIT", self.row["body"])
        self.assertIn(PIN, self.row["body"])
        self.row["assets"][0]["size"] += 1
        self.stopped("finalize")

    def test_future_draft_and_finalization_require_every_npm_tarball(self):
        version = "0.1.1"
        for path in self.dist.iterdir():
            path.rename(self.dist / path.name.replace(VERSION, version))
        self.ref["ref"] = "refs/tags/v" + version
        assets = {name: filename.encode() for name,filename in gh.packages(version).items()}
        for name,filename in gh.packages(version).items():
            (self.dist / filename).write_bytes(assets[name])
        with patch(__name__ + ".TAG", "v" + version), patch.object(gh, "check_registry") as registry:
            registry.side_effect = ValueError("unapproved bootstrap")
            self.assertRaises(ValueError, gh.publish, "draft", version, PIN, self.dist)
            self.assertFalse(self.writes)
            registry.side_effect = None
            gh.publish("draft", version, PIN, self.dist)
            registry.assert_called_with(version, assets)
            self.assertEqual(len(self.row["assets"]), 15)
            registry.side_effect = ValueError("partial publication")
            self.assertRaises(ValueError, gh.publish, "finalize", version, PIN, self.dist)
            registry.assert_called_with(version, assets, complete=True)
            self.assertTrue(self.row["draft"])
            registry.side_effect = None
            gh.publish("finalize", version, PIN, self.dist)
            self.assertFalse(self.row["draft"])

    def test_ref_repository_and_files(self):
        self.stopped("finalize")
        for obj, key, wrong in ((self.repo, "id", 1), (self.repo, "private", True),
                                (self.ref, "ref", "refs/heads/main"),
                                (self.ref["object"], "type", "tag"),
                                (self.ref["object"], "sha", "b" * 64)):
            with patch.dict(obj, {key: wrong}):
                self.stopped("draft")
        (self.dist / ".secret").touch()
        self.stopped("draft")
        (self.dist / ".secret").unlink()
        (self.dist / PACKAGE).unlink()
        (self.dist / PACKAGE).symlink_to("SHA256SUMS")
        self.stopped("draft")

    def test_existing_draft_is_never_repaired(self):
        self.phase("draft")
        assets = self.row["assets"]
        first = assets[0]
        for obj, changes in (
            (self.row, {"assets": assets[1:]}),
            (self.row, {"assets": assets + [first]}),
            (self.row, {"assets": [first] + assets[:-1]}),
            (self.row, {"name": "other"}), (self.row, {"body": "other"}),
            (self.row, {"author": {"login": "other"}}),
            (self.row, {"prerelease": True}), (self.row, {"published_at": "yesterday"}),
            (first, {"state": "starter"}), (first, {"digest": "sha256:f"}),
            (first, {"size": 1}), (first, {"name": "other"}),
            (first, {"uploader": {"login": "other"}}),
        ):
            with self.subTest(changes=changes), patch.dict(obj, changes):
                self.stopped("draft")
                self.stopped("finalize")
        self.extra.append({"tag_name": TAG, "id": 88})
        self.stopped("draft")

    def test_public_npm_and_ref_recheck(self):
        self.phase("draft")
        for obj, changes in ((self.npm, {"name": "other"}), (self.npm, {"version": "0.1.1"}),
                             (self.npm["dist"], {"tarball": "https://example.invalid/"}),
                             (self.npm["dist"], {"integrity": "sha512-wrong"})):
            with patch.dict(obj, changes):
                self.stopped("finalize")

        def move_tag(host, *args):
            if host == gh.REGISTRY:
                self.ref["object"]["sha"] = "c" * 64
            return self.api(host, *args)

        with patch.object(gh, "request", side_effect=move_tag):
            self.stopped("finalize")

    def test_interrupted_upload_blocks_retry(self):
        def interrupt(host, *args):
            if host == gh.UPLOAD and len(self.row["assets"]) == 2:
                raise TimeoutError
            return self.api(host, *args)

        with patch.object(gh, "request", side_effect=interrupt), self.assertRaises(TimeoutError):
            self.phase("draft")
        self.stopped("draft")
        self.stopped("finalize")


class TransportTests(unittest.TestCase):
    @patch.dict("os.environ", {"GH_TOKEN": "dummy"}, clear=True)
    @patch("http.client.HTTPSConnection")
    def test_registry_anonymous_and_redirects_refused(self, https):
        conn = https.return_value
        response = conn.getresponse.return_value
        response.status = 302
        for host, path in ((gh.REGISTRY, "/@sendanor%2fwatt"), (gh.API, gh.ROOT)):
            with self.assertRaises(ValueError):
                gh.request(host, path)
            self.assertEqual("Authorization" in conn.request.call_args.kwargs["headers"],
                             host == gh.API)
        with self.assertRaises(ValueError):
            gh.request("example.invalid", gh.ROOT)
        self.assertEqual(https.call_count, 2)


if __name__ == "__main__":
    unittest.main()
