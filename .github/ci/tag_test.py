"""Build the event revision of a new protected development tag, without publishing."""

import os
from pathlib import Path
import re
import subprocess
import sys
import time
import tomllib

sys.path.insert(0, str(Path(__file__).resolve().parent))
import artifact_reader
import ci
import develop
import tag_package
import windows_native
from ci import REPO, SOURCE, require

WORKFLOW = ci.WORKFLOW
TAG = re.compile(r"refs/tags/v0[.]1[.][1-9][0-9]*")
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
               creator=sender["login"], creator_id=sender["id"],
               tag_driver_sha256=ci.native.digest(Path(__file__)))
    return job


def protection(actor_id, reader):
    """Check public rule coverage. The owner must independently audit hidden bypasses."""
    def active(rule):
        return (rule["target"] == "tag" and rule["enforcement"] == "active"
                and rule["source_type"] == "Repository" and rule["source"] == REPO)

    creation, immutable, seen = [], [], set()
    rulesets = reader.rulesets()
    require(isinstance(rulesets, list) and 0 < len(rulesets) < 100, "invalid ruleset list")
    for item in rulesets:
        number = item["id"]
        require(type(number) is int and 0 < number < 2**63 and number not in seen,
                "invalid or repeated ruleset identity")
        seen.add(number)
        if not active(item):
            continue
        rule = reader.rulesets(number)
        require(type(rule["id"]) is int and rule["id"] == number and active(rule)
                and all(item.get(k) == rule.get(k) for k in ("name", "updated_at")),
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
        require(len(kinds) == len(rule["rules"]), "repeated tag rule")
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
    require(len(creation) == len(immutable) == 1 and creation != immutable,
            "missing or ambiguous owner creation and immutable tag rulesets")
    return dict(creation=creation, immutable=immutable)


def proof(job, rules):
    """Only public IDs and digests cross into the credential-free build step."""
    digest = ci.digest(ci.encode([job, rules]))
    value = f"{digest}:{rules['creation'][0]}:{rules['immutable'][0]}"
    if job["attempt"] == "2":
        prior = job["capacity"]
        value += f":{prior['original_job']}:{prior['job']}:{prior['history_sha256']}"
    return value


def check_rules():
    # This process exits before native work. Remove the job token even from
    # host checks. Do not retain the token in any receipt.
    reader = artifact_reader.Reader(os.environ.pop("RULES_READER"))
    job = admit()
    try:
        check_version(job["ref"])
        if job["attempt"] == "2":
            import capacity
            tree = develop.git("rev-parse", "--verify", "HEAD^{tree}").strip().decode("ascii")
            current = (job["run_id"], os.environ["GITHUB_RUN_NUMBER"], os.environ["CI_CHECK_ID"],
                       job["ref"], job["source"], tree)
            run = reader.get("runs/" + job["run_id"])
            decision = capacity.review(reader, run, reader.get("workflows/tag-test.yml"), starting=current)
            job["capacity"] = decision["capacity"]
            rules = decision["rulesets"]
        else:
            rules = protection(job["creator_id"], reader)
        with Path(os.environ["GITHUB_OUTPUT"]).open("a", encoding="utf8") as output:
            output.write(f"evidence={proof(job, rules)}\n")
    except Exception:
        ci.report(job)  # Keep a HOLD receipt even if the build step never starts.
        raise


def checked_rules(job, value):
    evidence = value
    if job["attempt"] == "2":
        value, original, current, history = value.rsplit(":", 3)
        require(all(re.fullmatch("[1-9][0-9]{0,18}", n) and int(n) < 2**63 for n in (original, current))
                and original != current == os.environ["CI_CHECK_ID"]
                and re.fullmatch("[a-f0-9]{64}", history) and history != "0"*64,
                "missing capacity evidence")
        job["capacity"] = dict(original_job=int(original), job=int(current), history_sha256=history)
    match = re.fullmatch(r"[a-f0-9]{64}:([1-9][0-9]{0,18}):([1-9][0-9]{0,18})", value)
    require(match, "missing or malformed ruleset evidence")
    create, protect = map(int, match.groups())
    rules = dict(creation=[create], immutable=[protect])
    require(create != protect and max(create, protect) < 2**63 and proof(job, rules) == evidence,
            "wrong ruleset evidence for this job")
    return rules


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
    require("RULES_READER" not in os.environ, "unexpected credential in native step")
    job = admit()
    rules = checked_rules(job, os.environ.pop("RULES_EVIDENCE", ""))

    def verify(record, point):
        if point == "before":
            check_version(record["ref"])
            record["ancestry"] = ancestry(record["source"])
            tag_package.licenses(record["ref"].removeprefix("refs/tags/v"))
            record["rulesets"] = rules
        observe(record, point)

    def build(record):
        return windows_native.execute(record, tag_package.prepare)

    archive = develop.validate(job, WORKFLOW, build, verify)
    tag_package.finish(job, archive)


def entry(args):
    if args == ["--check-rules"]:
        try:
            check_rules()
        except artifact_reader.RulesUnavailable as error:
            sys.exit(f"HOLD: {error}")
        except Exception:
            sys.exit("HOLD: incomplete tag rules or invalid event")
    else:
        require(not args, "unexpected arguments")
        main()


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8", errors="backslashreplace")
    entry(sys.argv[1:])
