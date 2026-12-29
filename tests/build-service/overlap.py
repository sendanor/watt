"""Linux host acceptance for four pre-authorized local WATT services.

Pass absolute paths for a sealed watt, policies A B C D, and an empty private
evidence directory, plus --wait-ms N. Reserve an exclusive verification
window on one idle v3 ledger. A builds long, B builds long or short, C runs
the short source tests, D queues a build and never runs. The optional
--barrier holds A with its own pidfd. Barrier times are not performance
samples. Allow for C, D and the barrier in the configured deadlines.
This source test does not certify the separate saved-artifact workload.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import select
import signal
import stat
import subprocess
from time import monotonic_ns as now, sleep


def digest(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def identity(path):
    m = path.stat()
    return m.st_dev, m.st_ino, m.st_size, m.st_mtime_ns, m.st_ctime_ns


def control(path):
    path = Path(path)
    if not path.is_absolute() or path.resolve(strict=True) != path:
        raise ValueError(f"expected canonical absolute path: {path}")
    return path


def save(name, raw):
    target = evidence / name
    temp = target.with_suffix(target.suffix + ".tmp")
    with temp.open("xb") as f:
        f.write(raw)
    temp.rename(target)


def event(kind, **fields):
    with (evidence / "events.jsonl").open("a") as out:
        print(json.dumps(dict(mono_ns=now(), event=kind, **fields)), file=out)


def pause(end, reason):
    if interrupted:
        raise InterruptedError(interrupted[0])
    if now() >= end:
        raise TimeoutError(reason)
    sleep(0.001)


def limits(k):
    a = cfg[k]["admission"]
    w = a["worker"]
    return sorted(w["cpus"]), w["memory_bytes"], w["disk_bytes"], a["host"]["tasks"]


def check_source(k):
    root = Path(cfg[k]["source"])
    for item in fixtures[k]["files"]:
        path = root / item["name"]
        assert path.resolve(strict=True) == path and path.is_file()
        assert path.stat().st_size == item["bytes"] and digest(path) == item["sha256"]


def check_policies():
    assert not cli.stat().st_mode & 0o222 and cli.is_file() and os.access(cli, os.X_OK)
    with cli.open("rb") as f:
        assert f.read(4) == b"\x7fELF"
    assert identity(cli) == seal
    for field in ("project", "source", "scratch", "output", "profiles", "socket"):
        assert len({c[field] for c in cfg.values()}) == 4, field
    for k, c in cfg.items():
        assert c["compiler_sha256"] == pin and c["grants"]["read"]
        assert c["grants"]["test" if k == "C" else "build"]
        root = control(c["source"])
        fixture = "long" if (root / "lib/work.watt").is_file() else "short"
        assert k not in "AC" or fixture == ("long" if k == "A" else "short")
        fixtures[k] = manifest[fixture]
        check_source(k)
        assert c["socket"].startswith("/") and not os.path.lexists(c["socket"])
        for field in ("output", "scratch", "profiles"):
            root = control(c[field])
            assert not any(root.iterdir()) and not evidence.is_relative_to(root)
        assert not evidence.is_relative_to(Path(c["source"]))
        for key in ("ledger", "epoch", "budget"):
            assert c["admission"][key] == admission[key]
        event("policy", service=k, sha256=digest(paths[k]), reservation=limits(k))
    assert cfg["D"]["grants"]["cancel"] and budget["jobs"] >= 3
    assert limits("A")[0] == limits("B")[0]
    for k in "CD":
        assert set(limits("A")[0]).isdisjoint(limits(k)[0])
    maximum = [budget[x] for x in ("memory_bytes", "disk_bytes", "tasks")]
    for k in cfg:
        assert all(0 < n <= cap for n, cap in zip(limits(k)[1:], maximum))
    for pair in ("AC", "BC", "AD"):
        total = [a + b for a, b in zip(limits(pair[0])[1:], limits(pair[1])[1:])]
        assert all(n <= cap for n, cap in zip(total, maximum)) == (pair != "AD"), pair
        event("aggregate", pair=pair, requested=total, capacity=maximum)


def snapshot(name, expected, count):
    # The ledger is published by rename. Read exactly one opened version,
    # including the header and every claim, and keep it before assertions.
    data = ledger.read_bytes()
    observed = now()
    save(name + ".ledger", data)
    event("ledger", name=name, observed_ns=observed, sha256=hashlib.sha256(data).hexdigest())
    head, *rows = data.decode("ascii").splitlines()
    fields = head.split("\t")
    assert len(fields) == 13 and fields[0] == "watt-admission-v3"
    assert fields[3] == admission["epoch"]
    assert fields[7] == ",".join(map(str, sorted(budget["cpus"])))
    assert list(map(int, fields[8:12])) == [budget[n] for n in ("memory_bytes", "disk_bytes", "tasks", "jobs")]
    if not count:
        initial[:] = fields
    assert fields[:12] == initial[:12] and int(fields[12]) == int(initial[12]) + count
    assert len(rows) == len(expected), (name, rows)
    # Upper case denotes active leases and lower case pending tickets.
    for state, row in zip(expected, rows):
        k = state.upper()
        ticket, active, cpus, mem, disk, tasks, *resources = row.split("\t")
        assert int(ticket) == int(initial[12]) + "ABCD".index(k)
        assert active == str(int(state.isupper()))
        assert (list(map(int, cpus.split(","))), int(mem), int(disk), int(tasks)) == limits(k)
        roots = {("p", str(Path(cfg[k][d]) / jobs[k])) for d in ("scratch", "profiles")}
        roots.add((pin, str(cli)))
        assert len(resources) == len(roots)
        for resource in resources:
            mode, dev, ino, encoded = resource.split(":")
            path = Path(os.fsdecode(bytes.fromhex(encoded)))
            roots.remove((mode, str(path)))
            m = path.stat()
            assert (int(dev), int(ino)) == (m.st_dev, m.st_ino)


def spawn(k, tag, args, is_server=False):
    global sequence
    sequence += 1
    key = f"{sequence:03d}-{k}-{tag}"
    env = os.environ.copy()
    if is_server:
        env.pop("WATT_BUILD_SOCKET", None)
    else:
        env["WATT_BUILD_SOCKET"] = cfg[k]["socket"]
    assert identity(cli) == seal
    with (evidence / (key + ".out")).open("xb") as out, (evidence / (key + ".err")).open("xb") as err:
        proc = subprocess.Popen([cli, "build", *args], env=env, stdout=out, stderr=err,
                                start_new_session=True, stdin=subprocess.PIPE if is_server else subprocess.DEVNULL)
    children[key] = proc
    if is_server:
        servers[k] = proc
    event("spawn", key=key, pid=proc.pid, args=args, cpus=sorted(os.sched_getaffinity(proc.pid)) if is_server else None)
    return key, proc


def children_of(k):
    # The CLI spawns workers from non-leader threads. Never enumerate
    # processes outside the four direct service families.
    root = Path("/proc") / str(servers[k].pid) / "task"
    found = set()
    for task in root.iterdir():
        try:
            found.update(map(int, (task / "children").read_text().split()))
        except ProcessLookupError:
            pass
        except FileNotFoundError:
            pass
    return found


def state(pid):
    fields = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
    return fields[0], int(fields[1]), int(fields[19]), int(fields[36])


def exited(fd):
    poll = select.poll()
    poll.register(fd, select.POLLIN)
    return bool(poll.poll(0))


def observe(k):
    # Verify a post-exec direct child by pidfd, server PID, executable
    # identity of the already SHA-checked seal, argv and private job cwd.
    for pid in children_of(k):
        fd = os.pidfd_open(pid)
        try:
            proc = Path(f"/proc/{pid}")
            args = [str(cli), "test" if k == "C" else "build", "./main.watt", "--root", ".", "--no-cache"]
            if k != "C":
                args.extend(["-o", "../result.wasm"])
            if (proc / "cmdline").read_bytes() != b"\0".join(map(os.fsencode, args)) + b"\0":
                continue  # Still between fork and exec.
            start = now()
            _, parent, ticks, cpu = state(pid)
            cwd = (proc / "cwd").readlink()
            job = cwd.parent.name
            assert parent == servers[k].pid and servers[k].poll() is None
            assert cwd == Path(cfg[k]["scratch"]) / job / "input"
            assert jobs.setdefault(k, job) == job
            assert identity(proc / "exe") == seal
            allowed = sorted(os.sched_getaffinity(pid))
            assert allowed == limits(k)[0], (k, allowed)
            assert not exited(fd)
            workers[k] = (pid, fd, ticks)
            fd = None
            snapshot("live-" + k, *{"A": ("A", 1), "C": ("AbC", 3), "B": ("B", 4)}[k])
            event("worker", service=k, job=job, pid=pid, parent=parent, start_ticks=ticks,
                  start_observed_ns=start, last_cpu=cpu, cpus=allowed, argv=args, compiler_sha256=pin)
            if k == "A" and barrier:
                hold()
            return start
        finally:
            if fd is not None:
                os.close(fd)
    return None


def hold():
    global stopped
    pid, fd, ticks = workers["A"]
    assert state(pid)[1:3] == (servers["A"].pid, ticks)
    assert identity(Path(f"/proc/{pid}/exe")) == seal and not exited(fd)
    result = Path(cfg["A"]["scratch"]) / jobs["A"] / "result.wasm"
    assert not os.path.lexists(result)
    signal.pidfd_send_signal(fd, signal.SIGSTOP)
    stopped = True
    end = now() + timeout
    while state(pid)[0] != "T":
        pause(end, "A stop")
    assert not os.path.lexists(result)
    event("stopped", pid=pid, excluded_from_timing=True)


def resume():
    global stopped
    if stopped:
        fd = workers["A"][1]
        if not exited(fd):
            signal.pidfd_send_signal(fd, signal.SIGCONT)
        stopped = False
        event("continued", pid=workers["A"][0])


def reap(k):
    pid, fd, ticks = workers[k]
    end = now() + timeout
    while not exited(fd):
        pause(end, f"{k} exit")
    event("exit", service=k, pid=pid)
    while True:
        try:
            if state(pid)[2] != ticks:
                break
        except (FileNotFoundError, ProcessLookupError):
            break
        pause(end, f"{k} reap")
    event("reaped", service=k, pid=pid)


def call(k, *args, code=0):
    if interrupted:
        raise InterruptedError(interrupted[0])
    started = now()
    end = started + timeout
    key, p = spawn(k, "-".join(args[:2]) if args[0] == "artifact" else args[0], [*args, "--json"])
    # Watch the actual child concurrently with the acknowledgement, which
    # can reach the driver after a small build has already started.
    if args[0] == "submit" and k in "AC":
        while k not in workers:
            seen = observe(k)
            if seen is not None:
                assert seen < end
                event("dispatch", service=k, delay_ns=seen-started)
                break
            if p.poll() not in (0, None):
                break
            pause(end, key)
    while p.poll() is None:
        pause(end, key)
    event("reply", key=key, status=p.returncode, elapsed_ns=now()-started)
    if args[0] == "cancel" and p.returncode == 1:
        # A concurrent admission tick can hold the ledger gate. Never
        # resubmit the cancellation. The terminal checks must still pass.
        assert (evidence / (key + ".out")).read_bytes() == b""
        assert (evidence / (key + ".err")).read_bytes() == (
            b"error: Cancellation outcome uncertain. Host reservation release unconfirmed. Check job status.\n"
            b"Cancellation unconfirmed. Check the job with 'watt build status --job ID'.\n"
        )
        return None
    assert p.returncode == code, (key, p.returncode)
    assert not (evidence / (key + ".err")).stat().st_size, key
    return json.loads((evidence / (key + ".out")).read_bytes())


def submit(k):
    recipe = "test" if k == "C" else "build"
    answer = call(k, "submit", "--source", "main.watt", "--recipe", recipe)
    item = answer["identity"]
    assert answer["op"] == "submit" and item["recipe"] == recipe.title()
    assert item["entry"] == "main.watt" and item["compiler_sha256"] == pin
    assert item["project"] == cfg[k]["project"] and item["snapshot"] == fixtures[k]["snapshot"]
    job = item["job"]
    assert job and job == Path(job).name and job not in (".", "..")
    assert jobs.setdefault(k, job) == job
    receipts[k] = item


def status(k, *wanted):
    row = call(k, "status", "--job", jobs[k])
    assert row["op"] == "status" and row["job"] == jobs[k], row
    assert row["project"] == cfg[k]["project"] and row["worker"] == "local"
    if row["status"] == "Failed":
        # A terminal status alone loses the cause on supervisor EOF. Read
        # this job's private receipt and any authorized stderr before drain.
        result = call(k, "result", "--job", jobs[k], code=1)["receipt"]
        assert result["identity"] == receipts[k] and result["status"] == "Failed"
        listing = call(k, "artifact", "list", "--job", jobs[k])
        for item in listing:
            if item["name"] == "stderr":
                fetch(k, item)
        event("failure", service=k, job=jobs[k], exit_code=result["exit_code"])
        raise AssertionError(f"{k} failed; see private result and artifact records")
    assert row["status"] in wanted, row
    if row["status"] == "Queued":
        assert not children_of(k) and row["queued_for"] is not None
        for field in ("scratch", "profiles"):
            assert not any((Path(cfg[k][field]) / jobs[k]).iterdir())
    event("status", service=k, job=jobs[k], status=row["status"], queued_for=row["queued_for"])
    return row["status"]


def products(k, listing):
    expected = "stdout" if k == "C" else "module.wasm"
    names = {item["name"] for item in listing}
    assert len(names) == len(listing) and expected in names and names <= {expected,"stderr"}
    for item in listing:
        fetch(k, item)


def fetch(k, item):
    name, size = item["name"], item["length"]
    assert item["media_type"] == ("application/wasm" if name == "module.wasm" else "application/octet-stream")
    assert 0 < size <= cfg[k]["limits"]["output_bytes"]
    block = min(65536, (cfg[k]["transport"]["message_bytes"] - 1024) // 4)
    assert block > 0
    data = bytearray()
    while len(data) < size:
        row = call(k, "artifact", "get", "--job", jobs[k], "--artifact", name,
                   "--offset", str(len(data)), "--length", str(block))
        assert row["job"] == jobs[k] and row["offset"] == len(data) and row["artifact"] == item
        assert len(row["bytes"]) == min(block, size - len(data))
        data.extend(row["bytes"])
    assert hashlib.sha256(data).hexdigest() == item["sha256"]
    if name == "module.wasm":
        assert len(data) > 8 and data.startswith(b"\0asm\x01\0\0\0")
    elif name == "stdout":
        assert data == fixtures[k]["expected_stdout"].encode()
    save(k + "." + name, data)
    event("artifact", service=k, **item)


def finish(k, reaped=False):
    cancelled = k == "D"
    if not cancelled and not reaped:
        reap(k)
    outcome = "Cancelled" if cancelled else "Succeeded"
    end = now() + timeout
    while status(k, outcome, "Queued" if cancelled else "Running") != outcome:
        pause(end, "terminal " + k)
        sleep(0.08)
    result = call(k, "result", "--job", jobs[k], code=int(cancelled))["receipt"]
    assert result["identity"] == receipts[k] and result["status"] == outcome
    assert result["exit_code"] == (None if cancelled else 0) and result["error"] is None
    if k in "BD":
        assert any(result["queued_for"].values())
    listing = call(k, "artifact", "list", "--job", jobs[k])
    folder = Path(cfg[k]["profiles"]) / jobs[k]
    assert not any(Path(cfg[k]["scratch"]).iterdir()) and not children_of(k)
    if cancelled:
        assert listing == [] and not folder.exists()
        return
    products(k, listing)
    files = []
    for path in sorted(folder.iterdir()):
        assert stat.S_ISREG(path.lstat().st_mode)
        files.append(dict(name=path.name, bytes=path.stat().st_size, sha256=digest(path)))
    event("profiles", service=k, job=jobs[k], files=files)


def exercise():
    event("parameters", barrier=barrier, wait_ms=args.wait_ms, compiler_sha256=pin)
    check_policies()
    snapshot("before", "", 0)
    for k in cfg:
        spawn(k, "serve", ["serve", "--config", str(paths[k])], True)
        end = now() + timeout
        while True:
            assert servers[k].poll() is None, f"{k} startup failed"
            try:
                mode = Path(cfg[k]["socket"]).lstat().st_mode
                if stat.S_ISSOCK(mode) and stat.S_IMODE(mode) == 0o600:
                    break
            except FileNotFoundError:
                pass
            pause(end, k + " socket")
        event("ready", service=k, pid=servers[k].pid)
    submit("A")
    status("A", "Running")
    submit("B")
    status("B", "Queued")
    snapshot("queued", "Ab", 2)
    submit("C")
    finish("C")
    assert not exited(workers["A"][1])
    event("short-before-long", barrier=barrier)
    snapshot("short-finished", "Ab", 3)
    submit("D")
    status("D", "Queued")
    snapshot("aggregate", "Abd", 4)
    cancel = call("D", "cancel", "--job", jobs["D"])
    if cancel is not None:
        assert cancel["status"] == "Cancelled" and cancel["job"] == jobs["D"]
    finish("D")
    snapshot("cancelled", "Ab", 4)
    status("A", "Running")
    status("B", "Queued")
    assert not exited(workers["A"][1])
    assert not barrier or state(workers["A"][0])[0] == "T"
    resume()
    reap("A")
    end = now() + timeout
    while observe("B") is None:
        pause(end, "B dispatch")
    assert exited(workers["A"][1]), "B started before A exited"
    finish("A", reaped=True)
    finish("B")
    snapshot("idle", "", 4)


def shutdown():
    try:
        resume()
    finally:
        for p in servers.values():
            p.stdin.close()
        # EOF requests orderly service shutdown, even on an assertion
        # failure. Never signal other processes or retire a lease manually.
        for p in children.values():
            p.wait()
        for key, p in children.items():
            if key.endswith("-serve"):
                event("drained", key=key, pid=p.pid, status=p.returncode)
        for k, (pid, fd, _) in workers.items():
            event("after-drain", service=k, pid=pid, exited=exited(fd))
            os.close(fd)
        if ledger.is_file():
            save("after.ledger", ledger.read_bytes())


def main():
    try:
        exercise()
    except BaseException as exc:
        event("aborted", reason=repr(exc), signals=interrupted)
        if ledger.is_file():
            save("aborted.ledger", ledger.read_bytes())
        raise
    finally:
        shutdown()
    for k, server in servers.items():
        assert server.returncode == 0 and not os.path.lexists(cfg[k]["socket"])
        assert not any(Path(cfg[k]["scratch"]).iterdir())
        assert not any(Path(cfg[k]["output"]).iterdir())
    assert (evidence/"after.ledger").read_bytes() == (evidence/"idle.ledger").read_bytes()
    assert not interrupted
    for k in cfg:
        check_source(k)
    # Independent correctness outside the overlap interval, using only
    # artifacts from these fixed inputs and the same sealed executable.
    for k in "AB":
        path = evidence / (k + ".module.wasm")
        assert identity(cli) == seal
        env = os.environ.copy()
        env.pop("WATT_BUILD_SOCKET", None)
        out = subprocess.run([cli, "run", path], capture_output=True, env=env, timeout=args.wait_ms / 1000)
        save(k + ".run.out", out.stdout)
        save(k + ".run.err", out.stderr)
        event("verified-run", service=k, status=out.returncode)
        assert out.returncode == 0 and not out.stderr
        assert out.stdout == (b"4096\n" if fixtures[k] is manifest["long"] else b"42\n")
    event("pass", jobs=jobs, barrier=barrier, compiler_sha256=pin)
    print(f"PASS barrier={barrier}, C completed before A, D cancelled, B followed A, all reaped")


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("run acceptance with Python assertions enabled")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cli", type=control)
    parser.add_argument("configs", type=control, nargs=4, metavar="POLICY")
    parser.add_argument("evidence", type=control)
    parser.add_argument("--wait-ms", type=int, required=True)
    parser.add_argument("--barrier", action="store_true", help="hold A during the correctness exercise")
    args = parser.parse_args()
    barrier = args.barrier
    manifest = json.loads(Path(__file__).with_name("scheduler").joinpath("manifest.json").read_bytes())["projects"]
    fixtures = {}
    cli, evidence = args.cli, args.evidence
    assert evidence.is_dir() and evidence.stat().st_uid == os.geteuid()
    assert stat.S_IMODE(evidence.stat().st_mode) == 0o700 and not any(evidence.iterdir())
    assert args.wait_ms > 0 and hasattr(signal, "pidfd_send_signal") and hasattr(os, "pidfd_open")
    os.umask(0o077)
    timeout = args.wait_ms * 1_000_000
    paths = dict(zip("ABCD", args.configs))
    cfg = {k: json.loads(path.read_bytes()) for k, path in paths.items()}
    admission = cfg["A"]["admission"]
    budget = admission["budget"]
    ledger = control(admission["ledger"]) / "ledger"
    seal, pin = identity(cli), digest(cli)
    initial, interrupted = [], []
    servers, children, jobs, receipts, workers = {}, {}, {}, {}, {}
    sequence, stopped = 0, False
    for sig in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
        signal.signal(sig, lambda number, frame: interrupted.append(number))
    main()
