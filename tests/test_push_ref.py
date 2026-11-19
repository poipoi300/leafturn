"""Exercise both registered push hooks with a dirty checkout on a different commit."""

import os
import shlex
import subprocess
from pathlib import Path

import pytest
import yaml

ROOT = Path(__file__).resolve().parents[1]


@pytest.mark.parametrize("hook_id", ["cargo-deny", "tests-and-diff-coverage"])
@pytest.mark.parametrize("status", [0, 13])
def test_push_gate_reads_the_outgoing_tree_and_cleans_up(tmp_path, hook_id, status):
    def git(*args):
        return subprocess.check_output(["git", *args], cwd=tmp_path, text=True).strip()

    git("init", "-q")
    git("config", "user.email", "test@example.org")
    git("config", "user.name", "Test")
    tools = tmp_path / "tools"
    tools.mkdir()
    wrapper = ROOT / "tools/at_push_ref.sh"
    (tools / wrapper.name).write_bytes(wrapper.read_bytes())
    probe = '#!/bin/sh\ncat version > "$OBSERVED"\nexit "$GATE_STATUS"\n'
    (tools / "rust_coverage_gate.sh").write_text(probe)
    cargo = tmp_path / "cargo"
    cargo.write_text(probe)
    cargo.chmod(0o755)
    version = tmp_path / "version"
    version.write_text("outgoing")
    git("add", ".")
    git("commit", "-qm", "outgoing")
    outgoing = git("rev-parse", "HEAD")
    version.write_text("current")
    git("commit", "-qam", "current")
    version.write_text("dirty")
    worktrees = git("worktree", "list", "--porcelain")
    config = yaml.safe_load((ROOT / ".pre-commit-config.yaml").read_text())
    entry, = (h["entry"] for r in config["repos"] for h in r["hooks"] if h["id"] == hook_id)
    observed = tmp_path / "observed"
    env = dict(os.environ, PRE_COMMIT_TO_REF=outgoing, OBSERVED=str(observed),
               GATE_STATUS=str(status), PATH=str(tmp_path) + os.pathsep + os.environ["PATH"])
    result = subprocess.run(shlex.split(entry), cwd=tmp_path, env=env)
    assert result.returncode == status
    assert observed.read_text() == "outgoing"
    assert version.read_text() == "dirty"
    assert git("worktree", "list", "--porcelain") == worktrees
