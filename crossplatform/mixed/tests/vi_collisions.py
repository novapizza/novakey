"""Vietnamese + Japanese: build and measure the collision list.

A collision is a space-separated token that a Vietnamese typist can produce
for one syllable AND that the engine's romaji table can read as Japanese.
Only those tokens need context to decide; every other token is settled by
spelling rules alone.

Steps
1. Generate every valid Vietnamese syllable from spelling rules
   (onset x rhyme x tone, with the c/k, g/gh, ng/ngh, qu, gi and
   stop-final tone rules).
2. Count syllable frequency in Tatoeba Vietnamese
   (data/raw/vie_sentences.tsv, CC-BY 2.0 FR).
3. Turn each syllable into the keys a typist would press:
   no marks, Telex (tone key last; telex-mid = tone key
   typed anywhere after the first vowel, which Telex input methods accept)
   and VNI.
4. Read each typed form with the romaji table from src/romaji.rs
   (same rules: no l/c/q/v, bare n, doubled consonant = small tsu).
5. Score the Japanese side with the Mozc dictionary (data/raw/dictionary*.txt):
   cheapest way to split the kana into dictionary words.
6. Optionally ask the Vietnamese + Japanese engine (JPK_PAIR=vi) what it
   outputs for each token (--engine): typed alone, and between two plain
   Vietnamese words ("nhung <token> khong"). '?' marks a choice the engine
   itself flags as unsure (it offers the other reading first on Tab).

Outputs
  data/reports/vi_collisions.tsv          one row per colliding typed token
  data/reports/vi_collisions_summary.txt  coverage numbers per typing style

Run:  python tests/vi_collisions.py [--engine]
"""
import bz2
import collections
import math
import os
import re
import subprocess
import sys
import unicodedata

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TARGET = os.path.join(os.path.dirname(ROOT), "target")  # the workspace's
RAW = os.path.join(ROOT, "data", "raw")
REPORTS = os.path.join(ROOT, "data", "reports")
sys.stdout.reconfigure(encoding="utf-8")

# ---------------------------------------------------------------- Vietnamese

TONE_MARKS = {"\u0301": "s", "\u0300": "f", "\u0309": "r", "\u0303": "x", "\u0323": "j"}
TONE_COMB = {v: k for k, v in TONE_MARKS.items()}
TONE_NAME = {"": "ngang", "s": "sac", "f": "huyen", "r": "hoi", "x": "nga", "j": "nang"}
VNI_TONE = {"": "", "s": "1", "f": "2", "r": "3", "x": "4", "j": "5"}

ONSETS = ["", "b", "c", "ch", "d", "đ", "g", "gh", "gi", "h", "k", "kh", "l", "m", "n",
          "ng", "ngh", "nh", "p", "ph", "qu", "r", "s", "t", "th", "tr", "v", "x"]

RHYMES = """
a ac ach ai am an ang anh ao ap at au ay
ăc ăm ăn ăng ăp ăt
âc âm ân âng âp ât âu ây
e ec em en eng eo ep et
ê êch êm ên ênh êp êt êu
i ia ich im in inh ip it iu iêc iêm iên iêng iêp iêt iêu
y yêm yên yêng yêt yêu
o oa oac oach oai oam oan oang oanh oao oap oat oay oc oe oen oeo oet oi om on ong
ooc oong op ot oăc oăm oăn oăng oăt
ô ôc ôi ôm ôn ông ôp ôt
ơ ơi ơm ơn ơp ơt
u ua uân uâng uât uây uc ui um un ung up ut uê uêch uênh uơ uy uya uych uyên uyêt
uynh uyt uyu uôc uôi uôm uôn uông uôt
ư ưa ưc ưi ưm ưn ưng ưt ưu ươc ươi ươm ươn ương ươp ươt ươu
""".split()

VOWELS = set("aăâeêioôơuưy")
FRONT = set("ieêy")
STOP_FINALS = ("c", "ch", "p", "t")


def valid(onset, rhyme):
    first = rhyme[0]
    if onset in ("k", "gh", "ngh") and first not in FRONT:
        return False
    if onset in ("c", "g", "ng") and first in FRONT:
        return False
    if onset == "qu" and first in "uưoô":
        return False
    if onset == "gi" and rhyme.startswith("y"):
        return False
    if rhyme.startswith("y") and len(rhyme) > 1 and onset:
        return False  # yên/yêu only without an onset (after an onset it is iên/iêu)
    if rhyme.startswith("iê") and not onset:
        return False  # written yê at the start of a word
    return True


def spell(onset, rhyme):
    if onset == "gi" and rhyme.startswith("i"):
        return "g" + rhyme  # gi + in -> gin, gi + iêng -> giêng, gi + i -> gi
    return onset + rhyme


def tone_target(s):
    """Index of the letter that carries the tone mark (new-style placement)."""
    start = 0
    if s.startswith("qu"):
        start = 2
    elif s.startswith("gi") and len(s) > 2 and s[2] in VOWELS:
        start = 2
    idx = [i for i in range(start, len(s)) if s[i] in VOWELS]
    if not idx:
        idx = [i for i in range(len(s)) if s[i] in VOWELS]
    marked = [i for i in idx if s[i] in "ăâêôơư"]
    if marked:
        return marked[-1]  # ươ -> on ơ
    has_final = idx[-1] < len(s) - 1
    if has_final or len(idx) == 1:
        return idx[-1]
    if len(idx) == 3:
        return idx[1]
    if s[idx[0]:idx[0] + 2] in ("oa", "oe", "uy"):
        return idx[1]
    return idx[0]


def with_tone(s, tone):
    if not tone:
        return s
    i = tone_target(s)
    return unicodedata.normalize("NFC", s[: i + 1] + TONE_COMB[tone] + s[i + 1:])


def split_tone(word):
    """'tiếng' -> ('tiêng', 's'). Vowel marks stay, the tone mark is removed."""
    d = unicodedata.normalize("NFD", word)
    tone = ""
    out = []
    for ch in d:
        if ch in TONE_MARKS:
            tone = TONE_MARKS[ch]
        else:
            out.append(ch)
    return unicodedata.normalize("NFC", "".join(out)), tone


def gen_syllables():
    out = set()
    for o in ONSETS:
        for r in RHYMES:
            if not valid(o, r):
                continue
            base = spell(o, r)
            stop = base.endswith(STOP_FINALS)
            for t in ("s", "j") if stop else ("", "s", "f", "r", "x", "j"):
                out.add((base, t))
    return out


TELEX_MAP = {"â": "aa", "ă": "aw", "ê": "ee", "ô": "oo", "ơ": "ow", "ư": "uw", "đ": "dd"}
VNI_MAP = {"â": "a6", "ă": "a8", "ê": "e6", "ô": "o6", "ơ": "o7", "ư": "u7", "đ": "d9"}
STRIP = {"â": "a", "ă": "a", "ê": "e", "ô": "o", "ơ": "o", "ư": "u", "đ": "d"}


def typed_forms(base, tone):
    """(style, keys) a typist could press for one syllable."""
    forms = []
    nomark = "".join(STRIP.get(c, c) for c in base)
    forms.append(("nomark", nomark))
    tel = "".join(TELEX_MAP.get(c, c) for c in base)
    tk = tone
    forms.append(("telex", tel + tk))
    if "ươ" in base:  # ươ is typed uow (the w marks both letters)
        forms.append(("telex", tel.replace("uwow", "uow") + tk))
    # The lone-w shortcut (w = ư, src/viet.rs TELEX_W_ALONE) is off.
    if tk:
        # Telex accepts the tone key anywhere after the first vowel
        # (masu -> máu, tieesng -> tiếng); list those as telex-mid.
        first = next(i for i, c in enumerate(tel) if c in "aeiouy")
        for i in range(first + 1, len(tel)):
            forms.append(("telex-mid", tel[:i] + tk + tel[i:]))
    vni = "".join(VNI_MAP.get(c, c) for c in base) + VNI_TONE[tone]
    forms.append(("vni", vni))
    # collapse duplicates (unmarked, toneless syllables: telex == nomark)
    seen, uniq = set(), []
    for st, k in forms:
        if (st, k) not in seen and not (st != "nomark" and k == nomark):
            seen.add((st, k))
            uniq.append((st, k))
    return uniq


def load_vi_counts():
    path = os.path.join(RAW, "vie_sentences.tsv")
    if not os.path.exists(path):
        bz = path + ".bz2"
        if not os.path.exists(bz):
            sys.exit("missing data/raw/vie_sentences.tsv(.bz2): download "
                     "https://downloads.tatoeba.org/exports/per_language/vie/vie_sentences.tsv.bz2")
        lines = bz2.open(bz, "rt", encoding="utf-8")
    else:
        lines = open(path, encoding="utf-8")
    counts = collections.Counter()
    total = skipped = 0
    for line in lines:
        parts = line.rstrip("\n").split("\t")
        if len(parts) < 3:
            continue
        for w in re.findall(r"[^\W\d_]+", unicodedata.normalize("NFC", parts[2].lower())):
            total += 1
            counts[split_tone(w)] += 1
    return counts, total


# ---------------------------------------------------------------- Japanese

def load_romaji_table():
    src = open(os.path.join(ROOT, "src", "romaji.rs"), encoding="utf-8").read()
    body = re.search(r'const TABLE: &str = "(.*?)";', src, re.S).group(1)
    toks = body.split()
    table = collections.defaultdict(list)
    for r, k in zip(toks[::2], toks[1::2]):
        table[r[0]].append((r, k))
    return table


SOKUON = set("bdfghjkmprstwyz")


def romaji_readings(s, table, cap=64):
    """Every full kana reading of s, using src/romaji.rs rules."""
    memo = {}

    def go(pos):
        if pos == len(s):
            return [""]
        if pos in memo:
            return memo[pos]
        res = []
        c = s[pos]
        nx = s[pos + 1] if pos + 1 < len(s) else None
        steps = [(len(r), k) for r, k in table.get(c, []) if s.startswith(r, pos)]
        if c == "n" and (nx is None or (nx.isalpha() and nx not in "aiueo")):
            steps.append((1, "ん"))
        elif c in SOKUON and nx is not None and (nx == c or (c == "t" and nx == "c")):
            steps.append((1, "っ"))
        for n, k in steps:
            for rest in go(pos + n):
                res.append(k + rest)
                if len(res) >= cap:
                    break
        memo[pos] = res
        return res

    if not s.isascii() or not s.isalpha():
        return []
    return go(0)


def load_pos():
    """Mozc id -> (pos, kind) where kind says whether the entry can be a whole
    typed token: 'word', 'name', or None (stems, endings, suffixes)."""
    out = {}
    with open(os.path.join(RAW, "id.def"), encoding="utf-8") as f:
        for line in f:
            i, feat = line.rstrip("\n").split(" ", 1)
            p = feat.split(",")
            kind = None
            if p[0] == "名詞":
                if p[1] == "固有名詞":
                    kind = "name"
                elif p[1] not in ("非自立", "接尾", "特殊", "数"):
                    kind = "word"
            elif p[0] in ("副詞", "連体詞", "接続詞", "感動詞", "助詞"):
                kind = "word"
            elif p[0] in ("動詞", "形容詞", "助動詞") and len(p) > 5 and p[5].endswith("基本形"):
                kind = "word"
            out[int(i)] = (p[0], kind)
    return out


def is_kata(s):
    return all("\u30a0" <= c <= "\u30ff" for c in s)


def load_mozc():
    """reading -> {'word'|'name'|'kata': (cost, surface, pos)}, cheapest per kind."""
    pos = load_pos()
    best = collections.defaultdict(dict)
    for i in range(10):
        p = os.path.join(RAW, f"dictionary{i:02d}.txt")
        with open(p, encoding="utf-8") as f:
            for line in f:
                parts = line.rstrip("\n").split("\t")
                if len(parts) < 5:
                    continue
                reading, lid, cost, surface = parts[0], int(parts[1]), int(parts[3]), parts[4]
                p0, kind = pos.get(lid, ("", None))
                if kind is None:
                    continue
                if kind == "word" and is_kata(surface) and surface != reading:
                    kind = "kata"  # katakana loan or transliteration (ノイ, ダウ)
                cur = best[reading].get(kind)
                if cur is None or cost < cur[0]:
                    best[reading][kind] = (cost, surface, p0)
    return best


def piece_ok(kana, entry):
    # Mozc lists almost every single kana as some word; a one-kana piece counts
    # only as a particle/auxiliary or a one-kana kanji noun (度, 木, 手).
    if len(kana) > 1:
        return True
    if kana in NO_START:
        return False
    cost, surface, p0 = entry
    return p0 == "助詞" or kana == "だ" or (surface != kana and not is_kata(surface))


NO_START = set("んっぁぃぅぇぉゃゅょゎ")  # no Japanese word starts with these


CLASSES = ["jp-word", "jp-split", "jp-name", "jp-kata", "romaji-only"]


def jp_judge(readings, mozc):
    """Best Japanese reading of a token: (class, cost, surfaces, kana)."""
    ok = [k for k in readings if k[0] not in NO_START]
    if not ok:
        return ("romaji-only", None, "", readings[0])
    readings = ok
    for cls in ("word", "split", "name", "kata"):
        found = None
        for kana in readings:
            if cls in ("word", "name", "kata"):
                e = mozc.get(kana, {}).get(cls)
                if e and (cls != "word" or piece_ok(kana, e)):
                    if found is None or e[0] < found[1]:
                        found = ("jp-" + cls, e[0], e[1], kana)
            else:
                r = jp_split(kana, mozc)
                if r and (found is None or r[0] < found[1]):
                    found = ("jp-split", r[0], " ".join(r[1]), kana)
        if found:
            return found
    return ("romaji-only", None, "", readings[0])


def jp_split(kana, mozc):
    """Split into 2+ standalone words, fewest pieces first: (cost, [surface])."""
    n = len(kana)
    dp = [None] * (n + 1)  # (pieces, cost, prev, surface)
    dp[0] = (0, 0, None, None)
    for i in range(n):
        if dp[i] is None:
            continue
        for j in range(i + 1, min(n, i + 10) + 1):
            w = kana[i:j]
            e = mozc.get(w, {}).get("word")
            if not e or not piece_ok(w, e) or w[0] in NO_START:
                continue
            cand = (dp[i][0] + 1, dp[i][1] + e[0], i, e[1])
            if dp[j] is None or cand[:2] < dp[j][:2]:
                dp[j] = cand
    if dp[n] is None or dp[n][0] < 2:
        return None
    parts, j = [], n
    while j > 0:
        parts.append(dp[j][3])
        j = dp[j][2]
    return dp[n][1], parts[::-1]


FRAME = ("nhung", "khong")  # unmarked Vietnamese words that never read as romaji
SEG_RE = re.compile(r"^\s+\d+([ ?])(\S+)\s+(\w+)\s+-?\d+\s+(.*?)\s{2,}0:")


def run_convert(exe, inputs):
    """jpk convert in the Vietnamese + Japanese pair; one [text, segments] per input,
    segments = (unsure, typed, kind, output)."""
    env = dict(os.environ, JPK_PAIR="vi")
    blocks = []
    for k in range(0, len(inputs), 400):
        chunk = inputs[k:k + 400]
        r = subprocess.run([exe, "convert", *chunk], capture_output=True, cwd=ROOT, env=env)
        got = []
        for line in r.stdout.decode("utf-8", "replace").splitlines():
            m = SEG_RE.match(line)
            if m:
                if got:
                    got[-1][1].append((m.group(1) == "?", m.group(2), m.group(3), m.group(4)))
                continue
            if line.startswith(("loaded ", "alternatives:", "unsure:", "  (")) or re.match(r"^\s+\d+[ ?]", line):
                continue
            got.append([line, []])
        if len(got) != len(chunk):
            raise SystemExit(f"engine output did not line up for chunk {k}")
        blocks += got
    return blocks


def fmt(text, kinds, unsure):
    """'text [Kind]', with '?' when the engine marks the choice as unsure."""
    return f"{text} [{'+'.join(dict.fromkeys(kinds))}{'?' if unsure else ''}]"


def engine_outputs(tokens):
    """Today's Vietnamese + Japanese engine on each token, typed alone and between
    two Vietnamese words. Returns {token: (alone, in_sentence, alone_vi, sent_vi)}."""
    exe = os.path.join(TARGET, "release", "jpk.exe" if os.name == "nt" else "jpk")
    if not os.path.exists(exe):
        print("  (no release build; skipping --engine)")
        return {}
    alone = run_convert(exe, tokens)
    sent = run_convert(exe, [f"{FRAME[0]} {t} {FRAME[1]}" for t in tokens])
    out = {}
    for tok, (a_text, a_segs), (_, s_segs) in zip(tokens, alone, sent):
        a_kinds = [k for _, _, k, _ in a_segs]
        a = fmt(a_text, a_kinds, any(u for u, *_ in a_segs))
        a_vi = a_kinds == ["Vi"]
        mine = [g for g in s_segs if g[1] == tok]
        if mine:
            u, _, kind, o = mine[0]
            s, s_vi = fmt(o, [kind], u), kind == "Vi"
        else:  # the token was merged with a neighbour: show the middle of the output
            words = [g for g in s_segs if g[1] not in FRAME]
            s = fmt(" ".join(g[3] for g in words), [g[2] for g in words], any(g[0] for g in words))
            s_vi = False
        out[tok] = (a, s, a_vi, s_vi)
    return out


# ---------------------------------------------------------------- main

def main():
    use_engine = "--engine" in sys.argv
    print("generating Vietnamese syllables ...")
    sylls = gen_syllables()
    print("counting Tatoeba Vietnamese ...")
    counts, total = load_vi_counts()
    known = {(b, t) for (b, t) in counts}
    unknown_tokens = sum(c for k, c in counts.items() if k not in sylls)
    in_corpus = sum(1 for s in sylls if s in known)
    print("loading romaji table and Mozc dictionary ...")
    table = load_romaji_table()
    mozc = load_mozc()

    # typed token -> list of (syllable, style, count)
    by_token = collections.defaultdict(list)
    for base, tone in sylls:
        cnt = counts.get((base, tone), 0)
        for style, keys in typed_forms(base, tone):
            by_token[keys].append((with_tone(base, tone), style, cnt))

    rows = []
    for tok, uses in by_token.items():
        readings = romaji_readings(tok, table)
        if not readings:
            continue
        best = jp_judge(readings, mozc)
        vi_count = sum(c for _, _, c in uses)
        rows.append((tok, uses, readings, best, vi_count))

    if use_engine:
        print(f"asking the engine about {len(rows)} tokens ...")
        eng = engine_outputs([r[0] for r in rows])
    else:
        eng = {}

    def jp_class(best):
        return best[0]

    rows.sort(key=lambda r: (-r[4], CLASSES.index(r[3][0]), r[0]))
    os.makedirs(REPORTS, exist_ok=True)
    out_path = os.path.join(REPORTS, "vi_collisions.tsv")
    with open(out_path, "w", encoding="utf-8", newline="\n") as f:
        f.write("typed\tclass\tvi_per_million\tvi_syllables\tstyles\tkana\tjp_reading\tjp_mozc_cost"
                + ("\tengine_alone\tengine_in_sentence" if eng else "") + "\n")
        for tok, uses, readings, best, vi_count in rows:
            uses_sorted = sorted(uses, key=lambda u: -u[2])
            vi_syl = " ".join(dict.fromkeys(f"{s}({c})" for s, _, c in uses_sorted))
            styles = ",".join(sorted({st for _, st, _ in uses}))
            kana = " ".join(readings[:4])
            cls, cost, words, _ = best
            cost = "" if cost is None else str(cost)
            pm = f"{vi_count * 1e6 / total:.1f}"
            f.write(f"{tok}\t{cls}\t{pm}\t{vi_syl}\t{styles}\t{kana}\t{words}\t{cost}"
                    + (f"\t{eng[tok][0]}\t{eng[tok][1]}" if eng else "") + "\n")

    # ---- coverage: how much Vietnamese text lands in the collision list
    coll = {r[0]: jp_class(r[3]) for r in rows}
    lines = []
    lines.append(f"Vietnamese syllables generated by rule: {len(sylls)}")
    lines.append(f"  seen in Tatoeba: {in_corpus}")
    lines.append(f"Tatoeba Vietnamese tokens: {total}"
                 f" ({unknown_tokens} = {unknown_tokens * 100 / total:.1f}% not a valid syllable:"
                 " names, English, typos)")
    lines.append(f"Distinct typed tokens: {len(by_token)}; also read as romaji: {len(rows)}")
    per_cls = collections.Counter(jp_class(r[3]) for r in rows)
    lines.append("  by Japanese class: " + ", ".join(f"{c} {per_cls[c]}" for c in CLASSES))
    lines.append("")
    lines.append("Share of Vietnamese running text whose typed token also reads as romaji,")
    lines.append("if every word were typed in that style (percent of all tokens):")
    head = f"{'style':<8}{'any':>8}" + "".join(f"{c:>13}" for c in CLASSES)
    lines.append(head)
    for style in ("nomark", "telex", "vni"):
        agg = collections.Counter()
        for (base, tone), c in counts.items():
            if (base, tone) not in sylls:
                continue
            forms = typed_forms(base, tone)
            k = next((k for st, k in forms if st == style), forms[0][1])  # canonical form
            cls = coll.get(k)
            if cls:
                agg["any"] += c
                agg[cls] += c
        p = lambda x: f"{agg[x] * 100 / total:.1f}%"
        lines.append(f"{style:<8}{p('any'):>8}" + "".join(f"{p(c):>13}" for c in CLASSES))
    lines.append("")
    lines.append("telex/vni: syllables with no marks and no tone are typed the same as nomark,")
    lines.append("so they still count. VNI is otherwise never romaji because of its digits.")
    lines.append("")
    lines.append("Japanese classes, strongest collision first:")
    lines.append("  jp-word      the whole token is one standalone Mozc word (noun, particle,")
    lines.append("               adverb, dictionary-form verb/adjective ...)")
    lines.append("  jp-split     two or more standalone words")
    lines.append("  jp-name      only a proper noun (place, person)")
    lines.append("  jp-kata      only a katakana loan/transliteration (ノイ, ダウ)")
    lines.append("  romaji-only  reads as kana but is no Japanese word (weakest)")
    lines.append("")
    if eng:
        lines.append("Vietnamese + Japanese engine (JPK_PAIR=vi): how often the token comes out")
        lines.append(f"Vietnamese, typed alone and between two Vietnamese words ({FRAME[0]} _ {FRAME[1]}).")
        lines.append("'by text' weights each token by its Vietnamese frequency.")
        lines.append(f"{'class':<13}{'tokens':>7}{'alone':>9}{'sentence':>10}{'alone by text':>15}{'sentence by text':>18}")
        for c in CLASSES + ["all"]:
            sel = [r for r in rows if c == "all" or r[3][0] == c]
            if not sel:
                continue
            n = len(sel)
            w = sum(r[4] for r in sel) or 1
            a = sum(eng[r[0]][2] for r in sel)
            b = sum(eng[r[0]][3] for r in sel)
            aw = sum(r[4] for r in sel if eng[r[0]][2])
            bw = sum(r[4] for r in sel if eng[r[0]][3])
            lines.append(f"{c:<13}{n:>7}{a * 100 / n:>8.1f}%{b * 100 / n:>9.1f}%"
                         f"{aw * 100 / w:>14.1f}%{bw * 100 / w:>17.1f}%")
        lines.append("")
    lines.append("Top 60 collisions by Vietnamese frequency:")
    for tok, uses, readings, best, vi_count in rows[:60]:
        top = max(uses, key=lambda u: u[2])[0]
        lines.append(f"  {tok:<9}{top:<8}{vi_count * 1e6 / total:>7.0f}/M  {best[0]:<12}"
                     f"{best[3]:<7}{best[2]}" + (f"   | alone: {eng[tok][0]}   in sentence: {eng[tok][1]}" if eng else ""))
    summary = "\n".join(lines) + "\n"
    with open(os.path.join(REPORTS, "vi_collisions_summary.txt"), "w", encoding="utf-8",
              newline="\n") as f:
        f.write(summary)
    print()
    print(summary)
    print(f"wrote {out_path}")


if __name__ == "__main__":
    main()
