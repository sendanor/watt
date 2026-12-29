"""Small Linux controls for the actual compat.sh barriers. No WATT build needed."""
import json
import os
from pathlib import Path
import subprocess
import tempfile
import time
import unittest

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = (ROOT / "scripts/compat.sh").read_text()
# Use the shell's real argument encoder, timer, scratch lock and failure handling.
SETUP = SCRIPT[:SCRIPT.index("cp examples/compat/")].replace('cd "$(dirname "$0")/.."', '')
TASK = r"""
const fs = require('node:fs');
const [name, wait, action, arg] = process.argv.slice(2);
const path = n => process.env.CONTROL + '/' + n;
if (arg !== 'two words') process.exit(5);
fs.writeFileSync(path(name), JSON.stringify([process.pid, process.env.TMPDIR,
    process.env.WATT_TEST_SCRATCH, process.env.LLVM_PROFILE_FILE, process.env.WATT]), {flag:'wx'});
const end = Date.now() + 3000;
while (wait !== '-' && !fs.existsSync(path(wait))) {
    if (Date.now() > end) process.exit(6);
    Atomics.wait(new Int32Array(new SharedArrayBuffer(4)),0,0,5);
}
if (action === 'block') setInterval(() => {}, 1000);
else if (action === 'fail') process.exit(17);
else {
    fs.writeFileSync(path(name + '.done'), '');
    console.log(name);
}
"""


class Jobs(unittest.TestCase):
    def setUp(self):
        work = tempfile.TemporaryDirectory()
        self.addCleanup(work.cleanup)
        self.root = Path(work.name)
        (self.root / "job.cjs").write_text(TASK)

    def invoke(self, count, commands, timed=True):
        env = os.environ | {"CONTROL": str(self.root), "WATT": "test watt"}
        env.pop("WATT_COMPAT_TIMING_FILE", None)
        env.pop("WATT_COMPAT_JOBS", None)
        if count is not None:
            env["WATT_COMPAT_JOBS"] = str(count)
        if timed:
            env["WATT_COMPAT_TIMING_FILE"] = str(self.root / "timing")
        return subprocess.run(["sh", "-c", SETUP + """
job() { check_node node node "$CONTROL/job.cjs" "$@" "two words"; }
""" + commands], cwd=ROOT, env=env, capture_output=True, timeout=12, text=True)

    def test_overlap_then_dependency(self):
        r = self.invoke(2, "job a b ok; job b a ok; barrier; job c - ok; barrier")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(r.stdout, "a\nb\nc\n")
        a, b, c = map(json.loads, (self.root / "timing").read_text().splitlines())
        self.assertEqual([x["status"] for x in (a, b, c)], [0, 0, 0])
        last = lambda row: row["started_ns"] + row["elapsed_ns"]
        self.assertLess(max(a["started_ns"], b["started_ns"]), min(last(a), last(b)))
        self.assertGreaterEqual(c["started_ns"], max(last(a), last(b)))
        paths = set()
        for name in "abc":
            _, tmp, scratch, profile, watt = json.loads((self.root / name).read_text())
            self.assertEqual(watt, "test watt")
            self.assertEqual(tmp, scratch)
            self.assertEqual(Path(profile).parent, Path(tmp))
            self.assertFalse(Path(tmp).exists())
            paths.add(tmp)
        self.assertEqual(len(paths), 3)

    def test_failure_stops_dependents_and_reaps_sibling(self):
        r = self.invoke(2, "job x - block; job y x fail; job z - ok; barrier; job after - ok; barrier")
        self.assertEqual(r.returncode, 17, r.stderr)
        self.assertFalse((self.root / "z").exists())
        self.assertFalse((self.root / "after").exists())
        pid = json.loads((self.root / "x").read_text())[0]
        self.assertFalse(Path(f"/proc/{pid}").exists())

    def test_default_and_one(self):
        for count, name in [(None, "a"), (1, "b")]:
            r = self.invoke(count, f"job {name} - ok; job {name}2 {name}.done ok; barrier", False)
            self.assertEqual((r.returncode, r.stdout), (0, f"{name}\n{name}2\n"), r.stderr)

    def test_term_to_shell_reaps_active_batch(self):
        setup = SETUP.replace("target/compat.XXXXXXXX", '"$CONTROL/compat.XXXXXXXX"')
        env = os.environ | {"CONTROL": str(self.root), "WATT_COMPAT_JOBS": "2"}
        env.pop("WATT_COMPAT_TIMING_FILE", None)
        with subprocess.Popen(["sh", "-c", setup + """
check_node node node "$CONTROL/job.cjs" started - block "two words"
barrier
touch "$CONTROL/unreachable"
"""], cwd=ROOT, env=env) as shell:
            for _ in range(500):
                try:
                    pid = json.loads((self.root / "started").read_text())[0]
                    break
                except (FileNotFoundError, json.JSONDecodeError):
                    time.sleep(.01)
            else:
                shell.terminate()
                self.fail("batch did not start")
            shell.terminate()
            self.assertEqual(shell.wait(timeout=5), 143)
        self.assertFalse(Path(f"/proc/{pid}").exists())
        self.assertFalse((self.root / "unreachable").exists())

    def test_invalid_budget_before_launch(self):
        for count in ("", "0", "1.5", "-1", "two", len(os.sched_getaffinity(0)) + 1):
            r = self.invoke(count, "job x - ok; barrier")
            self.assertEqual(r.returncode, 2, r.stderr)
            self.assertFalse((self.root / "x").exists())
            self.assertFalse((self.root / "timing").exists())


if __name__ == "__main__":
    unittest.main()
