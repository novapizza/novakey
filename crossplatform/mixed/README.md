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
| `data/raw/` | No | About 250 MB of downloads |
| `data/reports/` | No | Written by the test tools |

Without the built files, the `jpk-compose` tests skip themselves and the
accuracy scripts below can't run. `THIRD-PARTY-NOTICES.txt` covers the data,
which is not under NovaKey's MIT licence.

## Checking a change

From `crossplatform/`:

```
python mixed/tests/exit_check.py record target/baselines/before
python mixed/tests/exit_check.py record target/baselines/after
python mixed/tests/exit_check.py compare target/baselines/before target/baselines/after

cargo build --release -p jpk-compose --example type_lines
python mixed/tests/run_passages.py
```
