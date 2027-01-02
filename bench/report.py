#!/usr/bin/env python3
"""Puts the results of run.py in the tables of docs/BENCHMARKS.md and the website."""
import json, os, re

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
R = json.load(open(os.path.join(ROOT, "target/bench/results.json")))
LANGS = [("hesson", "Hesson"), ("crystal", "Crystal"), ("go", "Go"), ("yjit", "Ruby with YJIT"), ("ruby", "Ruby")]
WHAT = {
    "nbody": "Planets: calculating with floats in objects",
    "sieve": "Primes up to 50 million: one large list",
    "shapes": "Areas of 3,000 shapes: calling methods of subclasses",
    "blocks": "`map`, `select`, `reject` and `sum`",
    "trees": "Trees: making and freeing many objects",
    "sort": "Sorting a million people by age and by name",
    "words": "Counting words in 300,000 lines",
    "regex": "Regular expressions over the same text",
    "json": "Reading and writing 300,000 users as JSON",
    "queue": "Two threads that wait for each other 300,000 times",
    "hello": "Printing one line",
}


def ms(s):
    return f"{s * 1000:,.0f} ms" if s >= 0.01 else f"{s * 1000:.1f} ms"


def mb(m):
    return f"{m:,.0f} MB" if m >= 9.5 else f"{m:.1f} MB"


def table(show, langs=LANGS, tests=WHAT):
    rows = [["Test"] + [n for _, n in langs]]
    for t in tests:
        rows.append([WHAT[t]] + [show(R["tests"][t][l]) for l, _ in langs])
    return rows


def markdown(rows):
    line = lambda r: "| " + " | ".join(r) + " |"
    return "\n".join([line(rows[0]), "| --- |" + " ---: |" * (len(rows[0]) - 1)] + [line(r) for r in rows[1:]])


def html(rows):
    code = lambda c: re.sub("`(.*?)`", r"<code>\1</code>", c)
    head = "".join(f'<th scope="col">{c}</th>' for c in rows[0])
    body = "\n".join("<tr>" + "".join(f"<td>{code(c)}</td>" for c in r) + "</tr>" for r in rows[1:])
    return f"<thead><tr>{head}</tr></thead>\n<tbody>\n{body}\n</tbody>"


def fill(file, parts):
    path = os.path.join(ROOT, file)
    text = open(path).read()
    for name, new in parts.items():
        text, n = re.subn(f"(<!-- {name} -->\n).*?(<!-- end -->)", lambda m: m[1] + new + "\n" + m[2], text, flags=re.S)
        assert n == 1, name
    open(path, "w").write(text)


compiled = LANGS[:3]
c = R["compile"]
builds = [["", "Hesson", "Crystal", "Go"],
          ["Debug build after a change", ms(c["hesson-debug"]), ms(c["crystal-debug"]), ms(c["go-release"])],
          ["Optimised build after a change", ms(c["hesson-release"]), ms(c["crystal-release"]), "the same"]]
v = R["versions"]
fill("docs/BENCHMARKS.md", {
    "time": markdown(table(lambda r: ms(r["seconds"]))),
    "memory": markdown(table(lambda r: mb(r["memory"]))),
    "processor": markdown(table(lambda r: ms(r["cpu"]), compiled, ["trees", "blocks", "words", "sort", "json"])),
    "size": markdown(table(lambda r: f"{r['size'] / 1e6:.1f} MB", compiled, ["hello", "json", "regex"])),
    "build": markdown(builds),
    "versions": "\n".join(f"- {x}" for x in v.values()),
})
short = [t for t in WHAT if t != "hello"]
fill("site/index.html", {"speed": html(table(lambda r: ms(r["seconds"]), LANGS[:4], short))})
