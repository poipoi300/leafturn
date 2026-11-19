"""Platform-only executable lines must survive a merge, even inside a shared file."""

import subprocess
from pathlib import Path

import pytest

from tools.merge_lcov import merge_lcov

ROOT = Path(__file__).resolve().parents[1]


def test_diff_gate_counts_a_windows_only_line_and_shared_hits(tmp_path):
    def git(*args):
        subprocess.run(["git", *args], cwd=tmp_path, check=True, capture_output=True)

    git("init", "-q")
    git("config", "user.email", "test@example.org")
    git("config", "user.name", "Test")
    git("commit", "--allow-empty", "-qm", "base")
    (tmp_path / "app.rs").write_text("fn common() {}\n#[cfg(windows)] fn windows() {}\n")
    git("add", "app.rs")
    git("commit", "-qm", "add functions")

    reports = []
    for name, root, sep, hits in [
        ("Linux", "/runner/work/app", "/", "DA:1,1"),
        ("macOS", "/Users/runner/work/app", "/", "DA:1,0"),
        ("Windows", r"D:\a\app", "\\", "DA:1,0\nDA:2,0"),
    ]:
        folder = tmp_path / name
        folder.mkdir()
        (folder / "manifest.txt").write_text(f"{root}{sep}Cargo.toml\n")
        (folder / "lcov.info").write_text(f"SF:{root}{sep}app.rs\n{hits}\nend_of_record")
        reports.append(folder)

    def diff_cover():
        with (tmp_path / "combined.info").open("w") as output:
            merge_lcov(reports, output)
        return subprocess.run(
            ["diff-cover", "combined.info", "--compare-branch=HEAD^", "--fail-under=90"],
            cwd=tmp_path, text=True, capture_output=True,
        )

    missed = diff_cover()
    assert missed.returncode == 1
    assert "50%" in missed.stdout and "app.rs (50.0%): Missing lines 2" in missed.stdout
    windows = tmp_path / "Windows/lcov.info"
    windows.write_text(windows.read_text().replace("DA:2,0", "DA:2,1"))
    assert diff_cover().returncode == 0


SPIKE_EXCLUDES = ROOT / "tools/spike_coverage_excludes.sh"
# How the docs describe the exemption; `<name>` is one spike directory, never a path.
DOCUMENTED_EXEMPTIONS = ["spikes/<name>/src/main.rs", "spikes/<name>/src/bin/"]


def spike_entry_points(repo):
    result = subprocess.run(
        ["bash", str(SPIKE_EXCLUDES)], cwd=repo, text=True, capture_output=True, check=True
    )
    return result.stdout.splitlines()


def test_diff_gate_exempts_only_spike_binary_entry_points(tmp_path):
    def git(*args):
        subprocess.run(["git", *args], cwd=tmp_path, check=True, capture_output=True)

    git("init", "-q")
    git("config", "user.email", "test@example.org")
    git("config", "user.name", "Test")
    git("commit", "--allow-empty", "-qm", "base")
    exempt = ["spikes/a/src/main.rs", "spikes/a/src/bin/probe.rs", "spikes/a/src/bin/probe/main.rs"]
    gated = [
        "spikes/a/src/lib.rs", "spikes/a/src/main_util.rs", "spikes/a/src/mainx/mod.rs",
        "spikes/a/build.rs", "spikes/a/tests/bench.rs", "crates/lt-core/src/main.rs",
        "crates/lt-core/src/bin/tool.rs",
        # fnmatch's `*` crosses `/`: nested crates inside a spike must stay gated.
        "spikes/a/src/engine/src/main.rs", "spikes/a/src/engine/src/bin/worker.rs",
    ]
    trace = ""
    for source in [*exempt, *gated]:
        (tmp_path / source).parent.mkdir(parents=True, exist_ok=True)
        (tmp_path / source).write_text("fn uncovered() {}\n")
        trace += f"SF:{source}\nDA:1,0\nend_of_record\n"
    (tmp_path / "lcov.info").write_text(trace)
    git("add", ".")
    git("commit", "-qm", "add")
    result = subprocess.run(
        ["diff-cover", "lcov.info", "--compare-branch=HEAD^", "--fail-under=90",
         "--exclude", *spike_entry_points(tmp_path)],
        cwd=tmp_path, text=True, capture_output=True,
    )
    reported = {line.split()[0] for line in result.stdout.splitlines() if "Missing lines" in line}
    assert result.returncode == 1
    assert reported == set(gated)


@pytest.mark.parametrize("document", ["AGENTS.md", "docs/spikes/README.md"])
def test_spike_exemption_is_documented_where_authors_look(document):
    text = (ROOT / document).read_text()
    for pattern in DOCUMENTED_EXEMPTIONS:
        assert f"`{pattern}`" in text
    assert "spikes/*/" not in text


def test_spike_exclusions_name_each_spike_literally(tmp_path):
    (tmp_path / "spikes/b-atlas/src").mkdir(parents=True)
    (tmp_path / "spikes/c.archives").mkdir(parents=True)
    assert spike_entry_points(tmp_path) == [
        "spikes/b-atlas/src/main.rs", "spikes/b-atlas/src/bin/*",
        "spikes/c.archives/src/main.rs", "spikes/c.archives/src/bin/*",
    ]
    assert spike_entry_points(tmp_path / "spikes") == []


@pytest.mark.parametrize("name", ["a[b]", ".hidden"])
def test_spike_exclusions_reject_unsafe_or_hidden_names(tmp_path, name):
    (tmp_path / "spikes" / name).mkdir(parents=True)
    result = subprocess.run(
        ["bash", str(SPIKE_EXCLUDES)], cwd=tmp_path, text=True, capture_output=True
    )
    assert result.returncode == 1
    assert name in result.stderr


@pytest.mark.parametrize("script", sorted((ROOT / "tools").glob("*.sh")), ids=lambda p: p.name)
def test_gate_scripts_avoid_bash4_only_builtins(script):
    # macOS ships Bash 3.2 as /bin/bash; these builtins abort a gate there.
    text = script.read_text()
    for builtin in ("mapfile", "readarray", "declare -A", "local -A"):
        assert builtin not in text, f"{script.name} uses {builtin}"
