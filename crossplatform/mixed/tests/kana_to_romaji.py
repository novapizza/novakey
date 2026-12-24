"""Convert data/holdout.tsv (kana input) to romaji input -> tests/holdout_romaji.tsv.

The held-out set is typed as kana, so it never exercises romaji ambiguity
(の vs "no", と vs "to"). This makes a romaji copy for regression checks.
Lines with characters we cannot type as romaji are skipped.
"""
import os, sys
ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
B = {}
rows = """あ a い i う u え e お o
か ka き ki く ku け ke こ ko さ sa し shi す su せ se そ so
た ta ち chi つ tsu て te と to な na に ni ぬ nu ね ne の no
は ha ひ hi ふ fu へ he ほ ho ま ma み mi む mu め me も mo
や ya ゆ yu よ yo ら ra り ri る ru れ re ろ ro わ wa を wo
が ga ぎ gi ぐ gu げ ge ご go ざ za じ ji ず zu ぜ ze ぞ zo
だ da ぢ di づ du で de ど do ば ba び bi ぶ bu べ be ぼ bo
ぱ pa ぴ pi ぷ pu ぺ pe ぽ po ゔ vu
ぁ xa ぃ xi ぅ xu ぇ xe ぉ xo ゃ xya ゅ xyu ょ xyo ゎ xwa
ー - 。 . 、 , ？ ? ！ !""".split()
for i in range(0, len(rows), 2):
    B[rows[i]] = rows[i + 1]
YOON = {"ゃ": "a", "ゅ": "u", "ょ": "o"}


def to_romaji(s):
    s = "".join(chr(ord(c) - 0x60) if "ァ" <= c <= "ヶ" else c for c in s)  # katakana -> hiragana
    out, i = [], 0
    while i < len(s):
        c = s[i]
        nx = s[i + 1] if i + 1 < len(s) else ""
        if c == "ん":
            follow = (to_romaji(s[i + 1:i + 3]) or "?")[:1] if nx else ""
            out.append("nn" if (not nx or follow in "aiueoyn") else "n")
            i += 1
            continue
        if c == "っ":
            r = to_romaji(s[i + 1:i + 3]) if nx else ""
            out.append(r[0] if r and r[0].isalpha() and r[0] not in "aiueon" else "xtu")
            i += 1
            continue
        if nx in YOON and c in B and B[c].endswith("i") and len(B[c]) >= 2:
            base = B[c][:-1]
            if base in ("sh", "ch", "j"):
                out.append(base + YOON[nx])
            else:
                out.append(base + "y" + YOON[nx])
            i += 2
            continue
        if c not in B:
            return None
        out.append(B[c])
        i += 1
    return "".join(out)


def main():
    src = os.path.join(ROOT, "data", "holdout.tsv")
    dst = os.path.join(ROOT, "tests", "holdout_romaji.tsv")
    kept = skipped = 0
    with open(src, encoding="utf-8") as f, open(dst, "w", encoding="utf-8") as g:
        g.write("# Romaji copy of data/holdout.tsv (made by tests/kana_to_romaji.py)\n")
        for line in f:
            if line.startswith("#") or "\t" not in line:
                continue
            kana, want = line.rstrip("\n").split("\t")[:2]
            r = to_romaji(kana)
            if r is None:
                skipped += 1
                continue
            g.write(f"{r}\t{want}\n")
            kept += 1
    print(f"kept {kept}, skipped {skipped} -> {dst}")


if __name__ == "__main__":
    sys.exit(main())
