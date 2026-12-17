"""Advisory exceptions required by the pinned cargo-deny 0.22.3 audit."""

import re
import tomllib
from pathlib import Path

# Direct workspace unmaintained-crate notices audited under cargo-deny 0.22.3
# (`unmaintained` defaults to workspace scope; vulnerabilities and yanked crates
# remain enforced across the entire dependency graph).
AUDITED_UNMAINTAINED = {"RUSTSEC-2026-0192"}


def load_policy():
    policy = Path(__file__).resolve().parents[1] / "deny.toml"
    return tomllib.loads(policy.read_text(encoding="utf-8"))


def ignored_advisories():
    return load_policy()["advisories"]["ignore"]


def test_advisories_policy_keeps_strict_defaults():
    policy = load_policy()
    assert policy["graph"]["all-features"] is True
    advisories = policy["advisories"]
    assert advisories["yanked"] == "deny"
    assert advisories.get("disable-yank-checking", False) is False
    assert advisories.get("unused-ignored-advisory", "warn") in {"warn", "deny"}
    assert advisories.get("unmaintained", "workspace") in {"all", "workspace"}
    assert advisories.get("unsound", "workspace") in {"all", "workspace"}


def test_each_audited_unmaintained_notice_is_ignored_with_paths_and_audit_date():
    ignored = {entry["id"]: entry for entry in ignored_advisories()}
    assert set(ignored) == AUDITED_UNMAINTAINED

    ttf = ignored["RUSTSEC-2026-0192"]["reason"]
    assert "direct `lt-image` dependency" in ttf
    assert "`gpui-kit` 0.10.0's `gpui-pre` 0.3.12" in ttf
    assert "`usvg` 0.46.0 (directly or via `resvg` 0.46.0) through `fontdb` and `rustybuzz`" in ttf
    assert "directly through `gpui-pre`" in ttf
    assert "`gpui-pre-wgpu` -> `cosmic-text` -> `fontdb`" in ttf
    assert "`gpui-component` -> `resvg` 0.45.1 -> `usvg` 0.45.1 -> `fontdb` or `rustybuzz`" in ttf
    assert re.search(r"unmaintained notice, no vulnerability; audited \d{4}-\d{2}-\d{2}$", ttf)
