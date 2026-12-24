"""Collect the licences of the libraries linked into novakey.exe.

    python packs/exe_notices.py

Writes windows/THIRD-PARTY-NOTICES.txt, and copies Rust's own notices for its
standard library to windows/RUST-LIBRARY-NOTICES.html. Both are in the release zip
and in the exe (windows/src/licenses.rs).
Run it again after changing the exe's dependencies or updating Rust.
"""
import json
import pathlib
import shutil
import subprocess

ROOT = pathlib.Path(__file__).resolve().parent.parent
TARGET = "x86_64-pc-windows-msvc"
tree = subprocess.run(
    ["cargo", "tree", "-p", "novakey-win", "-e", "normal,no-proc-macro", "--target", TARGET, "--prefix", "none", "-f", "{p}"],
    cwd=ROOT, capture_output=True, text=True, check=True).stdout
linked = {tuple(line.split()[:2]) for line in tree.splitlines() if line.strip()}
meta = json.loads(subprocess.run(["cargo", "metadata", "--format-version", "1"], cwd=ROOT, capture_output=True, encoding="utf-8", check=True).stdout)

texts, missing = {}, []
for p in sorted(meta["packages"], key=lambda p: p["name"]):
    if (p["name"], "v" + p["version"]) not in linked or p["source"] is None:
        continue
    files = sorted(f for f in pathlib.Path(p["manifest_path"]).parent.iterdir()
                   if f.is_file() and f.name.lower().startswith(("license", "copying", "notice", "copyright")))
    # MIT where there is a choice: its text is what has to be included.
    mit = [f for f in files if "mit" in f.name.lower()] or files
    if not mit:
        missing.append(p["name"])
    for f in mit:
        text = f.read_text(encoding="utf-8").replace("\r\n", "\n").strip()
        texts.setdefault(text, []).append(f"{p['name']} {p['version']} ({p['license']})")

line = "=" * 79
out = "novakey.exe contains the libraries below. The language data it downloads has its\nown notices, in the NOTICES.txt of each pack. For the Rust standard library, see\nRUST-LIBRARY-NOTICES.html.\n"
for text, names in texts.items():
    out += f"\n{line}\n" + "\n".join(names) + f"\n{line}\n{text}\n"
(ROOT / "windows" / "THIRD-PARTY-NOTICES.txt").write_text(out, encoding="utf-8", newline="\n")
print(len(texts), "licence texts for", sum(map(len, texts.values())), "entries; no licence file:", missing or "none")

sysroot = subprocess.run(["rustc", "--print", "sysroot"], cwd=ROOT, capture_output=True, text=True, check=True).stdout.strip()
shutil.copyfile(pathlib.Path(sysroot) / "share/doc/rust/COPYRIGHT-library.html", ROOT / "windows" / "RUST-LIBRARY-NOTICES.html")
