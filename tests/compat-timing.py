"""Synthetic timing wrapper checks; no compiler or compatibility gate runs."""
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import unittest

TIMER = Path(__file__).resolve().parents[1] / "scripts/compat-time.py"


class Timing(unittest.TestCase):
    def test_exact_streams_status_and_argv(self):
        with tempfile.TemporaryDirectory() as work:
            path = str(Path(work) / "timing.jsonl")
            subprocess.run([sys.executable, TIMER, "--init", path], check=True)
            argv = [sys.executable, "-c", "import sys; print(sys.argv[1]); print('error', file=sys.stderr); sys.exit(7)", "a\"b\nc"]
            plain = subprocess.run(argv, capture_output=True)
            measured = subprocess.run([sys.executable, TIMER, path, "probe", *argv], capture_output=True)
            self.assertEqual((measured.returncode, measured.stdout, measured.stderr),
                             (plain.returncode, plain.stdout, plain.stderr))
            row, = [json.loads(line) for line in Path(path).read_text().splitlines()]
            self.assertEqual(row["argv"], argv)
            self.assertEqual(row["status"], 7)
            self.assertIsNone(row["signal"])
            self.assertEqual(row["phase"], "probe")
            self.assertGreater(row["max_rss_kib"], 0)
            self.assertGreater(row["elapsed_ns"], 0)
            self.assertGreaterEqual(row["user_seconds"], 0)
            self.assertGreaterEqual(row["system_seconds"], 0)
            before = Path(path).read_bytes()
            self.assertNotEqual(subprocess.run([sys.executable, TIMER, "--init", path], capture_output=True).returncode, 0)
            self.assertEqual(Path(path).read_bytes(), before)

    def test_offline_path_is_preserved(self):
        with tempfile.TemporaryDirectory() as work:
            path = str(Path(work) / "timing.jsonl")
            subprocess.run([sys.executable, TIMER, "--init", path], check=True)
            argv = [sys.executable, "-c", "import os; print(os.environ['PATH'])"]
            env = dict(os.environ, PATH="/nonexistent")
            out = subprocess.run([sys.executable, TIMER, path, "guest", *argv], env=env, capture_output=True)
            self.assertEqual((out.returncode, out.stdout, out.stderr), (0, b"/nonexistent\n", b""))
            self.assertEqual(json.loads(Path(path).read_text())["argv"], argv)

    def test_signal_and_lost_telemetry(self):
        with tempfile.TemporaryDirectory() as work:
            path = str(Path(work) / "timing.jsonl")
            subprocess.run([sys.executable, TIMER, "--init", path], check=True)
            argv = [sys.executable, "-c", "import os, signal; os.kill(os.getpid(), signal.SIGTERM)"]
            result = subprocess.run([sys.executable, TIMER, path, "signal", *argv], capture_output=True)
            self.assertEqual(result.returncode, 128 + signal.SIGTERM)
            row = json.loads(Path(path).read_text())
            self.assertEqual(row["signal"], signal.SIGTERM)
            self.assertIsNone(row["status"])
            Path(path).unlink()
            argv = [sys.executable, "-c", "import sys; print('ok'); sys.exit(3)"]
            result = subprocess.run([sys.executable, TIMER, path, "missing", *argv], capture_output=True)
            self.assertEqual((result.returncode, result.stdout, result.stderr), (3, b"ok\n", b""))
            self.assertFalse(Path(path).exists())


if __name__ == "__main__":
    unittest.main()
