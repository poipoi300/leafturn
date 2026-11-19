"""License choices required by the pinned GPUI Kit audit."""

import tomllib
from pathlib import Path


def test_gpui_kit_tree_has_an_allowed_choice_for_each_required_term():
    policy = Path(__file__).resolve().parents[1] / "deny.toml"
    allowed = set(tomllib.loads(policy.read_text())["licenses"]["allow"])
    # Includes the AND terms from encoding_rs and ring.
    assert {
        "0BSD", "Apache-2.0", "BSD-2-Clause", "BSD-3-Clause", "CC0-1.0",
        "ISC", "MIT", "MPL-2.0", "Unicode-3.0", "Zlib",
    } <= allowed
    # self_cell and r-efi each offer a permissive alternative.
    assert not allowed.intersection({"GPL-2.0-only", "LGPL-2.1-or-later"})
