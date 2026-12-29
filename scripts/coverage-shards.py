#!/usr/bin/env python3
"""Opt-in grouped native coverage runner. Cargo still builds and selects targets."""

import concurrent.futures
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import runpy
import signal
import stat
import subprocess
import sys
import tempfile
import threading
import time

SHARDED = {"ai", "cli", "environment", "measure", "qa_regressions", "source_tools"}
EXACT = runpy.run_path(str(Path(__file__).with_name("run-environment-exact.py")))
STOP = threading.Event()
LOCK = 9
PARENT = os.getppid()


def stop(_signum, _frame):
    STOP.set()


def require(condition, message):
    if not condition:
        raise ValueError(message)


def digest(path):
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def unique_pairs(pairs):
    result = {}
    for key, value in pairs:
        require(key not in result, "duplicate JSON key")
        result[key] = value
    return result


def work_directory(root=None):
    work = Path(root or os.environ["WATT_TEST_SCRATCH"])
    require(work.is_absolute() and work.resolve() == work and work.is_dir()
            and work.stat().st_uid == os.getuid() and stat.S_IMODE(work.stat().st_mode) == 0o700,
            "expected private coverage run directory")
    lock = work / ".watt-test-lock"
    expected = lock.lstat()
    actual = os.fstat(LOCK)
    require(stat.S_ISREG(expected.st_mode) and expected.st_uid == os.getuid()
            and (expected.st_dev, expected.st_ino) == (actual.st_dev, actual.st_ino)
            and expected.st_nlink == 1 and stat.S_IMODE(expected.st_mode) == 0o600
            and (work / ".watt-test-owner").read_text() == "watt-sharded-retained-v1\n",
            "missing run lock")
    with lock.open("rb") as independent:
        try:
            fcntl.flock(independent, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            pass
        else:
            raise ValueError("run lease was not held")
    # The inherited descriptor must itself be the held description, not
    # another descriptor to the same inode while a foreign owner holds it.
    fcntl.flock(LOCK, fcntl.LOCK_EX | fcntl.LOCK_NB)
    return work


def inventory(data):
    require(hashlib.sha256(data).hexdigest() == os.environ["WATT_COVERAGE_INVENTORY_SHA256"],
            "reviewed inventory digest differs")
    value = json.loads(data, object_pairs_hook=unique_pairs)
    require(set(value) == {"tree", "targets", "total"}, "invalid inventory fields")
    tree = subprocess.check_output(["git", "rev-parse", "HEAD^{tree}"], text=True,
                                   timeout=10, pass_fds=(LOCK,)).strip()
    require(value["tree"] == tree, "reviewed inventory source tree differs")
    targets = value["targets"]
    require(isinstance(targets, dict) and SHARDED | {"watt", "guest_coverage"} <= targets.keys(),
            "missing required targets")
    for kind, names in targets.items():
        require(re.fullmatch(r"[A-Za-z0-9_]+", kind) and isinstance(names, list) and names
                and all(isinstance(n, str) and re.fullmatch(r"[A-Za-z0-9_:]+", n) for n in names)
                and names == sorted(set(names)), "invalid reviewed case names")
    require(type(value["total"]) is int and value["total"] == sum(map(len, targets.values())),
            "reviewed inventory total differs")
    return targets


def workers():
    slots = int(os.environ["WATT_COVERAGE_SHARDS"])
    reserved = len(os.sched_getaffinity(0))
    builds = int(os.environ["CARGO_BUILD_JOBS"])
    require(1 <= slots <= reserved and 1 <= builds <= reserved, "worker or build count exceeds CPU reservation")
    return slots


def bounded_finish(child):
    try:
        output, _ = child.communicate(timeout=5)
    except subprocess.TimeoutExpired:
        child.stdout.close()
        try:
            child.wait(timeout=1)
        except subprocess.TimeoutExpired:
            pass
        output = "bounded teardown incomplete; surviving lease holders retain run\n"
    return output


def watchdog(control, timeout, command):
    # This separate process survives an abrupt runner death. The control
    # pipe has no other writer; EOF instructs it to terminate its own group.
    work_directory(os.environ["WATT_COVERAGE_RUN_ROOT"])
    os.set_blocking(control, False)
    env = os.environ.copy()
    env.pop("WATT_COVERAGE_RUN_ROOT", None)
    child = subprocess.Popen(command, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                             text=True, start_new_session=True, pass_fds=(LOCK,))
    deadline = time.monotonic() + timeout
    while True:
        try:
            abandoned = os.read(control, 1) == b""
        except BlockingIOError:
            abandoned = False
        if abandoned or STOP.is_set() or time.monotonic() >= deadline:
            # No poll/wait has reaped this child, so its process ID cannot
            # have been recycled. A surviving holder of fd9 blocks cleanup.
            try:
                os.killpg(child.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            print(bounded_finish(child), end="", flush=True)
            return 124
        try:
            output, _ = child.communicate(timeout=0.25)
            print(output, end="", flush=True)
            return child.returncode if child.returncode >= 0 else 128 - child.returncode
        except subprocess.TimeoutExpired:
            continue


def run(command, env, timeout):
    read, write = os.pipe()
    # Watchdog sees the original run root, not the group's scratch variable.
    # It passes the exact requested environment to the actual test via argv
    # only for the run-root identity; other environment keys are inherited.
    watchdog_env = env | {"WATT_COVERAGE_RUN_ROOT": os.environ["WATT_TEST_SCRATCH"]}
    try:
        child = subprocess.Popen([sys.executable, __file__, "--watchdog", str(read), str(timeout),
                                  *map(str, command)], env=watchdog_env, stdout=subprocess.PIPE,
                                 stderr=subprocess.STDOUT, text=True, pass_fds=(LOCK, read))
    except BaseException:
        os.close(write)
        raise
    finally:
        os.close(read)
    deadline = time.monotonic() + timeout + 8
    try:
        while True:
            if STOP.is_set() or os.getppid() != PARENT or time.monotonic() >= deadline:
                os.close(write)
                write = -1
                return 124, bounded_finish(child)
            try:
                output, _ = child.communicate(timeout=0.25)
                return child.returncode, output
            except subprocess.TimeoutExpired:
                continue
    finally:
        if write >= 0:
            os.close(write)



def group_pass(output, names, filtered):
    # With --show-output libtest prints a terminal list of successful tests.
    # Some unit tests write directly to stdout/stderr after the start line,
    # and expected-panic tests insert " - should panic" before the ellipsis.
    # Verify both the start inventory and the authoritative terminal list,
    # not a fragile requirement that every "ok" appears on the start line.
    expected = len(names)
    started = re.findall(r"^test (\S+)(?: - should panic)? \.\.\.", output, re.MULTILINE)
    if len(started) != expected or set(started) != set(names):
        return False
    if not re.match(rf"^\s*running {expected} tests?\n", output):
        return False
    _, separator, tail = output.rpartition("\nsuccesses:\n")
    if not separator:
        return False
    successes, separator, summary = tail.partition("\ntest result: ")
    if not separator:
        return False
    if len(re.findall(r"^test result: (?:ok|FAILED)\. [0-9]+ passed;", output, re.MULTILINE)) != 1:
        return False
    lines = [line for line in successes.splitlines() if line]
    if any(not re.fullmatch(r"    [A-Za-z0-9_:]+", line) for line in lines):
        return False
    passed = [line[4:] for line in lines]
    return (len(passed) == expected and set(passed) == set(names)
            and re.fullmatch(rf"ok\. {expected} passed; 0 failed; 0 ignored; 0 measured; "
                             rf"{filtered} filtered out; finished in [0-9.]+s\n*", summary) is not None)


def write_json(path, value):
    with path.open("x") as out:
        json.dump(value, out, sort_keys=True)
        out.write("\n")


def prepare(work):
    workers()
    manifest = Path(os.environ["WATT_COVERAGE_INVENTORY"])
    require(manifest.is_absolute() and manifest.resolve() == manifest and manifest.is_file(),
            "expected operator-reviewed inventory")
    data = manifest.read_bytes()
    targets = inventory(data)
    with (work / "reviewed-inventory.json").open("xb") as out:
        out.write(data)
    print(f"Reviewed coverage inventory: {len(targets)} targets, {sum(map(len, targets.values()))} cases; "
          f"sha256={hashlib.sha256(data).hexdigest()}", flush=True)


def verify(work):
    targets = inventory((work / "reviewed-inventory.json").read_bytes())
    receipts = {p.stem.removeprefix("receipt-"): json.loads(p.read_bytes(), object_pairs_hook=unique_pairs)
                for p in work.glob("receipt-*.json")}
    require(receipts.keys() == targets.keys(), "missing or extra Cargo target receipts")
    target = Path(os.environ["CARGO_TARGET_DIR"]).resolve(strict=True)
    cli = digest(target / "debug" / "watt")
    profiles = set()
    for kind, receipt in receipts.items():
        binary = Path(receipt["binary"])
        require(binary.parent == target / "debug" / "deps" and binary.name.rsplit("-", 1)[0] == kind
                and digest(binary) == receipt["binary_sha256"] and cli == receipt["cli_sha256"]
                and receipt["names"] == targets[kind], "target identity or case inventory changed")
        for profile in receipt["profiles"]:
            require(re.fullmatch(r"group-[A-Za-z0-9_-]+\.profraw", profile) and profile not in profiles,
                    "duplicate or invalid profile ID")
            profiles.add(profile)
    require(profiles == {p.name for p in work.glob("*.profraw")}
            and all((work / p).is_file() and not (work / p).is_symlink() and (work / p).stat().st_size
                    for p in profiles), "missing, extra or empty raw profiles")
    write_json(work / "shard-receipts.json", receipts)
    print(f"Verified exact complete coverage inventory: {len(receipts)} targets, "
          f"{sum(map(len, targets.values()))} cases, {len(profiles)} profiles")


def test_target(work):
    require(len(sys.argv) == 3 and sys.argv[2] == "--show-output", "unexpected Cargo test arguments")
    slots = workers()
    require(os.environ["LLVM_PROFILE_FILE"] == str(work / "%m-%p.profraw"),
            "unexpected coverage profile destination")
    binary = Path(sys.argv[1]).resolve(strict=True)
    target = Path(os.environ["CARGO_TARGET_DIR"]).resolve(strict=True)
    require(binary.parent == target / "debug" / "deps" and binary.is_file(), "unexpected Cargo test executable")
    kind = binary.name.rsplit("-", 1)[0]
    names = inventory((work / "reviewed-inventory.json").read_bytes())[kind]
    # Exclusive claim before even listing the executable.
    with (work / f"inventory-{kind}").open("x") as claim:
        claim.write("\n".join(names) + "\n")
    identity = digest(binary)
    cli = target / "debug" / "watt"
    cli_identity = digest(cli)
    discovery = Path(tempfile.mkdtemp(prefix="discovery-", dir=work))
    env = os.environ | {"TMPDIR": str(discovery), "WATT_TEST_SCRATCH": str(discovery),
                        "LLVM_PROFILE_FILE": str(discovery / "%m-%p.profraw")}
    status, listing = run([binary, "--list", "--format", "terse"], env, 10)
    require(status == 0 and EXACT["exact_names"](listing, names), "unexpected full libtest inventory")
    count = min(slots, len(names)) if kind in SHARDED else 1
    groups = [names[i::count] for i in range(count)]
    print(f"Coverage inventory: {kind} {len(names)} tests; groups={count}; "
          f"binary_sha256={identity}; watt_sha256={cli_identity}", flush=True)

    def group(item):
        index, selected = item
        if STOP.is_set():
            return False, "cancelled before launch\n", []
        # Do not collect scratch in the runner: a surviving descendant may
        # still hold its inherited run lease. The outer trap owns cleanup.
        scratch = tempfile.mkdtemp(prefix=f"group-{kind}-{index}-", dir=work)
        prefix = f"group-{kind}-{index}"
        env = os.environ | {"TMPDIR": scratch, "WATT_TEST_SCRATCH": scratch,
                            "LLVM_PROFILE_FILE": str(work / (prefix + "-%m-%p.profraw"))}
        command = [binary, "--show-output", "--format", "pretty"]
        if kind in SHARDED:
            command += ["--exact", *selected, "--test-threads=1", "--color", "never"]
        try:
            status, output = run(command, env, 600 * len(selected))
        except OSError as error:
            STOP.set()
            return False, f"Could not start test group: {error}\n", []
        profiles = sorted(work.glob(prefix + "-*.profraw"))
        valid = (status == 0 and group_pass(output, selected, len(names) - len(selected))
                 and profiles and all(p.is_file() and not p.is_symlink() and p.stat().st_size for p in profiles))
        if not valid:
            STOP.set()
        return bool(valid), output, [p.name for p in profiles]

    with concurrent.futures.ThreadPoolExecutor(max_workers=count) as pool:
        results = list(pool.map(group, enumerate(groups)))
    for index, (passed, output, profiles) in enumerate(results):
        print(f"Coverage group: {kind}/{index} {'PASS' if passed else 'FAIL'}; cases={','.join(groups[index])}")
        print(output, end="")
        print("Coverage profile IDs:", ",".join(profiles))
    require(not STOP.is_set() and all(passed for passed, _, _ in results), "incomplete sharded test run")
    require(digest(binary) == identity and digest(cli) == cli_identity, "coverage executable changed")
    write_json(work / f"receipt-{kind}.json", {"binary": str(binary), "binary_sha256": identity,
               "cli_sha256": cli_identity, "names": names, "profiles": [p for _, _, ps in results for p in ps]})
    if kind == "watt":
        with (work / "unit-object").open("x") as marker:
            marker.write(str(binary) + "\n")


def main():
    if len(sys.argv) >= 5 and sys.argv[1] == "--watchdog":
        return watchdog(int(sys.argv[2]), int(sys.argv[3]), sys.argv[4:])
    work = work_directory()
    if sys.argv[1:] == ["--prepare"]:
        prepare(work)
    elif sys.argv[1:] == ["--verify"]:
        verify(work)
    else:
        test_target(work)
    return 0


if __name__ == "__main__":
    for signum in (signal.SIGTERM, signal.SIGHUP, signal.SIGINT):
        signal.signal(signum, stop)
    try:
        sys.exit(main())
    except (OSError, ValueError, KeyError) as error:
        print(f"Coverage sharding refused: {error}", file=sys.stderr)
        sys.exit(2)
