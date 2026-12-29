"""Linux cancellation regressions for the private JIT environment pair."""
import ctypes
import fcntl
import os
from pathlib import Path
import runpy
import signal
import subprocess
import sys
import tempfile
import time
import unittest

HERE = Path(__file__).resolve()
LOCK = Path(".watt-test-lock")
CHILD = """
import os
from pathlib import Path
import time

# Only this live session leader can acknowledge ownership of descriptor 9.
if os.getsid(0) != os.getpid() or not os.path.samestat(os.fstat(9), os.stat(".watt-test-lock")):
    raise RuntimeError("fixture did not inherit the lease in a new session")
Path("ready").touch()
end = time.monotonic() + 6
while not Path("stop").exists() and time.monotonic() < end:
    time.sleep(.005)
"""


def launch(phase):
    gate = runpy.run_path(str(HERE.with_name("coverage-jit.py")))
    pair = gate["run_pair"]
    pair.__globals__["resource_guard"] = lambda *_: None  # No host workload in this fixture.
    fd = os.open(LOCK, os.O_CREAT | os.O_EXCL | os.O_RDWR, 0o600)
    fcntl.flock(fd, fcntl.LOCK_EX)
    if fd != 9:
        os.dup2(fd, 9)
        os.close(fd)

    # Pause on the real constructor return, before run_pair can assign its
    # Popen handle. A deferred signal must allow the assignment to finish.
    boundary = (("return", subprocess.Popen.__init__.__code__) if phase == "spawn"
                else ("call", subprocess.Popen.wait.__code__))

    def observe(frame, event, _):
        if (event, frame.f_code) == boundary:
            sys.setprofile(None)
            Path("boundary").touch()
            if phase == "spawn":
                while not Path("resume").exists():
                    time.sleep(.005)

    sys.setprofile(observe)
    pair(Path("child").resolve(), Path.cwd(), {})


def supervise(phase, sig):
    # Only this disposable supervisor adopts its own fixture on regression.
    # A launcher crash must neither leave an orphan nor falsely count as a pass.
    prctl = ctypes.CDLL(None, use_errno=True).prctl
    if prctl(36, 1, 0, 0, 0):  # PR_SET_CHILD_SUBREAPER
        raise OSError(ctypes.get_errno(), "cannot supervise fixture")
    child = Path("child")
    child.write_text(f"#!{sys.executable} -IB\n" + CHILD)
    child.chmod(0o700)
    proc = subprocess.Popen([sys.executable, "-IB", HERE, "--launch", phase])
    try:
        deadline = time.monotonic() + 3
        while not (Path("ready").exists() and Path("boundary").exists()):
            if proc.poll() is not None or time.monotonic() > deadline:
                raise RuntimeError("live child did not reach the requested phase")
            time.sleep(.005)
        with LOCK.open("rb") as peer:
            try:
                fcntl.flock(peer, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                pass
            else:
                raise RuntimeError("fixture never held the lease")
            proc.send_signal(sig)
            Path("resume").touch()
            status = proc.wait(timeout=2)
            # No grace period for the child to release the lease on its own.
            fcntl.flock(peer, fcntl.LOCK_EX | fcntl.LOCK_NB)
            try:
                adopted = os.waitpid(-1, os.WNOHANG)
            except ChildProcessError:
                pass
            else:
                raise RuntimeError(f"launcher left an unreaped child: {adopted}")
            if status != 128 + sig or Path("pair.status").exists():
                raise RuntimeError(f"wrong interruption result: {status}")
    finally:
        Path("stop").touch()
        if proc.poll() is None:
            proc.kill()
        proc.wait()
        # The bounded fixture also exits on its own if the watchdog fails.
        try:
            while True:
                os.waitpid(-1, 0)
        except ChildProcessError:
            pass


class PairLifecycle(unittest.TestCase):
    def test_interruption_reaps_child_and_releases_lease(self):
        for phase in ("active", "spawn"):
            for sig in (signal.SIGTERM, signal.SIGHUP, signal.SIGINT):
                with self.subTest(phase=phase, signal=sig.name), tempfile.TemporaryDirectory() as work:
                    result = subprocess.run(
                        [sys.executable, "-IB", HERE, "--supervise", phase, sig.name],
                        cwd=work, text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=12,
                    )
                    self.assertEqual(result.returncode, 0, result.stdout)


if __name__ == "__main__":
    if sys.argv[1:2] == ["--launch"]:
        launch(sys.argv[2])
    elif sys.argv[1:2] == ["--supervise"]:
        supervise(sys.argv[2], signal.Signals[sys.argv[3]])
    else:
        unittest.main()
