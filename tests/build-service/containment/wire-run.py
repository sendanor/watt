"""One private SSH stdio trial. The approved launcher owns SSH, pins the host
key and both endpoints, excludes writers, budgets both supervisors and checks
both exits. Connect client stdout to worker stdin, worker stdout to client
stdin, capture stderr separately and use binary pipes without a terminal.

WATT_WIRE_SECONDS bounds each side. The worker also requires WATT_WIRE_PROOF=1
and the operator-held host lock on fd 9.
Use client PERMIT ARCH locally, worker ABSOLUTE_LIBTEST LIBTEST_SHA256 remotely.
Worker cwd holds an operator-prepared V1 permit, CLI, input, work, profiles,
output and admission.json (the ordinary admission object, existing idle epoch).
No peer may supply files, commands, policy or resources.
"""
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import select
import signal
import socket
import subprocess
import sys
import time

CASE = "reserved_wire_authorized_session"
BASE = Path.cwd()
CLI = BASE / "watt"
FIXTURE = Path(__file__).parent.parent / "scheduler" / "manifest.json"


def record(stage, **fields):
    print(json.dumps(dict(stage=stage, ns=time.monotonic_ns(), **fields)), file=sys.stderr, flush=True)


def digest(data):
    return hashlib.sha256(data).hexdigest()


def line(pipe):
    raw = pipe.readline(4097)
    assert len(raw) <= 4096 and raw.endswith(b"\n"), "invalid or absent V1 frame"
    return raw


def send(raw):
    sys.stdout.buffer.write(raw)
    sys.stdout.buffer.flush()


class Witness:
    """Only direct children of the approved libtest are eligible."""

    def __init__(self, pin):
        self.pin = pin
        self.admission = json.loads(Path("admission.json").read_bytes())
        self.ledger = Path(self.admission["ledger"]) / "ledger"
        header, = self.ledger.read_text().splitlines()
        self.head, ticket = header.rsplit("\t", 1)
        self.ticket = int(ticket)
        fields = header.split("\t")
        assert fields[0] == "watt-admission-v3" and fields[3] == self.admission["epoch"]
        self.jobs = []
        self.idle("before")

    def snapshot(self, name):
        data = self.ledger.read_bytes()
        with open(name + ".ledger", "xb") as f:
            f.write(data)
        record(name, ledger=digest(data))
        return data.decode("ascii").splitlines()

    def expected(self):
        return f"{self.head}\t{self.ticket + len(self.jobs)}"

    def idle(self, phase):
        assert self.snapshot(phase) == [self.expected()]
        assert not any(Path("work").iterdir()) and not any(Path("output").iterdir())
        assert sorted(Path("profiles").iterdir()) == sorted(Path("profiles") / j for j in self.jobs)
        for job in self.jobs:
            folder = Path("profiles") / job
            # Require positive cancellation evidence even for the disconnected
            # job. This host-only diagnostic is never a retrievable artifact.
            audit, = folder.iterdir()
            assert not folder.is_symlink() and audit.name == "worker-error.json"
            assert not audit.is_symlink() and audit.is_file()
            detail = json.loads(audit.read_bytes())
            assert detail["event"] == "worker_failure" and detail["job"] == job
            assert detail["reaped_or_not_started"] is True and detail["causes"][-1] == "WATT job cancelled"
        if self.jobs:
            assert self.poll.poll(0) and not self.proc.exists(), "compiler not reaped"
            os.close(self.fd)

    def verify_live(self, phase):
        stat = (self.proc / "stat").read_text().rsplit(")", 1)[1].split()
        assert int(stat[1]) == self.parent and stat[0] not in "TtZXx"
        assert not self.poll.poll(0), "compiler exited before control action"
        record(phase, pid=self.pid, parent=self.parent, start_ticks=int(stat[19]), state=stat[0])

    def active(self, job):
        argv = [str(CLI), "build", "./main.watt", "--root", ".", "--no-cache", "-o", "../result.wasm"]
        expected = b"\0".join(map(os.fsencode, argv)) + b"\0"
        while True:
            for task in Path(f"/proc/{self.parent}/task").iterdir():
                try:
                    children = (task / "children").read_text().split()
                except (FileNotFoundError, ProcessLookupError):
                    continue
                for child in children:
                    proc = Path("/proc") / child
                    if (proc / "cmdline").read_bytes() == expected:
                        assert re.fullmatch(rf"{self.parent}-[0-9]+-{len(self.jobs)}", job)
                        self.proc, self.pid = proc, int(child)
                        self.fd = os.pidfd_open(self.pid)
                        self.poll = select.poll()
                        self.poll.register(self.fd, select.POLLIN)
                        assert (proc / "exe").samefile(CLI)
                        assert (proc / "cwd").readlink() == BASE / "work" / job / "input"
                        self.jobs.append(job)
                        header, claim = self.snapshot(f"active-{len(self.jobs)}")
                        assert header == self.expected()
                        worker = self.admission["worker"]
                        cpus = sorted(worker["cpus"])
                        assert sorted(os.sched_getaffinity(self.pid)) == cpus
                        assert claim.split("\t")[:6] == [
                            str(self.ticket + len(self.jobs) - 1), "1", ",".join(map(str, cpus)),
                            str(worker["memory_bytes"]), str(worker["disk_bytes"]),
                            str(self.admission["host"]["tasks"])]
                        resources = {("p", BASE / root / job) for root in ("work", "profiles")}
                        resources.add((self.pin, CLI))
                        for part in claim.split("\t")[6:]:
                            mode, dev, ino, encoded = part.split(":")
                            path = Path(os.fsdecode(bytes.fromhex(encoded)))
                            resources.remove((mode, path))
                            stat = path.stat()
                            assert (int(dev), int(ino)) == (stat.st_dev, stat.st_ino)
                        assert not resources
                        record("exec", job=job, argv=argv, cpus=cpus)
                        self.verify_live("running")
                        return
            time.sleep(.002)


def scenario(permit, arch, worker=None):
    """Both ends independently require every request and response.
    Forward a submission reply only after witnessing the real CLI at exec."""
    permit_id = digest(permit)
    grant = json.loads(permit)
    fixture = json.loads(FIXTURE.read_bytes())["projects"]["long"]
    assert grant["protocol"] == 1
    assert grant["entry"] == fixture["entry"] and grant["snapshot"] == fixture["snapshot"]
    assert grant["build"] is True and grant["test"] is False and grant["jobs"] == 2
    limits = dict(files=grant["max_files"], input_bytes=grant["max_input"],
                  output_bytes=grant["max_output"], jobs=2,
                  time=dict(secs=grant["max_ms"] // 1000, nanos=grant["max_ms"] % 1000 * 1000000))
    greeting = dict(protocol=1, permit=permit_id, project=grant["project"], arch=arch, os="linux",
                    toolchain=grant["toolchain"], compiler=grant["compiler"], snapshot=fixture["snapshot"],
                    members=[dict(name=f["name"], length=f["bytes"], sha256=f["sha256"])
                             for f in fixture["files"]],
                    limits=limits, host_limits={}, recipes=dict(build=True, test=False))

    def request(envelope, op):
        raw = json.dumps(dict(**envelope, request=op), separators=(",", ":")).encode() + b"\n"
        assert len(raw) <= 4096
        if worker:
            actual = line(sys.stdin.buffer)
            assert actual == raw
            if op["op"] == "cancel":
                worker.verify_live("cancel")
            worker.socket.sendall(actual)
        else:
            send(raw)

    def reply(submit=False):
        raw = line(worker.reader if worker else sys.stdin.buffer)
        value = json.loads(raw)
        assert json.dumps(value, separators=(",", ":"), ensure_ascii=False).encode() + b"\n" == raw
        if worker:
            if submit and value["response"]["ok"]:
                worker.active(value["response"]["data"]["job"])
            send(raw)
        record("reply", frame=value)
        return value

    build = dict(op="submit", recipe="Build")
    envelope = dict(protocol=1, permit=permit_id, sequence=1)
    for mutation in [dict(protocol=2), dict(permit=("1" if permit_id[0] == "0" else "0") + permit_id[1:])]:
        assert reply() == greeting
        request(envelope | mutation, build)
        record("negative", field=next(iter(mutation)))
    assert reply() == greeting
    if worker:
        worker.idle("rejected")

    def call(op, **fields):
        request(envelope, dict(op=op, **fields))
        result = reply(op == "submit")
        response = result.pop("response")
        assert result == envelope
        envelope["sequence"] += 1
        if op == "cancel":
            assert response == dict(ok=False, error="worker cancellation unconfirmed; check status")
        else:
            assert response == dict(ok=True, data=response["data"])
            return response["data"]

    def submit(number):
        identity = call(**build)
        job = identity["job"]
        assert re.fullmatch(rf"[1-9][0-9]*-[0-9]+-{number}", job)
        assert identity == dict(version=1, generation=1, recipe="Build", job=job,
                                entry=grant["entry"], project=grant["project"], snapshot=fixture["snapshot"],
                                compiler_sha256=grant["compiler"], os="linux", arch=arch,
                                limits=limits, host_limits={})
        return identity

    first = submit(0)
    job = first["job"]
    call("cancel", job=job)
    while True:
        status = call("status", job=job)
        if status == dict(job=job, status="Cancelled"):
            break
        assert status == dict(job=job, status="Running")
        time.sleep(.02)
    result = call("result", job=job)
    elapsed = result["elapsed"]
    assert elapsed["secs"] >= 0 and 0 <= elapsed["nanos"] < 1000000000
    assert result == dict(identity=first, status="Cancelled", elapsed=result["elapsed"], exit_code=None, error=None)
    assert call("list", job=job) == dict(job=job, artifacts=[])
    if worker:
        worker.idle("cancelled")
    second = submit(1)
    assert second["job"].split("-")[0] == job.split("-")[0]
    if worker:
        assert sys.stdin.buffer.read(1) == b""
        worker.verify_live("eof")
        worker.socket.shutdown(socket.SHUT_WR)
        assert worker.reader.read(1) == b""
    else:
        # Python does not own fd 1. Close the descriptor to deliver real EOF
        # before waiting for the authenticated transport to finish.
        os.close(sys.stdout.fileno())
        assert sys.stdin.buffer.read(1) == b""


def relay(proof, pin):
    assert os.environ["WATT_WIRE_PROOF"] == "1"
    os.fstat(9)  # Keep the operator-held host lock through worker teardown.
    assert proof.is_absolute()
    with proof.open("rb") as stream:
        assert hashlib.file_digest(stream, "sha256").hexdigest() == pin
    permit = Path("permit.json").read_bytes()
    with CLI.open("rb") as stream:
        compiler = hashlib.file_digest(stream, "sha256").hexdigest()
    assert compiler == json.loads(permit)["compiler"]
    witness = Witness(compiler)
    host, child = socket.socketpair()
    with host, child, host.makefile("rb") as reader, open("libtest.log", "xb") as log:
        with subprocess.Popen([proof, "--exact", CASE, "--ignored", "--test-threads=1"],
                              stdin=child, stdout=log, stderr=log, pass_fds=(9,)) as process:
            child.close()
            witness.parent, witness.socket, witness.reader = process.pid, host, reader
            try:
                scenario(permit, platform.machine(), witness)
            finally:
                host.close()
                reader.close()
            assert process.wait() == 0
    assert f"test {CASE} ... ok" in Path("libtest.log").read_text()
    witness.idle("disconnected")


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("assertions required")
    seconds = int(os.environ["WATT_WIRE_SECONDS"])
    assert seconds > 0
    signal.alarm(seconds)
    role, path, pin = sys.argv[1:]
    if role == "worker":
        relay(Path(path), pin)
    else:
        assert role == "client"
        scenario(Path(path).read_bytes(), pin)
    record("complete", role=role)
