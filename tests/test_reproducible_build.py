"""The reproducible-build contract: release profile, xtask recipe, workflow hygiene and the recorded evidence."""

import json
import re
import shutil
import subprocess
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


def test_workspace_builds_use_the_same_linux_image_as_the_gates():
    ci = yaml.load((ROOT / ".github/workflows/ci.yml").read_text(), Loader=yaml.BaseLoader)
    images = yaml.safe_load(ci["jobs"]["gates"]["with"]["os"])
    (linux_image,) = (image for image in images if image.startswith("ubuntu-"))
    assert load_workflow()["jobs"]["repro-check"]["runs-on"] == linux_image
    canary = yaml.load((ROOT / ".github/workflows/kit-canary.yml").read_text(encoding="utf-8"), Loader=yaml.BaseLoader)
    assert canary["jobs"]["canary"]["runs-on"] == linux_image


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
        path.relative_to(ROOT).as_posix()
        for path in ROOT.rglob("build.rs")
        if not set(path.relative_to(ROOT).parts).intersection({"target", ".git", ".claude"})
    )
    assert scripts == ["providers/conformance/build.rs"]


def release_paths_to(metadata, packages, target="conformance"):
    """The dependency path from each of `packages` to `target` that a build of it compiles.

    Follows normal and build edges on every platform, as `cargo tree -e normal,build
    --target all -i <target>` does; dev edges are never built for a release.
    """
    names = {package["id"]: package["name"] for package in metadata["packages"]}
    nodes = {node["id"]: node for node in metadata["resolve"]["nodes"]}
    roots = {names[member]: member for member in metadata["workspace_members"]}
    found = {}
    for package in packages:
        parents = {roots[package]: None}
        pending = [roots[package]]
        while pending:
            current = pending.pop()
            if names[current] == target:
                path = []
                while current is not None:
                    path.append(names[current])
                    current = parents[current]
                found[package] = path[::-1]
                break
            for edge in nodes[current]["deps"]:
                built = any(kind["kind"] in (None, "build") for kind in edge["dep_kinds"])
                if built and edge["pkg"] not in parents:
                    parents[edge["pkg"]] = current
                    pending.append(edge["pkg"])
    return found


def cargo_metadata(root, *extra):
    command = ["cargo", "metadata", "--format-version", "1", "--all-features", *extra]
    result = subprocess.run(command, cwd=root, capture_output=True, encoding="utf-8", check=False)
    assert result.returncode == 0, result.stderr
    return json.loads(result.stdout)


def test_no_release_binary_builds_the_conformance_guests():
    # Audit pin: conformance/build.rs runs a nested Cargo build of the test guests, so no
    # release package may compile it. Tests may use its guests through dev-dependencies,
    # which `cargo build --release --bin` never builds. Like tests/test_dependencies.py,
    # this lets Cargo fetch sources the checkout does not have yet.
    metadata = cargo_metadata(ROOT, "--locked")
    # The packages that hold the binaries `xtask repro-check` builds for a release.
    source = (ROOT / "xtask/src/repro/env.rs").read_text()
    listed = re.search(r"RELEASE_BINS: \[&str; \d+\] = \[(.*?)\];", source, re.S)
    bins = set(re.findall(r'"([^"]+)"', listed[1]))
    owners = {
        target["name"]: package["name"]
        for package in metadata["packages"]
        if package["id"] in metadata["workspace_members"]
        for target in package["targets"]
        if "bin" in target["kind"]
    }
    assert bins and bins <= owners.keys()
    assert release_paths_to(metadata, sorted({owners[name] for name in bins})) == {}
    # The check sees lt-app's test-only edge and skips it, so it is not vacuous.
    names = {package["id"]: package["name"] for package in metadata["packages"]}
    app = next(node for node in metadata["resolve"]["nodes"] if names[node["id"]] == "lt-app")
    edge = next(edge for edge in app["deps"] if names[edge["pkg"]] == "conformance")
    assert {kind["kind"] for kind in edge["dep_kinds"]} == {"dev"}


def synthetic_workspace(root, app, middle=""):
    """A workspace of `lt-app` declaring `app`, `middle` declaring `middle`, and `conformance`."""
    shutil.copyfile(ROOT / "rust-toolchain.toml", root / "rust-toolchain.toml")
    (root / "Cargo.toml").write_text(
        '[workspace]\nmembers = ["lt-app", "middle", "conformance"]\nresolver = "2"\n'
    )
    for name, declared in [("lt-app", app), ("middle", middle), ("conformance", "")]:
        (root / name / "src").mkdir(parents=True)
        (root / name / "src/lib.rs").write_text("")
        (root / name / "Cargo.toml").write_text(
            f'[package]\nname = "{name}"\nversion = "0.1.0"\nedition = "2024"\n\n{declared}'
        )
    return cargo_metadata(root, "--offline")


CONFORMANCE = 'conformance = { path = "../conformance" }\n'
MIDDLE = 'middle = { path = "../middle" }\n'


@pytest.mark.parametrize(
    ("app", "middle", "path"),
    [
        (f"[dependencies]\n{CONFORMANCE}", "", ["lt-app", "conformance"]),
        (f"[build-dependencies]\n{CONFORMANCE}", "", ["lt-app", "conformance"]),
        (
            f"[target.'cfg(windows)'.dependencies]\n{CONFORMANCE}",
            "",
            ["lt-app", "conformance"],
        ),
        (
            (
                "[dependencies]\n"
                'conformance = { path = "../conformance", optional = true }\n'
                "[features]\nguests = [\"dep:conformance\"]\n"
            ),
            "",
            ["lt-app", "conformance"],
        ),
        (f"[dependencies]\n{MIDDLE}", f"[dependencies]\n{CONFORMANCE}", ["lt-app", "middle", "conformance"]),
        (
            f"[build-dependencies]\n{MIDDLE}",
            f"[target.'cfg(target_os = \"macos\")'.dependencies]\n{CONFORMANCE}",
            ["lt-app", "middle", "conformance"],
        ),
        (
            f"[dependencies]\n{CONFORMANCE}[dev-dependencies]\n{CONFORMANCE}",
            "",
            ["lt-app", "conformance"],
        ),
        (
            f"[dependencies]\n{MIDDLE}",
            f"[build-dependencies]\n{CONFORMANCE}",
            ["lt-app", "middle", "conformance"],
        ),
        (f"[dev-dependencies]\n{CONFORMANCE}", "", None),
        (f"[dependencies]\n{MIDDLE}", f"[dev-dependencies]\n{CONFORMANCE}", None),
    ],
    ids=[
        "normal",
        "build",
        "target-specific",
        "optional",
        "through-a-normal-dependency",
        "through-a-build-dependency",
        "normal-and-dev",
        "build-dependency-of-a-dependency",
        "dev",
        "dev-of-a-dependency",
    ],
)
def test_the_conformance_check_follows_only_edges_a_release_build_compiles(tmp_path, app, middle, path):
    metadata = synthetic_workspace(tmp_path, app, middle)
    expected = {} if path is None else {"lt-app": path}
    assert release_paths_to(metadata, ["lt-app"]) == expected


def test_documentation_records_the_recipe_and_matching_hashes():
    text = (ROOT / "docs/reproducible-builds.md").read_text()
    assert "cargo run --locked -p xtask -- repro-check" in text
    assert "RUSTC_WRAPPER" in text and "sccache" in text
    rows = re.findall(r"^\| `(lt-[a-z-]+)` \| (\d+) \| `([0-9a-f]{64})` \| `([0-9a-f]{64})` \|$", text, re.M)
    assert {name for name, *_ in rows} == {"lt-app", "lt-archive-worker", "lt-media-worker"}
    for name, size, short, long in rows:
        assert short == long, name
        assert int(size) > 0
