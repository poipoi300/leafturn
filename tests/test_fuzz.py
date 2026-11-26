"""The fuzz workflow and the OSS-Fuzz files agree with the fuzz package and its documentation."""

import re
import stat
import subprocess
import tomllib
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[1]
FUZZ = ROOT / "fuzz"
DOCS = (ROOT / "docs/fuzzing.md").read_text()
REPOSITORY = "https://github.com/poipoi300/leafturn"


def workflow():
    # BaseLoader keeps GitHub's "on" key and expressions as strings.
    return yaml.load((ROOT / ".github/workflows/fuzz.yml").read_text(), Loader=yaml.BaseLoader)


def binaries():
    return tomllib.loads((FUZZ / "Cargo.toml").read_text())["bin"]


def steps(job):
    return workflow()["jobs"][job]["steps"]


def test_pull_requests_get_a_bounded_smoke_run_and_the_nightly_a_campaign():
    flow = workflow()
    assert set(flow["on"]) == {"pull_request", "schedule", "workflow_dispatch"}
    assert re.fullmatch(r"\d+ \d+ \* \* \*", flow["on"]["schedule"][0]["cron"])
    jobs = flow["jobs"]
    for job in jobs.values():
        assert 0 < int(job["timeout-minutes"]) <= 120
    assert jobs["smoke"]["if"] == "github.event_name == 'pull_request'"
    assert 0 < int(jobs["smoke"]["env"]["FUZZ_SECONDS"]) <= 60
    assert "pull_request" not in jobs["campaign"]["if"]
    assert jobs["campaign"]["strategy"]["matrix"]["target"] == "${{ fromJSON(needs.targets.outputs.targets) }}"
    script = "\n".join(step.get("run", "") for step in steps("targets"))
    assert "fuzz/Cargo.toml" in script, "the target list comes from the fuzz manifest"


def test_fuzzing_stops_slow_and_oversized_inputs_and_keeps_debug_assertions():
    for job in ("smoke", "campaign"):
        script = "\n".join(step.get("run", "") for step in steps(job))
        assert "-timeout=10" in script and "-rss_limit_mb=2048" in script
        for command in re.findall(r"fuzz (?:build|run)[^\n]*", script):
            assert "-O --debug-assertions --features heif" in command, command


def test_fuzz_jobs_use_the_pinned_nightly_and_cache_the_fuzz_lockfile():
    for job in ("smoke", "campaign"):
        names = [step.get("uses", "").split("@")[0] or step.get("run", "") for step in steps(job)]
        cache = names.index("Swatinem/rust-cache")
        # Without the override, rust-cache and cargo install rust-toolchain.toml's release.
        (pin,) = (i for i, name in enumerate(names) if 'echo "RUSTUP_TOOLCHAIN=$NIGHTLY" >> "$GITHUB_ENV"' in name)
        copy = names.index("cp Cargo.lock fuzz/Cargo.lock")
        assert pin < cache and copy < cache, "rust-cache runs on the nightly and hashes fuzz/Cargo.lock"
        assert copy < min(i for i, name in enumerate(names) if "cargo " in name)


def test_failures_upload_their_reproducers():
    for job in ("smoke", "campaign"):
        (upload,) = (step for step in steps(job) if step.get("uses", "").startswith("actions/upload-artifact@"))
        assert upload["if"] == "failure()"
        assert upload["with"]["path"].startswith("fuzz/artifacts")


def test_actions_use_the_commits_ci_already_pins():
    ci = (ROOT / ".github/workflows/ci.yml").read_text()
    pins = dict(re.findall(r"uses: ([\w./-]+)@([0-9a-f]{40})", ci))
    used = re.findall(r"uses: ([\w./-]+)@(\S+)", (ROOT / ".github/workflows/fuzz.yml").read_text())
    assert used
    for action, revision in used:
        assert pins.get(action) == revision, f"{action}@{revision} is not the commit ci.yml pins"


def test_the_documented_toolchain_is_the_pinned_one():
    env = workflow()["env"]
    assert re.fullmatch(r"nightly-\d{4}-\d{2}-\d{2}", env["NIGHTLY"])
    assert f"cargo +{env['NIGHTLY']} fuzz run" in DOCS
    assert f"cargo-fuzz --version {env['CARGO_FUZZ']} --locked" in DOCS


def test_every_target_is_documented_and_dictionaries_name_targets():
    names = {binary["name"] for binary in binaries()}
    for name in names:
        assert f"| `{name}` |" in DOCS, f"docs/fuzzing.md does not describe {name}"
    for dictionary in (FUZZ / "dict").iterdir():
        assert dictionary.stem in names


def test_oss_fuzz_builds_a_rust_libfuzzer_project_from_this_repository():
    project = yaml.safe_load((FUZZ / "oss-fuzz/project.yaml").read_text())
    assert project["language"] == "rust"
    assert project["main_repo"] == project["homepage"] == REPOSITORY
    assert project["fuzzing_engines"] == ["libfuzzer"]
    assert "address" in project["sanitizers"]
    dockerfile = (FUZZ / "oss-fuzz/Dockerfile").read_text().splitlines()
    assert "FROM gcr.io/oss-fuzz-base/base-builder-rust" in dockerfile
    assert f"RUN git clone --depth 1 {REPOSITORY} leafturn" in dockerfile
    assert "RUN cp fuzz/oss-fuzz/build.sh $SRC/build.sh" in dockerfile


def test_the_oss_fuzz_build_skips_only_targets_that_need_a_feature():
    # OSS-Fuzz's coverage build runs `cargo build --bins` in place of
    # `cargo fuzz build`, dropping its flags, so features must be opt-in.
    assert not tomllib.loads((FUZZ / "Cargo.toml").read_text())["features"].get("default")
    script = (FUZZ / "oss-fuzz/build.sh").read_text()
    assert script.startswith("#!/bin/bash")
    assert "set -euo pipefail" in script
    assert re.search(r"^cargo fuzz build -O --debug-assertions$", script, re.MULTILINE)
    skipped = set(re.findall(r'\[ "\$target" = (\w+) \]', script))
    assert skipped == {binary["name"] for binary in binaries() if binary.get("required-features")}
    for staged in ("_seed_corpus.zip", ".dict"):
        assert staged in script


def test_the_oss_fuzz_build_script_is_executable():
    path = "fuzz/oss-fuzz/build.sh"
    index = subprocess.run(["git", "ls-files", "-s", path], cwd=ROOT, capture_output=True, text=True, check=True)
    if index.stdout:
        assert index.stdout.startswith("100755 "), "git does not record build.sh as executable"
    else:
        assert (ROOT / path).stat().st_mode & stat.S_IXUSR
