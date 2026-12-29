#!/usr/bin/env python3
"""Execute the unfiltered seed suite in a disposable, loopback-only namespace."""
import hashlib
import json
import os
from pathlib import Path
import re
import socket
import struct
import subprocess
import sys
import tempfile
import time
import tomllib


def require(ok, message):
    if not ok:
        raise ValueError(message)


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def save(path, data):
    with path.open("x") as stream:
        json.dump(data, stream, sort_keys=True, indent=2)
        stream.write("\n")


def output(*args):
    return subprocess.check_output(args, text=True, timeout=15).strip()


def network(plan):
    identity = os.readlink("/proc/self/ns/net")
    uid_map = Path("/proc/self/uid_map").read_text().split()
    gid_map = Path("/proc/self/gid_map").read_text().split()
    cap = re.search(r"^CapEff:\s*(\w+)$", Path("/proc/self/status").read_text(), re.MULTILINE)
    require(identity != plan["outer_net"] and os.getuid() == plan["uid"] != 0
            and os.getgid() == plan["gid"] and uid_map == [str(plan["uid"]), "0", "1"]
            and gid_map == [str(plan["gid"]), "0", "1"] and cap and int(cap[1], 16) == 0,
            "missing unprivileged private network namespace")
    interfaces = [name for _, name in socket.if_nameindex()]
    require(interfaces == ["lo"] and not output("ip", "route", "show")
            and not output("ip", "-6", "route", "show", "default"),
            "network must have only loopback and no external routes")
    return {"network_namespace": identity, "interfaces": interfaces, "uid_map": uid_map,
            "gid_map": gid_map, "effective_capabilities": 0, "external_routes": False}


def unix_peer(address):
    # Match the local service path and the supervisor's Linux abstract gate.
    with socket.socket(socket.AF_UNIX) as listener, socket.socket(socket.AF_UNIX) as client:
        listener.settimeout(5)
        client.settimeout(5)
        listener.bind(address)
        listener.listen(1)
        client.connect(address)
        with listener.accept()[0] as peer:
            cred = peer.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, struct.calcsize("iII"))
            require(struct.unpack("iII", cred) == (os.getpid(), os.getuid(), os.getgid()),
                    "unexpected Unix socket peer in the private namespace")


def host_probes(home):
    # Run inside the final user and network namespaces on the actual scratch
    # filesystem. On Nix, keep the selected sh and its /bin/sh shebang path.
    with tempfile.TemporaryDirectory(dir=home) as tmp:
        root = Path(tmp)
        script = root / "probe"
        script.write_text("#!/bin/sh\nset -eu\n[ -p \"$1\" ] && printf 'seed-ok'\n")
        script.chmod(0o500)
        fifo = root / "ready"
        output("mkfifo", fifo)
        require(output("sh", script, fifo) == "seed-ok", "PATH sh probe failed")
        require(output(script, fifo) == "seed-ok", "/bin/sh script probe failed")
        unix_peer(str(root / "peer.sock"))
        unix_peer(b"\x00watt-seed-" + os.urandom(16))
    return {"shell_probes": ["sh", "/bin/sh"], "mkfifo": True,
            "unix_peer_credentials": ["pathname", "abstract"]}


def listed(data, expected):
    names = []
    for line in data.splitlines():
        case = re.fullmatch(r"([a-zA-Z0-9_:]+): test", line)
        require(case, "unexpected libtest discovery output")
        names.append(case[1])
    require(names and sorted(names) == expected, "actual frozen test names differ")


def passed(data, names, parallel=False):
    # The binary just listed every name. Run it unfiltered and check the
    # terminal summary even when a test writes directly to the stdout stream.
    started = re.findall(rb"^test ([a-zA-Z0-9_:]+)(?: - should panic)? \.\.\.", data, re.MULTILINE)
    require(sorted(n.decode() for n in started) == names, "unexpected executed test names")
    count = len(names)
    summaries = [line for line in data.splitlines() if line.startswith(b"test result: ")]
    summary = (f"test result: ok. {count} passed; 0 failed; 0 ignored; "
               "0 measured; 0 filtered out;").encode()
    require(len(summaries) == 1 and summaries[0].startswith(summary), "incomplete frozen results")
    if parallel:
        # Parallel libtest reports completion in arbitrary order. Cross-check
        # its terminal success list, independent of direct child output.
        _, heading, tail = data.rpartition(b"\nsuccesses:\n")
        rows, marker, _ = tail.partition(b"\ntest result: ")
        actual = sorted(line for line in rows.splitlines() if line)
        require(heading and marker and actual == [b"    " + n.encode() for n in names],
                "unexpected parallel success list")


def check_reservation(plan):
    require(sorted(os.sched_getaffinity(0)) == plan["affinity"]
            and 1 <= plan["build_jobs"] <= len(plan["affinity"])
            and 1 <= plan["seed_test_threads"] <= len(plan["affinity"])
            and os.environ["CARGO_BUILD_JOBS"] == str(plan["build_jobs"])
            and os.environ["RUST_TEST_THREADS"] == os.environ["RAYON_NUM_THREADS"] == "1",
            "offline reservation changed")


def target_args(plan, mode, name):
    threads = plan["parallel_targets"].get(name, 1) if mode == "ordinary" else 1
    require(1 <= threads <= min(plan["seed_test_threads"], len(plan["suites"][mode][name])),
            "invalid frozen target limits")
    flags = [f"--test-threads={threads}", "--show-output", "--color", "never"] if threads > 1 else []
    return threads, flags


def target(plan, mode, binary):
    target_dir = Path(os.environ["CARGO_TARGET_DIR"])
    require(binary.is_absolute() and binary.resolve(strict=True) == binary
            and binary.parent == target_dir / "debug/deps" and binary.is_file(),
            "test must be built in the empty target")
    name, suffix = binary.name.rsplit("-", 1)
    names = plan["suites"][mode][name]
    require(re.fullmatch(r"[a-f0-9]+", suffix) and names, "unexpected Cargo test binary")
    receipt = Path(os.environ["HOME"]).parent / "evidence" / mode / f"{name}.json"
    require(not receipt.exists(), "duplicate frozen target")
    check_reservation(plan)
    threads, flags = target_args(plan, mode, name)
    before = digest(binary)
    listed(output(binary, "--list", "--format", "terse"), names)
    require(before == digest(binary), "test changed during discovery")
    argv = [str(binary), *flags]
    start = time.monotonic_ns()
    process = subprocess.run(argv, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    elapsed = time.monotonic_ns() - start
    sys.stdout.buffer.write(process.stdout)
    process.check_returncode()
    passed(process.stdout, names, parallel=threads > 1)
    require(before == digest(binary), "test changed during execution")
    save(receipt, {"names": names, "binary_sha256": before, "exit": process.returncode,
                   "threads": threads, "argv": argv, "elapsed_ns": elapsed})


def products(directory, mode, cargo):
    # A later feature build may replace target/debug/watt. Record each
    # individual command's product while those exact bytes are still present.
    feature = {"operator": "native-operator-profiles", "threads": "native-threads"}.get(mode)
    names = {cargo["package"]["name"]}
    if feature:
        companion, = [item["name"] for item in cargo["bin"]
                      if item.get("required-features") == [feature]]
        names.add(companion)
    result = {}
    for name in sorted(names):
        path = directory / name
        require(path.parent == directory and path.is_file() and path.resolve() == path
                and os.access(path, os.X_OK), "missing frozen product")
        result[name] = {"size": path.stat().st_size, "sha256": digest(path)}
    return result


def run(plan, pin):
    work = Path(os.environ["HOME"]).parent
    evidence = work / "evidence"
    identity = network(plan)
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        listener.listen(1)
        with socket.create_connection(listener.getsockname(), timeout=5):
            listener.accept()[0].close()
    probes = host_probes(Path(os.environ["HOME"]))
    for key in ("HOME", "CARGO_HOME", "CARGO_TARGET_DIR", "TMPDIR", "XDG_CACHE_HOME"):
        require(not any(Path(os.environ[key]).iterdir()), f"nonempty {key}")
    tools = {name: output(name, "--version") for name in ("cargo", "rustc", "git", "node", "cc")}
    channel = tomllib.loads(Path("rust-toolchain.toml").read_text())["toolchain"]["channel"]
    require(tools["rustc"].split()[:2] == ["rustc", channel] and tools["node"].startswith("v24."),
            "expected pinned Rust and Node.js 24")
    host = re.search(r"^host: ([\w-]+)$", output("rustc", "-vV"), re.MULTILINE)[1]
    require("linux" in host, "Linux host required")
    runner = "CARGO_TARGET_" + host.upper().replace("-", "_") + "_RUNNER"
    save(evidence / "platform.json", {**identity, **probes, **tools, "host": host, "kernel": os.uname().release,
         "affinity": sorted(os.sched_getaffinity(0)), "build_jobs": os.environ["CARGO_BUILD_JOBS"],
         "test_threads": os.environ["RUST_TEST_THREADS"], "rayon_threads": os.environ["RAYON_NUM_THREADS"]})
    cargo = tomllib.loads(Path("Cargo.toml").read_text())
    for mode, command in plan["commands"].items():
        check_reservation(plan)
        env = os.environ.copy()
        expected = plan["suites"].get(mode)
        if expected:
            (evidence / mode).mkdir()
            env[runner] = f"{sys.executable} -IB {Path(__file__).resolve()} {pin} {mode}"
        start = time.monotonic_ns()
        log = evidence / f"{mode}.log"
        with log.open("xb") as stream:
            process = subprocess.run(command, env=env, stdout=stream, stderr=subprocess.STDOUT)
        elapsed = time.monotonic_ns() - start
        record = {"command": command, "exit": process.returncode,
                  "elapsed_ns": elapsed, "log_sha256": digest(log)}
        if process.returncode == 0:
            record["products"] = products(Path(env["CARGO_TARGET_DIR"]) / "debug", mode, cargo)
        save(evidence / f"{mode}.json", record)
        process.check_returncode()
        require(network(plan) == identity, "isolation changed")
        if expected:
            require({p.name for p in (evidence / mode).iterdir()} == {f"{name}.json" for name in expected},
                    f"missing or extra frozen target in {mode}")


def main():
    data = (Path(os.environ["HOME"]).parent / "plan.json").read_bytes()
    require(hashlib.sha256(data).hexdigest() == sys.argv[1], "seed plan changed")
    plan = json.loads(data)
    if len(sys.argv) == 2:
        run(plan, sys.argv[1])
    elif len(sys.argv) == 4:
        target(plan, sys.argv[2], Path(sys.argv[3]))
    else:
        raise ValueError("unexpected test arguments or filters")


if __name__ == "__main__":
    main()
