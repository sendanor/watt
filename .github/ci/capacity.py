"""One owner retry of the unassigned macOS ARM64 job in a protected tag run."""

import time

import check_develop as checks
import ci
import tag_test
from check_develop import instant
from ci import require

API = f"https://api.github.com/repos/{ci.REPO}"
MAC = f"Build and test on {ci.RETRY_PLATFORM}"
SETUP = [
    "Set up job", "Verify the protected lightweight tag before checkout",
    "Run actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1",
    "Run actions/setup-python@6d4fd22b20465ccc0f7354476588e8df7c9ca0e0",
    "Run actions/setup-node@8fccf151e3ba8038c300f83b40c8fd1e94f9c5ce",
]
MESSAGES = {
    "failure": "The job was not acquired by Runner of type hosted even after multiple attempts",
    "notice": "Due to capacity constraints, jobs targeting macOS arm64 runners may experience longer queue times.",
}


def number(n):
    require(type(n) is int and 0 < n < 2**63, "invalid retry identity")
    return n


def jobs(page, count):
    rows = page["jobs"]
    require(type(rows) is list and number(page["total_count"]) == len(rows) == count
            and len({number(j["id"]) for j in rows}) == count, "ambiguous attempt jobs")
    return sorted(rows, key=lambda j: j["id"])


def identity(run, workflow, attempt):
    matrix = checks.run_matrix(str(number(run["id"])), run, workflow, promotion=True, attempt=attempt)
    actor = run["actor"]
    previous = None if attempt == 1 else f"{API}/actions/runs/{run['id']}/attempts/1"
    require((actor["login"], actor["id"]) == ci.OWNER and "previous_attempt_url" in run
            and run["previous_attempt_url"] == previous and number(run["check_suite_id"])
            and instant(run["created_at"]) <= instant(run["updated_at"]) <= time.time(),
            "owner and exact attempt history required")
    return matrix, (run["id"], number(run["run_number"]), run["workflow_id"], run["head_sha"],
                    run["head_commit"]["tree_id"], run["head_branch"], run["created_at"])


def steps(job):
    """Require the actual setup and order, including the currently executing rules check."""
    rows = job["steps"]
    names = [s["name"] for s in rows]
    numbers = [number(s["number"]) for s in rows]
    required = SETUP + [checks.RULES_STEP, checks.TEST_STEP[ci.WORKFLOW], checks.UPLOAD]
    require(numbers == sorted(set(numbers)) and len(names) == len(set(names)), "duplicate or unordered steps")
    earlier = instant(job["started_at"])
    if job["status"] == "in_progress":
        require(names[:6] == required[:6] and numbers[:6] == list(range(1, 7))
                and rows[5]["status"] == "in_progress" and rows[5]["conclusion"] is None
                and rows[5]["completed_at"] is None and all(
                    s["status"] in ("pending", "queued") and s["conclusion"] is None
                    and s["started_at"] is None and s["completed_at"] is None for s in rows[6:]),
                "retry not at the rules check")
        end = instant(rows[5]["started_at"])
        require(end <= time.time(), "future retry step")
        rows = rows[:5]
    else:
        require(names[:8] == required and numbers[:9] == list(range(1, 10))
                and checks.BIND.fullmatch(names[8])
                and names[9:] == ["Post " + s for s in reversed(SETUP[2:])] + ["Complete job"],
                "unexpected completed retry sequence")
        end = instant(job["completed_at"])
    for row in rows:
        require(row["status"] == "completed" and row["conclusion"] == "success"
                and earlier <= instant(row["started_at"]) <= instant(row["completed_at"]) <= end,
                "unsuccessful or inconsistent step")
        earlier = instant(row["completed_at"])


def job_identity(job, run, label):
    job_id = number(job["id"])
    require(number(job["run_id"]) == run["id"] and number(job["run_attempt"]) == run["run_attempt"]
            and job["workflow_name"] == run["name"] and job["labels"] == [label]
            and job["head_branch"] == run["head_branch"] and job["head_sha"] == run["head_sha"]
            and job["run_url"] == f"{API}/actions/runs/{run['id']}"
            and job["html_url"] == f"{run['html_url']}/job/{job_id}"
            and job["check_run_url"] == f"{API}/check-runs/{job_id}"
            and instant(run["created_at"]) <= instant(job["created_at"]) <= instant(job["started_at"]),
            "wrong job, runner or attempt")
    if run["status"] == "completed":
        require(instant(job["started_at"]) <= instant(job["completed_at"]) <= instant(run["updated_at"]),
                "job outside attempt")
    if job["conclusion"] != "cancelled":
        require(number(job["runner_id"]) and type(job["runner_name"]) is str and job["runner_name"]
                and type(job["runner_group_id"]) is int and job["runner_group_id"] == 0
                and job["runner_group_name"] == "GitHub Actions", "unidentified hosted runner")
        steps(job)


def unassigned(reader, first, job):
    # A cancellation, a queue delay or a substring from a job log alone proves nothing.
    require(job["name"] == MAC and job["labels"] == ["macos-15"] and job["status"] == "completed"
            and job["conclusion"] == "cancelled" and job["steps"] == []
            and all(type(job[k]) is int and job[k] == 0 for k in ("runner_id", "runner_group_id"))
            and job["runner_name"] == job["runner_group_name"] == ""
            and job["created_at"] == job["started_at"]
            and instant(job["completed_at"]) - instant(job["created_at"]) == 900,
            "not the unassigned hosted Mac capacity cancellation")
    check, annotations = reader.capacity_check(job["id"])
    output, app = check["output"], check["app"]
    require(check["pull_requests"] == [] and number(check["id"]) == job["id"] and check["url"] == job["check_run_url"]
            and check["details_url"] == check["html_url"] == job["html_url"]
            and number(app["id"]) == 15368 and app["slug"] == "github-actions" and app["name"] == "GitHub Actions"
            and number(check["check_suite"]["id"]) == number(first["check_suite_id"])
            and all(check[k] == job[k] for k in ("name", "head_sha", "status", "conclusion",
                                                  "started_at", "completed_at"))
            and output["annotations_url"] == check["url"] + "/annotations"
            and number(output["annotations_count"]) == 2, "wrong capacity check")
    expected = [dict(path=".github", blob_href=f"https://github.com/{ci.REPO}/blob/{first['head_sha']}/.github",
                     start_line=1, end_line=1, start_column=None, end_column=None, title="", raw_details="",
                     annotation_level=level, message=text) for level, text in MESSAGES.items()]
    require(type(annotations) is list and len(annotations) == 2
            and ci.encode(sorted(annotations, key=lambda a: a["annotation_level"])) == ci.encode(expected),
            "missing or ambiguous GitHub capacity annotations")


def successes(run, rows, matrix):
    return checks.successful_jobs(run, dict(jobs=rows, total_count=len(rows)), matrix, run["run_attempt"])


def original(reader, first, workflow):
    """Retain the original failure. No inferred success from a later job with the same name."""
    matrix, key = identity(first, workflow, 1)
    require((first["status"], first["conclusion"]) == ("completed", "failure"), "missing original failure")
    rows = jobs(reader.get(f"runs/{first['id']}/attempts/1/jobs?per_page=100"), 6)
    for job in rows:
        job_identity(job, first, matrix[job["name"]])
    mac, = [j for j in rows if j["name"] == MAC]
    unassigned(reader, first, mac)
    matrix.pop(MAC)
    bound = successes(first, [j for j in rows if j is not mac], matrix)
    return key, rows, mac, bound


def review(reader, run, workflow, *, starting=None):
    """Reconstruct the only admissible 5+1 history before execution and again on consumption."""
    matrix, key = identity(run, workflow, 2)
    status = ("in_progress", None) if starting else ("completed", "success")
    require((run["status"], run["conclusion"]) == status, "unexpected retry state")
    path = f"runs/{run['id']}"
    first = reader.get(path + "/attempts/1")
    prior_key, prior, mac, bound = original(reader, first, workflow)
    require(prior_key == key, "changed run or source")
    # Do not use the default 'latest' projection. Each attempt must identify
    # its own jobs and the complete history must agree with both responses.
    retry, = jobs(reader.get(path + "/attempts/2/jobs?per_page=100"), 1)
    require(retry["name"] == MAC and instant(first["updated_at"]) <= instant(retry["created_at"])
            and instant(first["updated_at"]) <= instant(run["updated_at"])
            and (retry["status"], retry["conclusion"]) == status, "unexpected retry job")
    job_identity(retry, run, matrix[MAC])
    all_jobs = jobs(reader.get(path + "/jobs?filter=all&per_page=100"), 7)
    require(ci.encode(all_jobs) == ci.encode(sorted(prior + [retry], key=lambda j: j["id"])),
            "changed or unexpected jobs in retry history")
    if starting:
        require(starting == (str(run["id"]), str(run["run_number"]), str(retry["id"]),
                             "refs/tags/" + run["head_branch"], run["head_sha"], run["head_commit"]["tree_id"])
                and retry["completed_at"] is None and instant(retry["started_at"]) <= time.time(),
                "current job does not match the authorized retry")
    else:
        bound.update(successes(run, [retry], {MAC: matrix[MAC]}))
    rows = [j for j in prior if j is not mac] + [retry]
    rules = tag_test.protection(ci.OWNER[1], reader)
    items = checks.bound_artifacts(first if starting else run, bound, reader.get(path + "/artifacts?per_page=100"))
    by_name = {j["name"]: j for j in rows}
    for platform, item in items.items():
        job = by_name["Build and test on " + platform]
        upload = job["steps"][7]
        url = f"{API}/actions/artifacts/{item['id']}"
        require(item["url"] == url and item["archive_download_url"] == url + "/zip"
                and instant(upload["started_at"]) <= instant(item["created_at"])
                <= instant(item["updated_at"]) < instant(upload["completed_at"]) + 1,
                "artifact outside successful upload")
    # Bind the original history and stable retry identity. The replacement's
    # steps will change and its ZIP cannot exist at admission.
    retained = {k: v for k, v in items.items() if k != ci.RETRY_PLATFORM}
    history = ci.digest(ci.encode([key, first["check_suite_id"], prior, MESSAGES, retained,
                                   run["check_suite_id"], retry["id"], retry["runner_id"],
                                   retry["created_at"], retry["started_at"]]))
    latest = reader.get(path)
    require(identity(latest, workflow, 2)[1] == key and latest["check_suite_id"] == run["check_suite_id"]
            and (latest["status"], latest["conclusion"]) == status
            and latest["updated_at"] == run["updated_at"], "stale retry metadata")
    return dict(bound=bound, jobs=rows, items=items, rulesets=rules,
                capacity=dict(original_job=mac["id"], job=retry["id"], history_sha256=history))
