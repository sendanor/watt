"""Offline checks for the automatic develop tag workflow. No tag or network is needed."""

import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import tomllib
import unittest
from unittest.mock import Mock, patch

import yaml

import artifact_reader
import check_develop as review
import ci
import develop as dev
import tag_refs
import tag_test as tag
from test_artifact_reader import Reply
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


def public(number=None):
    return {None: [CREATE, PROTECT], 1: CREATE, 2: PROTECT}[number]


def run_tag_step(script, env, reply):
    """Run the actual Bash and Python with only a local fake Git on PATH."""
    bash = shutil.which("bash")
    with tempfile.TemporaryDirectory() as path:
        root = Path(path)
        for command in ("python", "python3"):
            (root / command).symlink_to(sys.executable)
        reader = root / "source/.github/ci/tag_refs.py"
        reader.parent.mkdir(parents=True)
        shutil.copyfile(tag_refs.__file__, reader)
        git = root / "git"
        git.write_text(f"#!{bash}\n" + r"""
case "$*" in
  *"ls-remote --refs --exit-code https://github.com/sendanor/watt.git refs/tags/v0.1."*)
    printf '%s\n' "$(<"${0%/*}/reply")" ;;
  "config --global core.autocrlf false"|"config --global core.eol lf") ;;
  *) exit 2 ;;
esac
""")
        git.chmod(0o700)
        (root / "reply").write_bytes(reply.encode())
        return subprocess.run([bash, "--noprofile", "--norc", "-eo", "pipefail", "-c", script],
                              env=env | {"PATH": path}, cwd=root, capture_output=True).returncode


def finished(response):
    proc = Mock(returncode=response.returncode)
    proc.communicate.return_value = (response.stdout, response.stderr)
    return proc


class Policy(unittest.TestCase):
    def test_exact_workflow(self):
        doc = yaml.load(FLOW, Loader=fixtures.Unique)
        self.assertEqual(ci.digest(FLOW), "0bc9cd58c2e4b7b421763730f0c60d2f92a43a4bfe167a418d689696de19e0e0")
        self.assertEqual(doc["on"], {"push": {"tags": ["v0.1.[1-9]", "v0.1.[1-9][0-9]+"]}})
        self.assertEqual(doc["permissions"], {})
        self.assertEqual(list(doc["jobs"]), ["native"])
        self.assertEqual(JOB["permissions"], {"contents": "read", "actions": "read", "checks": "read"})
        self.assertEqual(JOB["env"], {"GIT_TERMINAL_PROMPT": "0"})
        self.assertEqual(JOB["strategy"], {"fail-fast": "false", "matrix": {"include": [
            dict(platform=k, image=row[0], arch=k.split("-")[1]) for k, row in ci.native.PLATFORMS.items()]}})
        self.assertEqual(JOB["concurrency"]["cancel-in-progress"], "false")
        self.assertIn("github.ref_name", JOB["concurrency"]["group"])
        self.assertIn("matrix.platform", JOB["concurrency"]["group"])
        first, checkout, python, node, rules, last, upload, bind = JOB["steps"]
        self.assertEqual(rules["name"], review.RULES_STEP)
        self.assertEqual(rules["run"], "python -IBS source/.github/ci/tag_test.py --check-rules")
        self.assertTrue(all(("RULES_READER" in s.get("env", {})) == (s is rules) for s in JOB["steps"]))
        self.assertEqual(checkout["with"], {"ref": "${{ github.sha }}", "path": "source",
                                             "fetch-depth": "0", "persist-credentials": "false"})
        for step in (checkout, python, node):
            self.assertRegex(step["uses"], r"^actions/(checkout|setup-python|setup-node)@[0-9a-f]{40}$")
        self.assertEqual(last["run"], "python -IBS source/.github/ci/tag_test.py")
        for text in (b"secret", b"WATT_CI_PACKAGE_APPROVAL", b"refs/heads/main", b": write", b"self-hosted", b"publish"):
            self.assertNotIn(text, FLOW)

    def test_actual_pre_checkout_script(self):
        script = JOB["steps"][0]["run"]
        # The first step cannot trust files from the repository before checkout.
        inline = script.split("<<'PY'\n", 1)[1].split("\nPY\n", 1)[0] + "\n"
        self.assertEqual(inline.encode(), Path(tag_refs.__file__).read_bytes())

        def run(name="v0.1.1", **changes):
            ref = "refs/tags/" + name
            env = dict(PATH="", RUNNER_ENVIRONMENT="github-hosted", GITHUB_REF=ref, GITHUB_RUN_ATTEMPT="1",
                       GITHUB_REF_NAME=name, GITHUB_REF_TYPE="tag", GITHUB_REF_PROTECTED="true",
                       GITHUB_ACTOR_ID="123", GITHUB_SHA=SHA, GITHUB_WORKFLOW_SHA=SHA,
                       GITHUB_WORKFLOW_REF=f"{ci.REPO}/{tag.WORKFLOW}@{ref}", TAG=SHA, BRANCH=SHA)
            env.update(changes)
            return run_tag_step(script, env, env["TAG"] + "\t" + ref)
        self.assertEqual(run(RUNNER_OS="Windows"), 0)
        for n in (1, 9, 10, 111):
            self.assertEqual(run(f"v0.1.{n}"), 0)
        retry = dict(GITHUB_RUN_ATTEMPT="2", GITHUB_ACTOR="thejhh", GITHUB_TRIGGERING_ACTOR="thejhh",
                     GITHUB_ACTOR_ID="905840", CI_PLATFORM="macos-arm64")
        self.assertEqual(run(**retry), 0)
        for key in retry:
            self.assertNotEqual(run(**(retry | {key: "3"})), 0)
        for tag_name in ("v0.1.0", "v0.1.01", "v0.1.1a", "v0.1.1/2", "V0.1.1", "v0.1.1-rc", "develop"):
            self.assertNotEqual(run(tag_name), 0)
        self.assertEqual(run(BRANCH=OTHER), 0)
        for value in ("", SHA+"\t"+REF+"\n"+SHA, "0"*64):
            self.assertNotEqual(run(TAG=value), 0)
        for key in ("TAG", "GITHUB_WORKFLOW_SHA", "GITHUB_WORKFLOW_REF", "GITHUB_REF_TYPE",
                    "GITHUB_REF_PROTECTED", "RUNNER_ENVIRONMENT"):
            self.assertNotEqual(run(**{key: OTHER}), 0)

    def test_pinned_checkout_with_advancing_develop(self):
        # A detached source and new develop commits in an isolated SHA-256 graph.
        # No network, tag writes or changes to the caller's repository.
        env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
        env.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull)
        with (tempfile.TemporaryDirectory() as path, patch.object(dev, "SOURCE", Path(path)),
              patch.dict(os.environ, env, clear=True)):
            dev.git("init", "--quiet", "--template=", "--object-format=sha256")
            tree = dev.git("write-tree").decode().strip()

            def commit(parent, text):
                parents = ["-p", parent] if parent else []
                return dev.git("-c", "user.name=Test", "-c", "user.email=test@example.invalid",
                               "commit-tree", tree, *parents, "-m", text).decode().strip()

            base = commit(None, "base")
            source = commit(base, "reviewed")
            other = commit(base, "unrelated")
            dev.git("checkout", "--detach", "--quiet", source)
            tip = source
            for stage in ("at review", "before first runner", "between runners"):
                if stage != "at review":
                    tip = commit(tip, stage)
                dev.git("update-ref", tag.DEVELOP_SNAPSHOT, tip)
                self.assertEqual(tag.ancestry(source), dict(
                    ref="refs/remotes/origin/develop", tip=tip, ancestor=source))
                self.assertEqual(dev.git("rev-parse", "HEAD").decode().strip(), source)
            dev.git("update-ref", tag.DEVELOP_SNAPSHOT, other)
            with self.assertRaises(subprocess.CalledProcessError):
                tag.ancestry(source)

    def test_history_required(self):
        for output in ([b"true\n"], [b"false\n", b""], [b"false\n", b"0"*64+b"\n"],
                       [b"false\n", (SHA+"\n").encode(), b"tag\n"]):
            with patch.object(dev, "git", side_effect=output), self.assertRaises(ValueError):
                tag.ancestry(SHA)

    def test_raw_remote_refs(self):
        for main in (False, True):
            names = [REF, "refs/heads/main"] if main else [REF]
            rows = [f"{SHA}\t{r}\n" for r in names]
            def read(lines):
                response = subprocess.CompletedProcess(["git"], 0, "".join(lines).encode(), b"")
                with patch.object(tag_refs, "Popen", return_value=finished(response)) as invoke:
                    try:
                        return tag.live(REF, main=main)
                    finally:
                        args = invoke.call_args.args[0]
                        self.assertEqual(args[args.index("ls-remote"):],
                                         ["ls-remote", "--refs", "--exit-code", dev.REMOTE, *names])
            for valid in (rows, list(reversed(rows))):
                self.assertEqual(read(valid)["tag"], SHA)
            for invalid in (rows[1:], rows[:-1], rows*2, rows+[f"{OTHER}\t{dev.BRANCH}\n"],
                            [f"{SHA}\t{REF}^{{}}\n", *rows[1:]], [f"{'0'*64}\t{REF}\n", *rows[1:]]):
                with self.assertRaises(ValueError):
                    read(invalid)

    def test_rule_coverage(self):
        reader = Mock(rulesets=Mock(side_effect=public))
        self.assertEqual(tag.protection(123, reader), dict(creation=[1], immutable=[2]))
        for bad in (dict(enforcement="evaluate"), dict(target="branch"), dict(source="other"),
                    dict(conditions=dict(ref_name=dict(include=["refs/tags/test*"], exclude=[]))),
                    dict(conditions=dict(ref_name=dict(include=["refs/tags/v0.1.*"], exclude=[REF]))),
                    dict(conditions=dict(ref_name=dict(include={"refs/tags/v*": True}, exclude=[]))),
                    dict(rules={}), dict(rules=[dict(type="update")]), dict(bypass_actors=[dict(actor_type="Team")])):
            with patch.dict(PROTECT, bad), self.assertRaises(ValueError):
                tag.protection(123, reader)
        for data in ([], [CREATE], [PROTECT], [CREATE, CREATE, PROTECT], [CREATE, PROTECT]*50,
                     [CREATE | dict(name="changed"), PROTECT], [CREATE, PROTECT | dict(updated_at="changed")]):
            with self.assertRaises(ValueError):
                tag.protection(123, Mock(rulesets=Mock(side_effect=lambda n=None: data if n is None else public(n))))
        for extra in (CREATE, PROTECT):
            third = extra | dict(id=3)
            with self.assertRaises(ValueError):
                tag.protection(123, Mock(rulesets=Mock(side_effect=[[CREATE, PROTECT, third], CREATE, PROTECT, third])))
        for kind, uid in (("User", 9), ("Team", True), ("Team", -1), ("OrganizationAdmin", 123)):
            wrong = [dict(actor_type=kind, actor_id=uid, bypass_mode="always")]
            with patch.dict(CREATE, bypass_actors=wrong), self.assertRaises(ValueError):
                tag.protection(123, reader)

    def test_version_pair(self):
        version = tomllib.loads((dev.ROOT / "Cargo.toml").read_text())["package"]["version"]
        with patch.object(tag, "SOURCE", dev.ROOT):
            tag.check_version("refs/tags/v" + version)
            self.assertIn(f'"watt {version}\\0a\\00"', (dev.ROOT / "bootstrap/shell.watt").read_text())
            with self.assertRaises(ValueError):
                tag.check_version("refs/tags/v0.1.0")


def proof_report():
    """Reconstruct the unit's CLI transcript independently of the driver's digest."""
    lines = []
    valid = "checked total return, no trap and contract"
    replay = "replayed counterexample"
    rejected = "verified builds reject counterexample evidence"
    missing = "missing evidence"
    other = "missing evidence for this scope"

    def finding(scope, reason, name="identity"):
        status, evidence = "unknown", "null"
        if reason == valid:
            status, evidence = "proved", '{"steps":0}' if name == "a" else '{"steps":1}'
        elif reason == replay:
            status, evidence = "disproved", '{"actual":1,"inputs":[0]}'
        assumptions = "valid Wasm 2.0 integer semantics, abstract resources"
        if scope == "ir":
            assumptions += ", trusted WATT front end before linking and guards"
        lines.extend([f"{scope} {name} {status}: {reason}",
                      f"  assumptions: {assumptions}", f"  evidence: {evidence}"])

    for reason in (missing, other):
        finding("ir", reason)
        finding("wasm", valid)
    for exports in (["identity"], ["a", "identity"]):
        for selected in ("ir", "wasm"):
            for command in ("prove", "verify", "build"):
                for scope in ("ir", "wasm"):
                    for name in exports:
                        reason = missing if command == "prove" else other
                        if scope == selected:
                            reason = valid if name == "a" else replay
                        finding(scope, rejected if command == "build" else reason, name)
    finding("ir", other, "a")
    finding("ir", other)
    finding("wasm", "missing claim", "a")
    finding("wasm", "stale certificate")
    for reason in ("expected i32 inputs and one i32 result", "unsupported module section in proof profile"):
        finding("ir", reason)
        finding("wasm", reason)
    finding("ir", other)
    finding("wasm", "postcondition remains open")
    for _ in range(2):
        finding("ir", "invalid certificate")
        finding("wasm", "invalid certificate")
    return "\n".join(lines) + "\n"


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
        self.enterContext(patch.object(dev, "identity", return_value=dict(tree=OTHER, files=99, source_inventory=SHA)))
        self.tip = SHA
        self.enterContext(patch.object(dev, "git", side_effect=self.history))
        self.enterContext(patch.object(win, "machine", side_effect=win.MACHINES.__getitem__))
        self.enterContext(patch.object(sys, "executable", str(Path("python.exe").resolve())))
        self.enterContext(patch.object(tag_refs, "Popen", side_effect=self.start_git))
        self.smoked = []
        self.packed_smoke = []
        self.stage_rules()

    def select(self, key):
        super().select(key)
        if hasattr(self, "tip"):
            self.stage_rules()

    def stage_rules(self):
        # Each GitHub step receives a new output file and process environment.
        with tempfile.TemporaryDirectory() as path:
            output = Path(path) / "output"
            with (patch.dict(os.environ, GITHUB_OUTPUT=str(output), RULES_READER="fixture-token"),
                  patch.object(artifact_reader.Reader, "rulesets", side_effect=public)):
                tag.entry(["--check-rules"])
                self.assertNotIn("RULES_READER", os.environ)
            raw = output.read_text()
            self.assertRegex(raw, r"\Aevidence=[a-f0-9]{64}:1:2\n\Z")
            os.environ["RULES_EVIDENCE"] = raw.removeprefix("evidence=").strip()

    def history(self, *args):
        if args == ("rev-parse", "--is-shallow-repository"):
            return b"false\n"
        if args == ("show-ref", "--verify", "--hash", "refs/remotes/origin/develop"):
            return (self.tip + "\n").encode()
        if args == ("cat-file", "-t", self.tip):
            return b"commit\n"
        self.assertEqual(args, ("merge-base", "--is-ancestor", SHA, self.tip))
        if self.fault == "unrelated":
            raise subprocess.CalledProcessError(1, ["git"])
        return b""

    def start_git(self, args, **kwargs):
        return finished(self.command(args, **kwargs))

    def command(self, args, **kwargs):
        self.assertNotIn("RULES_READER", os.environ)
        self.assertNotIn("RULES_READER", kwargs.get("env", {}))
        self.assertNotIn("RULES_EVIDENCE", os.environ)
        if args[0] == "git":
            self.assertEqual(args[-5:], ["ls-remote", "--refs", "--exit-code", dev.REMOTE, REF])
            self.lookups += 1
            moved = self.fault == "moved" and self.lookups == 2
            oid = OTHER if self.fault == "annotated" or moved else SHA
            deleted = self.fault == "deleted" or (self.fault == "lost" and self.lookups == 2)
            refs = "" if deleted else f"{oid}\t{REF}\n"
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
            if suite == "watt" or suite == "source_tools":
                names = ["proof::tests::build_never_enters_replay_in_either_scope"] if suite == "watt" else []
                if self.key in win.MACHINES:
                    names.extend(win.EXTRA[suite])
                self.assertTrue(names)
                self.assertEqual(args[5:8], ["--locked", "--release", "--no-fail-fast"])
                self.assertEqual(args[8], "--bin" if suite == "watt" else "--test")
                self.assertEqual(args[10:14], ["--target", self.target, "--target-dir", self.cli.parents[2]])
                self.assertEqual(args[14:], ["--", "--exact", *names])
                self.calls.append(suite)
                exe = self.cli.parent / "deps" / f"{suite}-1111111111111111{self.cli.suffix}"
                exe.write_bytes(fixtures.stub(self.key) + suite.encode())
                n = len(names)
                text = f"running {n} test" + ("s" if n != 1 else "") + "\n"
                for name in names:
                    report = proof_report() if name.startswith("proof::") else ""
                    text += f"test {name} ... {report}ok\n"
                text += f"test result: ok. {n} passed; 0 failed; 0 ignored; 0 measured; 1 filtered out; finished in 0.1s"
                if self.key in win.MACHINES:
                    text = text.replace("\n", "\r\n")
                return subprocess.CompletedProcess(args, int(self.fault == suite), text.encode(), b"")
            self.assertNotIn("--", args)
            result = super().command(args, **kwargs)
            result.stderr = b""
            return result
        return super().command(args, **kwargs)


class Native(TagFixture):
    def test_api_denial_stops_before_native_work(self):
        # A rules list denial stopped macOS ARM64 on the first protected tag.
        with (patch.dict(os.environ, RULES_READER="fixture-token"),
              patch.object(artifact_reader, "HTTPSConnection") as connect,
              patch.object(artifact_reader.time, "sleep") as sleep):
            connect.return_value.getresponse.return_value = Reply(403, b"rate limit exceeded")
            with self.assertRaises(SystemExit) as error:
                tag.entry(["--check-rules"])
            self.assertEqual(str(error.exception), "HOLD: Cannot verify repository rules (HTTP 403)")
            connect.assert_called_once()
            sleep.assert_not_called()
            self.assertNotIn("RULES_READER", os.environ)
        self.assertIn('"status": "HOLD"', Path("linux-x64.md").read_text())
        self.assertEqual((self.lookups, self.calls), (0, []))
        self.assertFalse(Path("outputs").exists())
        self.assertFalse(Path("verified").exists())

    def test_isolated_rules_entry(self):
        with (patch.dict(os.environ, RULES_READER="fixture-token"),
              patch.object(artifact_reader.Reader, "rulesets", return_value=[]) as fetch,
              self.assertRaisesRegex(SystemExit, "HOLD")):
            tag.entry(["--check-rules"])
        fetch.assert_called_once_with()
        self.assertIn('"status": "HOLD"', Path("linux-x64.md").read_text())
        self.assertNotIn("fixture-token", Path("linux-x64.md").read_text())
        self.assertFalse(Path("outputs").exists())
        for bad in ("", "not a token"):
            with (patch.dict(os.environ, RULES_READER=bad),
                  patch.object(artifact_reader.Reader, "rulesets") as fetch, self.assertRaises(SystemExit)):
                tag.entry(["--check-rules"])
            fetch.assert_not_called()
        with (patch.dict(os.environ, RULES_READER="fixture-token", GITHUB_RUN_ATTEMPT="2"),
              patch.object(artifact_reader.Reader, "rulesets") as fetch, self.assertRaises(SystemExit)):
            tag.entry(["--check-rules"])
        fetch.assert_not_called()
        self.assertEqual((self.lookups, self.calls), (0, []))

    def test_step_binding(self):
        good = os.environ["RULES_EVIDENCE"]
        for bad in ("", good + "\n", good[:-1] + "3", good.replace(":1:2", ":2:1"),
                    tag.proof(tag.admit(), dict(creation=[1], immutable=[1]))):
            with patch.dict(os.environ, RULES_EVIDENCE=bad), self.assertRaises(ValueError):
                tag.entry([])
        with patch.dict(os.environ, RULES_READER="fixture-token"), self.assertRaises(ValueError):
            tag.entry([])
        with patch.dict(os.environ, GITHUB_RUN_ID="43"), self.assertRaises(ValueError):
            tag.entry([])
        self.select("linux-arm64")
        with patch.dict(os.environ, RULES_EVIDENCE=good), self.assertRaises(ValueError):
            tag.entry([])
        self.assertEqual((self.lookups, self.calls), (0, []))

    def test_all_six_native_paths(self):
        for i, key in enumerate(ci.native.PLATFORMS, 1):
            with self.subTest(key=key):
                self.tip = str(i)*64  # Newer snapshots before and between jobs.
                self.select(key)
                Path("python.exe").write_bytes(fixtures.stub(key))
                self.lookups = 0
                self.smoked.clear()
                self.packed_smoke.clear()
                tag.entry([])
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
                self.assertEqual(record["ancestry"], dict(ref="refs/remotes/origin/develop",
                                                         tip=self.tip, ancestor=SHA))
                for point in ("before", "after"):
                    self.assertEqual(record[point]["tag"], SHA)
                    self.assertNotIn("develop", record[point])
                count = dict(linux=243, macos=236, windows=232)[key.split("-")[0]]
                self.assertEqual(sum(r["passed"] for r in record["suites"].values()), count)
                self.assertEqual(sum(r["passed"] for r in record["additional"].values()), 13 if key in win.MACHINES else 1)
                self.assertEqual(record["suites"]["proof"]["passed"], 12)
                unit = record["additional"]["watt"]
                self.assertEqual(unit["passed"], 2 if key in win.MACHINES else 1)
                self.assertEqual(unit["proof_report_sha256"], ci.digest(proof_report().encode()))
                self.assertEqual(record["retention"], "public-cli-7d-v1")
                self.assertEqual(record["packed_smoke"], "passed")
                self.assertEqual(len(list(Path("verified").iterdir())), 1)
                self.assertIn("retain=true", Path("outputs").read_text())
                Path("verified").rename("verified-" + key)
                Path("outputs").rename("outputs-" + key)

    def test_incomplete_proof_checks_never_reach_packaging(self):
        for key in ("linux-x64", "macos-arm64", "windows-x64"):
            changes = [
                ("proof", b"0 filtered out", b"1 filtered out"),
                ("proof", b" ... ok", b" ... ignored"),
                ("proof", b"test ", b"test wrong_"),
                ("watt", win.PROOF_UNIT.encode(), b"wrong_unit"),
                ("watt", b"replayed counterexample", b"changed counterexample"),
                ("watt", b"1 filtered out", b"0 filtered out"),
            ]
            eol = "\n"
            if key in win.MACHINES:
                eol = "\r\n"
                changes.append(("watt", win.EXTRA["watt"][0].encode(), win.PROOF_UNIT.encode()))
            changes.append(("watt", proof_report().replace("\n", eol).encode(), b""))
            for suite, old, new in changes:
                def changed(args, **kwargs):
                    result = self.command(args, **kwargs)
                    if args[3:5] == ["cargo", "test"] and args[9] == suite:
                        self.assertIn(old, result.stdout)
                        result.stdout = result.stdout.replace(old, new, 1)
                    return result

                with self.subTest(key=key, suite=suite, old=old[:40]):
                    self.select(key)
                    Path("python.exe").write_bytes(fixtures.stub(key))
                    with patch.object(subprocess, "run", changed), self.assertRaisesRegex(ValueError, suite):
                        tag.entry([])
                    self.assertFalse(Path("verified").exists())
                    self.assertFalse(Path("outputs").exists())
                    self.assertFalse(self.packed_smoke)

    def test_develop_advances_after_native_tests(self):
        self.select("linux-x64")
        execute = win.execute

        def finish_tests(*args):
            archive = execute(*args)
            self.tip = OTHER
            return archive

        with patch.object(win, "execute", side_effect=finish_tests):
            tag.main()
        self.assertEqual(self.tip, OTHER)
        self.assertEqual(self.lookups, 2)
        lookups = [call.args for call in dev.git.call_args_list if call.args[0] == "show-ref"]
        self.assertEqual(lookups, [("show-ref", "--verify", "--hash", tag.DEVELOP_SNAPSHOT)])
        record = json.loads(Path("linux-x64.md").read_text().split("```json\n")[1].split("```")[0])
        self.assertEqual(record["ancestry"]["tip"], SHA)
        self.assertEqual(record["after"]["tag"], SHA)
        self.assertEqual(record["source"], SHA)
        self.assertEqual(record["status"], "CASES_PASSED_AT_SHA")
        self.assertIn("retain=true", Path("outputs").read_text())

    def test_held_or_stale(self):
        self.select("windows-arm64")
        Path("python.exe").write_bytes(fixtures.stub(self.key))
        for fault in ("annotated", "deleted", "lost", "moved", "source_tools", "renamed", "missing", "cli", "smoke"):
            with self.subTest(fault=fault), patch.dict(os.environ, GITHUB_STEP_SUMMARY=fault + ".md"):
                self.fault = fault
                self.lookups = 0
                self.calls.clear()
                with self.assertRaises(ValueError):
                    tag.main()
                expected = [] if fault in ("deleted", "annotated") else [*ci.SUITES, "proof", "watt", "source_tools"]
                self.assertEqual(self.calls, expected)
                text = Path(fault + ".md").read_text()
                self.assertIn('"status": "' + ("STALE" if fault in ("annotated", "moved") else "HOLD") + '"', text)

    def test_unrelated_source_denied_before_any_build(self):
        self.tip = OTHER
        self.fault = "unrelated"
        with self.assertRaises(subprocess.CalledProcessError):
            tag.main()
        self.assertEqual((self.lookups, self.calls), (0, []))
        self.assertFalse(Path("verified").exists())
        self.assertFalse(Path("outputs").exists())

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
        with (patch.dict(os.environ, RULES_READER="fixture-token"),
              patch.object(artifact_reader.Reader, "rulesets", return_value=[]), self.assertRaises(ValueError)):
            tag.check_rules()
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
                   event="push", name=f"Native checks for {REF}", display_title=f"Native checks for {REF}",
                   workflow_id=88, path=tag.WORKFLOW, pull_requests=[],
                   repository=repo, head_repository=repo, actor=actor, triggering_actor=actor,
                   head_commit=dict(id=SHA, tree_id=OTHER), **common)
        workflow = dict(id=88, name="WATT develop tag tests", state="active", path=tag.WORKFLOW)
        rules = dict(name=review.RULES_STEP, **status)
        step = dict(name=review.TEST_STEP[tag.WORKFLOW], **status)
        upload = dict(name=review.UPLOAD, **status)
        jobs = [dict(id=i, name=f"Build and test on {k}", run_id=42, steps=[rules, step, upload, dict(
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

        def check(data=run, rows=jobs, oid=SHA, final=run):
            answers = [data, dict(total_count=len(rows), jobs=rows), workflow,
                       dict(total_count=len(items), artifacts=items), final]
            with (patch.object(review, "read", side_effect=answers),
                  patch.object(dev, "live_head", side_effect=AssertionError("unexpected branch lookup")),
                  patch.object(tag, "live", return_value=dict(tag=oid))):
                review.check("42")

        with patch("builtins.print") as messages:
            check()
            messages.assert_any_call("Total ZIP bytes 21")
            self.assertIn(f"TAG_VERIFIED_AT_SHA {REF} {SHA}", messages.call_args.args[0])
            self.assertNotIn("CURRENT", str(messages.call_args_list))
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
        for bad in (dict(id=89), dict(id=True), dict(name=run["name"]), dict(state="disabled"), dict(path="old")):
            with patch.dict(workflow, bad), self.assertRaises(ValueError):
                check()
        for initial in ([], [step, rules], [rules, rules, step], [rules | dict(conclusion="skipped"), step], [step]):
            with self.assertRaises(ValueError):
                check(rows=[jobs[0] | dict(steps=initial + jobs[0]["steps"][2:]), *jobs[1:]])
        without = [j | dict(steps=[rules, step] + [s | {"conclusion": "skipped"} for s in j["steps"][2:]])
                   for j in jobs]
        with self.assertRaises(ValueError):
            check(rows=without)
        with self.assertRaises(ValueError):
            check(rows=[without[0], *jobs[1:]])
        with self.assertRaises(ValueError):
            check(oid=OTHER)
        for change in (dict(run_attempt=2), dict(status="in_progress"), dict(updated_at="2027-01-01T11:00:01Z"),
                       dict(head_commit=dict(id=SHA, tree_id=SHA))):
            with self.assertRaises(ValueError):
                check(final=run | change)
        for diff in (dict(head_branch="develop"), dict(event="workflow_dispatch"), dict(run_attempt=2),
                     dict(path=".github/workflows/ci.yml"), dict(head_branch="v0.1.0"),
                     dict(name=workflow["name"]), dict(display_title="old"), dict(workflow_id=87)):
            with self.assertRaises(ValueError):
                check(data=run | diff)
        for rows in (jobs[:-1], [jobs[0] | dict(steps=[]), *jobs[1:]], [*jobs[:-1], jobs[0]]):
            with self.assertRaises(ValueError):
                check(rows=rows)


if __name__ == "__main__":
    unittest.main()
