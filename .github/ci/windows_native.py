"""Verify the frozen Windows fix in a disposable runner checkout."""

import ctypes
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

BASE = "aa4640108a9886a740241cc2c796839dd723623ffb0f2780c4f05e70a0457e5b"
SOURCE = "33504656775871b9c144f4276e01545d55f583dfdb6eec02a48c8d9c5a8cfc5f"
TREE = "6465823c0d2cdba27d39895cd3aab88fc94160ec987c3b04803a632b5b806c71"
LIST = "857eb7bca760f538d7e76b6d7e46c9f2286dea6f59feeb72d000b7c3883b897e"
PATCH = "f11cc171b853d11ef69cbc638f32110e908dc04e40b47a6ac1979154e89c93c6"
WORKFLOW = ".github/workflows/windows-native.yml"
CONTROL = Path(__file__).resolve().parents[2]
CHECKOUT = Path("source")
MACHINES = {"windows-x64": 0x8664, "windows-arm64": 0xaa64}
EXTRA = {
    "watt": ["source::tools::server::workspace_depth_counts_directories_only"],
    "source_tools": [
        "checking_an_editor_tree_uses_the_current_expansion_and_original_offsets",
        "editor_file_uris_keep_outside_buffers_isolated",
        "editor_imports_keep_host_paths_out_of_diagnostics",
        "editor_only_links_file_uris_that_stay_in_the_workspace",
        "editor_resolves_calls_and_local_uris_and_obeys_shutdown",
        "editor_uses_unsaved_text_and_utf16_locations",
        "import_path_errors_use_the_source_document_instead_of_the_token",
        "incomplete_buffers_do_not_break_later_requests",
        "lsp_uses_open_typed_dependencies_until_close",
        "typed_import_diagnostics_track_the_entry_edge",
        "unsupported_source_import_points_to_its_declaration",
    ],
}


def require(ok, message):
    if not ok:
        raise ValueError(message)


def sha(data):
    return hashlib.sha256(data).hexdigest()


def git(directory, *args, data=None):
    return subprocess.run(["git", *args], input=data, cwd=directory, check=True,
                          stdout=subprocess.PIPE, timeout=60).stdout


def admit(env, event):
    control = env["GITHUB_SHA"]
    repo = "sendanor/watt"
    ref = "refs/heads/develop"
    expected = dict(GITHUB_SERVER_URL="https://github.com", GITHUB_ACTIONS="true",
                    GITHUB_EVENT_NAME="workflow_dispatch", GITHUB_REF_TYPE="branch",
                    GITHUB_REF=ref, GITHUB_REF_NAME="develop", GITHUB_REPOSITORY=repo,
                    GITHUB_REPOSITORY_ID="1503826702", GITHUB_WORKFLOW_SHA=control,
                    GITHUB_WORKFLOW_REF=f"{repo}/{WORKFLOW}@{ref}", GITHUB_RUN_NUMBER="1",
                    GITHUB_RUN_ATTEMPT="1", CI_COUNT="2", RUNNER_ENVIRONMENT="github-hosted",
                    RUNNER_OS="Windows")
    require(all(env.get(k) == v for k, v in expected.items()), "unexpected workflow context")
    require(re.fullmatch("[a-f0-9]{64}", control) and control != "0" * 64
            and event["ref"] in ("develop", ref) and event["inputs"] == {"control": control},
            "different manual input or ref")
    r, actor = event["repository"], event["sender"]
    require(type(r["id"]) is int and r["id"] == 1503826702 and r["full_name"] == repo
            and r["private"] is False and r["fork"] is False and r["visibility"] == "public"
            and r["default_branch"] == "develop", "wrong repository")
    require(actor["type"] == "User" and actor["login"] and type(actor["id"]) is int
            and actor["id"] > 0 and str(actor["id"]) == env["GITHUB_ACTOR_ID"]
            and actor["login"] == env["GITHUB_ACTOR"] == env["GITHUB_TRIGGERING_ACTOR"],
            "unexpected dispatcher")
    key = env["CI_PLATFORM"]
    require(key in MACHINES and env["RUNNER_ARCH"] == key.split("-")[1].upper()
            and re.fullmatch("[1-9][0-9]*", env["GITHUB_RUN_ID"]), "wrong job")
    return control, key


def machine(key):
    require(sys.platform == "win32" and ctypes.sizeof(ctypes.c_void_p) == 8, "expected Windows")
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.GetCurrentProcess.restype = ctypes.c_void_p
    process, native = ctypes.c_ushort(), ctypes.c_ushort()
    query = kernel.IsWow64Process2
    query.argtypes = [ctypes.c_void_p, ctypes.POINTER(ctypes.c_ushort), ctypes.POINTER(ctypes.c_ushort)]
    require(query(kernel.GetCurrentProcess(), ctypes.byref(process), ctypes.byref(native)),
            "missing architecture evidence")
    require(process.value == 0 and native.value == MACHINES[key], "emulated or wrong Windows host")
    return native.value


def clean(directory, pin):
    require(git(directory, "rev-parse", "HEAD").strip().decode() == pin
            and not git(directory, "status", "--porcelain", "--ignored"), "wrong or dirty checkout")


def source_tree(directory):
    clean(directory, SOURCE)
    require(git(directory, "rev-parse", "HEAD^", "HEAD^{tree}").decode().splitlines() == [BASE, TREE],
            "wrong candidate history")
    listing = git(directory, "ls-tree", "-r", "HEAD")
    require(sha(listing) == LIST and len(listing.splitlines()) == 835, "wrong source inventory")
    for line in listing.decode("ascii").splitlines():
        meta, name = line.split("\t")
        path = directory / name
        require(path.is_file() and not path.is_symlink() and path.stat().st_nlink == 1
                and path.resolve() == directory.resolve() / name, "redirected source")
        data = path.read_bytes()
        require(sha(b"blob %d\0" % len(data) + data) == meta.split()[2], f"changed source: {name}")


def reconstruct(directory, delta):
    # The candidate is not on develop. Materialize only the independently
    # reviewed bytes under the runner's detached checkout. Never push refs.
    clean(directory, BASE)
    # Git's diff.suppressBlankEmpty omits the space on context-only lines.
    patch = b"".join((line or b" ") + b"\n" for line in delta.splitlines())
    require(sha(patch) == PATCH, "unexpected Windows patch")
    parent = git(directory, "cat-file", "commit", BASE)
    people = [line.rsplit(b" ", 2)[0] + b" 1798816933 +0200" for line in parent.splitlines()[2:4]]
    body = (f"tree {TREE}\nparent {BASE}\n".encode() + b"\n".join(people)
            + b"\n\nFix Windows directory locking, source paths, editor URIs and Node startup\n\n"
            b"Read the directory marker through the locked handle. Map confined host paths to virtual "
            b"source names and local editor URIs to workspace files, preserving overlay isolation. "
            b"Load the embedded adapter from two verified child environment values to keep the Node "
            b"command short and stdin available.\n\nExtend the CLI, directory, editor and environment "
            b"checks for failure and recovery.\n")
    require(sha(b"commit %d\0" % len(body) + body) == SOURCE, "unexpected candidate identity")
    git(directory, "apply", "--index", "--whitespace=error", "-", data=patch)
    require(git(directory, "write-tree").decode().strip() == TREE, "unexpected candidate tree")
    require(git(directory, "hash-object", "-t", "commit", "-w", "--stdin",
                data=body).decode().strip() == SOURCE, "unexpected candidate commit")
    git(directory, "checkout", "--quiet", "--detach", SOURCE)
    source_tree(directory)


def results(output, count, pin, full):
    rows = [s for s in output.decode("utf8").splitlines() if s]
    require(len(rows) == count + 2 and rows[0] == f"running {count} test" + ("s" if count != 1 else ""),
            "incomplete libtest output")
    matches = [re.fullmatch(r"test ([a-zA-Z0-9_:]+) \.\.\. ok", line) for line in rows[1:-1]]
    require(all(matches), "test did not pass")
    names = sorted(m[1] for m in matches)
    require(len(set(names)) == count and sha(("\n".join(names) + "\n").encode()) == pin,
            "changed or repeated names")
    end = re.fullmatch(rf"test result: ok\. {count} passed; 0 failed; 0 ignored; 0 measured; "
                       r"([0-9]+) filtered out; finished in [0-9]+\.[0-9]+s", rows[-1])
    require(end and (not full or end[1] == "0"), "invalid test summary")
    return dict(passed=count, names_sha256=pin, filtered=int(end[1]))


def call(args, info):
    info["start_utc_ns"] = time.time_ns()
    started = time.monotonic_ns()
    proc = subprocess.run(args, cwd=CHECKOUT, stdin=subprocess.DEVNULL, capture_output=True)
    info.update(elapsed_ns=time.monotonic_ns() - started, status=proc.returncode,
                stdout_sha256=sha(proc.stdout), stderr_sha256=sha(proc.stderr))
    for stream in (proc.stdout, proc.stderr):
        for line in stream.decode("utf8", "replace").splitlines():
            print("| " + line)
    return proc


def tests(ci, key, work, record):
    native = ci.native
    data = native.metadata(key, SOURCE)
    target = data["target"]
    cargo, rustc = ci.install(target)
    flags = ["--target", target, "--target-dir", work / "target"]
    cli = work / "target" / target / "release" / "watt.exe"
    deps = cli.parent / "deps"
    record.update(target=target, rustc=rustc, profile="release", locked=True, lock_sha256=data["lock_sha256"],
                  suites={}, additional={})
    require(call([*cargo, "build", "--locked", "--release", "--bin", "watt", *flags],
                 record["build"]).returncode == 0, "CLI build failed")
    cli_sha = ci.check_cli(work, cli, key)
    record["cli_sha256"] = cli_sha
    # Run every canonical integration target even after a test failure.
    # A missing result or changed binary cannot earn a successful verdict.
    failures = []
    for suite in (*ci.SUITES, *EXTRA):
        require(ci.check_cli(work, cli, key) == cli_sha, "CLI changed before tests")
        full = suite in ci.SUITES
        group = record["suites" if full else "additional"]
        info = group[suite] = {}
        flag = "--bin" if suite == "watt" else "--test"
        before = set(ci.harnesses(deps, suite, key))
        require(not before or suite == "watt", "pre-existing harness")
        args = [*cargo, "test", "--locked", "--release", "--no-fail-fast", flag, suite, *flags]
        if full:
            count, pin = ci.INVENTORY["windows"][suite]
        else:
            args += ["--", "--exact", *EXTRA[suite]]
            count = len(EXTRA[suite])
            pin = sha(("\n".join(sorted(EXTRA[suite])) + "\n").encode())
        print(f"Testing {suite}", flush=True)
        proc = call(args, info)
        require(ci.check_cli(work, cli, key) == cli_sha, "CLI changed during tests")
        added = set(ci.harnesses(deps, suite, key)) - before
        if len(added) == 1:
            path = added.pop()
            require(not path.is_symlink() and path.is_file() and path.stat().st_nlink == 1,
                    "invalid harness")
            native.check_architecture(path, key)
            info.update(harness=path.name, harness_sha256=native.digest(path))
        try:
            require(proc.returncode == 0 and "harness" in info, "missing harness or failed command")
            info.update(results(proc.stdout, count, pin, full))
        except ValueError as exc:
            failures.append(suite)
            info["failure"] = str(exc)
    started = time.monotonic_ns()
    native.smoke(cli, data["version"], work)
    record["smoke_ns"] = time.monotonic_ns() - started
    require(ci.check_cli(work, cli, key) == cli_sha, "CLI changed after smoke")
    for group in (record["suites"], record["additional"]):
        for info in group.values():
            if "harness" in info:
                require(native.digest(deps / info["harness"]) == info["harness_sha256"],
                        "harness changed")
    require(not failures, f"failed or incomplete suites: {failures}")


def main():
    env = os.environ
    control, key = admit(env, json.loads(Path(env["GITHUB_EVENT_PATH"]).read_bytes()))
    host = machine(key)
    require(CONTROL == Path("control").resolve() and not CHECKOUT.is_symlink()
            and not CHECKOUT.is_junction(), "unexpected checkout root")
    clean(CONTROL, control)
    parents = git(CONTROL, "cat-file", "commit", control).split(b"\n\n", 1)[0].splitlines()
    require([p for p in parents if p.startswith(b"parent ")] == [f"parent {BASE}".encode()],
            "unexpected control parent")
    reconstruct(CHECKOUT, Path(__file__).with_name("windows-33504656.patch").read_bytes())
    sys.path.insert(0, str(CHECKOUT.resolve() / ".github/ci"))
    import ci
    native = ci.native
    native.check_host(key, env["CI_IMAGE"])
    native.check_architecture(Path(sys.executable), key)
    require(platform.python_version() == ci.PYTHON, "wrong Python version")
    run = env["GITHUB_RUN_ID"]
    record = dict(scope="Windows verification only", build=dict(platform=key), status="HOLD", source=SOURCE, tree=TREE,
                  source_inventory=LIST, patch=PATCH, control=control, platform=key, machine=host,
                  workflow_sha256=native.digest(CONTROL / WORKFLOW), driver_sha256=native.digest(Path(__file__)),
                  ci_sha256=native.digest(CHECKOUT / ".github/ci/ci.py"),
                  smoke_driver_sha256=native.digest(CHECKOUT / "scripts/release/platform_build.py"),
                  rust_pin_sha256=native.digest(CHECKOUT / "rust-toolchain.toml"),
                  event=env["GITHUB_EVENT_NAME"], ref=env["GITHUB_REF"], attempt=1, python=ci.PYTHON,
                  run=f"https://github.com/sendanor/watt/actions/runs/{run}/attempts/1")
    for var in list(env):
        if var.startswith(("CARGO_", "WATT_", "RUSTC_", "RUSTDOC_", "ACTIONS_")) or var in {
            "RUSTC", "RUSTFLAGS", "RUSTDOCFLAGS", "LLVM_PROFILE_FILE", "NODE_OPTIONS", "NODE_PATH"
        }:
            del env[var]
    try:
        record["node"] = ci.check_node(key)
        with tempfile.TemporaryDirectory() as tmp:
            work = Path(tmp)
            env.update(CARGO_HOME=str(work / "cargo"), CARGO_BUILD_JOBS="2", RUST_TEST_THREADS="1",
                       RAYON_NUM_THREADS="1", WATT_TEST_SCRATCH=str(work / "tests"))
            tests(ci, key, work, record)
        source_tree(CHECKOUT)
        clean(CONTROL, control)
        record["status"] = "NATIVE_CASES_PASSED"
    finally:
        ci.report(record)


if __name__ == "__main__":
    # Windows pipes can default to an ANSI code page. Keep decoded diagnostics
    # printable while the receipt continues to hash the original byte streams.
    sys.stdout.reconfigure(encoding="utf-8", errors="backslashreplace")
    main()
