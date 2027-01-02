#!/usr/bin/env python3
"""Do the programs of an earlier release still work?

    python3 scripts/compat.py          the programs of the last release
    python3 scripts/compat.py v0.1.0   those of this tag or commit

Runs tests/run and examples of that release with the `hsn` of today, and compares what they
print. A program that may be different is in tests/changed.txt with the reason, which
CHANGELOG.md has to mention too.
"""
import io, os, subprocess, sys, tarfile, tempfile
from concurrent.futures import ThreadPoolExecutor

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
HSN = os.environ.get("HSN") or os.path.join(ROOT, "target", "debug", "hsn")


def git(*args):
    return subprocess.run(["git", "-C", ROOT, *args], capture_output=True)


def main():
    rev = sys.argv[1] if len(sys.argv) > 1 else git("describe", "--tags", "--abbrev=0", "--match", "v*").stdout.decode().strip()
    if not rev:
        return print("there is no release to compare with yet")
    old = git("archive", rev, "tests/run", "examples")
    if old.returncode:
        sys.exit(old.stderr.decode())
    with open(os.path.join(ROOT, "tests", "changed.txt")) as f:
        changed = {line.split(":")[0].strip() for line in f if line.strip() and not line.startswith("#")}
    with tempfile.TemporaryDirectory() as tmp:
        tarfile.open(fileobj=io.BytesIO(old.stdout)).extractall(tmp, filter="data")
        files = sorted(
            os.path.relpath(os.path.join(d, f), tmp) for d, _, names in os.walk(tmp) for f in names
            if f.endswith(".hsn") and os.path.exists(os.path.join(d, f[:-4] + ".out")))

        def run(f):
            r = subprocess.run([HSN, "run", f], cwd=tmp, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, encoding="utf-8")
            with open(os.path.join(tmp, f[:-4] + ".out"), encoding="utf-8") as want:
                return f, r.returncode == 0 and r.stdout == want.read(), r.stdout

        with ThreadPoolExecutor(4) as pool:
            wrong = [(f, out) for f, ok, out in pool.map(run, files) if not ok and f not in changed]
    for f, out in wrong:
        print(f"{f} does something else than in {rev}:\n{out}\n")
    print(f"{len(files) - len(wrong)} of {len(files)} programs of {rev} do the same")
    sys.exit(bool(wrong))


main()
