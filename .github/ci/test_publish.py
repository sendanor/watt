"""Exercise the actual main job entry points with local, inert GitHub responses."""

from copy import deepcopy
import json
import os
from pathlib import Path
import subprocess
import sys
import unittest
from unittest.mock import patch

import ci
import promote
import publish
from test_artifact_reader import Reply
from test_promote import COMMIT, NOW, PREVIOUS, TransferFixture, instant

BOT = dict(type="Bot", login="github-actions[bot]", id=41898282)
ROOT = publish.ROOT
PATH = ROOT + "/123"


class Remote:
    def __init__(self):
        self.rows = []
        self.files = {}
        self.changes = []

    def request(self, method, path, body=None):
        if method == "GET":
            if path == ROOT + publish.PAGE:
                return deepcopy(self.rows)
            if path == PATH:
                return deepcopy(self.rows[0])
            if path == PATH + "/assets" + publish.PAGE:
                return deepcopy(self.rows[0]["assets"])
        if method == "POST" and path == ROOT and not self.rows:
            fields = json.loads(body)
            assert fields["draft"] and fields["tag_name"] == "v0.1.1" and fields["target_commitish"] == COMMIT
            self.rows.append(dict(fields, id=123, author=BOT, assets=[]))
            self.changes.append("draft")
            return deepcopy(self.rows[0])
        if method == "POST" and path.startswith(PATH + "/assets?name="):
            name = path.split("=")[1]
            assert name not in self.files and self.rows[0]["draft"]
            self.files[name] = body
            self.changes.append(name)
            item = dict(id=len(self.files), name=name, uploader=BOT, label=None, size=len(body),
                        state="uploaded", digest="sha256:" + ci.digest(body))
            self.rows[0]["assets"].append(item)
            return deepcopy(item)
        if method == "PATCH" and path == PATH and body == ci.encode({"draft": False}):
            assert self.rows[0]["draft"] and len(self.files) == 7
            self.rows[0]["draft"] = False
            self.changes.append("publish")
            return deepcopy(self.rows[0])
        raise AssertionError((method, path))


class Entry(TransferFixture, unittest.TestCase):
    def setUp(self):
        super().setUp()
        # No process may be launched in the review or writer. The fixture
        # intercepts the expected git operations separately.
        self.enterContext(patch.object(subprocess, "run", side_effect=AssertionError("execution")))
        self.enterContext(patch.object(subprocess, "Popen", side_effect=AssertionError("execution")))
        self.remote = Remote()
        self.request = self.remote.request
        self.out = self.enterContext(patch("builtins.print"))
        self.env["GITHUB_OUTPUT"] = "output-" + self.id()
        self.enterContext(patch.dict(os.environ, self.env))
        Path("main.json").write_bytes(ci.encode(self.event))

    def review(self):
        with (patch.object(sys, "argv", ["promote.py"]),
              patch.object(promote.artifact_reader, "Reader", return_value=self)):
            promote.main()
        line, = Path(self.env["GITHUB_OUTPUT"]).read_text().splitlines()
        self.assertRegex(line, r"^evidence=[0-9a-f]{64}$")
        os.environ.update(GITHUB_JOB="publish", EXPECTED_EVIDENCE=line.split("=")[1])
        return os.environ["EXPECTED_EVIDENCE"]

    def write(self):
        with (patch.object(sys, "argv", ["publish.py"]), patch.dict(os.environ, RELEASE_WRITER="inert-writer"),
              patch.object(publish, "Publisher", return_value=self) as api):
            publish.main()
            api.assert_called_once_with("inert-writer")
            self.assertNotIn("RELEASE_WRITER", os.environ)
        self.assertNotIn("inert-writer", str(self.out.call_args_list))
        return json.loads(self.out.call_args.args[0])

    def test_exact_bytes_and_no_op(self):
        with patch.object(self, "download", wraps=self.download) as fetch:
            evidence = self.review()
            self.refs["utc_ns"] += 1
            result = self.write()
            self.assertEqual(fetch.call_count, 12)
        self.assertEqual(result["evidence"], evidence)
        self.assertEqual(result["status"], "PUBLISHED")
        self.assertEqual(result["run"], 42)
        files = self.remote.files
        self.assertEqual(self.remote.changes, ["draft", *sorted(files), "publish"])
        self.assertEqual(len(files), 7)
        for number, key in enumerate(ci.native.PLATFORMS, 10):
            name = f"watt-0.1.1-{key}.tar.gz"
            self.assertEqual(files[name], promote.verify_package.contents(self.bodies[number], name)[0])
        self.assertEqual(files["SHA256SUMS"], "".join(f"{ci.digest(data)}  {name}\n"
                         for name, data in sorted(files.items()) if name != "SHA256SUMS").encode())
        self.assertEqual(self.write()["status"], "ALREADY_PUBLISHED")
        self.assertEqual(len(self.remote.changes), 9)

    def test_reject_between_jobs_before_any_write(self):
        self.review()
        for target, changes in (
                (os.environ, dict(GITHUB_JOB="verify", GITHUB_RUN_ATTEMPT="2", GITHUB_RUN_ID="88",
                                  EXPECTED_EVIDENCE=PREVIOUS, GITHUB_REF_PROTECTED="false")),
                (self.refs, dict(tag=PREVIOUS, main=PREVIOUS)),
                (self.run, dict(check_suite_id=51, run_number=6, run_attempt=3)),
                (self.jobs[0], dict(runner_id=999, runner_group_id=3, head_sha=PREVIOUS)),
                (self.jobs[1]["steps"][6], dict(started_at=instant(-60))),
                (self.branch[3], dict(updated_at=instant(-32))),
                (self.artifacts[2], dict(expired=True, expires_at=instant(-5), updated_at=instant(-55))),
                (self.blobs, {10: b"!" + self.blobs[10][1:]})):
            for key, wrong in changes.items():
                with self.subTest(key=key), patch.dict(target, {key: wrong}), self.assertRaises(ValueError):
                    self.write()
        self.assertEqual(self.remote.changes, [])

    def test_main_protections_and_actor(self):
        os.environ.pop("ACTIONS_READER")
        update, history = self.branch.values()
        update["bypass_actors"] = [dict(actor_type="User", actor_id=ci.OWNER[1], bypass_mode="always")]
        history["bypass_actors"] = []
        promote.main_rules(self)
        for obj, bad in (
                (update, dict(id=True, enforcement="evaluate", source="other", target="tag",
                              bypass_actors=[], rules=[{"type": "update", "parameters": {
                                  "update_allows_fetch_and_merge": True}}])),
                (history, dict(rules=[{"type": "deletion"}], bypass_actors=update["bypass_actors"])),
                (update["conditions"]["ref_name"], dict(exclude=["main"], include=["~ALL"])),
                (update["bypass_actors"][0], dict(actor_type="RepositoryRole", actor_id=23, bypass_mode="pull_request"))):
            for key, value in bad.items():
                with self.subTest(key=key), patch.dict(obj, {key: value}), self.assertRaises(ValueError):
                    promote.main_rules(self)
        with patch.dict(self.branch, {}, clear=True), self.assertRaises(ValueError):
            promote.main_rules(self)
        env = self.env | dict(GITHUB_ACTOR="other", GITHUB_TRIGGERING_ACTOR="other", GITHUB_ACTOR_ID="23")
        self.event["sender"].update(login="other", id=23)
        with self.assertRaises(ValueError):
            promote.admit(env, self.event)

    def test_previous_draft_or_conflicting_release(self):
        self.review()
        self.write()
        row, = self.remote.rows
        for target, changes in (
                (row, dict(draft=True, prerelease=True, author=BOT | {"id": 2}, assets=row["assets"][:-1],
                           body="other", target_commitish=PREVIOUS, tag_name="V0.1.1")),
                (row["assets"][0], dict(state="starter", size=0, digest="sha256:" + PREVIOUS, id=2,
                                        name="extra", uploader=BOT | {"type": "User"}))):
            for key, bad in changes.items():
                with self.subTest(key=key), patch.dict(target, {key: bad}), self.assertRaises(ValueError):
                    self.write()
        self.remote.rows *= 2
        with self.assertRaises(ValueError):
            self.write()
        self.assertEqual(len(self.remote.changes), 9)

    def test_no_retry_after_lost_response_or_partial_upload(self):
        self.review()
        for count in (1, 4, 9):
            def lose_response(*args):
                result = self.remote.request(*args)
                if len(self.remote.changes) == count:
                    raise TimeoutError
                return result
            self.remote = Remote()
            self.request = lose_response
            with self.assertRaises(TimeoutError):
                self.write()
            self.assertEqual(len(self.remote.changes), count)
            self.request = self.remote.request
            if count == 9:
                self.assertEqual(self.write()["status"], "ALREADY_PUBLISHED")
            else:
                with self.assertRaises(ValueError):
                    self.write()
            self.assertEqual(len(self.remote.changes), count)

    def test_recheck_before_publication(self):
        self.review()
        for case in ("main", "tag", "expiry", "late", "binding", "bypass", "list", "detail", "assets", "upload"):
            def race(method, path, body=None):
                answer = self.remote.request(method, path, body)
                if len(self.remote.files) == 7:
                    if case in ("main", "tag") and path == PATH + "/assets" + publish.PAGE:
                        self.refs[case] = PREVIOUS
                    elif case == "late" and path == PATH + "/assets" + publish.PAGE:
                        self.now.return_value += 7 * 86400
                    elif case == "expiry":
                        self.artifacts[0]["expired"] = True
                    elif case == "binding":
                        self.jobs[2]["steps"][8]["name"] = "Bind artifact 3 sha256 " + PREVIOUS
                    elif case == "bypass":
                        self.branch[4]["bypass_actors"] = ["owner"]
                    elif case == "list" and path == ROOT + publish.PAGE:
                        answer[0]["assets"].pop()
                    elif case == "detail" and path == PATH:
                        answer["assets"][0]["id"] = 99
                    elif case == "assets" and path == PATH + "/assets" + publish.PAGE:
                        answer[2]["digest"] = "sha256:" + PREVIOUS
                    elif case == "upload" and method == "POST":
                        answer["state"] = "starter"
                return answer
            self.remote = Remote()
            self.request = race
            self.now.return_value = NOW
            with (self.subTest(case=case), patch.dict(self.refs), patch.dict(self.artifacts[0]),
                  patch.dict(self.jobs[2]["steps"][8]), patch.dict(self.branch[4]), self.assertRaises(ValueError)):
                self.write()
            self.assertTrue(self.remote.rows[0]["draft"])
            self.assertNotIn("publish", self.remote.changes)


class Transport(unittest.TestCase):
    def setUp(self):
        self.api = publish.Publisher("inert")
        self.connect = self.enterContext(patch.object(publish, "HTTPSConnection"))

    def test_fixed_origins_no_redirect_or_mutation_retry(self):
        for status in (301, 302, 307, 401, 403, 404, 422, 429, 502):
            self.connect.reset_mock()
            self.connect.return_value.getresponse.return_value = Reply(status, b"private", ("Location", "https://invalid"))
            with self.subTest(status=status), self.assertRaises(ValueError):
                self.api.request("POST", PATH + "/assets?name=SHA256SUMS", b"test")
            self.connect.assert_called_once_with("uploads.github.com", timeout=30)
            self.connect.return_value.request.assert_called_once()
        for method, path, body in (("GET", "https://other.invalid", None), ("GET", ROOT + "?page=2", None),
                                   ("POST", ROOT + "/other", b"{}"), ("DELETE", PATH, None),
                                   ("PATCH", PATH, b"{}"), ("POST", PATH + "/assets?name=../x", b"a")):
            self.connect.reset_mock()
            with self.assertRaises(ValueError):
                self.api.request(method, path, body)
            self.connect.assert_not_called()

    def test_ambiguous_metadata(self):
        for reply in [Reply(200, b"[]", ("Link", "another page")), Reply(200, b'{"a":1,"a":2}'),
                      Reply(200, b"[]", ("Content-Length", "1"))]:
            self.connect.return_value.getresponse.return_value = reply
            with self.assertRaises(ValueError):
                self.api.request("GET", ROOT + publish.PAGE)
        self.assertEqual(self.connect.call_args.args[0], "api.github.com")
