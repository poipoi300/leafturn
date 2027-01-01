"""The Python diff-coverage gate measures tools and spike scripts, imported or not."""

import subprocess
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def test_the_gate_measures_tools_and_spikes_and_searches_namespace_directories():
    config = tomllib.loads((ROOT / "pyproject.toml").read_text())["tool"]["coverage"]
    assert set(config["run"]["source"]) == {"tools", "spikes"}
    assert config["report"]["include_namespace_packages"] is True


def test_a_script_no_test_imports_still_appears_in_the_report(tmp_path):
    (tmp_path / "pyproject.toml").write_text(
        '[tool.coverage.run]\nsource = ["spikes"]\n[tool.coverage.report]\ninclude_namespace_packages = true\n'
    )
    script = tmp_path / "spikes" / "a-b" / "scripts"
    script.mkdir(parents=True)
    (script / "never_imported.py").write_text("def f():\n    return 1\n")
    (tmp_path / "ran.py").write_text("print('ran')\n")
    run = [sys.executable, "-m", "coverage"]
    subprocess.run([*run, "run", "ran.py"], cwd=tmp_path, check=True, capture_output=True)
    report = subprocess.run([*run, "report"], cwd=tmp_path, check=True, capture_output=True, text=True)
    assert str(Path("spikes/a-b/scripts/never_imported.py")) in report.stdout
