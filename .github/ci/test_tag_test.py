"""Offline checks for the automatic develop tag workflow. No tag or network is needed."""

import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tomllib
import unittest
from unittest.mock import patch

import yaml

import check_develop as review
import ci
import develop as dev
import tag_test as tag
import test_ci as fixtures
import windows_native as win


SHA, OTHER = fixtures.SOURCE, "c"*64
REF = "refs/tags/v0.1.1"
FLOW = (dev.ROOT / tag.WORKFLOW).read_bytes()
JOB = yaml.load(FLOW, Loader=fixtures.Unique)["jobs"]["native"]


def rule(number, *kinds):
    return dict(id=number, source=ci.REPO, source_type="Repository", target="tag",
                enforcement="active", conditions=dict(ref_name=dict(include=["refs/tags/v0.1.*"], exclude=[])),
                rules=[dict(type=t) for t in kinds])


CREATE = rule(1, "creation")
PROTECT = rule(2, "update", "deletion")


def public(path):
    return {"?includes_parents=false&per_page=100": [CREATE, PROTECT],
            "/1": CREATE, "/2": PROTECT}[path]


class Policy(unittest.TestCase):
    def test_exact_workflow(self):
        doc = yaml.load(FLOW, Loader=fixtures.Unique)
        self.assertEqual(ci.digest(FLOW), "a1a748b30be181427e8652ef97db5ae3e8e4333e6221f208de2040798c4da205")
        self.assertEqual(doc["on"], {"push": {"tags": ["v0.1.[1-9]", "v0.1.[1-9][0-9]+"]}})
        self.assertEqual(doc["permissions"], {})
        self.assertEqual(list(doc["jobs"]), ["native"])
        self.assertEqual(JOB["permissions"], {"contents": "read"})
        self.assertEqual(JOB["env"], {"GIT_TERMINAL_PROMPT": "0"})
        self.assertEqual(JOB["strategy"], {"fail-fast": "false", "matrix": {"include": [
            dict(platform=k, image=row[0], arch=k.split("-")[1]) for k, row in ci.native.PLATFORMS.items()]}})
        self.assertEqual(JOB["concurrency"]["cancel-in-progress"], "false")
        self.assertIn("github.ref_name", JOB["concurrency"]["group"])
        self.assertIn("matrix.platform", JOB["concurrency"]["group"])
        first, checkout, python, node, last, upload, bind = JOB["steps"]
        self.assertEqual(checkout["with"], {"ref": "${{ github.sha }}", "path": "source",
                                             "persist-credentials": "false"})
        for step in (checkout, python, node):
            self.assertRegex(step["uses"], r"^actions/(checkout|setup-python|setup-node)@[0-9a-f]{40}$")
        self.assertEqual(last["run"], "python -IBS source/.github/ci/tag_test.py")
        for text in (b"secret", b"WATT_CI_PACKAGE_APPROVAL", b"refs/heads/main", b": write", b"self-hosted", b"publish"):
            self.assertNotIn(text, FLOW)

    def test_actual_pre_checkout_script(self):
        script = JOB["steps"][0]["run"]
        # No tool lookup or shared Git config in this synthetic shell.
        mock = r'''
git() {
  case "$*" in
    *"ls-remote --refs --exit-code https://github.com/sendanor/watt.git refs/heads/develop $GITHUB_REF")
      printf '%s\trefs/heads/develop\n%s\t%s\n' "$BRANCH" "$TAG" "$GITHUB_REF" ;;
    "config --global core.autocrlf false"|"config --global core.eol lf") ;;
    *) return 2 ;;
  esac
}
'''
        def run(name="v0.1.1", **changes):
            ref = "refs/tags/" + name
            env = dict(PATH="", RUNNER_ENVIRONMENT="github-hosted", GITHUB_REF=ref,
                       GITHUB_REF_NAME=name, GITHUB_REF_TYPE="tag", GITHUB_REF_PROTECTED="true",
                       GITHUB_ACTOR_ID="123", GITHUB_SHA=SHA, GITHUB_WORKFLOW_SHA=SHA,
                       GITHUB_WORKFLOW_REF=f"{ci.REPO}/{tag.WORKFLOW}@{ref}", TAG=SHA, BRANCH=SHA)
            return subprocess.run([shutil.which("bash"), "--noprofile", "--norc", "-eo", "pipefail", "-c", mock + script],
                                  env=env | changes, capture_output=True).returncode
        for n in (1, 9, 10, 111):
            self.assertEqual(run(f"v0.1.{n}"), 0)
        for tag_name in ("v0.1.0", "v0.1.01", "v0.1.1a", "v0.1.1/2", "V0.1.1", "v0.1.1-rc", "develop"):
            self.assertNotEqual(run(tag_name), 0)
        for key in ("BRANCH", "TAG", "GITHUB_WORKFLOW_SHA", "GITHUB_WORKFLOW_REF", "GITHUB_REF_TYPE",
                    "GITHUB_REF_PROTECTED", "RUNNER_ENVIRONMENT"):
            self.assertNotEqual(run(**{key: OTHER}), 0)

    def test_rule_coverage(self):
        with patch.object(tag, "public_rules", public):
            self.assertEqual(tag.protection(123), dict(creation=[1], immutable=[2]))
        for bad in (dict(enforcement="evaluate"), dict(target="branch"), dict(source="other"),
                    dict(conditions=dict(ref_name=dict(include=["refs/tags/test*"], exclude=[]))),
                    dict(conditions=dict(ref_name=dict(include=["refs/tags/v0.1.*"], exclude=[REF]))),
                    dict(conditions=dict(ref_name=dict(include={"refs/tags/v*": True}, exclude=[]))),
                    dict(rules={}), dict(rules=[dict(type="update")]), dict(bypass_actors=[dict(actor_type="Team")])):
            with patch.dict(PROTECT, bad), patch.object(tag, "public_rules", public), self.assertRaises(ValueError):
                tag.protection(123)
        with patch.object(tag, "public_rules", return_value=[]), self.assertRaises(ValueError):
            tag.protection(123)
        for kind, uid in (("User", 9), ("Team", True), ("Team", -1), ("OrganizationAdmin", 123)):
            wrong = [dict(actor_type=kind, actor_id=uid, bypass_mode="always")]
            with patch.dict(CREATE, bypass_actors=wrong), patch.object(tag, "public_rules", public), self.assertRaises(ValueError):
                tag.protection(123)

    def test_version_pair(self):
        version = tomllib.loads((dev.ROOT / "Cargo.toml").read_text())["package"]["version"]
        with patch.object(tag, "SOURCE", dev.ROOT):
            tag.check_version("refs/tags/v" + version)
            self.assertIn(f'"watt {version}\\0a\\00"', (dev.ROOT / "bootstrap/shell.watt").read_text())
            with self.assertRaises(ValueError):
                tag.check_version("refs/tags/v0.1.0")


class TagFixture(fixtures.NativeFixture):
    def setUp(self):
        super().setUp()
        self.version = "0.1.1"
        for name in ("Cargo.toml", "Cargo.lock"):
            path = Path("source", name)
            path.write_bytes(path.read_bytes().replace(b'name = "watt"\nversion = "0.1.12"',
                                                       b'name = "watt"\nversion = "0.1.1"'))
        shutil.copyfile(dev.ROOT / tag.WORKFLOW, Path("source", tag.WORKFLOW))
        self.event.update(ref=REF)
        self.event["repository"]["default_branch"] = "develop"
        Path("event.json").write_text(json.dumps(self.event))
        os.environ["ARTIFACT_POLICY"] = "public-cli-7d-v1"
        os.environ.update(GITHUB_REF=REF, GITHUB_REF_NAME="v0.1.1",
                          GITHUB_WORKFLOW_REF=f"{ci.REPO}/{tag.WORKFLOW}@{REF}")
        self.enterContext(patch.object(tag, "public_rules", public))
        self.enterContext(patch.object(dev, "identity", return_value=dict(tree=OTHER, files=99, source_inventory=SHA)))
        self.enterContext(patch.object(win, "machine", side_effect=win.MACHINES.__getitem__))
        self.enterContext(patch.object(sys, "executable", str(Path("python.exe").resolve())))
        self.smoked = []
        self.packed_smoke = []

    def command(self, args, **kwargs):
        if args[0] == "git":
            self.assertEqual(args[-5:], ["--refs", "--exit-code", dev.REMOTE, dev.BRANCH, REF])
            self.lookups += 1
            old = self.fault == "old" or (self.fault == "moved" and self.lookups == 2)
            oid = OTHER if self.fault == "annotated" else SHA
            refs = f"{oid}\t{REF}\n{OTHER if old else SHA}\t{dev.BRANCH}\n"
            return subprocess.CompletedProcess(args, 0, refs.encode(), b"")
        if isinstance(args[0], Path):
            if args[0].parent.name == "smoke":
                self.packed_smoke.append(args[1])
                return super().command(args, **kwargs)
            self.assertEqual(args[0], self.cli)
            self.smoked.append(args[1])
            if args[1] == "--version":
                return subprocess.CompletedProcess(args, 0, "watt " + self.version, "")
            # Exercise the same smoke commands as packaging, on the original build.
            return super().command([Path("smoke", self.cli.name), *args[1:]], **kwargs)
        if args[0] == "rustup" and args[3:5] == ["cargo", "build"]:
            self.cli = args[-1] / self.target / "release" / ci.native.executable(self.key)
            super().command(args, **(kwargs | dict(check=True)))
            return subprocess.CompletedProcess(args, 0, b"", b"")
        if args[0] == "rustup" and args[3:5] == ["cargo", "test"]:
            suite = args[9]
            if suite in win.EXTRA:
                self.assertIn(self.key, win.MACHINES)
                self.assertEqual(args[8], "--bin" if suite == "watt" else "--test")
                self.assertEqual(args[14:], ["--", "--exact", *win.EXTRA[suite]])
                self.calls.append(suite)
                (self.cli.parent / "deps" / f"{suite}-1111111111111111.exe").write_bytes(fixtures.stub(self.key))
                names = win.EXTRA[suite]
                n = len(names)
                text = f"running {n} test" + ("s" if n != 1 else "") + "\n"
                text += "".join(f"test {name} ... ok\n" for name in names)
                text += f"test result: ok. {n} passed; 0 failed; 0 ignored; 0 measured; 1 filtered out; finished in 0.1s"
                return subprocess.CompletedProcess(args, int(self.fault == suite), text.encode(), b"")
            self.assertNotIn("--", args)
            result = super().command(args, **kwargs)
            result.stderr = b""
            return result
        return super().command(args, **kwargs)


class Native(TagFixture):
    def test_all_six_native_paths(self):
        for key in ci.native.PLATFORMS:
            with self.subTest(key=key):
                self.select(key)
                Path("python.exe").write_bytes(fixtures.stub(key))
                self.lookups = 0
                self.smoked.clear()
                self.packed_smoke.clear()
                tag.main()
                self.assertEqual(self.lookups, 2)
                self.assertEqual(len(self.smoked), 7)
                self.assertEqual(self.packed_smoke, self.smoked)
                text = Path(key + ".md").read_text()
                raw = text.split("```json\n")[1].split("```")[0]
                self.assertIn(ci.digest(raw.encode()), text)
                record = json.loads(raw)
                self.assertEqual(record["status"], "CASES_PASSED_AT_SHA")
                self.assertEqual((record["ref"], record["source"], record["tree"]), (REF, SHA, OTHER))
                self.assertEqual(record["workflow_sha256"], ci.digest(FLOW))
                self.assertEqual(record["version"], "0.1.1")
                self.assertEqual(record["cli_sha256"], ci.digest(fixtures.stub(key)))
                self.assertEqual(record["after"]["tag"], SHA)
                self.assertEqual(record["before"]["develop"], SHA)
                count = dict(linux=231, macos=224, windows=220)[key.split("-")[0]]
                self.assertEqual(sum(r["passed"] for r in record["suites"].values()), count)
                self.assertEqual(sum(r["passed"] for r in record["additional"].values()), 12 if key in win.MACHINES else 0)
                self.assertEqual(record["retention"], "public-cli-7d-v1")
                self.assertEqual(record["packed_smoke"], "passed")
                self.assertEqual(len(list(Path("verified").iterdir())), 1)
                self.assertIn("retain=true", Path("outputs").read_text())
                Path("verified").rename("verified-" + key)
                Path("outputs").rename("outputs-" + key)

    def test_held_or_stale(self):
        self.select("windows-arm64")
        Path("python.exe").write_bytes(fixtures.stub(self.key))
        for fault in ("annotated", "old", "moved", "source_tools", "renamed", "missing", "cli", "smoke"):
            with self.subTest(fault=fault), patch.dict(os.environ, GITHUB_STEP_SUMMARY=fault + ".md"):
                self.fault = fault
                self.lookups = 0
                self.calls.clear()
                with self.assertRaises(ValueError):
                    tag.main()
                self.assertEqual(len(self.calls), 0 if fault in ("old", "annotated") else 6)
                text = Path(fault + ".md").read_text()
                self.assertIn('"status": "' + ("STALE" if fault in ("old", "moved") else "HOLD") + '"', text)

    def test_reject_before_build(self):
        for value in ("", "public-cli-1d-v1", "PUBLIC-CLI-7D-V1"):
            with patch.dict(os.environ, ARTIFACT_POLICY=value), self.assertRaises(ValueError):
                tag.main()
        for key, bad in dict(GITHUB_REF_TYPE="branch", GITHUB_ACTOR_ID="124", GITHUB_REF_PROTECTED="false",
                             GITHUB_WORKFLOW_REF="other", GITHUB_RUN_ATTEMPT="2", GITHUB_SHA=OTHER,
                             GITHUB_SERVER_URL="https://elsewhere", RUNNER_ENVIRONMENT="self-hosted",
                             GITHUB_EVENT_NAME="pull_request_target", CI_MATRIX_SIZE="5").items():
            with patch.dict(os.environ, {key: bad}), self.assertRaises(ValueError):
                tag.main()
        for target, key, value in ((self.event, "before", OTHER), (self.event, "forced", True),
                                   (self.event, "created", 1), (self.event, "deleted", True),
                                   (self.event["sender"], "type", "Bot"), (self.event["sender"], "id", True),
                                   (self.event["repository"], "fork", True),
                                   (self.event["repository"], "default_branch", "main")):
            with patch.dict(target, {key: value}), self.assertRaises(ValueError):
                Path("event.json").write_text(json.dumps(self.event))
                tag.main()
        Path("event.json").write_text(json.dumps(self.event))
        with patch.object(tag, "public_rules", return_value=[]), self.assertRaises(ValueError):
            tag.main()
        Path("source/Cargo.lock").write_text('[[package]]\nname = "watt"\nversion = "0.1.0"\n')
        with self.assertRaises(ValueError):
            tag.main()
        self.assertEqual((self.lookups, self.calls), (0, []))


class Review(unittest.TestCase):
    def test_post_run(self):
        repo = dict(id=ci.REPO_ID, full_name=ci.REPO, fork=False, private=False)
        actor = dict(id=123, login="writer", type="User")
        status = dict(status="completed", conclusion="success")
        common = dict(head_sha=SHA, head_branch="v0.1.1", run_attempt=1, **status)
        run = dict(id=42, html_url="https://github.com/sendanor/watt/actions/runs/42",
                   event="push", name="WATT develop tag tests", display_title=f"Native checks for {REF}", path=tag.WORKFLOW, pull_requests=[],
                   repository=repo, head_repository=repo, actor=actor, triggering_actor=actor,
                   head_commit=dict(id=SHA, tree_id=OTHER), **common)
        step = dict(name=review.TEST_STEP[tag.WORKFLOW], **status)
        upload = dict(name=review.UPLOAD, **status)
        jobs = [dict(id=i, name=f"Build and test on {k}", run_id=42, steps=[step, upload, dict(
                    name=f"Bind artifact {i} sha256 {SHA}", **status)], labels=[v[0]], **common)
                for i, (k, v) in enumerate(ci.native.PLATFORMS.items(), 1)]

        run.update(created_at="2027-01-01T10:00:00Z", updated_at="2027-01-01T11:00:00Z")
        now = review.instant("2027-01-01T11:01:00Z")
        clock = self.enterContext(patch.object(review.time, "time", return_value=now))
        items = [dict(id=i, name=f"watt-ci-v0.1.1-42-1-{key}.zip", size_in_bytes=i, expired=False,
                      created_at="2027-01-01T10:30:00Z", expires_at="2027-01-09T10:30:00Z",
                      digest="sha256:" + SHA, workflow_run=dict(id=42, repository_id=ci.REPO_ID,
                      head_repository_id=ci.REPO_ID, head_sha=SHA, head_branch="v0.1.1"))
                 for i, key in enumerate(ci.native.PLATFORMS, 1)]

        def check(data=run, rows=jobs, head=SHA, oid=SHA):
            answers = [data, dict(total_count=len(rows), jobs=rows), dict(total_count=len(items), artifacts=items)]
            with (patch.object(review, "read", side_effect=answers),
                  patch.object(tag, "live", return_value=dict(develop=head, tag=oid))):
                review.check("42")

        with patch("builtins.print") as messages:
            check()
            messages.assert_any_call("Total ZIP bytes 21")
        for bad in ("2027-01-01T11:00:59Z", "2027-01-01T11:01:00Z", "", None):
            with patch.dict(items[0], expires_at=bad), self.assertRaises(ValueError):
                check()
        clock.return_value = review.instant("2027-01-08T10:30:00Z")
        with self.assertRaisesRegex(ValueError, "expired"):
            check()
        clock.return_value = now
        for bad in (0, True, 2**30):
            with patch.dict(items[0], size_in_bytes=bad), self.assertRaises(ValueError):
                check()
        without = [j | dict(steps=[step] + [s | {"conclusion": "skipped"} for s in j["steps"][1:]])
                   for j in jobs]
        with self.assertRaises(ValueError):
            check(rows=without)
        with self.assertRaises(ValueError):
            check(rows=[without[0], *jobs[1:]])
        with self.assertRaisesRegex(ValueError, "STALE"):
            check(head=OTHER)
        with self.assertRaises(ValueError):
            check(oid=OTHER)
        for diff in (dict(head_branch="develop"), dict(event="workflow_dispatch"), dict(run_attempt=2),
                     dict(path=".github/workflows/ci.yml"), dict(head_branch="v0.1.0")):
            with self.assertRaises(ValueError):
                check(data=run | diff)
        for rows in (jobs[:-1], [jobs[0] | dict(steps=[]), *jobs[1:]], [*jobs[:-1], jobs[0]]):
            with self.assertRaises(ValueError):
                check(rows=rows)


if __name__ == "__main__":
    unittest.main()
