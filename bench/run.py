#!/usr/bin/env python3
"""Measures the programs in this directory in Hesson, Ruby, Crystal and Go.

    python3 bench/run.py            everything; takes some minutes
    python3 bench/run.py words json only these
    python3 bench/run.py --check    only whether all languages print the same, on small input

Writes target/bench/results.json, which report.py turns into the tables of docs/BENCHMARKS.md.
"""
import json, os, random, shutil, statistics, subprocess, sys, time
from concurrent.futures import ThreadPoolExecutor

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
OUT = os.path.join(ROOT, "target", "bench")
BREW = "/opt/homebrew/opt/ruby/bin/ruby"
RUBY = os.environ.get("RUBY") or (BREW if os.path.exists(BREW) else "ruby")
HSN = os.environ.get("HSN") or os.path.join(ROOT, "target", "release", "hsn")

# Name: input for the measurement, and for --check
TESTS = {
    "hello": ("", ""),
    "nbody": ("3000000", "1000"),
    "sieve": ("50000000", "10000"),
    "trees": ("20", "8"),
    "shapes": ("50000", "200"),
    "blocks": ("100000", "100"),
    "words": ("words.txt", "words-small.txt"),
    "sort": ("1000000", "1000"),
    "json": ("users.json", "users-small.json"),
    "regex": ("words.txt", "words-small.txt"),
    "queue": ("300000", "1000"),
}
LANGUAGES = ["hesson", "crystal", "go", "ruby", "yjit"]
END = {"hesson": "hsn", "crystal": "cr", "go": "go", "ruby": "rb", "yjit": "rb"}


def inputs():
    """The same files every time."""
    r = random.Random(1)
    parts = ["an", "ber", "cor", "del", "ing", "fa", "gri", "ho", "in", "ka", "lo", "mu", "no", "pi", "ra", "sto", "tu", "ver"]
    words = ["".join(r.choice(parts) for _ in range(r.randint(1, 4))) for _ in range(20000)]
    words += [w.capitalize() for w in words[:2000]]
    for name, lines in [("words.txt", 300_000), ("words-small.txt", 300)]:
        with open(os.path.join(OUT, name), "w") as f:
            for i in range(lines):
                line = " ".join(words[int(len(words) * r.random() ** 3)] for _ in range(10))
                f.write(line + (f" {r.choice(words)}@{r.choice(words)}.org\n" if i % 10 == 0 else "\n"))
    for name, n in [("users.json", 300_000), ("users-small.json", 300)]:
        users = [{"id": i, "name": r.choice(words), "email": f"{r.choice(words)}@example.org", "active": r.random() < 0.5,
                  "scores": [r.randint(0, 1000) for _ in range(5)]} for i in range(n)]
        with open(os.path.join(OUT, name), "w") as f:
            json.dump(users, f)


def build(lang, source, to, release=True):
    return {
        "hesson": [HSN, "build"] + (["--release"] if release else []) + ["-o", to, source],
        "crystal": ["crystal", "build"] + (["--release"] if release else []) + ["-o", to, source],
        "go": ["go", "build", "-o", to, source],
    }.get(lang)


def command(lang, test, arg):
    path = os.path.join(HERE, test, test)
    args = [os.path.join(OUT, arg) if "." in arg else arg] if arg else []
    if lang == "ruby":
        return [RUBY, "--disable-yjit", path + ".rb"] + args
    if lang == "yjit":
        return [RUBY, "--yjit", path + ".rb"] + args
    return [os.path.join(OUT, f"{test}-{lang}")] + args


def quiet(c):
    r = subprocess.run(c, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    if r.returncode:
        sys.exit(f"{' '.join(c)}\n{r.stdout}")
    return r.stdout


def measure(c):
    """Seconds, seconds of processor time, and megabytes at the most."""
    start = time.perf_counter()
    p = subprocess.Popen(c, stdout=subprocess.DEVNULL)
    _, status, u = os.wait4(p.pid, 0)
    took = time.perf_counter() - start
    p.returncode = status
    if status:
        sys.exit(f"{' '.join(c)} failed")
    return took, u.ru_utime + u.ru_stime, u.ru_maxrss / (1 << 20 if sys.platform == "darwin" else 1 << 10)


def compiling(tests):
    """The time to build again after a change, the way one does all day."""
    out = {}
    extra = {"hesson": 'puts "change {}"\n', "crystal": 'puts "change {}"\n', "go": "\nfunc init() {{ println({}) }}\n"}
    for lang in ["hesson", "crystal", "go"]:
        for release in [False, True]:
            if lang == "go" and not release:
                continue
            took = []
            for t in tests:
                d = os.path.join(OUT, "change", t)
                os.makedirs(d, exist_ok=True)
                file = os.path.join(d, f"{t}.{END[lang]}")
                text = open(os.path.join(HERE, t, f"{t}.{END[lang]}")).read()
                each = []
                for i in range(4):
                    with open(file, "w") as f:
                        f.write(text + extra[lang].format(i * 1000 + int(time.time()) % 1000))
                    start = time.perf_counter()
                    quiet(build(lang, file, os.path.join(d, lang), release))
                    each.append(time.perf_counter() - start)
                # The first one also fills the cache
                took.append(statistics.median(each[1:]))
            out[f"{lang}-{'release' if release else 'debug'}"] = statistics.median(took)
    return out


def main():
    args = sys.argv[1:]
    check = "--check" in args
    tests = [a for a in args if a in TESTS] or list(TESTS)
    os.makedirs(OUT, exist_ok=True)
    os.chdir(OUT)
    inputs()
    langs = [l for l in LANGUAGES if shutil.which({"hesson": HSN, "crystal": "crystal", "go": "go"}.get(l, RUBY))]
    builds = [build(l, os.path.join(HERE, t, f"{t}.{END[l]}"), os.path.join(OUT, f"{t}-{l}")) for t in tests for l in langs]
    with ThreadPoolExecutor(4) as pool:
        list(pool.map(quiet, filter(None, builds)))
    small = {t: {l: quiet(command(l, t, TESTS[t][1])) for l in langs} for t in tests}
    for t, all in small.items():
        if len(set(all.values())) > 1:
            sys.exit(f"{t}: not the same output: {all}")
    if check:
        return print(f"{len(tests)} programs give the same output in {', '.join(langs)}")
    results = {t: {} for t in tests}
    for t in tests:
        for l in langs:
            c = command(l, t, TESTS[t][0])
            runs = [measure(c)]
            # Short ones differ more from run to run
            while len(runs) < (20 if runs[0][0] < 0.1 else 7 if runs[0][0] < 2 else 3):
                runs.append(measure(c))
            size = os.path.getsize(c[0]) if l in ("hesson", "crystal", "go") else None
            results[t][l] = {"seconds": statistics.median(r[0] for r in runs), "best": min(r[0] for r in runs),
                             "cpu": statistics.median(r[1] for r in runs), "memory": statistics.median(r[2] for r in runs), "size": size}
            print(f"{t:8}{l:9}" + "  ".join(f"{k} {v:.3f}" for k, v in results[t][l].items() if v), flush=True)
    path = os.path.join(OUT, "results.json")
    old = json.load(open(path)) if os.path.exists(path) and len(tests) < len(TESTS) else {"tests": {}}
    old["tests"].update(results)
    if len(tests) == len(TESTS):
        old["compile"] = compiling(tests)
        print(old["compile"])
        line = lambda *c: subprocess.run(c, capture_output=True, text=True).stdout.splitlines()[0]
        old["versions"] = {"hesson": line(HSN, "version"), "rust": line("rustc", "--version"), "crystal": line("crystal", "--version"),
                           "go": line("go", "version"), "ruby": line(RUBY, "--version")}
    json.dump(old, open(path, "w"), indent=1)


main()
