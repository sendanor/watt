"""Exercise the exact Git advertisement boundary without a network or a native build."""

import os
from pathlib import Path
import subprocess
import unittest
from unittest.mock import Mock, patch

import promote
import tag_refs as refs
import tag_test as tag
import test_tag_test as fixture


REF, SHA = fixture.REF, fixture.SHA
ROW = f"{SHA}\t{REF}\n".encode()
MAIN = f"{SHA}\trefs/heads/main\n".encode()


def reply(out=ROW, err=b"", code=0):
    proc = Mock(returncode=code)
    proc.communicate.return_value = out, err
    return proc


def timeout(out=None, err=None, drained=(b"", b""), status=None):
    proc = Mock(returncode=None)
    proc.poll.return_value = None

    def communicate(timeout):
        if timeout > 2:
            raise subprocess.TimeoutExpired("git", 30, out, err)
        proc.returncode = status if status is not None else (-9 if refs.os.name == "posix" else 1)
        if isinstance(drained, Exception):
            raise drained
        return drained

    proc.communicate.side_effect = communicate
    return proc


class Reads(unittest.TestCase):
    def setUp(self):
        self.open = self.enterContext(patch.object(refs, "Popen"))
        self.clock = self.enterContext(patch.object(refs, "time"))
        self.clock.monotonic.return_value = 0
        self.stop = self.enterContext(patch.object(os, "killpg", create=True))

    def test_exact_pair_after_timeout(self):
        first = timeout()
        self.open.side_effect = first, reply(MAIN + ROW)
        hostile = dict(GIT_CONFIG_COUNT="1", GIT_CONFIG_KEY_0="http.proxy", GIT_CONFIG_VALUE_0="other",
                       GIT_DIR="untrusted", GIT_SSL_NO_VERIFY="1", GIT_ASKPASS="bad", SSH_ASKPASS="bad",
                       GIT_TRACE="1", HTTPS_PROXY="bad", RULES_READER="bad", ACTIONS_READER="bad")
        with patch.dict(os.environ, hostile):
            observed = promote.observe(dict(source=SHA, ref=REF))
        self.assertEqual(observed["tag"], observed["main"])
        self.assertEqual(self.open.call_count, 2)
        self.assertEqual([c.kwargs["timeout"] for c in first.communicate.call_args_list], [30, 2])
        self.clock.sleep.assert_called_once_with(1)
        for call in self.open.call_args_list:
            args, kw = call.args[0], call.kwargs
            self.assertEqual(args[-6:], ["ls-remote", "--refs", "--exit-code", tag.develop.REMOTE,
                                       REF, "refs/heads/main"])
            for setting in ("credential.helper=", "http.extraHeader=", "http.followRedirects=false",
                            "http.sslVerify=true"):
                self.assertIn(setting, args)
            self.assertEqual(kw["stdin"], subprocess.DEVNULL)
            env = kw["env"]
            self.assertFalse(hostile.keys() & env.keys())
            self.assertEqual((env["GIT_ALLOW_PROTOCOL"], env["GIT_TERMINAL_PROMPT"],
                              env["GIT_CONFIG_NOSYSTEM"], env["GIT_CONFIG_GLOBAL"]),
                             ("https", "0", "1", os.devnull))
            self.assertEqual(env["HOME"], kw["cwd"])

    def test_no_retry_of_error_or_ambiguous_capture(self):
        late = timeout()
        late.poll.return_value = 2
        for bad in (reply(b""), reply(b"", code=2), reply(b"", code=128), reply(err=b"warning"),
                    reply(b"", b"denied", 128), reply(ROW[:-1]), reply(ROW + b"\n"), reply(ROW*2),
                    reply(b"invalid\n"), reply(ROW.replace(b"tags", b"heads")), reply(b"\xff\n"),
                    timeout(out=b"x"), timeout(err=b"x"), timeout(drained=(b"x", b"")),
                    timeout(drained=(b"", b"x")), timeout(drained=(None, b"")),
                    timeout(drained=subprocess.TimeoutExpired("git", 2)), late, timeout(status=128)):
            with self.subTest(bad=bad):
                self.open.reset_mock()
                self.open.side_effect = bad, reply()
                with self.assertRaises(ValueError):
                    tag.live(REF)
                self.open.assert_called_once()
        self.clock.sleep.assert_not_called()

    def test_windows_exit_one_during_kill_is_not_a_clean_timeout(self):
        # Simulate both outcomes without changing the OS seen by tempfile.
        windows = Mock(name="Windows", environ=os.environ, path=os.path, devnull="nul")
        windows.name = "nt"
        with patch.object(refs, "os", windows):
            raced = timeout()
            raced.kill.side_effect = lambda: setattr(raced, "returncode", 1)
            self.open.side_effect = [raced]
            with self.assertRaises(ValueError):
                tag.live(REF)
            self.clock.sleep.assert_not_called()
            hung = timeout()
            self.open.side_effect = hung, reply()
            self.assertEqual(tag.live(REF)["tag"], SHA)
            hung.kill.assert_called_once_with()
            self.stop.assert_not_called()

    def test_no_late_answer_or_third_attempt(self):
        for answers in ((timeout(), timeout()), (timeout(), reply(MAIN)),
                        (timeout(), reply(MAIN.replace(SHA.encode(), b"b"*64)+ROW))):
            self.open.reset_mock()
            self.open.side_effect = answers
            with self.assertRaises(ValueError):
                promote.observe(dict(source=SHA, ref=REF))
            self.assertEqual(self.open.call_count, 2)
        for slow in ("sleep", "reply"):
            def backoff(delay):
                self.clock.monotonic.return_value = 65 if slow == "sleep" else 40

            def late_reply(timeout):
                self.assertEqual(timeout, 25)
                self.clock.monotonic.return_value = 65
                return ROW, b""

            self.open.reset_mock()
            self.clock.monotonic.return_value = 0
            self.clock.sleep.side_effect = backoff
            last = reply()
            last.communicate.side_effect = late_reply
            self.open.side_effect = timeout(), last
            with self.assertRaises(ValueError):
                tag.live(REF)
            self.assertEqual(self.open.call_count, 1 if slow == "sleep" else 2)


class IntelMac(fixture.TagFixture):
    suites = ["cli", "ux", "disk", "environment", "proof", "watt"]

    def setUp(self):
        super().setUp()
        self.select("macos-x64")
        self.enterContext(patch.object(os, "killpg", create=True))
        self.sleep = self.enterContext(patch.object(refs.time, "sleep"))

    def test_only_final_read_repeats(self):
        # The Intel Mac in run 53222863199 reached this point after packed smoke.
        with patch.object(refs, "Popen", side_effect=[reply(), timeout(), reply()]) as start:
            tag.entry([])
        self.sleep.assert_called_once_with(1)
        self.assertEqual(start.call_count, 3)
        self.assertEqual(self.calls, self.suites)
        self.assertEqual((len(self.smoked), len(self.packed_smoke)), (7, 7))
        self.assertIn("retain=true", Path("outputs").read_text())

    def test_no_upload_on_missing_or_stale_final_evidence(self):
        for case, (answers, status, suites) in enumerate((
                ([timeout(), timeout()], "HOLD", []),
                ([reply(), timeout(), timeout()], "HOLD", self.suites),
                ([reply(), timeout(out=b"x")], "HOLD", self.suites),
                ([reply(), timeout(), reply(b"b"*64 + ROW[64:])], "STALE", self.suites))):
            self.select("macos-x64")  # Each entry consumes its own rules evidence.
            summary = f"result-{case}.md"
            with (patch.dict(os.environ, GITHUB_STEP_SUMMARY=summary),
                  patch.object(refs, "Popen", side_effect=answers) as start,
                  self.assertRaises(ValueError)):
                tag.entry([])
            self.assertEqual(start.call_count, len(answers))
            self.assertEqual(self.calls, suites)
            self.assertIn(f'"status": "{status}"', Path(summary).read_text())
            self.assertFalse(Path("outputs").exists())
            self.assertFalse(Path("verified").exists())
