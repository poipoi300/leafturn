"""Fetch the small RAR test vectors from libarchive's test suite.

Creating RAR needs the proprietary `rar`, so the spike reads RAR only through
samples someone else may redistribute. libarchive's repository is BSD-2-Clause
and ships a few dozen tiny RAR 4 and RAR 5 files, uuencoded, in its test
directory. They are downloaded, decoded and hashed here, never committed.

    python3 -I fetch_rar_samples.py <output-dir>
"""

import binascii
import hashlib
import json
import sys
import urllib.request
from pathlib import Path

TAG = "v3.8.1"
BASE = f"https://raw.githubusercontent.com/libarchive/libarchive/{TAG}/libarchive/test/"
# name -> what the sample exercises
SAMPLES = {
    "test_read_format_rar": "RAR 4, compressed",
    "test_read_format_rar_unicode": "RAR 4, Unicode names",
    "test_read_format_rar_windows": "RAR 4, Windows-made",
    "test_read_format_rar_noeof": "RAR 4, no end-of-archive block",
    "test_read_format_rar5_stored": "RAR 5, stored",
    "test_read_format_rar5_compressed": "RAR 5, compressed",
    "test_read_format_rar5_multiple_files": "RAR 5, several files",
    "test_read_format_rar5_multiple_files_solid": "RAR 5, solid, several files",
    "test_read_format_rar5_solid": "RAR 5, solid",
    "test_read_format_rar5_stored_manyfiles": "RAR 5, many stored files",
    "test_read_format_rar5_unicode": "RAR 5, Unicode names",
    "test_read_format_rar5_blake2": "RAR 5, BLAKE2 checksums",
    "test_read_format_rar5_encrypted": "RAR 5, encrypted data",
    "test_read_format_rar5_encrypted_filenames": "RAR 5, encrypted names",
    "test_read_format_rar4_encrypted": "RAR 4, encrypted data",
    "test_read_format_rar4_solid_encrypted": "RAR 4, solid and encrypted",
}


def decode_uu(text: str) -> tuple[str, bytes]:
    """Decode a classic uuencoded file; returns the stored name and the bytes."""
    lines = text.splitlines()
    header = lines[0].split(maxsplit=2)
    if header[0] != "begin":
        raise ValueError("not a uuencoded file")
    body = bytearray()
    for line in lines[1:]:
        if line == "end":
            break
        if line.strip() in ("", "`"):
            continue
        body += binascii.a2b_uu(line)
    return header[2], bytes(body)


def main(argv: list[str]) -> int:
    if len(argv) != 2:
        print(__doc__, file=sys.stderr)
        return 2
    out = Path(argv[1])
    out.mkdir(parents=True, exist_ok=True)
    manifest = []
    for name, meaning in SAMPLES.items():
        with urllib.request.urlopen(f"{BASE}{name}.rar.uu", timeout=60) as response:
            stored, data = decode_uu(response.read().decode("ascii"))
        target = out / f"{name}.rar"
        target.write_bytes(data)
        manifest.append(
            {
                "file": target.name,
                "stored_name": stored,
                "bytes": len(data),
                "sha256": hashlib.sha256(data).hexdigest(),
                "meaning": meaning,
                "source": f"{BASE}{name}.rar.uu",
            }
        )
    (out / "rar-samples.manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")
    print(f"fetched {len(manifest)} samples into {out}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
