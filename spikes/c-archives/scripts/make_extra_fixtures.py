"""Create the small fixtures the Rust generators cannot.

    python3 -I make_extra_fixtures.py <fixtures-dir>

Run `fetch_rar_samples.py <fixtures-dir>/rar` first. Writes into the same
directory:

* `nested-rar.zip`: a ZIP holding a stored RAR 5 sample, for ZIP→RAR;
* `encrypted/*.zip`, `encrypted/*.7z`: one small member encrypted with
  ZipCrypto, WinZip AES-256, 7z AES-256 with plain headers and with
  encrypted headers (needs the 7-Zip command line, `7zz`, `7z` or `7za`).

and prints a JSON manifest (file, bytes, sha256) of what it made. The password
is `secret`; nothing here is a credential.
"""

import hashlib
import json
import shutil
import subprocess
import sys
import tempfile
import zipfile
from pathlib import Path

SAMPLE = "test_read_format_rar5_multiple_files_solid.rar"
PASSWORD = "secret"
# name, 7-Zip switches
ENCRYPTED = [
    ("zipcrypto.zip", ["-tzip", "-mem=ZipCrypto"]),
    ("aes256.zip", ["-tzip", "-mem=AES256"]),
    ("data.7z", ["-t7z", "-mhe=off"]),
    ("headers.7z", ["-t7z", "-mhe=on"]),
]


def find_7z() -> str:
    for name in ("7zz", "7z", "7za"):
        if shutil.which(name):
            return name
    raise SystemExit("no 7-Zip command line found (7zz, 7z or 7za)")


def describe(path: Path) -> dict:
    data = path.read_bytes()
    return {"file": str(path.name), "bytes": len(data), "sha256": hashlib.sha256(data).hexdigest()}


def main(argv: list[str]) -> int:
    if len(argv) != 2:
        print(__doc__, file=sys.stderr)
        return 2
    root = Path(argv[1])
    sample = root / "rar" / SAMPLE
    if not sample.is_file():
        raise SystemExit(f"{sample} is missing: run fetch_rar_samples.py first")
    made = []
    nested = root / "nested-rar.zip"
    with zipfile.ZipFile(nested, "w", zipfile.ZIP_STORED) as archive:
        archive.writestr("cover.jpg", b"x" * 1000)
        archive.write(sample, "volumes/vol1.rar")
    made.append(describe(nested))

    tool = find_7z()
    out = root / "encrypted"
    out.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory() as scratch:
        member = Path(scratch) / "page.jpg"
        member.write_bytes(bytes((n * 7 + 3) % 251 for n in range(30_000)))
        for name, switches in ENCRYPTED:
            target = out / name
            target.unlink(missing_ok=True)
            subprocess.run(
                [tool, "a", "-bd", "-y", f"-p{PASSWORD}", *switches, str(target), member.name],
                cwd=scratch,
                check=True,
                stdout=subprocess.DEVNULL,
            )
            made.append(describe(target))
    print(json.dumps(made, indent=1))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
