"""Governance, security policy, NOTICE attribution, and issue template checks."""

from pathlib import Path

import pytest
import yaml

ROOT = Path(__file__).resolve().parents[1]


def _extract_frontmatter(path: Path) -> tuple[dict, str]:
    text = path.read_text(encoding="utf-8")
    assert text.startswith("---\n"), f"{path} must start with YAML frontmatter"
    _, raw_yaml, body = text.split("---\n", 2)
    data = yaml.safe_load(raw_yaml)
    assert isinstance(data, dict), f"{path} frontmatter must be a YAML mapping"
    return data, body


def test_notice_credits_neeview_and_gpui_kit():
    notice = " ".join((ROOT / "NOTICE").read_text(encoding="utf-8").split())
    assert "NeeView" in notice
    assert "46.3" in notice
    assert "Ito Mitsuhiro" in notice
    assert "neelabo/NeeView" in notice
    assert "MIT License" in notice
    assert "not affiliated with or endorsed by NeeView's author" in notice
    assert "Apache-2.0" in notice


def test_maintainers_covers_subsystems_platforms_decisions_and_lifecycle():
    text = (ROOT / "MAINTAINERS.md").read_text(encoding="utf-8")
    for heading in (
        "## Project Lead",
        "## Subsystem Ownership",
        "## Platform Ownership",
        "## Decision Process",
        "## Onboarding New Maintainers",
        "## Emeritus Policy",
    ):
        assert heading in text
    for subsystem in (
        "lt-core",
        "lt-raster",
        "lt-fx",
        "lt-format-api",
        "lt-format-host",
        "lt-catalog",
        "lt-settings",
        "lt-ui",
        "lt-app",
    ):
        assert subsystem in text
    for platform in ("Linux", "macOS", "Windows"):
        assert platform in text
    assert "@poipoi300" in text


def test_code_of_conduct_is_contributor_covenant_v2_1_with_contact_and_scope():
    text = (ROOT / "CODE_OF_CONDUCT.md").read_text(encoding="utf-8")
    assert "Contributor Covenant" in text
    assert "version 2.1" in text
    for heading in (
        "## Our Pledge",
        "## Our Standards",
        "## Enforcement Responsibilities",
        "## Scope",
        "## Enforcement",
        "## Enforcement Guidelines",
    ):
        assert heading in text
    assert "poipoi300/leafturn" in text


def test_security_policy_documents_pvr_sla_boundaries_and_non_scope():
    text = (ROOT / "SECURITY.md").read_text(encoding="utf-8")
    for heading in (
        "## Supported Versions",
        "## Reporting a Vulnerability",
        "## Response and Disclosure SLA",
        "## Security Scope",
        "## Out of Scope",
    ):
        assert heading in text
    assert "https://github.com/poipoi300/leafturn/security/advisories/new" in text
    assert "72 hours" in text
    assert "90 days" in text
    for boundary in (
        "Landlock",
        "seccomp",
        "Wasmtime",
        "EPOCH_TICK",
        "deadline.rs",
        "2 s",
        "15 s",
        "headless Luau host",
        "sandboxed VM",
        "per-script grants",
        "heap cap",
        "cooperative deadlines and cancellation",
        "opt-in Unix headless worker",
        "parent-enforced deadlines",
        "worker qualification are pending",
        "instance.lock",
        "lt-format-host",
    ):
        assert boundary in text
    scripting = text.split("- **Scripting**", 1)[1].split("\n\n", 1)[0]
    for boundary in (
        "`no_new_privs`",
        "Landlock",
        "seccomp",
        "256 MiB process address-space cap (`RLIMIT_AS`)",
        "before it\n  reads any request",
        "refuses to start",
    ):
        assert boundary in scripting
    assert "10 ms epoch deadlines" not in text


def test_attribution_audit_covers_assets_licenses_checklist_and_outreach():
    text = (ROOT / "docs/governance/attribution-audit.md").read_text(encoding="utf-8")
    for section in (
        "## 1. `NOTICE` Audit",
        "## 2. Bundled Assets Audit",
        "## 3. Workspace Dependency License Audit",
        "## 4. Release SBOM Generation",
        "## 5. Pre-Launch Checklist",
        "## 6. Upstream NeeView Author Outreach Template",
    ):
        assert section in text
    for token in (
        "Ito Mitsuhiro",
        "neelabo",
        "deny.toml",
        "Cargo.lock",
        "Fonts",
        "Icons",
        "SPDX 2.3",
        "CycloneDX 1.5",
        "Requires Human Action Before Public Launch",
        "Completed and Verified In-Repo",
    ):
        assert token in text

    # Every checked-in UI icon is named in the attribution audit, and no font binaries are bundled.
    icons = sorted(p.stem for p in (ROOT / "crates/lt-ui/data/icons").glob("*.svg"))
    assert icons == ["chevron-down", "dark", "file", "light", "loading", "settings", "system"]
    for icon in icons:
        assert icon in text
    bundled_fonts = [
        p
        for ext in ("*.ttf", "*.otf", "*.woff", "*.woff2")
        for p in (ROOT / "crates").rglob(ext)
    ]
    assert bundled_fonts == []


@pytest.mark.parametrize(
    ("filename", "expected_label"),
    [
        ("good-first-issue-format-plugin.md", "format-plugin"),
        ("good-first-issue-theme.md", "theme"),
        ("good-first-issue-translation.md", "i18n"),
    ],
)
def test_good_first_issue_templates_have_valid_yaml_frontmatter(filename, expected_label):
    path = ROOT / ".github/ISSUE_TEMPLATE" / filename
    assert path.is_file()
    frontmatter, body = _extract_frontmatter(path)
    assert isinstance(frontmatter.get("name"), str) and frontmatter["name"].strip()
    assert isinstance(frontmatter.get("about"), str) and frontmatter["about"].strip()
    assert isinstance(frontmatter.get("title"), str) and frontmatter["title"].strip()
    labels = frontmatter.get("labels")
    assert isinstance(labels, list)
    assert "good first issue" in labels
    assert expected_label in labels
    assert "## Acceptance Criteria" in body
    if filename == "good-first-issue-format-plugin.md":
        assert "providers/<crate>/tests/fixtures/README.md" in body
        assert "providers/lt-png/tests/fixtures/README.md" in body
    if filename == "good-first-issue-translation.md":
        assert "stub crate" in body
        assert "unit test verifying bundle loading" not in body
