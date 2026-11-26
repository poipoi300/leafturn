#!/usr/bin/env -S python3 -I
"""Samples a process tree's memory, and its CPU and wakeups at rest.

usage: python3 -I treewatch.py PID OUT.jsonl [SECONDS]

Takes the place of memwatch in reader-session.sh (``MEMWATCH``). Every SECONDS
(default 0.5) it writes the summed RSS, with its anonymous, file and
shared-memory parts, and PSS of PID and every descendant, until PID exits. When ``PROBE_OUT`` names the probe's record file, it also
waits for the probe's ``{"idle":true}`` line and, over a window inside that
rest (``IDLE_SKIP`` seconds after it starts, for ``IDLE_SPAN`` seconds), sums
the tree's on-CPU time from every thread's ``schedstat`` and its context
switches, voluntary and not, from every thread's ``status``. The last line is
``{"idle": {...}}``, or ``{"idle": null}`` when the rest was never seen.
Linux only: everything comes from ``/proc``.
"""

import json
import os
import sys
import time
from pathlib import Path

PROC = Path("/proc")


def children() -> dict[int, list[int]]:
    """Maps each pid to the pids whose parent it is."""
    tree: dict[int, list[int]] = {}
    for entry in PROC.iterdir():
        if not entry.name.isdigit():
            continue
        try:
            stat = (entry / "stat").read_text()
        except OSError:
            continue
        # The command name is in parentheses and may hold spaces.
        parent = int(stat.rsplit(")", 1)[1].split()[1])
        tree.setdefault(parent, []).append(int(entry.name))
    return tree


def descendants(root: int) -> list[int]:
    """`root` and every process below it."""
    tree = children()
    found, stack = [], [root]
    while stack:
        pid = stack.pop()
        found.append(pid)
        stack.extend(tree.get(pid, []))
    return found


def field_kib(text: str, name: str) -> int:
    for line in text.splitlines():
        if line.startswith(name + ":"):
            return int(line.split()[1])
    return 0


def memory(pids: list[int]) -> dict:
    """Summed RSS, its anonymous, file and shared-memory parts, and PSS of
    `pids`, in MiB, and the count that answered."""
    fields = ("VmRSS", "RssAnon", "RssFile", "RssShmem")
    totals = dict.fromkeys(fields, 0)
    pss = alive = 0
    for pid in pids:
        try:
            status = (PROC / str(pid) / "status").read_text()
            pss += field_kib((PROC / str(pid) / "smaps_rollup").read_text(), "Pss")
        except OSError:
            continue
        for name in fields:
            totals[name] += field_kib(status, name)
        alive += 1
    return {
        "rss_mib": totals["VmRSS"] / 1024,
        "anon_mib": totals["RssAnon"] / 1024,
        "file_mib": totals["RssFile"] / 1024,
        "shmem_mib": totals["RssShmem"] / 1024,
        "pss_mib": pss / 1024,
        "processes": alive,
    }


def activity(pids: list[int]) -> dict:
    """On-CPU nanoseconds and context switches of every thread of `pids`."""
    cpu_ns = switches = threads = 0
    for pid in pids:
        try:
            tasks = list((PROC / str(pid) / "task").iterdir())
        except OSError:
            continue
        for task in tasks:
            try:
                cpu_ns += int((task / "schedstat").read_text().split()[0])
                status = (task / "status").read_text()
            except OSError:
                continue
            switches += field_kib(status, "voluntary_ctxt_switches")
            switches += field_kib(status, "nonvoluntary_ctxt_switches")
            threads += 1
    return {"cpu_ns": cpu_ns, "switches": switches, "threads": threads}


def idle_seen(probe: Path | None) -> bool:
    if probe is None:
        return False
    try:
        return '{"idle":true' in probe.read_text()
    except OSError:
        return False


def main() -> None:
    pid, out = int(sys.argv[1]), Path(sys.argv[2])
    interval = float(sys.argv[3]) if len(sys.argv) > 3 else 0.5
    probe = Path(os.environ["PROBE_OUT"]) if os.environ.get("PROBE_OUT") else None
    skip = float(os.environ.get("IDLE_SKIP", "2"))
    span = float(os.environ.get("IDLE_SPAN", "6"))
    started = time.monotonic()
    idle_at = window = None
    begin = None
    result = None
    with out.open("w") as sink:
        while (PROC / str(pid)).exists():
            now = time.monotonic()
            pids = descendants(pid)
            sample = {"t": round(now - started, 3), **memory(pids)}
            sink.write(json.dumps(sample) + "\n")
            sink.flush()
            if idle_at is None and idle_seen(probe):
                idle_at = now
            if idle_at is not None and begin is None and now >= idle_at + skip:
                begin, window = activity(pids), now
            if begin is not None and result is None and now >= window + span:
                end = activity(pids)
                seconds = now - window
                result = {
                    "seconds": round(seconds, 3),
                    "cpu_percent": 100 * (end["cpu_ns"] - begin["cpu_ns"]) / 1e9 / seconds,
                    "switches_per_s": (end["switches"] - begin["switches"]) / seconds,
                    "threads": end["threads"],
                }
            time.sleep(interval)
        sink.write(json.dumps({"idle": result}) + "\n")


if __name__ == "__main__":
    main()
