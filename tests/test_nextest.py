"""Wall-clock latency budget tests run exclusively in nextest."""

import re
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
PALETTE_TEST_NAME = "palette_restores_focus_without_dispatching_viewer_bindings_while_typing"
PALETTE_FILTER = f"package(lt-ui) & test(=reader::palette::tests::{PALETTE_TEST_NAME})"


def test_palette_latency_test_runs_alone_and_first_in_nextest():
    config = tomllib.loads((ROOT / ".config/nextest.toml").read_text())
    assert config["test-groups"]["wall-clock-budget"] == {"max-threads": 1}

    overrides = config["profile"]["default"]["overrides"]
    (palette,) = (entry for entry in overrides if entry.get("filter") == PALETTE_FILTER)
    assert palette["test-group"] == "wall-clock-budget"
    assert palette["threads-required"] == "num-test-threads"
    assert palette["priority"] == 100

    # Keep the exact-name filter pinned to the test definition so a rename
    # cannot silently drop isolation.
    source = (ROOT / "crates/lt-ui/src/reader/palette/tests.rs").read_text()
    assert re.search(rf"\bfn\s+{re.escape(PALETTE_TEST_NAME)}\s*\(", source)
