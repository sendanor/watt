"""Offline release policy checks. PyYAML is needed only for these local tests."""
from contextlib import chdir
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import yaml

import control as gate
import package_cli
import platform_build
from test_platform import stub


ROOT = Path(__file__).resolve().parents[2]
CONTROL = "a" * 64
PLATFORMS = platform_build.PLATFORMS
PINS = {
    "actions/checkout": "3d3c42e5aac5ba805825da76410c181273ba90b1",
    "actions/download-artifact": "9000827ccba6bdab643e8b6fd33ac0654aef8333",
    "actions/upload-artifact": "cf430e030ddbb5b0abf93d22962f4752f3646cd9",
    "actions/setup-python": "6d4fd22b20465ccc0f7354476588e8df7c9ca0e0",
    "actions/setup-node": "8fccf151e3ba8038c300f83b40c8fd1e94f9c5ce",
}


def policy(doc):
    check = gate.require
    check(doc["on"] == {"workflow_dispatch": ""} and doc["permissions"] == {}, "event or permissions")
    check(doc["env"]["RELEASE_SOURCE"] == gate.SOURCE and
          doc["env"]["RELEASE_VERSION"] == gate.VERSION, "wrong target")
    jobs = doc["jobs"]
    check(set(jobs) == {"admit","build","assemble","draft","npm","finalize"}, "jobs")
    for key, job in jobs.items():
        for clause in ("github.repository_id == '1503826702'", "github.repository == 'sendanor/watt'",
                       "github.event_name == 'workflow_dispatch'", "github.ref == 'refs/heads/main'",
                       "github.ref_protected", "github.event.repository.fork == false",
                       "vars.WATT_RELEASE_CONTROL == github.sha", "github.event.repository.default_branch == 'main'"):
            check(clause in job["if"] and clause in jobs["admit"]["if"], "guard")
        wanted = {"contents":"read"}
        if key in ("draft","finalize"):
            wanted = {"contents":"write"}
            check(job["environment"] == "github-release", "GitHub protection")
        if key == "npm":
            wanted = {"id-token":"write"}
            check(job["environment"] == "npm-production" and
                  "needs.assemble.outputs.version != '0.1.0'" in job["if"], "npm protection")
        check(job["permissions"] == wanted, "permission drift")
        if key == "build":
            matrix = job["strategy"]["matrix"]["include"]
            check(job["runs-on"] == "${{ matrix.image }}" and len(matrix) == 6 and
                  {r["platform"]:r["image"] for r in matrix} == {p:t[0] for p,t in PLATFORMS.items()}, "matrix")
        else:
            check(job["runs-on"] == "ubuntu-24.04", "runner")
        refs = []
        for step in job["steps"]:
            if "uses" in step:
                action, pin = step["uses"].split("@")
                check(PINS.get(action) == pin, "action drift")
                options = step["with"]
                if action == "actions/checkout":
                    check(options.get("persist-credentials") == "false", "checkout credentials")
                    refs.append(options["ref"])
                if action == "actions/setup-node":
                    check(options["package-manager-cache"] == "false", "shared cache")
                if action == "actions/download-artifact" and key != "assemble":
                    check(options["artifact-ids"] == "${{ needs.assemble.outputs.bundle }}" and
                          set(options) == {"artifact-ids","path"}, "foreign artifact")
        check(refs == ["${{ github.sha }}","${{ env.RELEASE_SOURCE }}"], "checkout pins")
        if key in ("draft","npm","finalize"):
            runs = [s["run"] for s in job["steps"] if "run" in s]
            for name in ("seal","version","bundle"):
                check("needs.assemble.outputs." + name + " != ''" in job["if"], "empty output")
            check(runs[:-1] == ["git config --global core.autocrlf false",
                                "python scripts/release/control.py receipt",
                                "python scripts/release/control.py verify"], "privileged commands")
            check(runs[-1].startswith("python scripts/release/" + (
                "npm_release.py " if key == "npm" else "github_release.py " + key + " ")), "writer")
    writer = jobs["npm"]["steps"][-1]
    check(writer["env"]["REVIEWED_SEAL"] == "${{ steps.verify.outputs.seal }}" and
          '--dist dist --seal "$REVIEWED_SEAL"' in writer["run"], "npm distribution pin")
    check(jobs["draft"]["needs"] == "assemble" and jobs["npm"]["needs"] == ["assemble","draft"]
          and jobs["finalize"]["needs"] == ["assemble","draft","npm"], "release order")


class Control(unittest.TestCase):
    def test_workflow(self):
        text = (ROOT / ".github/workflows/release.yml").read_text()
        self.assertNotRegex(text, r"secrets\.|pull_request|issue_comment|repository_dispatch|workflow_run|self-hosted|actions/cache")
        parse = lambda value: yaml.load(value, Loader=yaml.BaseLoader)
        policy(parse(text))
        for old,new in (("workflow_dispatch:", "pull_request:"),("contents: read","contents: write"),
                        ("id-token: write","contents: write"),("persist-credentials: false","persist-credentials: true"),
                        ("refs/heads/main","refs/heads/develop"),(gate.SOURCE,CONTROL),
                        ("steps.verify.outputs.seal","steps.verify.outputs.package"),
                        (PINS["actions/checkout"],"main"),("ubuntu-24.04","self-hosted")):
            with self.subTest(change=new), self.assertRaises(ValueError):
                policy(parse(text.replace(old,new)))

    def test_context(self):
        env = dict(GITHUB_REPOSITORY=gate.REPO, GITHUB_REPOSITORY_ID="1503826702",
                   GITHUB_REF=gate.MAIN, GITHUB_REF_PROTECTED="true", GITHUB_ACTIONS="true",
                   GITHUB_EVENT_NAME="workflow_dispatch", GITHUB_SERVER_URL="https://github.com",
                   GITHUB_WORKFLOW_REF=gate.REPO + "/.github/workflows/release.yml@" + gate.MAIN,
                   GITHUB_SHA=CONTROL,GITHUB_WORKFLOW_SHA=CONTROL, REVIEWED_CONTROL=CONTROL,
                   RELEASE_SOURCE=gate.SOURCE, RELEASE_VERSION=gate.VERSION, RUNNER_ENVIRONMENT="github-hosted")
        refs = {gate.MAIN:CONTROL,gate.TAG:gate.SOURCE}
        gate.admit(env,refs)
        for k in env:
            with self.subTest(key=k), self.assertRaises(ValueError):
                gate.admit({**env,k:"unknown"},refs)
        for refs2 in ({}, {gate.MAIN:CONTROL}, {**refs,gate.TAG:CONTROL}, {**refs,gate.MAIN:gate.SOURCE}):
            self.assertRaises(ValueError,gate.admit,env,refs2)
        for event in ("pull_request","pull_request_target","workflow_run","issue_comment","repository_dispatch","push"):
            self.assertRaises(ValueError,gate.admit,dict(env,GITHUB_EVENT_NAME=event),refs)
        self.assertRaises(ValueError,gate.admit,dict(env,GITHUB_REPOSITORY="fork/watt"),refs)

    def test_download_receipt(self):
        env = dict(APPROVED_VERSION=gate.VERSION, ARTIFACT_ID="123", EXPECTED="b"*64)
        gate.receipt(env)
        for k in env:
            for bad in ("", "123,234", "0.1.1"):
                self.assertRaises(ValueError,gate.receipt,{**env,k:bad})

    def test_same_run_assets(self):
        self.enterContext(chdir(self.enterContext(tempfile.TemporaryDirectory())))
        self.enterContext(patch.dict(os.environ,GITHUB_SHA=CONTROL))
        Path("source").mkdir()
        for f in ("Cargo.lock","Cargo.toml","rust-toolchain.toml","LICENSE"):
            Path("source",f).write_bytes((ROOT/f).read_bytes())
        fake = b"offline bootstrap fixture"
        Path("bootstrap.tgz").write_bytes(fake)
        for module, name in ((package_cli,"BOOTSTRAP_SHA"),(gate,"OWNER_SHA")):
            self.enterContext(patch.object(module,name,package_cli.digest(fake)))
        for p in PLATFORMS:
            d = Path("incoming",p)
            d.mkdir(parents=True)
            data = stub(p)
            (d/platform_build.executable(p)).write_bytes(data)
            row = dict(platform_build.metadata(p,gate.SOURCE),sha256=package_cli.digest(data))
            (d/"build.json").write_bytes(platform_build.encode(row))
        dist = Path("dist")
        package_cli.assemble(gate.VERSION,gate.SOURCE,Path("incoming"),dist)
        seal = gate.sha(dist/"SHA256SUMS")
        self.assertEqual(gate.verify(dist,seal),gate.OWNER_SHA)
        self.assertRaises(ValueError,gate.verify,dist,"0"*64)
        for asset in dist.iterdir():
            original = asset.read_bytes()
            asset.write_bytes(original+b"!")
            self.assertRaises(ValueError,gate.verify,dist,seal)
            asset.write_bytes(original)
        (dist/".unexpected").touch()
        self.assertRaises(ValueError,gate.verify,dist,seal)


if __name__ == "__main__":
    unittest.main()
