"""Check the resolved Cargo graph against the boundaries in PLAN §4.1."""

import json
import subprocess
from pathlib import Path

NATIVE_TARGETS = ("x86_64-unknown-linux-gnu", "aarch64-apple-darwin", "x86_64-pc-windows-msvc")
# Throwaway Phase 0 probes that exercise GPUI directly may depend on it too.
UI_MEMBERS = {"lt-ui", "lt-app", "spike-a-windows-input"}
# Review the complete dependency tree before admitting pure data/maths crates.
CORE_ALLOWED: set[str] = set()


def boundary_violations(root: Path) -> set[str]:
    # Each supported CI build is native: its build scripts and proc macros
    # run on the same platform as the target being evaluated.
    return set().union(*(target_violations(root, target) for target in NATIVE_TARGETS))


def target_violations(root: Path, target: str) -> set[str]:
    metadata = json.loads(
        subprocess.check_output(
            [
                "cargo", "metadata", "--format-version=1", "--locked", "--all-features",
                "--filter-platform", target,
            ],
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
        # Declared dependencies cover every target, including those outside NATIVE_TARGETS.
        names = {dependency["name"] for dependency in packages[member]["dependencies"]}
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
