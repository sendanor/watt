"""Read the public run and compare its event commit to develop at the time of use."""

import json
from pathlib import Path
import re
import subprocess
import sys
import urllib.request

sys.path.insert(0, str(Path(__file__).resolve().parent))
import develop as dev
import tag_test
from ci import REPO, REPO_ID, native, require

TEST_STEP = {
    tag_test.WORKFLOW: "Run native suites and smoke on the tagged develop commit",
    dev.WINDOWS: "Check all four suites, editor cases and native smoke",
    dev.PLATFORMS: "Test the CLI, command output, virtual disks and WATTLE shell",
}
EXPECTED = {
    dev.WINDOWS: ("Verify Windows on develop", {
        "Native verification on windows-x64": "windows-2025",
        "Native verification on windows-arm64": "windows-11-arm",
    }),
    dev.PLATFORMS: ("Validate WATT CLI and WATTLE", {
        f"WATT CLI and WATTLE on {name}": name for name in ("macos-latest", "windows-latest")
    }),
}


def read(path):
    url = f"https://api.github.com/repos/{REPO}/actions/runs/{path}"
    request = urllib.request.Request(url, headers={"Cache-Control": "no-cache"})
    with urllib.request.urlopen(request, timeout=30) as reply:
        require(reply.url == url and reply.status == 200, "unexpected GitHub response")
        return json.load(reply)


UPLOAD = "Store only this run's verified ZIP"
BIND = re.compile(r"Bind artifact ([1-9][0-9]*) sha256 ([a-f0-9]{64})")


def completed(run_id, run, jobs, *, promotion=False):
    """Check attempt 1 from the attempt-specific jobs endpoint, never the latest jobs URL."""
    branch = run["head_branch"]
    path = run["path"]
    tagged = path == tag_test.WORKFLOW
    ref = f"refs/tags/{branch}"
    if tagged:
        require(run["event"] == "push" and tag_test.TAG.fullmatch(ref)
                and run["display_title"] == f"Native checks for {ref}", "wrong tag push")
        title = "WATT develop tag tests"
        matrix = {f"Build and test on {k}": row[0] for k, row in native.PLATFORMS.items()}
    else:
        require(not promotion and run["event"] == "workflow_dispatch"
                and branch == "develop" and path in EXPECTED, "wrong manual run")
        title, matrix = EXPECTED[path]
    require(run["name"] == title, "obsolete workflow")
    source = run["head_sha"]
    tree = run["head_commit"]["tree_id"]
    url = f"https://github.com/{REPO}/actions/runs/{run_id}"
    require(type(run["id"]) is int and run["id"] == int(run_id) and run["html_url"] == url
            and run["head_commit"]["id"] == source and type(run["run_attempt"]) is int
            and run["run_attempt"] == 1 and run["pull_requests"] == []
            and all(re.fullmatch("[0-9a-f]{64}", s) and s != "0"*64 for s in (source, tree)), "wrong run")
    for repo in (run["repository"], run["head_repository"]):
        require(type(repo["id"]) is int and repo["id"] == REPO_ID and repo["full_name"] == REPO
                and repo["private"] is False and repo["fork"] is False, "wrong repository")
    actor, trigger = run["actor"], run["triggering_actor"]
    require(actor["type"] == trigger["type"] == "User" and actor["login"] == trigger["login"]
            and re.fullmatch("[a-zA-Z0-9-]+", actor["login"])
            and type(actor["id"]) is int and type(trigger["id"]) is int
            and actor["id"] > 0 and actor["id"] == trigger["id"], "inconsistent run actor")
    rows = jobs["jobs"]
    require(run["status"] == "completed" and run["conclusion"] == "success"
            and type(jobs["total_count"]) is int and jobs["total_count"] == len(rows) == len(matrix)
            and len({j["id"] for j in rows}) == len(matrix)
            and {j["name"] for j in rows} == set(matrix), "incomplete run")
    bound = {}
    for job in rows:
        # Some API versions omit run_attempt on the attempt-specific endpoint.
        attempt = job.get("run_attempt", 1) if tagged else job["run_attempt"]
        steps = job["steps"]
        names = [s["name"] for s in steps]
        require(type(job["id"]) is int and job["id"] > 0 and type(job["run_id"]) is int
                and job["run_id"] == run["id"] and type(attempt) is int and attempt == 1
                and job["head_sha"] == source and job["head_branch"] == branch
                and job["labels"] == [matrix[job["name"]]] and job["status"] == "completed"
                and job["conclusion"] == "success" and names.count(TEST_STEP[path]) == 1
                and all(s["status"] == "completed" for s in steps), "incomplete or different job")
        skipped = set()
        if tagged:
            upload, = [i for i, name in enumerate(names) if name == UPLOAD]
            bind, = [i for i, name in enumerate(names) if name.startswith("Bind artifact ")]
            require(names.index(TEST_STEP[path]) < upload < bind, "wrong package step order")
            if not promotion and steps[upload]["conclusion"] == steps[bind]["conclusion"] == "skipped":
                skipped = {upload, bind}
            else:
                match = BIND.fullmatch(names[bind])
                require(match, "missing immutable artifact binding")
                key = job["name"].removeprefix("Build and test on ")
                bound[key] = (int(match[1]), match[2])
        require(all(i in skipped or s["conclusion"] == "success"
                    for i, s in enumerate(steps)), "incomplete job steps")
    require((not bound or len(bound) == len(matrix)) and len({x[0] for x in bound.values()}) == len(bound),
            "mixed or duplicate artifacts")
    return bound


def check(run_id):
    require(re.fullmatch("[1-9][0-9]*", run_id), "expected a run ID")
    run = read(run_id)
    jobs = read(f"{run_id}/attempts/1/jobs")
    source = run["head_sha"]
    tagged = run["path"] == tag_test.WORKFLOW
    print(f"Run {run_id}  event commit {source}  tree {run['head_commit']['tree_id']}")
    bound = completed(run_id, run, jobs)
    if tagged:
        pair = tag_test.live(f"refs/tags/{run['head_branch']}")
        head = pair["develop"]
        require(pair["tag"] == source, "tag moved or is not lightweight")
        if not bound:
            print("Tests only. No retained packages for promotion.")
    else:
        head = dev.live_head()
    if head != source:
        raise ValueError(f"STALE: run {source}, develop {head}")
    print(f"CURRENT at check: {head}. Verify all {len(jobs['jobs'])} job receipts separately.")


if __name__ == "__main__":
    try:
        require(len(sys.argv) == 2, "usage: check_develop.py RUN_ID")
        check(sys.argv[1])
    except (OSError, subprocess.SubprocessError, ValueError, KeyError, TypeError) as error:
        sys.exit(f"HOLD: {error}")
