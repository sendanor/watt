"""Build, test and inspect a native CI package on a fresh hosted runner."""

import io
import json
import os
from pathlib import Path
import platform
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts/release"))
import package_cli as package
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


def admit():
    env = os.environ
    source = env["GITHUB_SHA"]
    require(re.fullmatch("[0-9a-f]{64}", source), "expected a full SHA-256 commit")
    expected = dict(GITHUB_ACTIONS="true", GITHUB_RUN_ATTEMPT="1",
                    GITHUB_SERVER_URL="https://github.com", GITHUB_EVENT_NAME="push",
                    GITHUB_REPOSITORY=REPO, GITHUB_REPOSITORY_ID=str(REPO_ID),
                    GITHUB_REF=REF, GITHUB_REF_TYPE="branch", GITHUB_WORKFLOW_SHA=source,
                    GITHUB_WORKFLOW_REF=f"{REPO}/{WORKFLOW}@{REF}", CI_MATRIX_SIZE="6")
    require(all(env.get(k) == v for k, v in expected.items()), "unexpected CI context")
    require(env["GITHUB_ACTOR"] and env["GITHUB_ACTOR"] == env["GITHUB_TRIGGERING_ACTOR"],
            "unexpected rerun actor")
    event = json.loads(Path(env["GITHUB_EVENT_PATH"]).read_bytes())
    repo = event["repository"]
    require(repo["id"] == REPO_ID and repo["full_name"] == REPO and repo["visibility"] == "public"
            and repo["private"] is False and repo["fork"] is False
            and event["ref"] == REF and event["after"] == source
            and event["deleted"] is False and event["forced"] is False, "unexpected push")
    run, attempt = env["GITHUB_RUN_ID"], env["GITHUB_RUN_ATTEMPT"]
    require(all(re.fullmatch("[1-9][0-9]*", s) for s in (run, attempt)), "invalid run identity")
    native.check_host(env["CI_PLATFORM"], env["CI_IMAGE"])
    require(platform.python_version() == PYTHON, "wrong Python version")
    return dict(repository=REPO, repository_id=REPO_ID, ref=REF, event="push",
                workflow=env["GITHUB_WORKFLOW_REF"], workflow_sha=source,
                run=f"https://github.com/{REPO}/actions/runs/{run}/attempts/{attempt}",
                run_id=run, attempt=attempt, os=env["RUNNER_OS"], arch=env["RUNNER_ARCH"],
                python=PYTHON)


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


def test_suites(cargo, flags, system):
    # Separate invocations bind each libtest summary to a specific target.
    # Run every target even on failure and share only this job's fresh build.
    passed = {}
    for suite in SUITES:
        count, digest = INVENTORY[system][suite]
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
        actual = package.digest(("\n".join(names) + "\n").encode())
        if len(set(names)) == count and actual == digest:
            passed[suite] = dict(passed=count, names_sha256=actual)
    missing = sorted(set(SUITES) - passed.keys())
    require(not missing, f"failed or incomplete suites: {missing}")
    return passed


def check_package(work, data, binary, texts):
    name = binary.name
    receipt = dict(data, sha256=native.digest(binary))
    (binary.parent / "build.json").write_bytes(native.encode(receipt))
    native.validate_receipt(binary.parent, data["platform"], data["source"])
    payload = package.read(binary, receipt["sha256"])
    stem = "watt-ci-" + data["platform"]
    path = work / (stem + ".tar.gz")
    package.cli_archive(path, name, payload, texts, receipt)
    snapshot = package.read(path)
    archive_sha = package.digest(snapshot)
    identity = path.stat()

    # Read the packed executable back as data. Never extract paths from a tar.
    smoke = work / "smoke"
    smoke.mkdir()
    packed = smoke / name
    expected = {name: payload, **texts, "build.json": package.encode(receipt)}
    with tarfile.open(fileobj=io.BytesIO(snapshot), mode="r:gz") as archive:
        for member, (key, content) in zip(archive, expected.items(), strict=True):
            require(member.name == f"{stem}/{key}" and member.isfile()
                    and member.mode == (0o755 if key == name else 0o644)
                    and member.size == len(content), "unexpected archive entry")
            actual = archive.extractfile(member).read()
            require(actual == content, "incorrect archive bytes")
            if key == name:
                packed.write_bytes(actual)
    packed.chmod(0o755)
    native.check_architecture(packed, data["platform"])
    native.smoke(packed, data["version"], smoke)
    package.read(packed, receipt["sha256"])
    package.read(path, archive_sha)
    require(os.path.samestat(identity, path.stat()), "replaced archive")
    require(native.validate_receipt(binary.parent, data["platform"], data["source"]) == receipt,
            "staged CLI or receipt changed")
    return dict(build=receipt, archive=path.name, archive_sha256=archive_sha, smoke="passed")


def main():
    job = admit()
    commit = job["workflow_sha"]
    check_source(commit)
    key = os.environ["CI_PLATFORM"]
    data = native.metadata(key, commit)
    texts = package.licenses(data["version"])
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
        native.check_architecture(compiled, key)
        binary = work / "cli" / compiled.name
        binary.parent.mkdir()
        built_sha = native.digest(compiled)
        shutil.copyfile(compiled, binary)
        cases = test_suites(cargo, flags, key.split("-")[0])
        require(native.digest(compiled) == built_sha == native.digest(binary), "CLI changed during tests")
        product = check_package(work, data, binary, texts)
        require(native.digest(compiled) == product["build"]["sha256"] == built_sha,
                "binary differs from the original build")
        check_source(commit)
        manifest = dict(kind="watt-native-ci-v2", **job, **product, tests=cases, node=node,
                        rustc=rustc, profile="release", locked=True,
                        toolchain_sha256=native.digest(SOURCE / "rust-toolchain.toml"),
                        workflow_sha256=native.digest(SOURCE / WORKFLOW))
    # No package leaves the job. Emit the receipt only after all checks.
    encoded = package.encode(manifest)
    print(encoded.decode(), flush=True)
    with Path(os.environ["GITHUB_STEP_SUMMARY"]).open("a", encoding="utf8") as summary:
        summary.write(f"### Native CI · {key}\n\nReceipt SHA-256 `{package.digest(encoded)}`\n\n"
                      f"```json\n{encoded.decode()}```\n")


if __name__ == "__main__":
    main()
