"""The dashboard registry names executable hooks, and CI runs them through forge's workflow."""

import re
import tomllib
from pathlib import Path

import pytest
import yaml

ROOT = Path(__file__).resolve().parents[1]
FORGE = "https://github.com/poipoi300/forge"
FORGE_WORKFLOW = "poipoi300/forge/.github/workflows/gates.yml"


def load_config():
    return yaml.safe_load((ROOT / ".pre-commit-config.yaml").read_text())


def load_ci():
    # BaseLoader keeps GitHub's "on" key and expressions as strings.
    return yaml.load((ROOT / ".github/workflows/ci.yml").read_text(), Loader=yaml.BaseLoader)


def forge_rev(config):
    (repo,) = (repo for repo in config["repos"] if repo["repo"] == FORGE)
    return repo["rev"]


def test_dashboard_can_run_every_hook_at_its_configured_stage():
    registry = tomllib.loads((ROOT / "forge.project.toml").read_text())["checks"]
    config = load_config()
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


def test_hooks_and_ci_pin_the_same_forge_commit():
    rev = forge_rev(load_config())
    assert re.fullmatch(r"[0-9a-f]{40}", rev)
    gates = load_ci()["jobs"]["gates"]
    assert gates["uses"] == f"{FORGE_WORKFLOW}@{rev}"


def check_ci(workflow):
    assert set(workflow["on"]) == {"push", "pull_request"} and isinstance(workflow["on"], list)
    gates = workflow["jobs"]["gates"]
    assert gates["uses"].startswith(f"{FORGE_WORKFLOW}@")
    assert set(gates) == {"uses", "with", "secrets"}
    # Every gate runs in forge's workflow; this file adds no gate steps of its own.
    for name, job in workflow["jobs"].items():
        if name == "gates":
            continue
        for step in job["steps"]:
            assert "pre-commit" not in step.get("run", "")


def test_ci_runs_every_registered_gate_through_forge():
    check_ci(load_ci())


@pytest.mark.parametrize("bypass", ["missing-pr", "skip-job", "local-gate"])
def test_registry_rejects_workflows_that_bypass_forge(bypass):
    workflow = load_ci()
    if bypass == "missing-pr":
        workflow["on"].remove("pull_request")
    elif bypass == "skip-job":
        workflow["jobs"]["gates"]["if"] = "false"
    else:
        workflow["jobs"]["spike-a"]["steps"].append(
            {"run": "uv run --locked pre-commit run --hook-stage pre-push --all-files || true"}
        )
    with pytest.raises(AssertionError):
        check_ci(workflow)


def test_every_lane_holds_the_ledger_to_the_tests_nextest_lists():
    # What registers a test differs by platform; forge's workflow runs every
    # push-stage hook on each lane, so each lane asks its own harness.
    (hook,) = (h for repo in load_config()["repos"] for h in repo["hooks"] if h["id"] == "ledger-tests-registered")
    assert hook["entry"] == "bash tools/ledger_tests_gate.sh"
    assert hook["stages"] == ["pre-push"]
    script = (ROOT / "tools/ledger_tests_gate.sh").read_text()
    listed = "cargo nextest list --locked --workspace --message-format json > target/nextest-list.json"
    checked = "cargo run --locked --quiet -p xtask -- ledger registered target/nextest-list.json"
    assert script.index(listed) < script.index(checked)
    assert "set -euo pipefail" in script


def test_coverage_covers_python_and_rust_and_exempts_only_spike_entry_points():
    (hook,) = (h for repo in load_config()["repos"] for h in repo["hooks"] if h["id"] == "tests-and-diff-coverage")
    assert hook["args"] == [
        "--python",
        "--rust",
        "--exclude-glob",
        "spikes/*/src/main.rs",
        "--exclude-glob",
        "spikes/*/src/bin/**/*",
    ]


@pytest.mark.parametrize("document", ["AGENTS.md", "docs/spikes/README.md"])
def test_spike_exemption_is_documented_where_authors_look(document):
    text = (ROOT / document).read_text()
    for pattern in ["spikes/<name>/src/main.rs", "spikes/<name>/src/bin/"]:
        assert f"`{pattern}`" in text


def test_ci_builds_lean_and_frees_disk_between_the_heavy_builds():
    workflow = load_ci()
    inputs = workflow["jobs"]["gates"]["with"]
    assert inputs["env"].split() == [
        "CARGO_PROFILE_DEV_DEBUG=line-tables-only",
        "CARGO_PROFILE_TEST_DEBUG=line-tables-only",
        "CARGO_INCREMENTAL=0",
    ]
    assert inputs["free-disk-space"] == "true"
    # The lint and ledger builds are dropped before forge's coverage build.
    assert inputs["prune-paths"] == "target/debug"
    step = workflow["jobs"]["spike-a"]["steps"][0]
    assert step["name"] == "Free runner disk space"
    assert "sudo rm -rf" in step["run"] and "/usr/share/dotnet" in step["run"]
