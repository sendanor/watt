"""Build and test the native CLI without creating a distribution."""

from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import subprocess
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts/release"))
from package_cli import licenses
import platform_build as native
from platform_build import SOURCE, require

REPO = "sendanor/watt"
REPO_ID = 1503826702
REF = "refs/heads/develop"
WORKFLOW = ".github/workflows/ci.yml"
PYTHON = "3.14.11"
NODE = "24.24.0"
SUITES = ("cli", "ux", "disk", "environment")
# Review changes to platform-specific cfgs with the corresponding inventory.
INVENTORY = {
    "linux": {
        "cli": (83, "334a4278142df3e0d25e47f9f7abb1a04520a07b4aaef67df18c79dbb2dbdfe1"),
        "ux": (17, "6c5eac91cf0ec82b071a2b9d66318d856aaa41674d31e48b860e568489b38e5f"),
        "disk": (23, "a1d5e6578b15bda33f5b2798fe7f58d676245896cf8780c37891e9c2125a258f"),
        "environment": (108, "81b2ba9bb424930f20c25c451bf7442df3ff753afcd7863fe8203fd8bbd187cd"),
    },
    "macos": {
        "cli": (81, "b5d35746be144673c7059530a382991dc175eaacba2e3f7090c254d4094e34d5"),
        "ux": (13, "2601b97431ab66d8b2832e76d0c98449628a1f20b6ef58b92439c86492b50013"),
        "disk": (22, "29dc5208daaea2898b1f8fc48795d0e7a2054ca5ca8cee76e190721bbbb0d846"),
        "environment": (108, "81b2ba9bb424930f20c25c451bf7442df3ff753afcd7863fe8203fd8bbd187cd"),
    },
    "windows": {
        "cli": (80, "86d8a4c346d1c5bbb1f234309cccefcedb522c1a7d054d058f61613a0578160e"),
        "ux": (13, "2601b97431ab66d8b2832e76d0c98449628a1f20b6ef58b92439c86492b50013"),
        "disk": (20, "f4300f6c2dd12c0730637a3387c00d088e1e3a71035c4ea05f1cd09260447396"),
        "environment": (107, "c08dbdb33f2491276a2aba94caf2db18b7f15cd4499fe662814e7b46506e0189"),
    },
}


def admit(workflow=WORKFLOW, ref=REF, ref_type="branch"):
    env = os.environ
    source = env["GITHUB_SHA"]
    require(re.fullmatch("[0-9a-f]{64}", source) and source != "0" * 64, "expected a full SHA-256 commit")
    expected = dict(GITHUB_ACTIONS="true", GITHUB_RUN_ATTEMPT="1",
                    GITHUB_SERVER_URL="https://github.com", GITHUB_EVENT_NAME="push",
                    GITHUB_REPOSITORY=REPO, GITHUB_REPOSITORY_ID=str(REPO_ID),
                    GITHUB_REF=ref, GITHUB_REF_TYPE=ref_type, GITHUB_WORKFLOW_SHA=source,
                    GITHUB_WORKFLOW_REF=f"{REPO}/{workflow}@{ref}", CI_MATRIX_SIZE="6")
    require(all(env.get(k) == v for k, v in expected.items()), "unexpected CI context")
    require(env["GITHUB_ACTOR"] and env["GITHUB_ACTOR"] == env["GITHUB_TRIGGERING_ACTOR"],
            "unexpected rerun actor")
    event = json.loads(Path(env["GITHUB_EVENT_PATH"]).read_bytes())
    repo = event["repository"]
    require(type(repo["id"]) is int and repo["id"] == REPO_ID
            and repo["full_name"] == REPO and repo["visibility"] == "public"
            and repo["private"] is False and repo["fork"] is False
            and "inputs" not in event and event["ref"] == ref and event["after"] == source
            and event["deleted"] is False and event["forced"] is False, "unexpected push")
    run, attempt = env["GITHUB_RUN_ID"], env["GITHUB_RUN_ATTEMPT"]
    require(all(re.fullmatch("[1-9][0-9]*", s) for s in (run, attempt)), "invalid run identity")
    native.check_host(env["CI_PLATFORM"], env["CI_IMAGE"])
    require(platform.python_version() == PYTHON, "wrong Python version")
    job = dict(repository=REPO, repository_id=REPO_ID, ref=ref, event="push",
               workflow=env["GITHUB_WORKFLOW_REF"], workflow_sha=source,
               run=f"https://github.com/{REPO}/actions/runs/{run}/attempts/{attempt}",
               run_id=run, attempt=attempt, os=env["RUNNER_OS"], arch=env["RUNNER_ARCH"],
               python=PYTHON)
    return job, event


def check_source(commit):
    require(native.run("git", "rev-parse", "HEAD")[0].strip() == commit
            and not native.run("git", "status", "--porcelain", "--ignored")[0],
            "expected the clean push commit")


def check_node(key):
    # The environment suite exercises the native index command's bundled adapter.
    # Probe the same PATH lookup and reject an emulated or different runtime.
    system, arch = key.split("-")
    target = {"linux": "linux", "macos": "darwin", "windows": "win32"}[system]
    info = native.run("node", "-p", "[process.versions.node, process.platform, process.arch].join(' ')")[0]
    require(info.strip() == f"{NODE} {target} {arch}", "wrong Node.js version or target")
    return dict(version=NODE, platform=target, arch=arch)


def install(target):
    toolchain = f"{native.RUST}-{target}"
    subprocess.run(["rustup", "toolchain", "install", toolchain, "--profile", "minimal",
                    "--no-self-update"], check=True)
    prefix = ["rustup", "run", toolchain]
    info = native.run(*prefix, "rustc", "-vV")[0].splitlines()
    require(f"host: {target}" in info and f"release: {native.RUST}" in info,
            "wrong host or Rust release")
    return prefix + ["cargo"], info


def digest(data):
    return hashlib.sha256(data).hexdigest()


def encode(value):
    return (json.dumps(value, indent=2, sort_keys=True) + "\n").encode()


def harnesses(deps, suite, key):
    # Each invocation builds just one test target in a previously empty target
    # directory. Bind the actual executable as well as the inventory of names.
    require(deps.is_dir() and not deps.is_symlink(), "invalid Cargo dependency directory")
    suffix = re.escape(Path(native.executable(key)).suffix)
    return [p for p in deps.glob(f"{suite}-*")
            if re.fullmatch(rf"{suite}-[0-9a-f]{{16}}{suffix}", p.name)]


def harness_sha(deps, suite, key):
    items = harnesses(deps, suite, key)
    require(len(items) == 1, f"missing or ambiguous {suite} harness")
    path = items[0]
    require(not path.is_symlink() and path.is_file() and path.stat().st_nlink == 1,
            f"invalid {suite} harness")
    native.check_architecture(path, key)
    return native.digest(path)


def check_cli(work, compiled, key):
    # Cargo can hard-link the CLI into deps. Neither the final name nor a
    # parent under the private target may redirect the executable elsewhere.
    require(compiled.is_file() and not compiled.is_symlink()
            and compiled.resolve() == work.resolve() / compiled.relative_to(work),
            "unexpected CLI path")
    native.check_architecture(compiled, key)
    return native.digest(compiled)


def test_suites(cargo, flags, key, deps):
    # Separate invocations bind each libtest summary to a specific target.
    # Run every target even on failure and share only this job's fresh build.
    passed = {}
    system = key.split("-")[0]
    for suite in SUITES:
        require(not harnesses(deps, suite, key), f"pre-existing {suite} harness")
        count, expected = INVENTORY[system][suite]
        args = [*cargo, "test", "--locked", "--release", "--no-fail-fast", "--test", suite, *flags]
        print(f"Testing {suite}", flush=True)
        result = subprocess.run(args, cwd=SOURCE, stdout=subprocess.PIPE)
        output = result.stdout.decode("utf8", "replace")
        print(output, flush=True)
        lines = [line for line in output.splitlines() if line]
        if result.returncode or len(lines) != count + 2 or lines[0] != f"running {count} tests":
            continue
        summary = (f"test result: ok. {count} passed; 0 failed; 0 ignored; "
                   "0 measured; 0 filtered out;")
        rows = [re.fullmatch(r"test ([a-zA-Z0-9_:]+) \.\.\. ok", line) for line in lines[1:-1]]
        if not all(rows) or not re.fullmatch(re.escape(summary) + r" finished in [0-9]+\.[0-9]+s", lines[-1]):
            continue
        names = sorted(row[1] for row in rows)
        actual = digest(("\n".join(names) + "\n").encode())
        if len(set(names)) == count and actual == expected:
            passed[suite] = dict(passed=count, names_sha256=actual,
                                 harness_sha256=harness_sha(deps, suite, key),
                                 stdout_sha256=digest(result.stdout))
    missing = sorted(set(SUITES) - passed.keys())
    require(not missing, f"failed or incomplete suites: {missing}")
    return passed


@contextmanager
def tested_cli(job, workflow, data):
    """Keep the original CLI and fresh harnesses alive until all checks finish."""
    commit = job["workflow_sha"]
    check_source(commit)
    key = os.environ["CI_PLATFORM"]
    for k in list(os.environ):
        if k.startswith(("CARGO_", "WATT_", "RUSTC_", "RUSTDOC_")) or k in {
            "RUSTC", "RUSTFLAGS", "RUSTDOCFLAGS", "LLVM_PROFILE_FILE", "NODE_OPTIONS", "NODE_PATH"
        }:
            del os.environ[k]

    node = check_node(key)
    # Short absolute paths keep Unix socket fixtures within sockaddr_un.
    with tempfile.TemporaryDirectory(dir=None if os.name == "nt" else "/tmp") as tmp:
        work = Path(tmp)
        os.environ.update(CARGO_HOME=str(work / "cargo"), CARGO_BUILD_JOBS="2",
                          RUST_TEST_THREADS="1", RAYON_NUM_THREADS="1",
                          WATT_TEST_SCRATCH=str(work / "tests"))
        target = data["target"]
        cargo, rustc = install(target)
        flags = ["--target", target, "--target-dir", work / "target"]
        subprocess.run([*cargo, "build", "--locked", "--release", "--bin", "watt", *flags],
                       check=True, cwd=SOURCE)
        compiled = work / "target" / target / "release" / native.executable(key)
        build = dict(data, sha256=check_cli(work, compiled, key))
        deps = compiled.parent / "deps"
        cases = test_suites(cargo, flags, key, deps)
        require(check_cli(work, compiled, key) == build["sha256"], "CLI changed during tests")
        manifest = dict(**job, build=build, tests=cases, node=node,
                        rustc=rustc, profile="release", locked=True,
                        toolchain_sha256=native.digest(SOURCE / "rust-toolchain.toml"),
                        workflow_sha256=native.digest(SOURCE / workflow),
                        driver_sha256=native.digest(SOURCE / ".github/ci/ci.py"),
                        platform_build_sha256=native.digest(SOURCE / "scripts/release/platform_build.py"))
        yield work, compiled, manifest
        require(check_cli(work, compiled, key) == build["sha256"], "CLI changed after tests")
        for suite, result in cases.items():
            require(harness_sha(deps, suite, key) == result["harness_sha256"],
                    f"changed {suite} harness")
        check_source(commit)


def report(manifest):
    encoded = encode(manifest)
    key = manifest["build"]["platform"]
    print(encoded.decode(), flush=True)
    with Path(os.environ["GITHUB_STEP_SUMMARY"]).open("a", encoding="utf8") as summary:
        summary.write(f"### Native CI · {key}\n\nReceipt SHA-256 `{digest(encoded)}`\n\n"
                      f"```json\n{encoded.decode()}```\n")


def main():
    job, _ = admit()
    data = native.metadata(os.environ["CI_PLATFORM"], job["workflow_sha"])
    # Preserve the lock and notices check independently of distribution.
    licenses(data["version"])
    with tested_cli(job, WORKFLOW, data) as (work, binary, manifest):
        smoke = work / "smoke"
        smoke.mkdir()
        native.smoke(binary.resolve(), data["version"], smoke)
    report(dict(kind="watt-native-test-v1", **manifest, smoke="passed"))


if __name__ == "__main__":
    main()
