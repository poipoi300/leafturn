"""The dashboard registry names executable hooks; Linux CI executes those hooks."""

import tomllib
from pathlib import Path

import pytest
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


def load_ci():
    # BaseLoader keeps GitHub's "on" key and expressions as strings.
    return yaml.load((ROOT / ".github/workflows/ci.yml").read_text(), Loader=yaml.BaseLoader)


def test_linux_runs_the_commit_stage_and_each_registered_push_gate():
    check_ci(load_ci())


def check_ci(workflow):
    assert set(workflow["on"]) == {"push", "pull_request"} and isinstance(workflow["on"], list)
    assert "if" not in workflow["jobs"]["linux"]
    for job in workflow["jobs"].values():
        for scope in (workflow, job, *job["steps"]):
            assert scope.get("continue-on-error", "false") == "false"
            assert "SKIP" not in scope.get("env", {})
            assert "shell" not in scope.get("defaults", {}).get("run", {})
            assert scope.get("shell", "bash") == "bash"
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


@pytest.mark.parametrize("bypass", ["missing-pr", "soft-job", "soft-step", "skip-job", "always", "ignore-exit"])
def test_registry_rejects_nonblocking_workflows(bypass):
    workflow = load_ci()
    linux = workflow["jobs"]["linux"]
    gate = next(s for s in linux["steps"] if "--hook-stage pre-commit" in s.get("run", ""))
    if bypass == "missing-pr":
        workflow["on"].remove("pull_request")
    elif bypass == "soft-job":
        linux["continue-on-error"] = "true"
    elif bypass == "soft-step":
        gate["continue-on-error"] = "true"
    elif bypass == "skip-job":
        linux["if"] = "false"
    elif bypass == "always":
        gate["if"] = "always()"
    else:
        gate["run"] += " || true"
    with pytest.raises((AssertionError, KeyError)):
        check_ci(workflow)
