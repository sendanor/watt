"""Offline publication policy tests. No npm invocation or registry traffic."""

import base64
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import control
import npm_release as release


def sri(data):
    return "sha512-" + base64.b64encode(hashlib.sha512(data).digest()).decode()


def record(name, version, integrity):
    return dict(name=name, version=version, dist=dict(
        tarball=release.REGISTRY + release.tarball_path(name, version), integrity=integrity))


class Publication(unittest.TestCase):
    def setUp(self):
        env = dict(release.CONTEXT, PATH="/unused", GITHUB_TOKEN="excluded",
                   GITHUB_SHA="a" * 64, GITHUB_RUN_ID="1", GITHUB_RUN_ATTEMPT="1",
                   GITHUB_REPOSITORY_ID="2", GITHUB_REPOSITORY_OWNER_ID="3")
        env[release.OIDC[0]] = "https://example.actions.githubusercontent.com/test"
        env[release.OIDC[1]] = "fixture"
        self.enterContext(patch.dict(os.environ, env, clear=True))
        self.get = self.enterContext(patch.object(release, "registry_get", side_effect=self.registry))
        self.enterContext(patch.object(subprocess, "check_output",
                                       side_effect=lambda argv, **_: {"node":"v24.24.0", "npm":"11.21.3"}[argv[0]]))
        self.command = self.enterContext(patch.object(subprocess, "run", side_effect=self.write))
        self.enterContext(patch("builtins.print"))
        self.dist = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.version = "0.1.1"
        self.enterContext(patch.object(control, "VERSION", self.version))
        # Package tests exercise actual manifests and tar headers. Here bytes
        # are unique labels so the mock can identify each publish operation.
        self.verify = self.enterContext(patch.object(control, "verify"))
        self.assets = {}
        self.paths = release.packages(self.version)
        self.natives = [name for name in self.paths if name != release.PACKAGE]
        self.pins = {name: ("0.1.0", sri(name.encode())) for name in self.natives}
        self.enterContext(patch.dict(release.NATIVE_BOOTSTRAPS, self.pins))
        self.versions = {}
        self.writes = []
        self.bytes = {}
        sums = []
        for name, file in self.paths.items():
            first, digest = self.pins.get(name, ("0.1.0", release.OWNER_SRI))
            self.versions[name] = {first: record(name, first, digest)}
            data = self.assets[name] = file.encode()
            (self.dist / file).write_bytes(data)
            sums.append(f"{hashlib.sha256(data).hexdigest()}  {file}\n")
        checksums = "".join(sorted(sums)).encode()
        (self.dist / "SHA256SUMS").write_bytes(checksums)
        self.seal = hashlib.sha256(checksums).hexdigest()

    def registry(self, path, limit):
        if path in self.bytes:
            return self.bytes[path]
        name = path.replace("%2f", "/")
        return json.dumps(dict(name=name, versions=self.versions[name])).encode()

    def register(self, name):
        self.versions[name][self.version] = record(name, self.version, sri(self.assets[name]))
        self.bytes[release.tarball_path(name, self.version)] = self.assets[name]

    def write(self, args, **kwargs):
        data = (kwargs["cwd"] / "release.tgz").read_bytes()
        name = next(k for k, v in self.assets.items() if v == data)
        self.assertNotIn(self.version, self.versions[name])
        self.register(name)
        self.writes.append(name)

    def invoke(self):
        release.publish(self.version, self.dist, self.seal)

    def test_isolated_oidc_command_and_repeat(self):
        self.invoke()
        self.verify.assert_called_once_with(self.dist, self.seal)
        self.assertEqual(self.writes, self.natives + [release.PACKAGE])
        self.invoke()
        self.assertEqual(self.command.call_count, 7)
        for args, kwargs in self.command.call_args_list:
            self.assertEqual(args[0], ["npm", "publish", "./release.tgz", "--ignore-scripts",
                                       "--provenance", "--access=public",
                                       "--registry=https://registry.npmjs.org/", "--fetch-retries=0"])
            env = kwargs["env"]
            self.assertNotIn("GITHUB_TOKEN", env)
            self.assertEqual(env[release.OIDC[1]], "fixture")
            self.assertEqual(env["HOME"], str(kwargs["cwd"]))
            self.assertFalse(kwargs["cwd"].exists())

    def test_manual_native_bootstrap_can_be_the_release_version(self):
        for name in self.natives:
            self.register(name)
            release.NATIVE_BOOTSTRAPS[name] = self.version, sri(self.assets[name])
        self.invoke()
        self.assertEqual(self.writes, [release.PACKAGE])

    def test_all_names_preflight_before_writes(self):
        name = self.natives[-1]
        with patch.dict(release.NATIVE_BOOTSTRAPS, {}, clear=True):
            self.assertRaises(ValueError, self.invoke)
        for key in (name, release.PACKAGE):
            with patch.dict(self.versions[key], {}, clear=True):
                self.assertRaises(ValueError, self.invoke)
            with patch.dict(self.versions[key], {"0.1.2": {}}):
                self.assertRaises(ValueError, self.invoke)
        self.register(name)
        dist = self.versions[name][self.version]["dist"]
        for change in (dict(integrity="wrong"), dict(tarball="https://example.invalid/")):
            with patch.dict(dist, change):
                self.assertRaises(ValueError, self.invoke)
        with patch.dict(self.bytes, {release.tarball_path(name, self.version): b"changed"}):
            self.assertRaises(ValueError, self.invoke)
        self.register(release.PACKAGE)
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
        self.assertRaises(ValueError, release.publish, "0.1.0", self.dist, self.seal)
        self.assertRaises(ValueError, release.publish, self.version, self.dist, "0" * 64)
        for name, path in self.paths.items():
            (self.dist / path).write_bytes(b"changed")
            self.assertRaises(ValueError, self.invoke)
            (self.dist / path).write_bytes(self.assets[name])
        self.get.assert_not_called()
        self.command.assert_not_called()

    def test_interruption_no_fallback_and_exact_resume(self):
        def stop(args, **kwargs):
            if len(self.writes) == 2:
                raise subprocess.CalledProcessError(1, ["npm"])
            self.write(args, **kwargs)
        self.command.side_effect = stop
        self.assertRaises(subprocess.CalledProcessError, self.invoke)
        self.assertEqual(self.writes, self.natives[:2])
        self.assertEqual(self.command.call_count, 3)
        self.command.side_effect = self.write
        self.invoke()
        self.assertEqual(self.writes, self.natives + [release.PACKAGE])

    def test_missing_native_readback_blocks_launcher(self):
        self.command.side_effect = None
        self.assertRaises(ValueError, self.invoke)
        self.command.assert_called_once()
        self.assertRaises(ValueError, release.check_registry, self.version, self.assets, True)


if __name__ == "__main__":
    unittest.main()
