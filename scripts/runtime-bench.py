"""Compare release hosts on the same development disk. Write raw samples to stdout."""
# TODO WATT-167: verify the shared benchmark corpus and case identities before comparing consumers.
import csv
from pathlib import Path
import statistics
import subprocess
import sys
import time


def measure(binary, disk, source, task, warm):
    args = [binary, "run", "--shell", "--disk", disk, "shell.wasm"]
    expected = b"PASS test_square (1)\n" if task == "test" else b""
    if task == "fmt":
        args = [binary, "fmt", source, "--check"]
    else:
        args += ["--", task, "square.watt"]
    if not warm:
        start = time.perf_counter_ns()
        out = subprocess.run(args, capture_output=True, timeout=60, check=True)
        elapsed = time.perf_counter_ns() - start
        if out.stdout != expected:
            raise ValueError(out.stdout)
        return [elapsed]
    # One discarded warm-up plus five samples. Include a pwd acknowledgement
    # so silent check commands can be timed. Stay below the 32-launch limit.
    with subprocess.Popen(args[:-3], stdin=subprocess.PIPE, stdout=subprocess.PIPE) as proc:
        times = []
        for _ in range(6):
            start = time.perf_counter_ns()
            proc.stdin.write(f"{task} square.watt\npwd\n".encode())
            proc.stdin.flush()
            output = proc.stdout.read(len(expected) + len(b"/home\n"))
            times.append(time.perf_counter_ns() - start)
            if output != expected + b"/home\n":
                raise ValueError(output)
        proc.stdin.close()
        if proc.wait(timeout=60):
            raise ValueError("shell failed")
        return times[1:]


if __name__ == "__main__":
    before, after, disk, source = map(Path.resolve, map(Path, sys.argv[1:]))
    csv_out = csv.writer(sys.stdout)
    csv_out.writerow(["command", "session", "host", "sample", "ns"])
    for task in ("test", "check", "fmt"):
        for warm in ([False] if task == "fmt" else [False, True]):
            mode = "warm" if warm else "cold"
            runs = {"before": [], "after": []}
            for i in range(3 if warm else 15):
                for name, binary in [("before", before), ("after", after)][::(-1)**i]:
                    for value in measure(binary, disk, source, task, warm):
                        runs[name].append(value)
                        csv_out.writerow([task, mode, name, len(runs[name]), value])
            print(task, mode, *(statistics.median(v) / 1e6 for v in runs.values()), file=sys.stderr)
