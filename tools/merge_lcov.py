"""Join native LCOV records under repository-relative source names."""

import sys
from pathlib import Path, PurePosixPath, PureWindowsPath
from typing import TextIO


def merge_lcov(reports: list[Path], output: TextIO) -> None:
    for report in reports:
        manifest = (report / "manifest.txt").read_text(encoding="utf-8").rstrip("\r\n")
        path = PureWindowsPath if PureWindowsPath(manifest).drive else PurePosixPath
        root = path(manifest).parent
        with (report / "lcov.info").open(encoding="utf-8") as trace:
            for line in trace:
                line = line.removesuffix("\n")
                if line.startswith("SF:"):
                    source = path(line[3:])
                    if source.is_relative_to(root):
                        source = source.relative_to(root)
                    line = f"SF:{source.as_posix()}"
                print(line, file=output)


if __name__ == "__main__":
    merge_lcov([Path(arg) for arg in sys.argv[1:]], sys.stdout)
