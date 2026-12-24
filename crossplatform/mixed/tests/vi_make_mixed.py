"""Type tests/vi/mixed_source.txt in Telex and without marks.

Writes tests/vi/mixed_telex.tsv and tests/vi/mixed_plain.tsv
(keys <TAB> expected output). Vietnamese words are typed with the tone key
last; Japanese terms are typed in romaji and expected as written after "=".
"""
import os
import re
import unicodedata

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TONES = {"\u0301": "s", "\u0300": "f", "\u0309": "r", "\u0303": "x", "\u0323": "j"}
MARKS = {"\u0302": "circ", "\u0306": "breve", "\u031b": "horn"}


def telex(word):
    out, tone = [], ""
    for ch in word:
        if ch in "đĐ":
            out.append("dd" if ch == "đ" else "Dd")
            continue
        d = unicodedata.normalize("NFD", ch)
        base, rest = d[0], d[1:]
        keys = base
        for m in rest:
            if m in TONES:
                tone = TONES[m]
            elif MARKS.get(m) == "circ":
                keys += base.lower()
            elif MARKS.get(m) in ("breve", "horn"):
                keys += "w"
        out.append(keys)
    s = "".join(out).replace("uwow", "uow").replace("Uwow", "Uow")
    return s + tone


def respell(text):
    """Place the tone of an open oa / oe the way the engine does: hòa -> hoà."""
    def move(m):
        o, tone = unicodedata.normalize("NFD", m[1])
        return o + unicodedata.normalize("NFC", m[2] + tone)
    return re.sub(r"([òóỏõọÒÓỎÕỌ])([aeAE])(?!\w)", move, unicodedata.normalize("NFC", text))


def plain(word):
    s = "".join(c for c in unicodedata.normalize("NFD", word) if not unicodedata.combining(c))
    return s.replace("đ", "d").replace("Đ", "D")


def main():
    src = os.path.join(ROOT, "tests", "vi", "mixed_source.txt")
    lines = [l.rstrip("\n") for l in open(src, encoding="utf-8") if l.strip() and not l.startswith("#")]
    for style, fn in (("telex", telex), ("plain", plain)):
        rows = []
        for line in lines:
            keys, want = [], []
            for tok in re.findall(r"\[[^\]]+\]|[^\s\[\]]+|\s+", line):
                if tok.isspace():
                    keys.append(tok)
                    want.append(tok)
                elif tok.startswith("["):
                    r, j = tok[1:-1].split("=")
                    keys.append(r)
                    want.append(j)
                else:
                    m = re.match(r"^(\W*)(.*?)(\W*)$", tok)
                    pre, core, post = m.groups()
                    keys.append(pre + (fn(core) if core and not core.isdigit() else core) + post)
                    want.append(pre + (plain(core) if style == "plain" else core) + post)
            k, w = "".join(keys), "".join(want)
            # Japanese at the end of a sentence takes Japanese punctuation.
            w = re.sub(r"([\u3040-\u30ff\u4e00-\u9fff])\.$", r"\1。", w)
            rows.append(f"{k}\t{w}")
        out = os.path.join(ROOT, "tests", "vi", f"mixed_{style}.tsv")
        with open(out, "w", encoding="utf-8", newline="\n") as f:
            f.write(f"# Generated from tests/vi/mixed_source.txt by tests/vi_make_mixed.py ({style}).\n")
            f.write("\n".join(rows) + "\n")
        print(f"wrote {out}: {len(rows)} sentences")


if __name__ == "__main__":
    main()
