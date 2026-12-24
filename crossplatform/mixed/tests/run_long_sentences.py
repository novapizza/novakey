"""Self-test: run tests/long_sentences.tsv through `jpk convert`, write data/reports/long_sentences.csv.

Usage (from the project root):  python tests/run_long_sentences.py [out.csv]   (JPK_BIN=path to use another binary)
"""
import csv
import os
import re
import subprocess
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TARGET = os.path.join(os.path.dirname(ROOT), "target")  # the workspace's
JPK = os.environ.get("JPK_BIN") or os.path.join(TARGET, "release", "jpk.exe" if os.name == "nt" else "jpk")
SRC = os.path.join(ROOT, "tests", "long_sentences.tsv")
OUT = sys.argv[1] if len(sys.argv) > 1 else os.path.join(ROOT, "data", "reports", "long_sentences.csv")

SEG_RE = re.compile(r"^\s*(\d+)([ ?])(\S+)\s+(En|Ja|\S+)\s+(-?\d+)\s+(\S+)\s+(.*)$")


def convert(text):
    p = subprocess.run([JPK, "convert", text], cwd=ROOT, capture_output=True,
                       text=True, encoding="utf-8")
    lines = [l for l in p.stdout.splitlines() if not l.startswith("loaded ")]
    result = lines[0] if lines else ""
    unsure = next((l[len("unsure: "):] for l in lines if l.startswith("unsure: ")), "")
    segs = []
    for l in lines:
        m = SEG_RE.match(l)
        if m:
            _, flag, typed, kind, cost, out, cands = m.groups()
            alts = [c.split(":", 1)[1] for c in cands.split() if ":" in c][:4]
            segs.append({"typed": typed, "kind": kind, "out": out,
                         "unsure": flag == "?", "alts": alts})
    return result, unsure, segs


def english_missing(got, phrases):
    """English phrases from the expected text that do not appear in the output."""
    g = got.replace(" ", "").lower()
    return [p for p in phrases if p.replace(" ", "").lower() not in g]


def main():
    rows = []
    with open(SRC, encoding="utf-8") as f:
        for line in f:
            if not line.strip() or line.startswith("#"):
                continue
            sid, nospace, spaced, expected, phrases, traps = line.rstrip("\n").split("\t")
            phrases = [p for p in phrases.split("|") if p]
            for mode, inp in (("nospace", nospace), ("spaced", spaced)):
                got, unsure, segs = convert(inp)
                miss = english_missing(got, phrases)
                rows.append({
                    "id": sid,
                    "mode": mode,
                    "input": inp,
                    "expected": expected,
                    "got": got,
                    "exact_match": "YES" if got == expected else "NO",
                    "exact_ignoring_spaces": "YES" if got.replace(" ", "") == expected.replace(" ", "") else "NO",
                    "english_kept": "YES" if not miss else "NO",
                    "english_missing": " | ".join(miss),
                    "trap_words": traps,
                    "unsure_view": unsure,
                    "segments": "  ".join(
                        f"{s['typed']}→{s['out']}[{s['kind']}{'?' if s['unsure'] else ''}]" for s in segs),
                    "wrong_lang_segments": "  ".join(
                        f"{s['typed']}→{s['out']} (alts: {', '.join(s['alts'])})"
                        for s in segs if s["kind"] == "Ja" and re.fullmatch(r"[a-z]+", s["typed"])
                        and s["typed"] in {w for p in phrases for w in p.lower().split()}),
                    "review_notes": "",
                })
    os.makedirs(os.path.dirname(OUT), exist_ok=True)
    with open(OUT, "w", encoding="utf-8-sig", newline="") as f:  # BOM so Excel shows Japanese
        w = csv.DictWriter(f, fieldnames=list(rows[0].keys()))
        w.writeheader()
        w.writerows(rows)

    n = len(rows)
    for key in ("exact_match", "exact_ignoring_spaces", "english_kept"):
        print(f"{key}: {sum(r[key] == 'YES' for r in rows)}/{n}")
    for r in rows:
        print(f"{r['id']:>2} {r['mode']:<7} {r['exact_ignoring_spaces']:<3} {r['got']}")
    print("wrote", OUT)


if __name__ == "__main__":
    sys.exit(main())
