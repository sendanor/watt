"""Linux host acceptance for four pre-authorized local WATT services.

Pass absolute paths for a sealed watt, policies A B C D, and an empty private
evidence directory, plus --wait-ms N. Reserve an exclusive verification
window on one idle v3 ledger. A builds long, B builds long or short, C runs
the short source tests, D queues a build and never runs. The optional
--barrier holds A with its own pidfd. Barrier times are not performance
samples. Allow for C, D and the barrier in the configured deadlines.
For --saved-test DIR, put sealed main.watt, cases.json, suite.wasm and
target.wasm in a private operator directory. Its provenance.json maps
each filename and compiler_sha256 to lowercase SHA-256 digests from the
preparation run. C's project must contain only copies of the two Wasms.
The default source route does not certify the saved-artifact workload.
With --natural --saved-test DIR use the same arguments but launch only A
and C. No stop or resume signals are used. Missing overlap is inconclusive.
With --worker-loss launch only A. Kill its PIDFD-verified CLI child, then
verify release, failed artifact isolation and recovery on the same service.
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


def pause(end, reason, delay=0.001):
    if interrupted:
        raise InterruptedError(interrupted[0])
    if now() >= end:
        raise TimeoutError(reason)
    if delay:
        sleep(delay)


def limits(k):
    a = cfg[k]["admission"]
    w = a["worker"]
    return sorted(w["cpus"]), w["memory_bytes"], w["disk_bytes"], a["host"]["tasks"]


def saved_fixture(directory):
    # This operator receipt is local evidence only. No path, digest or
    # authority from this directory is sent in the submission.
    owner = os.geteuid()
    mode = directory.stat()
    assert stat.S_ISDIR(mode.st_mode) and mode.st_uid == owner and not mode.st_mode & 0o077
    for c in cfg.values():
        for key in ("source", "scratch", "profiles", "output"):
            root = Path(c[key])
            assert not (root.is_relative_to(directory) or directory.is_relative_to(root))
    data = {}
    for name in ("provenance.json", "main.watt", "cases.json", "suite.wasm", "target.wasm"):
        path = directory / name
        m = path.lstat()
        assert stat.S_ISREG(m.st_mode) and m.st_nlink == 1 and m.st_uid == owner
        assert not m.st_mode & 0o077
        data[name] = path.read_bytes()
    receipt = data.pop("provenance.json")
    hashes = {name: hashlib.sha256(raw).hexdigest() for name, raw in data.items()}
    assert json.loads(receipt) == dict(hashes, compiler_sha256=pin)
    short = manifest["short"]
    source = data["main.watt"]
    assert len(source) == short["files"][0]["bytes"] == 367
    assert hashes["main.watt"] == short["files"][0]["sha256"]
    # Reviewed deterministic binaries. These pins cover the actual function
    # exports (test_main/test_add and main/add), not just an asserted report.
    cases = json.loads(data["cases.json"])
    assert hashes["suite.wasm"] == cases["suite_sha256"] == (
        "afb905dc2cbcfab04febbf2821c73e5952da6a29e710f8a3de21a8790f1e821d")
    assert hashes["target.wasm"] == cases["implementation_sha256"] == (
        "26d3bcd569dd2771e7164f29c4355fd0689197e73d94fa070b47343a14c8c439")
    expected = []
    for target, values, line, start, end, case_id in (
        ("main", [], 4, 117, 142, "d5c2928be0edf538918d37e396941cbbe10c7b689d27838c1bc15734d65b507f"),
        ("add", [20, 22], 7, 231, 262, "363fabbe7d207e152259be30159512af4be8236ad782b2cea2d5dcdecc625a33"),
    ):
        assert source[start:end] == source.splitlines()[line - 1].strip()
        expected.append(dict(export="test_" + target, id="case_" + case_id, target=target,
                             params=["i32"] * len(values), result="i32", args=values, expect=42,
                             span=dict(line=line, column=5, start=start, end=end)))
    assert cases["tests"] == expected
    # Match snapshot::seal for a sorted two-file closure. Encode byte lengths
    # as u64 little endian and file digests as binary, not hexadecimal text.
    entry = "suite.wasm"
    h = hashlib.sha256(b"watt-source-snapshot-v1\0")
    h.update(len(entry).to_bytes(8, "little") + entry.encode() + (2).to_bytes(8, "little"))
    files = []
    for name in (entry, "target.wasm"):
        size = len(data[name])
        h.update(len(name).to_bytes(8, "little") + name.encode())
        h.update(size.to_bytes(8, "little") + bytes.fromhex(hashes[name]))
        files.append(dict(name=name, bytes=size, sha256=hashes[name]))
    return dict(entry=entry, files=files, snapshot=h.hexdigest(), expected_stdout=short["expected_stdout"],
                sha256=hashes, provenance_sha256=hashlib.sha256(receipt).hexdigest(), cases=expected)


def check_source(k):
    root = Path(cfg[k]["source"])
    if k == "C" and saved:
        assert set(os.listdir(root)) == {"suite.wasm", "target.wasm"}
        assert all(p.lstat().st_nlink == 1 for p in root.iterdir())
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
        assert len({c[field] for c in cfg.values()}) == len(cfg), field
    for k, c in cfg.items():
        assert c["compiler_sha256"] == pin and c["grants"]["read"]
        assert c["grants"]["test" if k == "C" else "build"]
        root = control(c["source"])
        fixture = "long" if (root / "lib/work.watt").is_file() else "short"
        assert k not in "AC" or fixture == ("long" if k == "A" else "short")
        if k == "C" and saved:
            fixtures[k] = saved_fixture(saved)
            hashes = fixtures[k]["sha256"]
            assert c["immutable_source"] is True and c["grants"]["test"] is True
            assert c["saved_test"] == dict(suite="suite.wasm", suite_sha256=hashes["suite.wasm"],
                                           target="target.wasm", target_sha256=hashes["target.wasm"])
            event("saved-test", service=k, **fixtures[k])
        else:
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
    if worker_loss:
        return
    if natural:
        assert budget["jobs"] >= 2
    else:
        assert cfg["D"]["grants"]["cancel"] and budget["jobs"] >= 3
        assert limits("A")[0] == limits("B")[0]
    for k in ("C" if natural else "CD"):
        assert set(limits("A")[0]).isdisjoint(limits(k)[0])
    maximum = [budget[x] for x in ("memory_bytes", "disk_bytes", "tasks")]
    for k in cfg:
        assert all(0 < n <= cap for n, cap in zip(limits(k)[1:], maximum))
    for pair in (("AC",) if natural else ("AC", "BC", "AD")):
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
        assert int(ticket) == int(initial[12]) + order.index(k)
        assert active == str(int(state.isupper()))
        assert (list(map(int, cpus.split(","))), int(mem), int(disk), int(tasks)) == limits(k)
        roots = {("p", str(Path(cfg[k][d]) / jobs[k])) for d in ("scratch", "profiles")}
        roots.add((pin, str(cli)))
        if k == "C" and saved:
            for item in fixtures[k]["files"]:
                roots.add((item["sha256"], str(Path(cfg[k]["source"]) / item["name"])))
        assert len(resources) == len(roots)
        for resource in resources:
            mode, dev, ino, encoded = resource.split(":")
            path = Path(os.fsdecode(bytes.fromhex(encoded)))
            roots.remove((mode, str(path)))
            m = path.stat()
            assert (int(dev), int(ino)) == (m.st_dev, m.st_ino)


def spawn(k, tag, args, is_server=False, frames=None):
    global sequence
    sequence += 1
    key = f"{sequence:03d}-{k}-{tag}"
    env = os.environ.copy()
    if frames is not None:
        save(key + ".in", frames)
    if is_server or frames is not None:
        env.pop("WATT_BUILD_SOCKET", None)
    else:
        env["WATT_BUILD_SOCKET"] = cfg[k]["socket"]
    assert identity(cli) == seal
    stdin = subprocess.PIPE if is_server or frames is not None else subprocess.DEVNULL
    with (evidence / (key + ".out")).open("xb") as out, (evidence / (key + ".err")).open("xb") as err:
        proc = subprocess.Popen([cli, "build", *args], env=env, stdout=out, stderr=err,
                                start_new_session=True, stdin=stdin)
    children[key] = proc
    if frames is not None:
        # Send all three lines in one pipe write and immediately signal EOF.
        # Never wait for the MCP reply before observing the actual worker.
        with proc.stdin:
            written = os.write(proc.stdin.fileno(), frames)
            assert written == len(frames)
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


def live_long(phase):
    # A pidfd distinguishes the original process from a reused PID. Check
    # both the parent and the start ticks again before accepting overlap.
    pid, fd, ticks = workers["A"]
    try:
        mode, parent, start, cpu = state(pid)
    except (FileNotFoundError, ProcessLookupError) as err:
        raise RuntimeError(f"inconclusive: A gone at C {phase}") from err
    if mode in "TtZXx" or exited(fd):
        raise RuntimeError(f"inconclusive: A stopped or exited at C {phase}")
    observed = now()
    assert (parent, start) == (servers["A"].pid, ticks)
    event("A-live", phase=phase, observed_ns=observed, pid=pid, start_ticks=start, state=mode, cpu=cpu)


def observe(k, recovery=False):
    # Verify a post-exec direct child by pidfd, server PID, executable
    # identity of the already SHA-checked seal, argv and private job cwd.
    for pid in children_of(k):
        fd = os.pidfd_open(pid)
        try:
            proc = Path(f"/proc/{pid}")
            args = [str(cli), "test" if k == "C" else "build", "./main.watt", "--root", ".", "--no-cache"]
            if k == "C" and saved:
                args = [str(cli), "test", "./suite.wasm", "--target", "./target.wasm", "--no-cache"]
            elif k != "C":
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
            if k == "C" and natural:
                if exited(fd):
                    raise RuntimeError("inconclusive: lost live C during overlap check")
                live_long("start")
            else:
                assert not exited(fd)
                if k == "C":
                    assert not exited(workers["A"][1])
                    assert not barrier or state(workers["A"][0])[0] == "T"
            workers[k] = (pid, fd, ticks)
            fd = None
            layout = ("AC", 2) if natural else ("AbC", 3)
            if not recovery:
                snapshot("live-" + k, *{"A": ("A", 1), "C": layout, "B": ("B", 4)}[k])
            event("worker", service=k, job=job, pid=pid, parent=parent, start_ticks=ticks,
                  start_observed_ns=start, last_cpu=cpu, cpus=allowed, argv=args, compiler_sha256=pin)
            if k == "A" and (barrier or (worker_loss and not recovery)):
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
    if worker_loss:
        poll = select.poll()
        poll.register(fd, select.POLLIN)
    while not exited(fd):
        pause(end, f"{k} exit")
        if worker_loss:
            poll.poll(max(1, (end - now()) // 1_000_000))
    if natural and k == "C":
        live_long("exit")
    event("exit", service=k, pid=pid)
    while True:
        try:
            if state(pid)[2] != ticks:
                break
        except (FileNotFoundError, ProcessLookupError):
            break
        pause(end, f"{k} reap")
    if natural and k == "C":
        live_long("reap")
        # C's service can retire its lease as soon as the worker is
        # reaped. The exact active A claim must remain in either case.
        data = ledger.read_bytes()
        save("short-reaped.ledger", data)
        live = (evidence / "live-C.ledger").read_bytes()
        assert data in (live, b"".join(live.splitlines(keepends=True)[:2]))
        event("short-before-long", barrier=False, ledger_sha256=hashlib.sha256(data).hexdigest())
    event("reaped", service=k, pid=pid)


MCP_VERSION = "2025-11-25"


def mcp_submit():
    frames = [
        dict(id=0, method="initialize", params=dict(protocolVersion=MCP_VERSION, capabilities={},
             clientInfo=dict(name="watt-acceptance", version="1"))),
        dict(method="notifications/initialized"),
        dict(id=1, method="tools/call", params=dict(name="build_submit",
             arguments=dict(source=fixtures["C"]["entry"], recipe="test"))),
    ]
    return b"".join(json.dumps(dict(jsonrpc="2.0", **f)).encode() + b"\n" for f in frames)


def mcp_reply(raw):
    assert raw.endswith(b"\n")
    hello, reply = [json.loads(line) for line in raw.splitlines()]
    for number, row in enumerate((hello, reply)):
        assert row["jsonrpc"] == "2.0" and row["id"] == number and "error" not in row
    info = hello["result"]
    assert info["protocolVersion"] == MCP_VERSION and info["capabilities"] == {"tools": {}}
    assert info["serverInfo"]["name"] == "watt-build" and info["serverInfo"]["version"]
    result = reply["result"]
    assert result["isError"] is False
    text, = result["content"]
    assert text["type"] == "text" and json.loads(text["text"]) == result["structuredContent"]
    return result["structuredContent"]


def call(k, *args, code=0, declined=False, recovery=False):
    if interrupted:
        raise InterruptedError(interrupted[0])
    started = now()
    end = started + timeout
    via_mcp = short_mcp and k == "C" and args[0] == "submit"
    if via_mcp:
        key, p = spawn(k, "mcp-submit", ["mcp", "--socket", cfg[k]["socket"]], frames=mcp_submit())
    else:
        key, p = spawn(k, "-".join(args[:2]) if args[0] == "artifact" else args[0], [*args, "--json"])
    # Watch the actual child concurrently with the acknowledgement, which
    # can reach the driver after a small build has already started.
    if args[0] == "submit" and k in "AC":
        short = k == "C" and saved
        hot_until = 0
        while k not in workers:
            try:
                seen = observe(k, recovery=recovery)
            except (ProcessLookupError, FileNotFoundError) as err:
                if short:
                    raise RuntimeError("inconclusive: lost direct C observation") from err
                raise
            if seen is not None:
                assert seen < end
                event("dispatch", service=k, delay_ns=seen-started)
                break
            if p.poll() not in (0, None):
                break
            if short and p.returncode == 0:
                # The worker materializes input after the potentially slow
                # compiler pin check. Poll tightly for at most 50 ms then.
                if not hot_until and any(Path(cfg[k]["scratch"]).glob("*/input")):
                    hot_until = now() + 50_000_000
                pause(end, "inconclusive: no live C worker observed", 0 if now() < hot_until else 0.00025)
            else:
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
    if declined:
        assert p.returncode == 1, (key, p.returncode)
        assert (evidence / (key + ".out")).read_bytes() == b""
        assert (evidence / (key + ".err")).read_bytes() == (
            b"error: build operation declined\n"
            b"Check WATT_BUILD_SOCKET, your grant and the job identifier.\n"
        )
        return None
    assert p.returncode == code, (key, p.returncode)
    assert not (evidence / (key + ".err")).stat().st_size, key
    raw = (evidence / (key + ".out")).read_bytes()
    return mcp_reply(raw) if via_mcp else json.loads(raw)


def submit(k, recovery=False):
    recipe = "test" if k == "C" else "build"
    entry = fixtures[k]["entry"]
    answer = call(k, "submit", "--source", entry, "--recipe", recipe, recovery=recovery)
    item = answer["identity"]
    assert answer["op"] == "submit" and item["recipe"] == recipe.title()
    assert item["entry"] == entry and item["compiler_sha256"] == pin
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
        if not worker_loss:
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


def exercise_worker_loss():
    global stopped
    k = "A"
    submit(k)
    status(k, "Running")
    lost = jobs[k]
    receipt = receipts[k]
    pid, fd, ticks = workers[k]
    server = servers[k]
    assert state(pid)[:3] == ("T", server.pid, ticks) and not exited(fd)
    assert identity(Path(f"/proc/{pid}/exe")) == seal
    assert not os.path.lexists(Path(cfg[k]["scratch"]) / lost / "result.wasm")
    signal.pidfd_send_signal(fd, signal.SIGKILL)
    stopped = False
    event("worker-killed", service=k, job=lost, pid=pid, start_ticks=ticks)
    reap(k)

    end = now() + timeout
    while True:
        row = call(k, "status", "--job", lost)
        assert row["op"] == "status" and row["job"] == lost
        assert row["project"] == cfg[k]["project"] and row["worker"] == "local"
        if row["status"] == "Failed":
            break
        assert row["status"] == "Running", row
        pause(end, "worker loss settlement")
    result = call(k, "result", "--job", lost, code=1)["receipt"]
    assert result["identity"] == receipt and result["status"] == "Failed"
    assert result["exit_code"] is None and result["error"] == "build worker failure"
    assert call(k, "artifact", "list", "--job", lost) == []
    get_lost = ("artifact", "get", "--job", lost, "--artifact", "module.wasm",
                "--offset", "0", "--length", "8")
    call(k, *get_lost, declined=True)
    audit = Path(cfg[k]["profiles"]) / lost / "worker-error.json"
    assert stat.S_ISREG(audit.lstat().st_mode) and stat.S_IMODE(audit.lstat().st_mode) == 0o600
    raw = audit.read_bytes()
    record = json.loads(raw)
    assert record["event"] == "worker_failure" and record["job"] == lost
    assert record["reaped_or_not_started"] is True
    assert "WATT job terminated without an exit code" in record["causes"]
    save("lost-worker.audit.json", raw)
    assert server.poll() is None and not children_of(k)
    assert not any(Path(cfg[k]["scratch"]).iterdir())
    assert not any(Path(cfg[k]["output"]).iterdir())
    snapshot("loss-released", "", 1)

    os.close(fd)
    del workers[k], jobs[k], receipts[k]
    submit(k, recovery=True)
    assert jobs[k] != lost and receipts[k]["snapshot"] == receipt["snapshot"]
    finish(k)
    call(k, *get_lost, declined=True)
    assert server.poll() is None
    snapshot("idle", "", 2)
    event("worker-loss-recovered", lost=lost, recovery=jobs[k], server_pid=server.pid)


def exercise():
    event("parameters", short_mcp=short_mcp, natural=natural, barrier=barrier,
          worker_loss=worker_loss, wait_ms=args.wait_ms, compiler_sha256=pin)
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
    if worker_loss:
        exercise_worker_loss()
        return
    submit("A")
    if natural:
        # submit(A) has witnessed its worker exec. Start C immediately.
        # Receipt and artifact checks can take longer than either worker.
        submit("C")
        reap("C")
        finish("C", reaped=True)
        # A usable result requires the matching receipt, listing and
        # complete verified output while A is still executing.
        live_long("verified-output")
        event("short-available", job=jobs["C"], sha256=digest(evidence / "C.stdout"))
        reap("A")
        finish("A", reaped=True)
        snapshot("idle", "", 2)
        return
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
    if saved:
        assert saved_fixture(saved) == fixtures["C"]
    if worker_loss:
        # Rebuild against the same immutable manifest after the service has
        # drained. Use the actual host settings sealed in the job receipt.
        reference = evidence / "A.reference.wasm"
        request = receipts["A"]
        env = dict(RAYON_NUM_THREADS="1", TMPDIR=str(evidence))
        env.update({key: str(value) for key, value in request["host_limits"].items()})
        assert identity(cli) == seal
        out = subprocess.run(
            [cli, "build", "./" + request["entry"], "--root", ".", "--no-cache", "-o", reference],
            cwd=cfg["A"]["source"], env=env, capture_output=True, timeout=args.wait_ms / 1000,
        )
        save("A.reference.out", out.stdout)
        save("A.reference.err", out.stderr)
        event("reference-exit", status=out.returncode)
        assert out.returncode == 0 and out.stdout == b""
        assert out.stderr == b"build cache: bypass (disabled)\n"
        assert reference.read_bytes() == (evidence / "A.module.wasm").read_bytes()
        event("recovery-reference", compiler_sha256=pin, sha256=digest(reference))
    # Independent correctness outside the overlap interval, using only
    # artifacts from these fixed inputs and the same sealed executable.
    for k in ("A" if natural or worker_loss else "AB"):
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
    event("pass", jobs=jobs, natural=natural, barrier=barrier, worker_loss=worker_loss,
          saved_test=bool(saved), compiler_sha256=pin)
    if worker_loss:
        print("PASS owned CLI child lost and reaped, no failed output, same service recovered")
    elif natural:
        print("PASS natural saved test C completed and reaped while A was live, both reaped")
    else:
        print(f"PASS barrier={barrier}, C completed before A, D cancelled, B followed A, all reaped")


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("run acceptance with Python assertions enabled")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cli", type=control)
    parser.add_argument("configs", type=control, nargs=4, metavar="POLICY")
    parser.add_argument("evidence", type=control)
    parser.add_argument("--wait-ms", type=int, required=True)
    parser.add_argument("--saved-test", type=control, metavar="DIR", help="verify precompiled short tests")
    parser.add_argument("--natural", action="store_true", help="run only A and saved C without a barrier")
    parser.add_argument("--short-mcp", action="store_true", help="submit only natural C through MCP stdio")
    parser.add_argument("--barrier", action="store_true", help="hold A during the correctness exercise")
    parser.add_argument("--worker-loss", action="store_true", help="verify recovery after losing only A's CLI child")
    args = parser.parse_args()
    barrier, saved, natural, worker_loss = args.barrier, args.saved_test, args.natural, args.worker_loss
    if worker_loss and (barrier or natural or args.short_mcp or saved):
        parser.error("--worker-loss runs A only and excludes --barrier, --natural, --short-mcp and --saved-test")
    if natural and (barrier or not saved):
        parser.error("--natural requires --saved-test and excludes --barrier")
    short_mcp = args.short_mcp
    if short_mcp and not natural:
        parser.error("--short-mcp requires --natural")
    order = "A" if worker_loss else ("AC" if natural else "ABCD")
    manifest = json.loads(Path(__file__).with_name("scheduler").joinpath("manifest.json").read_bytes())["projects"]
    fixtures = {}
    cli, evidence = args.cli, args.evidence
    assert evidence.is_dir() and evidence.stat().st_uid == os.geteuid()
    assert stat.S_IMODE(evidence.stat().st_mode) == 0o700 and not any(evidence.iterdir())
    assert args.wait_ms > 0 and hasattr(signal, "pidfd_send_signal") and hasattr(os, "pidfd_open")
    os.umask(0o077)
    timeout = args.wait_ms * 1_000_000
    paths = dict(zip("ABCD", args.configs))
    cfg = {k: json.loads(paths[k].read_bytes()) for k in order}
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
