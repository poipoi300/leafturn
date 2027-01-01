"""Patch GPUI Kit without keeping the edit.

Cargo only honours `[patch]` in a workspace manifest. The helper relaxes any
exact `gpui-kit` pin (a git `main` version would not satisfy `=0.10.0`),
enables Kit's `gpui-fast` feature on that leg, appends a patch for `gpui-kit`
only, and writes `.cargo/config.toml` so the fetch uses the git CLI. The
original bytes are recorded before any workspace file changes.
`canary-restore` puts them back, including `Cargo.lock`.

`longbridge/gpui-fast` publishes `gpui`, `gpui_platform`, and `gpui_web`, not
packages named `gpui-fast*`. The fast leg therefore does not patch those
names. Kit `main` resolves the crates its `gpui-fast` feature declares.
"""

import base64
import json
import re
import subprocess
from dataclasses import dataclass
from pathlib import Path

from tools.release_gates import GateError

KIT_GIT = "https://github.com/longbridge/gpui-kit"
FAST_GIT = "https://github.com/longbridge/gpui-fast"
KIT_PACKAGES = ("gpui-kit",)
# Names Kit's `gpui-fast` feature depends on. They are crates.io packages
# declared by gpui-kit, not packages in the gpui-fast git repository.
FAST_PACKAGES = ("gpui-fast", "gpui-fast-platform", "gpui-fast-web")
_REF = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._/-]{0,127}$")
_EXACT = r"=\d+\.\d+\.\d+[0-9A-Za-z.+-]*"
_KIT_TABLE = re.compile(rf'(gpui-kit\s*=\s*\{{\s*version\s*=\s*")({_EXACT})(")')
_KIT_STRING = re.compile(rf'(gpui-kit\s*=\s*")({_EXACT})(")')
_FEATURES = re.compile(r"(gpui-kit\s*=\s*\{[^}\n]*features\s*=\s*\[)([^\]]*)(\])")
_TABLE = re.compile(r"gpui-kit\s*=\s*\{([^}\n]*)\}")
_LOOSE_STRING = re.compile(r'gpui-kit\s*=\s*"([^"]+)"')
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


def _loosen(match: re.Match[str]) -> str:
    exact = match.group(2)
    return f"{match.group(1)}>={exact[1:]}{match.group(3)}"


def _enable_fast_feature(text: str) -> str:
    """Turn on Kit's `gpui-fast` feature without dropping features already listed."""

    def add_feature(match: re.Match[str]) -> str:
        inner = match.group(2)
        if re.search(r'"gpui-fast"', inner):
            return match.group(0)
        piece = inner.rstrip()
        extra = '"gpui-fast"' if not piece.strip() else f'{piece}, "gpui-fast"'
        return f"{match.group(1)}{extra}{match.group(3)}"

    text = _FEATURES.sub(add_feature, text)

    def add_table(match: re.Match[str]) -> str:
        body = match.group(1)
        if re.search(r"features\s*=", body):
            return match.group(0)
        body = body.rstrip().rstrip(",")
        return 'gpui-kit = {' + body + ', features = ["gpui-fast"] }'

    text = _TABLE.sub(add_table, text)
    return _LOOSE_STRING.sub(
        r'gpui-kit = { version = "\1", features = ["gpui-fast"] }',
        text,
    )


def relax_kit_pin(text: str, *, fast: bool = False) -> str:
    """Turn an exact gpui-kit pin into a lower bound, and enable Fast when asked.

    Caret `0.10` still excludes the next breaking version, and `main` is ahead
    of whatever exact pin the branch committed. `fast` adds the feature that
    makes Cargo require the `gpui-fast*` crates.
    """

    text = _KIT_TABLE.sub(_loosen, text)
    text = _KIT_STRING.sub(_loosen, text)
    if fast:
        text = _enable_fast_feature(text)
    return text


def patch_table(spec: CanarySpec) -> str:
    """The `[patch.crates-io]` table for this canary leg.

    Only `gpui-kit` is patched. The fast leg enables Kit's `gpui-fast` feature
    and lets that manifest resolve `gpui-fast`, `gpui-fast-platform`, and
    `gpui-fast-web`. Patching those names from `FAST_GIT` fails `cargo
    metadata`, because that repository does not publish them.
    """

    lines = ["[patch.crates-io]"]
    for name in KIT_PACKAGES:
        lines.append(f'{name} = {{ git = "{KIT_GIT}", branch = "{spec.kit_ref}" }}')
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
    """Record original bytes, then patch `workspace`.

    `canary-state.json` is written before any workspace file changes. A failed
    write rolls the workspace back from that state. A second apply without a
    restore is refused.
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
    patched = relax_kit_pin(original, fast=spec.fast)
    if not patched.endswith("\n"):
        patched += "\n"
    edits = [(root, patched + "\n" + patch_table(spec))]
    for manifest in manifests(workspace):
        if manifest == root:
            continue
        text = manifest.read_text(encoding="utf-8")
        relaxed = relax_kit_pin(text, fast=spec.fast)
        if relaxed != text:
            records.append(_snapshot(manifest, workspace))
            edits.append((manifest, relaxed))
    config = workspace / ".cargo" / "config.toml"
    records.append(_snapshot(config, workspace))
    edits.append((config, _CONFIG))
    payload = {"workspace": str(workspace), "files": records, "spec": spec.__dict__}
    state_dir.mkdir(parents=True, exist_ok=True)
    state.write_text(json.dumps(payload), encoding="utf-8")
    try:
        for path, text in edits:
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text, encoding="utf-8")
    except OSError as error:
        restore_canary(state_dir)
        raise GateError(f"canary apply rolled back: {error}") from error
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


def canary_matrix(event_name: str, include_fast: str) -> dict[str, list[dict[str, str]]]:
    """Jobs for this GitHub event.

    A schedule always runs both legs. A dispatch runs `gpui-fast` only when
    its input is the string `true`. The result is one JSON object so a
    prepare job can pass it through `fromJSON` without a job-level `matrix`
    context, which `actionlint` rejects.
    """

    include = [{"id": "kit-main", "fast": "false"}]
    if event_name != "workflow_dispatch" or include_fast == "true":
        include.append({"id": "gpui-fast", "fast": "true"})
    return {"include": include}


def expected_sources(spec: CanarySpec) -> dict[str, str]:
    """Git URL the patched `gpui-kit` package must have resolved from.

    Fast crates are not patched. `verify_resolution` only requires their names
    when `spec.fast` is set.
    """

    del spec
    return {"gpui-kit": KIT_GIT}


def verify_resolution(packages: list[dict[str, object]], spec: CanarySpec) -> dict[str, str]:
    """Fail when Kit was not resolved from its git source.

    Cargo warns and continues when a patch matches nothing. A green `cargo
    check` can then be the crates.io pin. This refuses that result. On the
    fast leg the three `gpui-fast*` names must also appear in the graph.
    A crates.io source for those names is success.
    """

    chosen: dict[str, str] = {}
    for package in packages:
        name = str(package.get("name", ""))
        source = package.get("source")
        if not isinstance(source, str) or not source:
            continue
        previous = chosen.get(name, "")
        if name not in chosen or "git+" in source and "git+" not in previous:
            chosen[name] = source
    required = expected_sources(spec)
    missing = [name for name, git in required.items() if git not in chosen.get(name, "")]
    if spec.fast:
        missing.extend(name for name in FAST_PACKAGES if name not in chosen)
    if missing:
        raise GateError("canary patch was not selected: " + ", ".join(missing))
    resolved = {name: chosen[name] for name in required}
    if spec.fast:
        for name in FAST_PACKAGES:
            resolved[name] = chosen[name]
    return resolved


def packages_from_metadata(payload: dict[str, object]) -> list[dict[str, object]]:
    """Packages from `cargo metadata --format-version 1`."""

    packages = payload.get("packages")
    if not isinstance(packages, list):
        raise GateError("cargo metadata has no packages")
    return packages


def packages_from_lock(text: str) -> list[dict[str, object]]:
    """Packages from a `Cargo.lock` `[[package]]` table."""

    packages: list[dict[str, object]] = []
    name: str | None = None
    source = ""

    def flush() -> None:
        nonlocal name, source
        if name is not None:
            packages.append({"name": name, "source": source})
        name = None
        source = ""

    for line in text.splitlines():
        if line.startswith("[[package]]"):
            flush()
            continue
        if line.startswith("name = "):
            name = line.split("=", 1)[1].strip().strip('"')
        elif line.startswith("source = "):
            source = line.split("=", 1)[1].strip().strip('"')
    flush()
    return packages


def resolution_from_metadata_file(path: Path, spec: CanarySpec) -> dict[str, str]:
    """Verify a metadata JSON file on disk."""

    payload = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(payload, dict):
        raise GateError(f"{path} must be a cargo metadata object")
    return verify_resolution(packages_from_metadata(payload), spec)


def cargo_metadata(workspace: Path, runner: subprocess.CompletedProcess[str] | None = None) -> dict[str, object]:
    """Run `cargo metadata --format-version 1` in `workspace`."""

    if runner is None:
        runner = subprocess.run(
            ["cargo", "metadata", "--format-version", "1"],
            cwd=workspace,
            capture_output=True,
            encoding="utf-8",
            check=False,
        )
    if runner.returncode != 0:
        raise GateError(runner.stderr.strip() or "cargo metadata failed")
    payload = json.loads(runner.stdout)
    if not isinstance(payload, dict):
        raise GateError("cargo metadata did not print an object")
    return payload


def compatibility_summary(
    spec: CanarySpec,
    *,
    check_exit: int,
    smoke_exit: int,
    restored: bool,
    resolved: bool,
) -> dict[str, object]:
    """Machine-readable result.

    `compatible` is true only when the check, the smoke, the restore, and the
    post-resolution source check all succeeded. An ignored patch stays false.
    """

    return {
        "schema": 1,
        "kit_git": KIT_GIT,
        "kit_ref": spec.kit_ref,
        "gpui_fast": spec.fast,
        "fast_git": FAST_GIT,
        "fast_ref": spec.fast_ref,
        "packages": list(KIT_PACKAGES + (FAST_PACKAGES if spec.fast else ())),
        "gpui_pre": (
            "gpui-kit gpui-fast feature; those crates resolve from the kit manifest"
            if spec.fast
            else "crates.io pin declared by the patched gpui-kit manifest"
        ),
        "check_exit": check_exit,
        "smoke_exit": smoke_exit,
        "restored_manifests": restored,
        "resolved": resolved,
        "compatible": check_exit == 0 and smoke_exit == 0 and restored and resolved,
    }
