"""Advisory exceptions required by the pinned GPUI Kit audit."""

import re
import tomllib
from pathlib import Path

# Unmaintained-crate notices found by `cargo deny check` on gpui-kit =0.10.0.
KIT_UNMAINTAINED = {
    "RUSTSEC-2024-0384", "RUSTSEC-2024-0436", "RUSTSEC-2025-0134",
    "RUSTSEC-2026-0192", "RUSTSEC-2026-0206", "RUSTSEC-2026-0370",
    "RUSTSEC-2026-0371", "RUSTSEC-2026-0372", "RUSTSEC-2026-0543",
}


def ignored_advisories():
    policy = Path(__file__).resolve().parents[1] / "deny.toml"
    return tomllib.loads(policy.read_text())["advisories"]["ignore"]


def test_each_kit_unmaintained_notice_is_ignored_with_reason_and_audit_date():
    ignored = {entry["id"]: entry for entry in ignored_advisories()}
    assert set(ignored) == KIT_UNMAINTAINED
    for entry in ignored.values():
        assert re.search(
            r"transitive via gpui-kit 0\.10\.0; unmaintained notice, no vulnerability; "
            r"audited \d{4}-\d{2}-\d{2}$",
            entry["reason"],
        )
