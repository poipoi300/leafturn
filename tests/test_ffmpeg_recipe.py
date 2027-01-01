"""The LGPL FFmpeg recipe in packaging/ffmpeg stays LGPL and in step with the worker."""

import hashlib
import json
import re
import shlex
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "packaging" / "ffmpeg" / "build-lgpl.sh"
TEMPLATE = ROOT / "packaging" / "ffmpeg" / "sbom.cdx.json"
WORKER = ROOT / "workers" / "lt-media-worker" / "src" / "ffmpeg.rs"


def script_words():
    return shlex.split(SCRIPT.read_text(), comments=True)


def script_list(name):
    """The words of a `readonly NAME=(...)` array in the script."""
    match = re.search(rf"readonly {name}=\((.*?)\)", SCRIPT.read_text(), re.DOTALL)
    assert match, f"{name} is defined"
    return shlex.split(match.group(1), comments=True)


def test_the_configure_line_keeps_ffmpeg_lgpl_and_self_contained():
    words = script_words()
    for flag in (
        "--disable-gpl",
        "--disable-nonfree",
        "--disable-version3",
        "--disable-autodetect",
        "--disable-everything",
        "--disable-network",
        "--enable-shared",
        "--disable-static",
    ):
        assert flag in words, flag
    enabled = [word for word in words if word.startswith("--enable-")]
    assert not [word for word in enabled if word.startswith("--enable-lib")]
    for licence in ("gpl", "nonfree", "version3"):
        assert f"--enable-{licence}" not in words
    assert '#define FFMPEG_LICENSE "LGPL version 2.1 or later"' in SCRIPT.read_text()


def test_the_source_is_pinned_by_version_and_checksum():
    text = SCRIPT.read_text()
    assert re.search(r'^readonly VERSION="\d+\.\d+(\.\d+)?"$', text, re.MULTILINE)
    assert re.search(r'^readonly SHA256="[0-9a-f]{64}"$', text, re.MULTILINE)
    assert '[[ "$actual" == "$SHA256" ]]' in text
    assert text.startswith("#!/usr/bin/env bash\n")
    assert "set -euo pipefail" in text


# Configure components whose demuxer registers under another name, which is
# the one the worker's format whitelist matches.
RUNTIME_NAMES = {"mpegps": "mpeg"}


def test_the_demuxers_built_are_the_ones_the_worker_allows():
    allowed = re.search(r'const DEMUXERS: &str = "([^"]+)";', WORKER.read_text())
    assert allowed, "the worker names its demuxers"
    built = [RUNTIME_NAMES.get(name, name) for name in script_list("DEMUXERS")]
    assert built == allowed.group(1).split(",")


def test_the_stretch_filters_and_both_subtitle_forms_are_built():
    assert {"atempo", "aformat"} <= set(script_list("FILTERS"))
    decoders = set(script_list("DECODERS"))
    assert {"subrip", "ass", "webvtt", "movtext"} <= decoders
    assert {"dvdsub", "dvbsub", "pgssub"} <= decoders
    assert {"h264", "hevc", "vp9", "aac", "opus"} <= decoders


def test_the_sbom_template_is_cyclonedx_once_filled():
    text = TEMPLATE.read_text()
    for placeholder in ("@VERSION@", "@SHA256@", "@URL@", "@SERIAL@", "@TIMESTAMP@", "@CONFIGURE@"):
        assert placeholder in text, placeholder
        assert placeholder in SCRIPT.read_text(), placeholder
    filled = (
        text.replace("@VERSION@", "9.0.2")
        .replace("@SHA256@", "0" * 64)
        .replace("@URL@", "https://ffmpeg.org/releases/ffmpeg-9.0.2.tar.xz")
        .replace("@SERIAL@", "00000000-0000-0000-0000-000000000000")
        .replace("@TIMESTAMP@", "2026-01-01T00:00:00Z")
        .replace("@CONFIGURE@", "--disable-gpl")
    )
    sbom = json.loads(filled)
    assert sbom["bomFormat"] == "CycloneDX"
    (ffmpeg,) = sbom["components"]
    assert ffmpeg["licenses"] == [{"license": {"id": "LGPL-2.1-or-later"}}]
    assert ffmpeg["purl"] == "pkg:generic/ffmpeg@9.0.2"
    assert sbom["dependencies"][0]["dependsOn"] == [ffmpeg["bom-ref"]]


def test_the_script_runs_on_macos_and_the_bsds_too():
    """Nothing GNU-only: the prefix resolves without realpath, the hash comes
    from sha256sum or shasum, and the SBOM serial has fallbacks."""
    text = SCRIPT.read_text()
    assert "realpath" not in text
    assert "sha=(sha256sum)" in text and "sha=(shasum -a 256)" in text
    # The tarball is hashed under its plain name from inside the cache, so
    # a backslash in FFMPEG_CACHE never meets GNU's file name escaping.
    assert re.search(r'\(cd "\$cache" && "\$\{sha\[@\]\}" "ffmpeg-\$\{VERSION\}\.tar\.xz"', text)
    for source in ("/proc/sys/kernel/random/uuid", "uuidgen", "uuid.uuid4()"):
        assert source in text, source


def test_the_checksum_step_works_from_an_awkward_cache(tmp_path, bash):
    """Runs the hash step the script uses, from a cache path with a
    backslash and a space, with whichever tool is installed."""
    cache = tmp_path / "a\\b c"
    cache.mkdir(parents=True)
    (cache / "ffmpeg-9.0.2.tar.xz").write_bytes(b"leafturn")
    expected = hashlib.sha256(b"leafturn").hexdigest()
    step = re.search(r'^actual="\$\((.*)\)"$', SCRIPT.read_text(), re.MULTILINE)
    assert step, "the script hashes into $actual"
    tools = 'for tool in sha256sum shasum; do if command -v "$tool" >/dev/null; then echo "$tool"; fi; done'
    installed = subprocess.check_output([bash, "-c", tools], encoding="utf-8").splitlines()
    assert installed, "Bash must be able to run a SHA-256 tool"
    for tool in (["sha256sum"], ["shasum", "-a", "256"]):
        if tool[0] not in installed:
            continue
        script = f'sha=({" ".join(tool)}); cache="$1"; VERSION=9.0.2; printf %s "$({step.group(1)})"'
        out = subprocess.run(
            [bash, "-c", script, "bash", cache.as_posix()],
            capture_output=True,
            encoding="utf-8",
            check=True,
        )
        assert out.stdout == expected, tool
