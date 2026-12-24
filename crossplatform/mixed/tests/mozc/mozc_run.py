#!/usr/bin/env python3
"""Run Mozc (mozc_emacs_helper) on a held-out TSV: input<TAB>expected.

For each line: type the input key by key, press Space (convert), read the
converted text from the preedit (all segment values), then Escape twice to
cancel. Nothing is committed, so Mozc's user history never learns from the
test set. Writes mozc_output<TAB>expected<TAB>input to the output file.

usage: mozc_run.py <in.tsv> <out.tsv>
"""
import re
import subprocess
import sys

VAL = re.compile(r'\(value \. "((?:[^"\\]|\\.)*)"\)')


def preedit_text(reply):
    """Concatenated segment values of the preedit in a Mozc reply."""
    a = reply.find("(preedit .")
    if a < 0:
        return None
    b = reply.find("(highlighted-position", a)
    part = reply[a:b if b > 0 else len(reply)]
    vals = VAL.findall(part)
    return "".join(v.replace('\\"', '"').replace("\\\\", "\\") for v in vals) if vals else None


def main():
    src, dst = sys.argv[1], sys.argv[2]
    rows = []
    for line in open(src, encoding="utf-8"):
        line = line.rstrip("\n")
        if not line or line.startswith("#") or "\t" not in line:
            continue
        inp, want = line.split("\t")[:2]
        rows.append((inp, want.strip()))

    p = subprocess.Popen(["mozc_emacs_helper"], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                         stderr=subprocess.DEVNULL, text=True, encoding="utf-8", bufsize=1)
    eid = 0

    def send(cmd):
        nonlocal eid
        eid += 1
        p.stdin.write(f"({eid} {cmd})\n")
        p.stdin.flush()
        while True:
            r = p.stdout.readline()
            if not r:
                raise RuntimeError("helper exited")
            if f"(emacs-event-id . {eid})" in r or r.startswith("((error"):
                return r

    p.stdout.readline()  # greeting
    r = send("CreateSession")
    sid = int(re.search(r"emacs-session-id \. (\d+)", r).group(1))
    out = open(dst, "w", encoding="utf-8")
    fails = 0
    for i, (inp, want) in enumerate(rows):
        for ch in inp:
            send(f"SendKey {sid} {ord(ch)}")
        r = send(f"SendKey {sid} space")
        got = preedit_text(r)
        if got is None:
            fails += 1
            got = ""
        send(f"SendKey {sid} escape")
        send(f"SendKey {sid} escape")
        out.write(f"{got}\t{want}\t{inp}\n")
        if i % 200 == 0:
            print(f"{i}/{len(rows)}  {inp} -> {got}", flush=True)
    out.close()
    p.stdin.close()
    p.kill()
    print(f"done: {len(rows)} sentences, {fails} with no converted text")


main()
