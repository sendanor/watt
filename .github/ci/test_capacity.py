"""Offline cross-attempt API and package checks. No workflow dispatches."""

from copy import deepcopy
from itertools import count
import os
from pathlib import Path
import time
import unittest
from unittest.mock import patch

import artifact_reader
import capacity
import check_develop
import ci
import develop
import tag_package
import tag_test
import test_ci
import test_promote as main
import test_tag_test
import verify_package

RUN = "runs/42"
FIRST = RUN + "/attempts/1"
SECOND = RUN + "/attempts/2/jobs?per_page=100"
ALL = RUN + "/jobs?filter=all&per_page=100"
ZIPS = RUN + "/artifacts?per_page=100"
API = "https://api.github.com/repos/sendanor/watt"
OWNER = dict(login="thejhh", id=905840, type="User")


def clock(start):
    return patch.object(time, "time_ns", side_effect=count((main.NOW + start) * 10**9, 10**8))


class Owner(test_tag_test.TagFixture):
    def setUp(self):
        super().setUp()
        self.event.update(sender=OWNER)
        Path("event.json").write_bytes(ci.encode(self.event))
        os.environ.update(GITHUB_ACTOR="thejhh", GITHUB_TRIGGERING_ACTOR="thejhh", GITHUB_ACTOR_ID="905840")
        self.enterContext(clock(-1000))


class Retry(main.TransferFixture, unittest.TestCase):
    producer = Owner

    def job(self, j, begin, end):
        # The service reserves numbers between normal and post actions.
        steps = j["steps"]
        names = [*capacity.SETUP, *(s["name"] for s in steps),
                 *("Post " + s for s in reversed(capacity.SETUP[2:])), "Complete job"]
        j.update(created_at=begin, started_at=begin, completed_at=end, workflow_name=self.run["name"],
                 runner_id=500, runner_name="Hosted runner", runner_group_id=0, runner_group_name="GitHub Actions",
                 html_url=f"{self.run['html_url']}/job/{j['id']}", run_url=f"{API}/actions/{RUN}",
                 check_run_url=f"{API}/check-runs/{j['id']}")
        j["steps"] = [dict(name=name, number=i, started_at=begin if i <= 7 else end,
                           completed_at=begin if i < 7 else end, status="completed", conclusion="success")
                      for name, i in zip(names, [*range(1, 10), *range(16, 20)], strict=True)]

    def setUp(self):
        super().setUp()
        at = main.instant
        first = self.run
        first.update(actor=OWNER, triggering_actor=OWNER, conclusion="failure", check_suite_id=33, run_number=3,
                     previous_attempt_url=None, created_at=at(-1200), updated_at=at(-250))
        self.data[FIRST] = first
        for job, item in zip(self.jobs, self.artifacts, strict=True):
            self.job(job, at(-1199), at(-260))
            item.update(created_at=at(-260), updated_at=at(-260))
        self.mac, = [j for j in self.jobs if j["name"] == "Build and test on macos-arm64"]
        self.item, = [a for a in self.artifacts if "macos-arm64" in a["name"]]
        self.artifacts.remove(self.item)
        self.data[ZIPS]["total_count"] = 5
        self.mac.update(steps=[], runner_id=0, runner_group_id=0, runner_name="", runner_group_name="",
                        conclusion="cancelled", completed_at=at(-299))
        self.check = {k: self.mac[k] for k in ("id", "name", "head_sha", "html_url", "started_at", "completed_at",
                                               "status", "conclusion")}
        url = self.mac["check_run_url"]
        self.check.update(pull_requests=[], app=dict(id=15368, slug="github-actions", name="GitHub Actions"),
                          url=url, details_url=self.mac["html_url"], check_suite={"id": 33},
                          output=dict(annotations_url=url+"/annotations", annotations_count=2))
        # The exact provider wording in the original v0.1.3 capacity cancellation.
        self.notes = [dict(path=".github", blob_href=f"https://github.com/{ci.REPO}/blob/{main.COMMIT}/.github",
                           start_line=1, end_line=1, start_column=None, end_column=None,
                           annotation_level=k, message=v, title="", raw_details="") for k, v in [
            ("failure", "The job was not acquired by Runner of type hosted even after multiple attempts"),
            ("notice", "Due to capacity constraints, jobs targeting macOS arm64 runners may experience longer queue times.")]]
        running = dict(status="in_progress", conclusion=None, run_attempt=2)
        self.current = first | running | dict(previous_attempt_url=f"{API}/actions/{FIRST}",
                                             updated_at=at(-180), check_suite_id=34)
        self.data[RUN] = self.current
        self.data[main.GET]["workflow_runs"] = [self.current]
        self.new = self.mac | running | dict(id=777, steps=deepcopy(self.jobs[0]["steps"][5:9]))
        self.job(self.new, at(-175), None)
        self.done = deepcopy(self.new["steps"])
        self.new["steps"] = self.new["steps"][:7]
        self.new["steps"][5].update(status="in_progress", conclusion=None, completed_at=None)
        self.new["steps"][6].update(status="pending", conclusion=None, started_at=None)
        self.data[SECOND] = dict(total_count=1, jobs=[self.new])
        self.data[ALL] = dict(total_count=7, jobs=[self.new, *self.jobs])
        self.enterContext(patch.dict(os.environ, GITHUB_RUN_NUMBER="3", GITHUB_RUN_ATTEMPT="2", CI_CHECK_ID="777"))
        test_ci.NativeFixture.select(self.fixture, ci.RETRY_PLATFORM)
        Path("python.exe").write_bytes(test_ci.stub(ci.RETRY_PLATFORM))

    def capacity_check(self, number):
        self.assertEqual(number, self.mac["id"])
        return deepcopy((self.check, self.notes))

    def admit(self):
        def tree(*args):
            self.assertNotIn("RULES_READER", os.environ)
            self.assertEqual(args, ("rev-parse", "--verify", "HEAD^{tree}"))
            return main.TREE.encode()
        with (patch.dict(os.environ, RULES_READER="inert", GITHUB_OUTPUT="admission"),
              patch.object(artifact_reader, "Reader", return_value=self),
              patch.object(develop, "git", side_effect=tree)):
            tag_test.entry(["--check-rules"])
            self.assertNotIn("RULES_READER", os.environ)
        return Path("admission").read_text().split("evidence=")[-1].strip()

    def finish(self):
        proof = self.admit()
        # Run the actual tag entry point and packer with simulated native commands.
        with (patch.dict(os.environ, RULES_EVIDENCE=proof), clock(-120),
              patch.object(develop, "git", side_effect=self.fixture.history),
              patch.object(tag_test, "live", side_effect=lambda ref: dict(tag=main.COMMIT, utc_ns=time.time_ns()))):
            tag_test.entry([])
        path = Path("verified/watt-ci-v0.1.1-42-2-macos-arm64.zip")
        self.blobs[self.item["id"]] = path.read_bytes()
        path.parent.rename(self.id())
        self.item.update(name=path.name, created_at=main.instant(-40), updated_at=main.instant(-40))
        self.artifacts.append(self.item)
        self.data[ZIPS]["total_count"] = 6
        self.new.update(status="completed", conclusion="success", completed_at=main.instant(-40), steps=self.done)
        self.current.update(status="completed", conclusion="success", updated_at=main.instant(-30))
        for step in self.done[6:]:
            step.update(completed_at=main.instant(-40))
            if step["number"] > 7:
                step.update(started_at=main.instant(-40))
        self.bind(self.item, self.new, self.blobs[self.item["id"]])

    def bind(self, item, job, body):
        self.blobs[item["id"]] = body
        digest = ci.digest(body)
        item.update(size_in_bytes=len(body), digest="sha256:" + digest)
        job["steps"][8].update(name=f"Bind artifact {item['id']} sha256 {digest}")

    def test_owner_retry_to_review(self):
        self.finish()
        with (patch.object(artifact_reader, "PublicReader", return_value=self), patch("builtins.print") as out):
            check_develop.check("42")
            self.assertIn("TAG_VERIFIED_AT_SHA", out.call_args.args[0])
            self.assertIn("Total ZIP bytes " + str(sum(map(len, self.blobs.values()))), str(out.call_args_list))
            self.data["runs/43"] = self.current
            with self.assertRaisesRegex(ValueError, "different requested run"):
                check_develop.check("43")
        reviewed = self.verify()
        self.assertIs(reviewed["publication"], False)
        self.assertEqual(reviewed["status"], "VERIFIED_FOR_REVIEW_ONLY")
        self.assertEqual(reviewed["original"]["capacity"]["original_job"], self.mac["id"])
        self.assertEqual(reviewed["original"]["job_attempts"],
                         {j["name"]: 2 if j is self.mac else 1 for j in self.jobs})
        self.assertEqual(sum(r["tests"] for r in reviewed["checked"].values()), 1374)

    def test_ambiguous_capacity(self):
        for obj, mutations in [
                (self.run, dict(conclusion="success", run_attempt=True, head_sha=main.TREE, check_suite_id=True)),
                (self.mac, dict(runner_name="assigned", runner_id=False, runner_group_id=1, runner_group_name="hosted",
                                steps=[{}], conclusion="failure", completed_at=main.instant(-300))),
                (self.check, dict(pull_requests=[{}], check_suite=dict(id=34), head_sha=main.TREE, id=self.new["id"])),
                (self.check["app"], dict(id=999, slug="other")),
                (self.notes[0], dict(path="file.rs", message="runner error", start_line=True)),
                (self.current, dict(triggering_actor=OWNER | dict(id=123), previous_attempt_url=None, run_attempt=3,
                                    updated_at=main.instant(8), run_number=4)),
                (self.new, dict(id=18, name=self.jobs[0]["name"], labels=["macos-latest"], runner_id=0)),
                (self.new["steps"][1], dict(conclusion="failure", number=1, started_at=main.instant(1))),
                (self.new["steps"][5], dict(status="completed")),
                (self.jobs[0], dict(run_attempt=2, conclusion="failure", steps=self.jobs[0]["steps"][1:])),
                (self.data[ALL], dict(total_count=8, jobs=self.jobs)),
                (self.data[SECOND], dict(jobs=[self.new, self.jobs[0]])),
                (self.artifacts[0], dict(expired=True, expires_at=main.instant(-1), digest="sha256:"+main.TREE)),
                (os.environ, dict(CI_CHECK_ID="778", GITHUB_RUN_NUMBER="4", GITHUB_ACTOR="other"))]:
            for key, value in mutations.items():
                with self.subTest(key=key), patch.dict(obj, {key: value}), self.assertRaises(SystemExit):
                    self.admit()
        self.assertFalse(self.fixture.calls)
        self.assertFalse(Path("admission").exists())

    def test_receipt_must_belong_to_this_attempt(self):
        self.finish()
        name = "watt-0.1.1-macos-arm64.tar.gz"
        archive, receipt = verify_package.contents(self.blobs[self.item["id"]], name)
        for changes in (dict(attempt="1"), dict(capacity={}), dict(run_id="43"),
                        dict(before=dict(tag=main.COMMIT, utc_ns=(main.NOW-503)*10**9))):
            self.bind(self.item, self.new, tag_package.bundle(name, archive, receipt | changes))
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                self.verify()

    def test_stale_after_admission(self):
        proof = self.admit()
        for value in (proof.split(":777:")[0], proof.replace(":777:", ":778:"), proof[:-1]+"ff"):
            with patch.dict(os.environ, RULES_EVIDENCE=value), self.assertRaises(ValueError):
                tag_test.entry([])
        self.assertFalse(self.fixture.calls)
        self.finish()
        self.current["run_attempt"] = 3
        with self.assertRaises(ValueError):
            self.verify()

    def test_changed_history_at_consumption(self):
        self.finish()
        for obj, changes in (
                (self.current, dict(conclusion="failure", status="in_progress", head_branch="v0.1.2")),
                (self.run, dict(workflow_id=37, check_suite_id=34, head_sha=main.PREVIOUS)),
                (self.new, dict(run_attempt=1, runner_id=0, conclusion="cancelled")),
                (self.item, dict(name=self.artifacts[0]["name"], id=1, expired=True)),
                (self.artifacts[0], dict(expired=True, updated_at=main.instant(8))),
                (self.jobs[0], dict(runner_id=781, id=777, run_attempt=2)),
                (self.data[ALL], dict(total_count=6)),
                (self.notes[1], dict(message="cancelled by user"))):
            for key, value in changes.items():
                with self.subTest(key=key), patch.dict(obj, {key: value}), self.assertRaises(ValueError):
                    self.verify()
        self.verify()
        # A concurrent rerun after selection must invalidate the review.
        def changed(number, size):
            self.current["run_attempt"] = 3
            return self.blobs[number]
        with patch.object(self, "download", changed), self.assertRaises(ValueError):
            self.verify()
