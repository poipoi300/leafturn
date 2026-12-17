"""Audit Leafturn and the SDK starter with the exact cargo-deny version CI pins."""

from __future__ import annotations

import re
import subprocess
import sys
from pathlib import Path
from typing import Sequence

import yaml

ROOT = Path(__file__).resolve().parents[1]
CI_WORKFLOW = Path(".github/workflows/ci.yml")
WORKSPACE_MANIFEST = "Cargo.toml"
AUDIT_MANIFESTS = (WORKSPACE_MANIFEST, "sdk/starter-wasm-plugin/Cargo.toml")
VERSION_RE = re.compile(r"^cargo-deny (\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.-]+)?)$")
PIN_RE = re.compile(r"^\d+\.\d+\.\d+$")


def pinned_cargo_deny_version(root: Path = ROOT) -> str:
    """Return the exact `cargo-deny` version pinned in CI's `cargo-tools` input."""
    workflow_path = root / CI_WORKFLOW
    workflow = yaml.load(workflow_path.read_text(encoding="utf-8"), Loader=yaml.BaseLoader)
    tools_raw = workflow["jobs"]["gates"]["with"]["cargo-tools"]
    pins: list[str] = []
    for entry in tools_raw.split(","):
        spec = entry.strip()
        if not spec:
            continue
        name, sep, version = spec.partition("@")
        if name.strip() == "cargo-deny":
            if not sep or not PIN_RE.fullmatch(version.strip()):
                raise ValueError(
                    f"{CI_WORKFLOW} must pin an exact cargo-deny@X.Y.Z version, got {spec!r}"
                )
            pins.append(version.strip())
    if len(pins) != 1:
        raise ValueError(
            f"{CI_WORKFLOW} must pin cargo-deny exactly once in cargo-tools, found {len(pins)}"
        )
    return pins[0]


def parse_cargo_deny_version(output: str) -> str | None:
    """Extract the version string from `cargo deny --version` stdout."""
    match = VERSION_RE.fullmatch(output.strip())
    return match.group(1) if match else None


def install_hint(version: str) -> str:
    return f"cargo install --locked cargo-deny --version {version}"


def without_graph_output(check_args: Sequence[str]) -> list[str]:
    """Keep the caller's replaceable graph output directory exclusive to the root audit."""
    args = iter(check_args)
    forwarded = []
    for arg in args:
        if arg.startswith("-sg"):
            # cargo-deny accepts -s (show stats) bundled with -g.
            forwarded.append("-s")
            arg = "-" + arg[2:]
        if arg in ("-g", "--graph"):
            next(args, None)
        elif not arg.startswith(("-g", "--graph=")):
            forwarded.append(arg)
    return forwarded


def run_gate(extra_args: Sequence[str] = (), root: Path = ROOT) -> int:
    expected = pinned_cargo_deny_version(root)
    try:
        probe = subprocess.run(
            ["cargo", "deny", "--version"],
            cwd=root,
            capture_output=True,
            text=True,
            check=False,
        )
    except FileNotFoundError:
        print(
            f"cargo-deny gate: `cargo` not found on PATH; expected cargo-deny {expected} "
            f"(install with `{install_hint(expected)}`).",
            file=sys.stderr,
        )
        return 1

    if probe.returncode != 0:
        detail = (probe.stderr or probe.stdout).strip()
        suffix = f" ({detail})" if detail else ""
        print(
            f"cargo-deny gate: `cargo deny --version` failed{suffix}; "
            f"expected cargo-deny {expected} (install with `{install_hint(expected)}`).",
            file=sys.stderr,
        )
        return 1

    actual = parse_cargo_deny_version(probe.stdout)
    if actual is None:
        print(
            f"cargo-deny gate: unrecognized `cargo deny --version` output {probe.stdout.strip()!r}; "
            f"expected cargo-deny {expected}.",
            file=sys.stderr,
        )
        return 1

    if actual != expected:
        print(
            f"cargo-deny gate: found cargo-deny {actual}, expected {expected} "
            f"(pinned in {CI_WORKFLOW}). Install the pinned version with: "
            f"{install_hint(expected)}",
            file=sys.stderr,
        )
        return 1

    status = 0
    for manifest in AUDIT_MANIFESTS:
        print(f"cargo-deny gate: checking {manifest}", file=sys.stderr, flush=True)
        check_args = extra_args if manifest == WORKSPACE_MANIFEST else without_graph_output(extra_args)
        check = subprocess.run(
            ["cargo", "deny", "--locked", "--manifest-path", manifest,
             "--config", "deny.toml", "check", *check_args],
            cwd=root,
            check=False,
        )
        status = status or check.returncode
    return status


def main(argv: Sequence[str] | None = None) -> int:
    return run_gate(sys.argv[1:] if argv is None else argv)


if __name__ == "__main__":
    raise SystemExit(main())
