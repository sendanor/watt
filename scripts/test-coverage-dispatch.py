#!/usr/bin/env python3
"""Exercise the exclusive coverage barrier with synthetic workers and no builds."""

from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import runpy
import threading
import time
import unittest


MODULE = runpy.run_path(str(Path(__file__).with_name("coverage-dispatch.py")))
dispatch = MODULE["dispatch"]
verify = MODULE["verify"]
UNIT = ("watt", 0)
LEFT = ("environment", 0)
RIGHT = ("cli", 0)
JOBS = [LEFT, UNIT, RIGHT]


def success(job):
    return True, "ok", {"index": job[1], "names": [job[0] + "::case"]}


class DispatchTests(unittest.TestCase):
    def setUp(self):
        self.pool = ThreadPoolExecutor(max_workers=3)
        self.addCleanup(self.pool.shutdown)

    def test_ordinary_groups_overlap_and_all_receipts_precede_unit(self):
        peers = threading.Barrier(2, timeout=3)
        seals = threading.Barrier(2, timeout=3)
        saved = {}
        events = {}

        def execute(job):
            events[job] = time.monotonic_ns()
            if job == UNIT:
                self.assertEqual(set(saved), {LEFT, RIGHT})
            else:
                peers.wait()
            return success(job)

        def save(job, result):
            if job != UNIT:
                seals.wait()
            saved[job] = time.monotonic_ns()

        results = dispatch(self.pool, JOBS, execute, {}, save)
        self.assertEqual(results.keys(), saved.keys())
        self.assertEqual(set(results), set(JOBS))
        timing = {job: result[2]["dispatch"] for job, result in results.items()}
        self.assertLess(max(timing[j]["start_ns"] for j in (LEFT, RIGHT)),
                        min(timing[j]["finish_ns"] for j in (LEFT, RIGHT)))
        for job in (LEFT, RIGHT):
            self.assertLessEqual(saved[job], timing[UNIT]["queued_ns"])
            self.assertLessEqual(timing[job]["start_ns"], events[job])
            self.assertLessEqual(events[job], timing[job]["finish_ns"])
        self.assertEqual(timing[UNIT]["mode"], "exclusive")

    def test_resume_after_parallel_or_unit_failure(self):
        for failed in (RIGHT, UNIT):
            with self.subTest(failed=failed):
                calls = []
                written = {}

                def execute(job):
                    calls.append(job)
                    return (False, "failed", None) if job == failed else success(job)

                initial = dispatch(self.pool, JOBS, execute, {}, written.__setitem__)
                self.assertEqual(written, initial)
                self.assertEqual(UNIT in calls, failed == UNIT)
                self.assertFalse(initial[UNIT][0])
                retained = {j: result for j, result in initial.items() if result[0]}
                retried = {}
                resumed = dispatch(self.pool, JOBS, success, retained, retried.__setitem__)
                self.assertEqual(set(retried), set(JOBS) - retained.keys())
                uninterrupted = dispatch(self.pool, JOBS, success, {}, lambda *_: None)
                self.assertEqual({j: result[2]["names"] for j, result in resumed.items()},
                                 {j: result[2]["names"] for j, result in uninterrupted.items()})
                self.assertIs(resumed[LEFT], retained[LEFT])
                self.assertEqual(dispatch(self.pool, JOBS, self.fail, resumed, self.fail), resumed)

    def test_serial_executor_and_partial_selection(self):
        with ThreadPoolExecutor(max_workers=1) as pool:
            for selection in ([UNIT], [LEFT, RIGHT], [UNIT, RIGHT, LEFT]):
                saved = {}
                dispatch(pool, selection, success, {}, saved.__setitem__)
                self.assertEqual(list(saved), sorted(selection, key=lambda job: job == UNIT))

    def test_unsealed_parallel_worker_blocks_exclusive_launch(self):
        calls = []

        def save(job, result):
            calls.append(job)
            if job == LEFT:
                raise OSError("receipt failed")
        with self.assertRaisesRegex(OSError, "receipt failed"):
            dispatch(self.pool, JOBS, success, {}, save)
        self.assertNotIn(UNIT, calls)

    def test_reject_incomplete_or_reordered_evidence_before_execution(self):
        passed = dispatch(self.pool, JOBS, success, {}, lambda *_: None)
        groups = {j: result[2] for j, result in passed.items()}
        verify({UNIT: groups[UNIT]})
        verify({LEFT: groups[LEFT]})
        verify({})
        timing = groups[UNIT]["dispatch"]
        for change in ({"boot_id": "wrong"}, {"time_namespace": -1}, {"group": "cli/0"},
                       {"mode": "parallel"}, {"start_ns": True}, {"finish_ns": 10**30},
                       {"start_ns": timing["finish_ns"]}):
            with self.subTest(change=change), self.assertRaises(ValueError):
                verify({**groups, UNIT: {"dispatch": timing | change}})
        overlap = {"dispatch": groups[LEFT]["dispatch"] | {"finish_ns": timing["finish_ns"]}}
        with self.assertRaisesRegex(ValueError, "before parallel groups drained"):
            dispatch(self.pool, JOBS, self.fail, {**passed, LEFT: (True, "ok", overlap)}, self.fail)
        with self.assertRaisesRegex(ValueError, "missing dispatch evidence"):
            verify({UNIT: {}})
        for jobs, retained in (([], {}), (JOBS * 2, {}), ([LEFT], passed),
                               ([("watt", 1)], {}), (JOBS, {LEFT: (False, "failed", None)}),
                               (JOBS, {UNIT: passed[UNIT]})):
            with self.subTest(jobs=jobs), self.assertRaises(ValueError):
                dispatch(self.pool, jobs, self.fail, retained, self.fail)


if __name__ == "__main__":
    unittest.main()
