"""Prints what a benchmark series ran on, as JSON.

usage: python3 -I meta.py RENDER_NODE MODE LT_APP BOOK REPO
"""

import hashlib
import json
import platform
import subprocess
import sys
from collections.abc import Sequence
from datetime import datetime, timezone
from pathlib import Path


def run(*command: str) -> str:
    try:
        return subprocess.run(command, capture_output=True, text=True, check=True).stdout.strip()
    except (OSError, subprocess.CalledProcessError):
        return ""


def digest(path: Path) -> str:
    sha = hashlib.sha256()
    with path.open("rb") as file:
        while chunk := file.read(1 << 20):
            sha.update(chunk)
    return sha.hexdigest()


def uevent(node: str) -> dict[str, str]:
    path = Path("/sys/class/drm") / Path(node).name / "device/uevent"
    fields = dict(line.split("=", 1) for line in path.read_text().splitlines() if "=" in line)
    return {key: fields.get(key, "") for key in ("DRIVER", "PCI_ID")}


# The Arch package of each kernel driver's Vulkan driver.
VULKAN = {"amdgpu": "vulkan-radeon", "i915": "vulkan-intel", "xe": "vulkan-intel", "nvidia": "nvidia-utils"}


def vulkan(driver: str) -> str:
    """The installed Vulkan driver package for `driver`, or "" when unknown."""
    package = VULKAN.get(driver)
    return run("pacman", "-Q", package) if package else ""


def cpu() -> str:
    for line in Path("/proc/cpuinfo").read_text().splitlines():
        if line.startswith("model name"):
            return line.split(":", 1)[1].strip()
    return platform.processor()


def main(argv: Sequence[str]) -> None:
    node, mode, app, book, repo = argv[1:6]
    gpu = uevent(node)
    memory = Path("/proc/meminfo").read_text().splitlines()[0].split()[1]
    meta = {
        "date": datetime.now(timezone.utc).isoformat(timespec="seconds"),
        "commit": run("git", "-C", repo, "rev-parse", "HEAD"),
        "dirty": bool(run("git", "-C", repo, "status", "--porcelain", "--untracked-files=no")),
        "lt_app_sha256": digest(Path(app)),
        "book": Path(book).name,
        "book_sha256": digest(Path(book)),
        "book_filesystem": run("stat", "-f", "-c", "%T", book),
        "os": " ".join(platform.uname()[i] for i in (0, 2)),
        "cpu": cpu(),
        "threads": int(run("nproc") or 0),
        "memory_gib": round(int(memory) / 2**20, 1),
        "gpu": {"render_node": node, **gpu},
        "mesa": run("pacman", "-Q", "mesa"),
        "vulkan_driver": vulkan(gpu["DRIVER"]),
        "compositor": run("sway", "--version"),
        "viewport": mode,
        "backend": "GPUI wgpu over Vulkan, Wayland, headless sway with the gles2 renderer",
    }
    print(json.dumps(meta, indent=2))


if __name__ == "__main__":
    main(sys.argv)
