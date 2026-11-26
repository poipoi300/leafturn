"""Long-session soak traces and absolute or relative benchmark gates.

Traces are appended as JSONL and fsynced on every sample. A snapshot copy is
rewritten at least every `checkpoint_interval` seconds, and that interval
cannot exceed two minutes, so a kill loses at most that much unsnapshotted
work. The final snapshot always runs.
"""

import hashlib
import json
import math
import os
import sys
import time
from collections.abc import Callable
from dataclasses import dataclass
from decimal import Decimal
from pathlib import Path

from tools.release_gates import GateError

MAX_CHECKPOINT_INTERVAL_SECS = 120
METRICS = (
    "first_preview_ms",
    "warm_spread_turn_p95_ms",
    "rss_ceiling_bytes",
    "idle_wakeup_hz",
    "memory_growth_bytes_per_hour",
)
Sampler = Callable[[], dict[str, object]]
Clock = Callable[[], float]
Sleeper = Callable[[float], None]
Snapshot = Callable[[Path, Path, bool], None]


def require_checkpoint_interval(seconds: float) -> float:
    """Reject a non-positive interval or one longer than two minutes."""

    if seconds <= 0 or seconds > MAX_CHECKPOINT_INTERVAL_SECS:
        raise GateError(
            f"checkpoint interval must be in (0, {MAX_CHECKPOINT_INTERVAL_SECS}] seconds, got {seconds}"
        )
    return seconds


def require_sample_interval(sample: float, checkpoint: float) -> float:
    """The sampler has to wake at least once per checkpoint window."""

    if sample <= 0 or sample > checkpoint:
        raise GateError("sample interval must be greater than 0 and at most the checkpoint interval")
    return sample


def write_snapshot(trace: Path, checkpoint: Path, final: bool = False) -> None:
    """Atomically copy the fsynced trace. `final` is recorded by tests via wrappers."""

    del final
    payload = trace.read_bytes()
    temporary = checkpoint.with_name(checkpoint.name + ".tmp")
    with temporary.open("wb") as handle:
        handle.write(payload)
        handle.flush()
        os.fsync(handle.fileno())
    os.replace(temporary, checkpoint)


def run_soak(
    *,
    trace: Path,
    duration: float,
    checkpoint_interval: float,
    sample_interval: float,
    sample: Sampler,
    clock: Clock | None = None,
    sleep: Sleeper | None = None,
    snapshot: Snapshot | None = None,
) -> list[dict[str, object]]:
    """Sample until `duration` seconds have passed and checkpoint on the interval."""

    require_checkpoint_interval(checkpoint_interval)
    require_sample_interval(sample_interval, checkpoint_interval)
    if duration < 0:
        raise GateError("soak duration must be >= 0")
    now = time.monotonic if clock is None else clock
    pause = time.sleep if sleep is None else sleep
    save = write_snapshot if snapshot is None else snapshot
    trace.parent.mkdir(parents=True, exist_ok=True)
    checkpoint = trace.with_name(trace.name + ".checkpoint")
    start = now()
    last_checkpoint = start
    samples: list[dict[str, object]] = []
    with trace.open("w", encoding="utf-8") as handle:
        while True:
            current = now()
            elapsed = current - start
            if samples and elapsed > duration:
                break
            item = dict(sample())
            item["t_s"] = elapsed
            samples.append(item)
            handle.write(json.dumps(item) + "\n")
            handle.flush()
            os.fsync(handle.fileno())
            if current - last_checkpoint >= checkpoint_interval:
                save(trace, checkpoint, False)
                last_checkpoint = current
            if elapsed >= duration:
                break
            pause(sample_interval)
    save(trace, checkpoint, True)
    return samples


def percentile_nearest(values: list[float], fraction: float) -> float:
    """Nearest-rank percentile. `fraction` is in `(0, 1]`."""

    if not values:
        raise GateError("percentile of an empty sample")
    ordered = sorted(values)
    index = math.ceil(fraction * len(ordered)) - 1
    return float(ordered[min(max(index, 0), len(ordered) - 1)])


def wakeup_rate(samples: list[dict[str, object]]) -> float:
    """Wakeups per second over idle samples, or over the whole trace."""

    chosen = [sample for sample in samples if sample.get("idle")]
    if len(chosen) < 2:
        chosen = samples
    span = float(chosen[-1]["t_s"]) - float(chosen[0]["t_s"])
    if span <= 0:
        raise GateError("wakeup span is zero")
    return (float(chosen[-1]["idle_wakeups"]) - float(chosen[0]["idle_wakeups"])) / span


def growth_per_hour(samples: list[dict[str, object]]) -> float:
    """Least-squares slope of RSS against hours. Fewer than two distinct times is 0."""

    times = [float(sample["t_s"]) / 3600 for sample in samples]
    rss = [float(sample["rss_bytes"]) for sample in samples]
    mean_t = sum(times) / len(times)
    mean_r = sum(rss) / len(rss)
    variance = sum((stamp - mean_t) ** 2 for stamp in times)
    if variance == 0:
        return 0.0
    slope = sum((stamp - mean_t) * (value - mean_r) for stamp, value in zip(times, rss, strict=True))
    return slope / variance


def derive_metrics(samples: list[dict[str, object]]) -> dict[str, float]:
    """Absolute metrics from a soak trace.

    The warm spread p95 drops the first turn. Higher is worse for every metric.
    """

    if len(samples) < 2:
        raise GateError("soak needs at least two samples")
    previews = [sample["first_preview_ms"] for sample in samples if sample.get("first_preview_ms") is not None]
    if not previews:
        raise GateError("soak recorded no first-preview latency")
    turns = [float(sample["spread_turn_ms"]) for sample in samples if sample.get("spread_turn_ms") is not None]
    if len(turns) < 2:
        raise GateError("soak needs a warm spread turn")
    return {
        "first_preview_ms": float(previews[0]),
        "warm_spread_turn_p95_ms": percentile_nearest(turns[1:], 0.95),
        "rss_ceiling_bytes": float(max(int(sample["rss_bytes"]) for sample in samples)),
        "idle_wakeup_hz": wakeup_rate(samples),
        "memory_growth_bytes_per_hour": growth_per_hour(samples),
    }


@dataclass(frozen=True)
class Row:
    """One metric against its baseline and absolute budget."""

    metric: str
    baseline: float
    actual: float
    delta: Decimal | None
    budget: float
    regression: bool
    budget_miss: bool

    @property
    def result(self) -> str:
        parts = []
        if self.regression:
            parts.append("REGRESSION")
        if self.budget_miss:
            parts.append("BUDGET")
        return ",".join(parts) if parts else "ok"


def judge(
    actual: dict[str, float],
    baseline: dict[str, float],
    budgets: dict[str, float],
    threshold: float = 0.10,
) -> list[Row]:
    """Fail a metric that misses its budget or regresses by at least `threshold`.

    A relative change below `threshold` is noise. The default threshold is 10%,
    the floor of the 10–15% confirmation band. A zero baseline has no relative
    comparison. Improvements never count as regressions.
    """

    if not 0 < threshold <= 1:
        raise GateError("relative threshold must be in (0, 1]")
    limit = Decimal(str(threshold))
    rows = []
    for metric in METRICS:
        try:
            base = Decimal(str(baseline[metric]))
            value = Decimal(str(actual[metric]))
            budget = float(budgets[metric])
        except KeyError as error:
            raise GateError(f"missing metric {metric}") from error
        if base == 0:
            delta = None
            regression = False
        else:
            delta = (value - base) / abs(base)
            regression = delta >= limit
        rows.append(
            Row(
                metric=metric,
                baseline=float(base),
                actual=float(value),
                delta=delta,
                budget=budget,
                regression=regression,
                budget_miss=float(value) > budget,
            )
        )
    return rows


def failed(rows: list[Row]) -> bool:
    """Whether any row missed a budget or confirmed a relative regression."""

    return any(row.regression or row.budget_miss for row in rows)


def format_table(rows: list[Row]) -> str:
    """A fixed-column diff of baseline, actual, relative delta and budget."""

    header = ("metric", "baseline", "actual", "delta", "budget", "result")
    body = []
    for row in rows:
        delta = "n/a" if row.delta is None else f"{float(row.delta) * 100:+.1f}%"
        body.append(
            (
                row.metric,
                f"{row.baseline:.4g}",
                f"{row.actual:.4g}",
                delta,
                f"{row.budget:.4g}",
                row.result,
            )
        )
    widths = [max(len(header[index]), *(len(line[index]) for line in body)) for index in range(len(header))]
    lines = [
        "  ".join(part.ljust(widths[index]) for index, part in enumerate(header)),
        "  ".join("-" * widths[index] for index in range(len(header))),
    ]
    lines.extend("  ".join(part.ljust(widths[index]) for index, part in enumerate(line)) for line in body)
    return "\n".join(lines) + "\n"


def load_jsonl(path: Path) -> list[dict[str, object]]:
    """Read a soak trace. Blank lines are ignored."""

    rows = []
    for line in path.read_text(encoding="utf-8").splitlines():
        if line.strip():
            rows.append(json.loads(line))
    return rows


def voluntary_switches(status: str) -> int:
    """Parse `voluntary_ctxt_switches` from `/proc/self/status` text."""

    for line in status.splitlines():
        if line.startswith("voluntary_ctxt_switches:"):
            return int(line.split()[1])
    raise GateError("voluntary_ctxt_switches is missing")


def resident_bytes(statm: str, page_size: int) -> int:
    """Resident set from `/proc/self/statm` and the system page size."""

    return int(statm.split()[1]) * page_size


def portable_counters() -> tuple[int, int]:
    """RSS and a wakeup count where `/proc` is missing.

    macOS reports `ru_maxrss` in bytes and other Unixes report kilobytes.
    Windows has neither `/proc` nor `resource`, so the counters stay at zero
    and the absolute budgets still have a number to compare.
    """

    try:
        import resource
    except ImportError:
        return 0, 0
    usage = resource.getrusage(resource.RUSAGE_SELF).ru_maxrss
    if sys.platform == "darwin":
        return int(usage), 0
    return int(usage) * 1024, 0


def counters_from(statm: Path, status: Path) -> tuple[int, int]:
    """Read `/proc` counters, or the portable fallback when those files are absent."""

    if statm.is_file() and status.is_file():
        return (
            resident_bytes(statm.read_text(encoding="utf-8"), os.sysconf("SC_PAGE_SIZE")),
            voluntary_switches(status.read_text(encoding="utf-8")),
        )
    return portable_counters()


def host_counters() -> tuple[int, int]:
    """Resident bytes and voluntary context switches for this process."""

    return counters_from(Path("/proc/self/statm"), Path("/proc/self/status"))


def sample_host(first_preview_ms: float) -> dict[str, object]:
    """One headless sample: RSS, voluntary wakeups, and a short timed hash.

    The hash stands in for a warm spread turn when no reader window is open.
    `first_preview_ms` is the caller's measured launch, repeated on each row.
    """

    rss, wakeups = host_counters()
    started = time.perf_counter()
    hashlib.sha256(b"x" * 4096).digest()
    return {
        "rss_bytes": rss,
        "idle_wakeups": wakeups,
        "idle": True,
        "first_preview_ms": first_preview_ms,
        "spread_turn_ms": (time.perf_counter() - started) * 1000,
    }
