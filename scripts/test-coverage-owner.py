"""Owner-read collection controls for the two restrictive-umask test children."""

import hashlib
import json
import os
from pathlib import Path
import runpy
import stat
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

OWNER = runpy.run_path(str(Path(__file__).with_name("coverage-owner.py")))
SHARDS = runpy.run_path(str(Path(__file__).with_name("coverage-shards.py")))
PREFIX = "group-watt-0"
MODULE = "14007264787252205012_0"
EXPECTED = {
    4101: "build_jobs::admission::tests::restrictive_umask_preserves_cancelled_ledger_and_next_ticket",
    4102: "build_jobs::journal::tests::restrictive_umask_does_not_publish_an_unusable_journal",
}
MAGIC = bytes.fromhex("8172666f72706cff")
SIZE = 128
REFUSED = (ValueError, OSError)


def mode(path):
    return stat.S_IMODE(path.lstat().st_mode)


class OwnerCollection(unittest.TestCase):
    def setUp(self):
        session = tempfile.TemporaryDirectory()
        self.addCleanup(session.cleanup)
        self.work = Path(session.name).resolve()
        self.work.chmod(0o700)
        self.children = {pid: self.raw(pid) for pid in EXPECTED}

    def raw(self, pid, permissions=0, module=MODULE):
        path = self.work / f"{PREFIX}-{module}-{pid}.profraw"
        path.write_bytes(MAGIC + bytes([pid % 256]) * (SIZE - len(MAGIC)))
        path.chmod(permissions)
        return path

    def normalize(self, expected=None, work=None):
        return OWNER["normalize"](work or self.work, PREFIX, MODULE,
                                  EXPECTED.copy() if expected is None else expected, SIZE)

    def publish(self):
        receipts = self.normalize()
        self.assertIsInstance(receipts, list)
        self.assertEqual(len(receipts), 2)
        receipts = json.loads(json.dumps(receipts))
        records = [SHARDS["profile_record"](path, PREFIX)
                   for path in sorted(self.work.glob(f"{PREFIX}-*.profraw"))]
        OWNER["verify"](self.work, receipts, records)
        return receipts, records

    def test_exact_children_only_and_normal_records_round_trip(self):
        self.assertEqual(OWNER["CASES"], frozenset(EXPECTED.values()))
        leader = self.raw(4100, 0o600)
        before = {pid: path.lstat() for pid, path in self.children.items()}
        receipts, records = self.publish()
        self.assertEqual({r["pid"]: r["case"] for r in receipts}, EXPECTED)
        self.assertEqual(mode(leader), 0o600)
        self.assertEqual({r["pid"] for r in records}, {*EXPECTED, 4100})
        for pid, path in self.children.items():
            current = path.lstat()
            self.assertEqual(mode(path), 0o400)
            receipt = next(r for r in receipts if r["pid"] == pid)
            for phase, observed in (("original", before[pid]), ("final", current)):
                seal = receipt[phase]
                self.assertEqual(seal["mode"], stat.S_IMODE(observed.st_mode))
                for field in ("dev", "ino", "uid", "nlink", "size", "mtime_ns", "ctime_ns"):
                    self.assertEqual(seal[field], getattr(observed, "st_" + field))
            self.assertTrue(os.path.samestat(before[pid], current))
            original = MAGIC + bytes([pid % 256]) * (SIZE - len(MAGIC))
            self.assertEqual(path.read_bytes(), original)
            self.assertIn(dict(id=path.name, module=MODULE, pid=pid, bytes=SIZE,
                               sha256=hashlib.sha256(original).hexdigest()), records)

    def test_wrong_pid_cannot_substitute(self):
        wrong = self.children[4101].rename(self.work / f"{PREFIX}-{MODULE}-4201.profraw")
        with self.assertRaises(REFUSED):
            self.normalize()
        self.assertEqual(mode(wrong), 0)

    def test_wrong_module_cannot_substitute(self):
        wrong = self.children[4101].rename(self.work / f"{PREFIX}-17_0-4101.profraw")
        with self.assertRaises(REFUSED):
            self.normalize()
        self.assertEqual(mode(wrong), 0)

    def test_exact_case_pair_required_before_chmod(self):
        for expected in ({4101: EXPECTED[4101]}, EXPECTED | {4103: "other"},
                         {4101: EXPECTED[4101], 4102: EXPECTED[4101]},
                         {4101: EXPECTED[4101], 4102: "unknown"}):
            with self.subTest(expected=expected), self.assertRaises(REFUSED):
                self.normalize(expected)
            self.assertEqual([mode(path) for path in self.children.values()], [0, 0])

    def test_wrong_owner_second_child_leaves_both_unmodified(self):
        # Simulate one foreign UID on the pinned inode. No chown or privileges.
        foreign = self.children[4102].lstat()
        real_fstat, real_stat = os.fstat, os.stat

        def owner(actual):
            if not os.path.samestat(actual, foreign):
                return actual
            values = {key: getattr(actual, key) for key in dir(actual) if key.startswith("st_")}
            values["st_uid"] += 1
            return SimpleNamespace(**values)

        def listed(*args, **kwargs):
            return owner(real_stat(*args, **kwargs))

        with patch.object(os, "fstat", lambda fd: owner(real_fstat(fd))), patch.object(os, "stat", listed):
            with self.assertRaises(REFUSED):
                self.normalize()
        self.assertEqual([mode(path) for path in self.children.values()], [0, 0])

    def test_readable_file_or_wrong_size_is_never_repaired(self):
        second = self.children[4102]
        second.chmod(0o600)
        with self.assertRaises(REFUSED):
            self.normalize()
        self.assertEqual([mode(path) for path in self.children.values()], [0, 0o600])
        second.write_bytes(MAGIC)
        second.chmod(0)
        with self.assertRaises(REFUSED):
            self.normalize()
        self.assertEqual([mode(path) for path in self.children.values()], [0, 0])

    def test_hardlink_cannot_grant_read_to_an_alias(self):
        other = self.work / "other"
        os.link(self.children[4102], other)
        with self.assertRaises(REFUSED):
            self.normalize()
        self.assertEqual(mode(other), 0)
        self.assertEqual(mode(self.children[4101]), 0)

    def test_symlink_cannot_grant_read_to_its_target(self):
        child = self.children[4102]
        other = child.rename(self.work / "other")
        child.symlink_to(other)
        with self.assertRaises(REFUSED):
            self.normalize()
        self.assertEqual(mode(other), 0)
        self.assertEqual(mode(self.children[4101]), 0)

    def test_public_parent_rejected(self):
        self.work.chmod(0o755)
        with self.assertRaises(REFUSED):
            self.normalize()
        self.assertEqual(mode(self.children[4101]), 0)

    def test_foreign_unreadable_or_ambiguous_pid_blocks_both(self):
        for pid, permissions in [(4103, 0), (4102, 0o600)]:
            extra = self.raw(pid, permissions, "17_0")
            with self.subTest(pid=pid), self.assertRaises(REFUSED):
                self.normalize()
            self.assertEqual(mode(extra), permissions)
            self.assertEqual([mode(path) for path in self.children.values()], [0, 0])
            extra.unlink()

    def test_invalid_magic_restores_both_original_modes(self):
        for pid, child in self.children.items():
            child.chmod(0o600)
            child.write_bytes(bytes(SIZE))
            child.chmod(0)
            with self.subTest(pid=pid), self.assertRaises(REFUSED):
                self.normalize()
            self.assertEqual([mode(path) for path in self.children.values()], [0, 0])
            child.chmod(0o600)
            self.raw(pid)

    def test_second_grant_failure_or_late_extra_reverts_first(self):
        chmod = os.chmod
        extra = self.work / "late.profraw"
        for failure in ("chmod", "inventory"):
            def grant(path, permissions):
                if permissions == 0o400 and os.path.samefile(path, self.children[4102]):
                    self.assertEqual(mode(self.children[4101]), 0o400)
                    if failure == "chmod":
                        raise PermissionError("second grant denied")
                    extra.touch(mode=0)
                chmod(path, permissions)

            with self.subTest(failure=failure), patch.object(os, "chmod", grant), self.assertRaises(REFUSED):
                self.normalize()
            self.assertEqual(extra.exists(), failure == "inventory")
            self.assertEqual([mode(path) for path in self.children.values()], [0, 0])

    def test_replacement_at_permission_change_remains_inaccessible(self):
        first = self.children[4101]
        held = self.work / "held"
        chmod = os.chmod

        def switch(path, permissions):
            self.assertTrue(str(path).startswith("/proc/self/fd/"))
            if permissions == 0:
                return chmod(path, permissions)
            self.assertEqual(permissions, 0o400)
            first.rename(held)
            first.write_bytes(MAGIC + bytes(SIZE - len(MAGIC)))
            chmod(first, 0)
            chmod(path, permissions)

        with patch.object(os, "chmod", switch), self.assertRaises(REFUSED):
            self.normalize()
        self.assertEqual(mode(held), 0)
        self.assertEqual([mode(path) for path in self.children.values()], [0, 0])

    def test_identical_replacement_after_publication_is_refused(self):
        receipts, records = self.publish()
        child = self.children[4102]
        original = child.rename(self.work / "held")
        child.write_bytes(original.read_bytes())
        child.chmod(0o400)
        self.assertIn(SHARDS["profile_record"](child, PREFIX), records)
        with self.assertRaises(REFUSED):
            OWNER["verify"](self.work, receipts, records)

    def test_published_receipt_requires_the_original_identity(self):
        receipts, records = self.publish()
        for key, value in (("case", "unknown"), ("pid", 4201), ("sha256", "0" * 64)):
            with self.subTest(field=key), self.assertRaises(REFUSED):
                OWNER["verify"](self.work, [dict(receipts[0], **{key: value}), receipts[1]], records)
        for phase in ("original", "final"):
            changed = json.loads(json.dumps(receipts))
            changed[0][phase]["ino"] += 1
            with self.subTest(phase=phase), self.assertRaises(REFUSED):
                OWNER["verify"](self.work, changed, records)

    def test_altered_records_do_not_match_publication(self):
        receipts, records = self.publish()
        for key, value in (("id", "other.profraw"), ("pid", 4201), ("module", "17_0"),
                           ("bytes", SIZE + 1), ("sha256", "0" * 64)):
            with self.subTest(field=key), self.assertRaises(REFUSED):
                OWNER["verify"](self.work, receipts, [dict(records[0], **{key: value}), records[1]])
        with self.assertRaises(REFUSED):
            OWNER["verify"](self.work, receipts, records[1:])


class OwnerTrace(unittest.TestCase):
    def setUp(self):
        session = tempfile.TemporaryDirectory()
        self.addCleanup(session.cleanup)
        self.work = Path(session.name).resolve()
        binary = str(self.work / "watt-unit")
        self.command = [binary, "--show-output", "--format", "pretty"]
        self.folder = self.work / "owner-trace"
        OWNER["trace"](self.work, self.command)

        def execute(argv):
            return f'execve("{argv[0]}", {json.dumps(argv)}, 0x1234 /* 169 vars */) = 0'

        self.traces = {4100: [execute(self.command)]}
        for pid, case in EXPECTED.items():
            thread = pid + 100
            self.traces[4100].append(f"clone3({{flags=CLONE_VM|CLONE_THREAD}}, 88) = {thread}")
            self.traces[thread] = [
                f"clone(child_stack=NULL, flags=CLONE_VM|CLONE_VFORK|SIGCHLD) = {pid}",
                f"wait4({pid}, [{{WIFEXITED(s) && WEXITSTATUS(s) == 0}}], 0, NULL) = {pid}",
            ]
            child = [binary, "--exact", case]
            label = "watt-ledger-umask" if pid == 4101 else "watt-journal-umask"
            self.traces[pid] = [
                execute(["/bin/sh", "-c", 'umask 777; exec "$@"', label, *child]),
                "umask(0777)                             = 077",
                execute(child),
                f'openat(AT_FDCWD, "{self.work}/{PREFIX}-{MODULE}-{pid}.profraw", O_RDWR|O_CREAT, 0666) = 3',
            ]
        for pid, lines in self.traces.items():
            lines.append("+++ exited with 0 +++")
            (self.folder / f"trace.{pid}").write_text("\n".join(lines) + "\n")

    def proof(self):
        return OWNER["proof"](self.work, self.command, MODULE)

    def test_both_handlers_require_exact_child_and_reap(self):
        hashes = {p.name: hashlib.sha256(p.read_bytes()).hexdigest() for p in self.folder.iterdir()}
        digest = hashlib.sha256(json.dumps(hashes, sort_keys=True).encode()).hexdigest()
        self.assertEqual(self.proof(), (4100, EXPECTED, digest))

    def test_missing_cloned_trace(self):
        # Both legitimate children are present. A missing sibling trace
        # would leave another possible writer unaccounted for.
        leader = self.folder / "trace.4100"
        leader.write_text(leader.read_text().replace("+++ exited", "fork() = 4900\n+++ exited"))
        with self.assertRaises(REFUSED):
            self.proof()

    def test_wrong_pid_writer_wait_or_exit(self):
        for pid, before, after in [
            (4201, "= 4101", "= 5101"),
            (4101, "-4101.profraw", "-4102.profraw"),
            (4100, "+++ exited", self.traces[4101][-2] + "\n+++ exited"),
            (4201, "wait4(", "missing("),
            (4101, "exited with 0", "exited with 1"),
            (4102, "umask(0777)", "umask(0077)"),
        ]:
            path = self.folder / f"trace.{pid}"
            original = path.read_text()
            self.assertIn(before, original)
            path.write_text(original.replace(before, after, 1))
            with self.subTest(before=before), self.assertRaises(REFUSED):
                self.proof()
            path.write_text(original)


if __name__ == "__main__":
    unittest.main()
