"""Manual Windows entry point and shared native checks for development tags."""

import ctypes
import os
from pathlib import Path
import re
import sys
import tempfile
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
import ci
import develop
from ci import SOURCE, digest, require
from develop import call, cases

MACHINES = {"windows-x64": 0x8664, "windows-arm64": 0xaa64}
PROOF_UNIT = "proof::tests::build_never_enters_replay_in_either_scope"
PROOF_REPORT = "b0331740c50bc3d8d3a844455be76b05c753bfdec33fefa3611eadc026c1ae5e"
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


def tag_plan(system):
    """Keep the original manual selections. Run each tag harness exactly once."""
    suites = {name: ci.INVENTORY[system][name] for name in ci.SUITES}
    extra = EXTRA.copy() if system == "windows" else {}
    extra["watt"] = [PROOF_UNIT, *extra.get("watt", [])]
    return {**suites, "proof": ci.PROOF}, extra


def proof_unit(output, info):
    # The CLI writes 54 three-line findings directly between the libtest
    # prefix and its verdict. Check every byte before parsing the normal
    # result rows. The command receipt retains the original stdout digest.
    prefix = f"test {PROOF_UNIT} ... ".encode()
    before, marker, tail = output.replace(b"\r\n", b"\n").partition(prefix)
    findings, ok, after = tail.partition(b"\nok\n")
    require(marker and before.endswith(b"\n") and ok and digest(findings + b"\n") == PROOF_REPORT,
            "missing or changed proof unit report")
    info["proof_report_sha256"] = PROOF_REPORT
    return before + marker + b"ok\n" + after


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


def tests(key, work, record, package=None):
    native = ci.native
    data = native.metadata(key, record["source"])
    target = data["target"]
    cargo, rustc = ci.install(target)
    flags = ["--target", target, "--target-dir", work / "target"]
    system = key.split("-")[0]
    if package is not None:
        suites, extra = tag_plan(system)
    else:
        suites, extra = ci.INVENTORY[system], EXTRA if system == "windows" else {}
    cli = work / "target" / target / "release" / native.executable(key)
    deps = cli.parent / "deps"
    record.update(target=target, version=data["version"], rustc=rustc, profile="release", locked=True, lock_sha256=data["lock_sha256"],
                  suites={}, additional={})
    require(call([*cargo, "build", "--locked", "--release", "--bin", "watt", *flags],
                 record["build"]).returncode == 0, "CLI build failed")
    cli_sha = ci.check_cli(work, cli, key)
    record["cli_sha256"] = cli_sha
    # Run every canonical integration target even after a test failure.
    # A missing result or changed binary cannot earn a successful verdict.
    failures = []
    for suite in (*suites, *extra):
        require(ci.check_cli(work, cli, key) == cli_sha, "CLI changed before tests")
        full = suite in suites
        group = record["suites" if full else "additional"]
        info = group[suite] = {}
        flag = "--bin" if suite == "watt" else "--test"
        before = set(ci.harnesses(deps, suite, key))
        require(not before or suite == "watt", "pre-existing harness")
        args = [*cargo, "test", "--locked", "--release", "--no-fail-fast", flag, suite, *flags]
        if full:
            count, pin = suites[suite]
        else:
            args += ["--", "--exact", *extra[suite]]
            count = len(extra[suite])
            pin = digest(("\n".join(sorted(extra[suite])) + "\n").encode())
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
            output = proc.stdout
            if package is not None and suite == "watt":
                output = proof_unit(output, info)
            info.update(cases(output, count, pin, full))
            if package is not None and not full:
                require(info["filtered"] > 0, "expected an exact subset of the harness")
        except ValueError as exc:
            failures.append(suite)
            info["failure"] = str(exc)
    started = time.monotonic_ns()
    native.smoke(cli, data["version"], work)
    record["smoke_ns"] = time.monotonic_ns() - started
    require(ci.check_cli(work, cli, key) == cli_sha, "CLI changed after smoke")
    require(not failures, f"failed or incomplete suites: {failures}")
    # Package only this invocation's tested CLI, while it and all harnesses
    # are still present. Manual Windows diagnostics never request a package.
    product = None
    if package is not None:
        product = package(record, work, cli, dict(data, sha256=cli_sha))
        require(ci.check_cli(work, cli, key) == cli_sha, "CLI changed during packaging")
    for group in (record["suites"], record["additional"]):
        for info in group.values():
            if "harness" in info:
                require(native.digest(deps / info["harness"]) == info["harness_sha256"],
                        "harness changed")
    return product


def execute(record, package=None):
    key = record["platform"]
    ci.native.check_host(key, record["image"])
    record.update(driver_sha256=ci.native.digest(Path(__file__)),
                  smoke_driver_sha256=ci.native.digest(SOURCE / "scripts/release/platform_build.py"))
    if key in MACHINES:
        record["machine"] = machine(key)
        ci.native.check_architecture(Path(sys.executable), key)
    env = os.environ
    for var in list(env):
        if var.startswith(("CARGO_", "WATT_", "RUSTC_", "RUSTDOC_", "ACTIONS_")) or var in {
            "RUSTC", "RUSTFLAGS", "RUSTDOCFLAGS", "LLVM_PROFILE_FILE", "NODE_OPTIONS", "NODE_PATH"
        }:
            del env[var]
    record["node"] = ci.check_node(key)
    # Unix socket fixtures need short paths, including on macOS.
    with tempfile.TemporaryDirectory(dir=None if os.name == "nt" else "/tmp") as tmp:
        work = Path(tmp)
        env.update(CARGO_HOME=str(work / "cargo"), CARGO_BUILD_JOBS="2", RUST_TEST_THREADS="1",
                   RAYON_NUM_THREADS="1", WATT_TEST_SCRATCH=str(work / "tests"))
        return tests(key, work, record, package)


def main():
    key = os.environ["CI_PLATFORM"]
    require(key in MACHINES and os.environ["RUNNER_OS"] == "Windows"
            and os.environ["RUNNER_ARCH"] == key.split("-")[1].upper()
            and os.environ["CI_IMAGE"] == ci.native.PLATFORMS[key][0], "wrong Windows job")
    develop.run(develop.WINDOWS, key, execute)


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8", errors="backslashreplace")
    require(len(sys.argv) == 1, "unexpected arguments")
    main()
