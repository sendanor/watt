"""Offline admission, inventory and receipt tests for the Windows diagnostic."""
from contextlib import chdir, redirect_stdout
import io
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import yaml

import ci
from test_ci import Unique, fixture_names, stub
import windows_native as win


def dispatch(key):
    sha = "a" * 64
    env = dict(GITHUB_SERVER_URL="https://github.com", GITHUB_ACTIONS="true",
               GITHUB_EVENT_NAME="workflow_dispatch", GITHUB_REF_TYPE="branch",
               GITHUB_REF="refs/heads/develop", GITHUB_REF_NAME="develop",
               GITHUB_REPOSITORY="sendanor/watt", GITHUB_REPOSITORY_ID="1503826702",
               GITHUB_WORKFLOW_REF=f"sendanor/watt/{win.WORKFLOW}@refs/heads/develop",
               GITHUB_SHA=sha, GITHUB_WORKFLOW_SHA=sha, GITHUB_ACTOR="owner",
               GITHUB_TRIGGERING_ACTOR="owner", GITHUB_ACTOR_ID="124", GITHUB_RUN_ID="212",
               GITHUB_RUN_NUMBER="1", GITHUB_RUN_ATTEMPT="1", CI_COUNT="2",
               CI_PLATFORM=key, CI_IMAGE=ci.native.PLATFORMS[key][0],
               RUNNER_ENVIRONMENT="github-hosted", RUNNER_ARCH=key.split("-")[1].upper(),
               RUNNER_OS="Windows", GITHUB_STEP_SUMMARY="summary", GITHUB_EVENT_PATH="event.json")
    event = dict(sender=dict(id=124, login="owner", type="User"), ref="develop",
                 inputs=dict(control=sha), repository=dict(id=1503826702, full_name="sendanor/watt",
                 private=False, fork=False, visibility="public", default_branch="develop"))
    return env, event


class Policy(unittest.TestCase):
    def test_exact_workflow(self):
        raw = (win.CONTROL / win.WORKFLOW).read_bytes()
        doc = yaml.load(raw, Loader=Unique)
        self.assertEqual(win.sha(raw), "3dccf6e92272dfe97b77b6e1934b920854e6ef462b311756bd9caad3141a00c5")
        self.assertEqual(list(doc["on"]), ["workflow_dispatch"])
        self.assertEqual(doc["permissions"], {})
        self.assertEqual(list(doc["jobs"]), ["verify"])
        job = doc["jobs"]["verify"]
        self.assertEqual(job["permissions"], {"contents": "read"})
        self.assertEqual(job["strategy"]["fail-fast"], "false")
        self.assertEqual(job["strategy"]["matrix"]["include"], [
            dict(platform=k, image=ci.native.PLATFORMS[k][0], arch=k.split("-")[1]) for k in win.MACHINES])
        for step in job["steps"]:
            if "uses" in step:
                self.assertRegex(step["uses"], r"^actions/(checkout|setup-python|setup-node)@[0-9a-f]{40}$")
            if "checkout@" in step.get("uses", ""):
                self.assertEqual(step["with"]["persist-credentials"], "false")
        self.assertEqual(job["steps"][2]["with"]["ref"], win.BASE)
        delta = (win.CONTROL / ".github/ci/windows-33504656.patch").read_bytes()
        self.assertEqual(win.sha(b"".join((x or b" ") + b"\n" for x in delta.splitlines())), win.PATCH)

    def test_admission(self):
        for key in win.MACHINES:
            env, event = dispatch(key)
            self.assertEqual(win.admit(env, event), (env["GITHUB_SHA"], key))
            for var in env.keys() - {"GITHUB_STEP_SUMMARY", "GITHUB_EVENT_PATH", "CI_IMAGE"}:
                with self.subTest(var=var), self.assertRaises(ValueError):
                    win.admit(env | {var: "bad"}, event)
            for name in ("push", "workflow_run", "pull_request", "pull_request_target"):
                with self.assertRaises(ValueError):
                    win.admit(env | {"GITHUB_EVENT_NAME": name}, event)
            for section, field, value in [
                ("inputs", "control", "A"*64), ("repository", "fork", True),
                ("repository", "private", True), ("repository", "id", "1503826702"),
                ("repository", "default_branch", "main"), ("sender", "type", "Bot"),
                ("sender", "id", True), ("sender", "login", "other"),
            ]:
                with self.assertRaises(ValueError):
                    win.admit(env, event | {section: event[section] | {field: value}})

    def test_results(self):
        def text(value):
            return f"running 1 test\ntest example ... ok\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; {value} filtered out; finished in 1.01s\n".encode()
        pin = win.sha(b"example\n")
        self.assertEqual(win.results(text(1), 1, pin, False)["filtered"], 1)
        for bad in [text(1), text(0).replace(b"example", b"other"), text(0) * 2,
                    text(0).replace(b"ok", b"FAILED"), text(0).replace(b"0 ignored", b"1 ignored")]:
            with self.assertRaises(ValueError):
                win.results(bad, 1, pin, True)


class EntryPoint(unittest.TestCase):
    def exercise(self, key, failed):
        env, event = dispatch(key)
        host = ci.native.PLATFORMS[key][1]
        seen = []

        def command(args, **kwargs):
            self.assertEqual(args[:3], ["rustup", "run", "1.98.1-" + host])
            self.assertEqual(args[3], "cargo")
            work = Path(args[args.index("--target-dir") + 1])
            release = work / host / "release"
            deps = release / "deps"
            self.assertEqual(args[5:7], ["--locked", "--release"])
            self.assertEqual(args[args.index("--target")+1], host)
            self.assertNotIn("NODE_OPTIONS", os.environ)
            if args[4] == "build":
                deps.mkdir(parents=True)
                for dest in [release / "watt.exe", deps / "watt-1111111111111111.exe"]:
                    dest.write_bytes(stub(key))
                return subprocess.CompletedProcess(args, 0, b"", b"")
            self.assertEqual(args[4], "test")
            self.assertEqual(args[7], "--no-fail-fast")
            suite = args[9]
            seen.append(suite)
            (deps / f"{suite}-0000000000000000.exe").write_bytes(stub(key))
            if suite in ci.SUITES:
                self.assertNotIn("--", args)
                names = fixture_names(suite, "windows")
            else:
                self.assertEqual(args[args.index("--"):], ["--", "--exact", *win.EXTRA[suite]])
                names = win.EXTRA[suite]
            n = len(names)
            lines = [f"running {n} test" + ("s" if n != 1 else "")]
            lines += [f"test {name} ... ok" for name in names]
            lines.append(f"test result: ok. {n} passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.02s")
            return subprocess.CompletedProcess(args, int(suite == failed), "\n".join(lines).encode(), b"")

        with tempfile.TemporaryDirectory() as tmp, chdir(tmp), patch.dict(os.environ, env | {"NODE_OPTIONS": "invalid"}):
            control = Path("control", win.WORKFLOW)
            control.parent.mkdir(parents=True)
            shutil.copyfile(win.CONTROL / win.WORKFLOW, control)
            Path("source").mkdir()
            Path("event.json").write_text(json.dumps(event))
            shutil.copyfile(win.CONTROL / "Cargo.lock", "source/Cargo.lock")
            for name in ["Cargo.toml", "rust-toolchain.toml", "scripts/release/platform_build.py", ".github/ci/ci.py"]:
                dest = Path("source", name)
                dest.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(win.CONTROL / name, dest)
            out = io.StringIO()
            with (patch.object(win, "CONTROL", Path("control").resolve()),
                  patch.object(win, "machine", return_value=win.MACHINES[key]),
                  patch.object(win, "git", return_value=f"parent {win.BASE}\n".encode()),
                  patch.object(win, "clean"), patch.object(win, "source_tree"),
                  patch.object(win, "reconstruct"), patch.object(ci.native, "check_host"),
                  patch.object(ci, "check_node", return_value={"version": ci.NODE}),
                  patch.object(win.platform, "python_version", return_value=ci.PYTHON),
                  patch.object(win.sys, "executable", str(Path("python.exe").resolve())),
                  patch.object(ci.native, "smoke") as smoke, patch.object(subprocess, "run", command),
                  patch.object(ci, "install", return_value=(["rustup", "run", "1.98.1-" + host, "cargo"], [])),
                  redirect_stdout(out)):
                Path("python.exe").write_bytes(stub(key))
                if failed:
                    with self.assertRaisesRegex(ValueError, "failed or incomplete"):
                        win.main()
                else:
                    win.main()
                smoke.assert_called_once()
            self.assertEqual(seen, [*ci.SUITES, "watt", "source_tools"])
            report = Path("summary").read_text().split("```json\n")[1].split("```")[0]
            record = json.loads(report)
            self.assertEqual(record["status"], "HOLD" if failed else "NATIVE_CASES_PASSED")
            self.assertEqual(record["build"]["platform"], key)
            if not failed:
                self.assertEqual(sum(r["passed"] for r in record["suites"].values()), 220)
                self.assertEqual(sum(r["passed"] for r in record["additional"].values()), 12)

    def test_both_platforms_and_failure_receipts(self):
        for key in win.MACHINES:
            for failure in ("", "disk", "source_tools"):
                with self.subTest(key=key, failure=failure):
                    self.exercise(key, failure)


if __name__ == "__main__":
    unittest.main()
