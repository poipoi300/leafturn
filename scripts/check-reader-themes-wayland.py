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
DARK = bytes.fromhex("17191c")
LIGHT = bytes.fromhex("e9e1d1")
PAPER = bytes.fromhex("ffedca")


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
            raise ValueError(f"{capture.name} dimensions differ from the golden")
        diff = ImageChops.difference(expected.convert("RGB"), observed.convert("RGB"))
        # Permit a small number of font antialiasing and resampling differences.
        red, green, blue = diff.split()
        changed = ImageChops.lighter(ImageChops.lighter(red, green), blue)
        fraction = sum(changed.histogram()[13:]) / (expected.width * expected.height)
        if fraction > 0.003:
            raise ValueError(f"{capture.name} differs from its golden in {fraction:.2%} of pixels")
        print(f"{capture.name} golden passed ({fraction:.2%} of pixels outside tolerance)")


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
            driver = Driver(client, keymap)
            with client.sock, process([binary, str(BOOK)], env, args.output / "reader.log") as reader:
                verify_isolation(reader, binary, env)
                wait_canvas(env, DARK)
                until(lambda: read_pixel(env, width // 2, 155) == PAPER, "page did not appear")
                # Tab gives the same real keyboard focus ring in both goldens.
                driver.press_chord("tab")
                switch = []
                for name, color in (("dark", DARK), ("light", LIGHT)):
                    if color == LIGHT:
                        measure(lambda: key(driver, "t"), color, env)
                    screenshot = args.output / f"{name}.png"
                    subprocess.run(["grim", "-o", "HEADLESS-1", str(screenshot)], env=env, check=True)
                    if args.goldens:
                        verify_golden(args.goldens / screenshot.name, screenshot)
                for index in range(args.samples):
                    color = DARK if index % 2 == 0 else LIGHT
                    switch.append(measure(lambda: key(driver, "t"), color, env))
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
