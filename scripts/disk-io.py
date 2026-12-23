"""Measure fresh stdio MCP read_source with Linux strace and wait4, from the repo root."""
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile


def measure(binary, server, mode, count, suffix):
    with tempfile.TemporaryDirectory(prefix="wattle-io-") as root:
        base = Path(root)
        disk = base / "disk"
        trace = base / "trace"
        sources = [base / "main.watt"]
        sources[0].write_bytes(b"(module)\n")
        for index in range(count):
            path = base / f"unused-{index}.{suffix}"
            path.write_bytes(b"(module)" + b" " * ((1 << 20) - 8))
            sources.append(path)
        flags = {"directory": ["--dir"], "indexed": ["--indexed"], "portable": []}
        subprocess.run([binary, "disk", "create", *flags[mode], disk, *sources], check=True)
        args = ["strace", "-f", "-yy", "-s", "0", "-e", "trace=read,pread64,readv",
                "-o", trace, "node", server, "--disk", disk]
        with subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                              env={**os.environ, "WATT": binary}, text=True) as child:
            def send(method, params, number=None):
                message = dict(jsonrpc="2.0", method=method, params=params)
                if number is not None:
                    message["id"] = number
                print(json.dumps(message), file=child.stdin, flush=True)
                if number is not None:
                    return json.loads(child.stdout.readline())["result"]
            send("initialize", dict(protocolVersion="2025-11-25", capabilities={},
                                    clientInfo=dict(name="measure", version="1")), 1)
            send("notifications/initialized", {})
            result = send("tools/call", dict(name="read_source", arguments={"path": "main.watt"}), 2)
            assert result["structuredContent"]["text"] == "(module)\n"
            child.stdin.close()
            _, status, usage = os.wait4(child.pid, 0)
            child.returncode = os.waitstatus_to_exitcode(status)
            assert child.returncode == 0
        total = 0
        for line in trace.read_text().splitlines():
            if f"<{disk}/files/" in line or f"<{disk}>" in line:
                match = re.search(r" = (\d+)$", line)
                if match:
                    total += int(match[1])
        print(mode, suffix, count, total, usage.ru_maxrss, sep=",", flush=True)


if __name__ == "__main__":
    print("backend,suffix,unrelated_MiB,read_bytes,peak_KiB")
    for mode in sys.argv[3:] or ["directory", "portable", "indexed"]:
        for suffix in ["bin", "watt"]:
            for count in [0, 1, 4]:
                measure(str(Path(sys.argv[1]).resolve()), sys.argv[2], mode, count, suffix)
