"""Shared native build and test support for the owner-tag workflow."""

import hashlib
import json
import os
from pathlib import Path
import platform
import re
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts/release"))
import platform_build as native
from platform_build import SOURCE, require

REPO = "sendanor/watt"
REPO_ID = 1503826702
WORKFLOW = ".github/workflows/tag-test.yml"
RETRY_PLATFORM = "macos-arm64"
OWNER = ("thejhh", 905840)
PYTHON = "3.14.11"
NODE = "24.24.0"
SUITES = ("cli", "ux", "disk", "environment")
# The protected tag runs this complete integration target on every native host.
PROOF = (12, "531efdb6a6072bbb4dc3f438f1cede65fcd6342db3244bd9fc39eae8debdae2a")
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


def admit():
    env = os.environ
    ref = env["GITHUB_REF"]
    require(re.fullmatch(r"refs/tags/v0\.1\.[1-9][0-9]*", ref), "invalid or reserved tag")
    source = env["GITHUB_SHA"]
    require(re.fullmatch("[0-9a-f]{64}", source) and source != "0" * 64, "expected a full SHA-256 commit")
    if env["GITHUB_RUN_ATTEMPT"] != "1":
        require(env["GITHUB_RUN_ATTEMPT"] == "2" and env["CI_PLATFORM"] == RETRY_PLATFORM
                and env["GITHUB_ACTOR"] == OWNER[0] and env["GITHUB_ACTOR_ID"] == str(OWNER[1]),
                "unexpected retry scope")
    expected = dict(GITHUB_ACTIONS="true",
                    GITHUB_SERVER_URL="https://github.com", GITHUB_EVENT_NAME="push",
                    GITHUB_REPOSITORY=REPO, GITHUB_REPOSITORY_ID=str(REPO_ID),
                    GITHUB_REF_NAME=ref.removeprefix("refs/tags/"), GITHUB_REF_TYPE="tag",
                    GITHUB_REF_PROTECTED="true", GITHUB_WORKFLOW_SHA=source,
                    GITHUB_WORKFLOW_REF=f"{REPO}/{WORKFLOW}@{ref}", CI_MATRIX_SIZE="6")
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


def check_cli(work, compiled, key):
    # Cargo can hard-link the CLI into deps. Neither the final name nor a
    # parent under the private target may redirect the executable elsewhere.
    require(compiled.is_file() and not compiled.is_symlink()
            and compiled.resolve() == work.resolve() / compiled.relative_to(work),
            "unexpected CLI path")
    native.check_architecture(compiled, key)
    return native.digest(compiled)


def report(manifest):
    encoded = encode(manifest)
    key = manifest["build"]["platform"]
    print(encoded.decode(), flush=True)
    with Path(os.environ["GITHUB_STEP_SUMMARY"]).open("a", encoding="utf8") as summary:
        summary.write(f"### Native CI · {key}\n\nReceipt SHA-256 `{digest(encoded)}`\n\n"
                      f"```json\n{encoded.decode()}```\n")


if __name__ == "__main__":
    raise SystemExit("Use the protected tag workflow entry point")
