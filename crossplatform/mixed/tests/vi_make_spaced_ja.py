"""Japanese typed with a space between words, for the VN + JP pair.

In VN + JP a space-separated token can read as a Vietnamese syllable, and a
Telex mark can come from an ordinary romaji letter (masu -> máu, tori -> tỏi,
ooi -> ôi). This set measures how much Japanese that costs.

Source: tests/holdout_romaji.tsv. Each sentence the EN + JA engine converts
exactly is split at the engine's own segment boundaries (word level:
"mi te mire ba"), which is harsher than how people space Japanese
(usually per phrase: "mitemireba"), so it is a stress test.
Punctuation stays attached to the word before it ("desu.").

  tests/vi/spaced_ja.tsv     は typed "ha", as a Japanese input method expects
  tests/vi/spaced_ja_wa.tsv  the same sentences that contain the particle は,
                             with it typed "wa" (as many learners do)

Run:  python tests/vi_make_spaced_ja.py   (needs a release build of jpk)
"""
import os
import re
import subprocess

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TARGET = os.path.join(os.path.dirname(ROOT), "target")  # the workspace's
EXE = os.path.join(TARGET, "release", "jpk.exe" if os.name == "nt" else "jpk")
SEG = re.compile(r"^\s+\d+[ ?](\S+)\s+(\w+)\s+-?\d+\s+(.*?)\s{2,}0:")


def convert(inputs):
    """EN + JA engine: one (output, [(typed, kind, out)]) per input."""
    env = dict(os.environ, JPK_USER=os.path.join(TARGET, "no_user.tsv"))
    env.pop("JPK_PAIR", None)
    res = []
    for k in range(0, len(inputs), 150):
        chunk = inputs[k:k + 150]
        r = subprocess.run([EXE, "convert", *chunk], capture_output=True, cwd=ROOT, env=env, check=True)
        got = []
        for line in r.stdout.decode("utf-8", "replace").splitlines():
            m = SEG.match(line)
            if m:
                got[-1][1].append(m.groups())
                continue
            if line.startswith(("loaded ", "alternatives:", "unsure:", "  (")) or re.match(r"^\s+\d+[ ?]", line):
                continue
            got.append((line, []))
        assert len(got) == len(chunk), f"output did not line up at {k}"
        res += got
    return res


def main():
    rows = []
    with open(os.path.join(ROOT, "tests", "holdout_romaji.tsv"), encoding="utf-8") as f:
        for line in f:
            if line.startswith("#") or "\t" not in line:
                continue
            src, exp = line.rstrip("\n").split("\t")[:2]
            rows.append((src, exp))
    outs = convert([s for s, _ in rows])
    spaced, wa = [], []
    for (src, exp), (got, segs) in zip(rows, outs):
        if got != exp or "".join(t for t, _, _ in segs) != src:
            continue
        words = []
        for typed, kind, _ in segs:
            if kind == "Sym" and words:
                words[-1] += typed
            else:
                words.append(typed)
        spaced.append((" ".join(words), exp))
        if any(t == "ha" and o == "は" for t, _, o in segs):
            words_wa = []
            for typed, kind, o in segs:
                t = "wa" if typed == "ha" and o == "は" else typed
                if kind == "Sym" and words_wa:
                    words_wa[-1] += t
                else:
                    words_wa.append(t)
            wa.append((" ".join(words_wa), exp))
    head = ("# Japanese typed with a space between words (made by tests/vi_make_spaced_ja.py"
            " from tests/holdout_romaji.tsv)\n")
    for name, data, note in (("spaced_ja", spaced, ""),
                             ("spaced_ja_wa", wa, "# The particle は typed \"wa\".\n")):
        path = os.path.join(ROOT, "tests", "vi", f"{name}.tsv")
        with open(path, "w", encoding="utf-8", newline="\n") as f:
            f.write(head + note)
            for s, e in data:
                f.write(f"{s}\t{e}\n")
        print(f"wrote {path}: {len(data)} sentences")


if __name__ == "__main__":
    main()
