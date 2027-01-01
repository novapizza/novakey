# mixed: the mixed-language engine

Turns one stream of typed keys into Japanese mixed with English or Vietnamese,
with no mode switching. No OS code. The library is `jpkcore`, the command-line
tool is `jpk`, and `../compose` decides what each key does while composing.

Copied from the JPKeyboard repo at commit `261fc1e`. Engine changes now happen
here only.

## Data

| Files | In git | Where they come from |
|---|---|---|
| `data/vi/`, `data/en_*.txt`, `data/holdout.tsv` | Yes | Small source files |
| `data/en_words.txt` | Yes | English words counted in Tatoeba sentences by `jpk en-words` |
| `data/jpk.dict`, `data/jpk.lm`, `data/jpk.enlm` | No | Built with `jpk build`, `jpk train` and `jpk train-en` |
| `data/ko/` | Yes | `ko.lm` is built with `jpk train-ko`; `ko_extra.txt` is written by hand |
| `data/raw/` | No | About 250 MB of downloads |
| `data/reports/` | No | Written by the test tools |

Without the built files, the `jpk-compose` tests skip themselves and the
accuracy scripts below can't run. `THIRD-PARTY-NOTICES.txt` covers the data,
which is not under NovaKey's MIT licence.

## Korean

`src/ko` is a separate engine for English + Korean. It shares only file formats
and learning with the rest. `hangul.rs` turns keys into Hangul, `model.rs` scores
letters as Korean and as English, and `mod.rs` picks the best reading of the line.

`data/ko/ko.lm` counts syllables in the Korean sentences of Tatoeba
(`kor_sentences.tsv`) and Mozilla Common Voice (`sentence-collector.txt`), except
every 20th, which goes to `tests/ko/holdout.txt`. Words that come out wrong because
they are rare go in `ko_extra.txt`; then train again. A changed model needs a new
pack version (`packs/build_packs.py`).

```
cd mixed
jpk train-ko data/raw/kor_sentences.tsv data/raw/sentence-collector.txt
jpk eval-ko -v tests/ko/work_tune.txt tests/ko/english.txt tests/ko/holdout.txt
jpk convert-ko "meetingdptj qhkdy"
```

Vietnamese + Korean is the same engine with `vi.rs`, which scores letters as a
Vietnamese syllable in Telex from `data/vi`. `JPK_PAIR=vi` turns it on here. Tune on
`vi_tune.txt` and judge by `vi_check.txt`:

```
JPK_PAIR=vi jpk eval-ko -v tests/ko/vi_tune.txt tests/ko/vi_check.txt tests/ko/holdout.txt
```

## Checking a change

From `crossplatform/`:

```
python mixed/tests/exit_check.py record target/baselines/before
python mixed/tests/exit_check.py record target/baselines/after
python mixed/tests/exit_check.py compare target/baselines/before target/baselines/after

cargo build --release -p jpk-compose --example type_lines
python mixed/tests/run_passages.py
```
