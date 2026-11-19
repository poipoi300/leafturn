"""Exercise the vendored forge checks through the same CLI used by the hooks."""

import subprocess
import sys

import pytest

from tools import repo_hygiene


@pytest.mark.parametrize(
    ("check", "bad", "good"),
    [
        ("trailing-whitespace", "line \n", "line\n"),
        ("end-of-file-fixer", "line\n\n", "line\n"),
        ("check-merge-conflict", "<" * 7 + " branch\n", "merged\n"),
        ("check-added-large-files", "x" * 1025, "x"),
        ("check-yaml", "a: [\n", "a: []\n"),
        ("check-toml", "[a\n", "[a]\n"),
        ("check-json", "{\n", "{}\n"),
        ("debug-statements", "break" + "point()\n", "pass\n"),
        ("detect-private-key", "-----BEGIN " + "PRIVATE KEY-----\n", "public\n"),
    ],
)
def test_hook_rejects_bad_input_and_accepts_clean_input(
    tmp_path, monkeypatch, check, bad, good
):
    path = tmp_path / "sample"
    monkeypatch.setattr(sys, "argv", ["hygiene", "--max-kb=1", check, str(path)])
    path.write_text(bad)
    assert repo_hygiene.main() == 1
    if check in {"trailing-whitespace", "end-of-file-fixer"}:
        assert path.read_text() == good
    path.write_text(good)
    assert repo_hygiene.main() == 0


@pytest.mark.parametrize("names", [("Readme", "README"), ("É.txt", "é.txt"), ("É", "e\u0301"), ("SS", "ß")])
def test_case_collision_is_checked_against_the_git_index(tmp_path, monkeypatch, names):
    monkeypatch.chdir(tmp_path)
    subprocess.run(["git", "init", "-q"], check=True)
    # Populate the index directly so the fixture also works on case-insensitive disks.
    blob = (
        subprocess.check_output(["git", "hash-object", "-w", "--stdin"], input=b"")
        .decode()
        .strip()
    )
    monkeypatch.setattr(sys, "argv", ["hygiene", "check-case-conflict"])
    for name, result in zip(names, (0, 1), strict=True):
        subprocess.run(
            [
                "git",
                "-c",
                "core.ignorecase=false",
                "update-index",
                "--add",
                "--cacheinfo",
                f"100644,{blob},{name}",
            ],
            check=True,
        )
        assert repo_hygiene.main() == result
