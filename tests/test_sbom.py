"""Unit and integration tests for deterministic SPDX 2.3 and CycloneDX 1.5 SBOM generation."""

from __future__ import annotations

import hashlib
import json
import re
import subprocess
import sys
import tomllib
from pathlib import Path

import pytest

from tools.sbom import (
    SBOMError,
    compute_sha256,
    generate_sboms,
    normalize_spdx_license,
    parse_lockfile,
    resolve_timestamp,
)
from tools.sbom.generate_sbom import CRATES_IO_SOURCE, main

ROOT = Path(__file__).resolve().parents[1]

SAMPLE_MANIFEST = """
[workspace]
members = ["crates/lt-app"]

[workspace.package]
version = "0.2.0"
license = "MIT OR Apache-2.0"
"""

SAMPLE_LOCK = f"""
version = 4

[[package]]
name = "alpha_lib"
version = "1.0.0"
source = "{CRATES_IO_SOURCE}"
checksum = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
dependencies = [
 "dup_crate 1.0.0",
 "dup_crate 2.0.0 ({CRATES_IO_SOURCE})",
 "shared_dep",
]

[[package]]
name = "alpha-lib"
version = "1.0.0"
source = "{CRATES_IO_SOURCE}"
checksum = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"

[[package]]
name = "dup_crate"
version = "1.0.0"
source = "{CRATES_IO_SOURCE}"
checksum = "1111111111111111111111111111111111111111111111111111111111111111"

[[package]]
name = "dup_crate"
version = "2.0.0"
source = "{CRATES_IO_SOURCE}"
checksum = "2222222222222222222222222222222222222222222222222222222222222222"

[[package]]
name = "dup_crate"
version = "2.0.0"
source = "registry+https://alt.example/index"
checksum = "3333333333333333333333333333333333333333333333333333333333333333"

[[package]]
name = "lt-app"
version = "0.2.0"
dependencies = [
 "alpha_lib",
 "alpha-lib",
]

[[package]]
name = "shared_dep"
version = "0.5.0"
source = "{CRATES_IO_SOURCE}"
checksum = "5555555555555555555555555555555555555555555555555555555555555555"
"""

SAMPLE_METADATA = {
    "workspace_members": ["path+file:///workspace/crates/lt-app#0.2.0"],
    "packages": [
        {
            "id": "path+file:///workspace/crates/lt-app#0.2.0",
            "name": "lt-app",
            "version": "0.2.0",
            "source": None,
            "license": "MIT OR Apache-2.0",
            "description": "Leafturn desktop reader",
        },
        {
            "id": f"{CRATES_IO_SOURCE}#alpha_lib@1.0.0",
            "name": "alpha_lib",
            "version": "1.0.0",
            "source": CRATES_IO_SOURCE,
            "license": "MIT/Apache-2.0",
            "description": "Legacy slash license crate",
        },
        {
            "id": f"{CRATES_IO_SOURCE}#alpha-lib@1.0.0",
            "name": "alpha-lib",
            "version": "1.0.0",
            "source": CRATES_IO_SOURCE,
            "license": "Apache-2.0 / MIT",
            "description": "",
        },
        {
            "id": f"{CRATES_IO_SOURCE}#dup_crate@1.0.0",
            "name": "dup_crate",
            "version": "1.0.0",
            "source": CRATES_IO_SOURCE,
            "license": "BSD-3-Clause",
        },
        {
            "id": f"{CRATES_IO_SOURCE}#dup_crate@2.0.0",
            "name": "dup_crate",
            "version": "2.0.0",
            "source": CRATES_IO_SOURCE,
            "license": "Apache-2.0 WITH LLVM-exception",
        },
        {
            "id": "registry+https://alt.example/index#dup_crate@2.0.0",
            "name": "dup_crate",
            "version": "2.0.0",
            "source": "registry+https://alt.example/index",
            "license": None,
        },
        {
            "id": f"{CRATES_IO_SOURCE}#shared_dep@0.5.0",
            "name": "shared_dep",
            "version": "0.5.0",
            "source": CRATES_IO_SOURCE,
            "license": "ISC",
        },
    ],
}


def _write_sample_workspace(tmp_path: Path) -> tuple[Path, Path, Path, Path]:
    manifest = tmp_path / "Cargo.toml"
    lockfile = tmp_path / "Cargo.lock"
    metadata = tmp_path / "metadata.json"
    artifact = tmp_path / "leafturn-0.2.0-linux.tar.gz"
    manifest.write_text(SAMPLE_MANIFEST, encoding="utf-8")
    lockfile.write_text(SAMPLE_LOCK, encoding="utf-8")
    metadata.write_text(json.dumps(SAMPLE_METADATA), encoding="utf-8")
    artifact.write_bytes(b"synthetic release archive bytes")
    return manifest, lockfile, metadata, artifact


def test_normalize_spdx_license_handles_legacy_slashes_and_empty():
    assert normalize_spdx_license("MIT/Apache-2.0") == "MIT OR Apache-2.0"
    assert normalize_spdx_license("  Apache-2.0 / MIT ") == "Apache-2.0 OR MIT"
    assert normalize_spdx_license("Apache-2.0 WITH LLVM-exception") == "Apache-2.0 WITH LLVM-exception"
    assert normalize_spdx_license("   ") is None
    assert normalize_spdx_license(None) is None


def test_resolve_timestamp_uses_explicit_env_or_epoch_zero_and_rejects_invalid():
    assert resolve_timestamp(1700000000) == "2023-11-14T22:13:20Z"
    assert resolve_timestamp(env={"SOURCE_DATE_EPOCH": "1735689600"}) == "2025-01-01T00:00:00Z"
    assert resolve_timestamp(env={}) == "1970-01-01T00:00:00Z"
    for bad in (-1, "not-an-int", True, 999999999999999, 10**18):
        with pytest.raises(SBOMError):
            resolve_timestamp(bad)


def test_cli_rejects_out_of_range_epoch_cleanly(tmp_path, capsys):
    manifest, lockfile, metadata, _ = _write_sample_workspace(tmp_path)
    rc = main(
        [
            "--lockfile", str(lockfile),
            "--manifest", str(manifest),
            "--metadata", str(metadata),
            "--source-date-epoch", str(10**18),
            "--out-dir", str(tmp_path / "out"),
        ]
    )
    assert rc == 2
    assert "SOURCE_DATE_EPOCH out of range" in capsys.readouterr().err


def test_fingerprint_changes_when_dependency_edges_or_descriptions_change(tmp_path):
    manifest, lockfile, metadata, artifact = _write_sample_workspace(tmp_path)
    base_spdx, base_cdx = generate_sboms(
        lockfile,
        manifest_path=manifest,
        metadata_path=metadata,
        artifact_path=artifact,
        source_date_epoch=1764170000,
    )

    # Mutate one dependency edge while keeping the exact same package set.
    mutated_lock = tmp_path / "Cargo.mutated.lock"
    mutated_lock.write_text(
        SAMPLE_LOCK.replace(' "shared_dep",\n', ""),
        encoding="utf-8",
    )
    dep_spdx, dep_cdx = generate_sboms(
        mutated_lock,
        manifest_path=manifest,
        metadata_path=metadata,
        artifact_path=artifact,
        source_date_epoch=1764170000,
    )
    assert dep_spdx["documentNamespace"] != base_spdx["documentNamespace"]
    assert dep_cdx["serialNumber"] != base_cdx["serialNumber"]

    # Mutate one package description while keeping lockfile identical.
    mutated_meta_data = json.loads(json.dumps(SAMPLE_METADATA))
    mutated_meta_data["packages"][1]["description"] = "Updated description text"
    mutated_meta = tmp_path / "metadata.mutated.json"
    mutated_meta.write_text(json.dumps(mutated_meta_data), encoding="utf-8")
    desc_spdx, desc_cdx = generate_sboms(
        lockfile,
        manifest_path=manifest,
        metadata_path=mutated_meta,
        artifact_path=artifact,
        source_date_epoch=1764170000,
    )
    assert desc_spdx["documentNamespace"] != base_spdx["documentNamespace"]
    assert desc_cdx["serialNumber"] != base_cdx["serialNumber"]


def test_workspace_membership_and_binary_application_classification(tmp_path):
    lockfile = tmp_path / "Cargo.lock"
    lockfile.write_text(
        f"""
version = 4

[[package]]
name = "lt-core"
version = "0.1.0"

[[package]]
name = "lt-worker"
version = "0.1.0"
dependencies = ["lt-core", "local-path-dep", "ext-cli"]

[[package]]
name = "local-path-dep"
version = "0.1.0"

[[package]]
name = "ext-cli"
version = "1.0.0"
source = "{CRATES_IO_SOURCE}"
checksum = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc"
""",
        encoding="utf-8",
    )
    metadata = tmp_path / "metadata.json"
    metadata.write_text(
        json.dumps(
            {
                "workspace_members": [
                    "path+file:///ws/crates/lt-core#0.1.0",
                    "path+file:///ws/workers/lt-worker#0.1.0",
                ],
                "packages": [
                    {
                        "id": "path+file:///ws/crates/lt-core#0.1.0",
                        "name": "lt-core",
                        "version": "0.1.0",
                        "source": None,
                        "license": "MIT OR Apache-2.0",
                        "targets": [{"kind": ["lib"], "name": "lt_core"}],
                    },
                    {
                        "id": "path+file:///ws/workers/lt-worker#0.1.0",
                        "name": "lt-worker",
                        "version": "0.1.0",
                        "source": None,
                        "license": "MIT OR Apache-2.0",
                        "targets": [{"kind": ["bin"], "name": "lt-worker"}],
                    },
                    {
                        "id": "path+file:///other/local-path-dep#0.1.0",
                        "name": "local-path-dep",
                        "version": "0.1.0",
                        "source": None,
                        "license": "MIT",
                        "targets": [{"kind": ["bin"], "name": "local-path-dep"}],
                    },
                    {
                        "id": f"{CRATES_IO_SOURCE}#ext-cli@1.0.0",
                        "name": "ext-cli",
                        "version": "1.0.0",
                        "source": CRATES_IO_SOURCE,
                        "license": "MIT",
                        "targets": [{"kind": ["bin"], "name": "ext-cli"}],
                    },
                ],
            }
        ),
        encoding="utf-8",
    )

    spdx, cdx = generate_sboms(lockfile, metadata_path=metadata, source_date_epoch=0)
    # Non-workspace path dependency (source=None, not in workspace_members) is not a root workspace child.
    root_contains = {
        rel["relatedSpdxElement"]
        for rel in spdx["relationships"]
        if rel["spdxElementId"] == "SPDXRef-Root" and rel["relationshipType"] == "CONTAINS"
    }
    assert root_contains == {
        "SPDXRef-Package-lt-core-0.1.0",
        "SPDXRef-Package-lt-worker-0.1.0",
    }
    root_deps = next(d["dependsOn"] for d in cdx["dependencies"] if d["ref"] == "leafturn-root")
    assert root_deps == ["pkg:cargo/lt-core@0.1.0", "pkg:cargo/lt-worker@0.1.0"]

    types = {comp["name"]: comp["type"] for comp in cdx["components"]}
    assert types == {
        "lt-worker": "application",
        "lt-core": "library",
        "local-path-dep": "library",
        "ext-cli": "library",
    }

    # Changing workspace_members or binary target kind must change SPDX namespace and CycloneDX serialNumber.
    base_meta = json.loads(metadata.read_text(encoding="utf-8"))
    member_meta_data = json.loads(json.dumps(base_meta))
    member_meta_data["workspace_members"].append("path+file:///other/local-path-dep#0.1.0")
    member_meta = tmp_path / "metadata-member.json"
    member_meta.write_text(json.dumps(member_meta_data), encoding="utf-8")
    member_spdx, member_cdx = generate_sboms(
        lockfile, metadata_path=member_meta, source_date_epoch=0
    )
    assert member_spdx["documentNamespace"] != spdx["documentNamespace"]
    assert member_cdx["serialNumber"] != cdx["serialNumber"]

    lib_meta_data = json.loads(json.dumps(base_meta))
    lib_meta_data["packages"][1]["targets"] = [{"kind": ["lib"], "name": "lt_worker"}]
    lib_meta = tmp_path / "metadata-lib.json"
    lib_meta.write_text(json.dumps(lib_meta_data), encoding="utf-8")
    lib_spdx, lib_cdx = generate_sboms(lockfile, metadata_path=lib_meta, source_date_epoch=0)
    assert lib_spdx["documentNamespace"] != spdx["documentNamespace"]
    assert lib_cdx["serialNumber"] != cdx["serialNumber"]

    # Without workspace_members or targets in metadata, fall back to source is None and lt-app name.
    fallback_meta = tmp_path / "fallback.json"
    fallback_meta.write_text(json.dumps({"packages": []}), encoding="utf-8")
    _, fallback_cdx = generate_sboms(lockfile, metadata_path=fallback_meta, source_date_epoch=0)
    fallback_root_deps = next(
        d["dependsOn"] for d in fallback_cdx["dependencies"] if d["ref"] == "leafturn-root"
    )
    assert fallback_root_deps == [
        "pkg:cargo/local-path-dep@0.1.0",
        "pkg:cargo/lt-core@0.1.0",
        "pkg:cargo/lt-worker@0.1.0",
    ]


def test_offline_generation_conforms_to_spdx_2_3_and_cyclonedx_1_5(tmp_path):
    manifest, lockfile, metadata, artifact = _write_sample_workspace(tmp_path)
    expected_sha = hashlib.sha256(b"synthetic release archive bytes").hexdigest()
    assert compute_sha256(artifact) == expected_sha

    spdx, cdx = generate_sboms(
        lockfile,
        manifest_path=manifest,
        metadata_path=metadata,
        artifact_path=artifact,
        source_date_epoch=1764170000,
    )

    # SPDX 2.3 schema invariants
    assert spdx["spdxVersion"] == "SPDX-2.3"
    assert spdx["dataLicense"] == "CC0-1.0"
    assert spdx["SPDXID"] == "SPDXRef-DOCUMENT"
    assert spdx["documentDescribes"] == ["SPDXRef-Root"]
    assert spdx["creationInfo"]["created"] == "2025-11-26T15:13:20Z"
    assert spdx["documentNamespace"].startswith("https://github.com/poipoi300/leafturn/sbom/")

    spdx_ids = [pkg["SPDXID"] for pkg in spdx["packages"]]
    assert len(spdx_ids) == len(set(spdx_ids)) == 8  # 1 root + 7 locked crates
    for spdx_id in spdx_ids:
        assert re.fullmatch(r"SPDXRef-[A-Za-z0-9.-]+", spdx_id), spdx_id

    root_spdx = spdx["packages"][0]
    assert root_spdx["SPDXID"] == "SPDXRef-Root"
    assert root_spdx["name"] == "leafturn-0.2.0-linux.tar.gz"
    assert root_spdx["versionInfo"] == "0.2.0"
    assert root_spdx["checksums"] == [{"algorithm": "SHA256", "checksumValue": expected_sha}]

    by_name_spdx = {(p["name"], p["versionInfo"]): p for p in spdx["packages"][1:]}
    assert by_name_spdx[("alpha_lib", "1.0.0")]["licenseDeclared"] == "MIT OR Apache-2.0"
    assert by_name_spdx[("alpha-lib", "1.0.0")]["licenseDeclared"] == "Apache-2.0 OR MIT"
    assert by_name_spdx[("alpha_lib", "1.0.0")]["externalRefs"][0]["referenceLocator"] == "pkg:cargo/alpha_lib@1.0.0"

    rels = {(r["spdxElementId"], r["relationshipType"], r["relatedSpdxElement"]) for r in spdx["relationships"]}
    assert ("SPDXRef-DOCUMENT", "DESCRIBES", "SPDXRef-Root") in rels
    assert ("SPDXRef-Root", "CONTAINS", "SPDXRef-Package-lt-app-0.2.0") in rels
    alpha_id = next(p["SPDXID"] for p in spdx["packages"] if p["name"] == "alpha_lib")
    assert (alpha_id, "DEPENDS_ON", "SPDXRef-Package-shared-dep-0.5.0") in rels

    # CycloneDX 1.5 schema invariants
    assert cdx["bomFormat"] == "CycloneDX"
    assert cdx["specVersion"] == "1.5"
    assert cdx["version"] == 1
    assert re.fullmatch(
        r"urn:uuid:[0-9a-f]{8}-[0-9a-f]{4}-5[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}",
        cdx["serialNumber"],
    )
    assert cdx["metadata"]["timestamp"] == "2025-11-26T15:13:20Z"
    assert cdx["metadata"]["component"]["hashes"] == [{"alg": "SHA-256", "content": expected_sha}]
    assert len(cdx["components"]) == 7

    bom_refs = [comp["bom-ref"] for comp in cdx["components"]]
    assert len(bom_refs) == len(set(bom_refs)) == 7
    lt_app = next(comp for comp in cdx["components"] if comp["name"] == "lt-app")
    assert lt_app["type"] == "application"
    assert lt_app["purl"] == "pkg:cargo/lt-app@0.2.0"
    assert lt_app["description"] == "Leafturn desktop reader"

    dep_map = {entry["ref"]: entry["dependsOn"] for entry in cdx["dependencies"]}
    assert dep_map["leafturn-root"] == ["pkg:cargo/lt-app@0.2.0"]
    assert "pkg:cargo/shared_dep@0.5.0" in dep_map["pkg:cargo/alpha_lib@1.0.0"]
    assert "pkg:cargo/dup_crate@1.0.0" in dep_map["pkg:cargo/alpha_lib@1.0.0"]


def test_sbom_output_is_byte_for_byte_deterministic_via_cli(tmp_path):
    manifest, lockfile, metadata, artifact = _write_sample_workspace(tmp_path)
    out_a = tmp_path / "run-a"
    out_b = tmp_path / "run-b"

    common = [
        "--lockfile", str(lockfile),
        "--manifest", str(manifest),
        "--metadata", str(metadata),
        "--artifact", str(artifact),
        "--source-date-epoch", "1764170000",
    ]
    assert main([*common, "--out-dir", str(out_a)]) == 0
    assert main([*common, "--out-dir", str(out_b)]) == 0

    for suffix in (".spdx.json", ".cdx.json"):
        bytes_a = (out_a / f"{artifact.name}{suffix}").read_bytes()
        bytes_b = (out_b / f"{artifact.name}{suffix}").read_bytes()
        assert bytes_a == bytes_b

    # Also verify direct script invocation via python -m tools.sbom.generate_sbom.
    out_c = tmp_path / "run-c"
    proc = subprocess.run(
        [sys.executable, "-m", "tools.sbom.generate_sbom", *common, "--out-dir", str(out_c)],
        cwd=ROOT,
        check=True,
        capture_output=True,
        text=True,
    )
    assert proc.returncode == 0
    assert (out_c / f"{artifact.name}.spdx.json").read_bytes() == (out_a / f"{artifact.name}.spdx.json").read_bytes()


def test_real_workspace_integration_covers_every_locked_crate(tmp_path):
    locked = tomllib.loads((ROOT / "Cargo.lock").read_text(encoding="utf-8"))["package"]
    spdx, cdx = generate_sboms(
        ROOT / "Cargo.lock",
        manifest_path=ROOT / "Cargo.toml",
        source_date_epoch=1764170000,
    )

    locked_keys = {(pkg["name"], pkg["version"]) for pkg in locked}
    spdx_keys = {(pkg["name"], pkg["versionInfo"]) for pkg in spdx["packages"][1:]}
    cdx_keys = {(comp["name"], comp["version"]) for comp in cdx["components"]}

    assert len(spdx["packages"]) - 1 == len(locked)
    assert len(cdx["components"]) == len(locked)
    assert spdx_keys == locked_keys
    assert cdx_keys == locked_keys

    # No legacy slash license separators remain in generated SPDX expressions.
    for pkg in spdx["packages"][1:]:
        assert "/" not in pkg["licenseDeclared"], (pkg["name"], pkg["licenseDeclared"])
    for comp in cdx["components"]:
        for lic in comp.get("licenses", []):
            assert "/" not in lic["expression"], (comp["name"], lic["expression"])

    # Workspace binary crates are CycloneDX applications; libraries remain libraries.
    cdx_types = {comp["name"]: comp["type"] for comp in cdx["components"]}
    assert cdx_types["lt-app"] == "application"
    assert cdx_types["xtask"] == "application"
    assert cdx_types["lt-archive-worker"] == "application"
    assert cdx_types["lt-core"] == "library"
    assert cdx_types["serde"] == "library"

    # Repeat run matches byte-for-byte.
    spdx_2, cdx_2 = generate_sboms(
        ROOT / "Cargo.lock",
        manifest_path=ROOT / "Cargo.toml",
        source_date_epoch=1764170000,
    )
    assert json.dumps(spdx, indent=2) == json.dumps(spdx_2, indent=2)
    assert json.dumps(cdx, indent=2) == json.dumps(cdx_2, indent=2)


def test_invalid_inputs_are_rejected_cleanly(tmp_path, capsys):
    # Missing output destination via CLI
    assert main(["--lockfile", str(tmp_path / "missing.lock")]) == 2
    assert "specify --out-dir" in capsys.readouterr().err

    # Missing lockfile
    with pytest.raises(SBOMError, match="Cargo.lock not found"):
        parse_lockfile(tmp_path / "missing.lock")

    # Malformed TOML
    bad_toml = tmp_path / "bad.lock"
    bad_toml.write_text("not valid toml = [", encoding="utf-8")
    with pytest.raises(SBOMError, match="failed to parse Cargo.lock"):
        parse_lockfile(bad_toml)

    # Empty lockfile
    empty_lock = tmp_path / "empty.lock"
    empty_lock.write_text("version = 4\n", encoding="utf-8")
    with pytest.raises(SBOMError, match="no \\[\\[package\\]\\]"):
        parse_lockfile(empty_lock)

    # Bad package entries in lockfile
    for body, pattern in (
        ('package = ["not-a-table"]\n', "not a table"),
        ('[[package]]\nversion = "1.0.0"\n', "missing a valid name"),
        ('[[package]]\nname = "foo"\n', "missing a valid version"),
        ('[[package]]\nname = "foo"\nversion = "1.0.0"\ndependencies = [123]\n', "malformed dependencies"),
    ):
        lock = tmp_path / "case.lock"
        lock.write_text(body, encoding="utf-8")
        with pytest.raises(SBOMError, match=pattern):
            parse_lockfile(lock)

    # Missing or non-file artifact
    with pytest.raises(SBOMError, match="not a readable file"):
        compute_sha256(tmp_path)

    # Missing/corrupt metadata and invalid dependency spec
    manifest, lockfile, _, _ = _write_sample_workspace(tmp_path)
    with pytest.raises(SBOMError, match="cargo metadata file not found"):
        generate_sboms(lockfile, manifest_path=manifest, metadata_path=tmp_path / "nope.json")

    bad_json = tmp_path / "bad.json"
    bad_json.write_text("{broken", encoding="utf-8")
    with pytest.raises(SBOMError, match="failed to parse cargo metadata"):
        generate_sboms(lockfile, manifest_path=manifest, metadata_path=bad_json)

    no_pkgs = tmp_path / "nopkgs.json"
    no_pkgs.write_text("{}", encoding="utf-8")
    with pytest.raises(SBOMError, match="missing a valid 'packages' list"):
        generate_sboms(lockfile, manifest_path=manifest, metadata_path=no_pkgs)

    bad_pkg_meta = tmp_path / "badpkg.json"
    bad_pkg_meta.write_text(json.dumps({"packages": [{"name": 42}]}), encoding="utf-8")
    with pytest.raises(SBOMError, match="malformed package entry"):
        generate_sboms(lockfile, manifest_path=manifest, metadata_path=bad_pkg_meta)

    # Missing manifest when invoking live cargo metadata
    with pytest.raises(SBOMError, match="Cargo.toml manifest not found"):
        generate_sboms(lockfile, manifest_path=tmp_path / "missing-Cargo.toml")

    # Failing cargo metadata command (broken Cargo.toml)
    broken_manifest = tmp_path / "broken-Cargo.toml"
    broken_manifest.write_text("[package]\nname = 'x'\n", encoding="utf-8")
    with pytest.raises(SBOMError, match="cargo metadata failed"):
        generate_sboms(lockfile, manifest_path=broken_manifest)

    # Malformed dependency specifier in Cargo.lock
    bad_dep_lock = tmp_path / "baddep.lock"
    bad_dep_lock.write_text(
        'version = 4\n[[package]]\nname = "a"\nversion = "1.0.0"\ndependencies = ["a 1 2 3"]\n',
        encoding="utf-8",
    )
    ok_meta = tmp_path / "okmeta.json"
    ok_meta.write_text(json.dumps({"packages": []}), encoding="utf-8")
    with pytest.raises(SBOMError, match="malformed Cargo.lock dependency specifier"):
        generate_sboms(bad_dep_lock, manifest_path=manifest, metadata_path=ok_meta)

    # Unresolved dependency specifiers (name, name+version, name+version+source) raise SBOMError
    for spec in (
        "missing_crate",
        "a 9.9.9",
        f"a 1.0.0 ({CRATES_IO_SOURCE})",
    ):
        unresolved_lock = tmp_path / "unresolved.lock"
        unresolved_lock.write_text(
            f'version = 4\n[[package]]\nname = "a"\nversion = "1.0.0"\ndependencies = ["{spec}"]\n',
            encoding="utf-8",
        )
        with pytest.raises(SBOMError, match="unresolved Cargo.lock dependency specifier"):
            generate_sboms(unresolved_lock, manifest_path=manifest, metadata_path=ok_meta)
