"""Time the 7-Zip command line on the members the Rust backends read.

    python3 -I reference_7z.py <fixtures-dir> > 7zip-reference.json

For each solid fixture it extracts the farthest member alone and the ten
members ending there in one call (`7z e -so`, output discarded by the pipe),
recording wall time and the child's peak resident memory, then runs `7z t`
on every RAR sample. Member indexes match the harness's 95 % depth.
"""

import glob
import json
import resource
import subprocess
import sys

FIXTURES = [
    ("solid-1g.7z", 388),
    ("solid-1g-blocks.7z", 388),
    ("solid-128m-noise.7z", 48),
    ("solid-128m-jpeglike.7z", 48),
]
# One child per measurement so ru_maxrss covers only it.
CHILD = (
    "import json,resource,subprocess,sys,time;"
    "s=time.perf_counter();p=subprocess.run(sys.argv[1:],stdout=subprocess.PIPE,stderr=subprocess.PIPE);"
    "w=time.perf_counter()-s;"
    "print(json.dumps({'wall_s':w,'exit':p.returncode,'bytes_out':len(p.stdout),"
    "'max_rss_kib':resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss}))"
)


def measure(args: list[str]) -> dict:
    out = subprocess.run([sys.executable, "-I", "-c", CHILD, *args], stdout=subprocess.PIPE, check=True).stdout
    return json.loads(out)


def main(argv: list[str]) -> int:
    if len(argv) != 2:
        print(__doc__, file=sys.stderr)
        return 2
    fixtures = argv[1]
    banner = subprocess.run(["7z"], stdout=subprocess.PIPE, check=True).stdout.decode().splitlines()[1].strip()
    report = {"tool": banner, "runs": [], "rar_test": []}
    for fixture, far in FIXTURES:
        path = f"{fixtures}/{fixture}"
        ten = [f"p/{n:05d}.jpg" for n in range(far - 9, far + 1)]
        for label, names in [("farthest alone", ten[-1:]), ("ten nearby, one call", ten)]:
            report["runs"].append({"fixture": fixture, "case": label, **measure(["7z", "e", "-so", "-bd", path, *names])})
        report["runs"].append({"fixture": fixture, "case": "list", **measure(["7z", "l", "-bd", path])})
    for path in sorted(glob.glob(f"{fixtures}/rar/*.rar")):
        proc = subprocess.run(["7z", "t", "-bd", "-pwrong", path], stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        tail = proc.stdout.decode(errors="replace").strip().splitlines()[-3:]
        report["rar_test"].append({"file": path.rsplit("/", 1)[1], "exit": proc.returncode, "tail": tail})
    print(json.dumps(report, indent=1))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
