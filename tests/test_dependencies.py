"""Exercise workspace boundaries with actual Cargo metadata."""

import subprocess
from pathlib import Path

import pytest

from tools.dependency_policy import boundary_violations

ROOT = Path(__file__).resolve().parents[1]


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
