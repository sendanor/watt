"""Read-only validation of one fast-forward to the exact tested development tag."""

from datetime import datetime
import json
import os
from pathlib import Path
import platform
import re
import sys
import time
import tomllib

sys.path.insert(0, str(Path(__file__).resolve().parent))
import artifact_reader
import check_develop
import ci
import develop
import tag_package
import tag_test
import verify_package
from ci import REPO, REPO_ID, SOURCE, native, require
from verify_package import positive, sha

MAIN = "refs/heads/main"
WORKFLOW = ".github/workflows/ci.yml"
PRODUCER = "tag-test.yml"
API = f"https://api.github.com/repos/{REPO}/actions"


def instant(value):
    require(isinstance(value, str) and re.fullmatch(r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d+)?Z", value),
            "missing UTC timestamp")
    return datetime.fromisoformat(value).timestamp()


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
            and re.fullmatch("[a-zA-Z0-9-]+", user["login"]), "unexpected main pusher")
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
    require(refs["main"] == refs["develop"] == refs["tag"] == source,
            "STALE: live main, develop and lightweight tag must match the event")
    return refs


def package_index(reader, record, run, bound):
    index = reader.get(f"runs/{run['id']}/artifacts?per_page=100")
    items = index["artifacts"]
    require(positive(index["total_count"]) == len(items) == len(bound) == 6, "incomplete artifact set")
    by_id = {positive(row["id"]): row for row in items}
    require(len(by_id) == 6 and set(by_id) == {pair[0] for pair in bound.values()}, "unbound artifact IDs")
    result = {}
    for key, (number, digest) in bound.items():
        item = by_id[number]
        origin = item["workflow_run"]
        require(positive(origin["id"]) == run["id"] and positive(origin["repository_id"]) == REPO_ID
                and positive(origin["head_repository_id"]) == REPO_ID and origin["head_sha"] == record["source"]
                and origin["head_branch"] == run["head_branch"], "artifact from another run")
        name = tag_package.filename(record["version"], run["id"], key)
        size = positive(item["size_in_bytes"])
        created, expires = instant(item["created_at"]), instant(item["expires_at"])
        require(instant(run["created_at"]) <= created <= instant(run["updated_at"])
                and item["expired"] is False and created <= time.time() < min(created+86400, expires),
                "expired artifact or invalid creation time")
        require(item["name"] == name and size <= tag_package.LIMIT
                and item["url"] == f"{API}/artifacts/{number}"
                and item["archive_download_url"] == f"{API}/artifacts/{number}/zip"
                and item["digest"] == "sha256:" + sha(digest), "different uploaded artifact")
        result[key] = dict(id=number, name=name, size=size, sha256=digest,
                           created_at=item["created_at"], expires_at=item["expires_at"])
    return result


def selection(reader, record):
    """Derive the only admissible run. Never select by latest success or user input."""
    workflow = reader.get("workflows/" + PRODUCER)
    require(workflow["path"] == ci.WORKFLOW and workflow["state"] == "active", "wrong tag workflow")
    query = f"workflows/{PRODUCER}/runs?event=push&head_sha={record['source']}&per_page=100"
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
    jobs = reader.get(f"runs/{run_id}/attempts/1/jobs?per_page=100")
    bound = check_develop.completed(str(run_id), run, jobs, promotion=True)
    for job in jobs["jobs"]:
        require(instant(run["created_at"]) <= instant(job["started_at"]) <= instant(job["completed_at"])
                <= instant(run["updated_at"]), "native job outside the run")
    evidence = dict(id=run_id, url=run["html_url"], workflow_id=workflow["id"], attempt=1,
                    actor=run["actor"]["login"], actor_id=run["actor"]["id"], completed_by=run["updated_at"],
                    jobs={j["name"]: j["id"] for j in jobs["jobs"]},
                    rulesets=tag_test.protection(run["actor"]["id"]),
                    artifacts=package_index(reader, record, run, bound))
    return run, evidence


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
    run, evidence = selection(reader, record)
    results = {}
    for key, item in evidence["artifacts"].items():
        body = reader.download(item["id"], item["size"])
        require(len(body) == item["size"] and ci.digest(body) == item["sha256"], "modified download")
        results[key] = verify_package.verify(body, key, run, snapshot, evidence["rulesets"])
    require(selection(reader, record)[1] == evidence, "tag run, approvals or artifacts changed during review")
    require(develop.identity(source) == snapshot, "changed checkout")
    record.update(original=evidence, checked=results, after=observe(record),
                  status="VERIFIED_FOR_REVIEW_ONLY", publication=False)


def main():
    require(len(sys.argv) == 1 and platform.python_version() == ci.PYTHON, "wrong arguments or Python")
    native.check_host("linux-x64", "ubuntu-24.04")
    # Do not pass even a read-only token to git or to the artifact storage host.
    reader = artifact_reader.Reader(os.environ.pop("ACTIONS_READER"))
    record = admit(os.environ, json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_bytes()))
    verify(record, reader)
    encoded = ci.encode(record)
    print(encoded.decode())
    with Path(os.environ["GITHUB_STEP_SUMMARY"]).open("a", encoding="utf8") as summary:
        summary.write(f"### Verified for review only · no publication\n\nSHA-256 {ci.digest(encoded)}\n\n"
                      f"```json\n{encoded.decode()}```\n")


if __name__ == "__main__":
    try:
        main()
    except Exception:
        # Keep signed URLs, headers and untrusted response text out of logs.
        sys.exit("HOLD: incomplete or stale main promotion evidence. No publication.")
