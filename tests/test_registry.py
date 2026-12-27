"""The dashboard registry names executable hooks, and CI runs them through forge's workflow."""

import hashlib
import re
import subprocess
import tomllib
from pathlib import Path

import pytest
import yaml

ROOT = Path(__file__).resolve().parents[1]
FORGE = "https://github.com/poipoi300/forge"
FORGE_WORKFLOW = "poipoi300/forge/.github/workflows/gates.yml"


def load_config():
    return yaml.safe_load((ROOT / ".pre-commit-config.yaml").read_text())


def load_ci():
    # BaseLoader keeps GitHub's "on" key and expressions as strings.
    return yaml.load((ROOT / ".github/workflows/ci.yml").read_text(), Loader=yaml.BaseLoader)


def forge_rev(config):
    (repo,) = (repo for repo in config["repos"] if repo["repo"] == FORGE)
    return repo["rev"]


def test_dashboard_can_run_every_hook_at_its_configured_stage():
    registry = tomllib.loads((ROOT / "forge.project.toml").read_text())["checks"]
    config = load_config()
    hooks = {
        hook["id"]: hook.get("stages", config["default_stages"])
        for repo in config["repos"]
        for hook in repo["hooks"]
    }
    assert set(hooks) == {check["id"] for check in registry}
    for check in registry:
        stage = "pre-" + check["stage"]
        assert hooks[check["id"]] == [stage]
        assert check["argv"] == [
            "uv",
            "run",
            "--locked",
            "pre-commit",
            "run",
            check["id"],
            "--hook-stage",
            stage,
            "--all-files",
        ]


# forge's security scanners, and the ones Leafturn leaves off with the reason.
FORGE_SCANNERS = {"gitleaks", "osv-scanner", "semgrep"}
SCANNERS_OFF = {
    # Ten locked packages have advisories without a fixed version, so the gate cannot pass yet:
    # https://github.com/poipoi300/leafturn/issues/464
    "osv-scanner",
}


def test_every_forge_scanner_runs_except_the_recorded_exception():
    (forge,) = (repo for repo in load_config()["repos"] if repo["repo"] == FORGE)
    hooks = {hook["id"]: hook for hook in forge["hooks"]}
    assert FORGE_SCANNERS - set(hooks) == SCANNERS_OFF
    for scanner in FORGE_SCANNERS - SCANNERS_OFF:
        # forge owns the command: no arguments or file filters narrow a scan here.
        assert hooks[scanner] == {"id": scanner, "stages": ["pre-push"]}


def tracked_files():
    return subprocess.run(
        ["git", "ls-files"], cwd=ROOT, check=True, capture_output=True, text=True, encoding="utf-8"
    ).stdout.splitlines()


def test_no_project_file_reconfigures_a_forge_scanner():
    # Each of these would narrow a scan without touching its hook. `.gitleaksignore` has its own test.
    config_names = {".gitleaks.toml", ".semgrepignore", "osv-scanner.toml"}
    assert [path for path in tracked_files() if Path(path).name in config_names] == []


# The example's line, hashed because quoting it here would itself be a finding.
EXAMPLE_LINE_DIGEST = "f9a84320d045b5d08f9d635e072309a5c38784b68207df401f3f3b5f4d373b04"


def test_gitleaks_ignores_only_the_example_public_key():
    lines = (ROOT / ".gitleaksignore").read_text(encoding="utf-8").splitlines()
    fingerprints = [line for line in lines if line and not line.startswith("#")]
    assert fingerprints and len(fingerprints) == len(set(fingerprints))
    for fingerprint in fingerprints:
        # A fingerprint without its commit would ignore later secrets too.
        found = re.fullmatch(r"([0-9a-f]{40}):(docs/rfcs/0176-plugin-distribution\.md):generic-api-key:(\d+)", fingerprint)
        assert found, fingerprint
        commit, path, number = found.groups()
        shown = subprocess.run(
            ["git", "show", f"{commit}:{path}"], cwd=ROOT, check=True, capture_output=True, text=True, encoding="utf-8"
        ).stdout
        line = shown.splitlines()[int(number) - 1]
        assert hashlib.sha256(line.encode()).hexdigest() == EXAMPLE_LINE_DIGEST, fingerprint


def test_hooks_and_ci_pin_the_same_forge_commit():
    rev = forge_rev(load_config())
    assert re.fullmatch(r"[0-9a-f]{40}", rev)
    gates = load_ci()["jobs"]["gates"]
    assert gates["uses"] == f"{FORGE_WORKFLOW}@{rev}"


def forge_pins(text):
    """Every forge revision a file names, in a workflow's `uses:` or `forge-ref:`, a link or a git URL."""
    return re.findall(r"(?:poipoi300/forge(?:\.git)?(?:/\.github/[\w./-]+)?(?:@|/blob/)|forge-ref:\s*)([\w.-]+)", text)


def test_every_forge_reference_names_the_pinned_commit():
    rev = forge_rev(load_config())
    documents = [ROOT / "AGENTS.md", ROOT / "forge.project.toml", *(ROOT / ".github/workflows").glob("*.y*ml")]
    pins = {path.name: set(forge_pins(path.read_text(encoding="utf-8"))) for path in documents}
    assert pins["AGENTS.md"] == pins["ci.yml"] == {rev}
    assert {pin for found in pins.values() for pin in found} == {rev}


def test_forge_pins_are_found_in_each_form():
    old, new = "0" * 40, "main"
    for form in [
        f"uses: poipoi300/forge/.github/workflows/screenshots.yml@{old}",
        f"forge-ref: {old}",
        f"https://github.com/poipoi300/forge/blob/{old}/AGENTS.md#taste",
        f'"git+https://github.com/poipoi300/forge@{old}"',
    ]:
        assert forge_pins(f"{form}\n{form.replace(old, new)}") == [old, new]


GATE_COMMANDS = (
    "pre-commit",
    "cargo deny",
    "cargo_deny_gate",
    "cargo clippy",
    "cargo fmt",
    "nextest",
    "llvm-cov",
    "pytest",
)


def check_ci(workflow):
    assert workflow["on"] == {"push": {"branches": ["main"]}, "pull_request": ""}
    assert workflow["permissions"] == {"contents": "read"}
    # Pull requests cancel their superseded runs; every push to main keeps its own run.
    assert workflow["concurrency"] == {
        "group": "ci-${{ github.workflow }}-${{ github.ref == 'refs/heads/main' && github.run_id || github.ref }}",
        "cancel-in-progress": "true",
    }
    gates = workflow["jobs"]["gates"]
    assert gates["uses"].startswith(f"{FORGE_WORKFLOW}@")
    # forge is public, so the call passes no secret.
    assert set(gates) == {"uses", "with"}
    inputs = gates["with"]
    # Leafturn ships on all three platforms. The Linux media worker needs FFmpeg 8 or newer.
    images = yaml.safe_load(inputs["os"])
    assert images == ["ubuntu-26.04", "macos-15", "windows-2025"]
    spike = workflow["jobs"]["spike-a"]
    assert spike["strategy"]["matrix"]["os"] == images
    assert spike["runs-on"] == "${{ matrix.os }}"
    apt_packages = set(inputs["apt-packages"].split())
    # The pixel tests draw through Mesa's software Vulkan driver.
    assert {"mesa-vulkan-drivers", "libvulkan1"} <= apt_packages
    # lt-app's X11 tests run the reader under a private headless sway with Xwayland.
    assert {"sway", "xwayland"} <= apt_packages
    # The Wayland clipboard tests copy into a headless sway and read back with wl-paste.
    assert {"sway", "wl-clipboard"} <= apt_packages
    # Isolated audio tests in lt-format-host run against a private PipeWire and WirePlumber.
    assert {"pipewire", "wireplumber", "pulseaudio-utils"} <= apt_packages
    # The truncated media probe must exercise the decoder even on runners without AV1 hardware.
    assert "gstreamer1.0-plugins-bad" in apt_packages
    # Media fixtures invoke the FFmpeg executable on every platform.
    assert "ffmpeg" in apt_packages
    assert "ffmpeg" in inputs["brew-packages"].split()
    assert "ffmpeg" in inputs["choco-packages"].split()
    assert inputs["rust"] == "true"
    # The Gitleaks and Semgrep hooks need their scanners on every lane.
    assert inputs.get("scanners") == "true"
    # Every gate runs in forge's workflow; this file adds no gate steps of its own.
    for name, job in workflow["jobs"].items():
        if name == "gates":
            continue
        assert {"permissions", "secrets"}.isdisjoint(job), name
        for step in job["steps"]:
            for command in GATE_COMMANDS:
                assert command not in step.get("run", ""), (name, command)


def test_ci_runs_every_registered_gate_through_forge():
    check_ci(load_ci())


def linux_only(workflow):
    workflow["jobs"]["gates"]["with"]["os"] = '["ubuntu-26.04"]'


def drop_vulkan(workflow):
    inputs = workflow["jobs"]["gates"]["with"]
    inputs["apt-packages"] = inputs["apt-packages"].replace("mesa-vulkan-drivers", "")


def dropping(package, package_input="apt-packages"):
    def bypass(workflow):
        inputs = workflow["jobs"]["gates"]["with"]
        inputs[package_input] = " ".join(name for name in inputs[package_input].split() if name != package)

    return bypass


def drop_scanners(workflow):
    del workflow["jobs"]["gates"]["with"]["scanners"]


def pass_secret(workflow):
    workflow["jobs"]["gates"]["secrets"] = {"forge-token": "${{ secrets.FORGE_TOKEN }}"}


def cancel_main(workflow):
    workflow["concurrency"]["group"] = "ci-${{ github.ref }}"


@pytest.mark.parametrize(
    "bypass",
    [
        lambda workflow: workflow["on"].pop("pull_request"),
        lambda workflow: workflow["on"]["push"].pop("branches"),
        lambda workflow: workflow["permissions"].__setitem__("contents", "write"),
        lambda workflow: workflow["jobs"]["spike-a"].__setitem__("permissions", {"contents": "write"}),
        lambda workflow: workflow["jobs"]["spike-a"].__setitem__("secrets", "inherit"),
        lambda workflow: workflow["jobs"]["gates"].__setitem__("if", "false"),
        lambda workflow: workflow["jobs"]["spike-a"]["steps"].append(
            {"run": "uv run --locked pre-commit run --hook-stage pre-push --all-files || true"}
        ),
        lambda workflow: workflow["jobs"]["spike-a"]["steps"].append({"run": "cargo deny check"}),
        lambda workflow: workflow["jobs"]["spike-a"]["steps"].append(
            {"run": "uv run --locked python tools/cargo_deny_gate.py"}
        ),
        linux_only,
        drop_vulkan,
        drop_scanners,
        dropping("sway"),
        dropping("xwayland"),
        dropping("wl-clipboard"),
        dropping("pipewire"),
        dropping("wireplumber"),
        dropping("pulseaudio-utils"),
        dropping("gstreamer1.0-plugins-bad"),
        dropping("ffmpeg"),
        dropping("ffmpeg", "brew-packages"),
        dropping("ffmpeg", "choco-packages"),
        pass_secret,
        cancel_main,
    ],
    ids=[
        "missing-pr",
        "all-branch-pushes",
        "write-permissions",
        "job-permissions",
        "job-secrets",
        "skip-job",
        "local-gate",
        "local-deny",
        "local-deny-gate",
        "linux-only",
        "no-vulkan",
        "no-scanners",
        "no-sway",
        "no-xwayland",
        "no-wl-clipboard",
        "no-pipewire",
        "no-wireplumber",
        "no-pactl",
        "no-gstreamer-av1",
        "no-ubuntu-ffmpeg",
        "no-macos-ffmpeg",
        "no-windows-ffmpeg",
        "pass-secret",
        "cancel-main",
    ],
)
def test_registry_rejects_workflows_that_bypass_forge(bypass):
    workflow = load_ci()
    bypass(workflow)
    with pytest.raises(AssertionError):
        check_ci(workflow)


def test_every_lane_links_every_workspace_binary():
    (hook,) = (h for repo in load_config()["repos"] for h in repo["hooks"] if h["id"] == "workspace-build")
    assert hook["entry"] == "cargo build --locked --workspace"
    assert hook["stages"] == ["pre-push"]


def test_cargo_deny_hook_ci_and_docs_pin_the_same_version():
    from tools.cargo_deny_gate import pinned_cargo_deny_version

    (hook,) = (h for repo in load_config()["repos"] for h in repo["hooks"] if h["id"] == "cargo-deny")
    assert hook["entry"] == "uv run --locked python tools/cargo_deny_gate.py"
    assert hook["stages"] == ["pre-push"]
    assert hook["always_run"] and not hook["pass_filenames"]

    version = pinned_cargo_deny_version(ROOT)
    readme = (ROOT / "README.md").read_text(encoding="utf-8")
    assert f"cargo install --locked cargo-deny --version {version}" in readme
    agents = (ROOT / "AGENTS.md").read_text(encoding="utf-8")
    assert "uv run --locked python tools/cargo_deny_gate.py" in agents


def test_cargo_deny_gate_covers_each_tracked_cargo_lockfile():
    from tools.cargo_deny_gate import AUDIT_MANIFESTS

    lockfiles = subprocess.run(
        ["git", "ls-files", "--", ":(glob)**/Cargo.lock"],
        cwd=ROOT,
        check=True,
        capture_output=True,
        text=True,
    ).stdout.splitlines()
    assert sorted(lockfiles) == sorted(
        Path(manifest).with_name("Cargo.lock").as_posix() for manifest in AUDIT_MANIFESTS
    )


def test_every_lane_holds_the_ledger_to_the_tests_nextest_lists():
    # What registers a test differs by platform; forge's workflow runs every
    # push-stage hook on each lane, so each lane asks its own harness.
    (hook,) = (h for repo in load_config()["repos"] for h in repo["hooks"] if h["id"] == "ledger-tests-registered")
    assert hook["entry"] == "bash tools/ledger_tests_gate.sh"
    assert hook["stages"] == ["pre-push"]
    script = (ROOT / "tools/ledger_tests_gate.sh").read_text()
    listed = "cargo nextest list --locked --workspace --message-format json > target/nextest-list.json"
    checked = "cargo run --locked --quiet -p xtask -- ledger registered target/nextest-list.json"
    assert script.index(listed) < script.index(checked)
    assert "set -euo pipefail" in script


def test_coverage_covers_python_and_rust_and_exempts_only_spike_entry_points():
    (hook,) = (h for repo in load_config()["repos"] for h in repo["hooks"] if h["id"] == "tests-and-diff-coverage")
    assert hook["args"] == [
        "--python",
        "--rust",
        "--exclude-glob",
        "spikes/*/src/main.rs",
        "--exclude-glob",
        "spikes/*/src/bin/**/*",
    ]


@pytest.mark.parametrize("document", ["AGENTS.md", "docs/spikes/README.md"])
def test_spike_exemption_is_documented_where_authors_look(document):
    text = (ROOT / document).read_text()
    for pattern in ["spikes/<name>/src/main.rs", "spikes/<name>/src/bin/"]:
        assert f"`{pattern}`" in text


def test_ci_builds_lean_and_frees_disk_between_the_heavy_builds():
    workflow = load_ci()
    inputs = workflow["jobs"]["gates"]["with"]
    profiles = tomllib.loads((ROOT / "Cargo.toml").read_text())["profile"]
    profile = profiles["dev"]
    assert profile["debug"] == "line-tables-only"
    assert profile["package"]["*"]["debug"] is False
    test_profile = profiles.get("test", {})
    assert "debug" not in test_profile
    assert "debug" not in test_profile.get("package", {}).get("*", {})
    assert inputs["env"] == "CARGO_INCREMENTAL=0"
    assert inputs["free-disk-space"] == "true"
    # The lint and ledger builds are dropped before forge's coverage build.
    assert inputs["prune-paths"] == "target/debug"
    step = workflow["jobs"]["spike-a"]["steps"][0]
    assert step["name"] == "Free runner disk space"
    assert "sudo rm -rf" in step["run"] and "/usr/share/dotnet" in step["run"]
