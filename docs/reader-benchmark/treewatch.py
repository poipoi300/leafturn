#!/usr/bin/env -S python3 -I
"""Samples a process tree's memory, and its CPU and wakeups at rest.

usage: python3 -I treewatch.py PID OUT.jsonl [SECONDS]

Takes the place of memwatch in reader-session.sh (``MEMWATCH``). Every SECONDS
(default 0.5) it writes the summed RSS, with its anonymous, file and
shared-memory parts, and PSS of PID and every descendant, until PID exits.
``peak_rss_mib`` also takes the kernel's high-water mark (``VmHWM``) when the
tree is one process, so a peak between two samples is not missed.

When ``PROBE_OUT`` names the probe's record file, it also waits for the probe's
``{"idle":true}`` line and measures a window inside that rest (``IDLE_SKIP``
seconds after it starts, for ``IDLE_SPAN`` seconds): every thread's on-CPU
nanoseconds (``schedstat``) and context switches, voluntary and not
(``status``), as deltas per thread. A thread that exits inside the window adds
nothing and one that starts adds all it did; both are counted. The tree's
utime and stime (``stat``), which keep exited threads' time but count in clock
ticks, cross-check the CPU. ``/proc/<pid>/schedstat`` is not used for the whole
process: it reports the main thread only. The last line is ``{"idle": {...}}``,
or ``{"idle": null}`` when the rest was never seen. Linux only.
"""

import json
import os
import sys
import time
from collections.abc import Iterable, Mapping, Sequence
from pathlib import Path

PROC = Path("/proc")

type Threads = dict[tuple[int, int], tuple[int, int]]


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


def field_int(text: str, name: str) -> int:
    """The first number of the `name:` line of a /proc status file, or 0."""
    for line in text.splitlines():
        if line.startswith(name + ":"):
            return int(line.split()[1])
    return 0


def memory(pids: Iterable[int]) -> dict[str, float | int]:
    """Summed RSS and its parts, the high-water mark and PSS of `pids` in
    MiB, and how many of them answered."""
    fields = ("VmRSS", "VmHWM", "RssAnon", "RssFile", "RssShmem")
    totals = dict.fromkeys(fields, 0)
    pss = alive = 0
    for pid in pids:
        try:
            status = (PROC / str(pid) / "status").read_text()
            pss += field_int((PROC / str(pid) / "smaps_rollup").read_text(), "Pss")
        except OSError:
            continue
        for name in fields:
            totals[name] += field_int(status, name)
        alive += 1
    rss = totals["VmRSS"] / 1024
    # High-water marks of several processes need not coincide: sum only one.
    peak = max(rss, totals["VmHWM"] / 1024) if alive == 1 else rss
    return {
        "rss_mib": rss,
        "peak_rss_mib": peak,
        "anon_mib": totals["RssAnon"] / 1024,
        "file_mib": totals["RssFile"] / 1024,
        "shmem_mib": totals["RssShmem"] / 1024,
        "pss_mib": pss / 1024,
        "processes": alive,
    }


def threads(pids: Iterable[int]) -> Threads:
    """On-CPU nanoseconds and context switches of each live thread of
    `pids`, keyed by (pid, tid)."""
    found: Threads = {}
    for pid in pids:
        try:
            tasks = list((PROC / str(pid) / "task").iterdir())
        except OSError:
            continue
        for task in tasks:
            try:
                cpu_ns = int((task / "schedstat").read_text().split()[0])
                status = (task / "status").read_text()
            except OSError:
                continue
            switches = field_int(status, "voluntary_ctxt_switches") + field_int(
                status, "nonvoluntary_ctxt_switches"
            )
            found[(pid, int(task.name))] = (cpu_ns, switches)
    return found


def group_ticks(pids: Iterable[int]) -> int:
    """utime plus stime of `pids`, exited threads included, in clock ticks."""
    total = 0
    for pid in pids:
        try:
            fields = (PROC / str(pid) / "stat").read_text().rsplit(")", 1)[1].split()
        except OSError:
            continue
        total += int(fields[11]) + int(fields[12])
    return total


def deltas(begin: Mapping[tuple[int, int], tuple[int, int]], end: Threads) -> dict[str, int]:
    """CPU nanoseconds and switches between two snapshots, per thread: a
    thread gone by `end` adds nothing, one new at `end` adds all it has."""
    cpu_ns = switches = 0
    for key, (cpu, count) in end.items():
        cpu_then, count_then = begin.get(key, (0, 0))
        cpu_ns += cpu - cpu_then
        switches += count - count_then
    return {
        "cpu_ns": cpu_ns,
        "switches": switches,
        "exited": len(begin.keys() - end.keys()),
        "started": len(end.keys() - begin.keys()),
        "threads": len(end),
    }


def rest(
    begin: Threads, end: Threads, ticks: int, seconds: float, *, ticks_per_second: int
) -> dict[str, float | int]:
    """The idle record of a window of `seconds`."""
    change = deltas(begin, end)
    return {
        "seconds": round(seconds, 3),
        "cpu_percent": 100 * change["cpu_ns"] / 1e9 / seconds,
        "tick_cpu_percent": 100 * ticks / ticks_per_second / seconds,
        "switches_per_s": change["switches"] / seconds,
        "threads": change["threads"],
        "exited": change["exited"],
        "started": change["started"],
    }


def idle_seen(probe: Path | None) -> bool:
    if probe is None:
        return False
    try:
        return '{"idle":true' in probe.read_text()
    except OSError:
        return False


def main(argv: Sequence[str]) -> None:
    pid, out = int(argv[1]), Path(argv[2])
    ticks_per_second = os.sysconf("SC_CLK_TCK")
    interval = float(argv[3]) if len(argv) > 3 else 0.5
    probe = Path(os.environ["PROBE_OUT"]) if os.environ.get("PROBE_OUT") else None
    skip = float(os.environ.get("IDLE_SKIP", "2"))
    span = float(os.environ.get("IDLE_SPAN", "6"))
    started = time.monotonic()
    idle_at: float | None = None
    window: tuple[float, Threads, int] | None = None
    result: dict[str, float | int] | None = None
    with out.open("w") as sink:
        while (PROC / str(pid)).exists():
            now = time.monotonic()
            pids = descendants(pid)
            sample = {"t": round(now - started, 3), **memory(pids)}
            sink.write(json.dumps(sample) + "\n")
            sink.flush()
            if idle_at is None and idle_seen(probe):
                idle_at = now
            if idle_at is not None and window is None and now >= idle_at + skip:
                window = (now, threads(pids), group_ticks(pids))
            if window is not None and result is None and now >= window[0] + span:
                at, begin, ticks = window
                result = rest(
                    begin, threads(pids), group_ticks(pids) - ticks, now - at,
                    ticks_per_second=ticks_per_second,
                )
            time.sleep(interval)
        sink.write(json.dumps({"idle": result}) + "\n")


if __name__ == "__main__":
    main(sys.argv)
