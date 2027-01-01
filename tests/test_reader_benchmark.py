"""The reader benchmark's scripts: summarize.py's gates and treewatch.py's counters."""

import importlib.util
import json
import math
import os
import sys
from pathlib import Path

import pytest

SCRIPTS = Path(__file__).resolve().parents[1] / "docs/reader-benchmark"


def load(name):
    key = f"reader_benchmark_{name}"
    if key in sys.modules:
        return sys.modules[key]
    spec = importlib.util.spec_from_file_location(key, SCRIPTS / f"{name}.py")
    module = importlib.util.module_from_spec(spec)
    sys.modules[key] = module
    spec.loader.exec_module(module)
    return module


summarize = load("summarize")
treewatch = load("treewatch")


def test_treewatch_import_does_not_require_posix_clock_configuration(monkeypatch):
    monkeypatch.delitem(sys.modules, "reader_benchmark_treewatch")
    monkeypatch.delattr(os, "sysconf", raising=False)
    assert load("treewatch") is not treewatch


def write_lines(path, lines):
    path.write_text("".join(json.dumps(line) + "\n" for line in lines))


def turn(full_ms, readable_ms=10.0, pages=2, ready=False):
    return {"generation": 1, "kind": "turn", "pages": pages, "readable_ms": readable_ms, "full_ms": full_ms, "ready": ready}


SUMMARY = {
    "stale_attached": 0,
    "superseded_frames": 0,
    "abandoned": 0,
    "stale_paints": 0,
    "attachments": 0,
    "idle_frames": 0,
    "peak_page_atlas_mib": 10.0,
}


def add_run(out, name, scenario, profile, cache="app", samples=(), summary=None, rss=100.0):
    run = out / "runs" / name
    run.mkdir(parents=True)
    meta = {"name": name, "scenario": scenario, "cache": cache, "profile": profile, "book_resident": 1, "app_resident": 1}
    (run / "run.json").write_text(json.dumps(meta))
    probe = [{"launch_unix_ms": 1100}, {"t": 1, "window": 0, "viewport": [2560, 1440], "samples": list(samples)}]
    if summary is not None:
        probe += [{"summary": True, **SUMMARY, **summary}, {"process": True, "peak_tracked_mib": 50.0, "tracked_cap_mib": 256}]
    write_lines(run / "probe.jsonl", probe)
    write_lines(run / "launch.json", [{"exec_unix_ms": 1000}])
    write_lines(
        run / "memwatch.jsonl",
        [
            {"rss_mib": rss, "peak_rss_mib": rss + 5, "pss_mib": rss, "processes": 1},
            {"idle": {"cpu_percent": 0.1, "tick_cpu_percent": 0.2, "switches_per_s": 4.0}},
        ],
    )


def series(tmp_path):
    (tmp_path / "meta.json").write_text("{}")
    return tmp_path


def test_rank_is_nearest_rank_and_infinity_sorts_last():
    values = [5.0, math.inf, 1.0, 3.0]
    assert summarize.rank(values, 0.5) == 3.0
    assert summarize.rank(values, 0.95) == math.inf
    assert summarize.rank([], 0.5) is None
    assert summarize.stats([1.0, math.inf])["never"] == 1


def test_a_never_full_turn_and_an_unsampled_turn_count_as_infinity(tmp_path):
    out = series(tmp_path)
    # Nineteen full turns, one never full, and one that left no sample: two
    # of the 21 attempted turns land above p95's nearest rank.
    samples = [turn(5.0, ready=True) for _ in range(19)] + [turn(None)]
    add_run(out, "turns-default-1", "turns:130", "default", samples=samples, summary={"turn_inputs": 21})
    result, md = summarize.summarize(out)
    entry = result["turns"]["default"]
    assert entry["unsampled_turns"] == 1
    assert entry["spread_turn_full_ms"]["n"] == 21
    assert entry["spread_turn_full_ms"]["never"] == 2
    assert entry["spread_turn_full_ms"]["p50"] == 5.0
    assert entry["spread_turn_full_ms"]["p95"] == math.inf
    assert entry["readiness"] == pytest.approx(19 / 21)
    assert entry["peak_tracked_mib"] == 50.0
    assert entry["peak_tree_rss_mib"] == 105.0
    assert "| Warm spread turn p95 | default | never | ≤ 50 | **miss** (never reached) |" in md
    assert "| Next-spread readiness | default | 90.5% | ≥ 90% | pass |" in md


def test_a_failed_turns_run_is_charged_the_turns_it_could_have_run(tmp_path):
    out = series(tmp_path)
    add_run(out, "turns-low-1", "turns:20", "low", samples=[turn(5.0, ready=True)])
    entry = summarize.summarize(out)[0]["turns"]["low"]
    assert entry["missing"] == ["turns-low-1"]
    # turns:20 turns at most from 6 s to 10 s: five turns, one sampled.
    assert entry["unsampled_turns"] == 4
    assert entry["spread_turn_full_ms"]["p50"] == math.inf
    assert entry["readiness"] == pytest.approx(1 / 5)


def test_a_missing_open_and_a_never_full_open_miss_their_gates(tmp_path):
    out = series(tmp_path)
    open_ = {"pages": 2, "readable_ms": 40.0, "launch_readable_ms": 300.0}
    add_run(out, "open-app-default-1", "open:6", "default", summary={"open": {**open_, "full_ms": 90.0}})
    add_run(out, "open-app-default-2", "open:6", "default", summary={"open": {**open_, "full_ms": None}})
    add_run(out, "open-app-default-3", "open:6", "default")
    add_run(out, "prime-default", "open:6", "default")
    result, md = summarize.summarize(out)
    entry = result["opens"]["default/app"]
    assert (entry["runs"], entry["done"], entry["missing"]) == (3, 2, ["open-app-default-3"])
    assert entry["open_to_readable_ms"]["p50"] == 40.0
    assert entry["open_to_readable_ms"]["p95"] == math.inf
    assert entry["open_to_full_ms"]["never"] == 2
    # 100 ms before main, then 300 ms to readable.
    assert entry["exec_to_readable_ms"]["p50"] == 400.0
    assert "| default | app-cold | 2/3 | 400 / never / never |" in md[2]
    assert "(2 of 3 never)" in md[2]
    summarize.main(["summarize.py", str(out)])
    written = json.loads((out / "summary.json").read_text())
    assert written["opens"]["default/app"]["open_to_full_ms"]["p95"] == "never"
    assert (out / "summary.md").read_text(encoding="utf-8").splitlines() == md


def test_verdicts_compare_finite_values_against_their_budget():
    assert summarize.verdict(None, 50) == "not measured"
    assert summarize.verdict(40.0, 50) == "pass"
    assert summarize.verdict(60.0, 50) == "**miss**"
    assert summarize.verdict(0.95, 0.9, below=False) == "pass"
    assert summarize.verdict(math.inf, 50) == "**miss** (never reached)"


def fake_task(proc, pid, tid, cpu_ns, voluntary, involuntary):
    task = proc / str(pid) / "task" / str(tid)
    task.mkdir(parents=True)
    (task / "schedstat").write_text(f"{cpu_ns} 0 0\n")
    (task / "status").write_text(
        f"Name:\tx\nvoluntary_ctxt_switches:\t{voluntary}\nnonvoluntary_ctxt_switches:\t{involuntary}\n"
    )


def test_threads_read_every_task_of_every_process(tmp_path, monkeypatch):
    monkeypatch.setattr(treewatch, "PROC", tmp_path)
    fake_task(tmp_path, 10, 10, 1_000, 3, 1)
    fake_task(tmp_path, 10, 11, 2_000, 5, 0)
    fake_task(tmp_path, 20, 20, 4_000, 1, 1)
    found = treewatch.threads([10, 20, 30])
    assert found == {(10, 10): (1_000, 4), (10, 11): (2_000, 5), (20, 20): (4_000, 2)}


def test_deltas_are_per_thread_with_exited_threads_adding_nothing():
    begin = {(1, 1): (100, 10), (1, 2): (500, 50), (1, 3): (900, 90)}
    # Thread 2 exited; thread 4 started inside the window.
    end = {(1, 1): (150, 12), (1, 3): (1_000, 95), (1, 4): (30, 3)}
    change = treewatch.deltas(begin, end)
    assert change == {"cpu_ns": 50 + 100 + 30, "switches": 2 + 5 + 3, "exited": 1, "started": 1, "threads": 3}
    record = treewatch.rest(begin, end, ticks=3, seconds=2.0, ticks_per_second=100)
    assert record["cpu_percent"] == pytest.approx(100 * 180 / 1e9 / 2)
    assert record["tick_cpu_percent"] == pytest.approx(1.5)
    assert record["switches_per_s"] == pytest.approx(5.0)


def test_memory_takes_the_high_water_mark_of_a_lone_process_only(tmp_path, monkeypatch):
    monkeypatch.setattr(treewatch, "PROC", tmp_path)
    for pid, hwm in ((1, 4096), (2, 8192)):
        (tmp_path / str(pid)).mkdir()
        (tmp_path / str(pid) / "status").write_text(f"VmHWM:\t{hwm} kB\nVmRSS:\t1024 kB\nRssAnon:\t512 kB\n")
        (tmp_path / str(pid) / "smaps_rollup").write_text("Pss:\t1024 kB\n")
        (tmp_path / str(pid) / "stat").write_text(f"{pid} (a b) S 0 " + " ".join(["0"] * 9) + " 7 3 0\n")
    lone = treewatch.memory([1, 99])
    assert (lone["rss_mib"], lone["peak_rss_mib"], lone["processes"]) == (1.0, 4.0, 1)
    tree = treewatch.memory([1, 2])
    assert (tree["rss_mib"], tree["peak_rss_mib"], tree["anon_mib"]) == (2.0, 2.0, 1.0)
    assert treewatch.group_ticks([1, 2, 99]) == 20
