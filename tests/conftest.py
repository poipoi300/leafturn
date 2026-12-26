"""Cross-platform tools used by the gate tests."""

import os
import subprocess
from pathlib import Path

import pytest


@pytest.fixture
def bash() -> str:
    """Use Git for Windows' Bash where System32 can supply a WSL launcher."""

    if os.name != "nt":
        return "bash"
    git_exec = subprocess.check_output(["git", "--exec-path"], encoding="utf-8").strip()
    executable = Path(git_exec).parents[2] / "bin" / "bash.exe"
    assert executable.is_file(), f"Git Bash is missing at {executable}"
    return str(executable)
