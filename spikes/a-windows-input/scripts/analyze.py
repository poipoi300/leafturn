#!/usr/bin/env python3
"""Queries over a probe event log and screenshots, for the lane scripts.

    analyze.py count EVENTS KIND
    analyze.py wait EVENTS KIND MIN_COUNT [TIMEOUT]   print the newest such event
    analyze.py after EVENTS KIND SINCE_WALL_MS TIMEOUT [PATH=VALUE ...]
                                                      first event at or after a wall-clock time
    analyze.py last EVENTS KIND [PATH]                print the newest event or a field of it
    analyze.py field PATH < json                      print one field of a JSON document
    analyze.py crisp EVENTS SHOT SCALE [NAME]             device-pixel purity of the checkerboard
    analyze.py crop SHOT X Y W H OUT                  save a crop, enlarged 4x with nearest-neighbour
"""

from __future__ import annotations

import json
import sys
import time


def load(path: str) -> list[dict]:
    events = []
    try:
        with open(path) as handle:
            for line in handle:
                line = line.strip()
                if line:
                    events.append(json.loads(line))
    except FileNotFoundError:
        pass
    return events


def of_kind(events: list[dict], kind: str) -> list[dict]:
    return [event for event in events if event["kind"] == kind]


def dig(value, path: str):
    for part in path.split("."):
        if value is None:
            return None
        value = value[int(part)] if isinstance(value, list) else value.get(part)
    return value


def crisp(events_path: str, shot: str, scale: float, name: str = "aligned") -> dict:
    import numpy as np
    from PIL import Image

    events = load(events_path)
    # A restarted probe appends to the same log; only the newest process counts.
    starts = [index for index, event in enumerate(events) if event["kind"] == "app.start"]
    events = events[starts[-1] :] if starts else events
    painted = [
        event["data"]
        for event in of_kind(events, "pattern.painted")
        if abs(event["data"]["scale"] - scale) < 1e-6 and event["data"].get("name") == name
    ]
    if not painted:
        return {"scale": scale, "error": "no pattern.painted event at this scale"}
    pattern = painted[-1]
    pixels = np.asarray(Image.open(shot).convert("L")).astype(int)
    x0 = round(pattern["x"] * scale)
    y0 = round(pattern["y"] * scale)
    width = round(pattern["w"] * scale)
    # The first 24 rows of cells: lower rows can be overlapped by the next widget.
    height = round(96 * scale)
    region = pixels[y0 : y0 + height, x0 : x0 + width]
    cell = round(4 * scale)
    expected_shape = (height, width)
    if region.shape != expected_shape:
        return {"scale": scale, "error": f"crop is {region.shape}, expected {expected_shape}"}
    # The painted pattern: black where the cell row plus column is even.
    rows, columns = np.indices(region.shape)
    expected = ((rows // cell + columns // cell) % 2) == 0
    mismatches = int(((region < 128) != expected).sum())
    non_pure = int(((region >= 16) & (region <= 239)).sum())
    black = float((region < 16).mean())
    return {
        "name": name,
        "scale": scale,
        "image": list(Image.open(shot).size),
        "crop_px": [x0, y0, width, height],
        "non_pure_pixels": non_pure,
        "pattern_mismatches": mismatches,
        "total_pixels": int(region.size),
        "pure_fraction": round(1 - non_pure / region.size, 5),
        "black_fraction": round(black, 5),
    }


def main(argv: list[str]) -> int:
    command, *args = argv
    if command == "count":
        print(len(of_kind(load(args[0]), args[1])))
    elif command == "wait":
        path, kind, minimum = args[0], args[1], int(args[2])
        deadline = time.monotonic() + float(args[3] if len(args) > 3 else 10)
        while time.monotonic() < deadline:
            found = of_kind(load(path), kind)
            if len(found) >= minimum:
                print(json.dumps(found[-1], ensure_ascii=False))
                return 0
            time.sleep(0.05)
        print(f"timed out waiting for {minimum} x {kind}", file=sys.stderr)
        return 1
    elif command == "after":
        path, kind, since, timeout = args[0], args[1], int(args[2]), float(args[3])
        wanted = [pair.split("=", 1) for pair in args[4:]]
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            for event in of_kind(load(path), kind):
                matches = all(json.dumps(dig(event, key)) == json.dumps(json.loads(value)) for key, value in wanted)
                if event["wall_ms"] >= since and matches:
                    print(json.dumps(event))
                    return 0
            time.sleep(0.03)
        return 1
    elif command == "last":
        found = of_kind(load(args[0]), args[1])
        if not found:
            return 1
        print(json.dumps(dig(found[-1], args[2]) if len(args) > 2 else found[-1], ensure_ascii=False))
    elif command == "field":
        print(json.dumps(dig(json.load(sys.stdin), args[0])))
    elif command == "crisp":
        print(json.dumps(crisp(args[0], args[1], float(args[2]), *(args[3:4]))))
    elif command == "crop":
        from PIL import Image

        x, y, w, h = (int(v) for v in args[1:5])
        image = Image.open(args[0]).crop((x, y, x + w, y + h))
        image.resize((w * 4, h * 4), Image.NEAREST).save(args[5])
    else:
        print(__doc__, file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
