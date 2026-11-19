"""Turn the driver's JSON-lines results into the markdown tables of the report.

    python3 -I summarize.py results.jsonl [results2.jsonl ...]

Reads only the files named, most preferred first: an invocation present in an
earlier file is not read from a later one. Repetitions of the same invocation
are collapsed to their median, with the minimum and maximum shown for timings.
"""

import contextlib
import io
import json
import statistics
import sys
from collections import defaultdict


def load(paths):
    """Read result files in order of preference.

    The first file that contains an invocation supplies every repetition of it;
    later files are ignored for that invocation, so a re-run replaces the
    earlier measurement instead of being averaged with it.
    """
    environment = None
    groups = defaultdict(list)
    owner = {}
    for path in paths:
        with open(path, encoding="utf-8") as handle:
            for line in handle:
                row = json.loads(line)
                if row.get("event") == "environment":
                    environment = environment or row["environment"]
                elif row.get("event") == "run":
                    key = tuple(row["args"])
                    if owner.setdefault(key, path) == path:
                        groups[key].append(row)
    return environment, groups


def results(rows):
    return [row["result"] for row in rows if row.get("result") and "scenario_error" not in row["result"]]


def med(values):
    values = [value for value in values if value is not None]
    return statistics.median(values) if values else None


def span(values):
    values = [value for value in values if value is not None]
    return (min(values), max(values)) if values else (None, None)


def fmt(value, digits=2):
    if value is None:
        return "–"
    if isinstance(value, float):
        return f"{value:,.{digits}f}"
    return f"{value:,}"


def mib(value):
    return None if value is None else value / (1024 * 1024)


def table(header, rows):
    out = ["| " + " | ".join(header) + " |", "| " + " | ".join("---" for _ in header) + " |"]
    out += ["| " + " | ".join(str(cell) for cell in row) + " |" for row in rows]
    return "\n".join(out)


def failed(rows):
    return [row for row in rows if row.get("exit_code") != 0 or row.get("timed_out")]


def section_index(groups):
    rows = []
    for args, runs in sorted(groups.items()):
        if args[0] != "index":
            continue
        ok = results(runs)
        if not ok:
            rows.append([args[1], args[2], "FAILED", "", "", "", "", "", ""])
            continue
        if "error" in ok[0]:
            rows.append([args[1], args[2], f"error: {ok[0]['error']['category']}", "", "", "", "", "", ""])
            continue
        opens = [r["open_ms"] for r in ok]
        lo, hi = span(opens)
        rows.append(
            [
                args[1],
                args[2],
                fmt(ok[0]["entries"]),
                f"{fmt(med(opens), 1)} ({fmt(lo, 1)}–{fmt(hi, 1)})",
                fmt(mib(med([r["bytes_read"] for r in ok])), 2),
                fmt(med([r["read_calls"] for r in ok])),
                fmt(mib(med([r["rss_growth_kib"] for r in ok]) * 1024), 1),
                fmt(mib(med([r["peak_growth_kib"] for r in ok]) * 1024), 1),
                fmt(mib(ok[0].get("resident_hint_bytes")), 1),
            ]
        )
    return table(
        ["backend", "fixture", "entries", "open ms median (min–max)", "MiB read", "read calls", "RSS growth MiB", "peak growth MiB", "index MiB (self-reported)"],
        rows,
    )


def section_first_rows(groups):
    rows = []
    for args, runs in sorted(groups.items()):
        if args[0] != "first-rows":
            continue
        ok = results(runs)
        if ok:
            rows.append([args[1], fmt(ok[0]["rows_read"]), fmt(med([r["first_rows_ms"] for r in ok]), 3), fmt(med([r["bytes_read"] for r in ok])), fmt(med([r["peak_growth_kib"] for r in ok]))])
    return table(["fixture", "rows", "ms median", "bytes read", "peak growth KiB"], rows)


def section_random(groups):
    rows = []
    for args, runs in sorted(groups.items()):
        if args[0] != "random-member":
            continue
        for r in results(runs):
            rows.append([args[1], args[2], r["samples"], f"{r['size_verified']}/{r['samples']}", fmt(r["latency_ms_p50"] * 1000, 1), fmt(r["latency_ms_p95"] * 1000, 1), fmt(r["latency_ms_max"] * 1000, 1), fmt(r["source_bytes_mean"], 0)])
    return table(["backend", "fixture", "samples", "size verified", "p50 µs", "p95 µs", "max µs", "mean source bytes per member"], rows)


def section_solid(groups):
    rows = []
    for args, runs in sorted(groups.items()):
        if args[0] != "solid":
            continue
        for r in results(runs):
            alone, ten = r["alone"], r["ten_one_pass"]
            rows.append(
                [
                    args[1],
                    args[2],
                    f"{int(args[3]) / 10:g}%",
                    fmt(alone["wall_ms"], 0),
                    fmt(ten["wall_ms"], 0),
                    fmt(r["ratio_ten_over_alone"], 3),
                    fmt(r.get("ratio_independent_over_alone"), 1),
                    f"{r['alone_correct'] and r['ten_correct']}",
                    "–" if args[1] == "libarchive-skip" else fmt(mib(alone["discarded_bytes"]), 0),
                    fmt(mib(alone["source_bytes"]), 0),
                    fmt(mib(alone["peak_rss_kib"] * 1024), 0),
                    fmt(alone["cpu_s"], 1),
                    fmt(alone["first_progress_ms"], 1),
                    fmt(alone["max_progress_gap_ms"], 1),
                ]
            )
    return table(
        ["backend", "fixture", "depth", "farthest alone ms", "ten nearby ms", "ten / faster alone", "ten independent / alone", "bytes correct", "MiB decoded and dropped", "MiB source read", "peak RSS MiB", "CPU s", "first progress ms", "max gap ms"],
        rows,
    )


def section_cancel(groups):
    rows = []
    for args, runs in sorted(groups.items()):
        if args[0] != "cancel":
            continue
        ok = results(runs)
        if not ok:
            continue
        acks = [r["ack_ms"] for r in ok]
        lo, hi = span(acks)
        rows.append([args[1], args[2], f"{args[4]} ms", args[5], f"{fmt(med(acks), 2)} ({fmt(lo, 2)}–{fmt(hi, 2)})", ", ".join(sorted({r["outcome"] for r in ok})), fmt(mib(med([r["out_bytes_before_stop"] + r["discarded_before_stop"] for r in ok])), 0)])
    return table(["backend", "fixture", "cancel after", "stop via", "ack ms median (min–max)", "outcome", "MiB decoded before stop"], rows)


def section_names(groups):
    rows = []
    for args, runs in sorted(groups.items()):
        if args[0] != "names":
            continue
        for r in results(runs)[:1]:
            rows.append([args[1], args[2], f"{r['entries']}/{r['expected_entries']}", r["ordinals_ascending"], f"{r['raw_bytes_match']}", f"{r['label_utf8_match']}", f"{r['member_bodies_ok']}/{r['members_checked']}", r.get("policy_auto_labels_match", "–"), len(r["mismatches"])])
    return table(["backend", "fixture", "entries", "ordinals ascending", "raw bytes match", "UTF-8 label match", "member bodies ok", "Auto policy label match (own-zip only)", "shown mismatches"], rows)


def section_mismatches(groups):
    lines = []
    for args, runs in sorted(groups.items()):
        if args[0] != "names":
            continue
        for r in results(runs)[:1]:
            if r["mismatches"] and r["label_utf8_match"] != r["expected_entries"] and r["raw_bytes_match"] != r["expected_entries"]:
                first = r["mismatches"][0]
                lines.append(f"- `{args[1]}` on `{args[2]}`: entry {first['ordinal']} is `{first['got']}` (hex `{first['got_hex']}`), expected `{first['want_label']}`")
    return "\n".join(lines)


def section_order(groups):
    rows = []
    for args, runs in sorted(groups.items()):
        if args[0] == "directory-order":
            for r in results(runs)[:1]:
                rows.append([args[1], r["entries"], r["follows_directory_order"], r["follows_data_order"]])
    return table(["backend", "entries", "follows directory order", "follows data order"], rows)


def section_damaged(groups):
    by_file = defaultdict(dict)
    for args, runs in sorted(groups.items()):
        if args[0] not in ("damaged", "archive"):
            continue
        row = runs[0]
        r = row.get("result") or {}
        if row.get("timed_out"):
            verdict = "TIMEOUT"
        elif row.get("exit_code") not in (0, 1) or "verdict" not in r:
            verdict = f"CRASH(exit {row.get('exit_code')})"
        elif r["verdict"] == "error":
            verdict = r["detail"]["category"]
        elif r["verdict"] == "opened-and-read":
            verdict = "read" + ("+CAP" if r["detail"]["output_cap_hit"] else "")
            if r["detail"]["entries"] == 0:
                verdict = "read (0 entries)"
        else:
            verdict = r["verdict"].upper()
        by_file[args[2]][args[1]] = (verdict, r.get("elapsed_ms"), r.get("peak_growth_kib"), r.get("bytes_read"))
    backends = sorted({backend for cells in by_file.values() for backend in cells})
    rows = []
    for file, cells in sorted(by_file.items()):
        rows.append([file] + [cells.get(b, ("–",))[0] for b in backends])
    return table(["file"] + backends, rows), by_file


def section_nested(groups):
    rows = []
    for args, runs in sorted(groups.items()):
        if args[0] != "nested":
            continue
        ok = results(runs)
        if not ok:
            continue
        rows.append([args[1], ok[0]["member"], ok[0]["mode"], f"{int(args[4]) / 10:g}%", fmt(mib(ok[0]["member_stored_bytes"]), 1), fmt(med([r["total_ms"] for r in ok]), 1), fmt(mib(med([r["outer_bytes_read_total"] for r in ok])), 1), fmt(mib(med([r["peak_growth_kib"] for r in ok]) * 1024), 1)])
    return table(["backend", "member", "mode", "depth", "stored MiB", "total ms", "outer MiB read", "peak growth MiB"], rows)


def render(paths):
    environment, groups = load(paths)
    print("## Environment\n")
    print("```json\n" + json.dumps(environment, indent=2) + "\n```\n")
    bad = [row for runs in groups.values() for row in failed(runs)]
    print(f"Runs: {sum(len(v) for v in groups.values())} records, {len(bad)} with a non-zero exit or timeout.\n")
    for title, body in [
        ("Index", section_index(groups)),
        ("First rows", section_first_rows(groups)),
        ("Random member", section_random(groups)),
        ("Solid", section_solid(groups)),
        ("Cancel", section_cancel(groups)),
        ("Names", section_names(groups)),
        ("Name mismatches", section_mismatches(groups)),
        ("Directory order", section_order(groups)),
        ("Nested", section_nested(groups)),
    ]:
        print(f"## {title}\n")
        print(body + "\n")
    print("## Damaged and foreign archives\n")
    print(section_damaged(groups)[0] + "\n")
    for args, runs in sorted(groups.items()):
        if args[0] in ("sort", "corpus"):
            print(f"## {args[0]} {' '.join(args[1:])}\n")
            for r in results(runs):
                print("```json\n" + json.dumps(r, indent=1, ensure_ascii=False) + "\n```\n")


def main(paths):
    """Print the report tables, ending in exactly one newline (the repository's hygiene hook)."""
    buffer = io.StringIO()
    with contextlib.redirect_stdout(buffer):
        render(paths)
    sys.stdout.write(buffer.getvalue().rstrip("\n") + "\n")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
