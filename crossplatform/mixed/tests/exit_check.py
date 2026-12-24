"""Exit check for engine refactors: record every observable output, then diff.

  python tests/exit_check.py record <dir>     run everything, write outputs to <dir>
  python tests/exit_check.py compare <a> <b>  report which outputs differ

Records (release build, data/jpk.dict + models, no user learning):
  eval_<name>.txt     `jpk eval tests/<name>.tsv --dump` (report + got/want dump)
  holdout.txt         `jpk eval data/holdout.tsv` (kana input)
  mozc_eval.txt       `jpk mozc-eval -v`
  learn_test.txt      `jpk learn-test`
  calibrate.txt       `jpk calibrate`
  convert.txt         `jpk convert` on every test input: text, alternatives,
                      unsure review, segments with kind/margin/candidates.
                      Timing lines are removed.
  bench.txt           `jpk bench` (latency; compared by eye, not by diff)

A refactor that must not change behaviour passes when `compare` reports no
differences other than bench.txt.
"""
import filecmp
import os
import re
import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TARGET = os.path.join(os.path.dirname(ROOT), "target")  # the workspace's
EXE = os.path.join(TARGET, "release", "jpk.exe" if os.name == "nt" else "jpk")
SKIP = {"learning.tsv", "variants.tsv"}  # inputs to other commands, not eval sets


def run(args, env_extra=None):
    env = dict(os.environ)
    env.pop("JPK_USER", None)
    env["JPK_USER"] = os.path.join(TARGET, "exit_check_no_user.tsv")  # never exists
    env.update(env_extra or {})
    r = subprocess.run([EXE, *args], cwd=ROOT, capture_output=True, env=env)
    out = r.stdout.decode("utf-8", "replace")
    if r.returncode != 0:
        out += f"\n[exit code {r.returncode}]\n" + r.stderr.decode("utf-8", "replace")
    return "".join(l for l in out.splitlines(True) if not l.startswith("loaded "))


def inputs_of(path):
    out = []
    with open(path, encoding="utf-8") as f:
        for line in f:
            if line.strip() and not line.startswith("#"):
                out.append(line.split("\t")[0])
    return out


TIMING = re.compile(r"^\s*\(\d+(\.\d+)? µs, ")


def record(outdir):
    os.makedirs(outdir, exist_ok=True)
    print("building release ...")
    subprocess.run(["cargo", "build", "--release", "-q", "--bin", "jpk"], cwd=ROOT, check=True)

    def save(name, text):
        with open(os.path.join(outdir, name), "w", encoding="utf-8", newline="\n") as f:
            f.write(text)
        print(f"  {name}")

    tsvs = sorted(f for f in os.listdir(os.path.join(ROOT, "tests")) if f.endswith(".tsv") and f not in SKIP)
    all_inputs = [i for t in tsvs for i in inputs_of(os.path.join(ROOT, "tests", t))]

    def evaluate(t):
        dump = os.path.join(TARGET, f"exit_check_dump_{t}")
        rep = run(["eval", f"tests/{t}", "--dump", dump])
        with open(dump, encoding="utf-8") as f:
            rep += "\n--- dump ---\n" + f.read()
        save(f"eval_{t[:-4]}.txt", rep)

    # Detailed conversions, in chunks that fit a command line.
    seen, uniq = set(), []
    for i in all_inputs:
        if i not in seen and not i.startswith("-"):
            seen.add(i)
            uniq.append(i)
    chunks, size = [[]], 0
    for i in uniq:
        if size + len(i) > 6000 and chunks[-1]:
            chunks.append([])
            size = 0
        chunks[-1].append(i)
        size += len(i) + 3

    # Every command is a separate process with its own output, so run them
    # side by side; the order of the results does not depend on timing.
    with ThreadPoolExecutor(4) as pool:
        jobs = [pool.submit(evaluate, t) for t in tsvs]
        for name, args in [
            ("holdout.txt", ["eval", "data/holdout.tsv"]),
            ("mozc_eval.txt", ["mozc-eval", "data/raw/evaluation.tsv", "-v"]),
            ("learn_test.txt", ["learn-test"]),
            ("calibrate.txt", ["calibrate"]),
        ]:
            jobs.append(pool.submit(lambda n, a: save(n, run(a)), name, args))
        parts = list(pool.map(lambda c: run(["convert", *c]), chunks))
        for j in jobs:
            j.result()
    text = "".join(parts)
    text = "\n".join(l for l in text.splitlines() if not TIMING.match(l)) + "\n"
    save("convert.txt", text)
    save("bench.txt", run(["bench"]))  # alone: it measures time


def compare(a, b):
    names = sorted(set(os.listdir(a)) | set(os.listdir(b)))
    bad = 0
    for n in names:
        pa, pb = os.path.join(a, n), os.path.join(b, n)
        if not (os.path.exists(pa) and os.path.exists(pb)):
            print(f"MISSING {n}")
            bad += 1
        elif n == "bench.txt":
            print("bench (compare by eye):")
            for p in (pa, pb):
                print("  " + open(p, encoding="utf-8").read().strip().replace("\n", "\n  "))
        elif not filecmp.cmp(pa, pb, shallow=False):
            print(f"DIFFERENT {n}")
            bad += 1
        else:
            print(f"same      {n}")
    print("\nPASS: no behaviour change" if bad == 0 else f"\nFAIL: {bad} file(s) differ")
    return bad


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    if len(sys.argv) == 3 and sys.argv[1] == "record":
        record(sys.argv[2])
    elif len(sys.argv) == 4 and sys.argv[1] == "compare":
        sys.exit(1 if compare(sys.argv[2], sys.argv[3]) else 0)
    else:
        print(__doc__)
        sys.exit(2)
