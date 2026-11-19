"""The dashboard registry names executable hooks and CI runs them as blocking gates."""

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


def test_ci_runs_the_commit_stage_and_each_registered_push_gate():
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
            job = "coverage" if check["id"] == "tests-and-diff-coverage" else "linux"
            step, = (s for s in workflow["jobs"][job]["steps"] if s.get("run") == " ".join(check["argv"]))
            assert "if" not in step
    assert (
        commands["cargo nextest run --locked --workspace"]
        == "github.event_name == 'push' && github.ref != 'refs/heads/main'"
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


def test_all_native_reports_feed_the_diff_gate():
    jobs = load_ci()["jobs"]
    coverage = jobs["coverage"]
    assert set(coverage["needs"]) == {"linux", "portable"}
    portable = jobs["portable"]
    assert portable["runs-on"] == "${{ matrix.os }}"
    assert set(portable["strategy"]["matrix"]["os"]) == {"macos-latest", "windows-latest"}
    assert portable["if"] == coverage["if"] == "github.event_name == 'pull_request' || github.ref == 'refs/heads/main'"
    for job, condition in [(jobs["linux"], coverage["if"]), (portable, None)]:
        collect, = (s for s in job["steps"] if s.get("run") == "bash tools/collect_rust_coverage.sh")
        upload, = (s for s in job["steps"] if s.get("uses", "").startswith("actions/upload-artifact@"))
        assert collect.get("if") == upload.get("if") == condition
        assert upload["with"]["name"] == "lcov-${{ runner.os }}"
        assert upload["with"]["if-no-files-found"] == "error"
    download, = (s for s in coverage["steps"] if s.get("uses", "").startswith("actions/download-artifact@"))
    gate, = (s for s in coverage["steps"] if "tests-and-diff-coverage" in s.get("run", ""))
    assert gate["env"]["NATIVE_COVERAGE_DIR"] == download["with"]["path"]
    assert "if" not in download
    assert download["with"] == {"pattern": "lcov-*", "path": "target/coverage"}


def test_every_lane_holds_the_ledger_to_the_tests_nextest_lists():
    # What registers a test differs by platform, so each lane asks its own harness.
    config = yaml.safe_load((ROOT / ".pre-commit-config.yaml").read_text())
    hook, = (h for repo in config["repos"] for h in repo["hooks"] if h["id"] == "ledger-tests-registered")
    assert hook["entry"] == "bash tools/ledger_tests_gate.sh"
    script = (ROOT / "tools/ledger_tests_gate.sh").read_text()
    listed = "cargo nextest list --locked --workspace --message-format json > target/nextest-list.json"
    checked = "cargo run --locked --quiet -p xtask -- ledger registered target/nextest-list.json"
    assert script.index(listed) < script.index(checked)
    assert "set -euo pipefail" in script
    jobs = load_ci()["jobs"]
    registered = " ".join(
        next(c for c in tomllib.loads((ROOT / "forge.project.toml").read_text())["checks"] if c["id"] == hook["id"])["argv"]
    )
    for job, command in [(jobs["linux"], registered), (jobs["portable"], hook["entry"])]:
        step, = (s for s in job["steps"] if s.get("run") == command)
        assert "if" not in step


def test_main_push_coverage_compares_the_two_pushed_trees():
    workflow = load_ci()
    # Consecutive main pushes have different before SHAs; each diff needs its own run.
    assert "github.ref == 'refs/heads/main' && github.run_id" in workflow["concurrency"]["group"]
    job = workflow["jobs"]["coverage"]
    assert job["if"] == "github.event_name == 'pull_request' || github.ref == 'refs/heads/main'"
    gate, = (s for s in job["steps"] if "tests-and-diff-coverage" in s.get("run", ""))
    assert gate["env"]["DIFF_COVER_COMPARE_BRANCH"] == "${{ github.event.pull_request.base.sha || github.event.before }}"


def test_ci_builds_lean_and_reports_disk_before_and_after_the_heavy_steps():
    workflow = load_ci()
    assert workflow["env"] == {
        "CARGO_PROFILE_DEV_DEBUG": "line-tables-only",
        "CARGO_PROFILE_TEST_DEBUG": "line-tables-only",
        "CARGO_INCREMENTAL": "0",
    }
    for name in ("linux", "spike-a"):
        step = workflow["jobs"][name]["steps"][0]
        assert step["name"] == "Free runner disk space"
        assert "sudo rm -rf" in step["run"] and "/usr/share/dotnet" in step["run"]
        assert "df -h /" in step["run"]
    linux = [step.get("run", "") for step in workflow["jobs"]["linux"]["steps"]]
    # The lint and test build is dropped before the coverage build, and the
    # coverage build before the upload, so the two never share the disk.
    drop_debug = next(i for i, run in enumerate(linux) if "rm -rf target/debug" in run)
    coverage = linux.index("bash tools/collect_rust_coverage.sh")
    drop_coverage = next(i for i, run in enumerate(linux) if "rm -rf target/llvm-cov-target" in run)
    lint = next(i for i, run in enumerate(linux) if "--hook-stage pre-commit" in run)
    ledger = next(i for i, run in enumerate(linux) if "ledger-tests-registered" in run)
    assert lint < ledger < drop_debug < coverage < drop_coverage
    portable = [step.get("run", "") for step in workflow["jobs"]["portable"]["steps"]]
    assert any("rm -rf target/debug" in run and "df -h" in run for run in portable)
    assert any("rm -rf target/llvm-cov-target" in run and "df -h" in run for run in portable)
