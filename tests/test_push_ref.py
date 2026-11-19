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


def test_push_hook_gates_every_outgoing_ref_and_skips_deletions(tmp_path):
    def git(*args, cwd=tmp_path / "work"):
        return subprocess.check_output(["git", *args], cwd=cwd, text=True).strip()

    remote = tmp_path / "remote.git"
    work = tmp_path / "work"
    subprocess.check_call(["git", "init", "-q", "--bare", remote])
    work.mkdir()
    git("init", "-q", "-b", "main")
    git("config", "user.email", "test@example.org")
    git("config", "user.name", "Test")
    git("remote", "add", "origin", str(remote))
    git("commit", "-q", "--allow-empty", "-m", "base")
    git("branch", "doomed")
    git("push", "-q", "origin", "main", "doomed", cwd=work)
    for branch in ("passing", "failing"):
        git("switch", "-q", "-c", branch, "main")
        git("commit", "-q", "--allow-empty", "-m", branch)
    failing = git("rev-parse", "failing")
    hook = Path(git("rev-parse", "--git-path", "hooks/pre-push"))
    hook = work / hook
    hook.write_text("#!/bin/sh\nexec bash " + shlex.quote(str(ROOT / "tools/pre_push.sh")) + "\n")
    hook.chmod(0o755)
    # A stand-in for `uv run pre-commit` that fails only the second ref's tip.
    uv = tmp_path / "bin" / "uv"
    uv.parent.mkdir()
    uv.write_text('#!/bin/sh\necho "$PRE_COMMIT_TO_REF" >> "$GATED"\n[ "$PRE_COMMIT_TO_REF" != "$FAILING" ]\n')
    uv.chmod(0o755)
    gated = tmp_path / "gated"
    env = dict(os.environ, GATED=str(gated), FAILING=failing,
               PATH=str(uv.parent) + os.pathsep + os.environ["PATH"])
    result = subprocess.run(
        ["git", "push", "origin", "passing", "failing", ":doomed"],
        cwd=work, env=env,
    )
    assert result.returncode != 0
    assert gated.read_text().split() == [git("rev-parse", "passing"), failing]
    assert git("ls-remote", "--heads", "origin", "failing") == ""
