"""Bind manual validations to the dispatched develop revision and the live public ref."""

import hashlib
import json
import os
from pathlib import Path
import platform
import re
import subprocess
import sys
import tempfile
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
import ci
from ci import SOURCE, REPO, REPO_ID, require

ROOT = Path(__file__).resolve().parents[2]
BRANCH = "refs/heads/develop"
WINDOWS = ".github/workflows/windows-native.yml"
PLATFORMS = ".github/workflows/validate-platforms.yml"
REMOTE = f"https://github.com/{REPO}.git"


def admit(env, event, workflow):
    commit = env["GITHUB_SHA"]
    require(workflow in (WINDOWS, PLATFORMS) and re.fullmatch("[0-9a-f]{64}", commit)
            and commit != "0"*64, "invalid workflow or event SHA")
    expected = dict(GITHUB_SERVER_URL="https://github.com", GITHUB_ACTIONS="true",
                    GITHUB_EVENT_NAME="workflow_dispatch", GITHUB_REF_TYPE="branch",
                    GITHUB_REF=BRANCH, GITHUB_REF_NAME="develop",
                    GITHUB_REPOSITORY=REPO, GITHUB_REPOSITORY_ID=str(REPO_ID),
                    GITHUB_WORKFLOW_SHA=commit, GITHUB_WORKFLOW_REF=f"{REPO}/{workflow}@{BRANCH}",
                    GITHUB_RUN_ATTEMPT="1", CI_COUNT="2", RUNNER_ENVIRONMENT="github-hosted")
    require(all(env.get(k) == v for k, v in expected.items()), "unexpected dispatch context")
    require(event["ref"] in ("develop", BRANCH) and event.get("inputs") in (None, {}),
            "expected develop without inputs")
    repo, actor = event["repository"], event["sender"]
    require(type(repo["id"]) is int and repo["id"] == REPO_ID and repo["full_name"] == REPO
            and repo["private"] is False and repo["fork"] is False and repo["visibility"] == "public"
            and repo["default_branch"] == "develop", "wrong repository")
    require(actor["type"] == "User" and actor["login"] and type(actor["id"]) is int
            and actor["id"] > 0 and str(actor["id"]) == env["GITHUB_ACTOR_ID"]
            and actor["login"] == env["GITHUB_ACTOR"] == env["GITHUB_TRIGGERING_ACTOR"],
            "unexpected dispatcher")
    require(all(re.fullmatch("[1-9][0-9]*", env[v]) for v in ("GITHUB_RUN_ID", "GITHUB_RUN_NUMBER")),
            "invalid run identity")
    return commit


def live_head():
    # A branch lookup is only a comparison. Never feed its result back into checkout.
    output = subprocess.run(
        ["git", "-c", "credential.helper=", "-c", "http.extraHeader=", "-c", "http.followRedirects=false",
         "ls-remote", "--exit-code", "--refs", REMOTE, BRANCH],
        stdin=subprocess.DEVNULL, capture_output=True, check=True, timeout=30,
        env={**os.environ, "GIT_TERMINAL_PROMPT": "0"}).stdout
    match = re.fullmatch(rb"([0-9a-f]{64})\trefs/heads/develop\r?\n", output)
    require(match and match[1] != b"0"*64, "missing or ambiguous develop head")
    return match[1].decode("ascii")


def observe(record, point):
    current = live_head()
    record[point] = dict(head=current, utc_ns=time.time_ns())
    if current != record["source"]:
        record["status"] = "STALE"
        raise ValueError(f"STALE: event {record['source']}, develop {current} at {point}")


def git(*args):
    return subprocess.run(["git", "--no-replace-objects", *args], cwd=SOURCE, check=True,
                          stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, timeout=60).stdout


def identity(commit):
    require(not SOURCE.is_symlink() and not SOURCE.is_junction() and ROOT == SOURCE.resolve()
            and (SOURCE / ".git").is_dir() and not (SOURCE / ".git").is_symlink()
            and not (SOURCE / ".git").is_junction(), "unexpected checkout root")
    require(git("rev-parse", "--show-object-format=storage").strip() == b"sha256"
            and git("rev-parse", "--verify", "HEAD^{commit}").strip().decode() == commit
            and not git("status", "--porcelain", "--ignored"), "wrong or dirty checkout")
    tree = git("rev-parse", "--verify", "HEAD^{tree}").strip().decode()
    require(re.fullmatch("[0-9a-f]{64}", tree), "invalid tree")
    listing = git("ls-tree", "-r", "-z", "--full-tree", "HEAD")
    require(listing.endswith(b"\0"), "empty or incomplete inventory")
    paths = listing[:-1].split(b"\0")
    for row in paths:
        meta, name = row.decode("utf8").split("\t", 1)
        mode, kind, oid = meta.split()
        path = ROOT / name
        require(mode in ("100644", "100755") and kind == "blob" and path.is_file()
                and not path.is_symlink() and path.stat().st_nlink == 1
                and path.resolve() == path and path.is_relative_to(ROOT), "unexpected source path")
        data = path.read_bytes()
        require(hashlib.sha256(b"blob %d\0" % len(data) + data).hexdigest() == oid,
                f"changed checkout bytes: {name}")
    return dict(tree=tree, source_inventory=ci.digest(listing), files=len(paths))


def run(workflow, key, execute):
    env = os.environ
    source = admit(env, json.loads(Path(env["GITHUB_EVENT_PATH"]).read_bytes()), workflow)
    require(platform.python_version() == ci.PYTHON, "wrong Python version")
    run_id = env["GITHUB_RUN_ID"]
    record = dict(status="HOLD", source=source, workflow_sha=source, workflow=env["GITHUB_WORKFLOW_REF"],
                  event=env["GITHUB_EVENT_NAME"], ref=BRANCH, repository_id=REPO_ID,
                  run=f"https://github.com/{REPO}/actions/runs/{run_id}/attempts/1",
                  run_number=int(env["GITHUB_RUN_NUMBER"]), attempt=1, python=ci.PYTHON,
                  platform=key, build=dict(platform=key), image=env["CI_IMAGE"],
                  os=env["RUNNER_OS"], arch=env["RUNNER_ARCH"])
    validate(record, workflow, execute, observe)


def validate(record, workflow, execute, observe):
    """Check the same source around the work, including failed test commands."""
    source = record["source"]
    try:
        snapshot = identity(source)
        record.update(snapshot, workflow_sha256=ci.native.digest(SOURCE / workflow),
                      guard_sha256=ci.native.digest(Path(__file__)),
                      ci_sha256=ci.native.digest(SOURCE / ".github/ci/ci.py"),
                      lock_sha256=ci.native.digest(SOURCE / "Cargo.lock"),
                      rust_pin_sha256=ci.native.digest(SOURCE / "rust-toolchain.toml"))
        observe(record, "before")
        try:
            result = execute(record)
        finally:
            # Even a failing test must not hide a changed ref. Network errors
            # or a dirty tree leave the job in HOLD, never a successful run.
            try:
                require(identity(source) == snapshot, "checkout changed during validation")
            finally:
                observe(record, "after")
        record["status"] = "CASES_PASSED_AT_SHA"
        return result
    finally:
        ci.report(record)


def cases(output, count, pin, full=True):
    rows = [s for s in output.decode("utf8").splitlines() if s]
    require(len(rows) == count + 2 and rows[0] == f"running {count} test" + ("s" if count != 1 else ""),
            "incomplete libtest output")
    matches = [re.fullmatch(r"test ([a-zA-Z0-9_:]+) \.\.\. ok", line) for line in rows[1:-1]]
    require(all(matches), "unexpected case output")
    names = sorted(m[1] for m in matches)
    require(len(set(names)) == count and ci.digest(("\n".join(names) + "\n").encode()) == pin,
            "changed or repeated names")
    end = re.fullmatch(rf"test result: ok\. {count} passed; 0 failed; 0 ignored; 0 measured; "
                       r"([0-9]+) filtered out; finished in [0-9]+\.[0-9]+s", rows[-1])
    require(end and (not full or end[1] == "0"), "invalid test summary")
    return dict(passed=count, names_sha256=pin, filtered=int(end[1]))


def call(args, info):
    info["start_utc_ns"] = time.time_ns()
    started = time.monotonic_ns()
    proc = subprocess.run(args, cwd=SOURCE, stdin=subprocess.DEVNULL, capture_output=True)
    info.update(elapsed_ns=time.monotonic_ns() - started, status=proc.returncode,
                stdout_sha256=ci.digest(proc.stdout), stderr_sha256=ci.digest(proc.stderr))
    for stream in (proc.stdout, proc.stderr):
        for line in stream.decode("utf8", "replace").splitlines():
            print("| " + line)
    return proc


def platforms(record):
    system = record["platform"]
    # Short macOS paths keep Unix socket fixtures inside sockaddr_un.
    with tempfile.TemporaryDirectory(dir=None if os.name == "nt" else "/tmp") as work:
        os.environ.update(CARGO_TARGET_DIR=str(Path(work) / "target"),
                          WATT_TEST_SCRATCH=str(Path(work) / "tests"))
        rustup = call(["rustup", "show", "active-toolchain"], record["build"])
        require(rustup.returncode == 0, "missing toolchain")
        record["toolchain"] = rustup.stdout.decode().strip()
        record["tests"] = {}
        proc = call(["cargo", "test", "--locked", "--release", "--no-fail-fast",
                     "--test", "cli", "--test", "ux", "--test", "disk", "--test", "environment"],
                    record["tests"])
        require(proc.returncode == 0, "platform tests failed")
        # Cargo can schedule targets in a different order. Check each whole
        # inventory once instead of trusting an exit code or a total count.
        suites = record["suites"] = {}
        block = []
        for line in proc.stdout.splitlines():
            if not line:
                continue
            block.append(line)
            if line.startswith(b"test result:"):
                name, = [name for name, (n, _) in ci.INVENTORY[system].items() if n == len(block)-2]
                require(name not in suites, "duplicate suite")
                suites[name] = cases(b"\n".join(block), *ci.INVENTORY[system][name])
                block = []
        require(not block and set(suites) == set(ci.SUITES), "incomplete suite set")


def main():
    key = {"macos-latest": "macos", "windows-latest": "windows"}[os.environ["CI_IMAGE"]]
    require((os.environ["RUNNER_OS"], platform.system()) ==
            {"macos": ("macOS", "Darwin"), "windows": ("Windows", "Windows")}[key],
            "wrong platform host")
    run(PLATFORMS, key, platforms)


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8", errors="backslashreplace")
    require(len(sys.argv) == 1, "unexpected arguments")
    main()
