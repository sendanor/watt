#!/usr/bin/env python3
"""Pair fresh native Wasmi diagnostic processes; no builds or public services."""
import argparse
import hashlib
import json
import math
import os
from pathlib import Path
import platform
import signal
import statistics
import subprocess
import time


def digest(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def emit(out, record):
    out.write(json.dumps(record, sort_keys=True) + "\n")
    out.flush()


def trial(args, mode):
    command = [
        str(args.time), "-f", "WATT_TIME %U %S %M", str(args.binary),
        mode, args.workload, str(args.artifact), str(args.fuel),
    ]
    start = time.monotonic_ns()
    try:
        child = subprocess.Popen(command, stdout=subprocess.PIPE,
                                 stderr=subprocess.PIPE, start_new_session=True,
                                 env=os.environ | {"LC_ALL": "C"}, text=True)
    except OSError as error:
        return {"command": command, "mode": mode, "wall_ns": time.monotonic_ns() - start,
                "start_error": str(error)}
    timed_out = False
    try:
        stdout, stderr = child.communicate(timeout=args.timeout)
    except subprocess.TimeoutExpired:
        timed_out = True
        try:
            os.killpg(child.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        stdout, stderr = child.communicate()
    except BaseException:
        try:
            os.killpg(child.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        child.communicate()
        raise
    record = {
        "command": command, "mode": mode, "wall_ns": time.monotonic_ns() - start,
        "returncode": child.returncode, "timed_out": timed_out,
        "stdout": stdout, "stderr": stderr,
    }
    if child.returncode == 0 and not timed_out:
        try:
            observation = json.loads(stdout)
            timing = [line.split() for line in stderr.splitlines()
                      if line.startswith("WATT_TIME ")]
            if len(timing) != 1 or len(timing[0]) != 4:
                raise ValueError("missing GNU time receipt")
            _, user, system, rss = timing[0]
            if observation["mode"] != mode or observation["workload"] != args.workload:
                raise ValueError("wrong diagnostic identity")
            calls = len(observation["results"])
            if not calls:
                raise ValueError("empty result series")
            record.update(
                observation=observation, user_seconds=float(user),
                system_seconds=float(system), peak_rss_kib=int(rss),
                calls_per_second=(calls * 1e9 / observation["calls_ns"]
                                  if observation["calls_ns"] > 0 else None),
            )
        except (ValueError, KeyError, TypeError) as error:
            record["invalid_receipt"] = str(error)
    return record


def same_observation(a, b):
    # Exclude only the declared mode and timing fields.
    excluded = {"mode", "compile_ns", "instantiate_ns", "calls_ns"}
    return ({k: v for k, v in a.items() if k not in excluded}
            == {k: v for k, v in b.items() if k not in excluded})


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--artifact", type=Path, required=True)
    parser.add_argument("--wasmi-rlib", type=Path, required=True)
    parser.add_argument("--time", type=Path, required=True, help="exact GNU time binary")
    parser.add_argument("--workload", choices=["copy", "append", "sum"], required=True)
    parser.add_argument("--fuel", type=int, required=True)
    parser.add_argument("--pairs", type=int, default=10)
    parser.add_argument("--timeout", type=float, required=True, help="seconds per arm")
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    if not (0 < args.fuel <= 2**64 - 1 and args.pairs > 0
            and math.isfinite(args.timeout) and args.timeout > 0):
        parser.error("positive fuel, pairs and timeout required")
    cpu = sorted(os.sched_getaffinity(0))
    if len(cpu) != 1:
        parser.error("pin this diagnostic to one authorized host CPU")
    files = ("binary", "artifact", "wasmi_rlib", "time")
    for field in files:
        setattr(args, field, getattr(args, field).resolve(strict=True))
    pins = {field: digest(getattr(args, field)) for field in files}
    with args.output.open("x", encoding="utf-8") as out:
        emit(out, {
            "kind": "header", "platform": platform.platform(), "cpu_affinity": cpu,
            "workload": args.workload, "pairs": args.pairs, "fuel": args.fuel,
            "timeout_seconds": args.timeout, "files": {
                field: {"path": str(getattr(args, field)), "sha256": pins[field]}
                for field in files
            },
            "scope": "native Wasmi; no physical allocation, copy, JS or Worker counters",
        })
        completed = []
        for i in range(args.pairs):
            pair = {}
            order = ("off", "on") if i % 2 == 0 else ("on", "off")
            for mode in order:
                row = trial(args, mode)
                emit(out, {"kind": "trial", "pair": i + 1, **row})
                if "observation" not in row:
                    raise SystemExit("failed arm retained; do not selectively repeat")
                pair[mode] = row
            equal = same_observation(pair["off"]["observation"], pair["on"]["observation"])
            emit(out, {"kind": "pair", "pair": i + 1, "identical_nontiming": equal})
            if not equal:
                raise SystemExit("non-timing result mismatch; both arms retained")
            completed.append(pair)
        unchanged = all(digest(getattr(args, field)) == pins[field] for field in files)
        emit(out, {"kind": "end", "unchanged_inputs": unchanged})
        if not unchanged:
            raise SystemExit("input identity changed")
        def p95(values):
            return sorted(values)[math.ceil(.95 * len(values)) - 1]

        metrics = {
            "wall_ns": lambda row: row["wall_ns"],
            "cpu_seconds": lambda row: row["user_seconds"] + row["system_seconds"],
            "peak_rss_kib": lambda row: row["peak_rss_kib"],
            "compile_ns": lambda row: row["observation"]["compile_ns"],
            "instantiate_ns": lambda row: row["observation"]["instantiate_ns"],
            "calls_ns": lambda row: row["observation"]["calls_ns"],
        }
        summary = {}
        for name, value in metrics.items():
            off = [value(pair["off"]) for pair in completed]
            on = [value(pair["on"]) for pair in completed]
            summary[name] = {
                "off_median": statistics.median(off), "off_p95": p95(off),
                "on_median": statistics.median(on), "on_p95": p95(on),
                "paired_on_minus_off_median": statistics.median(
                    enabled - disabled for enabled, disabled in zip(on, off)),
            }
        emit(out, {"kind": "summary", "pairs": len(completed), "metrics": summary})


if __name__ == "__main__":
    # Let the active trial kill and reap its separate process group if
    # the independent workload supervisor interrupts this driver.
    def interrupted(_signum, _frame):
        raise KeyboardInterrupt
    signal.signal(signal.SIGTERM, interrupted)
    signal.signal(signal.SIGHUP, interrupted)
    main()
