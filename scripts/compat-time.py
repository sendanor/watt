#!/usr/bin/env python3
"""Opt-in compatibility timing. A new private JSONL file belongs to one run."""
import json
import os
import resource
import signal
import stat
import subprocess
import sys
import time


def init(path):
    if not os.path.isabs(path):
        raise ValueError("compatibility timing path must be absolute")
    fd = os.open(path, os.O_CREAT | os.O_EXCL | os.O_WRONLY | os.O_NOFOLLOW, 0o600)
    os.close(fd)


def timed(path, phase, argv):
    if not os.path.isabs(path):
        raise ValueError("compatibility timing path must be absolute")
    start = time.monotonic_ns()
    started = time.time_ns()
    child = None
    failure = None

    def forward(signum, _frame):
        if child is not None and child.poll() is None:
            child.send_signal(signum)

    for signum in (signal.SIGHUP, signal.SIGINT, signal.SIGTERM):
        signal.signal(signum, forward)
    try:
        # Preserve the caller's streams, environment, cwd and scratch lock
        # descriptors. The child is not placed in a different process group.
        child = subprocess.Popen(argv, close_fds=False)
        status = child.wait()
    except OSError as error:
        failure = str(error)
        print(f"compatibility timing: {error}", file=sys.stderr)
        status = 127 if isinstance(error, FileNotFoundError) else 126
    usage = resource.getrusage(resource.RUSAGE_CHILDREN)
    row = dict(
        phase=phase, argv=argv, cwd=os.getcwd(), started_ns=started,
        elapsed_ns=time.monotonic_ns()-start,
        status=status if status >= 0 else None,
        signal=-status if status < 0 else None,
        user_seconds=usage.ru_utime, system_seconds=usage.ru_stime,
        max_rss_kib=usage.ru_maxrss // 1024 if sys.platform == "darwin" else usage.ru_maxrss,
    )
    if failure:
        row["launch_error"] = failure
    # Do not let loss of optional telemetry mask a failed or successful test
    # or contaminate its captured stdout/stderr. Consumers must require complete
    # timing records before drawing performance conclusions.
    try:
        fd = os.open(path, os.O_WRONLY | os.O_APPEND | os.O_NOFOLLOW)
        with os.fdopen(fd, "a", encoding="utf-8") as out:
            if not stat.S_ISREG(os.fstat(out.fileno()).st_mode):
                raise ValueError("expected a regular timing file")
            out.write(json.dumps(row, ensure_ascii=True) + "\n")
    except (OSError, ValueError):
        pass
    return status if status >= 0 else 128 - status


if __name__ == "__main__":
    if len(sys.argv) == 3 and sys.argv[1] == "--init":
        init(sys.argv[2])
    else:
        sys.exit(timed(sys.argv[1], sys.argv[2], sys.argv[3:]))
