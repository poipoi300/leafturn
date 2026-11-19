"""Keep every workspace member except the two UI entry points headless."""

import json
import subprocess
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
UI_MEMBERS = {"lt-ui", "lt-app"}
# Review the complete dependency tree before admitting pure data/maths crates.
CORE_ALLOWED: set[str] = set()


def boundary_violations(root: Path) -> set[str]:
    metadata = json.loads(
        subprocess.check_output(
            ["cargo", "metadata", "--format-version=1", "--locked", "--all-features"],
            cwd=root,
        )
    )
    packages = {package["id"]: package for package in metadata["packages"]}
    nodes = {node["id"]: node for node in metadata["resolve"]["nodes"]}
    errors = set()
    for member in metadata["workspace_members"]:
        owner = packages[member]["name"]
        if owner in UI_MEMBERS:
            continue
        # Cargo retains the real package name here even for renamed, optional,
        # target-specific and build/dev declarations.
        names = {dep["name"] for dep in packages[member]["dependencies"]}
        seen = {member}
        pending = [member]
        while pending:
            current = pending.pop()
            for edge in nodes[current]["deps"]:
                if current != member and all(
                    kind["kind"] == "dev" for kind in edge["dep_kinds"]
                ):
                    continue
                child = edge["pkg"]
                names.add(packages[child]["name"])
                if child not in seen:
                    seen.add(child)
                    pending.append(child)
        for name in names:
            if name in {"gpui", "gpui-kit"} or name.startswith("gpui-pre"):
                errors.add(f"{owner} reaches UI package {name}")
            if owner == "lt-core" and name not in CORE_ALLOWED:
                errors.add(f"lt-core reaches unapproved package {name}")
    return errors


def test_workspace_respects_headless_boundaries():
    assert not (errors := boundary_violations(ROOT)), sorted(errors)


@pytest.mark.parametrize(
    ("owner", "package", "errors"),
    [
        ("lt-input", "gpui", {"lt-input reaches UI package gpui"}),
        ("lt-layout", "gpui-kit", {"lt-layout reaches UI package gpui-kit"}),
        ("lt-sched", "gpui-prebuilt", {"lt-sched reaches UI package gpui-prebuilt"}),
        ("lt-ui", "gpui-kit", set()),
        ("lt-app", "gpui", set()),
        (
            "lt-core",
            "image",
            {
                "lt-core reaches unapproved package bridge",
                "lt-core reaches unapproved package image",
            },
        ),
        (
            "lt-core",
            "rusqlite",
            {
                "lt-core reaches unapproved package bridge",
                "lt-core reaches unapproved package rusqlite",
            },
        ),
    ],
)
def test_policy_follows_real_packages_across_target_and_feature_edges(
    tmp_path, owner, package, errors
):
    # An external bridge hides a package behind a renamed, optional Windows dependency.
    (tmp_path / "Cargo.toml").write_text(
        '[workspace]\nmembers = ["owner"]\nexclude = ["bridge", "leaf"]\nresolver = "3"\n'
    )
    for folder, name, deps in [
        (
            "owner",
            owner,
            '[build-dependencies]\nbridge = { path = "../bridge", features = ["alias"] }',
        ),
        (
            "bridge",
            "bridge",
            f'[target.\'cfg(windows)\'.dependencies]\nalias = {{ path = "../leaf", package = "{package}", optional = true }}',
        ),
        ("leaf", package, ""),
    ]:
        path = tmp_path / folder
        (path / "src").mkdir(parents=True)
        (path / "src/lib.rs").touch()
        (path / "Cargo.toml").write_text(
            f'[package]\nname = "{name}"\nversion = "0.1.0"\nedition = "2024"\n{deps}\n'
        )
    subprocess.run(
        ["cargo", "generate-lockfile", "--offline"], cwd=tmp_path, check=True
    )
    assert boundary_violations(tmp_path) == errors
