"""Release admission, immutable source evidence and same-run artifact verification."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import tomllib

from platform_build import PLATFORMS, metadata
from npm_release import BOOTSTRAP, OWNER_SHA, registry_get, unique
from npm_platforms import PACKAGE, packages, verify_packages

REPO = "sendanor/watt"
VERSION = "0.1.0"
SOURCE = "21ddb0b0b820c73eca99c25a4d0060b24294cf54afb3c79be733be4a90b87ea7"
TREE = "116ee25ae6c77ba9396de7505ef5a6c1558104cd367ec434029400e36825f398"
LOCK = "3f43c96188d6231eee415150d3db7fb7a84c9408a59f04ddafd1053f7580646e"
# Independent acceptance recorded on ea33abb3. Re-review the entire tuple together.
RECORD = "4e3e843f378d92f507af905bca7d2436932a33a57eabd6b683d893142909a28b"
OFFLINE = "08dfbf32be33814470c93173f2d62f59446d40830e1a0eb759fab6286a81b8b8"
MAIN = "refs/heads/main"
TAG = "refs/tags/v" + VERSION
NPM = f"sendanor-watt-{VERSION}.tgz"
BOOTSTRAP_NOTE = (
    "The npm package uses the original 0.1.0 Linux x64 build from this "
    "source, produced independently of the release matrix."
)


def require(ok, message):
    if not ok:
        raise ValueError(message)


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def git(*args):
    return subprocess.check_output(["git", *args], text=True, timeout=60).strip()


def admit(env, refs):
    expected = dict(GITHUB_REPOSITORY=REPO, GITHUB_REPOSITORY_ID="1503826702",
                    GITHUB_REF=MAIN, GITHUB_REF_PROTECTED="true",
                    GITHUB_EVENT_NAME="workflow_dispatch", GITHUB_SERVER_URL="https://github.com",
                    GITHUB_WORKFLOW_REF=REPO + "/.github/workflows/release.yml@" + MAIN,
                    GITHUB_ACTIONS="true", RUNNER_ENVIRONMENT="github-hosted",
                    RELEASE_VERSION=VERSION, RELEASE_SOURCE=SOURCE)
    require(all(env.get(k) == v for k,v in expected.items()), "unapproved workflow context")
    control = env["GITHUB_SHA"]
    require(re.fullmatch("[0-9a-f]{64}", control) and env["GITHUB_WORKFLOW_SHA"] == control == env["REVIEWED_CONTROL"],
            "workflow must come from the selected main commit")
    require(refs == {MAIN:control, TAG:SOURCE}, "stale main or missing, annotated or moved tag")


def check_source():
    require(git("-C", "source", "rev-parse", "HEAD") == SOURCE and
            git("-C", "source", "rev-parse", "HEAD^{tree}") == TREE and
            not git("-C", "source", "status", "--porcelain", "--ignored"), "wrong source")
    require(sha(Path("source/Cargo.lock")) == LOCK and
            tomllib.loads(Path("source/Cargo.toml").read_text())["package"]["version"] == VERSION,
            "lock or version mismatch")


def guard():
    env = os.environ
    require(git("rev-parse", "HEAD") == env["GITHUB_SHA"] and
            git("rev-parse", "HEAD:CHANGELOG.md") == RECORD, "unreviewed acceptance record")
    lines = git("ls-remote", "--refs", "https://github.com/" + REPO + ".git", MAIN, TAG).splitlines()
    require(len(lines) == 2, "expected two refs")
    admit(env, {ref:oid for oid,ref in (line.split() for line in lines)})
    check_source()


def bootstrap():
    if VERSION == BOOTSTRAP:
        data = registry_get("@sendanor/watt/-/watt-0.1.0.tgz", 12 << 20)
        require(hashlib.sha256(data).hexdigest() == OWNER_SHA, "wrong initial npm package")
        with open("bootstrap.tgz", "xb") as target:
            target.write(data)


def receipt(env):
    require(env["APPROVED_VERSION"] == VERSION and re.fullmatch("[1-9][0-9]*",env["ARTIFACT_ID"])
            and re.fullmatch("[0-9a-f]{64}",env["EXPECTED"]), "assembly output missing or invalid")


def provenance():
    # Keep the distribution independent of the run number. Each receipt links
    # these bytes to one particular dispatch and attempt.
    return dict(control=os.environ["GITHUB_SHA"], workflow="release.yml",
                repository=REPO, tree=TREE, acceptance_blob=RECORD,
                offline_archive_sha256=OFFLINE)


def verify(folder, expected):
    names = {f"watt-{VERSION}-{p}.tar.gz" for p in PLATFORMS} | set(packages(VERSION).values())
    require(not folder.is_symlink() and {p.name for p in folder.iterdir()} ==
            names | {"MANIFEST.json","SHA256SUMS"}, "unexpected distribution")
    for p in folder.iterdir():
        require(p.is_file() and not p.is_symlink() and p.stat().st_nlink == 1, "linked asset")
    sums = folder / "SHA256SUMS"
    require(sha(sums) == expected, "wrong artifact from assembly")
    hashes = {n:sha(folder/n) for n in names}
    require(VERSION != BOOTSTRAP or hashes[NPM] == OWNER_SHA, "wrong bootstrap")
    manifest = folder / "MANIFEST.json"
    values = {**hashes, "MANIFEST.json":sha(manifest)}
    require(sums.read_bytes() == "".join(f"{values[k]}  {k}\n" for k in sorted(values)).encode(),
            "checksum mismatch")
    info = json.loads(manifest.read_bytes(), object_pairs_hook=unique)
    fields = dict(provenance=provenance(), assets=hashes, source=SOURCE,
                  version=VERSION, builds=info["builds"])
    if VERSION == BOOTSTRAP:
        fields["note"] = BOOTSTRAP_NOTE
    require(info == fields and set(info["builds"]) == set(PLATFORMS), "manifest mismatch")
    for name,row in info["builds"].items():
        require(re.fullmatch("[a-f0-9]{64}",row["sha256"]) and
                row == dict(metadata(name,SOURCE),sha256=row["sha256"]), "wrong native receipt")
    if VERSION != BOOTSTRAP:
        verify_packages(folder, VERSION, SOURCE,
                        {key: row["sha256"] for key, row in info["builds"].items()})
    return hashes[packages(VERSION)[PACKAGE]]


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("step", choices=("admit","source","assemble","seal","receipt","verify"))
    step = parser.parse_args().step
    if step in ("receipt","verify"):
        receipt(os.environ)
    if step == "receipt":
        raise SystemExit(0)
    guard()
    if step in ("admit","assemble"):
        bootstrap()
    if step in ("seal","verify"):
        seal = sha(Path("dist/SHA256SUMS")) if step == "seal" else os.environ["EXPECTED"]
        package = verify(Path("dist"),seal)
        if VERSION == BOOTSTRAP and step == "verify":
            from npm_release import present
            require(present(VERSION, (Path("dist") / NPM).read_bytes()), "bootstrap not published")
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as summary:
            print("Release", VERSION, "source", SOURCE, "control", os.environ["GITHUB_SHA"],
                  "run", os.environ["GITHUB_RUN_ID"], "attempt", os.environ["GITHUB_RUN_ATTEMPT"],
                  "SHA256SUMS", seal, file=summary)
        with open(os.environ["GITHUB_OUTPUT"], "a") as out:
            print("version=" + VERSION, file=out)
            print("seal=" + seal, file=out)
            print("package=" + package, file=out)
