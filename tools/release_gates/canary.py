"""Patch GPUI Kit, and optionally GPUI Fast, without keeping the edit.

Cargo only honours `[patch]` in a workspace manifest. The helper relaxes the
exact `gpui-kit` pin (a git `main` version would not satisfy `=0.10.0`),
appends the patch, and writes `.cargo/config.toml` so the fetch uses the git
CLI. `canary-restore` puts the original bytes back, including `Cargo.lock`.
"""

import base64
import json
import re
from dataclasses import dataclass
from pathlib import Path

from tools.release_gates import GateError

KIT_GIT = "https://github.com/longbridge/gpui-kit"
FAST_GIT = "https://github.com/longbridge/gpui-fast"
KIT_PACKAGES = ("gpui-kit",)
FAST_PACKAGES = (
    "gpui-pre",
    "gpui-pre-macros",
    "gpui-pre-platform",
    "gpui-pre-reqwest-client",
    "gpui-pre-sum-tree",
    "gpui-pre-web",
)
_REF = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._/-]{0,127}$")
_KIT_TABLE = re.compile(r'(gpui-kit\s*=\s*\{\s*version\s*=\s*")=0\.10\.0(")')
_KIT_STRING = re.compile(r'(gpui-kit\s*=\s*")=0\.10\.0(")')
_CONFIG = """\
# Temporary Leafturn canary. Cargo reads [patch] from the workspace manifest,
# not from this file. canary-restore deletes it.
[net]
git-fetch-with-cli = true
"""
_SKIP = {".git", "target"}


@dataclass(frozen=True)
class CanarySpec:
    """Git refs for one canary leg."""

    kit_ref: str = "main"
    fast: bool = False
    fast_ref: str = "main"


def require_ref(name: str, value: str) -> str:
    """Reject a ref that cannot be a single TOML string."""

    if not _REF.fullmatch(value) or ".." in value.split("/"):
        raise GateError(f"{name} is not a safe git ref: {value!r}")
    return value


def parse_spec(kit_ref: str, fast: str, fast_ref: str) -> CanarySpec:
    """Build a spec from CLI strings. `fast` is `true` or `false`."""

    if fast not in {"true", "false"}:
        raise GateError(f"fast must be true or false, got {fast!r}")
    return CanarySpec(
        kit_ref=require_ref("kit ref", kit_ref),
        fast=fast == "true",
        fast_ref=require_ref("fast ref", fast_ref),
    )


def relax_kit_pin(text: str) -> str:
    """Turn an exact 0.10.0 gpui-kit pin into `>=0.10.0`.

    Caret `0.10.0` still excludes 0.11, and `main` is ahead of the pin.
    """

    text = _KIT_TABLE.sub(r"\1>=0.10.0\2", text)
    return _KIT_STRING.sub(r"\1>=0.10.0\2", text)


def patch_table(spec: CanarySpec) -> str:
    """The `[patch.crates-io]` table for this canary leg.

    Kit `main` carries the `gpui-pre` pin it was built against, so the kit leg
    moves `gpui-pre` by resolving that manifest. The fast leg replaces the
    `gpui-pre-*` crates with the compat shims in the GPUI Fast repo.
    """

    lines = ["[patch.crates-io]"]
    for name in KIT_PACKAGES:
        lines.append(f'{name} = {{ git = "{KIT_GIT}", branch = "{spec.kit_ref}" }}')
    if spec.fast:
        for name in FAST_PACKAGES:
            lines.append(f'{name} = {{ git = "{FAST_GIT}", branch = "{spec.fast_ref}" }}')
    return "\n".join(lines) + "\n"


def manifests(workspace: Path) -> list[Path]:
    """Cargo manifests outside `target` and `.git`."""

    found = []
    for path in workspace.rglob("Cargo.toml"):
        if _SKIP.intersection(path.relative_to(workspace).parts):
            continue
        found.append(path)
    return sorted(found)


def _snapshot(path: Path, workspace: Path) -> dict[str, object]:
    relative = path.relative_to(workspace).as_posix()
    if path.exists():
        return {
            "path": relative,
            "existed": True,
            "bytes": base64.b64encode(path.read_bytes()).decode("ascii"),
        }
    return {"path": relative, "existed": False, "bytes": ""}


def apply_canary(workspace: Path, spec: CanarySpec, state_dir: Path) -> dict[str, object]:
    """Patch `workspace` and record the original bytes in `state_dir`.

    The committed branch is unchanged once `restore_canary` runs. A second
    apply without a restore is refused, because the manifest already has a patch.
    """

    root = workspace / "Cargo.toml"
    if not root.is_file():
        raise GateError(f"{root} is not a workspace manifest")
    original = root.read_text(encoding="utf-8")
    if "[patch.crates-io]" in original:
        raise GateError("workspace already has a crates.io patch")
    state = state_dir / "canary-state.json"
    if state.exists():
        raise GateError(f"canary state already exists: {state}")
    records = [_snapshot(root, workspace), _snapshot(workspace / "Cargo.lock", workspace)]
    edited = {root}
    for manifest in manifests(workspace):
        text = manifest.read_text(encoding="utf-8")
        relaxed = relax_kit_pin(text)
        if relaxed != text:
            if manifest not in edited:
                records.append(_snapshot(manifest, workspace))
                edited.add(manifest)
            manifest.write_text(relaxed, encoding="utf-8")
    patched = relax_kit_pin(original)
    if not patched.endswith("\n"):
        patched += "\n"
    root.write_text(patched + "\n" + patch_table(spec), encoding="utf-8")
    config = workspace / ".cargo" / "config.toml"
    records.append(_snapshot(config, workspace))
    config.parent.mkdir(parents=True, exist_ok=True)
    config.write_text(_CONFIG, encoding="utf-8")
    state_dir.mkdir(parents=True, exist_ok=True)
    payload = {"workspace": str(workspace), "files": records, "spec": spec.__dict__}
    state.write_text(json.dumps(payload), encoding="utf-8")
    return payload


def restore_canary(state_dir: Path) -> list[str]:
    """Put back every file `apply_canary` changed and delete the state."""

    state = state_dir / "canary-state.json"
    if not state.is_file():
        raise GateError(f"no canary state in {state_dir}")
    payload = json.loads(state.read_text(encoding="utf-8"))
    workspace = Path(payload["workspace"])
    restored = []
    for record in payload["files"]:
        path = workspace / record["path"]
        if record["existed"]:
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(base64.b64decode(record["bytes"]))
        elif path.exists():
            path.unlink()
        restored.append(record["path"])
    cargo = workspace / ".cargo"
    if cargo.is_dir() and not any(cargo.iterdir()):
        cargo.rmdir()
    state.unlink()
    return restored


def compatibility_summary(
    spec: CanarySpec,
    *,
    check_exit: int,
    smoke_exit: int,
    restored: bool,
) -> dict[str, object]:
    """Machine-readable result. `compatible` is true only when both exits are 0."""

    return {
        "schema": 1,
        "kit_git": KIT_GIT,
        "kit_ref": spec.kit_ref,
        "gpui_fast": spec.fast,
        "fast_git": FAST_GIT,
        "fast_ref": spec.fast_ref,
        "packages": list(KIT_PACKAGES + (FAST_PACKAGES if spec.fast else ())),
        "gpui_pre": (
            "gpui-fast compat shims"
            if spec.fast
            else "crates.io pin declared by the patched gpui-kit manifest"
        ),
        "check_exit": check_exit,
        "smoke_exit": smoke_exit,
        "restored_manifests": restored,
        "compatible": check_exit == 0 and smoke_exit == 0 and restored,
    }
