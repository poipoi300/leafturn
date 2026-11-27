"""The reproducible-build contract: release profile, xtask recipe, workflow hygiene and the recorded evidence."""

import re
import tomllib
from pathlib import Path

import pytest
import yaml

ROOT = Path(__file__).resolve().parents[1]
WORKFLOW = ".github/workflows/reproducible-build.yml"
SHA = re.compile(r"[0-9a-f]{40}")


def load_workflow():
    # BaseLoader keeps GitHub's "on" key and expressions as strings.
    return yaml.load((ROOT / WORKFLOW).read_text(), Loader=yaml.BaseLoader)


def steps(workflow):
    return [step for job in workflow["jobs"].values() for step in job["steps"]]


def check_workflow(workflow):
    assert workflow["permissions"] == {"contents": "read"}
    for job in workflow["jobs"].values():
        assert "permissions" not in job and "secrets" not in job
        assert int(job["timeout-minutes"]) > 0
    for step in steps(workflow):
        if "uses" in step:
            action, _, pinned = step["uses"].partition("@")
            assert SHA.fullmatch(pinned), step["uses"]
            if action == "actions/checkout":
                assert step["with"]["persist-credentials"] == "false"
        # Expressions reach the shell only through `env:`, never spliced into a script.
        assert "${{" not in step.get("run", ""), step["run"]
    runs = "\n".join(step.get("run", "") for step in steps(workflow))
    assert "-p xtask -- repro-check" in runs
    assert "--locked" in runs
    assert "|| true" not in runs and "continue-on-error" not in str(workflow)


def test_workflow_hygiene():
    check_workflow(load_workflow())


def test_workflow_pins_every_action_to_a_commit_ci_already_trusts():
    ci = (ROOT / ".github/workflows/ci.yml").read_text()
    for step in steps(load_workflow()):
        if "uses" in step:
            assert step["uses"] in ci, step["uses"]


def test_workflow_runs_on_main_and_on_changes_that_can_alter_the_bytes():
    on = load_workflow()["on"]
    assert on["push"]["branches"] == ["main"]
    paths = on["pull_request"]["paths"]
    for path in ["**/Cargo.toml", "**/build.rs", "Cargo.lock", "rust-toolchain.toml", "xtask/src/repro/**", WORKFLOW]:
        assert path in paths


def mutate_unpin(workflow):
    workflow["jobs"]["repro-check"]["steps"][1]["uses"] = "actions/checkout@v6"


def mutate_credentials(workflow):
    workflow["jobs"]["repro-check"]["steps"][1]["with"]["persist-credentials"] = "true"


def mutate_write(workflow):
    workflow["permissions"] = {"contents": "write"}


def mutate_expression(workflow):
    workflow["jobs"]["repro-check"]["steps"][-3]["run"] += "\necho ${{ github.head_ref }}"


def mutate_tolerate(workflow):
    workflow["jobs"]["repro-check"]["steps"][-3]["run"] += " || true"


def mutate_drop_check(workflow):
    workflow["jobs"]["repro-check"]["steps"][-3]["run"] = "cargo build --release"


@pytest.mark.parametrize(
    "mutation",
    [mutate_unpin, mutate_credentials, mutate_write, mutate_expression, mutate_tolerate, mutate_drop_check],
)
def test_workflow_check_rejects_unsafe_variants(mutation):
    workflow = load_workflow()
    mutation(workflow)
    with pytest.raises(AssertionError):
        check_workflow(workflow)


def test_release_profile_holds_codegen_to_one_deterministic_unit():
    release = tomllib.loads((ROOT / "Cargo.toml").read_text())["profile"]["release"]
    assert release["codegen-units"] == 1
    assert release["lto"] in (True, "fat")
    # Debug records carry paths; the shipped binary has none.
    assert release.get("debug", False) in (False, 0, "none")


def test_cargo_config_seeds_build_time_randomness_and_names_no_path_or_flag():
    config = tomllib.loads((ROOT / ".cargo/config.toml").read_text())
    # ahash's compile-time keys come from const-random, which reads this seed.
    # force = true ensures an ambient CONST_RANDOM_SEED cannot override it.
    seed = config["env"]["CONST_RANDOM_SEED"]
    assert isinstance(seed, dict)
    assert seed.get("value")
    assert seed.get("force") is True
    # A wrapper or rustflags here would shadow or fight the ones `xtask repro-env` sets,
    # and a remap needs the absolute path of each checkout.
    assert set(config) == {"env"}


def test_workspace_has_one_build_script_and_it_builds_test_guests_only():
    # Audit pin: a new build.rs must be reviewed for paths, timestamps and iteration order.
    scripts = sorted(
        str(path.relative_to(ROOT))
        for path in ROOT.rglob("build.rs")
        if not set(path.relative_to(ROOT).parts).intersection({"target", ".git", ".claude"})
    )
    assert scripts == ["providers/conformance/build.rs"]
    for package in ["crates/lt-app", "workers/lt-archive-worker", "workers/lt-media-worker"]:
        assert "conformance" not in (ROOT / package / "Cargo.toml").read_text()


def test_documentation_records_the_recipe_and_matching_hashes():
    text = (ROOT / "docs/reproducible-builds.md").read_text()
    assert "cargo run --locked -p xtask -- repro-check" in text
    assert "RUSTC_WRAPPER" in text and "sccache" in text
    rows = re.findall(r"^\| `(lt-[a-z-]+)` \| (\d+) \| `([0-9a-f]{64})` \| `([0-9a-f]{64})` \|$", text, re.M)
    assert {name for name, *_ in rows} == {"lt-app", "lt-archive-worker", "lt-media-worker"}
    for name, size, short, long in rows:
        assert short == long, name
        assert int(size) > 0
