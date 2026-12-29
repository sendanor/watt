#!/usr/bin/env python3
"""Compare one original WATTLE fixture in fresh CLI processes, cache off/on."""
import hashlib
import json
import os
from pathlib import Path
import re
import resource
import secrets
import shutil
import signal
import subprocess
import sys
import time


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def write_private(path, data):
    with open(path, "xb", opener=lambda name, flags: os.open(name, flags, 0o600)) as stream:
        stream.write(data)


def cache_entries(path):
    # Upstream cache filenames are URL-safe SHA-256 keys. Its separate
    # asynchronous stats files and temporary lock files are not code.
    entries = {}
    for file in path.rglob("*"):
        if re.fullmatch(r"[A-Za-z0-9_-]{43}", file.name):
            assert file.is_file() and not file.is_symlink()
            entries[str(file.relative_to(path))] = digest(file)
    return entries


def main():
    # The ordinary timing launcher cannot inherit profiles. Only the separate
    # instrumented gate supplies a fresh directory and its own unit object.
    coverage = len(sys.argv) == 7 and sys.argv[4] == "--coverage"
    if coverage:
        profiles, unit = (Path(arg).resolve(strict=True) for arg in sys.argv[5:])
    elif len(sys.argv) != 4:
        raise SystemExit("usage: scripts/test-jit-cache-experiment.sh BASELINE_WATT CACHE_WATT")
    run_root, baseline, candidate = [Path(arg).resolve(strict=True) for arg in sys.argv[1:4]]
    root = Path(__file__).resolve().parents[1]
    assert sys.platform == "linux"
    assert run_root.stat().st_mode & 0o777 == 0o700
    # Keep the existing scratch ownership lock alive even if the launcher
    # and Python are hard-stopped while a CLI child is still using code.
    lock = os.fstat(9)
    expected_lock = (run_root / ".watt-test-lock").stat()
    assert (lock.st_dev, lock.st_ino) == (expected_lock.st_dev, expected_lock.st_ino)
    assert baseline.is_file() and candidate.is_file()
    # Test the same default host limits on every fresh process. This
    # experiment is independent of developer-wide caches and environment.
    env = {key: value for key, value in os.environ.items()
           if not key.startswith("WATT_") and key != "LLVM_PROFILE_FILE"}
    env.update(RAYON_NUM_THREADS="1", RUST_TEST_THREADS="1", CARGO_BUILD_JOBS="1")
    cpu = min(os.sched_getaffinity(0))
    os.sched_setaffinity(0, {cpu})
    os.nice(10)
    deadline = time.monotonic() + 60

    def resource_guard():
        available = int(next(line.split()[1] for line in
                             Path("/proc/meminfo").read_text().splitlines()
                             if line.startswith("MemAvailable:")))
        pressure = float(re.search(r"avg10=([0-9.]+)",
                                   Path("/proc/pressure/memory").read_text())[1])
        disk = shutil.disk_usage(root).free
        if coverage:
            disk = min(disk, shutil.disk_usage(profiles).free)
        if available < 2300 * 1024 or pressure > 5 or disk < 12 * 1024**3:
            raise RuntimeError(f"shared-host resource guard: {available / 1024:.1f} MiB, PSI {pressure}, disk {disk / 1024**3:.2f} GiB")
        if time.monotonic() >= deadline:
            raise TimeoutError("bounded single-fixture experiment")

    sequence = 0

    def run(binary, cwd, args, settings, code, prefix=()):
        nonlocal sequence
        resource_guard()
        raw = None
        if coverage and binary in (candidate, unit):
            sequence += 1
            lane = "cli" if binary == candidate else "unit"
            raw = profiles / f"{lane}-{sequence}.profraw"
            assert not raw.exists() and not raw.is_symlink()
            settings = dict(settings, LLVM_PROFILE_FILE=str(raw))
        before = resource.getrusage(resource.RUSAGE_CHILDREN)
        start = time.monotonic()
        child = subprocess.Popen([*prefix, binary, *args], cwd=cwd, env=settings,
                                 stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                                 stderr=subprocess.PIPE, pass_fds=(9,))
        try:
            child_deadline = min(start + 20, deadline)
            while True:
                try:
                    stdout, stderr = child.communicate(timeout=min(.25, max(.01, child_deadline-time.monotonic())))
                    break
                except subprocess.TimeoutExpired:
                    resource_guard()
                    if time.monotonic() >= child_deadline:
                        raise TimeoutError("bounded single-fixture child")
        except BaseException:
            child.terminate()
            try:
                child.wait(timeout=2)
            except subprocess.TimeoutExpired:
                child.kill()
                child.wait()
            raise
        if raw is not None:
            assert raw.is_file() and not raw.is_symlink() and raw.stat().st_size
        elapsed = time.monotonic() - start
        after = resource.getrusage(resource.RUSAGE_CHILDREN)
        assert child.returncode == code, (args, child.returncode, stdout[-300:], stderr[-300:])
        return {"elapsed": elapsed, "user": after.ru_utime-before.ru_utime,
                "sys": after.ru_stime-before.ru_stime}, stdout, stderr

    resource_guard()
    assert not subprocess.check_output(["git", "status", "--porcelain", "--untracked-files=no"], cwd=root).strip()
    print(json.dumps({"cpu": cpu, "baseline_sha256": digest(baseline),
                      "candidate_sha256": digest(candidate),
                      "source_commit": subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=root, text=True).strip(),
                      "source_tree": subprocess.check_output(["git", "rev-parse", "HEAD^{tree}"], cwd=root, text=True).strip()}), flush=True)
    names = ("compiler", "shell", "source", "tools", "library")
    fixture_path = root / "tests/external-docs.json"
    fixture = json.loads(fixture_path.read_text())
    print(json.dumps({"fixture_sha256": digest(fixture_path),
                      "current_bootstrap_source_sha256":
                      {name: digest(root / "bootstrap" / f"{name}.watt") for name in names}}), flush=True)
    reference = run_root / "reference"
    reference.mkdir(mode=0o700)
    candidate_modules = run_root / "candidate-modules"
    candidate_modules.mkdir(mode=0o700)
    for name in names:
        for folder, executable in ((reference, baseline), (candidate_modules, candidate)):
            shutil.copyfile(root / "bootstrap" / f"{name}.watt", folder / f"{name}.watt")
            run(executable, folder, ["build", f"{name}.watt", "-o", f"{name}.wasm",
                                    "--no-cache"], env, 0)
        assert (reference / f"{name}.wasm").read_bytes() == (candidate_modules / f"{name}.wasm").read_bytes()
    print(json.dumps({"identical_bootstrap_sha256":
                      {name: digest(reference / f"{name}.wasm") for name in names}}), flush=True)
    run(baseline, reference, ["disk", "create", "dev"], env, 0)
    for name in names:
        run(baseline, reference, ["disk", "put", "dev", f"{name}.wasm", f"{name}.wasm"], env, 0)
    (reference / "src").mkdir()
    for name in ("main.watt", "docs.watt"):
        (reference / "src" / name).write_text(fixture[name])
        run(baseline, reference, ["disk", "put", "dev", f"src/{name}", f"src/{name}"], env, 0)
    original_disk = digest(reference / "dev")
    # Keep the first original test's native-vs-guest JSON assertion.
    # This is its direct native command, not another WATTLE launch.
    report_args = ["doc", "src/main.watt", "--external", "src/docs.watt", "--json", "--strict"]
    _, native_stdout, native_stderr = run(baseline, reference, report_args, env, 1)
    native_expected = json.loads(native_stdout + native_stderr)
    assert digest(reference / "dev") == original_disk
    print(json.dumps({"native_expected_stdout_sha256": hashlib.sha256(native_stdout).hexdigest(),
                      "native_expected_stderr_sha256": hashlib.sha256(native_stderr).hexdigest(),
                      "status": 1}), flush=True)

    # The cache is a new sibling of the guest images, not part of any
    # guest filesystem grant. Never materialize one from the caller.
    cache = run_root / "private-jit"
    cache.mkdir(mode=0o700)
    modules = cache / "modules"
    modules.mkdir(mode=0o700)
    assert not list(modules.iterdir())
    token = secrets.token_hex(32)
    write_private(cache / "owner", f"watt-test-jit-v1\n{token}\n".encode())
    write_private(cache / "config.toml", (
        f"[cache]\ndirectory = {json.dumps(str(modules), ensure_ascii=False)}\n"
    ).encode())
    cache_env = dict(env, WATT_TEST_JIT_CACHE_DIR=str(cache), WATT_TEST_JIT_CACHE_TOKEN=token)

    args = ["run", "--shell", "--disk", "dev", "shell.wasm", "--", *report_args]
    outcomes = {}
    entries_after_cold = None
    for name, executable, settings in (("baseline-off", baseline, env),
                                       ("baseline-opt-in-control", baseline, cache_env),
                                       ("candidate-off", candidate, env),
                                       ("candidate-cold", candidate, cache_env),
                                       ("candidate-warm", candidate, cache_env)):
        project = run_root / name
        project.mkdir(mode=0o700)
        shutil.copyfile(reference / "dev", project / "dev")
        assert digest(project / "dev") == original_disk
        metrics, stdout, stderr = run(executable, project, args, settings, 1)
        assert digest(project / "dev") == original_disk
        assert json.loads(stdout + stderr) == native_expected
        if outcomes:
            assert (stdout, stderr) == outcomes["baseline-off"], "changed stdout/stderr"
        outcomes[name] = (stdout, stderr)
        entries = cache_entries(modules)
        if name.endswith("-off") or name == "baseline-opt-in-control":
            assert not entries, "ordinary baseline or cache-off route used native cache"
        elif name == "candidate-cold":
            assert entries, "compiled module cache remained empty (wrong build or unavailable cache)"
            entries_after_cold = entries
        else:
            assert entries == entries_after_cold, "compiled module cache identity changed"
        print(json.dumps({"route": name, **metrics, "status": 1,
                          "stdout_bytes": len(stdout), "stderr_bytes": len(stderr),
                          "stdout_sha256": hashlib.sha256(stdout).hexdigest(),
                          "stderr_sha256": hashlib.sha256(stderr).hexdigest(),
                          "disk_sha256": original_disk, "cache_entries": len(entries)}), flush=True)
    print("PASS original native-vs-guest strict JSON report, ordinary baseline ignored experimental opt-in, fresh processes, exact status/output/disk and cache identity")

    # The untraced route above is the measurement. Separately verify
    # actual positive reads of native-code files without recording data
    # buffers (including the private marker), or timing the tracer.
    tracer = shutil.which("strace")
    assert tracer, "strace required for cache-read evidence"
    trace = (profiles / "warm.trace" if coverage else
             root / "target" / f"cache-warm-read-{time.time_ns()}.trace")
    write_private(trace, b"")
    project = run_root / "traced-warm"
    project.mkdir(mode=0o700)
    shutil.copyfile(reference / "dev", project / "dev")
    _, stdout, stderr = run(candidate, project, args, cache_env, 1, (
        tracer, "-f", "-yy", "-s", "0", "--kill-on-exit",
        "-e", "trace=openat,openat2,read,pread64,rename,renameat,renameat2",
        "-o", str(trace), "--",
    ))
    assert (stdout, stderr) == outcomes["baseline-off"]
    assert digest(project / "dev") == original_disk
    assert cache_entries(modules) == entries_after_cold
    reads = {}
    for line in trace.read_text().splitlines():
        # -yy annotates each read descriptor with the corresponding
        # path. A positive read on a known code key is required.
        match = re.search(r"\b(?:read|pread64)\(\d+<([^>]+)>,.*\)\s+=\s+([1-9]\d*)$", line)
        if match:
            name = Path(match[1])
            if name.is_relative_to(modules):
                key = str(name.relative_to(modules))
                if key in entries_after_cold:
                    reads[key] = reads.get(key, 0) + int(match[2])
        # Upstream performs this exclusive temporary-file creation on
        # compiled-code miss/recompute. Stats updates are independent.
        assert not (str(modules) in line and "wip-atomic-write-mod" in line)
    assert set(reads) == set(entries_after_cold), (reads, list(entries_after_cold))
    print(json.dumps({"route": "traced-warm-untimed", "positive_cache_reads": reads,
                      "trace_sha256": digest(trace), "trace_file": trace.name}), flush=True)
    print("PASS warm process read every prior compiled-code entry without recompilation writes")

    # A different valid module with a harmless custom section must acquire
    # a distinct compiled-code key, not reuse the original module's key.
    # This preserves the report semantics and exercises the exact input
    # identity boundary in a new guest process and fresh disk.
    project = run_root / "changed-module"
    project.mkdir(mode=0o700)
    shutil.copyfile(reference / "dev", project / "dev")
    modified_shell = project / "shell.wasm"
    modified_shell.write_bytes((reference / "shell.wasm").read_bytes() + b"\x00\x08\x07dot-key")
    run(baseline, project, ["disk", "put", "dev", "shell.wasm", "shell.wasm"], env, 0)
    changed_disk = digest(project / "dev")
    assert changed_disk != original_disk
    metrics, stdout, stderr = run(candidate, project, args, cache_env, 1)
    assert (stdout, stderr) == outcomes["baseline-off"]
    assert digest(project / "dev") == changed_disk
    changed_entries = cache_entries(modules)
    assert len(changed_entries) > len(entries_after_cold)
    assert all(changed_entries[key] == value for key, value in entries_after_cold.items())
    print(json.dumps({"route": "changed-module", **metrics, "status": 1,
                      "stdout_bytes": len(stdout), "stderr_bytes": len(stderr),
                      "disk_sha256": changed_disk, "cache_entries": len(changed_entries)}), flush=True)
    print("PASS exact module bytes changed the compiled-code key")

    # Partial/malformed opt-in must not accidentally use a global or old
    # cache. This is a separate cheap rejection, not a repeated full test.
    project = run_root / "invalid-opt-in"
    project.mkdir(mode=0o700)
    shutil.copyfile(reference / "dev", project / "dev")
    bad = dict(cache_env, WATT_TEST_JIT_CACHE_TOKEN="invalid")
    _, stdout, stderr = run(candidate, project, args, bad, 2)
    assert not stdout and b"test JIT run token" in stderr
    assert digest(project / "dev") == original_disk
    print("PASS malformed opt-in rejected without changing disk")
    # Permission, stale marker and control hardlink are rejected in the
    # actual CLI too; the enclosing run directory remains 0700 throughout.
    stale = ("0" if token[0] != "0" else "1") + token[1:]
    _, stdout, stderr = run(candidate, project, args,
                            dict(cache_env, WATT_TEST_JIT_CACHE_TOKEN=stale), 2)
    assert not stdout and b"test JIT cache control file does not match this run" in stderr
    try:
        modules.chmod(0o755)
        _, stdout, stderr = run(candidate, project, args, cache_env, 2)
        assert not stdout and b"test JIT cache directory must be canonical, private and host-owned" in stderr
    finally:
        modules.chmod(0o700)
    alias = cache / "config-hardlink"
    try:
        os.link(cache / "config.toml", alias)
        _, stdout, stderr = run(candidate, project, args, cache_env, 2)
        assert not stdout and b"invalid private test JIT cache control file" in stderr
    finally:
        alias.unlink(missing_ok=True)
    assert digest(project / "dev") == original_disk
    assert cache_entries(modules) == changed_entries
    print("PASS stale marker, nonprivate directory and hardlinked control rejected")
    # Explicit experiment must reject a granted outer image command,
    # even if a nested child would have no host grant. Echo is offline;
    # neither branch reaches Wasm or exercises any granted operation.
    for flags in (["--allow-git"], ["--allow-ai", "echo", "--ai-command", "explain"]):
        _, stdout, stderr = run(candidate, project, args[:4] + flags + args[4:], cache_env, 2)
        assert not stdout and b"test JIT cache experiment cannot combine with host grants" in stderr
        assert digest(project / "dev") == original_disk
    assert cache_entries(modules) == changed_entries
    print("PASS cache opt-in with Git/AI grant rejected before guest execution")
    if coverage:
        test = "host::cache::tests::image_engine_slots_respect_the_grant_before_and_after_reuse"
        _, stdout, stderr = run(unit, reference, ["--exact", test], cache_env, 0)
        assert f"test {test} ... ok".encode() in stdout and b"1 passed;" in stdout
        print("PASS both image engines with private opt-in")


if __name__ == "__main__":
    def interrupt(*_):
        raise KeyboardInterrupt
    for sig in (signal.SIGHUP, signal.SIGTERM):
        signal.signal(sig, interrupt)
    main()
