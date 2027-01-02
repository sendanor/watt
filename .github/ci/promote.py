"""Read-only validation of one fast-forward to the exact tested development tag."""

import os
from pathlib import Path
import platform
import re
import sys
import time
import tomllib

sys.path.insert(0, str(Path(__file__).resolve().parent))
import artifact_reader
import capacity
import check_develop
from check_develop import instant
import ci
import develop
import tag_package
import tag_test
import verify_package
from ci import REPO, REPO_ID, SOURCE, native, require
from verify_package import positive, sha

MAIN = "refs/heads/main"
WORKFLOW = ".github/workflows/ci.yml"
API = f"https://api.github.com/repos/{REPO}/actions"


def admit(env, event):
    source, before = sha(env["GITHUB_SHA"]), sha(event["before"])
    expected = dict(GITHUB_REPOSITORY=REPO, GITHUB_REPOSITORY_ID=str(REPO_ID),
                    GITHUB_ACTIONS="true", GITHUB_SERVER_URL="https://github.com",
                    GITHUB_EVENT_NAME="push", GITHUB_REF_TYPE="branch",
                    GITHUB_REF_PROTECTED="true", GITHUB_REF=MAIN, GITHUB_REF_NAME="main",
                    GITHUB_WORKFLOW_REF=f"{REPO}/{WORKFLOW}@{MAIN}", GITHUB_WORKFLOW_SHA=source,
                    GITHUB_RUN_ATTEMPT="1", ARTIFACT_POLICY=tag_package.POLICY)
    require(all(env.get(k) == v for k, v in expected.items()), "wrong promotion context or artifact policy")
    require("inputs" not in event and event["ref"] == MAIN and event["after"] == source != before
            and event["deleted"] is False and event["forced"] is False and event["created"] is False,
            "expected an existing main branch fast-forward")
    if "head_commit" in event:
        require(event["head_commit"]["id"] == source, "different main head commit")
        sha(event["head_commit"]["tree_id"])
    repo, user = event["repository"], event["sender"]
    require(positive(repo["id"]) == REPO_ID and repo["full_name"] == REPO
            and repo["visibility"] == "public" and repo["private"] is False and repo["fork"] is False
            and repo["default_branch"] == "develop", "wrong repository")
    require(user["type"] == "User" and str(positive(user["id"])) == env["GITHUB_ACTOR_ID"]
            and user["login"] == env["GITHUB_ACTOR"] == env["GITHUB_TRIGGERING_ACTOR"]
            and (user["login"], user["id"]) == ci.OWNER, "unexpected main pusher")
    run = env["GITHUB_RUN_ID"]
    require(re.fullmatch("[1-9][0-9]*", run), "invalid promotion run")
    pushed = repo["pushed_at"]
    return dict(kind="watt-promotion-review-v1", repository=REPO, source=source, previous=before,
                event_tree=event.get("head_commit", {}).get("tree_id"),
                pushed_at=positive(pushed) if type(pushed) is int else instant(pushed),
                actor=user["login"], actor_id=user["id"], workflow=expected["GITHUB_WORKFLOW_REF"],
                run=f"https://github.com/{REPO}/actions/runs/{run}/attempts/1", attempt=1)


def observe(record):
    source = record["source"]
    refs = tag_test.live(record["ref"], main=True)
    require(refs["main"] == refs["tag"] == source,
            "STALE: live main and lightweight tag must match the event")
    # A slow ref read or draft inspection may cross the earliest upload deadline.
    if "original" in record:
        now = time.time()
        for item in record["original"]["artifacts"].values():
            require(now < min(instant(item["expires_at"]),
                              instant(item["created_at"]) + tag_package.RETENTION_SECONDS),
                    "expired original artifact")
    return refs


def main_rules(reader):
    """Public rules are necessary. Only an administrator can attest to hidden bypasses."""
    def active(rule):
        return (rule["target"] == "branch" and rule["enforcement"] == "active"
                and rule["source_type"] == "Repository" and rule["source"] == REPO)

    items = reader.rulesets()
    require(type(items) is list and 0 < len(items) < 100
            and len({positive(item["id"]) for item in items}) == len(items), "ambiguous rulesets")
    result = {}
    for item in items:
        if not active(item):
            continue
        rule = reader.rulesets(item["id"])
        require(active(rule) and positive(rule["id"]) == item["id"]
                and all(rule.get(k) == item.get(k) for k in ("name", "updated_at")),
                "changed branch ruleset")
        if rule["conditions"] != {"ref_name": {"include": [MAIN], "exclude": []}}:
            continue
        rules = rule["rules"]
        require(type(rules) is list, "invalid branch rules")
        kinds = sorted(r["type"] for r in rules)
        if kinds == ["update"]:
            key = "owner_update"
            params = rules[0].get("parameters", {})
            require(type(params) is dict and (params == {} or params.keys() == {"update_allows_fetch_and_merge"}
                    and params["update_allows_fetch_and_merge"] is False), "merge exception on main")
            if "bypass_actors" in rule:
                actors = rule["bypass_actors"]
                require(type(actors) is list and len(actors) == 1, "ambiguous main owner")
                actor = actors[0]
                uid = positive(actor["actor_id"])
                require(actor["bypass_mode"] == "always" and (actor["actor_type"] == "Team"
                        or (actor["actor_type"] == "User" and uid == ci.OWNER[1])), "wrong main bypass")
        elif kinds == ["deletion", "non_fast_forward"]:
            key = "history"
            require(rule.get("bypass_actors", []) == [], "main history bypass")
        else:
            raise ValueError("unexpected main rules")
        require(key not in result, "duplicate main rules")
        result[key] = dict(id=item["id"], updated_at=rule.get("updated_at"))
    require(set(result) == {"owner_update", "history"}, "missing separate main protections")
    return result


def package_index(reader, run, bound, items=None):
    if items is None:
        index = reader.get(f"runs/{run['id']}/artifacts?per_page=100")
        items = check_develop.uploaded(run, bound, index)
    result = {}
    for key, item in items.items():
        number, digest = bound[key]
        require(item["url"] == f"{API}/artifacts/{number}"
                and item["archive_download_url"] == f"{API}/artifacts/{number}/zip", "different artifact URL")
        result[key] = dict(id=number, name=item["name"], size=item["size_in_bytes"], sha256=digest,
                           created_at=item["created_at"], expires_at=item["expires_at"])
    return result


def selection(reader, record):
    """Derive the only admissible run. Never select by latest success or user input."""
    workflow = reader.get(check_develop.TAG_METADATA)
    query = f"{check_develop.TAG_METADATA}/runs?event=push&head_sha={record['source']}&per_page=100"
    answer = reader.get(query)
    require(positive(answer["total_count"]) == len(answer["workflow_runs"]) == 1, "ambiguous or missing run")
    run, = answer["workflow_runs"]
    run_id = positive(run["id"])
    require(positive(run["workflow_id"]) == positive(workflow["id"])
            and run["head_sha"] == record["source"] and run["head_commit"]["tree_id"] == record["tree"]
            and run["head_branch"] == record["ref"].removeprefix("refs/tags/"), "untested main commit or tree")
    # Use the push timestamp, not the timestamp of a delayed verification job.
    require(instant(run["created_at"]) <= instant(run["updated_at"]) < record["pushed_at"] <= time.time(),
            "tag run must complete before the main push")
    if run["run_attempt"] == 2:
        decision = capacity.review(reader, run, workflow)
        rows, rules = decision["jobs"], decision["rulesets"]
        artifacts = package_index(reader, run, decision["bound"], decision["items"])
    else:
        matrix, _ = capacity.identity(run, workflow, 1)
        jobs = reader.get(f"runs/{run_id}/attempts/1/jobs?per_page=100")
        bound = check_develop.completed(str(run_id), run, jobs, promotion=True, workflow=workflow)
        rows, rules = jobs["jobs"], tag_test.protection(run["actor"]["id"], reader)
        for job in rows:
            capacity.job_identity(job, run, matrix[job["name"]])
        items = check_develop.uploaded(run, bound, reader.get(f"runs/{run_id}/artifacts?per_page=100"))
        for job in rows:
            upload = job["steps"][7]
            item = items[job["name"].removeprefix("Build and test on ")]
            require(instant(upload["started_at"]) <= instant(item["created_at"])
                    <= instant(item["updated_at"]) <= instant(upload["completed_at"]), "wrong upload time")
        artifacts = package_index(reader, run, bound, items)
    for job in rows:
        require(instant(run["created_at"]) <= instant(job["started_at"]) <= instant(job["completed_at"])
                <= instant(run["updated_at"]), "native job outside the run")
    evidence = dict(id=run_id, url=run["html_url"], workflow_id=workflow["id"], attempt=run["run_attempt"],
                    actor=run["actor"]["login"], actor_id=run["actor"]["id"], completed_by=run["updated_at"],
                    jobs={j["name"]: j["id"] for j in rows}, rulesets=rules, artifacts=artifacts,
                    jobs_sha256=ci.digest(ci.encode(sorted(rows, key=lambda j: j["id"]))),
                    suite_id=run["check_suite_id"], number=run["run_number"],
                    native_steps={j["name"].removeprefix("Build and test on "): j["steps"][6] for j in rows})
    if run["run_attempt"] == 2:
        evidence.update(capacity=decision["capacity"], job_attempts={j["name"]: j["run_attempt"] for j in rows})
    evidence["total_zip_bytes"] = sum(row["size"] for row in evidence["artifacts"].values())
    return run, evidence


def binding(record):
    # Each job must observe both exact refs. Wall clock times differ between jobs.
    return ci.digest(ci.encode({k: v for k, v in record.items() if k not in ("before", "after")}))


def recheck(record, reader):
    require(main_rules(reader) == record["main_rules"], "main protections changed")
    require(selection(reader, record)[1] == record["original"], "changed tag run, rules or artifacts")
    snapshot = develop.identity(record["source"])
    require(all(record[k] == v for k, v in snapshot.items()), "changed checkout")
    return observe(record)


def verify(record, reader):
    source = record["source"]
    snapshot = develop.identity(source)
    require(record["event_tree"] in (None, snapshot["tree"]), "different main event tree")
    require(develop.git("rev-parse", "--is-shallow-repository") == b"false\n", "incomplete history")
    develop.git("merge-base", "--is-ancestor", record["previous"], source)
    version = tomllib.loads((SOURCE / "Cargo.toml").read_text("utf8"))["package"]["version"]
    ref = f"refs/tags/v{version}"
    require(tag_test.TAG.fullmatch(ref), "unsupported promotion tag")
    tag_test.check_version(ref)
    record.update(**snapshot, ref=ref, version=version, workflow_sha256=native.digest(SOURCE / WORKFLOW),
                  verifier_sha256=native.digest(Path(__file__)))
    record["before"] = observe(record)
    record["main_rules"] = main_rules(reader)
    run, evidence = selection(reader, record)
    results, archives = {}, {}
    for key, item in evidence["artifacts"].items():
        body = reader.download(item["id"], item["size"])
        require(len(body) == item["size"] and ci.digest(body) == item["sha256"], "modified download")
        results[key] = verify_package.verify(body, key, run, snapshot, evidence["rulesets"],
                                             capacity=evidence.get("capacity"),
                                             window=evidence["native_steps"][key], archives=archives)
    record.update(original=evidence, checked=results)
    record.update(after=recheck(record, reader), status="VERIFIED_FOR_REVIEW_ONLY", publication=False)
    return archives


def main():
    # Do not pass even a read-only token to git or to the artifact storage host.
    reader = artifact_reader.Reader(os.environ.pop("ACTIONS_READER"))
    require(os.environ["GITHUB_JOB"] == "verify", "wrong review job")
    require(len(sys.argv) == 1 and platform.python_version() == ci.PYTHON, "wrong arguments or Python")
    native.check_host("linux-x64", "ubuntu-24.04")
    record = admit(os.environ, artifact_reader._json(Path(os.environ["GITHUB_EVENT_PATH"]).read_bytes()))
    verify(record, reader)
    encoded = ci.encode(record)
    print(encoded.decode())
    with Path(os.environ["GITHUB_STEP_SUMMARY"]).open("a", encoding="utf8") as summary:
        summary.write(f"### Read-only verification · evidence {binding(record)}\n\nSHA-256 {ci.digest(encoded)}\n\n"
                      f"```json\n{encoded.decode()}```\n")
    with Path(os.environ["GITHUB_OUTPUT"]).open("a", encoding="ascii") as output:
        output.write(f"evidence={binding(record)}\n")


if __name__ == "__main__":
    try:
        main()
    except Exception:
        # Keep signed URLs, headers and untrusted response text out of logs.
        sys.exit("HOLD: incomplete or stale main promotion evidence. No publication.")
