"""Long-session soak traces and absolute or relative benchmark gates.

Traces are appended as JSONL and fsynced on every sample. A snapshot copy is
rewritten at least every `checkpoint_interval` seconds, and that interval
cannot exceed two minutes, so a kill loses at most that much unsnapshotted
work. The final snapshot always runs.

A synthetic harness sample is labeled `probe_kind: synthetic-harness`. Its
hash timing and `--help` latency are never stored as `first_preview_ms` or
`warm_spread_turn_p95_ms`. Those names are only filled from a reader probe.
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
SYNTHETIC = "synthetic-harness"
READER = "reader-probe"
METRICS = (
    "first_preview_ms",
    "warm_spread_turn_p95_ms",
    "rss_ceiling_bytes",
    "idle_wakeup_hz",
    "memory_growth_bytes_per_hour",
)
READER_METRICS = ("first_preview_ms", "warm_spread_turn_p95_ms")
Sampler = Callable[[], dict[str, object]]
Clock = Callable[[], float]
Sleeper = Callable[[float], None]
Snapshot = Callable[[Path, Path, bool], None]


def _finite(name: str, value: float) -> float:
    if isinstance(value, bool) or isinstance(value, (int, float)) and not math.isfinite(float(value)):
        raise GateError(f"{name} must be finite, got {value!r}")
    if not isinstance(value, (int, float)):
        raise GateError(f"{name} must be finite, got {value!r}")
    return float(value)


def require_checkpoint_interval(seconds: float) -> float:
    """Reject a non-finite, non-positive interval or one longer than two minutes."""

    seconds = _finite("checkpoint interval", seconds)
    if seconds <= 0 or seconds > MAX_CHECKPOINT_INTERVAL_SECS:
        raise GateError(
            f"checkpoint interval must be in (0, {MAX_CHECKPOINT_INTERVAL_SECS}] seconds, got {seconds}"
        )
    return seconds


def require_sample_interval(sample: float, checkpoint: float) -> float:
    """The sampler has to wake at least once per checkpoint window."""

    sample = _finite("sample interval", sample)
    checkpoint = _finite("checkpoint interval", checkpoint)
    if sample <= 0 or sample > checkpoint:
        raise GateError("sample interval must be greater than 0 and at most the checkpoint interval")
    return sample


def write_snapshot(trace: Path, checkpoint: Path, final: bool = False) -> None:
    """Atomically copy the fsynced trace and fsync its directory on POSIX.

    `final` is recorded by tests via wrappers.
    """

    del final
    payload = trace.read_bytes()
    temporary = checkpoint.with_name(checkpoint.name + ".tmp")
    with temporary.open("wb") as handle:
        handle.write(payload)
        handle.flush()
        os.fsync(handle.fileno())
    os.replace(temporary, checkpoint)
    if os.name == "posix":
        directory = os.open(checkpoint.parent, os.O_RDONLY)
        try:
            os.fsync(directory)
        finally:
            os.close(directory)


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
    """Sample until `duration` seconds have passed and checkpoint on the interval.

    Sleep is clamped so the next wake cannot be asked to pass the checkpoint
    deadline or the duration.
    """

    require_checkpoint_interval(checkpoint_interval)
    require_sample_interval(sample_interval, checkpoint_interval)
    duration = _finite("soak duration", duration)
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
            if elapsed >= duration:
                break
            since = current - last_checkpoint
            window_left = checkpoint_interval - since
            if window_left <= 0:
                save(trace, checkpoint, False)
                last_checkpoint = current
                window_left = checkpoint_interval
            delay = min(sample_interval, duration - elapsed, window_left)
            if delay > 0:
                pause(delay)
    save(trace, checkpoint, True)
    return samples


def percentile_nearest(values: list[float], fraction: float) -> float:
    """Nearest-rank percentile. `fraction` is in `(0, 1]`."""

    if not values:
        raise GateError("percentile of an empty sample")
    ordered = sorted(values)
    index = math.ceil(fraction * len(ordered)) - 1
    return float(ordered[min(max(index, 0), len(ordered) - 1)])


def wakeup_rate(samples: list[dict[str, object]]) -> float | None:
    """Wakeups per second across consecutive idle samples only.

    An active sample between two idle phases is not part of either pair, so
    its context switches are not counted. Missing counters are unavailable,
    not zero. Counters that go backwards are an error.
    """

    if any(sample.get("idle_wakeups") is None for sample in samples):
        return None
    wakes = 0.0
    span = 0.0
    for prev, curr in zip(samples, samples[1:], strict=False):
        if prev.get("idle") is not True or curr.get("idle") is not True:
            continue
        delta_w = float(curr["idle_wakeups"]) - float(prev["idle_wakeups"])
        delta_t = float(curr["t_s"]) - float(prev["t_s"])
        if delta_w < 0 or delta_t < 0:
            raise GateError("idle counters must be monotonic")
        wakes += delta_w
        span += delta_t
    if span <= 0:
        raise GateError("wakeup span is zero")
    if not math.isfinite(wakes / span):
        raise GateError("wakeup rate must be finite")
    return wakes / span


def growth_per_hour(samples: list[dict[str, object]]) -> float | None:
    """Least-squares slope of RSS against hours.

    Fewer than two distinct times is 0. A missing RSS sample is unavailable,
    not a zero-byte pass. A negative slope is kept so a shrinking process is
    not reported as growth.
    """

    if any(sample.get("rss_bytes") is None for sample in samples):
        return None
    times = [_finite("sample time", float(sample["t_s"])) / 3600 for sample in samples]
    rss = [_finite("rss", float(sample["rss_bytes"])) for sample in samples]
    mean_t = sum(times) / len(times)
    mean_r = sum(rss) / len(rss)
    variance = sum((stamp - mean_t) ** 2 for stamp in times)
    if variance == 0:
        return 0.0
    slope = sum((stamp - mean_t) * (value - mean_r) for stamp, value in zip(times, rss, strict=True))
    slope = slope / variance
    if not math.isfinite(slope):
        raise GateError("memory growth must be finite")
    return slope


def _probe_kind(samples: list[dict[str, object]]) -> str:
    kinds = {str(sample.get("probe_kind", READER)) for sample in samples}
    if kinds == {SYNTHETIC}:
        return SYNTHETIC
    if kinds == {READER}:
        return READER
    raise GateError(f"soak trace mixes probe kinds: {sorted(kinds)}")


def derive_metrics(samples: list[dict[str, object]]) -> dict[str, float | None]:
    """Absolute metrics from a soak trace.

    Synthetic harness rows leave the reader metrics empty. A reader probe fills
    them from `first_preview_ms` and `spread_turn_ms`. The warm spread p95
    drops the first turn. Higher is worse for every metric.
    """

    if len(samples) < 2:
        raise GateError("soak needs at least two samples")
    kind = _probe_kind(samples)
    for sample in samples:
        if sample.get("t_s") is not None:
            _finite("sample time", float(sample["t_s"]))
    preview: float | None = None
    warm: float | None = None
    if kind == READER:
        previews = [
            _finite("first preview", float(sample["first_preview_ms"]))
            for sample in samples
            if sample.get("first_preview_ms") is not None
        ]
        if not previews:
            raise GateError("soak recorded no first-preview latency")
        turns = [
            _finite("spread turn", float(sample["spread_turn_ms"]))
            for sample in samples
            if sample.get("spread_turn_ms") is not None
        ]
        if len(turns) < 2:
            raise GateError("soak needs a warm spread turn")
        preview = previews[0]
        warm = percentile_nearest(turns[1:], 0.95)
    return {
        "probe_kind": kind,
        "first_preview_ms": preview,
        "warm_spread_turn_p95_ms": warm,
        "rss_ceiling_bytes": _rss_ceiling(samples),
        "idle_wakeup_hz": wakeup_rate(samples),
        "memory_growth_bytes_per_hour": growth_per_hour(samples),
    }


def _rss_ceiling(samples: list[dict[str, object]]) -> float | None:
    if any(sample.get("rss_bytes") is None for sample in samples):
        return None
    return float(max(_finite("rss", float(sample["rss_bytes"])) for sample in samples))


@dataclass(frozen=True)
class Row:
    """One metric against its baseline and absolute budget."""

    metric: str
    baseline: float | None
    actual: float | None
    delta: Decimal | None
    budget: float
    regression: bool
    budget_miss: bool

    @property
    def result(self) -> str:
        if self.actual is None:
            return "UNAVAILABLE"
        parts = []
        if self.regression:
            parts.append("REGRESSION")
        if self.budget_miss:
            parts.append("BUDGET")
        return ",".join(parts) if parts else "ok"


def judge(
    actual: dict[str, float | None],
    baseline: dict[str, float | None],
    budgets: dict[str, float],
    threshold: float = 0.10,
) -> list[Row]:
    """Fail a metric that misses its budget or regresses by at least `threshold`.

    A relative change below `threshold` is noise. The default threshold is 10%,
    the floor of the 10–15% confirmation band. A zero baseline has no relative
    comparison. Improvements never count as regressions. A negative memory
    slope is not growing, so it is not a relative regression; the absolute
    ceiling still applies once the slope is positive. Missing values are
    `UNAVAILABLE` rather than a zero that passes.
    """

    threshold = _finite("relative threshold", threshold)
    if not 0 < threshold <= 1:
        raise GateError("relative threshold must be in (0, 1]")
    limit = Decimal(str(threshold))
    rows = []
    for metric in METRICS:
        if metric not in actual or metric not in baseline or metric not in budgets:
            raise GateError(f"missing metric {metric}")
        budget = _finite(f"{metric} budget", float(budgets[metric]))
        raw_base = baseline[metric]
        raw_value = actual[metric]
        if raw_value is None:
            rows.append(
                Row(
                    metric=metric,
                    baseline=None if raw_base is None else _finite(metric, float(raw_base)),
                    actual=None,
                    delta=None,
                    budget=budget,
                    regression=False,
                    budget_miss=False,
                )
            )
            continue
        if raw_base is None:
            value = _finite(metric, float(raw_value))
            rows.append(
                Row(
                    metric=metric,
                    baseline=None,
                    actual=value,
                    delta=None,
                    budget=budget,
                    regression=False,
                    budget_miss=value > budget,
                )
            )
            continue
        base = Decimal(str(_finite(metric, float(raw_base))))
        value = Decimal(str(_finite(metric, float(raw_value))))
        if metric == "memory_growth_bytes_per_hour" and value <= 0:
            delta = None if base == 0 else (value - base) / abs(base)
            regression = False
        elif base == 0:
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


def failed(rows: list[Row], *, allow_unavailable: bool = False) -> bool:
    """Whether any row missed a budget, regressed, or lacked a measurement."""

    for row in rows:
        if row.actual is None:
            if not allow_unavailable:
                return True
            continue
        if row.regression or row.budget_miss:
            return True
    return False


def format_table(rows: list[Row]) -> str:
    """A fixed-column diff of baseline, actual, relative delta and budget."""

    header = ("metric", "baseline", "actual", "delta", "budget", "result")
    body = []
    for row in rows:
        delta = "n/a" if row.delta is None else f"{float(row.delta) * 100:+.1f}%"
        body.append(
            (
                row.metric,
                "n/a" if row.baseline is None else f"{row.baseline:.4g}",
                "n/a" if row.actual is None else f"{row.actual:.4g}",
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


def _summary_number(value: object, name: str) -> float | None:
    if isinstance(value, dict):
        if not value.get("n"):
            return None
        return _finite(name, float(value["p95"]))
    if isinstance(value, (int, float)) and not isinstance(value, bool):
        return _finite(name, float(value))
    return None


def reader_samples_from_probe(rows: list[dict[str, object]]) -> list[dict[str, object]]:
    """Turn `lt-app --probe` JSONL into reader-probe soak samples.

    A summary line (`"summary": true`) contributes `first_preview_ms` only.
    Its aggregate `input_to_paint_ms` is not another turn. Per-second rows
    keep `t` as `t_s` when they have one, and their `input_to_paint_ms` p95
    is the spread turn. RSS is absent unless that row carried `rss_bytes`.
    """

    if rows and all(row.get("probe_kind") == READER and "spread_turn_ms" in row for row in rows):
        return rows
    previews: list[float] = []
    turns: list[float] = []
    rss: list[object] = []
    wakeups: list[object] = []
    stamps: list[float | None] = []
    for row in rows:
        raw_preview = row.get("first_preview_ms")
        if isinstance(raw_preview, list):
            previews.extend(_finite("first preview", float(item)) for item in raw_preview)
        elif isinstance(raw_preview, (int, float)) and not isinstance(raw_preview, bool):
            previews.append(_finite("first preview", float(raw_preview)))
        if row.get("summary") is True:
            continue
        for milestone in row.get("milestones") or []:
            if isinstance(milestone, list) and milestone and milestone[0] == "preview":
                previews.append(_finite("first preview", float(milestone[1])))
        turn = _summary_number(row.get("input_to_paint_ms"), "spread turn")
        if turn is None and row.get("spread_turn_ms") is not None:
            turn = _finite("spread turn", float(row["spread_turn_ms"]))
        if turn is None:
            continue
        turns.append(turn)
        rss.append(row["rss_bytes"] if "rss_bytes" in row else None)
        wakeups.append(row["idle_wakeups"] if "idle_wakeups" in row else None)
        stamp = row.get("t")
        if isinstance(stamp, (int, float)) and not isinstance(stamp, bool):
            stamps.append(float(stamp))
        else:
            stamps.append(None)
    if not previews:
        raise GateError("reader probe recorded no first preview")
    if not turns:
        raise GateError("reader probe needs a warm spread turn")
    return [
        {
            "probe_kind": READER,
            "t_s": float(index) if stamps[index] is None else stamps[index],
            "first_preview_ms": previews[0],
            "spread_turn_ms": turn,
            "rss_bytes": rss[index],
            "idle_wakeups": wakeups[index],
            "idle": True if wakeups[index] is not None else None,
        }
        for index, turn in enumerate(turns)
    ]


def voluntary_switches(status: str) -> int:
    """Parse `voluntary_ctxt_switches` from `/proc/self/status` text."""

    for line in status.splitlines():
        if line.startswith("voluntary_ctxt_switches:"):
            return int(line.split()[1])
    raise GateError("voluntary_ctxt_switches is missing")


def resident_bytes(statm: str, page_size: int) -> int:
    """Resident set from `/proc/self/statm` and the system page size."""

    return int(statm.split()[1]) * page_size


def portable_counters() -> tuple[int | None, int | None]:
    """RSS and a wakeup count where `/proc` is missing.

    macOS reports `ru_maxrss` in bytes and other Unixes report kilobytes.
    Wakeups are unavailable from `getrusage`, and Windows has neither source.
    Missing counters are `None`, not a zero that passes an absolute budget.
    """

    try:
        import resource
    except ImportError:
        return None, None
    usage = resource.getrusage(resource.RUSAGE_SELF).ru_maxrss
    if sys.platform == "darwin":
        return int(usage), None
    return int(usage) * 1024, None


def counters_from(statm: Path, status: Path) -> tuple[int | None, int | None]:
    """Read `/proc` counters, or the portable fallback when those files are absent."""

    if statm.is_file() and status.is_file():
        return (
            resident_bytes(statm.read_text(encoding="utf-8"), os.sysconf("SC_PAGE_SIZE")),
            voluntary_switches(status.read_text(encoding="utf-8")),
        )
    return portable_counters()


def host_counters() -> tuple[int | None, int | None]:
    """Resident bytes and voluntary context switches for this process."""

    return counters_from(Path("/proc/self/statm"), Path("/proc/self/status"))


def sample_host(launch_ms: float) -> dict[str, object]:
    """One synthetic sample: RSS, voluntary wakeups, and a short timed hash.

    The hash and `launch_ms` stay under harness names. They are not a reader
    first preview or a spread turn.
    """

    launch_ms = _finite("harness launch", launch_ms)
    rss, wakeups = host_counters()
    started = time.perf_counter()
    hashlib.sha256(b"x" * 4096).digest()
    return {
        "probe_kind": SYNTHETIC,
        "rss_bytes": rss,
        "idle_wakeups": wakeups,
        "idle": True if wakeups is not None else None,
        "harness_launch_ms": launch_ms,
        "harness_hash_ms": (time.perf_counter() - started) * 1000,
    }
