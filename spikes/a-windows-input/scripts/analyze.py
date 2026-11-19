#!/usr/bin/env python3
"""Queries over a probe event log and screenshots, for the lane scripts.

    analyze.py count EVENTS KIND
    analyze.py wait EVENTS KIND MIN_COUNT [TIMEOUT]   print the newest such event
    analyze.py after EVENTS KIND SINCE_WALL_MS TIMEOUT [PATH=VALUE ...]
                                                      first event at or after a wall-clock time
    analyze.py last EVENTS KIND [PATH]                print the newest event or a field of it
    analyze.py field PATH < json                      print one field of a JSON document
    analyze.py crisp EVENTS SHOT SCALE [NAME]         compare the checkerboard with the painted pattern
    analyze.py scale-verdict STEPS.jsonl              judge the five scale steps the lane recorded
    analyze.py crop SHOT X Y W H OUT                  save a crop, enlarged 4x with nearest-neighbour
"""

from __future__ import annotations

import json
import sys
import time

# Logical size of one checkerboard cell and the rows of cells compared. Lower
# rows can be overlapped by the next widget when the window is short.
CELL = 4
ROWS_COMPARED = 24
COLUMNS = 64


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


def newest_process(events: list[dict]) -> list[dict]:
    """The events of the newest probe process; a restart appends to the same log."""
    starts = [index for index, event in enumerate(events) if event["kind"] == "app.start"]
    return events[starts[-1] :] if starts else events


def expected_pattern(width: int, height: int, cell: int):
    """The painted checkerboard as RGB: black where cell row plus column is even."""
    import numpy as np

    rows, columns = np.indices((height, width))
    dark = ((rows // cell + columns // cell) % 2) == 0
    return np.where(dark[..., None], 0, 255).astype(np.uint8).repeat(3, axis=2)


def compare_crop(pixels, scale: float, origin: tuple[float, float]) -> dict:
    """Compare an RGB screenshot with the pattern painted at a logical origin."""
    import numpy as np

    x0, y0 = round(origin[0] * scale), round(origin[1] * scale)
    width, height = round(CELL * COLUMNS * scale), round(CELL * ROWS_COMPARED * scale)
    # NumPy wraps negative slice bounds around the far edge, so refuse them first.
    if x0 < 0 or y0 < 0:
        return {"scale": scale, "error": f"crop origin ({x0}, {y0}) is outside the screenshot"}
    region = pixels[y0 : y0 + height, x0 : x0 + width, :3]
    if region.shape != (height, width, 3):
        return {"scale": scale, "error": f"crop is {region.shape}, expected {(height, width, 3)}"}
    expected = expected_pattern(width, height, round(CELL * scale))
    differs = (region != expected).any(axis=2)
    pure = np.isin(region, (0, 255)).all(axis=2)
    return {
        "scale": scale,
        "crop_px": [x0, y0, width, height],
        "pattern_mismatches": int(differs.sum()),
        "non_pure_pixels": int((~pure).sum()),
        "total_pixels": int(differs.size),
    }


def crisp(events_path: str, shot: str, scale: float, name: str = "aligned") -> dict:
    """Is the painted checkerboard exactly black and white, cell for cell?"""
    import numpy as np
    from PIL import Image

    painted = [
        event["data"]
        for event in of_kind(newest_process(load(events_path)), "pattern.painted")
        if abs(event["data"]["scale"] - scale) < 1e-6 and event["data"].get("name") == name
    ]
    if not painted:
        return {"scale": scale, "error": "no pattern.painted event at this scale"}
    image = Image.open(shot).convert("RGB")
    result = compare_crop(np.asarray(image), scale, (painted[-1]["x"], painted[-1]["y"]))
    return {"name": name, "image": list(image.size), **result}


EXPECTED_SCALES = [1.0, 1.25, 1.5, 2.0, 1.0]


def scale_verdict(records: list[dict]) -> dict:
    """Judge the lane's scale steps: all five happened, each with its own
    capture, GPUI reporting the scale, and both patterns exactly right."""
    problems = []
    scales = [record.get("scale") for record in records]
    if scales != EXPECTED_SCALES:
        problems.append(f"steps were {scales}, expected {EXPECTED_SCALES}")
    files = [record.get("file") for record in records]
    if len(set(files)) != len(files):
        problems.append("two steps share one capture file")
    for index, record in enumerate(records, start=1):
        if not record.get("capture"):
            problems.append(f"step {index}: the capture failed")
        gpui = record.get("gpui")
        if gpui is None or abs(gpui - record.get("scale", 0)) > 0.001:
            problems.append(f"step {index}: GPUI reported scale {gpui}")
        for key in ("aligned", "offset"):
            result = record.get(key) or {"error": "no result"}
            if "error" in result:
                problems.append(f"step {index} {key}: {result['error']}")
            elif result.get("pattern_mismatches") != 0 or result.get("non_pure_pixels") != 0:
                problems.append(f"step {index} {key}: {result.get('pattern_mismatches')} cells differ")
    return {"ok": not problems, "problems": problems}


def wait(path: str, kind: str, minimum: int, timeout: float) -> dict | None:
    deadline = time.monotonic() + timeout
    while True:
        found = of_kind(load(path), kind)
        if len(found) >= minimum:
            return found[-1]
        if time.monotonic() >= deadline:
            return None
        time.sleep(0.05)


def after(path: str, kind: str, since: int, timeout: float, wanted: list[tuple[str, str]]) -> dict | None:
    deadline = time.monotonic() + timeout
    while True:
        for event in of_kind(load(path), kind):
            matches = all(json.dumps(dig(event, key)) == json.dumps(json.loads(value)) for key, value in wanted)
            if event["wall_ms"] >= since and matches:
                return event
        if time.monotonic() >= deadline:
            return None
        time.sleep(0.03)


def main(argv: list[str]) -> int:
    command, *args = argv
    if command == "count":
        print(len(of_kind(load(args[0]), args[1])))
    elif command == "wait":
        found = wait(args[0], args[1], int(args[2]), float(args[3]) if len(args) > 3 else 10)
        if found is None:
            print(f"timed out waiting for {args[2]} x {args[1]}", file=sys.stderr)
            return 1
        print(json.dumps(found, ensure_ascii=False))
    elif command == "after":
        wanted = [tuple(pair.split("=", 1)) for pair in args[4:]]
        found = after(args[0], args[1], int(args[2]), float(args[3]), wanted)
        if found is None:
            return 1
        print(json.dumps(found, ensure_ascii=False))
    elif command == "last":
        found = of_kind(load(args[0]), args[1])
        if not found:
            return 1
        print(json.dumps(dig(found[-1], args[2]) if len(args) > 2 else found[-1], ensure_ascii=False))
    elif command == "field":
        print(json.dumps(dig(json.load(sys.stdin), args[0])))
    elif command == "crisp":
        print(json.dumps(crisp(args[0], args[1], float(args[2]), *args[3:4])))
    elif command == "scale-verdict":
        verdict = scale_verdict(load(args[0]))
        print(json.dumps(verdict, ensure_ascii=False))
        return 0 if verdict["ok"] else 1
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
