"""Platform-only executable lines must survive a merge, even inside a shared file."""

import subprocess

from tools.merge_lcov import merge_lcov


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
