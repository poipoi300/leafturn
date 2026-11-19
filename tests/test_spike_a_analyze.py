"""The spike A analysis helpers: event queries and the scale pixel verdict."""

import json
import threading
import time

import numpy as np
import pytest
from PIL import Image

from tests.spike_a import load

an = load("analyze")


def write_events(path, events):
    path.write_text("".join(json.dumps(event) + "\n" for event in events))


def event(kind, wall_ms=0, **data):
    return {"t_ms": 0, "wall_ms": wall_ms, "kind": kind, "data": data}


def test_load_skips_blank_lines_and_a_missing_file_is_empty(tmp_path):
    path = tmp_path / "events.jsonl"
    path.write_text('{"kind": "a"}\n\n{"kind": "b"}\n')
    assert [e["kind"] for e in an.load(str(path))] == ["a", "b"]
    assert an.load(str(tmp_path / "absent")) == []


def test_dig_walks_dicts_and_lists_and_stops_at_missing_keys():
    value = {"a": {"b": [10, {"c": 3}]}}
    assert an.dig(value, "a.b.1.c") == 3
    assert an.dig(value, "a.x.y") is None
    assert an.dig(value, "a.b.0") == 10


def test_only_the_newest_process_counts():
    events = [event("app.start"), event("x"), event("app.start"), event("y")]
    assert [e["kind"] for e in an.newest_process(events)] == ["app.start", "y"]
    assert an.newest_process([event("x")]) == [event("x")]


def checkerboard(scale, rows=24, columns=64, grey=None):
    cell = round(4 * scale)
    pattern = an.expected_pattern(columns * cell, rows * cell, cell)
    if grey is not None:
        pattern = np.where(pattern == 0, grey[0], grey[1]).astype(np.uint8)
    return pattern


def screenshot(scale, origin, pattern, size=(1920, 1080)):
    canvas = np.full((size[1], size[0], 3), 255, np.uint8)
    x0, y0 = round(origin[0] * scale), round(origin[1] * scale)
    canvas[y0 : y0 + pattern.shape[0], x0 : x0 + pattern.shape[1]] = pattern
    return canvas


@pytest.mark.parametrize("scale", [1.0, 1.25, 1.5, 2.0])
def test_an_exact_checkerboard_matches_at_every_scale(scale):
    pattern = checkerboard(scale)
    result = an.compare_crop(screenshot(scale, (268, 64), pattern), scale, (268, 64))
    assert result["pattern_mismatches"] == 0 and result["non_pure_pixels"] == 0


def test_the_expected_pattern_is_black_where_row_plus_column_is_even():
    pattern = an.expected_pattern(8, 8, 4)
    assert pattern[0, 0].tolist() == [0, 0, 0]
    assert pattern[0, 4].tolist() == [255, 255, 255]
    assert pattern[4, 4].tolist() == [0, 0, 0]


def test_a_checkerboard_painted_in_near_black_and_near_white_is_rejected():
    pattern = checkerboard(1.0, grey=(15, 240))
    result = an.compare_crop(screenshot(1.0, (268, 64), pattern), 1.0, (268, 64))
    assert result["pattern_mismatches"] == result["total_pixels"]
    assert result["non_pure_pixels"] == result["total_pixels"]


def test_a_flipped_column_inside_each_cell_is_rejected():
    pattern = checkerboard(2.0)
    pattern[:, 1::8] = 255 - pattern[:, 1::8]
    result = an.compare_crop(screenshot(2.0, (268, 64), pattern), 2.0, (268, 64))
    assert result["pattern_mismatches"] > 0


def test_a_colour_channel_that_differs_is_rejected_even_when_luma_would_pass():
    pattern = checkerboard(1.0)
    pattern[:, :, 2] = np.where(pattern[:, :, 0] == 0, 0, 200)
    result = an.compare_crop(screenshot(1.0, (268, 64), pattern), 1.0, (268, 64))
    assert result["pattern_mismatches"] > 0


def test_a_crop_that_runs_off_the_screenshot_is_an_error_not_a_pass():
    short = np.full((100, 300, 3), 255, np.uint8)
    assert "error" in an.compare_crop(short, 1.0, (268, 64))


@pytest.mark.parametrize("origin", [(-300, 64), (268, -10), (-1000, -1000)])
def test_a_crop_origin_left_of_or_above_the_screenshot_is_an_error_not_a_wrapped_pass(origin):
    pixels = np.full((1080, 1000, 3), 255, np.uint8)
    result = an.compare_crop(pixels, 1.0, origin)
    assert "outside the screenshot" in result["error"]


def test_a_wrapped_negative_crop_that_happens_to_match_is_still_refused():
    scale = 1.0
    pattern = checkerboard(scale)
    pixels = np.full((200, 1000, 3), 255, np.uint8)
    pixels[:96, 700 : 700 + 256] = pattern
    # An origin of x=-300 would wrap to x=700 where the pattern sits.
    assert "error" in an.compare_crop(pixels, scale, (-300, 0))
    assert an.compare_crop(pixels, scale, (700, 0))["pattern_mismatches"] == 0


def test_a_crop_that_ends_past_the_right_or_bottom_edge_is_an_error():
    pixels = np.full((100, 1000, 3), 255, np.uint8)
    assert "error" in an.compare_crop(pixels, 1.0, (900, 0))
    assert "error" in an.compare_crop(pixels, 1.0, (0, 50))


def test_crisp_reads_the_painted_origin_from_the_newest_process(tmp_path):
    shot = tmp_path / "shot.png"
    Image.fromarray(screenshot(1.25, (268, 64), checkerboard(1.25))).save(shot)
    events = tmp_path / "events.jsonl"
    stale = event("pattern.painted", name="aligned", x=5.0, y=5.0, w=256, h=128, scale=1.25)
    fresh = event("pattern.painted", name="aligned", x=268.0, y=64.0, w=256, h=128, scale=1.25)
    write_events(events, [stale, event("app.start"), fresh])
    result = an.crisp(str(events), str(shot), 1.25)
    assert result["name"] == "aligned" and result["pattern_mismatches"] == 0
    assert result["image"] == [1920, 1080]
    write_events(events, [event("app.start"), fresh])
    assert "error" in an.crisp(str(events), str(shot), 2.0)


def test_wait_and_after_find_events_or_time_out(tmp_path):
    path = tmp_path / "events.jsonl"
    write_events(path, [event("a", wall_ms=10, v=1), event("a", wall_ms=20, v=2)])
    assert an.wait(str(path), "a", 2, 0.1)["wall_ms"] == 20
    assert an.wait(str(path), "a", 3, 0.1) is None
    assert an.after(str(path), "a", 15, 0.1, [("data.v", "2")])["wall_ms"] == 20
    assert an.after(str(path), "a", 15, 0.1, [("data.v", "1")]) is None


def test_wait_sees_an_event_appended_while_waiting(tmp_path):
    path = tmp_path / "events.jsonl"
    write_events(path, [])

    def append():
        time.sleep(0.15)
        write_events(path, [event("late")])

    threading.Thread(target=append).start()
    assert an.wait(str(path), "late", 1, 2.0) is not None


def run_cli(*argv):
    return an.main(list(argv))


def test_the_command_line_prints_counts_events_and_fields(tmp_path, capsys):
    path = tmp_path / "events.jsonl"
    write_events(path, [event("snap", wall_ms=5, scale=1.5), event("snap", wall_ms=9, scale=2.0)])
    assert run_cli("count", str(path), "snap") == 0
    assert capsys.readouterr().out.strip() == "2"
    assert run_cli("last", str(path), "snap", "data.scale") == 0
    assert capsys.readouterr().out.strip() == "2.0"
    assert run_cli("last", str(path), "snap") == 0
    assert json.loads(capsys.readouterr().out)["wall_ms"] == 9
    assert run_cli("last", str(path), "nothing") == 1
    assert run_cli("wait", str(path), "snap", "2", "0.1") == 0
    assert json.loads(capsys.readouterr().out)["data"]["scale"] == 2.0
    assert run_cli("wait", str(path), "snap", "5", "0.1") == 1
    assert "timed out" in capsys.readouterr().err
    assert run_cli("after", str(path), "snap", "6", "0.1") == 0
    assert json.loads(capsys.readouterr().out)["wall_ms"] == 9
    assert run_cli("after", str(path), "snap", "100", "0.1") == 1
    assert run_cli("bogus") == 2


def test_the_command_line_digs_into_stdin_json_and_crops_images(tmp_path, monkeypatch, capsys):
    import io

    monkeypatch.setattr(an.sys, "stdin", io.StringIO('{"a": {"b": 7}}'))
    assert run_cli("field", "a.b") == 0
    assert capsys.readouterr().out.strip() == "7"
    source = tmp_path / "in.png"
    Image.fromarray(np.zeros((10, 10, 3), np.uint8)).save(source)
    out = tmp_path / "out.png"
    assert run_cli("crop", str(source), "2", "2", "4", "3", str(out)) == 0
    assert Image.open(out).size == (16, 12)


def test_the_command_line_runs_the_pixel_comparison(tmp_path, capsys):
    shot = tmp_path / "shot.png"
    Image.fromarray(screenshot(1.0, (268, 64), checkerboard(1.0))).save(shot)
    events = tmp_path / "events.jsonl"
    write_events(events, [event("pattern.painted", name="offset", x=268.0, y=64.0, w=256, h=128, scale=1.0)])
    assert run_cli("crisp", str(events), str(shot), "1.0", "offset") == 0
    assert json.loads(capsys.readouterr().out)["pattern_mismatches"] == 0


def good_step(scale, index):
    exact = {"scale": scale, "pattern_mismatches": 0, "non_pure_pixels": 0}
    return {"scale": scale, "gpui": scale, "file": f"scale-{index}-{scale}.png", "capture": True,
            "aligned": exact, "offset": exact}


def good_steps():
    return [good_step(scale, index) for index, scale in enumerate(an.EXPECTED_SCALES, start=1)]


def test_five_exact_steps_with_their_own_captures_pass():
    assert an.scale_verdict(good_steps()) == {"ok": True, "problems": []}


def test_a_failed_final_capture_fails_the_verdict():
    steps = good_steps()
    steps[4]["capture"] = False
    steps[4]["aligned"] = steps[4]["offset"] = {"error": "no capture"}
    verdict = an.scale_verdict(steps)
    assert not verdict["ok"]
    assert any("step 5: the capture failed" in problem for problem in verdict["problems"])


def test_the_two_one_x_steps_must_not_share_a_capture_file():
    steps = good_steps()
    steps[4]["file"] = steps[0]["file"]
    assert "two steps share one capture file" in an.scale_verdict(steps)["problems"]


def test_missing_steps_a_wrong_gpui_scale_and_mismatched_cells_are_each_reported():
    steps = good_steps()[:4]
    assert not an.scale_verdict(steps)["ok"]
    steps = good_steps()
    steps[1]["gpui"] = 1.0
    steps[2]["aligned"] = {"scale": 1.5, "pattern_mismatches": 7, "non_pure_pixels": 0}
    steps[3]["offset"] = None
    problems = " | ".join(an.scale_verdict(steps)["problems"])
    assert "GPUI reported scale 1.0" in problems
    assert "7 cells differ" in problems
    assert "no result" in problems


def test_the_command_line_exits_non_zero_when_the_scale_verdict_fails(tmp_path, capsys):
    steps = tmp_path / "steps.jsonl"
    write_lines = lambda rows: steps.write_text("".join(json.dumps(r) + "\n" for r in rows))
    write_lines(good_steps())
    assert run_cli("scale-verdict", str(steps)) == 0
    assert json.loads(capsys.readouterr().out)["ok"] is True
    write_lines(good_steps()[:3])
    assert run_cli("scale-verdict", str(steps)) == 1
