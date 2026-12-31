"""Zip the language data in mixed/data into the packs NovaKey downloads.

    python packs/build_packs.py            build target/packs/*.zip
    python packs/build_packs.py --update   ... and pin them in packs/packs.txt

packs.txt is built into the exe: it installs only a zip with that exact size and
SHA-256. A pack that people may already have must get a new version when its
content changes, or they keep the old one: raise VERSIONS first.
"""
import hashlib
import pathlib
import sys
import zipfile

VERSIONS = {"ja": 1, "vi-mixed": 1, "ko": 1}
FILES = {
    "ja": ["jpk.dict", "jpk.lm", "jpk.enlm"],
    "vi-mixed": ["vi/syllables.tsv", "vi/marked.tsv", "vi/vi.lm"],
    "ko": ["ko/ko.lm", "en_words.txt", "en_extra.txt"],
}
ROOT = pathlib.Path(__file__).resolve().parent.parent
DATA = ROOT / "mixed" / "data"
# Part of the zips, so a change to one changes the hash of its packs.
NOTICES = {name: ROOT / "mixed" / "THIRD-PARTY-NOTICES.txt" for name in FILES} | {"ko": ROOT / "mixed" / "THIRD-PARTY-NOTICES-ko.txt"}
PINS = ROOT / "packs" / "packs.txt"
OUT = ROOT / "target" / "packs"


def build(name):
    path = OUT / f"{name}-{VERSIONS[name]}.zip"
    with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as z:
        for entry, source in [("NOTICES.txt", NOTICES[name])] + [(f, DATA / f) for f in FILES[name]]:
            data = source.read_bytes()
            if source.suffix in (".txt", ".tsv"):
                data = data.replace(b"\r\n", b"\n")  # the same zip from any checkout
            info = zipfile.ZipInfo(entry, (1980, 1, 1, 0, 0, 0))
            info.compress_type = zipfile.ZIP_DEFLATED
            z.writestr(info, data, compresslevel=9)
    data = path.read_bytes()
    print(f"{path.relative_to(ROOT)}: {len(data) / 1e6:.1f} MB")
    return f"{name} {VERSIONS[name]} {len(data)} {hashlib.sha256(data).hexdigest()}"


OUT.mkdir(parents=True, exist_ok=True)
pins = "# name version bytes sha256, written by build_packs.py --update\n"
pins += "".join(build(name) + "\n" for name in FILES)
if "--update" in sys.argv[1:]:
    PINS.write_text(pins, encoding="ascii", newline="\n")
elif PINS.read_text(encoding="ascii") != pins:
    sys.exit("These packs are not the pinned ones: see --update.")
