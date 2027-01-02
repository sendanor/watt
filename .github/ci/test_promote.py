"""Exercise tag-to-main transfer with synthetic native programs. No GitHub writes or network."""

from copy import deepcopy
from datetime import datetime, timezone
from itertools import count
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import time
import unittest
from unittest.mock import patch

import yaml

import capacity
import ci
import check_develop
import develop
import promote
import tag_package
import tag_test
import test_ci
import test_tag_test
import verify_package

COMMIT = test_ci.SOURCE
TREE = test_tag_test.OTHER
PREVIOUS = "e"*64
REF = test_tag_test.REF
NOW = 1800000000
RULES = dict(creation=[1], immutable=[2])
SNAPSHOT = dict(tree=TREE, source_inventory=COMMIT, files=99)
FLOW = (develop.ROOT / promote.WORKFLOW).read_text()
GET = f"workflows/tag-test.yml/runs?event=push&head_sha={COMMIT}&per_page=100"


def instant(offset):
    return datetime.fromtimestamp(NOW+offset, tz=timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


OWNER = dict(type="User", login="thejhh", id=905840)


def inputs():
    sender = dict(OWNER)
    repo = dict(id=ci.REPO_ID, full_name=ci.REPO, visibility="public", private=False,
                fork=False, default_branch="develop", pushed_at=NOW-10)
    event = dict(before=PREVIOUS, after=COMMIT, head_commit=dict(id=COMMIT, tree_id=TREE),
                 ref=promote.MAIN, forced=False,
                 created=False, deleted=False, repository=repo, sender=sender)
    env = dict(GITHUB_ACTIONS="true", GITHUB_EVENT_NAME="push", GITHUB_SERVER_URL="https://github.com",
               GITHUB_REPOSITORY=ci.REPO, GITHUB_REPOSITORY_ID=str(ci.REPO_ID), GITHUB_REF=promote.MAIN,
               GITHUB_REF_PROTECTED="true", GITHUB_REF_NAME="main", GITHUB_REF_TYPE="branch",
               GITHUB_WORKFLOW_REF=f"{ci.REPO}/{promote.WORKFLOW}@{promote.MAIN}",
               GITHUB_SHA=COMMIT, GITHUB_WORKFLOW_SHA=COMMIT, RUNNER_ENVIRONMENT="github-hosted",
               GITHUB_ACTOR_ID="905840", GITHUB_ACTOR="thejhh", GITHUB_TRIGGERING_ACTOR="thejhh",
               GITHUB_OUTPUT="review.out", GITHUB_JOB="verify",
               GITHUB_RUN_ATTEMPT="1", GITHUB_RUN_ID="77", ARTIFACT_POLICY=tag_package.POLICY,
               ACTIONS_READER="inert", GITHUB_EVENT_PATH="main.json", GITHUB_STEP_SUMMARY="review.md")
    return env, event


class Policy(unittest.TestCase):
    def test_only_main(self):
        def policy(text):
            flow = yaml.load(text, Loader=test_ci.Unique)
            self.assertEqual(flow["on"], {"push": {"branches": ["main"]}})
            self.assertEqual(flow["permissions"], {})
            self.assertEqual(list(flow["jobs"]), ["verify", "publish"])
            job = flow["jobs"]["verify"]
            writer = flow["jobs"]["publish"]
            self.assertEqual(writer["needs"], "verify")
            self.assertEqual(job["if"], writer["if"])
            self.assertIn("github.actor == 'thejhh' && github.actor_id == '905840'", job["if"])
            self.assertIn("github.ref_protected", job["if"])
            self.assertEqual(job["outputs"], {"evidence": "${{ steps.review.outputs.evidence }}"})
            self.assertEqual(job["steps"][-1]["id"], "review")
            self.assertEqual(writer["permissions"], {"contents": "write", "actions": "read", "checks": "read"})
            self.assertEqual(writer["runs-on"], "ubuntu-24.04")
            self.assertEqual(writer["steps"][:-1], job["steps"][:-1])
            self.assertEqual(writer["steps"][-1]["run"], "python -IBS source/.github/ci/publish.py")
            self.assertEqual(writer["steps"][-1]["env"]["EXPECTED_EVIDENCE"], "${{ needs.verify.outputs.evidence }}")
            self.assertEqual(job["permissions"], {"contents": "read", "actions": "read", "checks": "read"})
            self.assertEqual(job["runs-on"], "ubuntu-24.04")
            self.assertEqual(job["steps"][1]["with"], {
                "ref": "${{ github.sha }}", "path": "source", "fetch-depth": "0", "persist-credentials": "false"})
            self.assertEqual(job["steps"][-1]["run"], "python -IBS source/.github/ci/promote.py")
            self.assertEqual(text.count("github.token"), 2)
            self.assertEqual(text.count("contents: write"), 1)
            for forbidden in ("secrets.", "id-token:", "upload-artifact", "workflow_dispatch", "actions: write",
                              "environment:", "workflow_run:", "release.yml", "cargo ", "npm "):
                self.assertNotIn(forbidden, text)
            self.assertEqual(ci.digest(text.encode()), "6c914f6b9befbbaa099f349e6a860931b59f9ed3db85f3a8d95f4624190ec400")
        policy(FLOW)
        for old, new in (("push:", "pull_request:"), ("[main]", "[main, develop]"), ("github.sha", "github.ref"),
                         ("contents: read", "contents: write"), ("actions: read", "actions: write"),
                         ("ubuntu-24.04", "self-hosted"), ("GITHUB_REF_PROTECTED", "OTHER"),
                         ("needs: verify", "if: always()"), ("thejhh", "other"), ("github.ref_protected", "true"),
                         ("needs.verify.outputs.evidence", "github.sha"), ("checks: read", "checks: write"),
                         ("github.token", "secrets.TOKEN"), ("false", "true"), ("public-cli-7d-v1", "public-cli-1d-v1")):
            self.assertIn(old, FLOW)
            with self.subTest(old=old), self.assertRaises((ValueError, AssertionError)):
                policy(FLOW.replace(old, new, 1))

    def test_pre_checkout(self):
        script = yaml.load(FLOW, Loader=test_ci.Unique)["jobs"]["verify"]["steps"][0]["run"]
        env, _ = inputs()
        mock = r'''
git() {
  case "$*" in
    *"ls-remote --refs --exit-code https://github.com/sendanor/watt.git refs/heads/main")
      printf '%s\n' "$PAIR" ;;
    "config --global core.autocrlf false"|"config --global core.eol lf") ;;
    *) return 2 ;;
  esac
}
'''
        def run(pair, **kw):
            return subprocess.run([shutil.which("bash"), "--noprofile", "--norc", "-eo", "pipefail", "-c", mock+script],
                                  env=env | {"PATH": "", "PAIR": pair} | kw, capture_output=True).returncode
        a, b = [COMMIT+"\t"+ref for ref in (develop.BRANCH, promote.MAIN)]
        self.assertEqual(run(b), 0)
        for pair in ("", a, b.replace(COMMIT, TREE), a+"\n"+a, b+"\n"+b, a+"\n"+b, b+"\n"+a):
            self.assertNotEqual(run(pair), 0)
        for key in ("GITHUB_REF", "GITHUB_WORKFLOW_SHA", "GITHUB_WORKFLOW_REF", "GITHUB_REF_PROTECTED",
                    "RUNNER_ENVIRONMENT", "ARTIFACT_POLICY", "GITHUB_ACTOR", "GITHUB_TRIGGERING_ACTOR",
                    "GITHUB_ACTOR_ID"):
            self.assertNotEqual(run(b, **{key: ""}), 0)

    def test_bind_step(self):
        script = test_tag_test.JOB["steps"][-1]["run"]
        env = dict(PATH="", GITHUB_SHA=COMMIT, GITHUB_REF=REF, GITHUB_RUN_ID="42",
                   ARTIFACT_ID="13", EXPECTED=TREE, ACTUAL=TREE, GITHUB_STEP_SUMMARY=os.devnull,
                   ARTIFACT_URL=f"https://github.com/{ci.REPO}/actions/runs/42/artifacts/13",
                   PAIR=f"{COMMIT}\t{REF}")

        def run(**changes):
            return test_tag_test.run_tag_step(script, env | changes, changes.get("PAIR", env["PAIR"]))

        self.assertEqual(run(), 0)
        # A newer branch tip after upload is immaterial. Only the exact raw tag is requested.
        self.assertEqual(run(BRANCH="1"*64), 0)
        for pair in ("", env["PAIR"] + "\n" + env["PAIR"], f"{COMMIT}\t{develop.BRANCH}"):
            self.assertNotEqual(run(PAIR=pair), 0)
        for key, bad in dict(ACTUAL=COMMIT, EXPECTED="abc", ARTIFACT_ID="0", GITHUB_RUN_ID="1",
                             ARTIFACT_URL="other", PAIR=env["PAIR"].replace(COMMIT, TREE, 1)).items():
            with self.subTest(key=key):
                self.assertNotEqual(run(**{key: bad}), 0)

    def test_reject_event(self):
        env, event = inputs()
        promote.admit(env, event)
        for key, bad in dict(GITHUB_REPOSITORY="fork/watt", GITHUB_REF="refs/heads/develop",
                             GITHUB_REF_TYPE="tag", GITHUB_REF_PROTECTED="false", GITHUB_RUN_ATTEMPT="2",
                             GITHUB_SHA=TREE, GITHUB_WORKFLOW_SHA=TREE, GITHUB_WORKFLOW_REF="other",
                             GITHUB_TRIGGERING_ACTOR="other", GITHUB_EVENT_NAME="workflow_dispatch",
                             ARTIFACT_POLICY="PUBLIC-CLI-7D-V1").items():
            with self.subTest(key=key), self.assertRaises(ValueError):
                promote.admit(env | {key: bad}, event)
        for target, diff in ((event, dict(before=COMMIT, after=PREVIOUS, inputs={}, ref=REF, deleted=True,
                                          created=True, forced=True)), (event, {"before": "0"*64}),
                             (event["repository"], dict(fork=True, id=1, private=True, default_branch="main")),
                             (event["sender"], dict(id=True, type="Bot", login="other"))):
            for key, bad in diff.items():
                with self.subTest(key=key), patch.dict(target, {key: bad}), self.assertRaises(ValueError):
                    promote.admit(env, event)


class OwnerTag(test_tag_test.TagFixture):
    start = -180

    def setUp(self):
        super().setUp()
        self.event.update(sender=OWNER)
        Path("event.json").write_bytes(ci.encode(self.event))
        os.environ.update(GITHUB_ACTOR="thejhh", GITHUB_TRIGGERING_ACTOR="thejhh", GITHUB_ACTOR_ID="905840")
        self.enterContext(patch.object(time, "time_ns", side_effect=count((NOW + self.start)*10**9, 10**8)))


class TransferFixture:
    producer = OwnerTag

    def job(self, j, begin, end):
        # The service reserves numbers between normal and post actions.
        steps = j["steps"]
        names = [*capacity.SETUP, *(s["name"] for s in steps),
                 *("Post " + s for s in reversed(capacity.SETUP[2:])), "Complete job"]
        j.update(created_at=begin, started_at=begin, completed_at=end, workflow_name=self.run["name"],
                 runner_id=500, runner_name="Hosted runner", runner_group_id=0, runner_group_name="GitHub Actions",
                 html_url=f"{self.run['html_url']}/job/{j['id']}", run_url=f"{promote.API}/runs/42",
                 check_run_url=f"https://api.github.com/repos/{ci.REPO}/check-runs/{j['id']}")
        j["steps"] = [dict(name=name, number=i, started_at=begin if i <= 7 else end,
                           completed_at=begin if i < 7 else end, status="completed", conclusion="success")
                      for name, i in zip(names, [*range(1, 10), *range(16, 20)], strict=True)]

    @classmethod
    def setUpClass(cls):
        # Exercise the production tag driver and packer once. The existing
        # fixture intercepts git, toolchains, builds and native commands.
        fixture = cls.fixture = cls.producer()
        cls.addClassCleanup(fixture.doCleanups)
        fixture.setUp()
        Path("source", promote.WORKFLOW).write_text(FLOW)
        shutil.copyfile(develop.ROOT / ".github/ci/tag_test.py", Path("source/.github/ci/tag_test.py"))
        cls.bodies = {}
        os.environ["ARTIFACT_POLICY"] = tag_package.POLICY
        for number, key in enumerate(ci.native.PLATFORMS, 10):
            fixture.select(key)
            fixture.tip = f"{number:064x}"
            Path("python.exe").write_bytes(test_ci.stub(key))
            tag_test.main()
            path, = Path("verified").iterdir()
            cls.bodies[number] = path.read_bytes()
            Path("verified").rename("verified-" + key)
        fixture.select("linux-x64")

    def setUp(self):
        self.env, self.event = inputs()
        self.now = self.enterContext(patch.object(promote.time, "time", return_value=NOW))
        self.git = self.enterContext(patch.object(develop, "git", side_effect=self.local))
        self.refs = dict(main=COMMIT, tag=COMMIT, utc_ns=NOW*10**9)
        self.live = self.enterContext(patch.object(tag_test, "live", return_value=self.refs))
        common = dict(head_sha=COMMIT, head_branch="v0.1.1", run_attempt=1, status="completed", conclusion="success")
        actor = self.event["sender"]
        self.run = dict(id=42, html_url=f"https://github.com/{ci.REPO}/actions/runs/42", workflow_id=88,
                        event="push", name=f"Native checks for {REF}", display_title=f"Native checks for {REF}",
                        path=ci.WORKFLOW, pull_requests=[], repository=self.event["repository"],
                        head_repository=dict(self.event["repository"]), head_commit=dict(id=COMMIT, tree_id=TREE),
                        actor=actor, triggering_actor=dict(actor), created_at=instant(-200),
                        updated_at=instant(-30), check_suite_id=33, run_number=3, previous_attempt_url=None,
                        **common)
        self.jobs, self.artifacts = [], []
        for number, (key, (image, _)) in enumerate(ci.native.PLATFORMS.items(), 10):
            body = self.bodies[number]
            digest = ci.digest(body)
            steps = [dict(name=name, status="completed", conclusion="success") for name in (
                check_develop.RULES_STEP, check_develop.TEST_STEP[ci.WORKFLOW], check_develop.UPLOAD,
                f"Bind artifact {number} sha256 {digest}")]
            self.jobs.append(dict(name=f"Build and test on {key}", run_id=42, id=number+100,
                                  started_at=instant(-195), completed_at=instant(-40),
                                  labels=[image], steps=steps, **common))
            url = f"{promote.API}/artifacts/{number}"
            self.artifacts.append(dict(id=number, name=tag_package.filename("0.1.1", 42, key),
                                       digest="sha256:"+digest, url=url, archive_download_url=url+"/zip",
                                       size_in_bytes=len(body), expired=False, created_at=instant(-60),
                                       updated_at=instant(-60),
                                       expires_at=instant(7*86400-60), workflow_run=dict(
                                           id=42, repository_id=ci.REPO_ID, head_repository_id=ci.REPO_ID,
                                           head_sha=COMMIT, head_branch="v0.1.1")))
        if self.producer is OwnerTag:
            for job in self.jobs:
                self.job(job, instant(-195), instant(-60))
        self.branch = {}
        for n, kinds in [(3, ["update"]), (4, ["deletion", "non_fast_forward"])]:
            rule = test_tag_test.rule(n, *kinds)
            rule["target"] = "branch"
            rule["conditions"]["ref_name"]["include"] = [promote.MAIN]
            self.branch[n] = rule
        self.data = {"workflows/tag-test.yml": dict(path=ci.WORKFLOW, state="active", id=88,
                                                    name="WATT develop tag tests"),
                     GET: dict(total_count=1, workflow_runs=[self.run]),
                     "runs/42/attempts/1/jobs?per_page=100": dict(total_count=6, jobs=self.jobs),
                     "runs/42/artifacts?per_page=100": dict(total_count=6, artifacts=self.artifacts)}
        self.blobs = self.bodies.copy()
        self.seen = []
        self.rule_reads = []

    def rulesets(self, number=None):
        self.assertFalse({"ACTIONS_READER", "RELEASE_WRITER"} & os.environ.keys())
        self.rule_reads.append(number)
        if number is None:
            return test_tag_test.public() + list(self.branch.values())
        if number in self.branch:
            return self.branch[number]
        return test_tag_test.public(number)

    def local(self, *args):
        self.assertFalse({"ACTIONS_READER", "RELEASE_WRITER"} & os.environ.keys())
        if args == ("rev-parse", "--is-shallow-repository"):
            return b"false\n"
        self.assertEqual(args, ("merge-base", "--is-ancestor", PREVIOUS, COMMIT))
        return b""

    def get(self, path):
        self.seen.append(path)
        return deepcopy(self.data[path])

    def download(self, number, size):
        self.assertEqual(size, len(self.blobs[number]))
        self.assertFalse({"ACTIONS_READER", "RELEASE_WRITER"} & os.environ.keys())
        return self.blobs[number]

    def verify(self):
        record = promote.admit(self.env, self.event)
        promote.verify(record, self)
        return record


class Transfer(TransferFixture, unittest.TestCase):
    def test_entry(self):
        Path("main.json").write_bytes(ci.encode(self.event))
        with (patch.dict(os.environ, self.env), patch.object(sys, "argv", ["promote.py"]),
              patch.object(promote.artifact_reader, "Reader", return_value=self) as reader):
            promote.main()
            reader.assert_called_once_with("inert")
        summary = Path("review.md").read_text()
        payload = summary.split("```json\n")[1].split("```")[0].encode()
        self.assertIn(ci.digest(payload), summary)
        result = json.loads(payload)
        self.assertIs(result["publication"], False)
        self.assertEqual(result["original"]["total_zip_bytes"], sum(map(len, self.bodies.values())))
        self.assertEqual(result["status"], "VERIFIED_FOR_REVIEW_ONLY")
        self.assertEqual(set(result["checked"]), set(ci.native.PLATFORMS))
        self.assertEqual([x["tests"] for x in result["checked"].values()], [244, 244, 237, 237, 245, 245])
        self.assertEqual(self.seen, list(self.data)*2)
        self.assertEqual(self.rule_reads, [None, 3, 4, None, 1, 2]*2)

    def test_promote_tag_behind_develop(self):
        # All six local develop snapshots have advanced. Promotion only
        # consults the live main and tag, including after downloading.
        for number, key in enumerate(ci.native.PLATFORMS, 10):
            _, row = verify_package.contents(self.bodies[number], f"watt-0.1.1-{key}.tar.gz")
            self.assertEqual(row["ancestry"], dict(ref="refs/remotes/origin/develop",
                                                   ancestor=COMMIT, tip=f"{number:064x}"))
        with patch.object(develop, "live_head", side_effect=AssertionError("unexpected branch lookup")):
            result = self.verify()
        self.assertEqual(result["source"], COMMIT)
        self.assertEqual(self.live.call_count, 2)
        self.live.assert_called_with(REF, main=True)
        for point in ("before", "after"):
            self.assertEqual(result[point], self.refs)
        # Advancing main to a newer untested commit cannot reuse the tag's approval.
        self.refs["main"] = "1"*64
        with self.assertRaisesRegex(ValueError, "STALE"):
            self.verify()

    def test_wrong_event_head(self):
        for key in ("id", "tree_id"):
            with patch.dict(self.event["head_commit"], {key: PREVIOUS}), self.assertRaises(ValueError):
                self.verify()

    def test_stale_or_non_fast_forward(self):
        for key in ("main", "tag"):
            for when in (0, 1):
                observations = [self.refs, self.refs]
                observations[when] = self.refs | {key: PREVIOUS}
                self.live.side_effect = observations
                with self.subTest(ref=key, point=when), self.assertRaisesRegex(ValueError, "STALE"):
                    self.verify()
        self.live.side_effect = None
        self.git.side_effect = [b"false\n", subprocess.CalledProcessError(1, ["git"])]
        with self.assertRaises(subprocess.CalledProcessError):
            self.verify()
        self.git.side_effect = [b"true\n"]
        with self.assertRaises(ValueError):
            self.verify()

    def test_evidence(self):
        job, item = self.jobs[0], self.artifacts[0]
        for target, bad in (
                (self.data[GET], dict(total_count=2, workflow_runs=[])),
                (self.data[GET], dict(workflow_runs=[self.run, self.run])),
                (self.data["workflows/tag-test.yml"], dict(id=89, state="disabled_manually", name="wrong")),
                (self.run, dict(workflow_id=90, run_attempt=2, conclusion="failure", status="in_progress",
                                path="old.yml", event="workflow_dispatch", head_sha=TREE, head_branch="v0.1.2",
                                display_title="other", updated_at=instant(-9))),
                (self.run["head_commit"], dict(tree_id=PREVIOUS)),
                (self.run["head_repository"], dict(id=345, fork=True, private=True)),
                (self.run["triggering_actor"], dict(login="other", id=124)),
                (job, dict(run_attempt=2, labels=["self-hosted"], steps=[], conclusion="skipped", head_sha=TREE,
                           completed_at=instant(-1), id=self.jobs[1]["id"])),
                (job["steps"][5], dict(conclusion="skipped", name="Setup")),
                (job["steps"][6], dict(conclusion="failure", name="Setup")),
                (job["steps"][7], dict(conclusion="skipped")),
                (job["steps"][8], dict(conclusion="skipped", name="Bind artifact 10 sha256 "+COMMIT)),
                (item, dict(expired=True, expires_at=instant(0), digest="sha256:"+TREE, name="other.zip",
                            id=11, size_in_bytes=0, archive_download_url="https://example.invalid", created_at=instant(-201))),
                (item["workflow_run"], dict(head_repository_id=3, repository_id=3, id=3, head_sha=TREE)),
        ):
            for key, bad_value in bad.items():
                with self.subTest(key=key, bad=bad_value), patch.dict(target, {key: bad_value}), self.assertRaises(ValueError):
                    self.verify()
        for seq in (self.artifacts, self.jobs):
            last = seq.pop()
            with self.assertRaises(ValueError):
                self.verify()
            seq.append(last)
        self.blobs[10] = b"x"+self.blobs[10][1:]
        with self.assertRaisesRegex(ValueError, "modified download"):
            self.verify()

    def test_seven_day_window(self):
        for item in self.artifacts:
            item["expires_at"] = instant(8*86400)
        deadline = NOW - 60 + 7*86400
        self.now.return_value = deadline - 1
        self.verify()
        for when in (deadline, deadline + 1):
            self.now.return_value = when
            with self.assertRaisesRegex(ValueError, "expired"):
                self.verify()
        self.now.return_value = NOW + 100
        self.artifacts[0]["expires_at"] = instant(100)
        with self.assertRaisesRegex(ValueError, "expired"):
            self.verify()

    def test_reread(self):
        original = self.download
        def changed(number, size):
            self.artifacts[0]["expired"] = True
            return original(number, size)
        with patch.object(self, "download", changed), self.assertRaises(ValueError):
            self.verify()

    def test_rules_required_again_after_download(self):
        original = self.rulesets

        def recheck(number=None):
            if len(self.rule_reads) == 6:
                raise ValueError("rules unavailable")
            return original(number)

        with patch.object(self, "rulesets", side_effect=recheck), self.assertRaisesRegex(ValueError, "rules unavailable"):
            self.verify()

    def test_repeatable_tar_and_wrong_architecture(self):
        name = "watt-0.1.1-linux-x64.tar.gz"
        archive, receipt = verify_package.contents(self.bodies[10], name)
        for key in ("linux-x64", "linux-arm64"):
            executable = test_ci.stub(key)
            build = receipt["binary"] | dict(sha256=ci.digest(executable))
            folder = Path("roundtrip-" + key)
            folder.mkdir()
            path = folder / name
            tag_package.package.cli_archive(path, "watt", executable, tag_package.licenses("0.1.1"), build)
            if key == "linux-x64":
                self.assertEqual(archive, path.read_bytes())
            else:
                with self.assertRaisesRegex(ValueError, "architecture"):
                    verify_package.cli_bytes(path.read_bytes(), name, build)

    def test_reject_incomplete_proof_receipts_even_with_new_zip_checksums(self):
        for number, key in enumerate(ci.native.PLATFORMS, 10):
            name = f"watt-0.1.1-{key}.tar.gz"
            archive, original = verify_package.contents(self.bodies[number], name)
            verify_package.verify(self.bodies[number], key, self.run, SNAPSHOT, RULES)
            for group, suite, changes in (
                    ("suites", "proof", dict(passed=11, filtered=1, names_sha256=TREE, status=1)),
                    ("additional", "watt", dict(passed=0, filtered=0, names_sha256=TREE,
                                                proof_report_sha256=TREE, status=1))):
                for field, value in [(None, None), *changes.items(), *[(field, None) for field in changes]]:
                    with self.subTest(key=key, suite=suite, field=field, value=value):
                        row = deepcopy(original)
                        if field is None:
                            del row[group][suite]
                        elif value is None:
                            del row[group][suite][field]
                        else:
                            row[group][suite][field] = value
                        body = tag_package.bundle(name, archive, row)
                        with self.assertRaises((ValueError, KeyError)):
                            verify_package.verify(body, key, self.run, SNAPSHOT, RULES)

    def test_malformed_envelopes(self):
        name = "watt-0.1.1-linux-x64.tar.gz"
        body = self.bodies[10]
        archive, receipt = verify_package.contents(body, name)
        self.assertEqual(tag_package.bundle(name, archive, receipt), body)
        def check(b):
            verify_package.verify(b, "linux-x64", self.run, SNAPSHOT, RULES)
        for blob in (body+b"x", body[:-1], body[32:], body.replace(b"receipt.json", b"receipt.link"),
                     body.replace(b"SHA256SUMS", b"CHECKSUMS!"), b""):
            with self.assertRaises((ValueError, verify_package.struct.error)):
                check(blob)
        # Recompute the enclosing ZIP and checksum. The nested facts still have to match.
        for target, bad in (
                (receipt, dict(version="0.1.0", tree=PREVIOUS, source=PREVIOUS, workflow_sha=PREVIOUS, attempt="2",
                               run_id="99", retention="disabled", platform="macos-x64", kind="old",
                               status="HOLD", smoke="failed", cli_sha256=TREE, lock_sha256=TREE, rulesets={})),
                (receipt["ancestry"], dict(ref="refs/heads/main", ancestor=PREVIOUS, tip="0"*64)),
                (receipt["before"], dict(develop=PREVIOUS, tag=PREVIOUS)),
                (receipt["after"], dict(tag=PREVIOUS)),
                (receipt["binary"], dict(sha256=TREE, version="0.1.0")),
                (receipt["build"], dict(status=False, elapsed_ns=10**19)),
                (receipt, dict(smoke_ns=10**19)),
                (receipt["after"], dict(utc_ns=receipt["before"]["utc_ns"]+5401*10**9)),
                (receipt["suites"]["ux"], dict(passed=1, names_sha256=TREE, harness="../bad", status=1, filtered=1,
                                              start_utc_ns=receipt["after"]["utc_ns"]+1))):
            for field, altered in bad.items():
                with self.subTest(field=field), patch.dict(target, {field: altered}), self.assertRaises(ValueError):
                    check(tag_package.bundle(name, archive, receipt))
        for bad in (archive+b"x", archive[:-1], archive[:8]+b"\0"+archive[9:],
                    archive[:9]+b"\0"+archive[10:]):
            with self.assertRaises(ValueError):
                check(tag_package.bundle(name, bad, receipt | {"archive_sha256": ci.digest(bad)}))


if __name__ == "__main__":
    unittest.main()
