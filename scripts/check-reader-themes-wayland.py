"""Capture reader goldens and measure changes through a private headless sway."""

import argparse
import contextlib
import json
import math
import os
import subprocess
import sys
import tempfile
import time
from collections.abc import Callable, Iterator
from pathlib import Path

from PIL import Image, ImageChops

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "spikes/a-windows-input/scripts"))
from wl_input import KEYCODES, Client, Driver, check_private_runtime_dir, compile_keymap

BOOK = ROOT / "fixtures/kill-test/sample.cbz"
DARK = bytes.fromhex("121417")
LIGHT = bytes.fromhex("e2e4e7")
SAFE = bytes.fromhex("000000")
PAPER = bytes.fromhex("ffedca")
# Chrome surfaces, sampled inside the open page list.
SURFACE = {DARK: bytes.fromhex("1d2023"), LIGHT: bytes.fromhex("f3f4f6")}
NAME = {DARK: "dark", LIGHT: "light", SAFE: "safe"}
# T cycles the toolbar's theme choices. Without a desktop portal the private
# sway reports a light OS appearance, so System paints the light canvas.
NEXT = {"system": "light", "light": "dark", "dark": "system"}
CANVAS = {"system": LIGHT, "light": LIGHT, "dark": DARK}
# Page list geometry in logical pixels: the panel width, and the middle of its
# second row below the toolbar and heading.
LIST_WIDTH = 296
SECOND_ROW = 140
# The page slider's bar along the bottom, beside the open page list. Probes
# for the list sit above it.
SLIDER_HEIGHT = 36
LIST_PROBE = SLIDER_HEIGHT + 20


def until(check: Callable[[], bool], description: str) -> None:
    deadline = time.monotonic() + 5
    while not check():
        if time.monotonic() >= deadline:
            raise TimeoutError(description)
        time.sleep(0.003)


@contextlib.contextmanager
def process(command: list[str], env: dict[str, str], log: Path) -> Iterator[subprocess.Popen]:
    with log.open("w") as output, subprocess.Popen(
        command, env=env, stdout=output, stderr=subprocess.STDOUT
    ) as child:
        try:
            yield child
        finally:
            if child.poll() is None:
                child.terminate()
                try:
                    child.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    child.kill()
                    child.wait()


def read_pixel(env: dict[str, str], x: int, y: int) -> bytes:
    ppm = subprocess.check_output(
        ["grim", "-g", f"{x},{y} 1x1", "-t", "ppm", "-"], env=env, timeout=3
    )
    header = b"P6\n1 1\n255\n"
    if not ppm.startswith(header) or len(ppm) != len(header) + 3:
        raise ValueError(f"unexpected grim pixel: {ppm!r}")
    return ppm[len(header):]


def settle(env: dict[str, str]) -> None:
    """Wait for focus rings and the fine page level to finish painting."""
    previous = None
    stable_since = time.monotonic()
    deadline = stable_since + 10
    while time.monotonic() < deadline:
        frame = subprocess.check_output(["grim", "-o", "HEADLESS-1", "-t", "ppm", "-"], env=env, timeout=3)
        if frame != previous:
            previous, stable_since = frame, time.monotonic()
        elif time.monotonic() - stable_since >= 0.5:
            return
        time.sleep(0.05)
    raise TimeoutError("frame did not settle")


def wait_canvas(env: dict[str, str], color: bytes) -> None:
    until(lambda: read_pixel(env, 20, 170) == color, f"canvas did not reach #{color.hex()}")


def measure(action: Callable[[], None], color: bytes, env: dict[str, str]) -> float:
    start = time.monotonic_ns()
    action()
    wait_canvas(env, color)
    return (time.monotonic_ns() - start) / 1e6


def key(driver: Driver, name: str) -> None:
    for down in (True, False):
        driver.key_event(KEYCODES[name], down)


def show_row_states(driver: Driver, env: dict[str, str], width: int, height: int, surface: bytes) -> None:
    """Open the page list with page 1 current, page 2 hovered and page 3 focused."""
    # P opens the list with keyboard focus on the current page, page 1.
    key(driver, "p")
    if surface == SAFE:
        # The safe surface matches its canvas, so wait for the list's divider.
        until(lambda: read_pixel(env, width - LIST_WIDTH, height - LIST_PROBE) != SAFE, "page list did not open")
    else:
        until(lambda: read_pixel(env, width - 20, height - LIST_PROBE) == surface, "page list did not open")
    for _ in range(2):
        key(driver, "down")
    driver.move(width - LIST_WIDTH // 2, SECOND_ROW)


def verify_isolation(reader: subprocess.Popen, binary: str, env: dict[str, str]) -> None:
    proc = Path(f"/proc/{reader.pid}")
    expected = {os.fsencode(f"{name}={env[name]}") for name in ("XDG_RUNTIME_DIR", "WAYLAND_DISPLAY")}
    forbidden = (b"DISPLAY=", b"NIRI_SOCKET=", b"XAUTHORITY=", b"DBUS_SESSION_BUS_ADDRESS=")

    def isolated_environment() -> bool:
        if reader.poll() is not None:
            raise RuntimeError(f"reader exited with status {reader.returncode}")
        if os.readlink(proc / "exe") != binary:
            return False
        process_env = (proc / "environ").read_bytes().split(b"\0")
        return expected.issubset(process_env) and not any(
            entry.startswith(forbidden) for entry in process_env
        )

    until(isolated_environment, "reader's display environment does not match the private sway")
    def contains_reader(node: dict) -> bool:
        return node.get("pid") == reader.pid or any(
            contains_reader(child) for child in node["nodes"] + node["floating_nodes"]
        )

    def in_private_tree() -> bool:
        tree = subprocess.check_output(["swaymsg", "-rt", "get_tree"], env=env, timeout=3)
        return contains_reader(json.loads(tree))

    until(in_private_tree, "reader window is absent from the private sway")


def verify_golden(reference: Path, capture: Path) -> None:
    with Image.open(reference) as expected, Image.open(capture) as observed:
        if expected.size != observed.size:
            raise ValueError(f"{capture.parent.name}/{capture.name} dimensions differ from the golden")
        diff = ImageChops.difference(expected.convert("RGB"), observed.convert("RGB"))
        # Permit a small number of font antialiasing and resampling differences.
        red, green, blue = diff.split()
        changed = ImageChops.lighter(ImageChops.lighter(red, green), blue)
        fraction = sum(changed.histogram()[13:]) / (expected.width * expected.height)
        if fraction > 0.003:
            raise ValueError(f"{capture.parent.name}/{capture.name} differs from its golden in {fraction:.2%} of pixels")
        print(f"{capture.parent.name}/{capture.name} golden passed ({fraction:.2%} of pixels outside tolerance)")


def summary(samples: list[float], budget: float) -> dict:
    ordered = sorted(samples)
    return {
        "samples_ms": samples,
        "p95_ms": ordered[math.ceil(0.95 * len(ordered)) - 1],
        "max_ms": ordered[-1],
        "budget_ms": budget,
    }


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("reader", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--goldens", type=Path)
    parser.add_argument("--size", default="1280x800")
    parser.add_argument("--samples", type=int, default=0)
    args = parser.parse_args()
    width, height = map(int, args.size.split("x"))
    if width < 900 or height < 600 or args.samples < 0:
        parser.error("use a viewport at least 900x600 and a nonnegative sample count")
    args.output.mkdir(parents=True, exist_ok=True)
    binary = str(args.reader.resolve(strict=True))
    with tempfile.TemporaryDirectory(prefix="lt-theme-", dir="/tmp") as temporary:
        runtime = Path(temporary)
        env = {name: os.environ[name] for name in ("PATH", "HOME", "VK_DRIVER_FILES", "WLR_RENDER_DRM_DEVICE") if name in os.environ}
        env.update(
            LANG="C.UTF-8",
            XDG_RUNTIME_DIR=temporary,
            WLR_BACKENDS="headless",
            WLR_RENDERER="gles2",
            WLR_LIBINPUT_NO_DEVICES="1",
            PULSE_SERVER=f"unix:{runtime / 'no-audio'}",
        )
        config = runtime / "sway.conf"
        config.write_text(
            "xwayland disable\ndefault_border none\nswaybg_command -\n"
            f"output HEADLESS-1 mode {width}x{height}@60Hz scale 1\n"
        )
        with process(["sway", "-c", str(config)], env, args.output / "sway.log"):
            until(
                lambda: any(runtime.glob("sway-ipc.*.sock"))
                and any(path.is_socket() for path in runtime.glob("wayland-*")),
                "sway did not start",
            )
            env["SWAYSOCK"] = str(next(runtime.glob("sway-ipc.*.sock")))
            env["WAYLAND_DISPLAY"] = next(path.name for path in runtime.glob("wayland-*") if path.is_socket())
            socket = check_private_runtime_dir(env, os.getuid())
            keymap = compile_keymap()
            client = Client.connect(socket)
            with client.sock:
                driver = Driver(client, keymap)
                driver.size = (width, height)
                with process([binary, str(BOOK)], env, args.output / "reader.log") as reader:
                    verify_isolation(reader, binary, env)
                    wait_canvas(env, DARK)
                    until(lambda: read_pixel(env, width // 2, 155) == PAPER, "page did not appear")
                    # Tab gives the same real keyboard focus ring, on System, in each golden.
                    driver.press_chord("tab")

                    def capture(view: str, name: str) -> None:
                        screenshot = args.output / view / f"{name}.png"
                        screenshot.parent.mkdir(exist_ok=True)
                        settle(env)
                        subprocess.run(["grim", "-o", "HEADLESS-1", str(screenshot)], env=env, check=True)
                        if args.goldens:
                            verify_golden(args.goldens / view / screenshot.name, screenshot)

                    state = "dark"

                    def cycle() -> float | None:
                        """Press T and return its latency when the canvas changes."""
                        nonlocal state
                        previous, state = CANVAS[state], NEXT[state]
                        if CANVAS[state] == previous:
                            # System to Light repaints only the toggle.
                            key(driver, "t")
                            return None
                        return measure(lambda: key(driver, "t"), CANVAS[state], env)

                    capture("reader-themes", "dark")
                    for _ in ("system", "light"):
                        cycle()
                        capture("reader-themes", state)
                    switch = []
                    while len(switch) < args.samples:
                        if (latency := cycle()) is not None:
                            switch.append(latency)
                    current = CANVAS[state]
                    show_row_states(driver, env, width, height, SURFACE[current])
                    capture("page-list", NAME[current])
                    other = DARK if current == LIGHT else LIGHT
                    while CANVAS[state] == current:
                        cycle()
                    until(
                        lambda: read_pixel(env, width - 20, height - LIST_PROBE) == SURFACE[other],
                        "page list did not change theme",
                    )
                    # T is keyboard input, after which GPUI paints no hover until the pointer moves.
                    driver.move(width - LIST_WIDTH // 2 + 1, SECOND_ROW)
                    capture("page-list", NAME[other])
                    driver.move(0, height - 1)
                with process([binary, str(BOOK), "--safe-theme"], env, args.output / "safe.log") as reader:
                    verify_isolation(reader, binary, env)
                    until(lambda: read_pixel(env, width // 2, 155) == PAPER, "safe page did not appear")
                    wait_canvas(env, SAFE)
                    show_row_states(driver, env, width, height, SAFE)
                    capture("page-list", NAME[SAFE])
                # The Auto canvas takes the page's colour, clamped so the dark chrome reads.
                settings = runtime / "settings.toml"
                settings.write_text(
                    "schema_version = 1\n\n[Background]\n"
                    'default_source = "leafturn-1-background-config"\nBackgroundType = "Auto"\n'
                )
                with process([binary, str(BOOK), "--settings", str(settings)], env, args.output / "auto.log") as reader:
                    verify_isolation(reader, binary, env)
                    until(lambda: read_pixel(env, width // 2, 155) == PAPER, "auto page did not appear")
                    until(lambda: read_pixel(env, 20, 170) not in (DARK, LIGHT), "auto canvas did not follow the page")
                    capture("reader-themes", "auto")
            if not args.samples:
                return
            theme = runtime / "reader.json5"
            edit = runtime / "edit.json5"
            colors = (bytes.fromhex("364750"), bytes.fromhex("654955"))

            def write(path: Path, color: bytes) -> None:
                path.write_text(f'{{themes: [{{colors: {{background: "#{color.hex()}", foreground: "white"}}}}]}}')

            write(theme, colors[0])
            reload = []
            with process([binary, str(BOOK), "--theme-file", str(theme)], env, args.output / "file.log") as reader:
                verify_isolation(reader, binary, env)
                wait_canvas(env, colors[0])
                until(lambda: read_pixel(env, width // 2, 155) == PAPER, "page did not appear")
                for index in range(args.samples):
                    color = colors[(index + 1) % 2]
                    write(edit, color)
                    reload.append(measure(lambda: edit.replace(theme), color, env))
            result = {"switch": summary(switch, 50), "hot_reload": summary(reload, 100)}
            (args.output / "timings.json").write_text(json.dumps(result, indent=2) + "\n")
            for name, stats in result.items():
                print(f"{name} p95 {stats['p95_ms']:.2f} ms, max {stats['max_ms']:.2f} ms")
            if result["switch"]["max_ms"] > 50 or result["hot_reload"]["max_ms"] >= 100:
                raise SystemExit("theme latency budget exceeded")


if __name__ == "__main__":
    main()
