"""Offline admission, inventory and receipt tests for the manual develop workflows."""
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

import check_develop as review
import ci
import develop as dev
from test_ci import Unique, fixture_names, stub
import windows_native as win


PIN, NEXT = "a"*64, "b"*64
SNAPSHOT = dict(tree="c"*64, source_inventory="d"*64, files=100)


def dispatch(key="windows-x64", workflow=dev.WINDOWS):
    sha = "a" * 64
    env = dict(GITHUB_SERVER_URL="https://github.com", GITHUB_ACTIONS="true",
               GITHUB_EVENT_NAME="workflow_dispatch", GITHUB_REF_TYPE="branch",
               GITHUB_REF="refs/heads/develop", GITHUB_REF_NAME="develop",
               GITHUB_REPOSITORY="sendanor/watt", GITHUB_REPOSITORY_ID="1503826702",
               GITHUB_WORKFLOW_REF=f"sendanor/watt/{workflow}@refs/heads/develop",
               GITHUB_SHA=sha, GITHUB_WORKFLOW_SHA=sha, GITHUB_ACTOR="owner",
               GITHUB_TRIGGERING_ACTOR="owner", GITHUB_ACTOR_ID="124", GITHUB_RUN_ID="212",
               GITHUB_RUN_NUMBER="2", GITHUB_RUN_ATTEMPT="1", CI_COUNT="2",
               CI_PLATFORM=key, CI_IMAGE=ci.native.PLATFORMS[key][0],
               RUNNER_ENVIRONMENT="github-hosted", RUNNER_ARCH=key.split("-")[1].upper(),
               RUNNER_OS="Windows", GITHUB_STEP_SUMMARY="summary", GITHUB_EVENT_PATH="event.json")
    event = dict(sender=dict(id=124, login="owner", type="User"), ref="develop",
                 repository=dict(id=1503826702, full_name="sendanor/watt",
                 private=False, fork=False, visibility="public", default_branch="develop"))
    return env, event


class Policy(unittest.TestCase):
    def test_exact_workflows(self):
        for path, job_name, pin in [
            (dev.WINDOWS, "verify", "8cd44a324ec5a1d73249cb1f6fc91bdfb60ae3dd9e4e9772b42f5c13dbb58386"),
            (dev.PLATFORMS, "validate", "f73511211c770854c27a2488eabeaf620462681ca341f66b8fe6b0b2259bbf14"),
        ]:
            raw = (dev.ROOT / path).read_bytes()
            doc = yaml.load(raw, Loader=Unique)
            self.assertEqual(ci.digest(raw), pin)
            self.assertEqual(doc["on"], {"workflow_dispatch": ""})
            self.assertEqual(doc["permissions"], {})
            self.assertEqual(list(doc["jobs"]), [job_name])
            job = doc["jobs"][job_name]
            self.assertEqual(job["permissions"], {"contents": "read"})
            self.assertEqual(job["strategy"]["fail-fast"], "false")
            self.assertIn("github.ref == 'refs/heads/develop'", job["if"])
            self.assertIn("github.workflow_sha == github.sha", job["if"])
            self.assertIn(f"sendanor/watt/{path}@refs/heads/develop", job["if"])
            self.assertIn("ls-remote", job["steps"][0]["run"])
            automatic = yaml.load((dev.ROOT / ci.WORKFLOW).read_bytes(), Loader=Unique)
            self.assertEqual(doc["concurrency"], automatic["concurrency"])
            if path == dev.WINDOWS:
                self.assertEqual(job["strategy"]["matrix"]["include"], [
                    dict(platform=k, image=ci.native.PLATFORMS[k][0], arch=k.split("-")[1])
                    for k in win.MACHINES])
            else:
                self.assertEqual(job["strategy"]["matrix"], {"os": ["macos-latest", "windows-latest"]})
            checkout, = [s for s in job["steps"] if "checkout@" in s.get("uses", "")]
            self.assertEqual(checkout["with"], {"ref": "${{ github.sha }}", "path": "source",
                                                "persist-credentials": "false"})
            for step in job["steps"]:
                if "uses" in step:
                    self.assertRegex(step["uses"], r"^actions/(checkout|setup-python|setup-node)@[0-9a-f]{40}$")

    def test_admission(self):
        for workflow in (dev.WINDOWS, dev.PLATFORMS):
            env, event = dispatch(workflow=workflow)
            for empty in ({}, {"inputs": None}, {"inputs": {}}):
                self.assertEqual(dev.admit(env, event | empty, workflow), PIN)
            for var in env.keys() - {"GITHUB_STEP_SUMMARY", "GITHUB_EVENT_PATH", "CI_IMAGE",
                                     "CI_PLATFORM", "RUNNER_OS", "RUNNER_ARCH"}:
                with self.subTest(var=var), self.assertRaises(ValueError):
                    dev.admit(env | {var: "bad"}, event, workflow)
            for name in ("push", "workflow_run", "pull_request", "pull_request_target"):
                with self.assertRaises(ValueError):
                    dev.admit(env | {"GITHUB_EVENT_NAME": name}, event, workflow)
            for ref in ("main", "refs/heads/Develop", "refs/tags/develop", PIN):
                with self.assertRaises(ValueError):
                    dev.admit(env, event | {"ref": ref}, workflow)
            for inputs in ({"control": PIN}, {"sha": NEXT}, {"ref": "develop"}, [], False, ""):
                with self.assertRaises(ValueError):
                    dev.admit(env, event | {"inputs": inputs}, workflow)
            for section, field, value in [
                ("repository", "fork", True), ("repository", "private", True),
                ("repository", "id", "1503826702"), ("repository", "default_branch", "main"),
                ("sender", "type", "Bot"), ("sender", "id", True), ("sender", "login", "other"),
            ]:
                with self.assertRaises(ValueError):
                    dev.admit(env, event | {section: event[section] | {field: value}}, workflow)

    def test_exact_live_ref(self):
        good = f"{PIN}\trefs/heads/develop\n".encode()
        with patch.object(subprocess, "run") as process:
            process.return_value.stdout = good
            self.assertEqual(dev.live_head(), PIN)
            for bad in [good*2, b"", good.upper(), good.replace(b"heads", b"tags"),
                        good.replace(b"develop", b"other/develop"), good[1:]]:
                process.return_value.stdout = bad
                with self.assertRaises(ValueError):
                    dev.live_head()

    def test_real_git_identity(self):
        with tempfile.TemporaryDirectory() as tmp, chdir(tmp):
            root = Path("source").resolve()
            subprocess.run(["git", "init", "-q", "--object-format=sha256", "-b", "develop", root], check=True)
            with (patch.object(dev, "ROOT", root), patch.object(dev, "REMOTE", str(root))):
                manifest = root / "example.txt"
                manifest.write_bytes(b"content\n")
                dev.git("add", "example.txt")
                dev.git("-c", "user.name=Test", "-c", "user.email=example@example.invalid",
                        "-c", "commit.gpgSign=false", "commit", "-qm", "fixture")
                current = dev.live_head()
                snapshot = dev.identity(current)
                self.assertEqual(snapshot["tree"], dev.git("rev-parse", "HEAD^{tree}").decode().strip())
                self.assertEqual(snapshot["files"], 1)
                with self.assertRaises(ValueError):
                    dev.identity(NEXT)
                dev.git("update-index", "--assume-unchanged", "example.txt")
                manifest.write_bytes(b"changed\n")
                with self.assertRaisesRegex(ValueError, "changed checkout bytes"):
                    dev.identity(current)

    def test_results(self):
        def text(value):
            return f"running 1 test\ntest example ... ok\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; {value} filtered out; finished in 1.01s\n".encode()
        pin = ci.digest(b"example\n")
        self.assertEqual(dev.cases(text(1), 1, pin, False)["filtered"], 1)
        for bad in [text(1), text(0).replace(b"example", b"other"), text(0) * 2,
                    text(0).replace(b"ok", b"FAILED"), text(0).replace(b"0 ignored", b"1 ignored")]:
            with self.assertRaises(ValueError):
                dev.cases(bad, 1, pin, True)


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
            Path("source").mkdir()
            Path("event.json").write_text(json.dumps(event))
            shutil.copyfile(dev.ROOT / "Cargo.lock", "source/Cargo.lock")
            for name in [dev.WINDOWS, "Cargo.toml", "rust-toolchain.toml", "scripts/release/platform_build.py", ".github/ci/ci.py"]:
                dest = Path("source", name)
                dest.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(dev.ROOT / name, dest)
            out = io.StringIO()
            with (patch.object(dev, "identity", return_value=SNAPSHOT),
                  patch.object(dev, "live_head", side_effect=[PIN, PIN]),
                  patch.object(win, "machine", return_value=win.MACHINES[key]),
                  patch.object(ci.native, "check_host"),
                  patch.object(ci, "check_node", return_value={"version": ci.NODE}),
                  patch.object(dev.platform, "python_version", return_value=ci.PYTHON),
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
            self.assertEqual(record["status"], "HOLD" if failed else "CASES_PASSED_AT_SHA")
            self.assertEqual(record["build"]["platform"], key)
            self.assertEqual(record["source"], PIN)
            self.assertEqual(record["tree"], SNAPSHOT["tree"])
            self.assertEqual(record["before"]["head"], PIN)
            self.assertEqual(record["after"]["head"], PIN)
            if not failed:
                self.assertEqual(sum(r["passed"] for r in record["suites"].values()), 220)
                self.assertEqual(sum(r["passed"] for r in record["additional"].values()), 12)

    def test_both_platforms_and_failure_receipts(self):
        for key in win.MACHINES:
            for failure in ("", "disk", "source_tools"):
                with self.subTest(key=key, failure=failure):
                    self.exercise(key, failure)


    def test_live_boundaries(self):
        env, event = dispatch()
        for heads, work_expected, label in [
            ([NEXT], False, "STALE"),
            ([PIN, NEXT], True, "STALE"),
            ([PIN, ValueError("unavailable")], True, "HOLD"),
        ]:
            with (tempfile.TemporaryDirectory() as tmp, chdir(tmp), patch.dict(os.environ, env),
                  patch.object(dev, "identity", return_value=SNAPSHOT),
                  patch.object(dev, "live_head", side_effect=heads),
                  patch.object(dev.ci.native, "digest", return_value=PIN),
                  patch.object(dev.platform, "python_version", return_value=ci.PYTHON),
                  patch.object(win, "execute") as execute, redirect_stdout(io.StringIO())):
                Path("event.json").write_text(json.dumps(event))
                with self.assertRaises(ValueError):
                    win.main()
                self.assertEqual(execute.called, work_expected)
                report = json.loads(Path("summary").read_text().split("```json\n")[1].split("```")[0])
                self.assertEqual(report["status"], label)
                self.assertEqual(report["source"], PIN)

    def test_platform_command(self):
        for system in ("macos", "windows"):
            env, event = dispatch(workflow=dev.PLATFORMS)
            env.update(CI_IMAGE=system+"-latest", RUNNER_OS="macOS" if system == "macos" else "Windows")
            output = []
            for name in sorted(ci.SUITES):
                names = fixture_names(name, system)
                output.append(f"running {len(names)} tests")
                output.extend(f"test {n} ... ok" for n in names)
                output.append(f"test result: ok. {len(names)} passed; 0 failed; 0 ignored; 0 measured; "
                              "0 filtered out; finished in 0.21s")
            with (tempfile.TemporaryDirectory() as tmp, chdir(tmp), patch.dict(os.environ, env),
                  patch.object(dev.platform, "system", return_value="Darwin" if system == "macos" else "Windows"),
                  patch.object(dev.platform, "python_version", return_value=ci.PYTHON),
                  patch.object(dev, "identity", return_value=SNAPSHOT),
                  patch.object(dev, "live_head", side_effect=[PIN, PIN]),
                  patch.object(dev.ci.native, "digest", return_value=PIN),
                  patch.object(subprocess, "run", side_effect=[
                      subprocess.CompletedProcess([], 0, b"1.98.1", b""),
                      subprocess.CompletedProcess([], 0, "\n".join(output).encode(), b"")
                  ]) as run, redirect_stdout(io.StringIO())):
                Path("event.json").write_text(json.dumps(event))
                dev.main()
                self.assertEqual(run.call_args.args[0], "cargo test --locked --release --no-fail-fast "
                                 "--test cli --test ux --test disk --test environment".split())
                record = json.loads(Path("summary").read_text().split("```json\n")[1].split("```")[0])
                self.assertEqual(set(record["suites"]), set(ci.SUITES))
                self.assertEqual(record["status"], "CASES_PASSED_AT_SHA")


class PostRun(unittest.TestCase):
    def test_run_must_still_match(self):
        for path, (title, matrix) in review.EXPECTED.items():
            repo = dict(id=ci.REPO_ID, full_name=ci.REPO, fork=False, private=False)
            actor = dict(id=27, login="owner", type="User")
            result = dict(conclusion="success", status="completed")
            common = dict(head_branch="develop", head_sha=PIN, run_attempt=1, **result)
            run = dict(id=212, event="workflow_dispatch", head_commit=dict(id=PIN, tree_id=NEXT),
                       html_url="https://github.com/sendanor/watt/actions/runs/212", pull_requests=[],
                       actor=actor, triggering_actor=actor, name=title, path=path,
                       repository=repo, head_repository=repo, **common)
            step = dict(name=review.TEST_STEP[path], **result)
            jobs = [dict(id=i, run_id=212, name=name, labels=[image], steps=[step], **common)
                    for i, (name, image) in enumerate(matrix.items(), 1)]

            def check(head=PIN, meta=run, rows=jobs):
                with (patch.object(review, "read", side_effect=[meta, dict(total_count=len(rows), jobs=rows)]),
                      patch.object(dev, "live_head", return_value=head), redirect_stdout(io.StringIO())):
                    review.check("212")
            check()
            with self.assertRaisesRegex(ValueError, "STALE"):
                check(NEXT)
            for diff in (dict(event="push"), dict(run_attempt=2), dict(head_branch="main"),
                         dict(name="obsolete"), dict(triggering_actor=actor | dict(id=10))):
                with self.assertRaises(ValueError):
                    check(meta=run | diff)
            for diff in (dict(id=2), dict(conclusion="skipped"), dict(labels=["self-hosted"]),
                         dict(steps=[dict(name="Setup", **result)]), dict(steps=[step, step]),
                         dict(head_sha=NEXT), dict(run_attempt=2)):
                with self.assertRaises(ValueError):
                    check(rows=[jobs[0] | diff, jobs[1]])


if __name__ == "__main__":
    unittest.main()
