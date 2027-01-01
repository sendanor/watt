"""Build the event revision of a new protected development tag, without publishing."""

import json
import os
from pathlib import Path
import re
import subprocess
import sys
import time
import tomllib
import urllib.request

sys.path.insert(0, str(Path(__file__).resolve().parent))
import ci
import develop
import tag_package
import windows_native
from ci import REPO, SOURCE, require

WORKFLOW = ci.WORKFLOW
TAG = re.compile(r"refs/tags/v0[.]1[.][1-9][0-9]*")
RULES = f"https://api.github.com/repos/{REPO}/rulesets"
DEVELOP_SNAPSHOT = "refs/remotes/origin/develop"


def admit():
    job, event = ci.admit()
    require(event["created"] is True and event["before"] == "0" * 64
            and event["repository"]["default_branch"] == "develop", "expected a new develop tag")
    sender = event["sender"]
    require(sender["type"] == "User" and type(sender["id"]) is int and sender["id"] > 0
            and str(sender["id"]) == os.environ["GITHUB_ACTOR_ID"]
            and sender["login"] == os.environ["GITHUB_ACTOR"]
            and re.fullmatch("[a-zA-Z0-9-]+", sender["login"]), "unexpected tag creator")
    key = os.environ["CI_PLATFORM"]
    require(os.environ.get("ARTIFACT_POLICY") == tag_package.POLICY, "unreviewed artifact policy")
    job.update(kind=tag_package.KIND, status="HOLD", source=job["workflow_sha"],
               retention=tag_package.POLICY,
               platform=key, build=dict(platform=key), image=os.environ["CI_IMAGE"],
               creator=sender["login"], creator_id=sender["id"])
    return job


def public_rules(path):
    # No credential or administrative API is needed to read public rules.
    url = RULES + path
    request = urllib.request.Request(url, headers={"Cache-Control": "no-cache"})
    with urllib.request.urlopen(request, timeout=20) as response:
        require(response.status == 200 and response.url == url, "unexpected ruleset response")
        return json.load(response)


def protection(actor_id):
    """Check public rule coverage. The owner must independently audit hidden bypasses."""
    def active(rule):
        return (rule["target"] == "tag" and rule["enforcement"] == "active"
                and rule["source_type"] == "Repository" and rule["source"] == REPO)

    creation, immutable = [], []
    rulesets = public_rules("?includes_parents=false&per_page=100")
    require(isinstance(rulesets, list), "invalid ruleset list")
    for item in rulesets:
        if not active(item):
            continue
        number = item["id"]
        require(type(number) is int and number > 0, "invalid ruleset identity")
        rule = public_rules(f"/{number}")
        require(type(rule["id"]) is int and rule["id"] == number and active(rule),
                "ruleset changed during review")
        conditions = rule["conditions"]
        if set(conditions) != {"ref_name"}:
            continue
        refs = conditions["ref_name"]
        require(set(refs) == {"include", "exclude"} and isinstance(refs["include"], list)
                and isinstance(refs["exclude"], list) and isinstance(rule["rules"], list),
                "unexpected ruleset format")
        if (refs["exclude"] or not {"refs/tags/v0.1.*", "refs/tags/v*"}.intersection(refs["include"])):
            continue
        kinds = {r["type"] for r in rule["rules"]}
        # Public reads normally omit this field. Do not equate omission with no bypass.
        bypass = rule.get("bypass_actors")
        if "creation" in kinds and not kinds.intersection({"update", "deletion"}):
            if "bypass_actors" in rule:
                if not isinstance(bypass, list) or len(bypass) != 1:
                    continue
                owner = bypass[0]
                uid = owner["actor_id"]
                if not (type(uid) is int and uid > 0 and owner["bypass_mode"] == "always"
                        and (owner["actor_type"] == "Team" or
                             (owner["actor_type"] == "User" and uid == actor_id))):
                    continue
            creation.append(number)
        if {"update", "deletion"} <= kinds and "creation" not in kinds:
            if "bypass_actors" not in rule or bypass == []:
                immutable.append(number)
    require(creation and immutable and set(creation).isdisjoint(immutable),
            "missing separate active owner creation and immutable tag rulesets")
    return dict(creation=sorted(creation), immutable=sorted(immutable))


def ancestry(source):
    """Prove membership once against this job's full checkout, even if develop has advanced."""
    require(develop.git("rev-parse", "--is-shallow-repository").splitlines() == [b"false"],
            "incomplete tag history")
    raw = develop.git("show-ref", "--verify", "--hash", DEVELOP_SNAPSHOT)
    require(re.fullmatch(rb"[0-9a-f]{64}\r?\n", raw) and raw[:64] != b"0"*64,
            "invalid develop snapshot")
    tip = raw[:64].decode("ascii")
    # Pin the local observation before walking the graph. The selected source
    # is always the event commit, even if each host observes a different tip.
    require(develop.git("cat-file", "-t", tip).splitlines() == [b"commit"],
            "develop snapshot must be a commit")
    develop.git("merge-base", "--is-ancestor", source, tip)
    return dict(ref=DEVELOP_SNAPSHOT, tip=tip, ancestor=source)


def live(ref, *, main=False):
    require(TAG.fullmatch(ref), "invalid development tag")
    # Compare raw refs from one advertisement. Never peel an annotated tag.
    names = [ref]
    if main:
        names.append("refs/heads/main")
    lines = subprocess.run(
        ["git", "-c", "credential.helper=", "-c", "http.extraHeader=", "-c", "http.followRedirects=false",
         "ls-remote", "--refs", "--exit-code", develop.REMOTE, *names],
        stdin=subprocess.DEVNULL, capture_output=True, check=True, timeout=30,
        env={**os.environ, "GIT_TERMINAL_PROMPT": "0"}).stdout.decode("ascii").splitlines()
    result = {}
    for line in lines:
        sha, name = line.split("\t")
        require(re.fullmatch("[0-9a-f]{64}", sha) and sha != "0"*64 and name not in result,
                "invalid live ref")
        result[name] = sha
    require(set(result) == set(names), "missing or unexpected live ref")
    pair = dict(tag=result[ref], utc_ns=time.time_ns())
    if main:
        pair["main"] = result["refs/heads/main"]
    return pair


def observe(record, point):
    refs = record[point] = live(record["ref"])
    if refs["tag"] != record["source"]:
        record["status"] = "STALE"
        raise ValueError(f"STALE: tag moved or is not lightweight at {point}")


def check_version(ref):
    package = tomllib.loads((SOURCE / "Cargo.toml").read_text("utf8"))["package"]
    locked = tomllib.loads((SOURCE / "Cargo.lock").read_text("utf8"))["package"]
    root, = [item for item in locked if item["name"] == "watt" and "source" not in item]
    require(package["name"] == "watt" and package["version"] == root["version"]
            and ref == "refs/tags/v" + package["version"], "tag, package or lock version mismatch")


def main():
    job = admit()
    job["tag_driver_sha256"] = ci.native.digest(Path(__file__))

    def verify(record, point):
        if point == "before":
            check_version(record["ref"])
            record["ancestry"] = ancestry(record["source"])
            tag_package.licenses(record["ref"].removeprefix("refs/tags/v"))
            record["rulesets"] = protection(record["creator_id"])
        observe(record, point)

    def build(record):
        return windows_native.execute(record, tag_package.prepare)

    archive = develop.validate(job, WORKFLOW, build, verify)
    tag_package.finish(job, archive)


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8", errors="backslashreplace")
    require(len(sys.argv) == 1, "unexpected arguments")
    main()
