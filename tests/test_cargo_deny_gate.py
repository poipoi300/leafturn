"""The cargo-deny gate enforces the exact CI-pinned version before running checks."""

from __future__ import annotations

import os
import subprocess
import sys
from pathlib import Path

import pytest

from tools import cargo_deny_gate

ROOT = Path(__file__).resolve().parents[1]


def write_fake_repo(tmp_path: Path, cargo_tools: str) -> Path:
    ci = tmp_path / ".github" / "workflows" / "ci.yml"
    ci.parent.mkdir(parents=True, exist_ok=True)
    ci.write_text(
        "jobs:\n"
        "  gates:\n"
        "    with:\n"
        f"      cargo-tools: {cargo_tools}\n",
        encoding="utf-8",
    )
    return tmp_path


def install_fake_subprocess(
    monkeypatch, *, version_stdout: str = "", version_stderr: str = "", version_rc: int = 0,
    check_rcs: tuple[int, ...] = (0, 0),
):
    calls: list[tuple[list[str], Path]] = []
    check_results = iter(check_rcs)

    def fake_run(cmd, *, cwd, capture_output=False, text=False, check=False):
        calls.append((list(cmd), Path(cwd)))
        if list(cmd) == ["cargo", "deny", "--version"]:
            return subprocess.CompletedProcess(cmd, version_rc, stdout=version_stdout, stderr=version_stderr)
        if list(cmd[:2]) == ["cargo", "deny"] and "check" in cmd:
            return subprocess.CompletedProcess(cmd, next(check_results))
        raise AssertionError(f"unexpected command: {cmd!r}")

    monkeypatch.setattr(cargo_deny_gate.subprocess, "run", fake_run)
    return calls


def test_pinned_cargo_deny_version_reads_ci_pin(tmp_path):
    repo = write_fake_repo(tmp_path, "cargo-nextest@0.9.151,cargo-deny@0.22.3")
    assert cargo_deny_gate.pinned_cargo_deny_version(repo) == "0.22.3"


@pytest.mark.parametrize(
    "cargo_tools",
    [
        "cargo-nextest@0.9.151,cargo-llvm-cov@0.9.1",
        "cargo-deny,cargo-nextest@0.9.151",
        "cargo-deny@0.22,cargo-nextest@0.9.151",
        "cargo-deny@0.22.3,cargo-deny@0.22.3",
        "cargo-nextest@0.9.151,,cargo-llvm-cov@0.9.1",
    ],
)
def test_pinned_cargo_deny_version_rejects_missing_or_ambiguous_pins(tmp_path, cargo_tools):
    repo = write_fake_repo(tmp_path, cargo_tools)
    with pytest.raises(ValueError):
        cargo_deny_gate.pinned_cargo_deny_version(repo)


def test_pinned_cargo_deny_version_ignores_empty_comma_segments(tmp_path):
    repo = write_fake_repo(tmp_path, "cargo-nextest@0.9.151,,cargo-deny@0.22.3,")
    assert cargo_deny_gate.pinned_cargo_deny_version(repo) == "0.22.3"


@pytest.mark.parametrize(
    ("raw", "expected"),
    [
        ("cargo-deny 0.22.3\n", "0.22.3"),
        ("cargo-deny 0.22.3\r\n", "0.22.3"),
        ("cargo-deny 0.22.3-rc.1\n", "0.22.3-rc.1"),
        ("cargo-deny 0.22\n", None),
        ("error: no such command: deny\n", None),
        ("", None),
    ],
)
def test_parse_cargo_deny_version(raw, expected):
    assert cargo_deny_gate.parse_cargo_deny_version(raw) == expected


def test_run_gate_rejects_mismatched_version_before_running_check(tmp_path, monkeypatch, capsys):
    repo = write_fake_repo(tmp_path / "repo", "cargo-deny@0.22.3")
    calls = install_fake_subprocess(monkeypatch, version_stdout="cargo-deny 0.21.0\n")

    rc = cargo_deny_gate.run_gate(root=repo)
    assert rc == 1
    err = capsys.readouterr().err
    assert "found cargo-deny 0.21.0, expected 0.22.3" in err
    assert "cargo install --locked cargo-deny --version 0.22.3" in err
    assert calls == [(["cargo", "deny", "--version"], repo)]


def test_run_gate_forwards_check_args_and_keeps_root_graph_output(tmp_path, monkeypatch):
    repo = write_fake_repo(tmp_path / "repo", "cargo-deny@0.22.3")
    calls = install_fake_subprocess(monkeypatch, version_stdout="cargo-deny 0.22.3\n")

    rc = cargo_deny_gate.run_gate(["bans", "--graph", "graphs"], root=repo)
    assert rc == 0
    assert calls == [
        (["cargo", "deny", "--version"], repo),
        (
            ["cargo", "deny", "--locked", "--manifest-path", "Cargo.toml",
             "--config", "deny.toml", "check", "bans", "--graph", "graphs"],
            repo,
        ),
        (
            ["cargo", "deny", "--locked", "--manifest-path", "sdk/starter-wasm-plugin/Cargo.toml",
             "--config", "deny.toml", "check", "bans"],
            repo,
        ),
    ]


@pytest.mark.parametrize(
    "graph_args",
    [
        ["-s", "-g", "graphs"],
        ["-s", "--graph=graphs"],
        ["-s", "-ggraphs"],
        ["-s", "-g=graphs"],
        ["-sg", "graphs"],
        ["-sggraphs"],
    ],
)
def test_sdk_check_keeps_other_options_when_graph_output_is_requested(graph_args):
    assert cargo_deny_gate.without_graph_output(["bans", *graph_args, "--hide-inclusion-graph"]) == [
        "bans", "-s", "--hide-inclusion-graph",
    ]


@pytest.mark.parametrize("check_rcs", [(1, 0), (0, 1)])
def test_run_gate_propagates_either_cargo_deny_check_failure(tmp_path, monkeypatch, check_rcs):
    repo = write_fake_repo(tmp_path / "repo", "cargo-deny@0.22.3")
    calls = install_fake_subprocess(monkeypatch, version_stdout="cargo-deny 0.22.3\n", check_rcs=check_rcs)

    assert cargo_deny_gate.run_gate(root=repo) == 1
    assert len(calls) == 3


def test_run_gate_reports_missing_cargo(tmp_path, monkeypatch, capsys):
    repo = write_fake_repo(tmp_path / "repo", "cargo-deny@0.22.3")

    def missing_cargo(*_args, **_kwargs):
        raise FileNotFoundError("cargo")

    monkeypatch.setattr(cargo_deny_gate.subprocess, "run", missing_cargo)

    assert cargo_deny_gate.run_gate(root=repo) == 1
    err = capsys.readouterr().err
    assert "`cargo` not found on PATH" in err
    assert "0.22.3" in err


def test_run_gate_reports_failed_version_probe(tmp_path, monkeypatch, capsys):
    repo = write_fake_repo(tmp_path / "repo", "cargo-deny@0.22.3")
    install_fake_subprocess(
        monkeypatch,
        version_stderr="error: no such command: deny\n",
        version_rc=101,
    )

    assert cargo_deny_gate.run_gate(root=repo) == 1
    err = capsys.readouterr().err
    assert "`cargo deny --version` failed" in err
    assert "no such command: deny" in err


def test_run_gate_reports_unrecognized_version_output(tmp_path, monkeypatch, capsys):
    repo = write_fake_repo(tmp_path / "repo", "cargo-deny@0.22.3")
    install_fake_subprocess(monkeypatch, version_stdout="unexpected-tool 1.0\n", version_rc=0)

    assert cargo_deny_gate.run_gate(root=repo) == 1
    err = capsys.readouterr().err
    assert "unrecognized `cargo deny --version` output" in err


def test_main_uses_default_repo_root_and_invokes_gate(monkeypatch):
    called: list[tuple[tuple[str, ...], Path]] = []

    def fake_run_gate(extra_args=(), root=cargo_deny_gate.ROOT):
        called.append((tuple(extra_args), root))
        return 0

    monkeypatch.setattr(cargo_deny_gate, "run_gate", fake_run_gate)
    assert cargo_deny_gate.main(["advisories"]) == 0
    assert called == [(("advisories",), ROOT)]


@pytest.mark.skipif(os.name != "posix", reason="POSIX executable shim")
def test_cli_entrypoint_rejects_wrong_cargo_deny_version(tmp_path):
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    cargo = bin_dir / "cargo"
    cargo.write_text(
        "#!/bin/sh\n"
        'if [ "$*" = "deny --version" ]; then\n'
        "    printf 'cargo-deny 0.0.0\\n'\n"
        "    exit 0\n"
        "fi\n"
        "exit 2\n",
        encoding="utf-8",
    )
    cargo.chmod(0o755)
    env = dict(os.environ, PATH=f"{bin_dir}{os.pathsep}{os.environ['PATH']}")
    result = subprocess.run(
        [sys.executable, str(ROOT / "tools" / "cargo_deny_gate.py")],
        cwd=ROOT,
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )
    assert result.returncode == 1
    expected = cargo_deny_gate.pinned_cargo_deny_version(ROOT)
    assert f"found cargo-deny 0.0.0, expected {expected}" in result.stderr
