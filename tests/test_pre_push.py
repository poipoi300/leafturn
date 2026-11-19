"""Push the installed hook's outgoing tips from checkouts that cannot gate them."""

import os
import subprocess
import sys
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
# One system hook per tip; GATED records the commit each run actually checked out.
GATE = """repos:
  - repo: local
    hooks:
      - id: gate
        name: gate
        entry: sh -c 'git rev-parse HEAD >> "$GATED"; exit {status}'
        language: system
        stages: [pre-push]
        pass_filenames: false
        always_run: true
"""
NO_HOOKS = "repos: []\n"


class Clone:
    def __init__(self, tmp_path):
        self.work = tmp_path / "work"
        self.work.mkdir()
        self.gated = tmp_path / "gated"
        remote = tmp_path / "remote.git"
        subprocess.check_call(["git", "init", "-q", "--bare", remote])
        self.git("init", "-q", "-b", "main")
        self.git("config", "user.email", "test@example.org")
        self.git("config", "user.name", "Test")
        self.git("remote", "add", "origin", str(remote))
        # Stand-ins so the hook's `uv run --locked pre-commit` reaches the real pre-commit.
        bin_dir = tmp_path / "bin"
        bin_dir.mkdir()
        (bin_dir / "uv").write_text('#!/bin/sh\nshift 2\nexec "$@"\n')
        (bin_dir / "pre-commit").write_text(f'#!/bin/sh\nexec "{sys.executable}" -m pre_commit "$@"\n')
        for tool in bin_dir.iterdir():
            tool.chmod(0o755)
        self.env = dict(
            os.environ, GATED=str(self.gated), PATH=str(bin_dir) + os.pathsep + os.environ["PATH"],
            PRE_COMMIT_HOME=str(tmp_path / "pre-commit-cache"),
        )
        hook = self.work / self.git("rev-parse", "--git-path", "hooks/pre-push")
        hook.write_bytes((ROOT / "tools/pre_push.sh").read_bytes())
        hook.chmod(0o755)

    def git(self, *args):
        return subprocess.check_output(["git", *args], cwd=self.work, text=True).strip()

    def commit(self, branch, config=None, base="main"):
        self.git("switch", "-q", "-C", branch, *([base] if self.git("branch", "--list", base) else []))
        if config is not None:
            (self.work / ".pre-commit-config.yaml").write_text(config)
            self.git("add", ".pre-commit-config.yaml")
        self.git("commit", "-q", "--allow-empty", "-m", branch)
        return self.git("rev-parse", "HEAD")

    def push(self, *refspecs):
        worktrees = self.git("worktree", "list", "--porcelain")
        result = subprocess.run(
            ["git", "push", "origin", *refspecs], cwd=self.work, env=self.env,
            capture_output=True, text=True,
        )
        assert self.git("worktree", "list", "--porcelain") == worktrees
        return result

    def gated_tips(self):
        return self.gated.read_text().split() if self.gated.exists() else []


@pytest.fixture
def clone(tmp_path):
    return Clone(tmp_path)


def test_a_passing_tip_is_gated_from_a_checkout_without_the_tooling(clone):
    clone.commit("main")
    tip = clone.commit("scaffold", GATE.format(status=0))
    clone.git("switch", "-q", "main")
    assert not (clone.work / "tools").exists()
    result = clone.push("scaffold")
    assert result.returncode == 0, result.stderr
    assert clone.gated_tips() == [tip]


def test_a_failing_tip_is_rejected_from_a_checkout_whose_config_has_no_hooks(clone):
    clone.commit("main", NO_HOOKS)
    tip = clone.commit("scaffold", GATE.format(status=1))
    clone.git("switch", "-q", "main")
    result = clone.push("scaffold")
    assert result.returncode != 0
    assert clone.gated_tips() == [tip]
    assert clone.git("ls-remote", "--heads", "origin", "scaffold") == ""


def test_a_tip_without_gate_config_is_rejected_loudly(clone):
    clone.commit("main", GATE.format(status=0))
    clone.commit("bare")
    clone.git("rm", "-q", ".pre-commit-config.yaml")
    clone.git("commit", "-qm", "drop the gates")
    result = clone.push("bare")
    assert result.returncode != 0
    assert "has no .pre-commit-config.yaml" in result.stderr
    assert clone.gated_tips() == []


def test_hook_gates_every_outgoing_ref_and_skips_deletions(clone):
    clone.commit("main", GATE.format(status=0))
    clone.git("branch", "doomed")
    clone.git("push", "-q", "origin", "--no-verify", "main", "doomed")
    passing = clone.commit("passing")
    failing = clone.commit("failing", GATE.format(status=1))
    result = clone.push("passing", "failing", ":doomed")
    assert result.returncode != 0
    assert clone.gated_tips() == [passing, failing]
    assert clone.git("ls-remote", "--heads", "origin", "failing") == ""
    assert "doomed" in clone.git("ls-remote", "--heads", "origin")
