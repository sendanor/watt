"""Check a run against its immutable tag or, for manual diagnostics, live develop."""

from datetime import datetime
from pathlib import Path
import re
import subprocess
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
import develop as dev
import artifact_reader
import tag_test
import tag_package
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


TAG_METADATA = "workflows/tag-test.yml"
RULES_STEP = "Verify repository tag rules"


def read(path):
    endpoint = TAG_METADATA if path == TAG_METADATA else f"runs/{path}"
    return artifact_reader.PublicReader().get(endpoint)


UPLOAD = "Store only this run's verified ZIP"
BIND = re.compile(r"Bind artifact ([1-9][0-9]*) sha256 ([a-f0-9]{64})")


def run_matrix(run_id, run, workflow, *, promotion, attempt):
    """Validate the event and both actors independently of the job verdicts."""
    branch = run["head_branch"]
    path = run["path"]
    tagged = path == tag_test.WORKFLOW
    ref = f"refs/tags/{branch}"
    if tagged:
        # GitHub reports the expanded run-name in both run fields. The
        # static YAML name belongs to the separate workflow metadata object.
        title = f"Native checks for {ref}"
        require(run["event"] == "push" and tag_test.TAG.fullmatch(ref)
                and run["display_title"] == title, "wrong tag push")
        require(workflow and workflow["name"] == "WATT develop tag tests"
                and workflow["state"] == "active" and workflow["path"] == path
                and type(workflow["id"]) is int and type(run["workflow_id"]) is int
                and workflow["id"] == run["workflow_id"] > 0, "wrong tag workflow")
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
            and run["run_attempt"] == attempt and run["pull_requests"] == []
            and all(re.fullmatch("[0-9a-f]{64}", s) and s != "0"*64 for s in (source, tree)), "wrong run")
    for repo in (run["repository"], run["head_repository"]):
        require(type(repo["id"]) is int and repo["id"] == REPO_ID and repo["full_name"] == REPO
                and repo["private"] is False and repo["fork"] is False, "wrong repository")
    actor, trigger = run["actor"], run["triggering_actor"]
    require(actor["type"] == trigger["type"] == "User" and actor["login"] == trigger["login"]
            and re.fullmatch("[a-zA-Z0-9-]+", actor["login"])
            and type(actor["id"]) is int and type(trigger["id"]) is int
            and actor["id"] > 0 and actor["id"] == trigger["id"], "inconsistent run actor")
    return matrix


def completed(run_id, run, jobs, *, promotion=False, workflow=None):
    """Normal first attempt. Only capacity.review can reconcile a partial rerun."""
    matrix = run_matrix(run_id, run, workflow, promotion=promotion, attempt=1)
    require(run["status"] == "completed" and run["conclusion"] == "success", "incomplete run")
    return successful_jobs(run, jobs, matrix, 1)


def successful_jobs(run, jobs, matrix, expected_attempt):
    path, source, branch = run["path"], run["head_sha"], run["head_branch"]
    tagged = path == tag_test.WORKFLOW
    rows = jobs["jobs"]
    require(type(jobs["total_count"]) is int and jobs["total_count"] == len(rows) == len(matrix)
            and len({j["id"] for j in rows}) == len(matrix)
            and {j["name"] for j in rows} == set(matrix), "incomplete run")
    bound = {}
    for job in rows:
        # Some API versions omit run_attempt on the attempt-specific endpoint.
        attempt = job.get("run_attempt", 1) if tagged else job["run_attempt"]
        steps = job["steps"]
        names = [s["name"] for s in steps]
        require(type(job["id"]) is int and job["id"] > 0 and type(job["run_id"]) is int
                and job["run_id"] == run["id"] and type(attempt) is int and attempt == expected_attempt
                and job["head_sha"] == source and job["head_branch"] == branch
                and job["labels"] == [matrix[job["name"]]] and job["status"] == "completed"
                and job["conclusion"] == "success" and names.count(TEST_STEP[path]) == 1
                and all(s["status"] == "completed" for s in steps), "incomplete or different job")
        if tagged:
            upload, = [i for i, name in enumerate(names) if name == UPLOAD]
            bind, = [i for i, name in enumerate(names) if name.startswith("Bind artifact ")]
            require(names.count(RULES_STEP) == 1
                    and names.index(RULES_STEP) < names.index(TEST_STEP[path]) < upload < bind,
                    "wrong rules or package step order")
            match = BIND.fullmatch(names[bind])
            require(match, "missing immutable artifact binding")
            key = job["name"].removeprefix("Build and test on ")
            bound[key] = (int(match[1]), match[2])
        require(all(s["conclusion"] == "success" for s in steps), "incomplete job steps")
    require((not tagged or len(bound) == len(matrix)) and len({x[0] for x in bound.values()}) == len(bound),
            "missing or duplicate artifacts")
    return bound


def instant(value):
    require(isinstance(value, str) and re.fullmatch(r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d+)?Z", value),
            "missing UTC timestamp")
    return datetime.fromisoformat(value).timestamp()


def uploaded(run, bound, index):
    """Match the six ZIP sizes to successful bindings before reporting their sum."""
    require(len(bound) == 6, "incomplete artifact set")
    return bound_artifacts(run, bound, index)


def bound_artifacts(run, bound, index):
    """Match exactly the supplied successes, including the five before a retry."""
    items = index["artifacts"]
    require(type(index["total_count"]) is int and index["total_count"] == len(items) == len(bound),
            "incomplete artifact set")
    start, end = instant(run["created_at"]), instant(run["updated_at"])
    now = time.time()
    require(start <= end <= now, "inconsistent run times")
    by_id = {}
    for item in items:
        number = item["id"]
        require(type(number) is int and number > 0 and number not in by_id, "invalid artifact ID")
        by_id[number] = item
    require(set(by_id) == {pair[0] for pair in bound.values()}, "unbound artifact IDs")
    result = {}
    for key, (number, digest) in bound.items():
        item = by_id[number]
        created, expires = instant(item["created_at"]), instant(item["expires_at"])
        deadline = min(created + tag_package.RETENTION_SECONDS, expires)
        require(start <= created <= end and created <= now < deadline,
                "expired artifact or invalid creation time")
        origin = item["workflow_run"]
        require(type(origin["id"]) is int and origin["id"] == run["id"]
                and type(origin["repository_id"]) is int and origin["repository_id"] == REPO_ID
                and type(origin["head_repository_id"]) is int and origin["head_repository_id"] == REPO_ID
                and origin["head_sha"] == run["head_sha"] and origin["head_branch"] == run["head_branch"],
                "artifact from another run")
        name = tag_package.filename(run["head_branch"].removeprefix("v"), run["id"], key,
                                    tag_package.job_attempt(run, key))
        size = item["size_in_bytes"]
        require(item["name"] == name and type(size) is int and 0 < size <= tag_package.LIMIT
                and item["expired"] is False and digest != "0"*64
                and item["digest"] == "sha256:" + digest, "different or expired uploaded artifact")
        result[key] = item
    return result


def check(run_id):
    require(re.fullmatch("[1-9][0-9]*", run_id), "expected a run ID")
    run = read(run_id)
    require(type(run["id"]) is int and str(run["id"]) == run_id, "different requested run")
    source = run["head_sha"]
    tagged = run["path"] == tag_test.WORKFLOW
    print(f"Run {run_id}  event commit {source}  tree {run['head_commit']['tree_id']}")
    if tagged and run["run_attempt"] == 2:
        import capacity
        require(run.get("previous_attempt_url"), "missing prior attempt")
        reader = artifact_reader.PublicReader()
        def verify():
            return capacity.review(reader, run, reader.get(TAG_METADATA))
        decision = verify()
        bound = decision["bound"]
    else:
        jobs = read(f"{run_id}/attempts/1/jobs")
        workflow = read(TAG_METADATA) if tagged else None
        bound = completed(run_id, run, jobs, workflow=workflow)
    if tagged:
        items = uploaded(run, bound, read(f"{run_id}/artifacts?per_page=100"))
        sizes = {k: item["size_in_bytes"] for k, item in items.items()}
        for key in sorted(sizes):
            print(f"{key} ZIP bytes {sizes[key]}")
        print(f"Total ZIP bytes {sum(sizes.values())}")
        ref = f"refs/tags/{run['head_branch']}"
        if run["run_attempt"] == 2:
            require(decision == verify() and items == decision["items"], "changed retry evidence")
            print("Original capacity cancellation and owner retry", decision["capacity"])
        else:
            latest = read(run_id)
            completed(run_id, latest, jobs, workflow=workflow)
            require(all(run[k] == latest[k] for k in ("head_commit", "updated_at", "created_at"))
                    and run["actor"]["id"] == latest["actor"]["id"]
                    and run["actor"]["login"] == latest["actor"]["login"], "tag run changed during review")
        require(tag_test.live(ref)["tag"] == source, "tag moved or is not lightweight")
        print(f"TAG_VERIFIED_AT_SHA {ref} {source}. Verify all six job receipts separately.")
        return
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
