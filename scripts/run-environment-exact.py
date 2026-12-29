#!/usr/bin/env python3
"""Run exact libtest names and reject zero, extra or omitted assertions."""

import argparse
import os
import re
import runpy
from pathlib import Path
import signal
import subprocess
import struct
import sys


def interrupted(_signum, _frame):
    raise InterruptedError("exact test group interrupted")


def bounded(command, timeout):
    with subprocess.Popen(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                          text=True, start_new_session=True) as process:
        try:
            output, _ = process.communicate(timeout=timeout)
        except (subprocess.TimeoutExpired, KeyboardInterrupt, InterruptedError):
            try:
                os.killpg(process.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            output, _ = process.communicate()
            print(output, end="", flush=True)
            raise
        return process.returncode, output


def exact_names(output, names):
    listed = [line[:-6] for line in output.splitlines() if line.endswith(": test")]
    return len(listed) == len(names) and set(listed) == set(names) and not any(
        line.endswith(": benchmark") for line in output.splitlines())


def exact_pass(output, names):
    passed = re.findall(r"^test (\S+) \.\.\. ok$", output, re.MULTILINE)
    expected = len(names)
    return (len(passed) == expected and set(passed) == set(names)
            and re.search(rf"^running {expected} tests?$", output, re.MULTILINE)
            and re.search(rf"^test result: ok\. {expected} passed; 0 failed; 0 ignored; 0 measured;", output,
                          re.MULTILINE))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True)
    parser.add_argument("--timeout-seconds", type=int, default=25)
    parser.add_argument("--list-only", action="store_true")
    parser.add_argument("--review")
    parser.add_argument("--review-sha256")
    parser.add_argument("names", nargs="+")
    args = parser.parse_args()
    if (not os.path.isabs(args.binary) or len(set(args.names)) != len(args.names)
            or args.timeout_seconds < 1 or any(not re.fullmatch(r"[A-Za-z0-9_:]+", name) for name in args.names)):
        parser.error("exact absolute binary, unique literal test names and positive timeout required")
    if args.review:
        try:
            validate = runpy.run_path(str(Path(__file__).with_name("dev-environment-receipt.py")))["validate_review"]
            review, _ = validate(args.review, args.review_sha256, verify_hashes=True)
            if review["test_binary"] != args.binary or review["names"] != args.names:
                raise ValueError("test binary or exact group differs from review")
        except (OSError, ValueError, KeyError, TypeError, struct.error) as error:
            print(f"Refused stale artifact: {error}", file=sys.stderr)
            return 2
    for signum in (signal.SIGTERM, signal.SIGHUP):
        signal.signal(signum, interrupted)
    common = [args.binary, "--exact", *args.names]
    try:
        status, listing = bounded([*common, "--list", "--format", "terse"], 5)
        if status != 0 or not exact_names(listing, args.names):
            print(listing, end="", flush=True)
            print("Refused execution: libtest did not list precisely the reviewed names", file=sys.stderr)
            return 2
        if args.list_only:
            print(listing, end="", flush=True)
            return 0
        status, output = bounded([*common, "--format", "pretty", "--test-threads=1", "--color", "never"],
                                 args.timeout_seconds)
    except subprocess.TimeoutExpired:
        print("Exact test group timed out; no PASS receipt", file=sys.stderr)
        return 124
    except (KeyboardInterrupt, InterruptedError):
        print("Exact test group interrupted; no PASS receipt", file=sys.stderr)
        return 130
    print(output, end="", flush=True)
    if status != 0:
        return status if status > 0 else 128 - status
    if not exact_pass(output, args.names):
        print("Refused PASS: successful output did not confirm precisely the reviewed names", file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main())
