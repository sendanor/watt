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
import tomllib

SHARDED = {"ai", "cli", "environment", "measure", "qa_regressions", "source_tools"}
EXACT = runpy.run_path(str(Path(__file__).with_name("run-environment-exact.py")))
OWNER = runpy.run_path(str(Path(__file__).with_name("coverage-owner.py")))
DISPATCH = runpy.run_path(str(Path(__file__).with_name("coverage-dispatch.py")))
GROUPS = runpy.run_path(str(Path(__file__).with_name("coverage-groups.py")))
STOP = threading.Event()
PROGRESS = threading.Lock()
LOCK = 9
PARENT = os.getppid()


def phase(name):
    if os.environ.get("WATT_COVERAGE_SHARDS"):
        print("Coverage phase:", name, time.monotonic_ns(), file=sys.stderr, flush=True)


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


def watchdog(control, producer, timeout, command, *, proof=False):
    # This separate process survives an abrupt runner death. The control
    # pipe has no other writer; EOF instructs it to terminate its own group.
    work_directory(os.environ["WATT_COVERAGE_RUN_ROOT"])
    os.set_blocking(control, False)
    env = os.environ.copy()
    env.pop("WATT_COVERAGE_RUN_ROOT", None)
    if proof:
        GROUPS["subreaper"]()
    child = subprocess.Popen(command, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                             text=True, start_new_session=True, pass_fds=(LOCK,))
    # The test cannot inherit this descriptor. Only the watchdog that
    # created the actual libtest leader can report its PID.
    try:
        os.write(producer, f"{child.pid}\n".encode("ascii"))
    except BrokenPipeError:
        STOP.set()
    finally:
        if not proof:
            os.close(producer)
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
            if proof:
                GROUPS["drain"]()
            return 124
        try:
            output, _ = child.communicate(timeout=0.25)
            print(output, end="", flush=True)
            code = child.returncode if child.returncode >= 0 else 128 - child.returncode
            if proof:
                # communicate consumed EOF and waited for the exact leader.
                # A child which closed both output and fd9 still belongs to
                # this watchdog until the subreaper observes ECHILD.
                terminal = dict(pid=child.pid, watchdog=os.getpid(), status=code,
                                adopted=GROUPS["drain"](), reaped=True, eof=True)
                os.write(producer, json.dumps(terminal).encode())
                os.close(producer)
            return code
        except subprocess.TimeoutExpired:
            continue


def run(command, env, timeout, *, proof=None):
    read, write = os.pipe()
    producer_read, producer_write = os.pipe()
    # Watchdog sees the original run root, not the group's scratch variable.
    # It passes the exact requested environment to the actual test via argv
    # only for the run-root identity; other environment keys are inherited.
    watchdog_env = env | {"WATT_COVERAGE_RUN_ROOT": os.environ["WATT_TEST_SCRATCH"]}
    try:
        child = subprocess.Popen([sys.executable, __file__, "--watch-group" if proof is not None else "--watchdog",
                                  str(read), str(producer_write),
                                  str(timeout), *map(str, command)], env=watchdog_env, stdout=subprocess.PIPE,
                                 stderr=subprocess.STDOUT, text=True, pass_fds=(LOCK, read, producer_write))
    except BaseException:
        os.close(write)
        os.close(producer_read)
        raise
    finally:
        os.close(read)
        os.close(producer_write)
    deadline = time.monotonic() + timeout + 8
    try:
        while True:
            if STOP.is_set() or os.getppid() != PARENT or time.monotonic() >= deadline:
                os.close(write)
                write = -1
                return 124, bounded_finish(child), None
            try:
                output, _ = child.communicate(timeout=0.25)
                pid, separator, terminal = os.read(producer_read, 1024).partition(b"\n")
                if child.returncode == 124 and not terminal:
                    return 124, output, None
                require(separator and re.fullmatch(rb"[1-9][0-9]*", pid), "missing watchdog producer PID")
                if proof is not None:
                    proof.update(json.loads(terminal, object_pairs_hook=unique_pairs))
                    GROUPS["writer"](proof, int(pid), child.returncode, child.pid)
                else:
                    require(not terminal, "unexpected watchdog data")
                return child.returncode, output, int(pid)
            except subprocess.TimeoutExpired:
                continue
    finally:
        if write >= 0:
            os.close(write)
        os.close(producer_read)




RAW_MAGIC = bytes.fromhex("8172666f72706cff")  # LLVM 64-bit little-endian raw format


def profile_record(path, prefix=""):
    pattern = (re.escape(prefix) + "-" if prefix else "") + r"([0-9]+_[0-9]+)-([1-9][0-9]*)\.profraw"
    match = re.fullmatch(pattern, path.name)
    require(match is not None, "invalid raw profile producer name")
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(fd, "rb") as raw:
        before = os.fstat(raw.fileno())
        require(stat.S_ISREG(before.st_mode) and before.st_uid == os.getuid() and before.st_nlink == 1
                and before.st_size >= 64 and raw.read(8) == RAW_MAGIC, "invalid raw profile header or owner")
        raw.seek(0)
        sha = hashlib.file_digest(raw, "sha256").hexdigest()
        after = os.fstat(raw.fileno())
        listed = path.lstat()
        identity = lambda st: (st.st_dev, st.st_ino, st.st_size, st.st_mtime_ns, st.st_ctime_ns)
        require(identity(before) == identity(after) == identity(listed), "raw profile changed during verification")
    return {"id": path.name, "module": match[1], "pid": int(match[2]), "bytes": before.st_size, "sha256": sha}


def profile_schema(path):
    # Comparing the counter layout (not dynamic counter values or raw
    # byte size) handles valid variable-sized profiles without accepting
    # a different module just because its file was renamed. llvm-profdata
    # also decodes the complete raw profile, rejecting malformed leaders.
    decoded = subprocess.run(["llvm-profdata", "show", "--all-functions", "--binary-ids", str(path)],
                             capture_output=True, text=True, timeout=15, pass_fds=(LOCK,))
    require(decoded.returncode == 0 and not decoded.stderr.strip(), "LLVM rejected raw leader profile")
    functions = re.findall(r"^  (.+):\n    Hash: (0x[0-9A-Fa-f]+)\n    Counters: ([0-9]+)$", decoded.stdout, re.MULTILINE)
    total = re.search(r"^Total functions: ([0-9]+)$", decoded.stdout, re.MULTILINE)
    require(total is not None and functions and len(functions) == int(total[1]), "incomplete LLVM profile schema")
    ids = re.findall(r"^[0-9a-fA-F]{16,}$", decoded.stdout, re.MULTILINE)
    schema = json.dumps({"functions": sorted(functions), "binary_ids": sorted(ids)}, separators=(",", ":"))
    return hashlib.sha256(schema.encode()).hexdigest()


def leader_record(records, pid, module=None):
    leaders = [r for r in records if r["pid"] == pid]
    require(len(leaders) == 1 and (module is None or leaders[0]["module"] == module),
            "missing or wrong real libtest leader profile")
    return leaders[0]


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


def preflight_cargo(*, callback=False):
    # Cargo chooses target and runner before calling us. Check every
    # candidate, including the legacy file when both spellings exist.
    # An include could introduce an unseen runner outside this search.
    cwd = Path.cwd()
    home = Path(os.environ.get("CARGO_HOME") or Path.home() / ".cargo")
    marker_here = False
    for folder in dict.fromkeys([*(base / ".cargo" for base in (cwd, *cwd.parents)), home]):
        for name in ("config", "config.toml"):
            path = folder / name
            try:
                path.lstat()
            except FileNotFoundError:
                continue
            require(path.is_file(), f"invalid Cargo config: {path}")
            with path.open("rb") as stream:
                config = tomllib.load(stream)
            # Cargo applies [env] to callbacks and can force a different
            # cache, thread count or loader even with a clean parent.
            injected = config.get("env", {})
            protected = {"HOME", "PATH", "LD_LIBRARY_PATH", "OUT_DIR", "LLVM_PROFILE_FILE",
                         "CARGO_HOME", "CARGO_MANIFEST_DIR", "CARGO_TARGET_DIR",
                         "RUST_TEST_THREADS", "RAYON_NUM_THREADS", "RUSTFLAGS",
                         "RUSTC", "RUSTC_WRAPPER", "RUSTC_WORKSPACE_WRAPPER"}
            require(isinstance(injected, dict), f"invalid Cargo environment: {path}")
            for key, value in injected.items():
                # This tracked Cargo setting invalidates shared-target
                # builds when a different checkout supplies the sources.
                if (key == "WATT_NATIVE_WORKTREE" and folder != home
                        and (folder == cwd / ".cargo" or marker_here)
                        and value == {"value": ".", "relative": True, "force": True}):
                    marker_here = True
                    continue
                require(key not in protected and not key.startswith(("WATT_", "CARGO_TARGET_", "CARGO_BUILD_")),
                        f"unapproved Cargo environment: {path}")
            build, targets = config.get("build", {}), config.get("target", {})
            require("include" not in config and isinstance(build, dict) and "target" not in build
                    and isinstance(targets, dict) and all(isinstance(item, dict) and "runner" not in item
                                                        for item in targets.values()),
                    f"unapproved Cargo target, runner or include: {path}")
    require("CARGO_BUILD_TARGET" not in os.environ, "unapproved Cargo build target")
    runners = {name: value for name, value in os.environ.items()
               if name.startswith("CARGO_TARGET_") and name.endswith("_RUNNER")}
    approved = {host_runner_key(): str(Path(__file__).resolve()) + " --register"} if callback else {}
    require(runners == approved, "missing or unapproved Cargo target runner")


def host_runner_key():
    info = subprocess.check_output(["rustc", "-vV"], text=True, timeout=10)
    hosts = re.findall(r"^host: ([a-zA-Z0-9_-]+)$", info, re.MULTILINE)
    require(len(hosts) == 1, "expected one native Rust host")
    return "CARGO_TARGET_" + hosts[0].upper().replace("-", "_") + "_RUNNER"


def execution_env(work, parent):
    # The per-run wrapper authenticates exactly one outer Cargo CLI link.
    # A test may build its own workspace (including rustc target probes).
    # Instrument those crates normally under the group's existing profile.
    env = dict(parent)
    if GROUPS["enabled"]():
        env.pop("_", None)
    if "WATT_COVERAGE_RUST_LEAF" in env or (work / "broker-plan.json").exists():
        require(env.get("RUSTC_WORKSPACE_WRAPPER") == str(work / "ordinary-rustc")
                and env.get("WATT_COVERAGE_WRAPPER") == "1"
                and env.get("WATT_COVERAGE_RUST_LEAF") == str(work),
                "unexpected ordinary execution wrapper")
        env["RUSTC_WORKSPACE_WRAPPER"] = str(Path(__file__).resolve().with_name("coverage.sh"))
    return env


def runtime_sha256(env):
    # Null and an explicitly empty path are different. Do not retain local
    # search paths in a receipt, only their ordered digest.
    runtime = [os.getcwd(), env.get("PATH"), env.get("LD_LIBRARY_PATH"),
               env.get("CARGO_MANIFEST_DIR"), env.get("OUT_DIR")]
    return hashlib.sha256(json.dumps(runtime).encode()).hexdigest()


def collect_owner(work, command, identity, module, schema, tracer):
    # The tracer has followed all descendants to exit. Require evidence
    # for the exact libtest process and both waited-for children before
    # adding owner read to either inode. The real leader keeps its PID.
    require(type(tracer) is int and tracer > 0 and not STOP.is_set()
            and os.getppid() == PARENT, "no completed restrictive group")
    leader, expected, trace_sha = OWNER["proof"](work, command, module)
    require(tracer not in {leader, *expected} and digest(command[0]) == identity,
            "restrictive group producer changed")
    prefix = OWNER["PREFIX"]
    path = work / f"{prefix}-{module}-{leader}.profraw"
    record = profile_record(path, prefix)
    require(profile_schema(path) == schema and profile_record(path, prefix) == record,
            "wrong unit leader before profile collection")
    require(work_directory() == work and not STOP.is_set() and os.getppid() == PARENT,
            "lost coverage run before restrictive collection")
    items = OWNER["normalize"](work, prefix, module, expected, record["bytes"])
    audit = {"tracer_pid": tracer, "trace_sha256": trace_sha, "profiles": items}
    # Preserve the permission transition even if a later group fails.
    write_json(work / "owner-collection.json", audit)
    for row in items:
        require(profile_schema(work / row["id"]) == schema, "wrong restrictive child counter schema")
    return leader, audit


def verify_owner(work, binary, group, leader):
    audit = group["owner"]
    require(json.loads(OWNER["trace_bytes"](work / "owner-collection.json"),
                       object_pairs_hook=unique_pairs) == audit, "owner collection record changed")
    pid, expected, trace_sha = OWNER["proof"](work, [binary, "--show-output", "--format", "pretty"],
                                              leader["module"])
    require(pid == leader["pid"] and trace_sha == audit["trace_sha256"]
            and type(audit["tracer_pid"]) is int and audit["tracer_pid"] > 0
            and audit["tracer_pid"] not in {pid, *expected}
            and expected == {row["pid"]: row["case"] for row in audit["profiles"]}
            and all(row["module"] == leader["module"] and row["bytes"] == leader["bytes"]
                    for row in audit["profiles"]), "restrictive producer changed")
    OWNER["verify"](work, audit["profiles"], group["profiles"])


def verify_runtimes(work, receipts, slots):
    registrations = {p.stem.removeprefix("registered-"): p for p in work.glob("registered-*.json")}
    require(registrations.keys() == receipts.keys(), "missing or extra Cargo registrations")
    runtime = receipts["watt"]["runtime_sha256"]
    require(isinstance(runtime, str) and re.fullmatch(r"[a-f0-9]{64}", runtime), "invalid Cargo runtime")
    for kind, receipt in receipts.items():
        path = registrations[kind]
        require(path.is_file() and not path.is_symlink(), "invalid Cargo registration")
        registered = json.loads(path.read_bytes(), object_pairs_hook=unique_pairs)
        require(registered == {"binary": receipt["binary"], "binary_sha256": receipt["binary_sha256"],
                               "context": {"cli_sha256": receipt["cli_sha256"], "slots": slots,
                                           "runtime_sha256": runtime}}
                and receipt["runtime_sha256"] == runtime
                and all(group["runtime_sha256"] == runtime for group in receipt["groups"]),
                "Cargo registration or dispatch runtime changed")


def prepare(work):
    preflight_cargo()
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
    verify_runtimes(work, receipts, workers())
    target = Path(os.environ["CARGO_TARGET_DIR"]).resolve(strict=True)
    cli = digest(target / "debug" / "watt")
    profiles = set()
    for kind, receipt in receipts.items():
        binary = Path(receipt["binary"])
        require(binary.parent == target / "debug" / "deps" and binary.name.rsplit("-", 1)[0] == kind
                and digest(binary) == receipt["binary_sha256"] and cli == receipt["cli_sha256"]
                and receipt["names"] == targets[kind], "target identity or case inventory changed")
        discovery = receipt["discovery"]
        require(re.fullmatch(r"discovery-[A-Za-z0-9_]+", discovery["directory"]), "invalid discovery directory")
        d = work / discovery["directory"]
        require(d.is_dir() and not d.is_symlink(), "invalid discovery directory")
        reference = discovery["profile"]
        require(Path(reference["id"]).name == reference["id"] and
                profile_record(d / reference["id"]) == reference, "discovery profile identity changed")
        schema = profile_schema(d / reference["id"])
        require(schema == discovery["schema_sha256"] and profile_record(d / reference["id"]) == reference,
                "discovery module schema changed")
        groups = receipt["groups"]
        count = min(workers(), len(targets[kind])) if kind in SHARDED else 1
        require(len(groups) == count, "missing or extra coverage groups")
        actual_ids = []
        for index, group in enumerate(groups):
            require(group["index"] == index and group["names"] == targets[kind][index::count],
                    "group case partition changed")
            prefix = f"group-{kind}-{index}"
            records = group["profiles"]
            leader = leader_record(records, group["leader_pid"], reference["module"])
            require(leader["id"] == group["leader_profile"], "leader profile identity changed")
            if OWNER["needed"](kind, group["names"]):
                verify_owner(work, binary, group, leader)
            for record in records:
                profile = record["id"]
                require(Path(profile).name == profile and profile not in profiles
                        and profile_record(work / profile, prefix) == record,
                        "duplicate or changed raw profile")
                profiles.add(profile)
                actual_ids.append(profile)
            require(profile_schema(work / leader["id"]) == schema
                    and profile_record(work / leader["id"], prefix) == leader,
                    "final leader module schema changed")
        require(actual_ids == receipt["profiles"], "flat profile inventory differs from groups")
    require(profiles == {p.name for p in work.glob("*.profraw")}
            and all((work / p).is_file() and not (work / p).is_symlink() and (work / p).stat().st_size
                    for p in profiles), "missing, extra or empty raw profiles")
    build = work / "build-profiles"
    require(build.is_dir() and not build.is_symlink(), "missing isolated build profile directory")
    build_records = [profile_record(p) for p in sorted(build.glob("*.profraw"))]
    write_json(work / "build-profile-receipts.json", build_records)
    print(f"Excluded Cargo build profiles: {len(build_records)}")
    if GROUPS["enabled"]() or (work / "group-base.json").exists():
        GROUPS["verify_complete"](work, receipts, globals())
    write_json(work / "shard-receipts.json", receipts)
    print(f"Verified exact complete coverage inventory: {len(receipts)} targets, "
          f"{sum(map(len, targets.values()))} cases, {len(profiles)} profiles")


def register_target(work, kind, targets, registration):
    # Stage both markers privately. Link complete files exclusively and
    # roll back only our own links if this callback is interrupted.
    require(not STOP.is_set() and os.getppid() == PARENT, "cancelled before Cargo registration")
    with tempfile.TemporaryDirectory(dir=work) as temporary:
        claim = Path(temporary) / f"inventory-{kind}"
        claim.write_text("\n".join(targets[kind]) + "\n")
        markers = [claim]
        if registration is not None:
            record = Path(temporary) / f"registered-{kind}.json"
            write_json(record, registration)
            markers.append(record)
        linked = []
        try:
            for marker in markers:
                require(not STOP.is_set() and os.getppid() == PARENT, "cancelled during Cargo registration")
                os.link(marker, work / marker.name)
                linked.append(marker)
            paths = {p.stem.removeprefix("registered-"): p for p in work.glob("registered-*.json")}
            require(paths.keys() <= targets.keys(), "unexpected Cargo registration")
            if registration is not None and paths.keys() != targets.keys():
                print(f"Registered coverage target: {kind}", flush=True)
            require(not STOP.is_set() and os.getppid() == PARENT, "cancelled during Cargo registration")
            if registration is not None:
                for path in paths.values():
                    require(path.is_file() and not path.is_symlink()
                            and json.loads(path.read_bytes(), object_pairs_hook=unique_pairs)["context"]
                            == registration["context"], "Cargo registration or runtime changed")
            return paths
        except BaseException:
            for marker in reversed(linked):
                published = work / marker.name
                if os.path.samestat(marker.stat(), published.lstat()):
                    published.unlink()
            raise


def test_target(work):
    phase("register")
    collect = sys.argv[1:2] == ["--register"]
    preflight_cargo(callback=collect)
    args = sys.argv[2:] if collect else sys.argv[1:]
    require(len(args) == 2 and args[1] == "--show-output", "unexpected Cargo test arguments")
    slots = workers()
    require(os.environ["LLVM_PROFILE_FILE"] == str(work / "build-profiles" / "%m-%p.profraw"),
            "unexpected Cargo build profile destination")
    binary = Path(args[0]).resolve(strict=True)
    target = Path(os.environ["CARGO_TARGET_DIR"]).resolve(strict=True)
    require(binary.parent == target / "debug" / "deps" and binary.is_file(), "unexpected Cargo test executable")
    kind = binary.name.rsplit("-", 1)[0]
    targets = inventory((work / "reviewed-inventory.json").read_bytes())
    require(kind in targets, "unexpected Cargo target")
    cli = target / "debug" / "watt"
    cli_identity = digest(cli)
    # Cargo calls its runner serially. Pin each selected object, then run
    # every group from the last callback, while Cargo still owns this run.
    # All targets belong to one package with the same test runtime paths.
    context = {"cli_sha256": cli_identity, "slots": slots,
               "runtime_sha256": runtime_sha256(os.environ)}
    registration = {"binary": str(binary), "binary_sha256": digest(binary), "context": context}
    paths = register_target(work, kind, targets, registration)
    if collect:
        if paths.keys() != targets.keys():
            require(not STOP.is_set() and os.getppid() == PARENT, "cancelled during Cargo registration")
            return
        selected = {k: json.loads(p.read_bytes(), object_pairs_hook=unique_pairs) for k, p in paths.items()}
    else:
        selected = {kind: registration}
    if "WATT_COVERAGE_RUST_LEAF" in os.environ or (work / "broker-plan.json").exists():
        # Reject a Cargo cache hit without this run's exact wrapper link.
        runpy.run_path(str(Path(__file__).with_name("coverage-ordinary.py")))["verify"](work, cli_identity)
    for name, item in selected.items():
        path = Path(item["binary"])
        require(path.resolve(strict=True) == path and path.parent == target / "debug" / "deps"
                and path.name.rsplit("-", 1)[0] == name and item["context"] == context,
                "Cargo registration or runtime changed")

    def discover(name):
        try:
            require(not STOP.is_set() and os.getppid() == PARENT, "cancelled before discovery")
            item = selected[name]
            path = Path(item["binary"])
            require(digest(path) == item["binary_sha256"], "registered coverage executable changed")
            return list_target(work, path, name, targets[name], slots, item["binary_sha256"],
                               cli_identity, context["runtime_sha256"])
        except BaseException:
            STOP.set()
            raise

    with concurrent.futures.ThreadPoolExecutor(max_workers=slots) as pool:
        kinds = sorted(selected)
        phase("ordinary-discover")
        plans = dict(zip(kinds, pool.map(discover, kinds)))
        preflight_cargo(callback=collect)
        checkpoint = None
        if GROUPS["enabled"]():
            require(collect, "group seals require complete Cargo registration")
            checkpoint = GROUPS["begin"](work, plans, cli, globals())
        phase("ordinary-dispatch")
        dispatch(pool, work, plans, cli, cli_identity, slots, checkpoint)
        phase("ordinary-dispatched")


def list_target(work, binary, kind, names, slots, identity, cli_identity, runtime):
    discovery = Path(tempfile.mkdtemp(prefix="discovery-", dir=work))
    env = execution_env(work, os.environ) | {"TMPDIR": str(discovery), "WATT_TEST_SCRATCH": str(discovery),
                        "LLVM_PROFILE_FILE": str(discovery / "%m-%p.profraw")}
    require(runtime_sha256(env) == runtime, "Cargo discovery runtime changed")
    proof = {} if GROUPS["enabled"]() else None
    status, listing, discovery_pid = run([binary, "--list", "--format", "terse"], env, 10, proof=proof)
    require(status == 0 and EXACT["exact_names"](listing, names), "unexpected full libtest inventory")
    discoveries = [profile_record(p) for p in sorted(discovery.glob("*.profraw"))]
    require(len(discoveries) == 1, "unexpected discovery profile inventory")
    discovery_record = leader_record(discoveries, discovery_pid)
    schema = profile_schema(discovery / discovery_record["id"])
    require(profile_record(discovery / discovery_record["id"]) == discovery_record,
            "discovery profile changed during decoding")
    receipt = {"binary": str(binary), "binary_sha256": identity, "cli_sha256": cli_identity, "names": names,
               "runtime_sha256": runtime,
               "discovery": {"directory": discovery.name, "profile": discovery_record, "schema_sha256": schema}}
    if proof is not None:
        receipt["discovery"].update(writer=proof, listing=listing,
                                    raw_pins=GROUPS["raw_pins"](discovery, [discovery_record]))
    return group_plan(work, kind, receipt, slots, os.environ)


def group_plan(work, kind, receipt, slots, parent):
    binary = Path(receipt["binary"])
    identity = receipt["binary_sha256"]
    runtime = receipt["runtime_sha256"]
    cli_identity = receipt["cli_sha256"]
    names = receipt["names"]
    discovery_record = receipt["discovery"]["profile"]
    schema = receipt["discovery"]["schema_sha256"]
    count = min(slots, len(names)) if kind in SHARDED else 1
    groups = [names[i::count] for i in range(count)]
    print(f"Coverage inventory: {kind} {len(names)} tests; groups={count}; "
          f"binary_sha256={identity}; watt_sha256={cli_identity}", flush=True)

    def group(item):
        index, selected = item
        if STOP.is_set() or os.getppid() != PARENT:
            STOP.set()
            return False, "cancelled before launch\n", None
        # Do not collect scratch in the runner: a surviving descendant may
        # still hold its inherited run lease. The outer trap owns cleanup.
        scratch = tempfile.mkdtemp(prefix=f"group-{kind}-{index}-", dir=work)
        prefix = f"group-{kind}-{index}"
        env = execution_env(work, parent) | {"TMPDIR": scratch, "WATT_TEST_SCRATCH": scratch,
                            "LLVM_PROFILE_FILE": str(work / (prefix + "-%m-%p.profraw"))}
        command = [binary, "--show-output", "--format", "pretty"]
        if kind in SHARDED:
            command += ["--exact", *selected, "--test-threads=1", "--color", "never"]
        try:
            require(runtime_sha256(env) == runtime, "Cargo dispatch runtime changed")
            start = time.monotonic_ns()
            traced = OWNER["needed"](kind, selected)
            actual = OWNER["trace"](work, command) if traced else command
            proof = {} if GROUPS["enabled"]() else None
            if proof is not None and kind != "watt":
                trace_folder, actual = GROUPS["trace"](work, (kind, index), command)
            status, output, pid = run(actual, env, 600 * len(selected), proof=proof)
            end = time.monotonic_ns()
        except (OSError, ValueError) as error:
            STOP.set()
            return False, f"Could not start test group: {error}\n", None
        try:
            if proof is not None and status != 0 and proof:
                # A completed failing libtest may be retried only after an
                # independent review. Cancellation or missing proof is fatal.
                return False, output, {"writer": proof}
            require(status == 0 and group_pass(output, selected, len(names) - len(selected)),
                    "incomplete exact group verdict")
            audit = {"writer": proof} if proof is not None else {}
            if traced:
                pid, audit["owner"] = collect_owner(work, command, identity, discovery_record["module"],
                                                    schema, pid)
            records = [profile_record(p, prefix) for p in sorted(work.glob(prefix + "-*.profraw"))]
            if traced:
                OWNER["verify"](work, audit["owner"]["profiles"], records)
            elif proof is not None and kind != "watt":
                pid, audit["lineage"] = GROUPS["lineage"](trace_folder, command, pid, records,
                                                        OWNER["trace_bytes"])
            leader = leader_record(records, pid, discovery_record["module"])
            require(profile_schema(work / leader["id"]) == schema, "leader module schema differs from discovery")
            require(profile_record(work / leader["id"], prefix) == leader, "leader changed during decoding")
            if proof is not None:
                audit["raw_pins"] = GROUPS["raw_pins"](work, records)
            require(not STOP.is_set() and os.getppid() == PARENT, "cancelled during group checks")
            # One complete line per checked group while peers are running.
            # Only the later inventory verification can accept the run.
            with PROGRESS:
                print(f"Coverage dispatch: {kind}/{index} start_ns={start} finish_ns={end} "
                      f"leader={pid} status={status} verified_ns={time.monotonic_ns()} runtime_sha256={runtime} "
                      f"count={len(selected)} cases={','.join(selected)}", flush=True)
            return True, output, {**audit, "index": index, "names": selected, "leader_pid": pid,
                                  "leader_profile": leader["id"], "profiles": records, "runtime_sha256": runtime}
        except (OSError, ValueError, subprocess.TimeoutExpired) as error:
            STOP.set()
            with PROGRESS:
                print(f"Coverage rejection: {kind}/{index} leader={pid} status={status} reason={error}", flush=True)
            return False, output + f"Coverage profile rejected: {error}\n", None

    return groups, group, receipt


# Eight-slot ordinary groups at 21ddb0b0, rounded milliseconds from
# launch to profile verification. These weights only order admitted jobs
# with the same partition. They never determine membership or deadlines.
GROUP_MS = {
    "agent": [1184],
    "ai": [26893, 37801, 26056, 31260, 63280, 42308, 14903, 30580],
    "branch_hints": [9351],
    "build_cache": [271525],
    "cli": [103952, 99856, 129337, 70553, 91258, 100436, 111083, 52377],
    "contracts": [10556],
    "custom_sections": [863],
    "disk": [43043],
    "environment": [482239, 558722, 414742, 336459, 466466, 529336, 401792, 463094],
    "exceptions": [1384],
    "gc_reference": [438],
    "git": [20016],
    "git_changes": [7111],
    "guest_coverage": [35575],
    "lint_stdin": [135620],
    "measure": [8950, 3421, 9459, 26630, 4446, 2622, 8292, 2852],
    "measurement_abi": [183],
    "memory_accounting": [291],
    "multi_memory": [3098],
    "proof": [3380],
    "qa_regressions": [22737, 2185, 1897, 1989, 13642, 2326, 5843, 3352],
    "references": [5596],
    "simd_endian_hints": [11030],
    "source_test_artifacts": [53758],
    "source_tools": [19651, 30053, 39710, 23608, 51962, 12355, 25532, 10181],
    "test_cache": [1414],
    "typed_references": [9931],
    "ux": [72009],
    "watt": [193203],
    "workspace": [464],
}
ENVIRONMENT_PARTITION = "8ffcd95fa5f94e829f90676df31e358f8d82d0dc878c89ca353438a906437ff0"


def dispatch_order(plans, slots):
    jobs = [(kind, index) for kind, (groups, _, _) in plans.items() for index in range(len(groups))]
    if (slots == 8 and plans.keys() == GROUP_MS.keys()
            and all(len(plans[k][0]) == len(times) for k, times in GROUP_MS.items())
            and hashlib.sha256(json.dumps(plans["environment"][0]).encode()).hexdigest() == ENVIRONMENT_PARTITION):
        # Get an early result alongside seven expensive groups. Offer the
        # unit suite and first CLI group before the last environment group.
        longest = sorted(jobs, key=lambda job: -GROUP_MS[job[0]][job[1]])
        if GROUPS["enabled"]():
            # The exclusive unit suite has its own barrier. In this mode
            # delaying the eighth long group left a 333 s queue on the
            # reference run. Fill the parallel slots longest-first.
            return longest
        env = [job for job in longest if job[0] == "environment"]
        first = [("measurement_abi", 0), *env[:-1], ("watt", 0), ("cli", 0), env[-1]]
        return first + [job for job in longest if job not in first]

    # Leave space for the unsplit unit suite alongside the first
    # environment groups. Offer the first CLI group on the next free
    # slot. These are queue priorities, never barriers between targets.
    def priority(job):
        kind, index = job
        if kind == "watt" or (kind == "environment" and index < max(1, len(plans[kind][0]) - 1)):
            return 0, index, kind
        if kind == "cli" and index == 0:
            return 1, index, kind
        if kind in ("environment", "guest_coverage"):
            return 2, index, kind
        return 3, index, kind

    return sorted(jobs, key=priority)


def dispatch(pool, work, plans, cli, cli_identity, slots, checkpoint=None):
    def execute(job):
        kind, index = job
        groups, group, _ = plans[kind]
        try:
            return group((index, groups[index]))
        except BaseException:
            STOP.set()
            raise

    jobs = dispatch_order(plans, slots)
    if checkpoint is None:
        require(not GROUPS["enabled"](), "group checkpoint missing")
        results = dict(zip(jobs, pool.map(execute, jobs)))
    else:
        results = DISPATCH["dispatch"](pool, jobs, execute, checkpoint.completed, checkpoint.save)
        checkpoint.finish(results)
    for kind, (groups, _, _) in plans.items():
        for index, names in enumerate(groups):
            passed, output, record = results[kind, index]
            print(f"Coverage group: {kind}/{index} {'PASS' if passed else 'FAIL'}; cases={','.join(names)}")
            print(output, end="")
            if passed and record:
                print("Coverage leader PID:", record["leader_pid"], "profile:", record["leader_profile"])
                print("Coverage profile IDs:", ",".join(p["id"] for p in record["profiles"]))
    require(not STOP.is_set() and all(passed for passed, _, _ in results.values()), "incomplete sharded test run")
    require(digest(cli) == cli_identity, "coverage CLI changed")
    for _, _, receipt in plans.values():
        require(digest(Path(receipt["binary"])) == receipt["binary_sha256"], "coverage executable changed")
    for kind, (groups, _, receipt) in plans.items():
        require(not STOP.is_set() and os.getppid() == PARENT, "cancelled before target receipt")
        records = [results[kind, index][2] for index in range(len(groups))]
        receipt["groups"] = records
        receipt["profiles"] = [p["id"] for group in records for p in group["profiles"]]
        write_json(work / f"receipt-{kind}.json", receipt)
        if kind == "watt":
            with (work / "unit-object").open("x") as marker:
                marker.write(receipt["binary"] + "\n")


def main():
    if sys.argv[1:] == ["--preflight-cargo"]:
        preflight_cargo()
        return 0
    if len(sys.argv) >= 6 and sys.argv[1] in ("--watchdog", "--watch-group"):
        return watchdog(int(sys.argv[2]), int(sys.argv[3]), int(sys.argv[4]), sys.argv[5:],
                        proof=sys.argv[1] == "--watch-group")
    if len(sys.argv) == 3 and sys.argv[1] == "--verify-excluded":
        evidence = Path(sys.argv[2])
        require(evidence.is_absolute() and evidence.resolve() == evidence and evidence.is_dir(),
                "invalid excluded build evidence path")
        build = evidence / "build-profiles"
        require(build.is_dir() and not build.is_symlink(), "invalid copied build profile directory")
        actual = [profile_record(p) for p in sorted(build.glob("*.profraw"))]
        expected = json.loads((evidence / "build-profile-receipts.json").read_bytes(), object_pairs_hook=unique_pairs)
        require(actual == expected, "copied build profile identity changed")
        return 0
    work = work_directory()
    if sys.argv[1:] in (["--group-base"], ["--group-review"]) or (
            len(sys.argv) == 3 and sys.argv[1] == "--group-resume"):
        GROUPS["control"](work, sys.argv[1:], globals())
    elif sys.argv[1:] == ["--prepare"]:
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
    except (OSError, ValueError, KeyError, subprocess.TimeoutExpired) as error:
        print(f"Coverage sharding refused: {error}", file=sys.stderr)
        sys.exit(2)
