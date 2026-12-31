"""VN + JP evaluation: wrong words per typing style, and Japanese regressions.

  python tests/vi_eval.py [--quiet] [--show N]

Vietnamese sets (tests/vi/{telex,vni,plain}.tsv): every word of the expected
sentence is compared with the output. A word is
  wrong    its output differs (usually it became Japanese),
  name     a capitalised word after the first that isn't a Vietnamese word
           (Tanaka, Yokohama): the test keeps it as typed, but a VN + JP
           user may want 田中, so it is counted apart.
Japanese sets run in VN + JP mode and in EN + JA mode: the difference in
exact sentences is what adding Vietnamese costs Japanese. "VN marks" counts
VN + JP outputs with a Vietnamese-marked letter: a Japanese token read as a
marked Vietnamese syllable (masu -> máu). tests/vi/spaced_ja_wa.tsv types
the particle は as "wa": VN + JP offers は alongside わ after a space.
Both spaced sets derive from exact EN + JA conversions, not a fresh holdout.

Tuning: JPK_VI_* environment variables pass through to the engine.
"""
import difflib
import os
import re
import subprocess
import sys

sys.dont_write_bytecode = True
from vi_make_mixed import respell  # noqa: E402

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TARGET = os.path.join(os.path.dirname(ROOT), "target")  # the workspace's
EXE = os.path.join(TARGET, "release", "jpk.exe" if os.name == "nt" else "jpk")
# Pure Japanese sets only: the other tests/*.tsv mix English, which VN + JP
# does not have.
JA_SETS = ["holdout_romaji", "spaced_japanese", "vi/spaced_ja", "vi/spaced_ja_wa"]


def dump(tsv, pair):
    env = dict(os.environ)
    env["JPK_USER"] = os.path.join(TARGET, "no_user.tsv")
    if pair == "vi":
        env["JPK_PAIR"] = "vi"
    else:
        env.pop("JPK_PAIR", None)
    out = os.path.join(TARGET, f"vi_eval_{pair}_{os.path.basename(tsv)}")
    subprocess.run([EXE, "eval", tsv, "--dump", out], cwd=ROOT, capture_output=True, env=env, check=True)
    rows = []
    with open(out, encoding="utf-8") as f:
        for line in f:
            got, want, inp = line.rstrip("\n").split("\t")
            rows.append((got, respell(want), inp))
    return rows


WORD = re.compile(r"\S+")


def is_name(w, i):
    core = w.strip(".,?!")
    return i > 0 and core[:1].isupper() and core.isascii() and core.isalpha()


def vi_words(rows):
    total = wrong = names = 0
    examples = []
    for got, want, inp in rows:
        gw, ww = WORD.findall(got), WORD.findall(want)
        sm = difflib.SequenceMatcher(a=ww, b=gw, autojunk=False)
        ok = [False] * len(ww)
        for a, b, n in sm.get_matching_blocks():
            for k in range(n):
                ok[a + k] = True
        for i, w in enumerate(ww):
            total += 1
            if ok[i]:
                continue
            if is_name(w, i):
                names += 1
            else:
                wrong += 1
                examples.append((w, inp, got))
    return total, wrong, names, examples


def main():
    sys.stdout.reconfigure(encoding="utf-8")
    show = int(sys.argv[sys.argv.index("--show") + 1]) if "--show" in sys.argv else 0
    print(f"{'Vietnamese set':<16}{'words':>7}{'wrong':>8}{'rate':>8}{'names':>7}{'sent exact':>12}")
    allex = []
    for style in ("telex", "vni", "plain", "mixed_telex", "mixed_plain"):
        rows = dump(f"tests/vi/{style}.tsv", "vi")
        total, wrong, names, ex = vi_words(rows)
        exact = sum(g == w for g, w, _ in rows)
        print(f"{style:<16}{total:>7}{wrong:>8}{100 * wrong / total:>7.2f}%{names:>7}{100 * exact / len(rows):>11.1f}%")
        allex += [(style,) + e for e in ex]
    # A Latin letter with a Vietnamese mark in Japanese output: a token was
    # read as a marked Vietnamese syllable (masu -> máu, wa -> ưa).
    vi_mark = re.compile(r"[à-ỹÀ-Ỹđ]")
    print(f"\n{'Japanese set':<20}{'EN+JA':>8}{'VN+JP':>8}{'lost':>6}{'VN marks':>10}")
    lost_all = 0
    for s in JA_SETS:
        en = dump(f"tests/{s}.tsv", "en")
        vi = dump(f"tests/{s}.tsv", "vi")
        e = sum(g == w for g, w, _ in en)
        v = sum(g == w for g, w, _ in vi)
        lost = sum(1 for a, b in zip(en, vi) if a[0] == a[1] and b[0] != b[1])
        lost_all += lost
        leak = sum(1 for g, _, _ in vi if vi_mark.search(g))
        print(f"{s:<20}{e:>8}{v:>8}{lost:>6}{leak:>10}   (of {len(en)})")
        if show:
            for a, b in zip(en, vi):
                if a[0] == a[1] and b[0] != b[1]:
                    allex.append(("JA " + s, b[1], b[2], b[0]))
    if show:
        print("\nExamples:")
        for e in allex[:show]:
            print("  " + " | ".join(e))


if __name__ == "__main__":
    main()
