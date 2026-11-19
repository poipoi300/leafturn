"""Exercise workspace boundaries with actual Cargo metadata."""

import shutil
import subprocess
from pathlib import Path

import pytest

from tools.dependency_policy import boundary_violations

ROOT = Path(__file__).resolve().parents[1]


@pytest.fixture
def cargo_workspace(tmp_path):
    shutil.copyfile(ROOT / "rust-toolchain.toml", tmp_path / "rust-toolchain.toml")
    return tmp_path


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
        ("spike-a-windows-input", "gpui-kit", set()),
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
    cargo_workspace, owner, package, errors
):
    create_bridge_workspace(cargo_workspace, owner, package, "build-dependencies")
    assert boundary_violations(cargo_workspace) == errors


def test_unix_build_script_cannot_reach_a_windows_dependency(cargo_workspace):
    create_bridge_workspace(cargo_workspace, "lt-input", "gpui", "target.'cfg(unix)'.build-dependencies")
    assert not boundary_violations(cargo_workspace)


@pytest.mark.parametrize(
    ("owner", "errors"),
    [
        ("lt-input", {"lt-input reaches UI package gpui"}),
        (
            "lt-core",
            {"lt-core reaches UI package gpui", "lt-core reaches unapproved package gpui"},
        ),
    ],
)
def test_direct_declaration_for_an_unsupported_target_is_rejected(
    cargo_workspace, owner, errors
):
    (cargo_workspace / "Cargo.toml").write_text(
        '[workspace]\nmembers = ["owner"]\nexclude = ["leaf"]\nresolver = "3"\n'
    )
    for folder, name, deps in [
        (
            "owner",
            owner,
            "[target.aarch64-unknown-linux-gnu.dependencies]\n"
            'gpui = { path = "../leaf" }',
        ),
        ("leaf", "gpui", ""),
    ]:
        path = cargo_workspace / folder
        (path / "src").mkdir(parents=True)
        (path / "src/lib.rs").touch()
        (path / "Cargo.toml").write_text(
            f'[package]\nname = "{name}"\nversion = "0.1.0"\nedition = "2024"\n{deps}\n'
        )
    subprocess.run(
        ["cargo", "generate-lockfile", "--offline"], cwd=cargo_workspace, check=True
    )
    assert boundary_violations(cargo_workspace) == errors


def create_bridge_workspace(cargo_workspace, owner, package, section):
    # An external bridge hides a package behind a renamed, optional Windows dependency.
    (cargo_workspace / "Cargo.toml").write_text(
        '[workspace]\nmembers = ["owner"]\nexclude = ["bridge", "leaf"]\nresolver = "3"\n'
    )
    for folder, name, deps in [
        (
            "owner",
            owner,
            f"[{section}]\n"
            'bridge = { path = "../bridge", features = ["alias"] }',
        ),
        (
            "bridge",
            "bridge",
            f'[target.\'cfg(windows)\'.dependencies]\nalias = {{ path = "../leaf", package = "{package}", optional = true }}',
        ),
        ("leaf", package, ""),
    ]:
        path = cargo_workspace / folder
        (path / "src").mkdir(parents=True)
        (path / "src/lib.rs").touch()
        (path / "Cargo.toml").write_text(
            f'[package]\nname = "{name}"\nversion = "0.1.0"\nedition = "2024"\n{deps}\n'
        )
    subprocess.run(
        ["cargo", "generate-lockfile", "--offline"], cwd=cargo_workspace, check=True
    )


def test_fixture_cargo_uses_the_workspace_toolchain(cargo_workspace):
    def selected_toolchain(path):
        return subprocess.check_output(
            ["rustup", "show", "active-toolchain"], text=True, cwd=path
        ).split()[0]

    assert selected_toolchain(cargo_workspace) == selected_toolchain(ROOT)
