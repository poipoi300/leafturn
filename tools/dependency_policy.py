"""Check the resolved Cargo graph against the boundaries in PLAN §4.1."""

import json
import subprocess
from pathlib import Path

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
