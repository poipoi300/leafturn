"""Summarises a bench.sh series: summary.json and summary.md in OUT_DIR.

usage: python3 -I summarize.py OUT_DIR

Percentiles are nearest-rank, as the probe's own. Every attempted run and
turn counts: an open run that recorded no open, or failed, takes infinity for
each of its times, and so does a turn that never became readable (it left no
sample) or never became full. A percentile that lands on one reads "never"
and misses its gate. A turns run that failed before its summary is charged
the turns its scenario could have scheduled and did not sample. summary.json writes
infinity as the string "never". The prime runs fill the shader cache and are
not samples.
"""

import json
import math
import sys
from collections.abc import Iterable, Mapping, Sequence
from pathlib import Path
from typing import Any

# The budgets of issue #54 (PLAN §12 at a174ac4), in milliseconds unless noted.
BUDGETS = {
    "launch_p95": 1200,
    "readable_p95": 350,
    "full_p95": 600,
    "turn_p95": 50,
    "turn_p99": 85,
    "readiness": 0.90,
    "tree_mib": 900,
}
NEVER = math.inf
# Readable within one 60 Hz refresh: the previews were already decoded.
REFRESH_MS = 1000 / 60

type Record = dict[str, Any]
type Stats = dict[str, float | int | None]


def rank(values: Sequence[float], p: float) -> float | None:
    """The nearest-rank `p` percentile of `values`, or None when empty."""
    if not values:
        return None
    ordered = sorted(values)
    return ordered[min(len(ordered), max(1, math.ceil(p * len(ordered)))) - 1]


def stats(values: Sequence[float]) -> Stats:
    return {
        "n": len(values),
        "never": sum(value == NEVER for value in values),
        "p50": rank(values, 0.50),
        "p95": rank(values, 0.95),
        "p99": rank(values, 0.99),
        "min": min(values, default=None),
        "max": max(values, default=None),
    }


def or_never(value: float | None) -> float:
    return NEVER if value is None else value


def lines(path: Path) -> list[Record]:
    if not path.exists():
        return []
    return [json.loads(line) for line in path.read_text().splitlines() if line.strip()]


def rss(line: Mapping[str, float]) -> float:
    return line["rss_mib"]


def load(run: Path) -> Record:
    meta = json.loads((run / "run.json").read_text())
    probe = lines(run / "probe.jsonl")
    watch = lines(run / "memwatch.jsonl")
    summary = next((line for line in probe if line.get("summary")), None)
    process = next((line for line in probe if line.get("process")), {})
    launch_unix = next((line["launch_unix_ms"] for line in probe if "launch_unix_ms" in line), None)
    exec_unix = (lines(run / "launch.json") or [{}])[0].get("exec_unix_ms")
    seconds = [line for line in probe if "t" in line and "window" in line]
    # Per-second samples, and the last generation's, flushed when the run ended.
    samples = [sample for line in probe if "window" in line for sample in line.get("samples", [])]
    memory = [line for line in watch if "rss_mib" in line]
    idle = next((line["idle"] for line in watch if "idle" in line), None)
    open_ = (summary or {}).get("open")
    pre_main = launch_unix - exec_unix if launch_unix and exec_unix else None
    return {
        **meta,
        "complete": summary is not None,
        "open": open_,
        "pre_main_ms": pre_main,
        "cold_launch_readable_ms": (
            pre_main + open_["launch_readable_ms"]
            if open_ and pre_main is not None and open_.get("launch_readable_ms") is not None
            else None
        ),
        "samples": samples,
        "summary": summary,
        "process": process,
        "viewports": sorted({tuple(line["viewport"]) for line in seconds if "viewport" in line}),
        "peak_rss_mib": max((line.get("peak_rss_mib", line["rss_mib"]) for line in memory), default=None),
        "peak_pss_mib": max((line["pss_mib"] for line in memory), default=None),
        # The RSS split at its peak: heap, mapped files, and shared memory
        # such as GPU buffers mapped into the process.
        "peak_split": max(memory, key=rss, default=None),
        "max_processes": max((line["processes"] for line in memory), default=None),
        "idle": idle,
    }


def scheduled_turns(scenario: str) -> int:
    """At most the turns a `turns:SECONDS` run schedules: one a second from
    six seconds in (the four-second settle, then the two-second lead) until
    the ten-second rest that ends the run. At the book's end one of them is
    a jump back to the start instead."""
    seconds = int(scenario.split(":", 1)[1])
    return max(0, seconds - 10 - 6 + 1)


def unsampled_turns(run: Record) -> int:
    """Turns of `run` that left no sample: abandoned before they became
    readable, or never reached because the run failed."""
    sampled = sum(sample["kind"] == "turn" for sample in run["samples"])
    inputs = run["summary"]["turn_inputs"] if run["complete"] else scheduled_turns(run["scenario"])
    return max(0, inputs - sampled)


def fmt(value: float | int | None, digits: int = 0) -> str:
    if value is None:
        return "—"
    if value == NEVER:
        return "never"
    if isinstance(value, float):
        return f"{value:.{digits}f}"
    return str(value)


def triple(values: Stats, digits: int = 0) -> str:
    return " / ".join(fmt(values[key], digits) for key in ("p50", "p95", "max"))


def never(values: Stats) -> str:
    return f" ({values['never']} of {values['n']} never)" if values["never"] else ""


def percent(value: float | None) -> str:
    return "—" if value is None else f"{value * 100:.1f}%"


def verdict(value: float | None, budget: float, below: bool = True) -> str:
    if value is None:
        return "not measured"
    if value == NEVER:
        return "**miss** (never reached)"
    return "pass" if (value <= budget if below else value >= budget) else "**miss**"


def jsonable(value: Any) -> Any:
    """`value` with infinity written as "never", which JSON cannot hold."""
    if isinstance(value, float) and value == NEVER:
        return "never"
    if isinstance(value, Mapping):
        return {key: jsonable(item) for key, item in value.items()}
    if isinstance(value, list | tuple):
        return [jsonable(item) for item in value]
    return value


def largest(values: Iterable[float | None]) -> float | None:
    return max((value for value in values if value is not None), default=None)


def opens(samples: Sequence[Record], profile: str, cache: str) -> Record | None:
    chosen = [
        run for run in samples
        if run["scenario"].startswith("open") and run["profile"] == profile and run["cache"] == cache
    ]
    if not chosen:
        return None
    done = [run for run in chosen if run["open"]]
    return {
        "runs": len(chosen),
        "done": len(done),
        "missing": [run["name"] for run in chosen if not run["open"]],
        "exec_to_readable_ms": stats([or_never(run["cold_launch_readable_ms"]) for run in chosen]),
        "open_to_readable_ms": stats([run["open"]["readable_ms"] if run["open"] else NEVER for run in chosen]),
        "open_to_full_ms": stats([or_never(run["open"]["full_ms"]) if run["open"] else NEVER for run in chosen]),
        "pre_main_ms": stats([run["pre_main_ms"] for run in done if run["pre_main_ms"] is not None]),
        "peak_tree_rss_mib": largest(run["peak_rss_mib"] for run in chosen),
        "pages": sorted({run["open"]["pages"] for run in done}),
        "viewports": sorted({v for run in done for v in run["viewports"]}),
        "book_resident": sorted({run["book_resident"] for run in chosen}),
        "app_resident": sorted({run["app_resident"] for run in chosen}),
        "stale_attached": sum(run["summary"]["stale_attached"] for run in done),
    }


def turns(samples: Sequence[Record], profile: str) -> Record | None:
    chosen = [run for run in samples if run["scenario"].startswith("turns") and run["profile"] == profile]
    if not chosen:
        return None
    done = [run for run in chosen if run["complete"]]
    spread = [s for run in chosen for s in run["samples"] if s["kind"] == "turn" and s["pages"] == 2]
    # An unsampled turn's page count is unknown: it counts as a spread turn,
    # which is the gate it could have missed.
    unsampled = sum(unsampled_turns(run) for run in chosen)
    attempted = len(spread) + unsampled
    full = [or_never(s["full_ms"]) for s in spread] + [NEVER] * unsampled
    readable = [s["readable_ms"] for s in spread] + [NEVER] * unsampled

    def total(key: str) -> int:
        return sum(run["summary"][key] for run in done)

    idle = [run["idle"] for run in done if run["idle"]]
    process = [run["process"] for run in done]
    return {
        "runs": len(chosen),
        "done": len(done),
        "missing": [run["name"] for run in chosen if not run["complete"]],
        "spread_turns": len(spread),
        "unsampled_turns": unsampled,
        "spread_turn_full_ms": stats(full),
        "spread_turn_readable_ms": stats(readable),
        "readiness": sum(s["ready"] for s in spread) / attempted if attempted else None,
        "preview_ready": sum(s["readable_ms"] <= REFRESH_MS for s in spread) / attempted if attempted else None,
        "stale_attached": total("stale_attached"),
        "superseded_frames": total("superseded_frames"),
        "abandoned": total("abandoned"),
        "stale_paints": total("stale_paints"),
        "attachments": total("attachments"),
        "idle_frames": total("idle_frames"),
        "peak_tracked_mib": largest(line.get("peak_tracked_mib") for line in process),
        "tracked_cap_mib": largest(line.get("tracked_cap_mib") for line in process),
        "peak_page_atlas_mib": largest(run["summary"]["peak_page_atlas_mib"] for run in done),
        "peak_charged_mib": largest(line.get("peak_charged_mib") for line in process),
        "charged_cap_mib": largest(line.get("charged_cap_mib") for line in process),
        "peak_tree_rss_mib": largest(run["peak_rss_mib"] for run in chosen),
        "peak_tree_pss_mib": largest(run["peak_pss_mib"] for run in chosen),
        "max_processes": largest(run["max_processes"] for run in chosen),
        "peak_split": max((run["peak_split"] for run in chosen if run["peak_split"]), key=rss, default=None),
        "idle_cpu_percent": stats([i["cpu_percent"] for i in idle]),
        "idle_tick_cpu_percent": stats([i["tick_cpu_percent"] for i in idle if "tick_cpu_percent" in i]),
        "idle_switches_per_s": stats([i["switches_per_s"] for i in idle]),
        "viewports": sorted({v for run in done for v in run["viewports"]}),
    }


def open_row(profile: str, cache: str, entry: Record) -> str:
    pre = entry["pre_main_ms"]
    return (
        f"| {profile} | {cache}-cold | {entry['done']}/{entry['runs']} | "
        f"{triple(entry['exec_to_readable_ms'])} | {triple(entry['open_to_readable_ms'])} | "
        f"{triple(entry['open_to_full_ms'])}{never(entry['open_to_full_ms'])} | "
        f"{fmt(pre['p50'])} / {fmt(pre['max'])} | {fmt(entry['peak_tree_rss_mib'])} |"
    )


def turn_row(profile: str, entry: Record) -> str:
    full, readable = entry["spread_turn_full_ms"], entry["spread_turn_readable_ms"]
    return (
        f"| {profile} | {entry['done']}/{entry['runs']} | {entry['spread_turns']} | {entry['unsampled_turns']} | "
        f"{' / '.join(fmt(full[key], 1) for key in ('p50', 'p95', 'p99', 'max'))}{never(full)} | "
        f"{fmt(readable['p50'], 1)} / {fmt(readable['p95'], 1)} | "
        f"{percent(entry['readiness'])} | {percent(entry['preview_ready'])} | "
        f"{entry['stale_attached']} | {entry['superseded_frames']} | {entry['abandoned']} | "
        f"{fmt(entry['peak_tracked_mib'], 1)} ({fmt(entry['tracked_cap_mib'])}) | "
        f"{fmt(entry['peak_charged_mib'], 1)} ({fmt(entry['charged_cap_mib'])}) | "
        f"{fmt(entry['peak_tree_rss_mib'])} / {fmt(entry['peak_tree_pss_mib'])} | "
        f"{fmt(entry['idle_cpu_percent']['max'], 2)} | {fmt(entry['idle_switches_per_s']['max'], 1)} | "
        f"{entry['idle_frames']} |"
    )


def gate_rows(profile: str, result: Record) -> list[str]:
    app = result["opens"].get(f"{profile}/app") or {}
    os_ = result["opens"].get(f"{profile}/os") or {}
    turn = result["turns"].get(profile) or {}

    def at(entry: Mapping[str, Any], key: str, p: str) -> float | None:
        return entry[key][p] if entry else None

    rows = [
        ("Cold launch → first preview p95, app-cold", at(app, "exec_to_readable_ms", "p95"), "launch_p95", True),
        ("Cold launch → first preview p95, OS-cold", at(os_, "exec_to_readable_ms", "p95"), "launch_p95", True),
        ("Open → ≥1024 px preview p95, app-cold", at(app, "open_to_readable_ms", "p95"), "readable_p95", True),
        ("Open → ≥1024 px preview p95, OS-cold", at(os_, "open_to_readable_ms", "p95"), "readable_p95", True),
        ("Open → full viewport p95, app-cold", at(app, "open_to_full_ms", "p95"), "full_p95", True),
        ("Open → full viewport p95, OS-cold", at(os_, "open_to_full_ms", "p95"), "full_p95", True),
        ("Warm spread turn p95", at(turn, "spread_turn_full_ms", "p95"), "turn_p95", True),
        ("Warm spread turn p99", at(turn, "spread_turn_full_ms", "p99"), "turn_p99", True),
        ("Next-spread readiness", turn.get("readiness"), "readiness", False),
        ("Process tree RSS peak (MiB)", turn.get("peak_tree_rss_mib"), "tree_mib", True),
    ]
    found = []
    for name, value, key, below in rows:
        budget = BUDGETS[key]
        shown = percent(value) if key == "readiness" else fmt(value, 1)
        limit = f"≤ {budget}" if below else f"≥ {budget * 100:.0f}%"
        found.append(f"| {name} | {profile} | {shown} | {limit} | {verdict(value, budget, below)} |")
    return found


def summarize(out: Path) -> tuple[Record, list[str]]:
    runs = [load(path) for path in sorted((out / "runs").iterdir()) if (path / "run.json").exists()]
    samples = [run for run in runs if not run["name"].startswith("prime-")]
    result: Record = {"meta": json.loads((out / "meta.json").read_text()), "opens": {}, "turns": {}}
    md = [
        "| Profile | Cache | Runs | Exec → readable p50 / p95 / max | Open → readable p50 / p95 / max "
        "| Open → full p50 / p95 / max | Pre-main p50 / max | Peak tree RSS max (MiB) |",
        "| --- | --- | --- | --- | --- | --- | --- | --- |",
    ]
    for profile in ("default", "low"):
        for cache in ("app", "os"):
            if entry := opens(samples, profile, cache):
                result["opens"][f"{profile}/{cache}"] = entry
                md.append(open_row(profile, cache, entry))
    md += [
        "",
        "| Profile | Runs | Spread turns | Unsampled turns | Full p50 / p95 / p99 / max | Readable p50 / p95 "
        "| Ready | Preview ready | Stale attached | Superseded dropped | Abandoned "
        "| Peak tracked atlas (cap) MiB | Peak decode charge (cap) MiB | Peak tree RSS / PSS MiB "
        "| Idle CPU % | Idle switches/s | Idle paints |",
        "| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |",
    ]
    for profile in ("default", "low"):
        if entry := turns(samples, profile):
            result["turns"][profile] = entry
            md.append(turn_row(profile, entry))
    md += ["", "| Gate (#54) | Profile | Measured | Budget | Verdict |", "| --- | --- | --- | --- | --- |"]
    for profile in ("default", "low"):
        md += gate_rows(profile, result)
    return result, md


def main(argv: Sequence[str]) -> None:
    out = Path(argv[1])
    result, md = summarize(out)
    (out / "summary.json").write_text(json.dumps(jsonable(result), indent=2, allow_nan=False) + "\n")
    (out / "summary.md").write_text("\n".join(md) + "\n", encoding="utf-8")
    print("\n".join(md))


if __name__ == "__main__":
    main(sys.argv)
