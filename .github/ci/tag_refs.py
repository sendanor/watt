"""Read the public raw tag. Also embedded verbatim before checkout."""

import os
import re
import signal
from subprocess import DEVNULL, PIPE, Popen, TimeoutExpired
import sys
import tempfile
import time

TAG = re.compile(r"refs/tags/v0[.]1[.][1-9][0-9]*")
REMOTE = "https://github.com/sendanor/watt.git"


def attempt(names, home, deadline):
    # No checkout config, URL rewrites, netrc, proxies, helpers or job token.
    env = {k: os.environ[k] for k in ("PATH", "SYSTEMROOT", "TEMP", "TMP") if k in os.environ}
    env.update(HOME=home, USERPROFILE=home, GIT_CEILING_DIRECTORIES=os.path.dirname(home),
               GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1",
               GIT_TERMINAL_PROMPT="0", GIT_ALLOW_PROTOCOL="https")
    args = ["git", "-c", "credential.helper=", "-c", "http.extraHeader=",
            "-c", "http.followRedirects=false", "-c", "http.sslVerify=true"]
    if os.name == "nt":
        args += ["-c", "http.sslBackend=schannel"]
    args += ["ls-remote", "--refs", "--exit-code", REMOTE, *names]
    if time.monotonic() >= deadline:
        raise ValueError("public ref deadline elapsed")
    proc = Popen(args, stdin=DEVNULL, stdout=PIPE, stderr=PIPE, env=env, cwd=home,
                 start_new_session=os.name == "posix")
    try:
        out, err = proc.communicate(timeout=max(0, min(30, deadline - time.monotonic())))
    except TimeoutExpired as exc:
        # A late exit or a writer holding either pipe open is ambiguous.
        late = proc.poll() is not None
        if not late:
            if os.name == "posix":
                os.killpg(proc.pid, signal.SIGKILL)  # Only this new session and its helpers.
            else:
                proc.kill()
                # Windows can also report a natural exit 1 during kill().
                late = proc.returncode is not None
        try:
            out, err = proc.communicate(timeout=max(0, min(2, deadline - time.monotonic())))
        except TimeoutExpired:
            raise ValueError("incomplete Git shutdown") from None
        if (late or proc.returncode != (-signal.SIGKILL if os.name == "posix" else 1)
                or exc.output or exc.stderr or out != b"" or err != b""):
            raise ValueError("ambiguous Git timeout") from None
        return None
    if proc.returncode != 0 or err != b"" or not out:
        raise ValueError("public ref lookup failed")
    return out


def read(names):
    deadline = time.monotonic() + 65
    for index in range(2):
        with tempfile.TemporaryDirectory() as home:
            data = attempt(names, os.path.realpath(home), deadline)
        if time.monotonic() >= deadline:
            break
        if data is not None:
            return data
        if index or time.monotonic() + 1 >= deadline:
            break
        print("Empty Git timeout. Rechecking the same raw refs once.", file=sys.stderr)
        time.sleep(1)
    raise ValueError("public ref lookup timed out")


if __name__ == "__main__":
    ref, sha = os.environ["GITHUB_REF"], os.environ["GITHUB_SHA"]
    if not TAG.fullmatch(ref) or not re.fullmatch("[0-9a-f]{64}", sha) or sha == "0"*64:
        sys.exit("Invalid tag event")
    if read([ref]) != f"{sha}\t{ref}\n".encode("ascii"):
        sys.exit("Expected the exact lightweight tag at the event commit")
