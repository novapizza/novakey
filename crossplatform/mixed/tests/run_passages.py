"""Type two long mixed passages through the app's key handling and score them.

  cargo build --release -p jpk-compose --example type_lines
  python tests/run_passages.py [--show] [--update]

Passages: tests/passages/{en_ja,vi_ja}.txt (format described in each file).
Each is typed sentence by sentence and as whole paragraphs, where the
200-character auto-commit cuts in. Vietnamese is typed in Telex, VNI and
without marks. Counts are words (or spaces, symbols) that come out exactly as
expected. Fails when a count is below tests/passages/baseline.json;
--update accepts the current counts, --show lists every miss.
"""
import difflib
import json
import os
import re
import subprocess
import sys
import unicodedata
from concurrent.futures import ThreadPoolExecutor

sys.dont_write_bytecode = True
from vi_make_mixed import plain, telex  # noqa: E402

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TARGET = os.path.join(os.path.dirname(ROOT), "target")  # the workspace's
EXE = os.path.join(TARGET, "release", "examples", "type_lines.exe" if os.name == "nt" else "type_lines")
DIR = os.path.join(ROOT, "tests", "passages")
BASELINE = os.path.join(DIR, "baseline.json")
KINDS = {"V": "vietnamese", "J": "japanese", "E": "english", "R": "kept_romaji", "S": "spaces", "P": "symbols"}
# Japanese and ASCII punctuation count as the same symbol.
PUNCT = str.maketrans({"。": ".", "、": ",", "！": "!", "？": "?", "・": "/", "〜": "~", "ー": "-"})
TOKEN = re.compile(r"\{[^}]*\}|~[^~\s]+~|[«»]|\s+|[^\W_]+(?:'[a-z]+)?|.")
VNI = {"\u0301": "1", "\u0300": "2", "\u0309": "3", "\u0303": "4", "\u0323": "5", "\u0302": "6", "\u0306": "8", "\u031b": "7"}


def vni(word):
    out, tone = "", ""
    for ch in word:
        if ch in "đĐ":
            out += "d9" if ch == "đ" else "D9"
            continue
        d = unicodedata.normalize("NFD", ch)
        out += d[0]
        for m in d[1:]:
            if VNI[m] in "12345":
                tone = VNI[m]
            else:
                out += VNI[m]
    return out + tone


STYLES = {"en_ja": {"en": None}, "vi_ja": {"telex": telex, "vni": vni, "plain": plain}}


def parse(line, passage, style):
    """[(keys, expected, kind)]"""
    typed = STYLES[passage][style]
    toks, english = [], typed is None
    for t in TOKEN.findall(unicodedata.normalize("NFC", line)):
        if t in "«»":
            english = typed is None or t == "«"
        elif t[0] == "{":
            keys, want = t[1:-1].split("|")
            toks.append((keys, want, "J"))
        elif t[0] == "~" and len(t) > 1:
            toks.append((t[1:-1], t[1:-1], "R"))
        elif t.isspace():
            toks.append((" ", " ", "S"))
        elif not t[0].isalnum():
            toks.append((t, t, "P"))
        elif english or t[0].isdigit():
            toks.append((t, t, "E"))
        else:
            toks.append((typed(t), plain(t) if style == "plain" else t, "V"))
    return toks


def score(toks, got):
    """[(kind, expected, ok, output there)]"""
    want = "".join(w for _, w, _ in toks)
    at = {}
    for a, b, n in difflib.SequenceMatcher(None, want.translate(PUNCT), got.translate(PUNCT), autojunk=False).get_matching_blocks():
        at.update((a + k, b + k) for k in range(n))
    rows, pos = [], 0
    for _, w, kind in toks:
        end = pos + len(w)
        ix = [at.get(i) for i in range(pos, end)]
        left = next((at[i] + 1 for i in range(pos - 1, -1, -1) if i in at), 0)
        right = next((at[i] for i in range(end, len(want)) if i in at), len(got))
        there = got[left:right]
        ok = None not in ix and ix[-1] - ix[0] == end - pos - 1
        if ok and kind not in "SP":  # no extra letters glued to the word
            ok = not re.search(r"\w", there.translate(PUNCT).replace(w.translate(PUNCT), "", 1))
        rows.append((kind, w, ok, there))
        pos = end
    return rows


def run(job):
    passage, style, mode = job
    with open(os.path.join(DIR, passage + ".txt"), encoding="utf-8") as f:
        lines = [l.rstrip("\n") for l in f if l.strip() and not l.startswith("#")]
    if mode == "sentence":
        units = [l for l in lines if l != "@"]
    else:
        units = [" ".join(p.strip().split("\n")) for p in "\n".join(lines).split("\n@\n")]
    parsed = [parse(u, passage, style) for u in units]
    keys = "".join("".join(k for k, _, _ in t) + "\n" for t in parsed)
    p = subprocess.run([EXE, passage[:2]], input=keys, capture_output=True, encoding="utf-8", check=True)
    outs = [unicodedata.normalize("NFC", o) for o in p.stdout.split("\n")[:-1]]
    assert len(outs) == len(parsed), (len(outs), len(parsed))
    counts, misses = {}, []
    for i, (toks, got) in enumerate(zip(parsed, outs), 1):
        for kind, w, ok, there in score(toks, got):
            c = counts.setdefault(KINDS[kind], [0, 0])
            c[0] += ok
            c[1] += 1
            if not ok:
                misses.append(f"{i} {KINDS[kind]}: {w!r} -> {there!r}")
    return f"{passage}/{style}/{mode}", counts, misses


def main():
    sys.stdout.reconfigure(encoding="utf-8")
    jobs = [(p, s, m) for p in STYLES for s in STYLES[p] for m in ("sentence", "paragraph")]
    with ThreadPoolExecutor(4) as pool:
        results = list(pool.map(run, jobs))
    base = {}
    if os.path.exists(BASELINE):
        with open(BASELINE, encoding="utf-8") as f:
            base = json.load(f)
    worse = []
    for name, counts, misses in results:
        print(f"{name:<24}" + "  ".join(f"{k} {a}/{b}" for k, (a, b) in counts.items()))
        if "--show" in sys.argv:
            print("".join(f"    {m}\n" for m in misses), end="")
        for k, (a, _) in counts.items():
            if a < base.get(name, {}).get(k, 0):
                worse.append(f"{name} {k}: {a}, was {base[name][k]}")
    if "--update" in sys.argv:
        with open(BASELINE, "w", encoding="utf-8", newline="\n") as f:
            json.dump({n: {k: a for k, (a, _) in c.items()} for n, c, _ in results}, f, indent=1)
            f.write("\n")
        print("wrote", BASELINE)
        return 0
    for w in worse:
        print("WORSE", w)
    return 1 if worse else 0


if __name__ == "__main__":
    sys.exit(main())
