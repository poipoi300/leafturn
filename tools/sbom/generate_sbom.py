"""Generate deterministic SPDX 2.3 and CycloneDX 1.5 SBOMs from Cargo.lock and cargo metadata."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import subprocess
import sys
import tomllib
import uuid
from collections.abc import Iterable, Mapping, Sequence
from dataclasses import dataclass
from datetime import datetime, timezone
from pathlib import Path
from typing import Any
from urllib.parse import quote

TOOL_NAME = "leafturn-sbom"
TOOL_VERSION = "1.0.0"
DEFAULT_NAMESPACE_BASE = "https://github.com/poipoi300/leafturn/sbom"
CRATES_IO_SOURCE = "registry+https://github.com/rust-lang/crates.io-index"
# Fixed UUIDv5 namespace derived once from DEFAULT_NAMESPACE_BASE so serial numbers are deterministic.
SBOM_UUID_NAMESPACE = uuid.uuid5(uuid.NAMESPACE_URL, DEFAULT_NAMESPACE_BASE)

_DEP_SPEC_RE = re.compile(r"^([^\s]+)(?:\s+([^\s]+))?(?:\s+\((.+)\))?$")
_SPDX_ID_INVALID_RE = re.compile(r"[^A-Za-z0-9.-]+")
_SLASH_LICENSE_RE = re.compile(r"\s*/\s*")


class SBOMError(ValueError):
    """Raised when SBOM inputs are missing, malformed, or inconsistent."""


@dataclass(frozen=True)
class ArtifactDigest:
    """Release artifact identity and SHA-256 digest."""

    name: str
    sha256: str


@dataclass(frozen=True)
class LockedPackage:
    """One resolved package from Cargo.lock enriched with cargo metadata."""

    name: str
    version: str
    source: str | None
    checksum: str | None
    license_expr: str | None
    description: str | None
    is_workspace_member: bool
    dependencies: tuple[tuple[str, str, str], ...]
    is_application: bool = False

    @property
    def key(self) -> tuple[str, str, str]:
        """Return the canonical sort and lookup key for this package."""
        return (self.name, self.version, self.source or "")

    @property
    def purl(self) -> str:
        """Return the Package URL (`pkg:cargo/<name>@<version>`) for this crate."""
        encoded_name = quote(self.name, safe="-._~")
        encoded_version = quote(self.version, safe="-._~+")
        return f"pkg:cargo/{encoded_name}@{encoded_version}"


@dataclass(frozen=True)
class WorkspaceInventory:
    """Canonical sorted inventory of a Cargo workspace and its locked crates."""

    root_name: str
    root_version: str
    root_license: str
    packages: tuple[LockedPackage, ...]


def normalize_spdx_license(raw: str | None) -> str | None:
    """Normalize Cargo license expressions (including legacy `/` syntax) to SPDX 2.3."""
    if raw is None:
        return None
    cleaned = raw.strip()
    if not cleaned:
        return None
    return _SLASH_LICENSE_RE.sub(" OR ", cleaned)


def compute_sha256(path: Path) -> str:
    """Compute the lowercase hex SHA-256 digest of a regular file."""
    if not path.is_file():
        raise SBOMError(f"artifact path is not a readable file: {path}")
    with path.open("rb") as handle:
        return hashlib.file_digest(handle, "sha256").hexdigest()


def resolve_timestamp(
    source_date_epoch: int | str | None = None,
    env: Mapping[str, str] | None = None,
) -> str:
    """Resolve a deterministic UTC ISO-8601 timestamp from SOURCE_DATE_EPOCH (defaults to 0)."""
    raw: int | str | None = source_date_epoch
    if raw is None:
        source_env = os.environ if env is None else env
        raw = source_env.get("SOURCE_DATE_EPOCH")
    if raw is None or (isinstance(raw, str) and not raw.strip()):
        epoch = 0
    elif isinstance(raw, bool):
        raise SBOMError("SOURCE_DATE_EPOCH must be a non-negative integer")
    else:
        try:
            epoch = int(raw)
        except (TypeError, ValueError) as exc:
            raise SBOMError(f"invalid SOURCE_DATE_EPOCH value: {raw!r}") from exc
    if epoch < 0:
        raise SBOMError(f"SOURCE_DATE_EPOCH must be non-negative: {epoch}")
    try:
        dt = datetime.fromtimestamp(epoch, tz=timezone.utc)
    except (OverflowError, OSError, ValueError) as exc:
        raise SBOMError(f"SOURCE_DATE_EPOCH out of range: {epoch}") from exc
    return dt.strftime("%Y-%m-%dT%H:%M:%SZ")


def _read_toml_file(path: Path, label: str) -> dict[str, Any]:
    if not path.is_file():
        raise SBOMError(f"{label} not found: {path}")
    try:
        return tomllib.loads(path.read_text(encoding="utf-8"))
    except (OSError, tomllib.TOMLDecodeError) as exc:
        raise SBOMError(f"failed to parse {label} ({path}): {exc}") from exc


def parse_lockfile(lockfile_path: Path) -> list[dict[str, Any]]:
    """Parse and validate `[[package]]` entries from a Cargo.lock file."""
    data = _read_toml_file(lockfile_path, "Cargo.lock")
    raw_packages = data.get("package")
    if not isinstance(raw_packages, list) or not raw_packages:
        raise SBOMError(f"Cargo.lock contains no [[package]] entries: {lockfile_path}")
    validated: list[dict[str, Any]] = []
    for index, entry in enumerate(raw_packages):
        if not isinstance(entry, dict):
            raise SBOMError(f"Cargo.lock package #{index} is not a table")
        name = entry.get("name")
        version = entry.get("version")
        if not isinstance(name, str) or not name.strip():
            raise SBOMError(f"Cargo.lock package #{index} is missing a valid name")
        if not isinstance(version, str) or not version.strip():
            raise SBOMError(f"Cargo.lock package {name!r} is missing a valid version")
        deps = entry.get("dependencies", [])
        if not isinstance(deps, list) or not all(isinstance(item, str) for item in deps):
            raise SBOMError(f"Cargo.lock package {name} {version} has malformed dependencies")
        validated.append(entry)
    return validated


def _load_cargo_metadata(manifest_path: Path, metadata_path: Path | None) -> dict[str, Any]:
    if metadata_path is not None:
        if not metadata_path.is_file():
            raise SBOMError(f"cargo metadata file not found: {metadata_path}")
        try:
            payload = json.loads(metadata_path.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError) as exc:
            raise SBOMError(f"failed to parse cargo metadata ({metadata_path}): {exc}") from exc
    else:
        if not manifest_path.is_file():
            raise SBOMError(f"Cargo.toml manifest not found: {manifest_path}")
        result = subprocess.run(
            [
                "cargo",
                "metadata",
                "--locked",
                "--format-version",
                "1",
                "--manifest-path",
                str(manifest_path),
            ],
            check=False,
            capture_output=True,
            encoding="utf-8",
        )
        if result.returncode != 0:
            stderr = result.stderr.strip() or f"exit status {result.returncode}"
            raise SBOMError(f"cargo metadata failed: {stderr}")
        try:
            payload = json.loads(result.stdout)
        except json.JSONDecodeError as exc:
            raise SBOMError(f"cargo metadata produced invalid JSON: {exc}") from exc
    if not isinstance(payload, dict) or not isinstance(payload.get("packages"), list):
        raise SBOMError("cargo metadata JSON is missing a valid 'packages' list")
    return payload


def _resolve_lock_dependency(
    spec: str,
    by_exact: Mapping[tuple[str, str, str], tuple[str, str, str]],
    by_name_version: Mapping[tuple[str, str], list[tuple[str, str, str]]],
    by_name: Mapping[str, list[tuple[str, str, str]]],
) -> tuple[str, str, str]:
    match = _DEP_SPEC_RE.fullmatch(spec.strip())
    if match is None:
        raise SBOMError(f"malformed Cargo.lock dependency specifier: {spec!r}")
    dep_name, dep_version, dep_source = match.groups()
    resolved: tuple[str, str, str] | None
    if dep_version is not None and dep_source is not None:
        resolved = by_exact.get((dep_name, dep_version, dep_source))
    elif dep_version is not None:
        matches = by_name_version.get((dep_name, dep_version), [])
        resolved = matches[0] if matches else None
    else:
        matches = by_name.get(dep_name, [])
        resolved = matches[0] if matches else None
    if resolved is None:
        raise SBOMError(f"unresolved Cargo.lock dependency specifier: {spec!r}")
    return resolved


def _read_workspace_defaults(manifest_path: Path | None) -> tuple[str, str]:
    default_version = "0.1.0"
    default_license = "MIT OR Apache-2.0"
    if manifest_path is None or not manifest_path.is_file():
        return default_version, default_license
    manifest = _read_toml_file(manifest_path, "Cargo.toml")
    ws_pkg = manifest.get("workspace", {}).get("package", {})
    pkg = manifest.get("package", {})
    version = ws_pkg.get("version") or pkg.get("version") or default_version
    license_expr = normalize_spdx_license(ws_pkg.get("license") or pkg.get("license")) or default_license
    return str(version), license_expr


def load_inventory(
    lockfile_path: Path,
    *,
    manifest_path: Path | None = None,
    metadata_path: Path | None = None,
    root_name: str = "leafturn",
    root_version: str | None = None,
) -> WorkspaceInventory:
    """Load and reconcile Cargo.lock entries with cargo metadata into a sorted inventory."""
    lock_entries = parse_lockfile(lockfile_path)
    resolved_manifest = manifest_path if manifest_path is not None else lockfile_path.with_name("Cargo.toml")
    metadata = _load_cargo_metadata(resolved_manifest, metadata_path)

    ws_version, ws_license = _read_workspace_defaults(resolved_manifest)
    raw_ws_members = metadata.get("workspace_members")
    has_workspace_members = isinstance(raw_ws_members, list)
    workspace_member_ids = set(raw_ws_members) if has_workspace_members else set()

    meta_by_exact: dict[tuple[str, str, str], dict[str, Any]] = {}
    meta_by_name_version: dict[tuple[str, str], dict[str, Any]] = {}
    for pkg in metadata["packages"]:
        if not isinstance(pkg, dict) or not isinstance(pkg.get("name"), str) or not isinstance(pkg.get("version"), str):
            raise SBOMError("cargo metadata contains a malformed package entry")
        source = pkg.get("source") or ""
        meta_by_exact[(pkg["name"], pkg["version"], source)] = pkg
        meta_by_name_version.setdefault((pkg["name"], pkg["version"]), pkg)

    keys = sorted(
        {(entry["name"], entry["version"], entry.get("source") or "") for entry in lock_entries}
    )
    by_exact = {key: key for key in keys}
    by_name_version: dict[tuple[str, str], list[tuple[str, str, str]]] = {}
    by_name: dict[str, list[tuple[str, str, str]]] = {}
    for key in keys:
        by_name_version.setdefault((key[0], key[1]), []).append(key)
        by_name.setdefault(key[0], []).append(key)

    packages: list[LockedPackage] = []
    for entry in sorted(lock_entries, key=lambda item: (item["name"], item["version"], item.get("source") or "")):
        name = entry["name"]
        version = entry["version"]
        source = entry.get("source")
        exact_key = (name, version, source or "")
        meta = meta_by_exact.get(exact_key) or meta_by_name_version.get((name, version))
        resolved_deps = sorted(
            {
                _resolve_lock_dependency(spec, by_exact, by_name_version, by_name)
                for spec in entry.get("dependencies", [])
            }
        )
        license_expr = normalize_spdx_license(meta.get("license")) if meta else None
        description = meta.get("description") if meta and isinstance(meta.get("description"), str) else None
        if meta is not None and has_workspace_members:
            is_member = meta.get("id") in workspace_member_ids
        else:
            is_member = source is None
        targets = meta.get("targets") if meta is not None else None
        if isinstance(targets, list):
            has_bin = any("bin" in t.get("kind", []) for t in targets if isinstance(t, dict))
            is_app = is_member and has_bin
        else:
            is_app = is_member and name == "lt-app"
        packages.append(
            LockedPackage(
                name=name,
                version=version,
                source=source,
                checksum=entry.get("checksum"),
                license_expr=license_expr,
                description=description.strip() if description and description.strip() else None,
                is_workspace_member=is_member,
                dependencies=tuple(resolved_deps),
                is_application=is_app,
            )
        )

    return WorkspaceInventory(
        root_name=root_name,
        root_version=root_version or ws_version,
        root_license=ws_license,
        packages=tuple(packages),
    )


def _canonical_fingerprint(
    inventory: WorkspaceInventory,
    timestamp: str,
    artifact: ArtifactDigest | None,
) -> str:
    hasher = hashlib.sha256()
    hasher.update(
        f"{inventory.root_name}@{inventory.root_version}|{inventory.root_license or ''}|{timestamp}\n".encode(
            "utf-8"
        )
    )
    if artifact is not None:
        hasher.update(f"artifact:{artifact.name}:{artifact.sha256}\n".encode("utf-8"))
    for pkg in inventory.packages:
        deps_repr = ",".join(f"{dep[0]}@{dep[1]}({dep[2]})" for dep in pkg.dependencies)
        hasher.update(
            (
                f"{pkg.name}|{pkg.version}|{pkg.source or ''}|{pkg.checksum or ''}|"
                f"{pkg.license_expr or ''}|{pkg.description or ''}|"
                f"{int(pkg.is_workspace_member)}|{int(pkg.is_application)}|{deps_repr}\n"
            ).encode("utf-8")
        )
    return hasher.hexdigest()


def _assign_spdx_ids(packages: Iterable[LockedPackage]) -> dict[tuple[str, str, str], str]:
    raw_ids: dict[tuple[str, str, str], str] = {}
    counts: dict[str, int] = {}
    for pkg in packages:
        base = f"SPDXRef-Package-{_SPDX_ID_INVALID_RE.sub('-', pkg.name)}-{_SPDX_ID_INVALID_RE.sub('-', pkg.version)}"
        raw_ids[pkg.key] = base
        counts[base] = counts.get(base, 0) + 1
    assigned: dict[tuple[str, str, str], str] = {}
    for key, base in raw_ids.items():
        if counts[base] == 1:
            assigned[key] = base
        else:
            suffix = hashlib.sha256("|".join(key).encode("utf-8")).hexdigest()[:8]
            assigned[key] = f"{base}-{suffix}"
    return assigned


def _assign_cdx_refs(packages: Iterable[LockedPackage]) -> dict[tuple[str, str, str], str]:
    counts: dict[str, int] = {}
    pkg_list = list(packages)
    for pkg in pkg_list:
        counts[pkg.purl] = counts.get(pkg.purl, 0) + 1
    assigned: dict[tuple[str, str, str], str] = {}
    for pkg in pkg_list:
        if counts[pkg.purl] == 1:
            assigned[pkg.key] = pkg.purl
        else:
            suffix = hashlib.sha256("|".join(pkg.key).encode("utf-8")).hexdigest()[:8]
            assigned[pkg.key] = f"{pkg.purl}#{suffix}"
    return assigned


def build_spdx(
    inventory: WorkspaceInventory,
    *,
    timestamp: str,
    artifact: ArtifactDigest | None = None,
    namespace_base: str = DEFAULT_NAMESPACE_BASE,
) -> dict[str, Any]:
    """Build a deterministic SPDX 2.3 JSON document dictionary."""
    fingerprint = _canonical_fingerprint(inventory, timestamp, artifact)
    spdx_ids = _assign_spdx_ids(inventory.packages)

    root_name = artifact.name if artifact is not None else inventory.root_name
    root_package: dict[str, Any] = {
        "SPDXID": "SPDXRef-Root",
        "name": root_name,
        "versionInfo": inventory.root_version,
        "downloadLocation": "NOASSERTION",
        "filesAnalyzed": False,
        "licenseConcluded": inventory.root_license,
        "licenseDeclared": inventory.root_license,
        "supplier": "Organization: Leafturn",
    }
    if artifact is not None:
        root_package["checksums"] = [{"algorithm": "SHA256", "checksumValue": artifact.sha256}]

    packages: list[dict[str, Any]] = [root_package]
    relationships: list[dict[str, str]] = [
        {
            "spdxElementId": "SPDXRef-DOCUMENT",
            "relationshipType": "DESCRIBES",
            "relatedSpdxElement": "SPDXRef-Root",
        }
    ]

    workspace_members = [pkg for pkg in inventory.packages if pkg.is_workspace_member]
    root_children = workspace_members if workspace_members else list(inventory.packages)
    for pkg in root_children:
        relationships.append(
            {
                "spdxElementId": "SPDXRef-Root",
                "relationshipType": "CONTAINS",
                "relatedSpdxElement": spdx_ids[pkg.key],
            }
        )

    for pkg in inventory.packages:
        spdx_id = spdx_ids[pkg.key]
        download_location = (
            f"https://crates.io/api/v1/crates/{pkg.name}/{pkg.version}/download"
            if pkg.source == CRATES_IO_SOURCE
            else "NOASSERTION"
        )
        license_value = pkg.license_expr or "NOASSERTION"
        pkg_entry: dict[str, Any] = {
            "SPDXID": spdx_id,
            "name": pkg.name,
            "versionInfo": pkg.version,
            "downloadLocation": download_location,
            "filesAnalyzed": False,
            "licenseConcluded": license_value,
            "licenseDeclared": license_value,
            "externalRefs": [
                {
                    "referenceCategory": "PACKAGE-MANAGER",
                    "referenceType": "purl",
                    "referenceLocator": pkg.purl,
                }
            ],
        }
        if pkg.checksum:
            pkg_entry["checksums"] = [{"algorithm": "SHA256", "checksumValue": pkg.checksum}]
        packages.append(pkg_entry)

        for dep_key in pkg.dependencies:
            relationships.append(
                {
                    "spdxElementId": spdx_id,
                    "relationshipType": "DEPENDS_ON",
                    "relatedSpdxElement": spdx_ids[dep_key],
                }
            )

    relationships.sort(
        key=lambda rel: (rel["spdxElementId"], rel["relationshipType"], rel["relatedSpdxElement"])
    )

    return {
        "spdxVersion": "SPDX-2.3",
        "dataLicense": "CC0-1.0",
        "SPDXID": "SPDXRef-DOCUMENT",
        "name": f"{root_name}-{inventory.root_version}",
        "documentNamespace": f"{namespace_base.rstrip('/')}/{quote(root_name, safe='-._~')}-{inventory.root_version}-{fingerprint[:16]}",
        "creationInfo": {
            "created": timestamp,
            "creators": [
                f"Tool: {TOOL_NAME}-{TOOL_VERSION}",
                "Organization: Leafturn",
            ],
            "licenseListVersion": "3.25",
        },
        "documentDescribes": ["SPDXRef-Root"],
        "packages": packages,
        "relationships": relationships,
    }


def build_cyclonedx(
    inventory: WorkspaceInventory,
    *,
    timestamp: str,
    artifact: ArtifactDigest | None = None,
) -> dict[str, Any]:
    """Build a deterministic CycloneDX 1.5 JSON document dictionary."""
    fingerprint = _canonical_fingerprint(inventory, timestamp, artifact)
    serial = f"urn:uuid:{uuid.uuid5(SBOM_UUID_NAMESPACE, fingerprint)}"
    refs = _assign_cdx_refs(inventory.packages)

    root_name = artifact.name if artifact is not None else inventory.root_name
    root_component: dict[str, Any] = {
        "type": "application",
        "bom-ref": "leafturn-root",
        "name": root_name,
        "version": inventory.root_version,
        "licenses": [{"expression": inventory.root_license}],
    }
    if artifact is not None:
        root_component["hashes"] = [{"alg": "SHA-256", "content": artifact.sha256}]

    components: list[dict[str, Any]] = []
    dependencies: list[dict[str, Any]] = []

    workspace_members = [pkg for pkg in inventory.packages if pkg.is_workspace_member]
    root_children = workspace_members if workspace_members else list(inventory.packages)
    dependencies.append(
        {
            "ref": "leafturn-root",
            "dependsOn": sorted(refs[pkg.key] for pkg in root_children),
        }
    )

    for pkg in inventory.packages:
        bom_ref = refs[pkg.key]
        component: dict[str, Any] = {
            "type": "application" if pkg.is_application else "library",
            "bom-ref": bom_ref,
            "name": pkg.name,
            "version": pkg.version,
            "purl": pkg.purl,
            "scope": "required",
        }
        if pkg.description:
            component["description"] = pkg.description
        if pkg.checksum:
            component["hashes"] = [{"alg": "SHA-256", "content": pkg.checksum}]
        if pkg.license_expr:
            component["licenses"] = [{"expression": pkg.license_expr}]
        components.append(component)

        dependencies.append(
            {
                "ref": bom_ref,
                "dependsOn": sorted(refs[dep_key] for dep_key in pkg.dependencies),
            }
        )

    return {
        "$schema": "http://cyclonedx.org/schema/bom-1.5.schema.json",
        "bomFormat": "CycloneDX",
        "specVersion": "1.5",
        "serialNumber": serial,
        "version": 1,
        "metadata": {
            "timestamp": timestamp,
            "tools": {
                "components": [
                    {
                        "type": "application",
                        "name": TOOL_NAME,
                        "version": TOOL_VERSION,
                    }
                ]
            },
            "component": root_component,
        },
        "components": components,
        "dependencies": dependencies,
    }


def generate_sboms(
    lockfile_path: Path,
    *,
    manifest_path: Path | None = None,
    metadata_path: Path | None = None,
    artifact_path: Path | None = None,
    artifact_name: str | None = None,
    artifact_version: str | None = None,
    source_date_epoch: int | str | None = None,
    namespace_base: str = DEFAULT_NAMESPACE_BASE,
    env: Mapping[str, str] | None = None,
) -> tuple[dict[str, Any], dict[str, Any]]:
    """Generate both SPDX 2.3 and CycloneDX 1.5 SBOM documents for a workspace or artifact."""
    timestamp = resolve_timestamp(source_date_epoch, env=env)
    artifact: ArtifactDigest | None = None
    if artifact_path is not None:
        digest = compute_sha256(artifact_path)
        artifact = ArtifactDigest(name=artifact_name or artifact_path.name, sha256=digest)

    inventory = load_inventory(
        lockfile_path,
        manifest_path=manifest_path,
        metadata_path=metadata_path,
        root_name=artifact_name or (artifact.name if artifact is not None else "leafturn"),
        root_version=artifact_version,
    )
    spdx = build_spdx(inventory, timestamp=timestamp, artifact=artifact, namespace_base=namespace_base)
    cdx = build_cyclonedx(inventory, timestamp=timestamp, artifact=artifact)
    return spdx, cdx


def _write_json(path: Path, document: Mapping[str, Any]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(document, indent=2) + "\n", encoding="utf-8")


def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="Generate deterministic SPDX 2.3 and CycloneDX 1.5 JSON SBOMs."
    )
    parser.add_argument("--lockfile", type=Path, default=Path("Cargo.lock"))
    parser.add_argument("--manifest", type=Path, default=None)
    parser.add_argument("--metadata", type=Path, default=None)
    parser.add_argument("--artifact", type=Path, default=None)
    parser.add_argument("--artifact-name", default=None)
    parser.add_argument("--artifact-version", default=None)
    parser.add_argument("--source-date-epoch", default=None)
    parser.add_argument("--namespace-base", default=DEFAULT_NAMESPACE_BASE)
    parser.add_argument("--out-dir", type=Path, default=None)
    parser.add_argument("--spdx-out", type=Path, default=None)
    parser.add_argument("--cdx-out", type=Path, default=None)
    return parser


def main(argv: Sequence[str] | None = None) -> int:
    """CLI entry point for generating SPDX 2.3 and CycloneDX 1.5 SBOMs."""
    args = _build_parser().parse_args(argv)
    try:
        if args.out_dir is None and args.spdx_out is None and args.cdx_out is None:
            raise SBOMError("specify --out-dir or at least one of --spdx-out / --cdx-out")
        spdx, cdx = generate_sboms(
            args.lockfile,
            manifest_path=args.manifest,
            metadata_path=args.metadata,
            artifact_path=args.artifact,
            artifact_name=args.artifact_name,
            artifact_version=args.artifact_version,
            source_date_epoch=args.source_date_epoch,
            namespace_base=args.namespace_base,
        )
        stem = args.artifact_name or (args.artifact.name if args.artifact is not None else spdx["name"])
        spdx_out = args.spdx_out or (args.out_dir / f"{stem}.spdx.json" if args.out_dir else None)
        cdx_out = args.cdx_out or (args.out_dir / f"{stem}.cdx.json" if args.out_dir else None)
        if spdx_out is not None:
            _write_json(spdx_out, spdx)
        if cdx_out is not None:
            _write_json(cdx_out, cdx)
    except SBOMError as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
