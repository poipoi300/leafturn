"""Summarises a bench.sh series: summary.json and summary.md in OUT_DIR.

usage: python3 -I summarize.py OUT_DIR

Percentiles are nearest-rank, as the probe's own. Every run counts: a run
whose probe recorded no open sample, or whose session failed, is listed as
missing rather than dropped. The prime runs fill the shader cache and are
not samples.
"""

import json
import math
import sys
from pathlib import Path

# The budgets of PLAN §12, in milliseconds unless noted.
BUDGETS = {
    "launch_p95": 1200,
    "readable_p95": 350,
    "full_p95": 600,
    "turn_p95": 50,
    "turn_p99": 85,
    "readiness": 0.90,
    "tree_mib": 900,
}
# The tracked atlas cap of each profile (lt-core atlas_budget), MiB.
ATLAS_CAP = {"default": 256, "low": 96}


def rank(values: list[float], p: float) -> float | None:
    if not values:
        return None
    ordered = sorted(values)
    return ordered[min(len(ordered), max(1, math.ceil(p * len(ordered)))) - 1]


def stats(values: list[float]) -> dict:
    return {
        "n": len(values),
        "p50": rank(values, 0.50),
        "p95": rank(values, 0.95),
        "p99": rank(values, 0.99),
        "min": min(values, default=None),
        "max": max(values, default=None),
    }


def lines(path: Path) -> list[dict]:
    if not path.exists():
        return []
    return [json.loads(line) for line in path.read_text().splitlines() if line.strip()]


def load(run: Path) -> dict:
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
        "peak_rss_mib": max((line["rss_mib"] for line in memory), default=None),
        "peak_pss_mib": max((line["pss_mib"] for line in memory), default=None),
        # The RSS split at its peak: heap, mapped files, and shared memory
        # such as GPU buffers mapped into the process.
        "peak_split": max(memory, key=lambda line: line["rss_mib"], default=None),
        "max_processes": max((line["processes"] for line in memory), default=None),
        "idle": idle,
    }


def fmt(value, digits: int = 0) -> str:
    if value is None:
        return "—"
    if isinstance(value, float):
        return f"{value:.{digits}f}"
    return str(value)


def never(count: int, total: int) -> str:
    return f" ({count} of {total} never full)" if count else ""


def percent(value) -> str:
    return "—" if value is None else f"{value * 100:.1f}%"


def verdict(value, budget, below: bool = True, missing: bool = False) -> str:
    if missing:
        return "**miss** (never reached)"
    if value is None:
        return "not measured"
    return "pass" if (value <= budget if below else value >= budget) else "**miss**"


def main() -> None:
    out = Path(sys.argv[1])
    runs = [load(path) for path in sorted((out / "runs").iterdir()) if (path / "run.json").exists()]
    samples = [run for run in runs if not run["name"].startswith("prime-")]
    result: dict = {"meta": json.loads((out / "meta.json").read_text()), "opens": {}, "turns": {}}
    md = []
    md.append("| Profile | Cache | Runs | Exec → readable p50 / p95 / max | Open → readable p50 / p95 / max | Open → full p50 / p95 / max | Pre-main p50 / max | Peak tree RSS max (MiB) |")
    md.append("| --- | --- | --- | --- | --- | --- | --- | --- |")
    for profile in ("default", "low"):
        for cache in ("app", "os"):
            chosen = [
                run for run in samples
                if run["scenario"].startswith("open") and run["profile"] == profile and run["cache"] == cache
            ]
            if not chosen:
                continue
            done = [run for run in chosen if run["open"]]
            launch = stats([run["cold_launch_readable_ms"] for run in done if run["cold_launch_readable_ms"] is not None])
            readable = stats([run["open"]["readable_ms"] for run in done])
            full = stats([run["open"]["full_ms"] for run in done if run["open"]["full_ms"] is not None])
            pre = stats([run["pre_main_ms"] for run in done if run["pre_main_ms"] is not None])
            rss = max((run["peak_rss_mib"] for run in done if run["peak_rss_mib"]), default=None)
            entry = {
                "runs": len(chosen),
                "missing": [run["name"] for run in chosen if not run["open"]],
                "exec_to_readable_ms": launch,
                "open_to_readable_ms": readable,
                "open_to_full_ms": full,
                "never_full": sum(run["open"]["full_ms"] is None for run in done),
                "pre_main_ms": pre,
                "peak_tree_rss_mib": rss,
                "pages": sorted({run["open"]["pages"] for run in done}),
                "viewports": sorted({v for run in done for v in run["viewports"]}),
                "book_resident": sorted({run["book_resident"] for run in chosen}),
                "app_resident": sorted({run["app_resident"] for run in chosen}),
                "stale_attached": sum(run["summary"]["stale_attached"] for run in done),
            }
            result["opens"][f"{profile}/{cache}"] = entry
            triple = lambda s: f"{fmt(s['p50'])} / {fmt(s['p95'])} / {fmt(s['max'])}"
            md.append(
                f"| {profile} | {cache}-cold | {len(done)}/{len(chosen)} | {triple(launch)} | {triple(readable)} | "
                f"{triple(full)}{never(entry['never_full'], len(done))} | {fmt(pre['p50'])} / {fmt(pre['max'])} | {fmt(rss)} |"
            )
    md.append("")
    md.append("| Profile | Runs | Spread turns | Full p50 / p95 / p99 / max | Readable p50 / p95 | Ready | Preview ready | Single-page turns full p95 | Stale attached | Superseded dropped | Abandoned | Peak atlas (cap) MiB | Peak decode charge (cap) MiB | Peak tree RSS / PSS MiB | Idle CPU % | Idle switches/s | Idle paints |")
    md.append("| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |")
    for profile in ("default", "low"):
        chosen = [run for run in samples if run["scenario"].startswith("turns") and run["profile"] == profile]
        if not chosen:
            continue
        done = [run for run in chosen if run["complete"]]
        spread = [s for run in done for s in run["samples"] if s["kind"] == "turn" and s["pages"] == 2]
        single = [s for run in done for s in run["samples"] if s["kind"] == "turn" and s["pages"] == 1]
        full = stats([s["full_ms"] for s in spread if s["full_ms"] is not None])
        readable = stats([s["readable_ms"] for s in spread])
        ready = sum(s["ready"] for s in spread) / len(spread) if spread else None
        # Readable within one 60 Hz refresh: the previews were already decoded.
        previewed = sum(s["readable_ms"] <= 1000 / 60 for s in spread) / len(spread) if spread else None
        total = lambda key: sum(run["summary"][key] for run in done)
        idle = [run["idle"] for run in done if run["idle"]]
        entry = {
            "runs": len(chosen),
            "missing": [run["name"] for run in chosen if not run["complete"]],
            "spread_turn_full_ms": full,
            "spread_turn_readable_ms": readable,
            "readiness": ready,
            "spread_turns": len(spread),
            "never_full": sum(s["full_ms"] is None for s in spread),
            "preview_ready": previewed,
            "single_turn_full_ms": stats([s["full_ms"] for s in single if s["full_ms"] is not None]),
            "stale_attached": total("stale_attached"),
            "superseded_frames": total("superseded_frames"),
            "abandoned": total("abandoned"),
            "stale_paints": total("stale_paints"),
            "attachments": total("attachments"),
            "idle_frames": total("idle_frames"),
            "peak_atlas_mib": max(run["summary"]["peak_atlas_mib"] for run in done) if done else None,
            "atlas_cap_mib": ATLAS_CAP[profile],
            "peak_charged_mib": max((run["process"].get("peak_charged_mib", 0) for run in done), default=None),
            "charged_cap_mib": max((run["process"].get("charged_cap_mib", 0) for run in done), default=None),
            "peak_tree_rss_mib": max((run["peak_rss_mib"] for run in done if run["peak_rss_mib"]), default=None),
            "peak_tree_pss_mib": max((run["peak_pss_mib"] for run in done if run["peak_pss_mib"]), default=None),
            "max_processes": max((run["max_processes"] for run in done if run["max_processes"]), default=None),
            "peak_split": max(
                (run["peak_split"] for run in done if run["peak_split"]),
                key=lambda line: line["rss_mib"],
                default=None,
            ),
            "idle_cpu_percent": stats([i["cpu_percent"] for i in idle]),
            "idle_switches_per_s": stats([i["switches_per_s"] for i in idle]),
            "viewports": sorted({v for run in done for v in run["viewports"]}),
        }
        result["turns"][profile] = entry
        md.append(
            f"| {profile} | {len(done)}/{len(chosen)} | {len(spread)} | {fmt(full['p50'], 1)} / {fmt(full['p95'], 1)} / "
            f"{fmt(full['p99'], 1)} / {fmt(full['max'], 1)}{never(entry['never_full'], len(spread))} | "
            f"{fmt(readable['p50'], 1)} / {fmt(readable['p95'], 1)} | "
            f"{percent(ready)} | {percent(previewed)} | {fmt(entry['single_turn_full_ms']['p95'], 1)} | "
            f"{entry['stale_attached']} | {entry['superseded_frames']} | {entry['abandoned']} | "
            f"{fmt(entry['peak_atlas_mib'], 1)} ({entry['atlas_cap_mib']}) | "
            f"{fmt(entry['peak_charged_mib'], 1)} ({fmt(entry['charged_cap_mib'])}) | "
            f"{fmt(entry['peak_tree_rss_mib'])} / {fmt(entry['peak_tree_pss_mib'])} | "
            f"{fmt(entry['idle_cpu_percent']['max'], 2)} | {fmt(entry['idle_switches_per_s']['max'], 1)} | {entry['idle_frames']} |"
        )
    md.append("")
    md.append("| Gate (PLAN §12) | Profile | Measured | Budget | Verdict |")
    md.append("| --- | --- | --- | --- | --- |")
    for profile in ("default", "low"):
        app = result["opens"].get(f"{profile}/app", {})
        os_ = result["opens"].get(f"{profile}/os", {})
        turns = result["turns"].get(profile, {})
        # A percentile over the runs that got there would hide the ones that
        # never did: a gate with any never-full sample misses.
        open_never = lambda entry: entry.get("never_full", 0) > 0
        turn_never = turns.get("never_full", 0) > 0
        rows = [
            ("Cold launch → first preview p95, app-cold", app.get("exec_to_readable_ms", {}).get("p95"), BUDGETS["launch_p95"], True, False),
            ("Cold launch → first preview p95, OS-cold", os_.get("exec_to_readable_ms", {}).get("p95"), BUDGETS["launch_p95"], True, False),
            ("Open → ≥1024 px preview p95, app-cold", app.get("open_to_readable_ms", {}).get("p95"), BUDGETS["readable_p95"], True, False),
            ("Open → ≥1024 px preview p95, OS-cold", os_.get("open_to_readable_ms", {}).get("p95"), BUDGETS["readable_p95"], True, False),
            ("Open → full viewport p95, app-cold", app.get("open_to_full_ms", {}).get("p95"), BUDGETS["full_p95"], True, open_never(app)),
            ("Open → full viewport p95, OS-cold", os_.get("open_to_full_ms", {}).get("p95"), BUDGETS["full_p95"], True, open_never(os_)),
            ("Warm spread turn p95", turns.get("spread_turn_full_ms", {}).get("p95"), BUDGETS["turn_p95"], True, turn_never),
            ("Warm spread turn p99", turns.get("spread_turn_full_ms", {}).get("p99"), BUDGETS["turn_p99"], True, turn_never),
            ("Next-spread readiness", turns.get("readiness"), BUDGETS["readiness"], False, False),
            ("Process tree RSS peak (MiB)", turns.get("peak_tree_rss_mib"), BUDGETS["tree_mib"], True, False),
        ]
        for name, value, budget, below, missing in rows:
            shown = percent(value) if name.startswith("Next") else fmt(value, 1)
            limit = f"≥ {budget * 100:.0f}%" if not below else f"≤ {budget}"
            md.append(f"| {name} | {profile} | {shown} | {limit} | {verdict(value, budget, below, missing)} |")
    (out / "summary.json").write_text(json.dumps(result, indent=2) + "\n")
    (out / "summary.md").write_text("\n".join(md) + "\n")
    print("\n".join(md))


if __name__ == "__main__":
    main()
