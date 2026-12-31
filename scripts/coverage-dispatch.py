#!/usr/bin/env python3
"""Run the unsplit unit suite after all parallel coverage groups have drained."""

from pathlib import Path
import time
import uuid


# Keep the original libtest process, partition and deadlines for the audit.
# Queue priority alone cannot prevent another worker from launching a peer.
EXCLUSIVE = ("watt", 0)


def clock():
    # Resuming across a reboot or a Linux time namespace change could make
    # monotonic timestamps from two attempts appear ordered by accident.
    boot = Path("/proc/sys/kernel/random/boot_id").read_text().strip()
    return {"boot_id": str(uuid.UUID(boot)), "time_namespace": Path("/proc/self/ns/time").stat().st_ino}


def admission(job):
    kind, index = job
    if type(index) is not int or index < 0 or (kind == "watt" and index != 0):
        raise ValueError("invalid dispatch group or split unit suite")
    return {"group": f"{kind}/{index}", "mode": "exclusive" if job == EXCLUSIVE else "parallel"}


def verify(records):
    """Check the timing proof for a subset or the complete reviewed inventory."""
    identity = clock()
    now = time.monotonic_ns()
    last_parallel = 0
    exclusive = None
    for job, group in records.items():
        timing = group.get("dispatch") if isinstance(group, dict) else None
        if not isinstance(timing, dict):
            raise ValueError("missing dispatch evidence")
        stamps = [timing.get(name) for name in ("queued_ns", "start_ns", "finish_ns")]
        if not all(type(value) is int for value in stamps) or not 0 < stamps[0] <= stamps[1] < stamps[2] <= now:
            raise ValueError("invalid dispatch interval")
        if timing != {**identity, **admission(job), "queued_ns": stamps[0],
                      "start_ns": stamps[1], "finish_ns": stamps[2]}:
            raise ValueError("dispatch clock, group or mode changed")
        if job == EXCLUSIVE:
            exclusive = stamps[0]
        else:
            last_parallel = max(last_parallel, stamps[2])
    if exclusive is not None and last_parallel > exclusive:
        raise ValueError("exclusive group submitted before parallel groups drained")


def dispatch(pool, jobs, execute, completed, save):
    """Dispatch missing jobs. The caller authenticates completed records and holds the run lease."""
    jobs = list(jobs)
    if not jobs or len(set(jobs)) != len(jobs) or not completed.keys() <= set(jobs):
        raise ValueError("invalid dispatch inventory")
    policy = {job: admission(job) for job in jobs}
    if any(passed is not True for passed, _, _ in completed.values()):
        raise ValueError("unfinished group in dispatch checkpoint")
    verify({job: result[2] for job, result in completed.items()})
    if EXCLUSIVE in completed and len(completed) != len(jobs):
        raise ValueError("exclusive receipt precedes pending parallel groups")

    identity = clock()
    results = dict(completed)

    def launch(job, queued):
        start = time.monotonic_ns()
        passed, output, group = execute(job)
        finish = time.monotonic_ns()
        if passed:
            timing = {**identity, **policy[job], "queued_ns": queued, "start_ns": start, "finish_ns": finish}
            group = {**group, "dispatch": timing}
        result = passed, output, group
        save(job, result)
        return result

    # Submit in the reviewed priority order. Wait for every completion,
    # including the receipt writer, before even queuing the exclusive job.
    futures = {job: pool.submit(launch, job, time.monotonic_ns())
               for job in jobs if job != EXCLUSIVE and job not in results}
    for job, future in futures.items():
        results[job] = future.result()
    if EXCLUSIVE in jobs and EXCLUSIVE not in results:
        if all(passed for passed, _, _ in results.values()):
            results[EXCLUSIVE] = pool.submit(launch, EXCLUSIVE, time.monotonic_ns()).result()
        else:
            results[EXCLUSIVE] = False, "cancelled before exclusive group\n", None
            save(EXCLUSIVE, results[EXCLUSIVE])
    verify({job: group for job, (passed, _, group) in results.items() if passed})
    return results
