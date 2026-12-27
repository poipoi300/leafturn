"""Wall-clock latency budget and playback-pacing tests run exclusively in nextest."""

import re
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
PALETTE_TEST_NAME = "palette_restores_focus_without_dispatching_viewer_bindings_while_typing"
PALETTE_FILTER = f"package(lt-ui) & test(=reader::palette::tests::{PALETTE_TEST_NAME})"


def test_palette_latency_test_runs_alone_and_first_in_nextest():
    config = tomllib.loads((ROOT / ".config/nextest.toml").read_text(encoding="utf-8"))
    assert config["test-groups"]["wall-clock-budget"] == {"max-threads": 1}

    overrides = config["profile"]["default"]["overrides"]
    (palette,) = (entry for entry in overrides if entry.get("filter") == PALETTE_FILTER)
    assert palette["test-group"] == "wall-clock-budget"
    assert palette["threads-required"] == "num-test-threads"
    assert palette["priority"] == 100

    # Keep the exact-name filter pinned to the test definition so a rename
    # cannot silently drop isolation.
    source = (ROOT / "crates/lt-ui/src/reader/palette/tests.rs").read_text(encoding="utf-8")
    assert re.search(rf"\bfn\s+{re.escape(PALETTE_TEST_NAME)}\s*\(", source)


WALL_CLOCK_BUDGETS = (
    (
        "lt-image",
        "svg::survey::tests::what_inherit_resolves_to_in_place_is_found_once_for_each_ancestor",
        "providers/lt-image/src/svg/survey/tests.rs",
    ),
    (
        "lt-ui",
        "reader::quick_open::tests::a_keystroke_over_thousands_of_entries_answers_inside_the_budget",
        "crates/lt-ui/src/reader/quick_open/tests.rs",
    ),
    (
        "lt-ui",
        "reader::quick_open::search::tests::a_query_over_a_large_library_answers_inside_the_budget",
        "crates/lt-ui/src/reader/quick_open/search/tests.rs",
    ),
)


def test_wall_clock_budget_tests_run_alone_in_nextest():
    config = tomllib.loads((ROOT / ".config/nextest.toml").read_text(encoding="utf-8"))
    overrides = config["profile"]["default"]["overrides"]
    for package, path, source_file in WALL_CLOCK_BUDGETS:
        (entry,) = (
            entry
            for entry in overrides
            if entry.get("filter") == f"package({package}) & test(={path})"
        )
        assert entry["test-group"] == "wall-clock-budget"
        assert entry["threads-required"] == "num-test-threads"
        assert entry["priority"] == 100
        # The exact-name filter stays pinned to the test definition.
        name = path.rsplit("::", 1)[1]
        source = (ROOT / source_file).read_text(encoding="utf-8")
        assert re.search(rf"\bfn\s+{re.escape(name)}\s*\(", source)


SYNTHETIC_CLOCK_TEST_NAME = "stream::frames_arrive_in_order_and_the_audio_clock_paces_them"
SYNTHETIC_CLOCK_FILTER = (
    f"package(lt-media-worker) & binary(=integration) & test(={SYNTHETIC_CLOCK_TEST_NAME})"
)


def test_synthetic_playback_clock_test_runs_alone_in_nextest():
    config = tomllib.loads((ROOT / ".config/nextest.toml").read_text(encoding="utf-8"))
    assert config["test-groups"]["wall-clock-budget"] == {"max-threads": 1}

    overrides = config["profile"]["default"]["overrides"]
    (entry,) = (
        entry for entry in overrides if entry.get("filter") == SYNTHETIC_CLOCK_FILTER
    )
    assert entry["test-group"] == "wall-clock-budget"
    assert entry["threads-required"] == "num-test-threads"
    assert entry["priority"] == 100

    # Keep the exact-name filter pinned to the test definition so a rename
    # cannot silently drop isolation.
    source = (ROOT / "workers/lt-media-worker/tests/integration/stream.rs").read_text(encoding="utf-8")
    leaf_name = SYNTHETIC_CLOCK_TEST_NAME.rsplit("::", 1)[1]
    assert re.search(rf"\bfn\s+{re.escape(leaf_name)}\s*\(", source)
