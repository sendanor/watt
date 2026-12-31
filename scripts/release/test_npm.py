"""Offline publication policy tests. No npm invocation or registry traffic."""

import base64
import hashlib
import io
import json
import os
from pathlib import Path
import subprocess
import tarfile
import tempfile
import unittest
from unittest.mock import patch

import npm_release as release


class Publication(unittest.TestCase):
    def setUp(self):
        env = dict(release.CONTEXT, PATH="/unused", GITHUB_TOKEN="excluded",
                   GITHUB_SHA="a" * 40, GITHUB_RUN_ID="1", GITHUB_RUN_ATTEMPT="1",
                   GITHUB_REPOSITORY_ID="2", GITHUB_REPOSITORY_OWNER_ID="3")
        env[release.OIDC[0]] = "https://example.actions.githubusercontent.com/test"
        env[release.OIDC[1]] = "fixture"
        self.enterContext(patch.dict(os.environ, env, clear=True))
        self.get = self.enterContext(patch.object(release, "registry_get"))
        self.tool = self.enterContext(patch.object(subprocess, "check_output",
                                                   side_effect=["v24.24.0", "11.21.3"]))
        self.command = self.enterContext(patch.object(subprocess, "run"))
        self.enterContext(patch("builtins.print"))
        self.file = Path(self.enterContext(tempfile.TemporaryDirectory())) / "release.tgz"
        self.version = "0.1.1"
        self.initial = {release.BOOTSTRAP: {"dist": {"integrity": release.OWNER_SRI}}}
        self.pack()

    def pack(self, **overrides):
        manifest = dict(name=release.PACKAGE, version=self.version, license="MIT",
                        os=["linux"], cpu=["x64"], libc=["glibc"], bin={"watt": "bin/watt"},
                        description="", files=[], repository={
                            "type": "git", "url": "git+https://github.com/sendanor/watt.git"},
                        wattSource={"nativeSha256": hashlib.sha256(b"x").hexdigest()})
        manifest.update(overrides)
        with tarfile.open(self.file, "w:gz") as tgz:
            for name in ("package.json", "bin/watt", "native/watt", "README.md",
                         "LICENSE", "THIRD-PARTY-NOTICES.txt"):
                content = json.dumps(manifest).encode() if name == "package.json" else b"x"
                entry = tarfile.TarInfo("package/" + name)
                entry.size = len(content)
                tgz.addfile(entry, io.BytesIO(content))
        self.data = self.file.read_bytes()
        self.digest = hashlib.sha256(self.data).hexdigest()

    def metadata(self, existing=False, **overrides):
        versions = dict(self.initial)
        if existing:
            dist = {"tarball": release.REGISTRY + "@sendanor/watt/-/watt-0.1.1.tgz",
                    "integrity": "sha512-" + base64.b64encode(hashlib.sha512(self.data).digest()).decode()}
            dist.update(overrides)
            versions[self.version] = dict(name=release.PACKAGE, version=self.version, dist=dist)
        return json.dumps(dict(name=release.PACKAGE, versions=versions)).encode()

    def invoke(self):
        release.publish(self.version, self.file, self.digest)

    def test_isolated_oidc_command(self):
        self.get.side_effect = [self.metadata(), self.metadata(True), self.data]
        self.invoke()
        self.command.assert_called_once()
        args, kwargs = self.command.call_args
        self.assertEqual(args[0], ["npm", "publish", "./release.tgz", "--ignore-scripts",
                                   "--provenance", "--access=public",
                                   "--registry=https://registry.npmjs.org/", "--fetch-retries=0"])
        env = kwargs["env"]
        self.assertNotIn("GITHUB_TOKEN", env)
        self.assertEqual(env[release.OIDC[1]], "fixture")
        self.assertEqual(env["HOME"], str(kwargs["cwd"]))
        self.assertFalse(kwargs["cwd"].exists())

    def test_repeat(self):
        self.get.side_effect = [self.metadata(True), self.data]
        self.invoke()
        self.command.assert_not_called()

    def test_collision_and_bootstrap(self):
        for response in ([self.metadata(True, integrity="wrong")],
                         [self.metadata(True, tarball="https://example.invalid/")],
                         [self.metadata(True), b"changed"]):
            self.get.side_effect = response
            self.assertRaises(ValueError, self.invoke)
        self.initial = {}
        self.get.side_effect = [self.metadata()]
        self.assertRaises(ValueError, self.invoke)
        self.version = "0.1.0"
        self.assertRaises(ValueError, self.invoke)
        self.command.assert_not_called()

    def test_configuration(self):
        for key in (*release.CONTEXT, *release.OIDC, "NPM_TOKEN", "NODE_AUTH_TOKEN",
                    "NPM_ID_TOKEN", "npm_config_registry", "NODE_OPTIONS"):
            with self.subTest(key=key), patch.dict(os.environ, {key: ""}):
                self.assertRaises(ValueError, self.invoke)
        self.get.assert_not_called()
        self.command.assert_not_called()

    def test_input(self):
        self.digest = "0" * 64
        self.assertRaises(ValueError, self.invoke)
        for override in (dict(name="watt"), dict(cpu=["arm64"]), dict(scripts={}),
                         dict(publishConfig={}), dict(repository={}), dict(version="0.1.0")):
            self.pack(**override)
            self.assertRaises(ValueError, self.invoke)
        self.get.assert_not_called()
        self.command.assert_not_called()

    def test_cli_failure_no_fallback(self):
        self.get.side_effect = [self.metadata()]
        self.command.side_effect = subprocess.CalledProcessError(1, ["npm"])
        self.assertRaises(subprocess.CalledProcessError, self.invoke)
        self.command.assert_called_once()


if __name__ == "__main__":
    unittest.main()
