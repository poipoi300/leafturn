"""The pinned PDFium recipe: the pin is complete, and the fetch script verifies what it unpacks."""

import hashlib
import io
import os
import re
import shutil
import subprocess
import tarfile
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parent.parent
PIN = ROOT / "packaging" / "pdfium" / "pin.txt"
SCRIPT = ROOT / "scripts" / "fetch-pdfium.sh"
PLATFORMS = {"linux-x64", "linux-arm64", "mac-x64", "mac-arm64", "win-x64"}


def pin_lines(text: str) -> list[list[str]]:
    return [line.split() for line in text.splitlines() if line.strip() and not line.startswith("#")]


def test_the_pin_names_a_release_a_version_and_every_platform_with_a_checksum():
    rows = pin_lines(PIN.read_text())
    keys = {row[0]: row[1:] for row in rows}
    assert re.fullmatch(r"chromium/\d+", keys["release"][0])
    assert re.fullmatch(r"\d+\.\d+\.\d+\.\d+", keys["version"][0])
    assert PLATFORMS <= keys.keys()
    for platform in PLATFORMS:
        asset, digest = keys[platform]
        assert asset == f"pdfium-{platform}.tgz"
        assert re.fullmatch(r"[0-9a-f]{64}", digest), platform


def archive(files: dict[str, bytes]) -> bytes:
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w:gz") as tar:
        for name, data in files.items():
            info = tarfile.TarInfo(name)
            info.size = len(data)
            tar.addfile(info, io.BytesIO(data))
    return buffer.getvalue()


@pytest.fixture
def tree(tmp_path: Path):
    """A copy of the script beside a pin that points at a local mirror."""
    (tmp_path / "scripts").mkdir()
    shutil.copy(SCRIPT, tmp_path / "scripts" / "fetch-pdfium.sh")
    (tmp_path / "packaging" / "pdfium").mkdir(parents=True)
    mirror = tmp_path / "mirror" / "chromium" / "1"
    mirror.mkdir(parents=True)
    payload = archive({"lib/libpdfium.so": b"not really a library", "LICENSE": b"licence"})
    (mirror / "pdfium-linux-x64.tgz").write_bytes(payload)
    pin = tmp_path / "packaging" / "pdfium" / "pin.txt"
    pin.write_text(
        "release chromium/1\nversion 1.2.3.4\n"
        f"linux-x64 pdfium-linux-x64.tgz {hashlib.sha256(payload).hexdigest()}\n",
        encoding="utf-8",
        newline="\n",
    )
    return tmp_path


def run(tree: Path, bash: str, **environment: str) -> subprocess.CompletedProcess[str]:
    env = {
        **os.environ,
        "PDFIUM_BASE_URL": (tree / "mirror").as_uri(),
        "PDFIUM_PLATFORM": "linux-x64",
        **environment,
    }
    return subprocess.run(
        [bash, (tree / "scripts" / "fetch-pdfium.sh").as_posix()],
        capture_output=True,
        encoding="utf-8",
        env=env,
        check=False,
    )


def test_a_matching_download_is_unpacked_once(tree: Path, bash: str):
    first = run(tree, bash)
    assert first.returncode == 0, first.stderr
    out = tree / "packaging" / "pdfium" / "out"
    assert (out / "lib" / "libpdfium.so").read_bytes() == b"not really a library"
    assert "unpacked" in first.stdout
    second = run(tree, bash)
    assert second.returncode == 0
    assert "already present" in second.stdout


def test_a_download_that_does_not_match_the_pin_is_refused_and_leaves_nothing(tree: Path, bash: str):
    (tree / "mirror" / "chromium" / "1" / "pdfium-linux-x64.tgz").write_bytes(archive({"lib/x": b"tampered"}))
    result = run(tree, bash)
    assert result.returncode == 1
    assert "checksum mismatch" in result.stderr
    assert not (tree / "packaging" / "pdfium" / "out").exists()


def test_a_platform_without_a_pin_entry_is_refused(tree: Path, bash: str):
    result = run(tree, bash, PDFIUM_PLATFORM="linux-riscv")
    assert result.returncode == 2
    assert "no entry for linux-riscv" in result.stderr


def test_a_missing_asset_fails_instead_of_unpacking_an_error_page(tree: Path, bash: str):
    (tree / "mirror" / "chromium" / "1" / "pdfium-linux-x64.tgz").unlink()
    result = run(tree, bash)
    assert result.returncode != 0
    assert not (tree / "packaging" / "pdfium" / "out").exists()
