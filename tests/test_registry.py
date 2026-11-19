"""The dashboard registry names executable hooks; Linux CI executes those hooks."""

import tomllib
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[1]


def test_dashboard_can_run_every_hook_at_its_configured_stage():
    registry = tomllib.loads((ROOT / "forge.project.toml").read_text())["checks"]
    config = yaml.safe_load((ROOT / ".pre-commit-config.yaml").read_text())
    hooks = {
        hook["id"]: hook.get("stages", config["default_stages"])
        for repo in config["repos"]
        for hook in repo["hooks"]
    }
    assert set(hooks) == {check["id"] for check in registry}
    for check in registry:
        stage = "pre-" + check["stage"]
        assert hooks[check["id"]] == [stage]
        assert check["argv"] == [
            "uv",
            "run",
            "--locked",
            "pre-commit",
            "run",
            check["id"],
            "--hook-stage",
            stage,
            "--all-files",
        ]


def test_linux_runs_the_commit_stage_and_each_registered_push_gate():
    workflow = yaml.safe_load((ROOT / ".github/workflows/ci.yml").read_text())
    steps = workflow["jobs"]["linux"]["steps"]
    commands = {step["run"]: step.get("if") for step in steps if "run" in step}
    assert (
        commands["uv run --locked pre-commit run --hook-stage pre-commit --all-files"]
        is None
    )
    registry = tomllib.loads((ROOT / "forge.project.toml").read_text())["checks"]
    for check in registry:
        if check["stage"] == "push":
            expected = (
                "github.event_name == 'pull_request'"
                if check["id"] == "tests-and-diff-coverage"
                else None
            )
            assert commands[" ".join(check["argv"])] == expected
    assert (
        commands["cargo nextest run --locked --workspace"]
        == "github.event_name == 'push'"
    )
