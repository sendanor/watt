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


def check(run_id):
    require(re.fullmatch("[1-9][0-9]*", run_id), "expected a run ID")
    run = read(run_id)
    branch = run["head_branch"]
    tagged = run["path"] == tag_test.WORKFLOW
    if tagged:
        ref = f"refs/tags/{branch}"
        require(run["event"] == "push" and tag_test.TAG.fullmatch(ref), "wrong tag push")
        title = "WATT develop tag tests"
        matrix = {f"Build and test on {k}": row[0] for k, row in native.PLATFORMS.items()}
    else:
        require(run["event"] == "workflow_dispatch" and branch == "develop"
                and run["path"] in EXPECTED, "wrong manual run")
        title, matrix = EXPECTED[run["path"]]
    require(run["name"] == title, "obsolete workflow")
    source = run["head_sha"]
    tree = run["head_commit"]["tree_id"]
    url = f"https://github.com/{REPO}/actions/runs/{run_id}"
    require(run["id"] == int(run_id) and run["html_url"] == url
            and run["head_commit"]["id"] == source and run["run_attempt"] == 1
            and all(re.fullmatch("[0-9a-f]{64}", s) and s != "0"*64 for s in (source, tree))
            and not run["pull_requests"], "wrong run")
    for repo in (run["repository"], run["head_repository"]):
        require(repo["id"] == REPO_ID and repo["full_name"] == REPO and repo["private"] is False
                and repo["fork"] is False, "wrong repository")
    actor, trigger = run["actor"], run["triggering_actor"]
    require(actor["type"] == trigger["type"] == "User" and actor["login"] == trigger["login"]
            and type(actor["id"]) is int and actor["id"] > 0 and actor["id"] == trigger["id"],
            "inconsistent run actor")
    print(f"{url}  event commit {source}  tree {tree}")
    jobs = read(f"{run_id}/attempts/1/jobs")
    if tagged:
        pair = tag_test.live(ref)
        head = pair["develop"]
    else:
        head = dev.live_head()
    if head != source:
        raise ValueError(f"STALE: run {source}, develop {head}")
    if tagged:
        require(pair["tag"] == source, "tag moved or is not lightweight")
    require(run["status"] == "completed" and run["conclusion"] == "success"
            and jobs["total_count"] == len(jobs["jobs"]) == len(matrix)
            and len({j["id"] for j in jobs["jobs"]}) == len(matrix)
            and {j["name"] for j in jobs["jobs"]} == set(matrix), "incomplete run")
    for job in jobs["jobs"]:
        require(job["run_id"] == run["id"] and job["run_attempt"] == 1
                and job["head_sha"] == source and job["head_branch"] == branch
                and job["labels"] == [matrix[job["name"]]] and job["status"] == "completed"
                and job["conclusion"] == "success" and job["steps"]
                and sum(s["name"] == TEST_STEP[run["path"]] for s in job["steps"]) == 1
                and all(s["status"] == "completed" and s["conclusion"] == "success"
                        for s in job["steps"]), "incomplete or different job")
    print(f"CURRENT at check: {head}. Verify all {len(matrix)} job receipts separately.")


if __name__ == "__main__":
    try:
        require(len(sys.argv) == 2, "usage: check_develop.py RUN_ID")
        check(sys.argv[1])
    except (OSError, subprocess.SubprocessError, ValueError, KeyError, TypeError) as error:
        sys.exit(f"HOLD: {error}")
