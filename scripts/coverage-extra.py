#!/usr/bin/env python3
"""Isolated optional native coverage runner. Ordinary/JIT runner receipts
are separate prerequisites. No test result or profile is reused across modes.
"""
import argparse
import hashlib
import importlib.util
import json
import mmap
import os
from pathlib import Path
import re
import runpy
import shutil
import signal
import subprocess
import sys
import time

HERE = Path(__file__).resolve().parent
SHARDS = runpy.run_path(str(HERE / "coverage-shards.py"))
spec = importlib.util.spec_from_file_location("profile_regions", HERE / "coverage-profile-regions.py")
REGIONS = importlib.util.module_from_spec(spec)
spec.loader.exec_module(REGIONS)
require = REGIONS.require
digest = REGIONS.digest
LOCK = 9

# The Linux coverage and offline distribution gates require the same
# unfiltered integration targets. Keep the platform policy in one place.
SEED = runpy.run_path(str(HERE / "seed-package.py"))
CASES = {
    "operator": {
        "integration": {name.decode("ascii") for name in SEED["OPERATOR_TESTS"] | SEED["LINUX_OPERATOR_TESTS"]},
        "unit": {
            "native_operator::tests::profile_input_rejects_fifo_and_replaced_path_without_reading_replacement",
            "native_operator::tests::feature_on_ordinary_identity_cannot_construct_operator_authority",
            "native_operator::tests::gc_grant_uses_fresh_raw_instances_and_preserves_cast_traps",
            "native_operator::tests::gc_grant_checks_the_scalar_boundary_before_start",
            "native_operator::tests::gc_grant_runs_only_checked_local_source_graphs",
            "native_operator::tests::gc_grant_checks_typed_alias_writes_and_store_bounds",
            "native_operator::tests::gc_grant_and_memory64_cannot_be_combined",
            "host::exception_native_host_tests::native_exception_host_operator_status_rejects_mount",
        },
    },
    "threads": {
        "integration": {name.decode("ascii") for name in SEED["THREAD_TESTS"]},
        "unit": {
            "thread_pair::tests::supervisor_refuses_invalid_frames_and_reaps_failed_launches",
            "host::cache::tests::engines_support_typed_and_external_values_without_gc_or_relaxed_simd",
            "measure::profile::reports::tests::profile_engines_enforce_the_raw_module_profile",
        },
    },
}
TARGETS = {
    "operator": ("watt-native-profile", "src/native_profile_main.rs", "native-operator-profile",
                 "tests/native_operator_profile.rs"),
    "threads": ("watt-thread-pair", "src/thread_pair/main.rs", "native-thread-pair",
                "tests/native-thread-pair/verify.rs"),
}


def json_new(path, value):
    with path.open("x") as stream:
        json.dump(value, stream, sort_keys=True, indent=2)
        stream.write("\n")


def validated_plan(plan, base):
    require(set(plan) in ({"commit", "tree", "modes"}, {"commit", "tree", "modes", "prepared_sha256"})
            and plan["commit"] == base["commit"]
            and plan["tree"] == base["tree"] and set(plan["modes"]) == set(CASES),
            "unexpected reviewed case plan")
    for mode, targets in plan["modes"].items():
        require(set(targets) == {"unit", "integration"}, "unexpected test target")
        for kind, selection in targets.items():
            require(set(selection) == {"all", "run"}, "bad case plan shape")
            for names in selection.values():
                require(isinstance(names, list) and names and names == sorted(set(names))
                        and all(re.fullmatch(r"[A-Za-z0-9_:]+", name) for name in names),
                        "invalid reviewed test names")
            require(CASES[mode][kind] <= set(selection["run"]) <= set(selection["all"]),
                    "missing required case")
            if kind == "integration":
                require(selection["all"] == selection["run"] == sorted(CASES[mode][kind]),
                        "integration inventory differs from the exact Linux target")
    if "prepared_sha256" in plan:
        require(set(plan["prepared_sha256"]) == set(CASES)
                and all(re.fullmatch(r"[a-f0-9]{64}", value)
                        for value in plan["prepared_sha256"].values()), "bad prepared artifact receipt digest")
    return plan["modes"]


def cargo_artifacts(events, mode, target, root):
    require(events and events[-1].get("reason") == "build-finished"
            and events[-1].get("success") is True, "missing successful Cargo completion")
    extra, source, suite, test_source = TARGETS[mode]
    expected = {"watt-cli": ("watt", ["bin"], False, "src/main.rs"),
                "watt-unit": ("watt", ["bin"], True, "src/main.rs"),
                extra: (extra, ["bin"], False, source),
                "integration": (suite, ["test"], True, test_source)}
    executables = [item for item in events if item.get("reason") == "compiler-artifact"
                   and item.get("executable")]
    result = {}
    for role, (name, kind, is_test, source) in expected.items():
        matches = [item for item in executables if item["target"]["name"] == name
                   and item["target"]["kind"] == kind and item["profile"]["test"] is is_test]
        require(len(matches) == 1, f"missing or duplicate Cargo role {role}")
        item = matches[0]
        path = Path(item["executable"])
        require(item.get("fresh") is False
                and item["features"] == REGIONS.FEATURES[mode] and item["profile"]["debug_assertions"]
                and Path(item["target"]["src_path"]).resolve() == root / source
                and path.resolve(strict=True) == path and path.is_file()
                and path.is_relative_to(target / "debug"), f"unexpected compiled role {role}")
        result[role] = path
    require(len({result[role] for role in result}) == len(result), "aliased executable roles")
    require({Path(item["executable"]) for item in executables
             if item["target"]["kind"] in (["bin"], ["test"])} == set(result.values()),
            "unexpected executable in selected Cargo scope")
    for role, name in (("watt-cli", "watt"), (extra, extra)):
        path = result[role]
        require(path == target / "debug" / name, "wrong Cargo embedded CLI path")
        depfile = result["integration"].with_suffix(".d")
        require(f"# env-dep:CARGO_BIN_EXE_{name}={path}" in depfile.read_text().splitlines(),
                "wrong Cargo integration depfile CLI")
        with result["integration"].open("rb") as stream, mmap.mmap(stream.fileno(), 0, access=mmap.ACCESS_READ) as image:
            require(image.find(os.fsencode(path)) >= 0, "missing embedded exact CLI path")
    return result


def trace_processes(directory, objects):
    """Associate exact successful exec paths with their real terminal PID.
    Ignore external tools and non-exec worker threads, never unknown raw files.
    """
    by_path = {str(path): role for role, path in objects.items()}
    result = {}
    for trace in sorted(directory.glob("trace.*")):
        require(re.fullmatch(r"trace\.[1-9][0-9]*", trace.name) is not None, "invalid strace PID")
        pid = int(trace.suffix[1:])
        text = trace.read_text(errors="strict")
        if "execveat(" in text and re.search(r"^execveat\(.*\)\s+= 0$", text, re.MULTILINE):
            raise ValueError("unreviewed successful execveat")
        execs = re.findall(r'^execve\("([^"\\]+)", (.*)\)\s+= 0$', text, re.MULTILINE)
        known = [(path, args) for path, args in execs if path in by_path]
        if not known:
            continue
        require(len(known) == 1 and len(execs) == 1, "unexpected executable replacement")
        path, args = known[0]
        terminal = re.findall(r"^\+\+\+ (exited with [0-9]+|killed by SIG[A-Z0-9]+) \+\+\+$",
                              text, re.MULTILINE)
        require(len(terminal) == 1, "missing actual process exit evidence")
        require(pid not in result, "duplicate traced PID")
        item = {"role": by_path[path], "path": path, "exit": terminal[0], "worker": False}
        if item["role"] == "watt-thread-pair":
            argv, end = json.JSONDecoder().raw_decode(args)
            require(isinstance(argv, list) and argv and argv[0] == path and args[end:].startswith(", "),
                    "missing exact pair arguments")
            item["pair_args"] = argv[1:]
            item["worker"] = argv[1:2] == ["--worker"]
        result[pid] = item
    require(result, "no actual instrumented process in trace")
    return result


def traced_profile_writers(directory):
    # LLVM can flush coverage from a watchdog thread that calls exit().
    # Retain exact thread-parent evidence rather than treating an arbitrary
    # other process that opened the same PID-named file as its producer.
    opens, threads = {}, {}
    for trace in directory.glob("trace.*"):
        tid = int(trace.suffix[1:])
        for line in trace.read_text().splitlines():
            clone = re.fullmatch(r"clone(?:3)?\(.*CLONE_THREAD.*\)\s+= ([1-9][0-9]*)", line)
            if clone:
                child = int(clone[1])
                require(child not in threads, "duplicate traced thread identity")
                threads[child] = tid
            if (line.startswith(("open(", "openat(", "openat2("))
                    and re.search(r"\bO_(?:WRONLY|RDWR)\b", line)
                    and re.search(r"\)\s+= [0-9]+(?:<[^>]+>)?$", line)):
                for path in re.findall(r'"([^"\\]+\.profraw)"', line):
                    opens.setdefault(path, set()).add(tid)
    def leader(tid):
        visited = set()
        while tid in threads:
            require(tid not in visited, "cyclic traced thread identity")
            visited.add(tid)
            tid = threads[tid]
        return tid
    return {path: {leader(tid) for tid in tids} for path, tids in opens.items()}


def check_supervisor_stop(directory, processes, pid):
    # A missing raw is admissible only for a deliberate cancellation or
    # deadline. A SIGKILL from outside the pair, a direct --worker probe
    # and a successful kill of an already observed zombie are insufficient.
    worker = processes[pid]
    kill = re.compile(rf"^kill\({pid}, SIGKILL\)\s+= 0$", re.MULTILINE)
    senders = []
    for path in directory.glob("trace.*"):
        text = path.read_text()
        for match in kill.finditer(text):
            senders.append((int(path.suffix[1:]), text[:match.start()], text[match.end():]))
    require(len(senders) == 1, "missing or ambiguous supervisor stop")
    sender, before, after = senders[0]
    parent = processes.get(sender, {})
    require(parent.get("role") == "watt-thread-pair" and not parent["worker"]
            and parent["path"] == worker["path"] and parent["exit"] == "exited with 2",
            "wrong stopping supervisor")
    args = parent["pair_args"]
    child = worker["pair_args"]
    require(args[:1] == ["run"] and args[3:] in (
        ["park", "send", "--trace"], ["park", "send", "--trace", "--cancel-on-eof"],
        ["busy", "observe", "--cancel-on-eof"], ["busy", "observe", "--cancel-on-eof", "--trace"])
        and len(child) == 9 and child[:3] == ["--worker", *args[1:3]]
        and child[6:8] == args[3:5] and child[8] == ("1" if "--trace" in args[5:] else "0"),
        "worker does not match an intended pair stop")
    created = re.findall(rf"^(?:clone3?|v?fork)\((?!.*CLONE_THREAD).*\)\s+= {pid}$", before, re.MULTILINE)
    reaped = re.findall(rf"^wait4\({pid}, \[\{{WIFSIGNALED\(s\) && WTERMSIG\(s\) == SIGKILL\}}\], "
                        rf"0, NULL\)\s+= {pid}$", after, re.MULTILINE)
    require(len(created) == len(reaped) == 1 and 0 <= before.find("execve(") < before.index(created[0])
            and after.index(reaped[0]) < after.find("+++ exited with 2 +++")
            and not re.search(rf"^--- SIGCHLD .*\bsi_pid={pid},", before, re.MULTILINE),
            "missing ordered supervisor launch, kill and reap")


def bind_raw(directory, processes, references, allow_killed):
    records = [SHARDS["profile_record"](path) for path in sorted(directory.glob("*.profraw"))]
    grouped = {role: [] for role in references}
    writers = traced_profile_writers(directory)
    used = set()
    for raw in records:
        pid = raw["pid"]
        require(pid in processes and pid not in used, "raw profile has no unique actual executable producer")
        producer = processes[pid]
        role = producer["role"]
        require(role in references and raw["module"] == references[role]["module"],
                "raw profile module differs from exact producer discovery")
        require(producer["exit"].startswith("exited with "), "killed process raw profile is not admissible")
        require(writers.get(str(directory / raw["id"])) == {pid},
                "no unique real traced profile writer for exact producer")
        grouped[role].append(raw)
        used.add(pid)
    for pid, producer in processes.items():
        if pid in used:
            continue
        require(allow_killed and producer["role"] == "watt-thread-pair"
                and producer["worker"] and producer["exit"] == "killed by SIGKILL",
                "normally exiting instrumented executable has no raw profile")
        check_supervisor_stop(directory, processes, pid)
    # Verify the exact counter schema of every actual raw, not a sampled
    # first producer. Cache an identical byte digest within this group only;
    # all selected raw files are also decoded by failure-mode=any merge.
    schemas = {}
    for role, values in grouped.items():
        for raw in values:
            path = directory / raw["id"]
            key = raw["sha256"]
            if key not in schemas:
                schemas[key] = SHARDS["profile_schema"](path)
            require(schemas[key] == references[role]["schema"]
                    and SHARDS["profile_record"](path) == raw, "raw layout differs")
    return grouped


def traced(command, env, directory, timeout):
    directory.mkdir(mode=0o700)
    env = dict(env, LLVM_PROFILE_FILE=str(directory / "%m-%p.profraw"))
    argv = ["strace", "-ff", "--kill-on-exit", "-s", "4096", "-e",
            "trace=execve,execveat,open,openat,openat2,clone,clone3,fork,vfork,kill,wait4,exit,exit_group",
            "-o", str(directory / "trace"), *map(str, command)]
    start = time.monotonic()
    status, output, tracer_pid = SHARDS["run"](argv, env, timeout)
    (directory / "output.log").write_text(output)
    json_new(directory / "attempt.json", {"command": list(map(str, command)), "status": status,
                                         "tracer_pid": tracer_pid,
                                         "elapsed_s": time.monotonic() - start})
    require(status == 0 and tracer_pid is not None, f"traced test/discovery failed: {directory}")
    return output


def listed(text):
    names = []
    for line in text.splitlines():
        if line.endswith(": test"):
            names.append(line[:-6])
        else:
            require(not line.strip(), "unexpected libtest discovery record")
    require(names and len(set(names)) == len(names), "empty or duplicate actual test inventory")
    return sorted(names)


def base_environment(work, scratch):
    env = {k: v for k, v in os.environ.items()
           if not k.startswith("WATT_")
           and k not in {"RUSTC_WRAPPER", "RUSTC_WORKSPACE_WRAPPER", "RUSTFLAGS",
                         "CARGO_ENCODED_RUSTFLAGS", "CARGO_BUILD_TARGET", "LLVM_PROFILE_FILE"}
           and not (k.startswith("CARGO_TARGET_") and k.endswith("_RUNNER"))}
    env.update(WATT_COVERAGE_LEASE_ROOT=str(work), WATT_TEST_SCRATCH=str(scratch),
               TMPDIR=str(scratch), RUST_TEST_THREADS="1", RAYON_NUM_THREADS="1",
               CARGO_NET_OFFLINE="true")
    return env


def prepare_scope(work, mode, root, base, warm=None):
    stage = work / ("extra-" + mode)
    stage.mkdir(mode=0o700)
    for name in ("target", "build", "scratch"):
        (stage / name).mkdir(mode=0o700)
    target = stage / "target"
    if warm is not None:
        # The operator provisions a completed immutable dependency donor on
        # an admitted host. Never write into it or fall back to hard links.
        require(warm.is_absolute() and warm.resolve(strict=True) == warm and warm.is_dir()
                and not warm.is_relative_to(work), "invalid completed warm dependency target")
        subprocess.run(["cp", "-a", "--reflink=always", "--", str(warm) + "/.", str(target)],
                       check=True, pass_fds=(LOCK,))
    env = base_environment(work, stage / "scratch")
    env.update(CARGO_TARGET_DIR=str(target), WATT_COVERAGE_EXTRA_WRAPPER="1",
               RUSTC_WORKSPACE_WRAPPER=str(HERE / "coverage-extra-rustc.sh"),
               LLVM_PROFILE_FILE=str(stage / "build" / "%m-%p.profraw"))
    _, _, suite, _ = TARGETS[mode]
    command = ["cargo", "test", "--no-run", "--locked", "--offline", "--features",
               REGIONS.FEATURES[mode][0], "--bin", "watt", "--test", suite,
               "--message-format=json"]
    with (stage / "cargo.jsonl").open("xb") as log, (stage / "cargo.stderr").open("xb") as stderr:
        SHARDS["phase"](mode + "-compile")
        subprocess.run(command, env=env, stdout=log, stderr=stderr, check=True, pass_fds=(LOCK,))
        SHARDS["phase"](mode + "-discovery")
    events = [json.loads(line) for line in (stage / "cargo.jsonl").read_text().splitlines()]
    objects = cargo_artifacts(events, mode, target, root)
    object_hashes = {role: digest(path) for role, path in objects.items()}

    references, actual = {}, {}
    for role, path in objects.items():
        directory = stage / ("discover-" + role)
        is_test = role in ("watt-unit", "integration")
        args = ["--list", "--format", "terse"] if is_test else ["--help"]
        output = traced([path, *args], env, directory, 20)
        if is_test:
            kind = "unit" if role == "watt-unit" else role
            actual[kind] = listed(output)
        processes = trace_processes(directory, objects)
        raws = [SHARDS["profile_record"](file) for file in directory.glob("*.profraw")]
        require(len(processes) == len(raws) == 1 and raws[0]["pid"] in processes
                and processes[raws[0]["pid"]]["role"] == role, "ambiguous exact object discovery")
        raw = raws[0]
        require(traced_profile_writers(directory).get(str(directory / raw["id"])) == {raw["pid"]},
                "discovery raw profile writer differs")
        references[role] = {"module": raw["module"], "schema": SHARDS["profile_schema"](directory / raw["id"]),
                            "profile": raw, "producer": processes[raw["pid"]]}
    require(len({value["module"] for value in references.values()}) == len(references),
            "ambiguous raw module identity across exact objects")
    for kind, names in actual.items():
        require(CASES[mode][kind] <= set(names), "required test missing from actual executable")
    json_new(stage / "discovery.json", references)
    build_profiles = [SHARDS["profile_record"](path) for path in sorted((stage / "build").glob("*.profraw"))]
    json_new(stage / "build-profile-receipts.json", build_profiles)
    prepared = {"mode": mode, "commit": base["commit"], "tree": base["tree"],
                "cargo_json_sha256": digest(stage / "cargo.jsonl"),
                "objects": object_hashes, "actual": actual, "references": references,
                "build_profiles": build_profiles}
    json_new(stage / "prepared.json", prepared)
    return prepared


def verify_prepared(work, mode, root, base):
    stage = work / ("extra-" + mode)
    require(stage.is_dir() and stage.resolve() == stage, "missing private prepared scope")
    prepared = json.loads((stage / "prepared.json").read_text())
    require(prepared["mode"] == mode and prepared["commit"] == base["commit"]
            and prepared["tree"] == base["tree"]
            and digest(stage / "cargo.jsonl") == prepared["cargo_json_sha256"],
            "prepared build identity differs")
    events = [json.loads(line) for line in (stage / "cargo.jsonl").read_text().splitlines()]
    objects = cargo_artifacts(events, mode, stage / "target", root)
    require({role: digest(path) for role, path in objects.items()} == prepared["objects"],
            "prepared executable changed")
    references = prepared["references"]
    require(set(references) == set(objects)
            and json.loads((stage / "discovery.json").read_text()) == references,
            "prepared discovery inventory differs")
    build = [SHARDS["profile_record"](path) for path in sorted((stage / "build").glob("*.profraw"))]
    require(build == prepared["build_profiles"]
            and json.loads((stage / "build-profile-receipts.json").read_text()) == build,
            "excluded build profile evidence changed")
    for role, path in objects.items():
        directory = stage / ("discover-" + role)
        saved = references[role]
        raw = saved["profile"]
        require({p.name for p in directory.glob("*.profraw")} == {raw["id"]}
                and SHARDS["profile_record"](directory / raw["id"]) == raw
                and SHARDS["profile_schema"](directory / raw["id"]) == saved["schema"],
                "prepared raw discovery changed")
        processes = trace_processes(directory, objects)
        require(processes == {raw["pid"]: saved["producer"]}
                and saved["producer"]["role"] == role
                and traced_profile_writers(directory).get(str(directory / raw["id"])) == {raw["pid"]},
                "prepared discovery producer differs")
        if role in ("watt-unit", "integration"):
            kind = "unit" if role == "watt-unit" else role
            require(listed((directory / "output.log").read_text()) == prepared["actual"][kind],
                    "prepared actual test inventory changed")
    return objects, prepared


def harness_command(objects, kind, names):
    role = "watt-unit" if kind == "unit" else "integration"
    args = [str(objects[role]), "--show-output", "--format", "pretty", "--test-threads=1", "--color", "never"]
    if kind == "unit":
        args += ["--exact", *names]
    return args


def run_scope(work, receipt, mode, plan, root, base):
    stage, retained = work / ("extra-" + mode), receipt / ("extra-" + mode)
    retained.mkdir(mode=0o700)
    objects, prepared = verify_prepared(work, mode, root, base)
    references, object_hashes = prepared["references"], prepared["objects"]
    require({kind: target["all"] for kind, target in plan.items()} == prepared["actual"],
            "actual test inventory differs from reviewed plan")
    env = base_environment(work, stage / "scratch")
    all_profiles = {role: [] for role in objects}
    for kind in ("unit", "integration"):
        directory = stage / ("run-" + kind)
        names = plan[kind]["run"]
        args = harness_command(objects, kind, names)
        SHARDS["phase"](mode + "-" + kind)
        output = traced(args, env, directory, 600 * len(names))
        SHARDS["phase"](mode + "-" + kind + "-verify")
        require(SHARDS["group_pass"](output, names, len(plan[kind]["all"]) - len(names)),
                "actual exact test result differs from reviewed case plan")
        processes = trace_processes(directory, objects)
        grouped = bind_raw(directory, processes, references, mode == "threads" and kind == "integration")
        json_new(directory / "producers.json", {str(key): value for key, value in processes.items()})
        json_new(directory / "profiles.json", grouped)
        for producer, records in grouped.items():
            all_profiles[producer].extend((directory / raw["id"], raw) for raw in records)
    require(all(all_profiles.values()), "missing object-specific actual profile evidence")

    # Retain exact objects/receipts, not a mutable target or a copied verdict.
    items = []
    for role, path in objects.items():
        require(digest(path) == object_hashes[role], "object changed after actual tests")
        copied = retained / role
        shutil.copy2(path, copied)
        require(digest(copied) == object_hashes[role], "retained object changed")
        if role == "integration":
            continue  # test harness is not production source coverage
        pair = all_profiles[role]
        profile = retained / (role + ".profdata")
        subprocess.run(["llvm-profdata", "merge", "-failure-mode=any", "-sparse",
                        *(str(raw) for raw, _ in pair), "-o", profile], check=True, pass_fds=(LOCK,))
        require(all(SHARDS["profile_record"](path) == raw for path, raw in pair),
                "profile changed while merging")
        items.append({"role": role, "features": REGIONS.FEATURES[mode],
                      "object": str(copied), "object_sha256": digest(copied),
                      "profdata": str(profile), "profdata_sha256": digest(profile)})
    require({item["role"] for item in items} == REGIONS.ROLES[mode], "missing actual coverage object")
    for path in stage.iterdir():
        if path.name in ("target", "scratch"):
            continue
        destination = retained / path.name
        if path.is_dir():
            shutil.copytree(path, destination)
        else:
            shutil.copy2(path, destination)
    json_new(retained / "scope.json", {"mode": mode, "objects": object_hashes, "plan": plan,
                                       "prepared_sha256": digest(stage / "prepared.json"),
                                       "items": items, "status": 0})
    with (retained / "SHA256SUMS").open("x") as stream:
        for path in sorted(retained.rglob("*")):
            if path.is_file() and path.name != "SHA256SUMS":
                print(digest(path), " " + str(path.relative_to(retained)), file=stream)
    return items


def completed_scope(work, receipt, mode, plan, root, base):
    # Reuse only a completed scope from this exact retained run. Never
    # restart unrelated cases because the other mode or final review failed.
    stage, retained = work / ("extra-" + mode), receipt / ("extra-" + mode)
    objects, prepared = verify_prepared(work, mode, root, base)
    record = json.loads((retained / "scope.json").read_text())
    require(record["mode"] == mode and record["status"] == 0 and record["plan"] == plan
            and record["objects"] == prepared["objects"]
            and record["prepared_sha256"] == digest(stage / "prepared.json"),
            "completed optional scope identity differs")
    expected = {}
    for line in (retained / "SHA256SUMS").read_text().splitlines():
        match = re.fullmatch(r"([a-f0-9]{64})  (.+)", line)
        require(match is not None, "malformed retained scope manifest")
        path = retained / match[2]
        require(path.resolve(strict=True) == path and path.is_file()
                and path.is_relative_to(retained) and path not in expected,
                "invalid retained scope artifact path")
        expected[path] = match[1]
    require(set(expected) == {path for path in retained.rglob("*")
               if path.is_file() and path.name != "SHA256SUMS"}
            and all(digest(path) == sha for path, sha in expected.items()),
            "completed scope evidence changed")
    items = record["items"]
    require({item["role"] for item in items} == REGIONS.ROLES[mode]
            and len(items) == len(REGIONS.ROLES[mode]), "retained role inventory differs")
    for item in items:
        role = item["role"]
        obj, profile = retained / role, retained / (role + ".profdata")
        require(item["features"] == REGIONS.FEATURES[mode]
                and item["object"] == str(obj) and item["profdata"] == str(profile)
                and item["object_sha256"] == expected[obj] == digest(objects[role])
                and item["profdata_sha256"] == expected[profile],
                "retained exact object/profile differs")
    return items


def validate_base(base):
    require(set(base["modes"]) == {"ordinary", "jit"}, "expected only verified base coverage modes")
    objects, profiles = set(), set()
    for mode in ("ordinary", "jit"):
        items = base["modes"][mode]
        require(len(items) == len(REGIONS.ROLES[mode])
                and {item["role"] for item in items} == REGIONS.ROLES[mode]
                and all(item["features"] == REGIONS.FEATURES[mode] for item in items),
                "base receipt roles/features differ")
        mode_objects, mode_profiles = set(), set()
        for item in items:
            for field, identities in (("object", mode_objects), ("profdata", mode_profiles)):
                path = Path(item[field])
                require(path.is_absolute() and path.resolve(strict=True) == path and path.is_file()
                        and digest(path) == item[field + "_sha256"], "base object/profile changed")
                identities.add(item[field + "_sha256"])
        require(len(mode_objects) == len(items) and mode_objects.isdisjoint(objects)
                and mode_profiles.isdisjoint(profiles), "base modes reused objects/profiles")
        objects.update(mode_objects)
        profiles.update(mode_profiles)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("work", type=Path)
    parser.add_argument("receipt", type=Path)
    parser.add_argument("base_spec", type=Path, help="already independently verified ordinary/JIT spec")
    parser.add_argument("reviewed_plan", type=Path, nargs="?")
    parser.add_argument("--reviewed-plan-sha256")
    parser.add_argument("--discover-only", action="store_true")
    parser.add_argument("--resume", action="store_true")
    parser.add_argument("--reviewed-delta-sha256")
    parser.add_argument("--operator-warm-target", type=Path)
    parser.add_argument("--threads-warm-target", type=Path)
    args = parser.parse_args()
    require(sys.platform == "linux", "only the reviewed Linux native coverage host is supported")
    require("CARGO_BUILD_JOBS" in os.environ
            and 1 <= int(os.environ["CARGO_BUILD_JOBS"]) <= len(os.sched_getaffinity(0)),
            "explicit build jobs exceed or lack admitted CPU allocation")
    os.umask(0o077)
    work = SHARDS["work_directory"](str(args.work))
    # The existing independent watchdog checks the original retained lease;
    # if this runner dies, EOF on its control pipe kills the traced group.
    os.environ["WATT_TEST_SCRATCH"] = str(work)
    receipt = args.receipt
    require(receipt.is_absolute() and receipt.resolve() == receipt and receipt.is_dir()
            and receipt.stat().st_uid == os.getuid() and receipt.stat().st_mode & 0o777 == 0o700,
            "invalid private evidence directory")
    base = json.loads(args.base_spec.read_text())
    root = Path.cwd().resolve()
    REGIONS.identity(root, base)
    require(not (args.discover_only and args.resume), "discovery and resume are separate phases")
    if args.discover_only:
        require(args.reviewed_plan is None and args.reviewed_plan_sha256 is None,
                "discovery cannot accept an unreviewed execution plan")
        plan = {"commit": base["commit"], "tree": base["tree"], "modes": {}, "prepared_sha256": {}}
        for mode in ("operator", "threads"):
            warm = args.operator_warm_target if mode == "operator" else args.threads_warm_target
            prepared = prepare_scope(work, mode, root, base, warm)
            actual = prepared["actual"]
            plan["prepared_sha256"][mode] = digest(work / ("extra-" + mode) / "prepared.json")
            plan["modes"][mode] = {
                "unit": {"all": actual["unit"], "run": sorted(CASES[mode]["unit"])},
                "integration": {"all": actual["integration"], "run": actual["integration"]},
            }
        REGIONS.identity(root, base)
        validated_plan(plan, base)
        candidate = work / "extra-review-plan.json"
        json_new(candidate, plan)
        print(f"Actual artifact inventory requires review: {candidate} SHA256={digest(candidate)}")
        return 2
    validate_base(base)
    require(args.reviewed_plan is not None, "missing reviewed case plan")
    plan_bytes = args.reviewed_plan.read_bytes()
    require(hashlib.sha256(plan_bytes).hexdigest() == args.reviewed_plan_sha256,
            "reviewed case plan digest differs")
    reviewed = json.loads(plan_bytes)
    plans = validated_plan(reviewed, base)
    if args.resume:
        require("prepared_sha256" in reviewed and all(
            digest(work / ("extra-" + mode) / "prepared.json") == reviewed["prepared_sha256"][mode]
            for mode in CASES), "reviewed prepared artifact receipt changed")
    else:
        require("prepared_sha256" not in reviewed, "prepared artifact plan requires --resume")
    # Retain independent scope outputs before running the final classifier.
    # A missing reviewed exact mapping digest returns nonzero and preserves
    # all profiles for a review/reverification without repeating any test.
    for mode in ("operator", "threads"):
        if not args.resume:
            warm = args.operator_warm_target if mode == "operator" else args.threads_warm_target
            prepare_scope(work, mode, root, base, warm)
        retained = receipt / ("extra-" + mode)
        if args.resume and retained.exists():
            base["modes"][mode] = completed_scope(work, receipt, mode, plans[mode], root, base)
        else:
            base["modes"][mode] = run_scope(work, receipt, mode, plans[mode], root, base)
    REGIONS.identity(root, base)
    SHARDS["phase"]("classify")
    return classify(receipt, base, args.reviewed_delta_sha256)


def classify(receipt, base, reviewed):
    # The classifier must parse these exact bytes, even if a pathname is
    # replaced and restored during its run. Its output belongs to the pipe.
    source = (json.dumps(base, sort_keys=True, indent=2) + "\n").encode()
    spec_sha = hashlib.sha256(source).hexdigest()
    combined = receipt / "four-profile-spec.json"
    with combined.open("xb") as stream:
        stream.write(source)
    command = [sys.executable, "-IB", str(HERE / "coverage-profile-regions.py"), str(combined),
               "--spec-sha256", spec_sha]
    if reviewed:
        command += ["--reviewed-delta-sha256", reviewed]
    process = subprocess.run(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, pass_fds=(LOCK,))
    review = receipt / "four-profile-review.log"
    with review.open("xb") as log:
        log.write(process.stdout)
    log_sha = hashlib.sha256(process.stdout).hexdigest()
    require(digest(combined) == spec_sha and digest(review) == log_sha,
            "joint profile spec or review log changed during classification")
    json_new(receipt / "four-profile-status.json", {"status": process.returncode,
                                                    "spec_sha256": spec_sha,
                                                    "review_log_sha256": log_sha})
    return process.returncode


if __name__ == "__main__":
    for signum in (signal.SIGTERM, signal.SIGHUP, signal.SIGINT):
        signal.signal(signum, lambda *_: SHARDS["STOP"].set())
    try:
        sys.exit(main())
    except (ValueError, KeyError, TypeError, OSError, subprocess.SubprocessError) as error:
        print(f"Extra native coverage: {error}", file=sys.stderr)
        sys.exit(2)
